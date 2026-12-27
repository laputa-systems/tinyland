use drm::buffer::{Buffer as _, DrmFourcc};
use drm::control::connector::{self};
use drm::control::dumbbuffer::{DumbBuffer, DumbMapping};
use drm::control::framebuffer;
use drm::control::{AtomicCommitFlags, Device as ControlDevice};
use drm::Device;
use std::fs::File;
use std::os::unix::io::{AsFd, BorrowedFd};
use std::path::Path;

struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl Device for Card {}
impl ControlDevice for Card {}

impl Card {
    /// Takes over a device, opened here or by the seat daemon, and makes it nonblocking: the session loop reads
    /// flip events on every wakeup, whichever descriptor caused it.
    fn adopt(file: File) -> std::io::Result<Self> {
        let flags = rustix::fs::fcntl_getfl(&file)?;
        rustix::fs::fcntl_setfl(&file, flags | rustix::fs::OFlags::NONBLOCK)?;
        Ok(Card(file))
    }

    fn receive_flip_events(&self) -> std::io::Result<drm::control::Events> {
        match self.receive_events() {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(drm::control::Events::with_event_buf([0; 1024], 0)),
            result => result,
        }
    }
}

#[derive(Clone, Copy)]
enum AtomicStage { Capability, Commit }

fn atomic_unsupported(stage: AtomicStage, error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(38 | 95))
        || matches!(stage, AtomicStage::Capability) && error.raw_os_error() == Some(22)
}

struct AtomicError {
    operation: &'static str,
    source: std::io::Error,
}

impl AtomicError {
    fn new(operation: &'static str, source: std::io::Error) -> Self { Self { operation, source } }
}

impl std::fmt::Display for AtomicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.operation, self.source)
    }
}

struct ScanoutBuffer {
    card: std::sync::Arc<Card>,
    db: DumbBuffer,
    fb: framebuffer::Handle,
    map: DumbMapping<'static>,
}

impl ScanoutBuffer {
    fn new(card: std::sync::Arc<Card>, width: u32, height: u32) -> Result<Self, String> {
        let db = card.create_dumb_buffer((width, height), DrmFourcc::Xrgb8888, 32)
            .map_err(|error| format!("create dumb {width}x{height}: {error}"))?;
        // The drm crate ties a mapping to a borrow of the copyable buffer handle, so the mapping
        // borrows a leaked copy: a few words for each scanout buffer.
        let prepared = card.map_dumb_buffer(Box::leak(Box::new(db)))
            .map_err(|error| format!("map scanout: {error}"))
            .and_then(|map| Ok((map, card.add_framebuffer(&db, 24, 32).map_err(|error| format!("add fb: {error}"))?)));
        match prepared {
            Ok((map, fb)) => Ok(Self { card, db, fb, map }),
            Err(error) => {
                if let Err(cleanup) = card.destroy_dumb_buffer(db) { eprintln!("destroy unused dumb buffer: {cleanup}"); }
                Err(error)
            }
        }
    }
}

impl Drop for ScanoutBuffer {
    fn drop(&mut self) {
        if let Err(error) = self.card.destroy_framebuffer(self.fb) { eprintln!("destroy framebuffer: {error}"); }
        if let Err(error) = self.card.destroy_dumb_buffer(self.db) { eprintln!("destroy dumb buffer: {error}"); }
    }
}

pub(crate) type OutputRect = (u32, u32, u32, u32);

pub(crate) struct ScanoutBuffers {
    missed: [crate::damage::Damage; 2],
}

impl ScanoutBuffers {
    pub(crate) fn new() -> Self { Self { missed: [crate::damage::Damage::full(), crate::damage::Damage::full()] } }

    pub(crate) fn invalidate(&mut self) { *self = Self::new(); }

    pub(crate) fn copy(&mut self, back: usize, pixels: &[u8], target: &mut [u8], stride: usize, width: u32, height: u32, damage: &[OutputRect]) -> Vec<OutputRect> {
        for &(x0, y0, x1, y1) in damage {
            let rect = crate::positioner::Rect { x: x0 as i32, y: y0 as i32, width: (x1 - x0) as i32, height: (y1 - y0) as i32 };
            for missed in &mut self.missed { missed.add(rect); }
        }
        let rects = crate::damage::output_rects(&self.missed[back], width, height, 32);
        let row_bytes = width as usize * 4;
        for &(x0, y0, x1, y1) in &rects {
            for y in y0 as usize..y1 as usize {
                let start = x0 as usize * 4;
                let end = x1 as usize * 4;
                target[y * stride + start..y * stride + end].copy_from_slice(&pixels[y * row_bytes + start..y * row_bytes + end]);
            }
        }
        self.missed[back].clear();
        rects
    }
}

pub struct DrmOutput {
    card: std::sync::Arc<Card>,
    buffers: [ScanoutBuffer; 2],
    front: usize,
    crtc: drm::control::crtc::Handle,
    shown: (connector::Handle, connector::State, drm::control::Mode),
    socket: Socket,
    width: u32,
    height: u32,
    mode_path: &'static str,
    in_flight: Option<InFlight>,
    scanout: ScanoutBuffers,
}

struct InFlight {
    back: usize,
    deadline: std::time::Instant,
}

impl InFlight {
    /// The event that completes this flip, if it has arrived. Fails once the deadline passes without one.
    fn poll(&self, card: &Card, crtc: drm::control::crtc::Handle) -> Result<Option<drm::control::PageFlipEvent>, String> {
        for event in card.receive_flip_events().map_err(|error| format!("page flip events: {error}"))? {
            if let drm::control::Event::PageFlip(event) = event {
                if event.crtc != crtc { return Err("page flip on unexpected crtc".into()); }
                return Ok(Some(event));
            }
        }
        if std::time::Instant::now() >= self.deadline { return Err("page flip timed out".into()); }
        Ok(None)
    }
}

impl AsFd for DrmOutput {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.card.as_fd()
    }
}

fn select_compatible_crtc(
    card: &Card,
    res: &drm::control::ResourceHandles,
    con: &connector::Info,
) -> Result<drm::control::crtc::Handle, String> {
    if let Some(enc_handle) = con.current_encoder() {
        if let Ok(enc) = card.get_encoder(enc_handle) {
            if let Some(crtc) = enc.crtc() {
                if res.crtcs().contains(&crtc) {
                    return Ok(crtc);
                }
            }
        }
    }
    for enc_handle in con.encoders() {
        if let Ok(enc) = card.get_encoder(*enc_handle) {
            let compatible = res.filter_crtcs(enc.possible_crtcs());
            if let Some(crtc) = compatible.into_iter().find(|crtc| res.crtcs().contains(crtc)) {
                return Ok(crtc);
            }
        }
    }
    res.crtcs()
        .first()
        .copied()
        .inspect(|_| eprintln!("TINYLAND_CRTC_FALLBACK using first resource crtc"))
        .ok_or_else(|| "no crtc".to_string())
}

/// Which display to use, for [`DrmOutput::open`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// At the start: one with at least this many pixels, connected if there is any.
    First { width: u32, height: u32 },
    /// Later: one that is connected now, whatever its size.
    Connected,
    /// Later, where nothing was connected at the start either: as then, but of any size.
    Any,
}

/// The socket of a display. It keeps its name when the kernel gives it another number.
pub(crate) type Socket = (connector::Interface, u32);

/// The display to use of those with a socket, a state and a mode: one that is connected, or else may be, or else `any`.
/// Of several it is the one that the session `used` first, so that plugging in another one does not move the session.
fn pick(displays: &[(Socket, connector::State, bool)], any: bool, used: &[Socket]) -> Option<usize> {
    let rank = |socket| used.iter().position(|known| *known == socket).unwrap_or(used.len());
    let find = |wanted| displays.iter().enumerate()
        .filter(|(_, (_, state, mode))| *state == wanted && *mode)
        .min_by_key(|(_, (socket, ..))| rank(*socket)).map(|(index, _)| index);
    find(connector::State::Connected)
        .or_else(|| find(connector::State::Unknown))
        .or_else(|| find(connector::State::Disconnected).filter(|_| any))
}

fn socket(con: &connector::Info) -> Socket { (con.interface(), con.interface_id()) }

/// The connector to use, and its first mode, which is the one it prefers.
fn pick_connector(card: &Card, res: &drm::control::ResourceHandles, choice: Pick, used: &[Socket]) -> Result<(connector::Info, drm::control::Mode), String> {
    let look = |probe: bool, any: bool| {
        let mut connectors: Vec<connector::Info> = res.connectors().iter().flat_map(|handle| card.get_connector(*handle, probe)).collect();
        let displays: Vec<_> = connectors.iter().map(|con| (socket(con), con.state(), !con.modes().is_empty())).collect();
        pick(&displays, any, used).map(|index| connectors.swap_remove(index))
    };
    // The kernel usually knows the displays at the start. After a change it has to look again, which takes a while.
    let known = if matches!(choice, Pick::First { .. }) { look(false, false) } else { None };
    let connector = known.or_else(|| look(true, choice != Pick::Connected))
        .ok_or_else(|| format!("no display with a mode among {} connectors", res.connectors().len()))?;
    let mode = connector.modes()[0];
    Ok((connector, mode))
}

impl DrmOutput {
    pub(crate) fn open(device: &Path, choice: Pick, used: &[Socket]) -> Result<Self, String> {
        let file = File::options().read(true).write(true).open(device).map_err(|e| format!("open {}: {e}", device.display()))?;
        Self::open_from_file(file, choice, used, Some(device.display().to_string()))
    }

    pub(crate) fn open_from_file(
        file: File,
        choice: Pick,
        used: &[Socket],
        origin: Option<String>,
    ) -> Result<Self, String> {
        let card = std::sync::Arc::new(Card::adopt(file).map_err(|e| format!("adopt display: {e}"))?);
        if let Err(error) = card.set_client_capability(drm::ClientCapability::UniversalPlanes, true) {
            if !atomic_unsupported(AtomicStage::Capability, &error) { return Err(format!("universal planes: {error}")); }
        }
        let atomic_ok = match card.set_client_capability(drm::ClientCapability::Atomic, true) {
            Ok(()) => true,
            Err(error) if atomic_unsupported(AtomicStage::Capability, &error) => {
                eprintln!("TINYLAND_ATOMIC_UNSUPPORTED capability: {error}");
                false
            }
            Err(error) => return Err(format!("atomic capability: {error}")),
        };

        let res = card
            .resource_handles()
            .map_err(|e| format!("resource handles: {e}"))?;
        let (con, mode) = pick_connector(&card, &res, choice, used)?;
        if con.state() != connector::State::Connected {
            eprintln!("TINYLAND_CONNECTOR_FALLBACK no connected connector, using one that is {:?}", con.state());
        }
        let con_handle = con.handle();
        let (mw, mh) = mode.size();
        log::info!("drm connector {:?} mode {mw}x{mh}", con.handle());
        let (w, h): (u32, u32) = (mw.into(), mh.into());
        if let Pick::First { width, height } = choice {
            if w < width || h < height {
                return Err(format!("mode {w}x{h} smaller than requested {width}x{height}"));
            }
        }

        let crtc = select_compatible_crtc(card.as_ref(), &res, &con)?;
        eprintln!("TINYLAND_CRTC_SELECTED connector={con_handle:?} crtc={crtc:?}");
        let front = ScanoutBuffer::new(card.clone(), w, h)?;
        let back = ScanoutBuffer::new(card.clone(), w, h)?;
        eprintln!("TINYLAND_SCANOUT format=XRGB8888 buffers=2 size={w}x{h}");
        let mut out = DrmOutput {
            card, buffers: [front, back], front: 0, crtc, shown: (con_handle, con.state(), mode), socket: socket(&con),
            width: w, height: h, mode_path: "unset", in_flight: None, scanout: ScanoutBuffers::new(),
        };
        if let Some(origin) = origin {
            eprintln!("TINYLAND_DRM_ORIGIN {origin}");
        }
        out.turn_off_others(&res, con_handle);
        out.modeset(&mode, con_handle, atomic_ok)?;
        Ok(out)
    }

    /// Turns off what the console or an earlier session left on other displays. It would stay there for good, and a
    /// display that still uses the chosen CRTC can keep this one from getting its mode.
    fn turn_off_others(&self, res: &drm::control::ResourceHandles, chosen: connector::Handle) {
        for handle in res.connectors().iter().filter(|handle| **handle != chosen) {
            let encoder = self.card.get_connector(*handle, false).ok().and_then(|con| con.current_encoder());
            let Some(crtc) = encoder.and_then(|encoder| self.card.get_encoder(encoder).ok()?.crtc()) else { continue };
            match self.card.set_crtc(crtc, None, (0, 0), &[], None) {
                Ok(()) => eprintln!("TINYLAND_DISPLAY_OFF connector={handle:?}"),
                Err(error) => eprintln!("TINYLAND_DISPLAY_OFF_FAILED connector={handle:?} {error}"),
            }
        }
    }

    fn modeset(
        &mut self,
        mode: &drm::control::Mode,
        con: connector::Handle,
        atomic_ok: bool,
    ) -> Result<(), String> {
        if atomic_ok {
            match self.atomic_modeset(mode, con) {
                Ok(()) => {
                    self.mode_path = "atomic";
                    log::info!("drm modeset path=atomic");
                    return Ok(());
                }
                Err(error) if atomic_unsupported(AtomicStage::Commit, &error.source) => {
                    eprintln!("TINYLAND_ATOMIC_UNSUPPORTED {error}");
                }
                Err(error) => return Err(format!("atomic modeset: {error}")),
            }
        }
        let crtc_h = self.crtc;
        self.card
            .set_crtc(crtc_h, Some(self.buffers[self.front].fb), (0, 0), &[con], Some(*mode))
            .map_err(|e| format!("legacy set_crtc: {e}"))?;
        self.mode_path = "legacy";
        log::info!("drm modeset path=legacy");
        Ok(())
    }

    fn atomic_modeset(
        &self,
        mode: &drm::control::Mode,
        con: connector::Handle,
    ) -> Result<(), AtomicError> {
        use drm::control::{atomic, property};
        let res = self
            .card
            .resource_handles()
            .map_err(|error| AtomicError::new("resources", error))?;
        let crtc_h = self.crtc;
        let planes = self.card.plane_handles().map_err(|error| AtomicError::new("planes", error))?;
        let mut primary: Option<drm::control::plane::Handle> = None;
        for p in &planes {
            let info = self
                .card
                .get_plane(*p)
                .map_err(|error| AtomicError::new("plane info", error))?;
            if !res.filter_crtcs(info.possible_crtcs()).contains(&crtc_h) {
                continue;
            }
            let props = self
                .card
                .get_properties(*p)
                .map_err(|error| AtomicError::new("plane props", error))?;
            let mut is_primary = false;
            for (id, val) in props.iter() {
                let pinfo = self
                    .card
                    .get_property(*id)
                    .map_err(|error| AtomicError::new("prop info", error))?;
                if pinfo.name().to_str().map(|x| x == "type").unwrap_or(false)
                    && *val == drm::control::PlaneType::Primary as u64
                {
                    is_primary = true;
                }
            }
            if is_primary {
                primary = Some(*p);
                break;
            }
        }
        let plane = primary.ok_or_else(|| AtomicError::new("plane", std::io::Error::other("no primary plane for crtc")))?;
        let con_props = self
            .card
            .get_properties(con)
            .map_err(|error| AtomicError::new("con props", error))?
            .as_hashmap(self.card.as_ref())
            .map_err(|error| AtomicError::new("con props map", error))?;
        let crtc_props = self
            .card
            .get_properties(crtc_h)
            .map_err(|error| AtomicError::new("crtc props", error))?
            .as_hashmap(self.card.as_ref())
            .map_err(|error| AtomicError::new("crtc props map", error))?;
        let plane_props = self
            .card
            .get_properties(plane)
            .map_err(|error| AtomicError::new("plane props", error))?
            .as_hashmap(self.card.as_ref())
            .map_err(|error| AtomicError::new("plane props map", error))?;
        let blob = self
            .card
            .create_property_blob(mode)
            .map_err(|error| AtomicError::new("blob", error))?;
        let mut req = atomic::AtomicModeReq::new();
        req.add_property(
            con,
            con_props.get("CRTC_ID").ok_or_else(|| AtomicError::new("atomic property CRTC_ID", std::io::Error::other("missing property")))?.handle(),
            property::Value::CRTC(Some(crtc_h)),
        );
        req.add_property(crtc_h, crtc_props.get("MODE_ID").ok_or_else(|| AtomicError::new("atomic property MODE_ID", std::io::Error::other("missing property")))?.handle(), blob);
        req.add_property(
            crtc_h,
            crtc_props.get("ACTIVE").ok_or_else(|| AtomicError::new("atomic property ACTIVE", std::io::Error::other("missing property")))?.handle(),
            property::Value::Boolean(true),
        );
        req.add_property(
            plane,
            plane_props.get("FB_ID").ok_or_else(|| AtomicError::new("atomic property FB_ID", std::io::Error::other("missing property")))?.handle(),
            property::Value::Framebuffer(Some(self.buffers[self.front].fb)),
        );
        req.add_property(
            plane,
            plane_props.get("CRTC_ID").ok_or_else(|| AtomicError::new("atomic property CRTC_ID", std::io::Error::other("missing property")))?.handle(),
            property::Value::CRTC(Some(crtc_h)),
        );
        req.add_property(plane, plane_props.get("SRC_X").ok_or_else(|| AtomicError::new("atomic property SRC_X", std::io::Error::other("missing property")))?.handle(), property::Value::UnsignedRange(0));
        req.add_property(plane, plane_props.get("SRC_Y").ok_or_else(|| AtomicError::new("atomic property SRC_Y", std::io::Error::other("missing property")))?.handle(), property::Value::UnsignedRange(0));
        let (mw, mh) = mode.size();
        req.add_property(
            plane,
            plane_props.get("SRC_W").ok_or_else(|| AtomicError::new("atomic property SRC_W", std::io::Error::other("missing property")))?.handle(),
            property::Value::UnsignedRange((mw as u64) << 16),
        );
        req.add_property(
            plane,
            plane_props.get("SRC_H").ok_or_else(|| AtomicError::new("atomic property SRC_H", std::io::Error::other("missing property")))?.handle(),
            property::Value::UnsignedRange((mh as u64) << 16),
        );
        req.add_property(
            plane,
            plane_props.get("CRTC_X").ok_or_else(|| AtomicError::new("atomic property CRTC_X", std::io::Error::other("missing property")))?.handle(),
            property::Value::SignedRange(0),
        );
        req.add_property(
            plane,
            plane_props.get("CRTC_Y").ok_or_else(|| AtomicError::new("atomic property CRTC_Y", std::io::Error::other("missing property")))?.handle(),
            property::Value::SignedRange(0),
        );
        req.add_property(
            plane,
            plane_props.get("CRTC_W").ok_or_else(|| AtomicError::new("atomic property CRTC_W", std::io::Error::other("missing property")))?.handle(),
            property::Value::UnsignedRange(mw as u64),
        );
        req.add_property(
            plane,
            plane_props.get("CRTC_H").ok_or_else(|| AtomicError::new("atomic property CRTC_H", std::io::Error::other("missing property")))?.handle(),
            property::Value::UnsignedRange(mh as u64),
        );
        self.card
            .atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req)
            .map_err(|error| AtomicError::new("atomic commit", error))?;
        Ok(())
    }

    /// Whether opening the display again would lead to the same one in the same mode.
    pub(crate) fn is_current(&self, choice: Pick, used: &[Socket]) -> bool {
        let picked = self.card.resource_handles().map_err(|error| error.to_string()).and_then(|res| pick_connector(&self.card, &res, choice, used));
        picked.is_ok_and(|(con, mode)| (con.handle(), con.state(), mode) == self.shown)
    }

    /// Whether the display it shows on was not connected as far as the kernel knew.
    pub(crate) fn is_a_guess(&self) -> bool {
        self.shown.1 == connector::State::Disconnected
    }

    pub(crate) fn socket(&self) -> Socket { self.socket }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn mode_path(&self) -> &str {
        self.mode_path
    }

    pub fn dev_id(&self) -> Option<u64> {
        use std::os::unix::fs::MetadataExt;
        self.card.0.metadata().ok().map(|meta| meta.rdev())
    }

    pub fn fill_solid(&mut self, r: u8, g: u8, b: u8) -> Result<u32, String> {
        let mut pixels = vec![0; self.width as usize * self.height as usize * 4];
        for pixel in pixels.chunks_exact_mut(4) { pixel.copy_from_slice(&[b, g, r, 255]); }
        self.present_pixels(&pixels, self.width, self.height)
    }

    pub fn has_pending_flip(&self) -> bool {
        self.in_flight.is_some()
    }

    pub fn flip_deadline(&self) -> Option<std::time::Instant> {
        self.in_flight.as_ref().map(|flight| flight.deadline)
    }

    pub fn queue_present(&mut self, pixels: &[u8], width: u32, height: u32, damage: &[OutputRect]) -> Result<(), String> {
        if self.in_flight.is_some() {
            return Err("page flip already pending".into());
        }
        if (width, height) != self.size() || pixels.len() != width as usize * height as usize * 4 {
            return Err("presentation must cover the complete output".into());
        }
        if damage.iter().any(|&(x0, y0, x1, y1)| x0 > x1 || y0 > y1 || x1 > width || y1 > height) {
            return Err("invalid presentation damage".into());
        }
        let back = 1 - self.front;
        let buffer = &mut self.buffers[back];
        let stride = buffer.db.pitch() as usize;
        let result = (|| {
            let copied = self.scanout.copy(back, pixels, &mut buffer.map, stride, width, height, damage);
            let rects: Vec<_> = copied.iter().map(|&(x0, y0, x1, y1)| drm::control::ClipRect::new(x0 as u16, y0 as u16, x1 as u16, y1 as u16)).collect();
            if !rects.is_empty() {
                self.card.dirty_framebuffer(buffer.fb, &rects).map_err(|error| format!("dirty framebuffer: {error}"))?;
            }
            self.card.page_flip(self.crtc, buffer.fb, drm::control::PageFlipFlags::EVENT, None)
                .map_err(|error| format!("queue page flip: {error}"))?;
            Ok::<(), String>(())
        })();
        if let Err(error) = result { self.scanout.invalidate(); return Err(error); }
        self.in_flight = Some(InFlight { back, deadline: std::time::Instant::now() + std::time::Duration::from_secs(2) });
        Ok(())
    }

    pub fn poll_flip(&mut self) -> Result<Option<u32>, String> {
        let Some(flight) = &self.in_flight else { return Ok(None) };
        let event = flight.poll(&self.card, self.crtc).inspect_err(|_| self.scanout.invalidate())?;
        let Some(event) = event else { return Ok(None) };
        self.front = flight.back;
        self.in_flight = None;
        eprintln!("TINYLAND_PRESENTED sequence={} time_ms={} path={}", event.frame, event.duration.as_millis(), self.mode_path);
        Ok(Some(event.duration.as_millis() as u32))
    }

    pub fn present_pixels(&mut self, pixels: &[u8], width: u32, height: u32) -> Result<u32, String> {
        self.queue_present(pixels, width, height, &[(0, 0, width, height)])?;
        let deadline = self.flip_deadline().ok_or("page flip timed out")?;
        loop {
            let timeout = deadline.checked_duration_since(std::time::Instant::now()).ok_or_else(|| { self.scanout.invalidate(); "page flip timed out" })?;
            let timeout = rustix::time::Timespec::try_from(timeout).map_err(|error| format!("page flip timeout: {error}"))?;
            let mut fds = [rustix::event::PollFd::new(self.card.as_ref(), rustix::event::PollFlags::IN)];
            rustix::event::poll(&mut fds, Some(&timeout)).map_err(|error| { self.scanout.invalidate(); format!("page flip poll: {error}") })?;
            if !fds[0].revents().contains(rustix::event::PollFlags::IN) {
                self.scanout.invalidate();
                return Err("page flip timed out or device disconnected".into());
            }
            if let Some(time) = self.poll_flip()? {
                return Ok(time);
            }
        }
    }
}

pub fn drm_proof(device: &Path, width: u32, height: u32, shutdown: &crate::shutdown::Shutdown) -> i32 {
    match DrmOutput::open(device, Pick::First { width, height }, &[]) {
        Ok(mut out) => {
            let (w, h) = out.size();
            if out.fill_solid(0x1A, 0x99, 0xCC).is_err() {
                eprintln!("drm-proof: fill failed");
                return 1;
            }
            println!("DRM_PROOF_OK size={w}x{h} path={}", out.mode_path());
            while shutdown.signal().is_none() {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            0
        }
        Err(e) => {
            eprintln!("drm-proof failed: {e}");
            1
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connected_display_with_a_mode_comes_first() {
        use connector::State::{Connected, Disconnected, Unknown};
        for (displays, connected, any) in [
            (&[(Disconnected, true), (Unknown, true), (Connected, false), (Connected, true)][..], Some(3), Some(3)),
            (&[(Disconnected, true), (Connected, false), (Unknown, true)], Some(2), Some(2)),
            (&[(Disconnected, false), (Disconnected, true)], None, Some(1)),
            (&[(Disconnected, false), (Unknown, false), (Connected, false)], None, None),
            (&[], None, None),
        ] {
            let displays: Vec<_> = displays.iter().zip(1..).map(|((state, mode), id)| ((connector::Interface::HDMIA, id), *state, *mode)).collect();
            assert_eq!((pick(&displays, false, &[]), pick(&displays, true, &[])), (connected, any), "{displays:?}");
        }
    }

    #[test]
    fn another_display_does_not_take_the_session_away() {
        use connector::{Interface::{DisplayPort, EmbeddedDisplayPort, HDMIA}, State::{Connected, Disconnected, Unknown}};
        let (laptop, first, second, other) = ((EmbeddedDisplayPort, 1), (DisplayPort, 1), (HDMIA, 1), (HDMIA, 2));
        let picked = |connected: &[Socket], used: &[Socket]| {
            let displays = [laptop, first, second, other].map(|socket| (socket, if connected.contains(&socket) { Connected } else { Disconnected }, true));
            pick(&displays, false, used).map(|index| displays[index].0)
        };
        assert_eq!(picked(&[first, second], &[]), Some(first), "none was used yet");
        assert_eq!(picked(&[first, second], &[second]), Some(second), "one was plugged in beside the one in use");
        assert_eq!(picked(&[first], &[second]), Some(first), "the one in use went away");
        assert_eq!(picked(&[first, second], &[second, first]), Some(second), "it came back");
        assert_eq!(picked(&[first, other], &[second, other]), Some(other), "one was plugged in while it is away");
        assert_eq!(picked(&[], &[second]), None);
        let displays = [(first, Unknown, true), (second, Connected, false), (other, Connected, true)];
        assert_eq!(pick(&displays, true, &[first, second]), Some(2), "one that is there and has a mode comes before one that was used");
    }

    #[test]
    fn sparse_scanout_repairs_each_buffer() {
        let (width, height) = (1280, 800);
        let mut model = ScanoutBuffers::new();
        let mut pixels = vec![0; width * height * 4];
        let mut buffers = [pixels.clone(), pixels.clone()];
        for back in [1, 0] {
            model.copy(back, &pixels, &mut buffers[back], width * 4, width as u32, height as u32, &[]);
        }
        let first: OutputRect = (10, 20, 26, 36);
        for y in first.1..first.3 { for x in first.0..first.2 { pixels[(y as usize * width + x as usize) * 4] = 1; } }
        assert_eq!(model.copy(1, &pixels, &mut buffers[1], width * 4, width as u32, height as u32, &[first]), vec![first]);
        let second: OutputRect = (100, 120, 116, 136);
        for y in second.1..second.3 { for x in second.0..second.2 { pixels[(y as usize * width + x as usize) * 4] = 2; } }
        assert_eq!(model.copy(0, &pixels, &mut buffers[0], width * 4, width as u32, height as u32, &[second]), vec![first, second]);
        assert_eq!(buffers[0], pixels);
    }

    #[test]
    fn differential_scanout_with_delays_and_failed_flips() {
        let (width, height, stride) = (43usize, 29usize, 43usize * 4 + 12);
        let mut model = ScanoutBuffers::new();
        let mut pixels = vec![0; width * height * 4];
        let mut buffers = [vec![0; stride * height], vec![0; stride * height]];
        let mut front = 0;
        let mut pending = Vec::new();
        let mut seed = 0x7f4a7c15u32;
        for step in 0..1200 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let x = (seed as usize >> 8) % width;
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let y = (seed as usize >> 8) % height;
            let x1 = (x + 1 + (seed as usize % 6)).min(width);
            let y1 = (y + 1 + ((seed >> 4) as usize % 6)).min(height);
            for row in y..y1 { for col in x..x1 {
                pixels[(row * width + col) * 4..(row * width + col + 1) * 4].copy_from_slice(&seed.to_le_bytes());
            } }
            pending.push((x as u32, y as u32, x1 as u32, y1 as u32));
            if step % 5 == 0 { continue; }
            let back = 1 - front;
            model.copy(back, &pixels, &mut buffers[back], stride, width as u32, height as u32, &pending);
            pending.clear();
            if step % 17 == 0 { model.invalidate(); continue; }
            front = back;
            for row in 0..height {
                assert_eq!(&buffers[front][row * stride..row * stride + width * 4], &pixels[row * width * 4..(row + 1) * width * 4], "step {step}, row {row}");
            }
        }
    }

    #[test]
    fn nonblocking_page_flip_poll_waits_for_an_event() {
        use std::io::Write;
        use std::os::fd::OwnedFd;
        use std::os::unix::net::UnixStream;

        let (reader, mut writer) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let card = Card(File::from(OwnedFd::from(reader)));
        assert_eq!(card.receive_flip_events().unwrap().count(), 0);
        let event: Vec<u8> = [2u32, 32, 0, 0, 1, 0, 7, 39].into_iter().flat_map(u32::to_ne_bytes).collect();
        writer.write_all(&event).unwrap();
        let events: Vec<_> = card.receive_flip_events().unwrap().collect();
        assert_eq!(events.len(), 1);
        let drm::control::Event::PageFlip(event) = &events[0] else { panic!("expected page flip") };
        assert_eq!(event.frame, 7);
        assert_eq!(u32::from(event.crtc), 39);
        let invalid = Card(File::open(".").unwrap());
        assert_eq!(invalid.receive_flip_events().err().unwrap().kind(), std::io::ErrorKind::IsADirectory);
    }

    /// Runs `work` on another thread, so that a read that blocks fails the test instead of hanging it.
    fn within<T: Send + 'static>(limit: std::time::Duration, work: impl FnOnce() -> T + Send + 'static) -> T {
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(work()));
        result.recv_timeout(limit).expect("the read blocked")
    }

    /// A display that never sends an event, as a blocking descriptor. The writer keeps it from reading as closed.
    fn silent_card() -> (Card, std::os::unix::net::UnixStream) {
        let (reader, writer) = std::os::unix::net::UnixStream::pair().unwrap();
        (Card::adopt(File::from(std::os::fd::OwnedFd::from(reader))).unwrap(), writer)
    }

    #[test]
    fn an_adopted_display_without_events_never_blocks_a_read() {
        let (card, _writer) = silent_card();
        let events = within(std::time::Duration::from_secs(5), move || card.receive_flip_events().map(Iterator::count));
        assert_eq!(events.unwrap(), 0);
    }

    #[test]
    fn unrelated_wakeups_do_not_postpone_a_missing_flip() {
        use std::time::{Duration, Instant};
        let (card, _writer) = silent_card();
        let crtc = drm::control::from_u32(39).unwrap();
        let start = Instant::now();
        let flight = InFlight { back: 1, deadline: start + Duration::from_millis(200) };
        let (error, wakeups) = within(Duration::from_secs(5), move || {
            let mut wakeups = 0;
            loop {
                match flight.poll(&card, crtc) {
                    Ok(None) => wakeups += 1,
                    Ok(Some(_)) => panic!("no flip was sent"),
                    Err(error) => return (error, wakeups),
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        assert_eq!(error, "page flip timed out");
        assert!(wakeups > 1, "the deadline has to pass between wakeups");
        assert!(start.elapsed() >= Duration::from_millis(200));
    }

    #[test]
    fn only_unsupported_atomic_failures_allow_legacy_fallback() {
        for errno in [38, 95] {
            assert!(atomic_unsupported(AtomicStage::Capability, &std::io::Error::from_raw_os_error(errno)));
            assert!(atomic_unsupported(AtomicStage::Commit, &std::io::Error::from_raw_os_error(errno)));
        }
        assert!(atomic_unsupported(AtomicStage::Capability, &std::io::Error::from_raw_os_error(22)));
        for errno in [1, 5, 12, 13, 19, 22] {
            assert!(!atomic_unsupported(AtomicStage::Commit, &std::io::Error::from_raw_os_error(errno)));
        }
        assert!(!atomic_unsupported(AtomicStage::Capability, &std::io::Error::from_raw_os_error(13)));
    }
}
