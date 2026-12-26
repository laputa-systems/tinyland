use crate::input::{self, HeldInput, InputDevice, InputEvent, InputId, Keyboard, NodeId, NodeWatch, PointerFrame, Released, SeatData, Touchpads};
use crate::output::DrmOutput;
use crate::seat::Session;
use crate::selection::SelectionState;
use crate::config::DesktopConfig;
use crate::damage::{intersect, Damage};
use crate::dmabuf::{DmabufBufferData, DmabufParams};
use crate::positioner::{Positioner, Rect};
use crate::shell::{Managed, PopupData, ToplevelData, XdgSurfaceData};
use crate::shm::{self, ShmBufferData, ShmFormat, ShmPoolData};
use crate::surface::{SurfaceData, SurfaceUpdate};
use crate::touchpad::Touchpad;
use std::collections::HashMap;
use std::fs::File;
use std::os::unix::io::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_v1;
use wayland_protocols::xdg::shell::server::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_server::backend::{ClientData, ClientId, ObjectId};
use wayland_server::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device_manager, wl_output, wl_seat, wl_shm,
    wl_subcompositor,
};
use wayland_server::{Client, Display, DisplayHandle, ListeningSocket, Resource};

use children::Children;
use desktop::{Desktop, Drawn, ARROW_SIZE};
use gestures::Gestures;
use relay::Relay;
use touchpad::FingerScroll;

struct UdsClientData;

impl ClientData for UdsClientData {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, reason: wayland_server::backend::DisconnectReason) {
        eprintln!("TINYLAND_CLIENT_DISCONNECTED {reason:?}");
    }
}

/// The socket new clients connect to, and those that have.
struct ClientSocket {
    socket: ListeningSocket,
    relays: Vec<(ClientId, Relay)>,
    /// Made before the next connection is taken, so that one that would lack a relay is not taken.
    pair: Option<(UnixStream, UnixStream)>,
    /// Set after a failed accept, to leave the socket out of the polls instead of spinning on it.
    resting: bool,
}

impl ClientSocket {
    fn bind(name: &str) -> Result<Self, wayland_server::BindError> {
        Ok(ClientSocket { socket: ListeningSocket::bind(name)?, relays: Vec::new(), pair: None, resting: false })
    }

    fn poll_fds(&self) -> impl Iterator<Item = rustix::event::PollFd<'_>> {
        let new = (!self.resting).then(|| rustix::event::PollFd::new(&self.socket, rustix::event::PollFlags::IN));
        new.into_iter().chain(self.relays.iter().filter_map(|(_, relay)| relay.poll_fd()))
    }

    /// When to come back for what a relay still holds, if one does.
    fn wake(&self) -> Option<std::time::Duration> {
        self.relays.iter().filter_map(|(_, relay)| relay.wake()).min()
    }

    /// Takes one connection. The pair stays for the next if nobody waits, and is given up when descriptors run out.
    fn take(&mut self) -> std::io::Result<Option<(UnixStream, UnixStream, UnixStream)>> {
        let pair = self.pair.take().map_or_else(UnixStream::pair, Ok)?;
        let Some(client) = self.socket.accept()? else {
            self.pair = Some(pair);
            return Ok(None);
        };
        Ok(Some((client, pair.0, pair.1)))
    }

    /// Takes the connections that wait. One that cannot be taken, for want of a descriptor, waits for a later turn.
    fn accept(&mut self, dh: &mut DisplayHandle) {
        loop {
            match self.take() {
                Ok(Some((client, ours, library))) => match dh.insert_client(library, Arc::new(UdsClientData)) {
                    Ok(inserted) => self.relays.push((inserted.id(), Relay::new(client, ours))),
                    Err(error) => eprintln!("insert client failed: {error}"),
                },
                Ok(None) => {
                    self.resting = false;
                    return;
                }
                Err(error) => {
                    if !self.resting {
                        eprintln!("accept failed: {error}");
                    }
                    self.resting = true;
                    return;
                }
            }
        }
    }

    fn dispatch(&mut self, display: &mut Display<State>, state: &mut State) -> std::io::Result<usize> {
        serve(&mut self.relays, display, state)
    }

    /// Sends the clients everything they can take, and drops those that the library has disconnected.
    fn flush(&mut self, display: &mut Display<State>) -> std::io::Result<()> {
        let now = std::time::Instant::now();
        loop {
            display.flush_clients()?;
            self.relays.retain_mut(|(_, relay)| relay.pass_events(now));
            // The library may hold more than fits between it and the relays at once.
            if !self.relays.iter().any(|(_, relay)| relay.passed()) {
                return Ok(());
            }
        }
    }
}

/// Serves each client in turn, for a bounded number of bytes and a bounded time. Returns how many requests that were.
fn serve(relays: &mut [(ClientId, Relay)], display: &mut Display<State>, state: &mut State) -> std::io::Result<usize> {
    let mut served = 0;
    for (client, relay) in relays {
        let start = std::time::Instant::now();
        relay.take_requests();
        while relay.pass_part() {
            // An error is the end of this client, or a request whose rest has yet to come.
            served += display.backend().dispatch_single_client(state, client.clone()).unwrap_or(0);
            if start.elapsed() >= relay::MAX_TIME {
                break;
            }
        }
    }
    // The library learns here which clients have closed their side.
    Ok(served + display.dispatch_clients(state)?)
}

fn new_display() -> Result<Display<State>, String> {
    let display = Display::new().map_err(|error| error.to_string())?;
    display.handle().set_default_max_buffer_size(MAX_UNREAD_BYTES);
    Ok(display)
}

struct SubmittedFrame {
    callbacks: Vec<(ObjectId, wl_callback::WlCallback)>,
}

struct PendingDmabufCommit {
    buffer: wl_buffer::WlBuffer,
    dmabuf: DmabufBufferData,
    damage: Damage,
    callbacks: Vec<wl_callback::WlCallback>,
    input_region: Option<Option<crate::surface::Region>>,
    pending_stacking: Option<Vec<ObjectId>>,
}

#[derive(Clone, Debug, PartialEq)]
enum Paint {
    Surface(ObjectId),
    Fill([u8; 3]),
    Arrow,
}

#[derive(Clone, Debug, PartialEq)]
struct SceneItem {
    paint: Paint,
    at: Rect,
    clip: Option<Rect>,
}

impl SceneItem {
    fn extent(&self) -> Rect {
        self.clip.map_or(self.at, |clip| intersect(self.at, clip))
    }

    /// Whether both draw the same thing, though perhaps elsewhere or in another color.
    fn matches(&self, other: &Self) -> bool {
        match (&self.paint, &other.paint) {
            (Paint::Surface(a), Paint::Surface(b)) => a == b,
            (Paint::Fill(_), Paint::Fill(_)) | (Paint::Arrow, Paint::Arrow) => true,
            _ => false,
        }
    }
}

pub struct State {
    dh: DisplayHandle,
    out_size: (u32, u32),
    serial: u32,
    keyboard: Keyboard,
    surfaces: HashMap<ObjectId, SurfaceData>,
    toplevels: HashMap<ObjectId, ToplevelData>,
    xdg_surfaces: HashMap<ObjectId, XdgSurfaceData>,
    subsurfaces: HashMap<ObjectId, ObjectId>,
    pools: HashMap<ObjectId, ShmPoolData>,
    buffers: HashMap<ObjectId, (wl_buffer::WlBuffer, ShmBufferData)>,
    dmabuf_buffers: HashMap<ObjectId, (wl_buffer::WlBuffer, DmabufBufferData)>,
    dmabuf_params: HashMap<ObjectId, DmabufParams>,
    pending_dmabufs: HashMap<ObjectId, PendingDmabufCommit>,
    dmabuf_device: Option<u64>,
    dmabuf_require_sync: bool,
    seats: Vec<SeatData>,
    outputs: Vec<(ClientId, wl_output::WlOutput)>,
    regions: HashMap<ObjectId, crate::surface::Region>,
    selection: SelectionState,
    positioners: HashMap<ObjectId, Positioner>,
    popups: Vec<PopupData>,
    pointer: PointerState,
    has_pointer: bool,
    remote_cursor: bool,
    pending_present: bool,
    submitted: Option<SubmittedFrame>,
    /// The seat is away, on another virtual terminal, and there is no output.
    suspended: bool,
    /// The output as last sent by `submit_damage`, and the scene it showed.
    framebuffer: Vec<u8>,
    framebuffer_locked: bool,
    last_scene: Option<Vec<SceneItem>>,
    desktop: Option<Desktop>,
    held: HeldInput,
    touchpads: Vec<(InputId, Touchpad)>,
    finger_scroll: Option<FingerScroll>,
    gestures: Gestures,
    mapped_logged: bool,
    active_toplevel: Option<ObjectId>,
    toplevel_order: Vec<ObjectId>,
    client_bytes: HashMap<ClientId, usize>,
    total_bytes: usize,
}

const REVOKE_SETTLE: std::time::Duration = std::time::Duration::from_millis(100);

pub const MAX_PER_CLIENT_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_CALLBACKS_PER_SURFACE: usize = 32;
pub const MAX_MIME_TYPES_PER_SOURCE: usize = 32;
pub const MAX_SURFACES_PER_CLIENT: usize = 128;
pub const MAX_TOPLEVELS_PER_CLIENT: usize = 32;
pub const MAX_BUFFERS_PER_CLIENT: usize = 64;
pub const MAX_DMABUF_PARAMS_PER_CLIENT: usize = 32;
pub const MAX_POOLS_PER_CLIENT: usize = 16;
pub const MAX_SOURCES_PER_CLIENT: usize = 32;
pub const MAX_DEVICES_PER_CLIENT: usize = 16;
/// What the library keeps for a client that does not read, beside what the sockets hold. The library's own limit of
/// 4096 bytes is reached within a second of pointer motion, and a client that is only busy would be disconnected.
pub const MAX_UNREAD_BYTES: usize = 1024 * 1024;
/// Clients destroy an offer when the next one replaces it, but one that forgets to gets another with every focus change.
pub const MAX_OFFERS_PER_CLIENT: usize = 4096;
pub const MAX_SEATS_PER_CLIENT: usize = 8;
pub const MAX_OUTPUTS_PER_CLIENT: usize = 8;
pub const MAX_REGIONS_PER_CLIENT: usize = 32;
/// Allows many simultaneous popup positioners while bounding client-owned objects.
pub const MAX_POSITIONERS_PER_CLIENT: usize = 128;
/// Allows multiple input consumers per seat while bounding client-owned objects.
pub const MAX_POINTERS_PER_SEAT: usize = 32;
/// Allows multiple input consumers per seat while bounding client-owned objects.
pub const MAX_KEYBOARDS_PER_SEAT: usize = 32;
pub const MAX_REGION_RECTS: usize = 128;
/// Output rectangles per presented frame; more are sent as their bounding box.
const MAX_OUTPUT_DAMAGE_RECTS: usize = 16;

impl State {
    fn new(dh: DisplayHandle, out_size: (u32, u32), keyboard: Keyboard) -> Self {
        Self {
        dh,
        out_size,
        serial: 0,
        keyboard,
        surfaces: HashMap::new(),
        toplevels: HashMap::new(),
        xdg_surfaces: HashMap::new(),
        subsurfaces: HashMap::new(),
        pools: HashMap::new(),
        buffers: HashMap::new(),
        dmabuf_buffers: HashMap::new(),
        dmabuf_params: HashMap::new(),
        pending_dmabufs: HashMap::new(),
        dmabuf_device: None,
        dmabuf_require_sync: true,
        seats: Vec::new(),
        outputs: Vec::new(),
        regions: HashMap::new(),
        selection: SelectionState::default(),
        positioners: HashMap::new(),
        popups: Vec::new(),
        pointer: PointerState::centered(out_size),
        has_pointer: false,
        remote_cursor: false,
        pending_present: false,
        submitted: None,
        suspended: false,
        framebuffer: Vec::new(),
        framebuffer_locked: false,
        last_scene: None,
        desktop: None,
        held: HeldInput::default(),
        touchpads: Vec::new(),
        finger_scroll: None,
        gestures: Gestures::default(),
        mapped_logged: false,
        active_toplevel: None,
        toplevel_order: Vec::new(),
        client_bytes: HashMap::new(),
        total_bytes: 0,
        }
    }

    fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1).max(1);
        self.serial
    }

    fn surface_client_id(&self, surf_id: &ObjectId) -> Option<ClientId> {
        self.surfaces
            .get(surf_id)
            .and_then(|surface| surface.resource.client())
            .map(|client| client.id())
    }

    fn current_bytes(&self, surf_id: &ObjectId) -> usize {
        self.surfaces
            .get(surf_id)
            .and_then(|surface| surface.pixels.as_ref())
            .map(|pixels| pixels.bytes.len())
            .unwrap_or(0)
    }

    fn cached_bytes(&self, surf_id: &ObjectId) -> usize {
        self.surfaces
            .get(surf_id)
            .and_then(|surface| surface.cached.as_ref())
            .and_then(|cached| cached.pixels.as_ref())
            .and_then(|pixels| pixels.as_ref())
            .map(|pixels| pixels.bytes.len())
            .unwrap_or(0)
    }

    fn charge_bytes(&mut self, client: ClientId, bytes: usize) -> Result<(), String> {
        let current = self.client_bytes.get(&client).copied().unwrap_or(0);
        if current.saturating_add(bytes) > MAX_PER_CLIENT_BYTES {
            return Err("client exceeds per-client memory budget".into());
        }
        if self.total_bytes.saturating_add(bytes) > MAX_TOTAL_BYTES {
            return Err("compositor exceeds global memory budget".into());
        }
        self.client_bytes.insert(client, current + bytes);
        self.total_bytes += bytes;
        Ok(())
    }

    fn release_bytes(&mut self, client: ClientId, bytes: usize) {
        if let Some(current) = self.client_bytes.get_mut(&client) {
            *current = current.saturating_sub(bytes);
            if *current == 0 {
                self.client_bytes.remove(&client);
            }
        }
        self.total_bytes = self.total_bytes.saturating_sub(bytes);
    }

    fn count_client_surfaces(&self, client: &ClientId) -> usize {
        self.surfaces
            .keys()
            .filter(|id| {
                self.dh
                    .get_client((*id).clone())
                    .map(|c| c.id() == *client)
                    .unwrap_or(false)
            })
            .count()
    }

    fn count_client_toplevels(&self, client: &ClientId) -> usize {
        self.toplevels
            .values()
            .filter(|top| {
                self.dh
                    .get_client(top.surface.clone())
                    .map(|c| c.id() == *client)
                    .unwrap_or(false)
            })
            .count()
    }

    fn count_client_buffers(&self, client: &ClientId) -> usize {
        self.buffers
            .keys()
            .chain(self.dmabuf_buffers.keys())
            .filter(|id| {
                self.dh
                    .get_client((*id).clone())
                    .map(|c| c.id() == *client)
                    .unwrap_or(false)
            })
            .count()
    }

    fn count_client_dmabuf_params(&self, client: &ClientId) -> usize {
        self.dmabuf_params
            .keys()
            .filter(|id| {
                self.dh
                    .get_client((*id).clone())
                    .map(|c| c.id() == *client)
                    .unwrap_or(false)
            })
            .count()
    }

    fn count_client_pools(&self, client: &ClientId) -> usize {
        self.pools
            .keys()
            .filter(|id| {
                self.dh
                    .get_client((*id).clone())
                    .map(|c| c.id() == *client)
                    .unwrap_or(false)
            })
            .count()
    }

    fn count_client_sources(&self, client: &Client) -> usize {
        let target = client.id();
        self.selection
            .sources
            .values()
            .filter(|source| {
                source
                    .resource
                    .client()
                    .map(|c| c.id() == target)
                    .unwrap_or(false)
            })
            .count()
    }

    fn count_client_devices(&self, client: &Client) -> usize {
        let target = client.id();
        self.selection
            .devices
            .values()
            .filter(|device| device.client().map(|c| c.id() == target).unwrap_or(false))
            .count()
    }

    fn count_client_offers(&self, client: &ClientId) -> usize {
        self.selection
            .offers
            .keys()
            .filter(|id| {
                self.dh
                    .get_client((*id).clone())
                    .map(|c| c.id() == *client)
                    .unwrap_or(false)
            })
            .count()
    }

    fn synchronized(&self, surf_id: &ObjectId) -> bool {
        let mut cursor = surf_id;
        while let Some(surface) = self.surfaces.get(cursor) {
            if surface.parent.is_some() && surface.subsurface_sync { return true; }
            match &surface.parent { Some(parent) => cursor = parent, None => break }
        }
        false
    }

    fn apply_commit(&mut self, surf_id: &ObjectId) {
        if !self.commit_window_state(surf_id) {
            return;
        }
        let (mut pending, pending_stacking) = match self.surfaces.get_mut(surf_id) {
            Some(surface) => (std::mem::take(&mut surface.pending), surface.pending_stacking.take()),
            None => return,
        };
        let attaches = matches!(pending.buffer, Some(Some(_)));
        if let Some(top_id) = self.toplevel_for_surface(surf_id) {
            let top = &self.toplevels[&top_id];
            if attaches && !top.configures.acked() {
                top.xdg_surface.post_error(xdg_surface::Error::UnconfiguredBuffer as u32, "buffer committed before configure ack");
                return;
            }
            if !top.configures.started() && !attaches {
                self.configure_toplevel(&top_id, true);
            }
        }
        if let Some(index) = self.popup_index(surf_id) {
            let popup = &self.popups[index];
            if attaches && !popup.configures.acked() {
                popup.xdg_surface.post_error(xdg_surface::Error::UnconfiguredBuffer as u32, "buffer committed before configure ack");
                return;
            }
            if !popup.configures.started() && !attaches && !popup.dismissed {
                self.configure_popup(index);
            }
        }
        let client_id = self.surface_client_id(surf_id);
        let old_cached = self.cached_bytes(surf_id);
        let old_current = self.current_bytes(surf_id);
        let is_sync = self.synchronized(surf_id);
        let current_callbacks = self.surfaces.get(surf_id).map(|s| s.callbacks.len()).unwrap_or(0);
        let cached_callbacks = self.surfaces.get(surf_id).and_then(|s| s.cached.as_ref()).map(|c| c.callbacks.len()).unwrap_or(0);
        let pending_dmabuf_callbacks = self.pending_dmabufs.get(surf_id).map(|p| p.callbacks.len()).unwrap_or(0);
        if pending.callbacks.len() + current_callbacks + cached_callbacks + pending_dmabuf_callbacks > MAX_CALLBACKS_PER_SURFACE {
            display_error::post(&self.surfaces[surf_id].resource, display_error::DisplayError::NoMemory, "too many outstanding frame callbacks");
            return;
        }
        let attached = match pending.buffer {
            Some(Some(id))
                if !self.buffers.contains_key(&id) && !self.dmabuf_buffers.contains_key(&id) =>
            {
                None
            }
            other => other,
        };
        let mut pending_stacking = pending_stacking;
        if let Some(existing) = self.pending_dmabufs.get_mut(surf_id) {
            if attached.is_none() {
                existing.callbacks.extend(pending.callbacks);
                existing.damage.merge(&pending.damage);
                if pending.input_region.is_some() {
                    existing.input_region = pending.input_region;
                }
                if pending_stacking.is_some() {
                    existing.pending_stacking = pending_stacking;
                }
                return;
            }
        }
        let mut superseded_dmabuf = false;
        if attached.is_some() {
            if let Some(old) = self.pending_dmabufs.remove(surf_id) {
                if old.buffer.is_alive() {
                    old.buffer.release();
                }
                let mut merged_callbacks = old.callbacks;
                merged_callbacks.extend(pending.callbacks);
                pending.callbacks = merged_callbacks;
                if pending.input_region.is_none() {
                    pending.input_region = old.input_region;
                }
                if pending_stacking.is_none() {
                    pending_stacking = old.pending_stacking;
                }
                pending.damage = Damage::full();
                superseded_dmabuf = true;
            }
        }
        let pixels = match attached {
            Some(Some(id)) if self.dmabuf_buffers.contains_key(&id) => {
                let (buffer, dmabuf) = self.dmabuf_buffers[&id].clone();
                let needed = (dmabuf.width as usize)
                    .checked_mul(dmabuf.height as usize)
                    .and_then(|n| n.checked_mul(4));
                let Some(needed) = needed else {
                    display_error::post(&self.surfaces[surf_id].resource, display_error::DisplayError::NoMemory, "buffer size overflow");
                    return;
                };
                if let Some(client) = client_id.clone() {
                    let old = if is_sync { old_cached } else { old_current };
                    let net = needed as isize - old as isize;
                    if net > 0
                        && (self.client_bytes.get(&client).copied().unwrap_or(0).saturating_add(net as usize) > MAX_PER_CLIENT_BYTES
                            || self.total_bytes.saturating_add(net as usize) > MAX_TOTAL_BYTES)
                    {
                        display_error::post(&self.surfaces[surf_id].resource, display_error::DisplayError::NoMemory, "client exceeds memory budget");
                        return;
                    }
                }
                match dmabuf.start_read().and_then(|()| dmabuf.fence_ready()) {
                    Ok(false) => {
                        self.pending_dmabufs.insert(
                            surf_id.clone(),
                            PendingDmabufCommit {
                                buffer,
                                dmabuf,
                                damage: if superseded_dmabuf { Damage::full() } else { pending.damage },
                                callbacks: pending.callbacks,
                                input_region: pending.input_region,
                                pending_stacking,
                            },
                        );
                        return;
                    }
                    Ok(true) => {
                        let damage = std::mem::take(&mut pending.damage);
                        match self.read_dmabuf_for_surface(surf_id, &dmabuf, damage, is_sync) {
                            Ok((pixels, damage)) => {
                                pending.damage = damage;
                                if buffer.is_alive() {
                                    buffer.release();
                                }
                                if let Some(client) = client_id.clone() {
                                    let old = if is_sync { old_cached } else { old_current };
                                    let net = pixels.bytes.len() as isize - old as isize;
                                    if net > 0 {
                                        if self.charge_bytes(client, net as usize).is_err() {
                                            display_error::post(&self.surfaces[surf_id].resource, display_error::DisplayError::NoMemory, "client exceeds memory budget");
                                            return;
                                        }
                                    } else if net < 0 {
                                        self.release_bytes(client, (-net) as usize);
                                    }
                                }
                                Some(Some(pixels))
                            }
                            Err(error) => {
                                eprintln!("TINYLAND_DMABUF_IMPORT_FAILED {error}");
                                if buffer.is_alive() {
                                    buffer.release();
                                }
                                None
                            }
                        }
                    }
                    Err(error) => {
                        eprintln!("TINYLAND_DMABUF_IMPORT_FAILED fence error: {error}");
                        if buffer.is_alive() {
                            buffer.release();
                        }
                        None
                    }
                }
            }
            Some(Some(id)) => {
                let needed = match self.buffers.get(&id) {
                    Some((_, data)) => (data.width as usize).checked_mul(data.height as usize).and_then(|n| n.checked_mul(4)),
                    None => None,
                };
                let Some((buffer, data)) = self.buffers.get(&id) else { unreachable!("destroyed buffers were filtered out above") };
                let needed = match needed {
                    Some(n) => n,
                    None => {
                        display_error::post(&self.surfaces[surf_id].resource, display_error::DisplayError::NoMemory, "buffer size overflow");
                        return;
                    }
                };
                if let Some(client) = client_id.clone() {
                    let old = if is_sync { old_cached } else { old_current };
                    let net = needed as isize - old as isize;
                    if net > 0
                        && (self.client_bytes.get(&client).copied().unwrap_or(0).saturating_add(net as usize) > MAX_PER_CLIENT_BYTES
                            || self.total_bytes.saturating_add(net as usize) > MAX_TOTAL_BYTES)
                    {
                        display_error::post(&self.surfaces[surf_id].resource, display_error::DisplayError::NoMemory, "client exceeds memory budget");
                        return;
                    }
                }
                let damage = std::mem::take(&mut pending.damage);
                let surface = self.surfaces.get_mut(surf_id).unwrap();
                let same_shape = |p: &shm::SurfacePixels| p.width == data.width as u32 && p.height == data.height as u32 && p.format == data.format;
                let base = if damage.is_full() || damage.rects().is_empty() || surface.unscaled_damage_unknown {
                    None
                } else if is_sync {
                    match surface.cached.as_mut().map(|cached| &mut cached.pixels) {
                        Some(Some(slot @ Some(_))) if slot.as_ref().is_some_and(same_shape) => slot.take().map(|p| (p, true)),
                        Some(Some(_)) => None,
                        _ => surface.pixels.as_ref().filter(|p| same_shape(p)).cloned().map(|p| (p, false)),
                    }
                } else if surface.pixels.as_ref().is_some_and(same_shape) {
                    surface.pixels.take().map(|p| (p, true))
                } else {
                    None
                };
                let read = match base {
                    Some((mut pixels, taken)) => match shm::read_rects(data, &mut pixels, damage.rects()) {
                        Ok(()) => Ok((pixels, damage)),
                        Err(error) => {
                            if taken {
                                let surface = self.surfaces.get_mut(surf_id).unwrap();
                                match surface.cached.as_mut().map(|cached| &mut cached.pixels) {
                                    Some(Some(slot)) if is_sync => *slot = Some(pixels),
                                    _ => surface.pixels = Some(pixels),
                                }
                            }
                            Err(error)
                        }
                    },
                    None => shm::read_rows(data).map(|pixels| (pixels, crate::damage::Damage::full())),
                };
                match read {
                    Ok((pixels, damage)) => {
                        pending.damage = damage;
                        buffer.release();
                        if let Some(client) = client_id.clone() {
                            let old = if is_sync { old_cached } else { old_current };
                            let net = pixels.bytes.len() as isize - old as isize;
                            if net > 0 {
                                if self.charge_bytes(client, net as usize).is_err() {
                                    display_error::post(&self.surfaces[surf_id].resource, display_error::DisplayError::NoMemory, "client exceeds memory budget");
                                    return;
                                }
                            } else if net < 0 {
                                self.release_bytes(client, (-net) as usize);
                            }
                        }
                        Some(Some(pixels))
                    }
                    Err(error) => { buffer.post_error(wl_shm::Error::InvalidFd as u32, error); return; }
                }
            }
            Some(None) => {
                if let Some(client) = client_id.clone() {
                    let old = if is_sync { old_cached } else { old_current };
                    if old > 0 {
                        self.release_bytes(client, old);
                    }
                }
                Some(None)
            }
            None => None,
        };
        let update = SurfaceUpdate { pixels, damage: pending.damage, callbacks: pending.callbacks, input_region: pending.input_region };
        self.finish_surface_commit(surf_id, update, pending_stacking);
    }

    fn read_dmabuf_for_surface(
        &mut self,
        surf_id: &ObjectId,
        dmabuf: &DmabufBufferData,
        damage: Damage,
        is_sync: bool,
    ) -> Result<(shm::SurfacePixels, Damage), String> {
        let surface = self.surfaces.get_mut(surf_id).ok_or("surface destroyed")?;
        let same_shape = |p: &shm::SurfacePixels| {
            p.width == dmabuf.width as u32 && p.height == dmabuf.height as u32 && p.format == dmabuf.format
        };
        let base = if damage.is_full() || damage.rects().is_empty() || surface.unscaled_damage_unknown {
            None
        } else if is_sync {
            match surface.cached.as_mut().map(|cached| &mut cached.pixels) {
                Some(Some(slot @ Some(_))) if slot.as_ref().is_some_and(same_shape) => {
                    slot.take().map(|p| (p, true))
                }
                Some(Some(_)) => None,
                _ => surface.pixels.as_ref().filter(|p| same_shape(p)).cloned().map(|p| (p, false)),
            }
        } else if surface.pixels.as_ref().is_some_and(same_shape) {
            surface.pixels.take().map(|p| (p, true))
        } else {
            None
        };
        match base {
            Some((mut pixels, taken)) => match dmabuf.read_rects(&mut pixels, damage.rects(), self.dmabuf_require_sync) {
                Ok(()) => Ok((pixels, damage)),
                Err(error) => {
                    if taken {
                        let surface = self.surfaces.get_mut(surf_id).unwrap();
                        match surface.cached.as_mut().map(|cached| &mut cached.pixels) {
                            Some(Some(slot)) if is_sync => *slot = Some(pixels),
                            _ => surface.pixels = Some(pixels),
                        }
                    }
                    Err(error)
                }
            },
            None => dmabuf
                .read_rows(self.dmabuf_require_sync)
                .map(|pixels| (pixels, Damage::full())),
        }
    }

    fn finish_surface_commit(
        &mut self,
        surf_id: &ObjectId,
        update: SurfaceUpdate,
        pending_stacking: Option<Vec<ObjectId>>,
    ) {
        if self.synchronized(surf_id) {
            self.surfaces.get_mut(surf_id).unwrap().cached.get_or_insert_with(SurfaceUpdate::default).merge(update);
            if let Some(order) = pending_stacking {
                self.surfaces.get_mut(surf_id).unwrap().cached_stacking = Some(order);
            }
            let children: Vec<ObjectId> = self.surfaces.get(surf_id).map(|s| s.stacking.clone()).unwrap_or_default();
            for child_id in children.into_iter().filter(|id| id != surf_id) {
                if let Some(child) = self.surfaces.get_mut(&child_id) {
                    if let Some(pos) = child.pending_pos.take() {
                        child.cached_pos = Some(pos);
                    }
                }
            }
            return;
        }
        {
            let surface = self.surfaces.get_mut(surf_id).unwrap();
            surface.apply(update);
            if let Some(order) = pending_stacking {
                surface.stacking = order;
                surface.cached_stacking = None;
            } else if let Some(order) = surface.cached_stacking.take() {
                surface.stacking = order;
            }
        }
        self.flush_applied(surf_id);
        if let Some(top_id) = self.toplevel_for_surface(surf_id) {
            if self.surfaces[surf_id].pixels.is_none() {
                let top = self.toplevels.get_mut(&top_id).unwrap();
                if top.mapped {
                    top.mapped = false;
                    top.configures.reset();
                    top.activated = false;
                    if self.desktop.is_some() {
                        top.managed = Managed::default();
                    }
                    self.toplevel_order.retain(|order| order != &top_id);
                    self.clear_focus(surf_id);
                }
            }
            self.try_map(surf_id);
            self.window_committed(&top_id);
        }
        self.update_popup_mapping(surf_id);
        self.pending_present = true;
    }

    /// The order of a surface's children and every order that still waits for a commit or a fence. A child that comes or
    /// goes changes all of them, so that none names a surface that left or misses one that restacking may refer to.
    fn stacking_orders(&mut self, parent: &ObjectId) -> impl Iterator<Item = &mut Vec<ObjectId>> + '_ {
        let fenced = self.pending_dmabufs.get_mut(parent).and_then(|commit| commit.pending_stacking.as_mut());
        let surface = self.surfaces.get_mut(parent).map(|surface| {
            [Some(&mut surface.stacking), surface.pending_stacking.as_mut(), surface.cached_stacking.as_mut()]
        });
        surface.into_iter().flatten().flatten().chain(fenced)
    }

    pub(crate) fn pending_dmabuf_poll_fds(&self) -> Vec<rustix::event::PollFd<'_>> {
        self.pending_dmabufs
            .values()
            .map(|pending| {
                rustix::event::PollFd::new(pending.dmabuf.fence_file(), rustix::event::PollFlags::IN)
            })
            .collect()
    }

    pub(crate) fn service_pending_dmabufs(&mut self) {
        if self.pending_dmabufs.is_empty() {
            return;
        }
        let mut ready = Vec::new();
        let mut failed = Vec::new();
        for (surf_id, pending) in &self.pending_dmabufs {
            if !self.surfaces.contains_key(surf_id) {
                failed.push(surf_id.clone());
                continue;
            }
            match pending.dmabuf.fence_ready() {
                Ok(true) => ready.push(surf_id.clone()),
                Ok(false) => {}
                Err(err) => {
                    eprintln!("TINYLAND_DMABUF_IMPORT_FAILED fence poll error: {err}");
                    failed.push(surf_id.clone());
                }
            }
        }
        for surf_id in failed {
            if let Some(pending) = self.pending_dmabufs.remove(&surf_id) {
                if pending.buffer.is_alive() {
                    pending.buffer.release();
                }
            }
        }
        for surf_id in ready {
            let Some(pending) = self.pending_dmabufs.remove(&surf_id) else { continue; };
            if !self.surfaces.contains_key(&surf_id) {
                if pending.buffer.is_alive() {
                    pending.buffer.release();
                }
                continue;
            }
            let client_id = self.surface_client_id(&surf_id);
            let old_cached = self.cached_bytes(&surf_id);
            let old_current = self.current_bytes(&surf_id);
            let is_sync = self.synchronized(&surf_id);
            match self.read_dmabuf_for_surface(&surf_id, &pending.dmabuf, pending.damage, is_sync) {
                Ok((pixels, damage)) => {
                    if pending.buffer.is_alive() {
                        pending.buffer.release();
                    }
                    if let Some(client) = client_id {
                        let old = if is_sync { old_cached } else { old_current };
                        let net = pixels.bytes.len() as isize - old as isize;
                        if net > 0 {
                            if self.charge_bytes(client, net as usize).is_err() {
                                display_error::post(&self.surfaces[&surf_id].resource, display_error::DisplayError::NoMemory, "client exceeds memory budget");
                                continue;
                            }
                        } else if net < 0 {
                            self.release_bytes(client, (-net) as usize);
                        }
                    }
                    let update = SurfaceUpdate {
                        pixels: Some(Some(pixels)),
                        damage,
                        callbacks: pending.callbacks,
                        input_region: pending.input_region,
                    };
                    self.finish_surface_commit(&surf_id, update, pending.pending_stacking);
                }
                Err(error) => {
                    eprintln!("TINYLAND_DMABUF_IMPORT_FAILED {error}");
                    if pending.buffer.is_alive() {
                        pending.buffer.release();
                    }
                }
            }
        }
    }

    fn desynchronize(&mut self, id: &ObjectId) {
        let Some(surface) = self.surfaces.get_mut(id) else { return; };
        surface.subsurface_sync = false;
        if self.synchronized(id) { return; }
        let client = self.surface_client_id(id);
        let old_current = self.current_bytes(id);
        let had_pixel_change = self
            .surfaces
            .get(id)
            .and_then(|s| s.cached.as_ref())
            .is_some_and(|cached| cached.pixels.is_some());
        let cached = self.surfaces.get_mut(id).unwrap().cached.take();
        let cached_stacking = self.surfaces.get_mut(id).unwrap().cached_stacking.take();
        let had_cached = cached.is_some() || cached_stacking.is_some();
        if let Some(update) = cached {
            self.surfaces.get_mut(id).unwrap().apply(update);
        }
        if let Some(order) = cached_stacking {
            if let Some(surface) = self.surfaces.get_mut(id) {
                surface.stacking = order;
            }
        }
        if had_cached {
            if had_pixel_change {
                if let Some(client) = client {
                    if old_current > 0 {
                        self.release_bytes(client, old_current);
                    }
                }
            }
            self.flush_cached_descendants(id);
            self.pending_present = true;
        }
    }

    fn flush_applied(&mut self, parent: &ObjectId) {
        let children: Vec<ObjectId> = self.surfaces.get(parent).map(|s| s.stacking.clone()).unwrap_or_default();
        for child_id in children.into_iter().filter(|id| id != parent) {
            let client = self.surface_client_id(&child_id);
            let old_current = self.current_bytes(&child_id);
            let had_pixel_change = self
                .surfaces
                .get(&child_id)
                .and_then(|s| s.cached.as_ref())
                .is_some_and(|cached| cached.pixels.is_some());
            if let Some(child) = self.surfaces.get_mut(&child_id) {
                if let Some(pos) = child.cached_pos.take() { child.subsurface_pos = pos; }
                if let Some(pos) = child.pending_pos.take() { child.subsurface_pos = pos; }
                if let Some(update) = child.cached.take() { child.apply(update); }
                if let Some(order) = child.cached_stacking.take() { child.stacking = order; }
            }
            if had_pixel_change {
                if let Some(client) = client {
                    if old_current > 0 {
                        self.release_bytes(client, old_current);
                    }
                }
            }
            self.flush_cached_descendants(&child_id);
        }
    }

    fn flush_cached_descendants(&mut self, parent: &ObjectId) {
        let children: Vec<ObjectId> = self.surfaces.get(parent).map(|s| s.stacking.clone()).unwrap_or_default();
        for child_id in children.into_iter().filter(|id| id != parent) {
            let client = self.surface_client_id(&child_id);
            let old_current = self.current_bytes(&child_id);
            let had_pixel_change = self
                .surfaces
                .get(&child_id)
                .and_then(|s| s.cached.as_ref())
                .is_some_and(|cached| cached.pixels.is_some());
            if let Some(child) = self.surfaces.get_mut(&child_id) {
                if let Some(update) = child.cached.take() { child.apply(update); }
                if let Some(pos) = child.cached_pos.take() { child.subsurface_pos = pos; }
                if let Some(order) = child.cached_stacking.take() { child.stacking = order; }
            }
            if had_pixel_change {
                if let Some(client) = client {
                    if old_current > 0 {
                        self.release_bytes(client, old_current);
                    }
                }
            }
            self.flush_cached_descendants(&child_id);
        }
    }

    fn toplevel_for_surface(&self, surf_id: &ObjectId) -> Option<ObjectId> {
        self.toplevels
            .iter()
            .find(|(_, t)| &t.surface == surf_id)
            .map(|(id, _)| id.clone())
    }

    fn try_map(&mut self, surf_id: &ObjectId) {
        let top_id = match self.toplevel_for_surface(surf_id) {
            Some(id) => id,
            None => return,
        };
        let (has_buffer, acked_ok) = match (self.surfaces.get(surf_id), self.toplevels.get(&top_id))
        {
            (Some(s), Some(t)) => (s.pixels.is_some(), t.configures.acked()),
            _ => return,
        };
        if !has_buffer || !acked_ok {
            return;
        }
        if let Some(t) = self.toplevels.get_mut(&top_id) {
            if t.mapped {
                return;
            }
            t.mapped = true;
        }
        let client_id = self.client_of_surface(surf_id);
        if let Some(s) = self.surfaces.get(surf_id) {
            for (cid, out) in &self.outputs {
                if Some(cid) == client_id.as_ref() {
                    s.resource.enter(out);
                }
            }
        }
        if self.desktop.is_some() {
            self.map_window(&top_id);
        } else {
            self.set_active(top_id);
        }
        self.pending_present = true;
        if !self.mapped_logged {
            self.mapped_logged = true;
            eprintln!("TINYLAND_SURFACE_MAPPED");
        }
        eprintln!("TINYLAND_TOPLEVEL_MAPPED mapped={}", self.toplevels.values().filter(|top| top.mapped).count());
    }

    fn configure_toplevel(&mut self, top_id: &ObjectId, activated: bool) {
        if self.desktop.is_some() {
            self.configure_unmapped(top_id);
            return;
        }
        let serial = self.next_serial();
        let (width, height) = self.out_size;
        let Some(top) = self.toplevels.get_mut(top_id) else { return };
        let mut states = vec![xdg_toplevel::State::Maximized];
        if activated {
            states.push(xdg_toplevel::State::Activated);
        }
        top.resource.configure(width as i32, height as i32,
            states.into_iter().flat_map(|state| (state as u32).to_ne_bytes()).collect());
        top.xdg_surface.configure(serial);
        top.configures.send(serial);
        top.activated = activated;
    }

    fn client_of_surface(&self, surf_id: &ObjectId) -> Option<ClientId> {
        self.dh.get_client(surf_id.clone()).map(|c| c.id()).ok()
    }

    fn active_surface(&self) -> Option<ObjectId> {
        if self.locked() { return None; }
        self.active_toplevel
            .as_ref()
            .and_then(|top| self.toplevels.get(top))
            .map(|top| top.surface.clone())
    }

    fn held_key_bytes(&self) -> Vec<u8> {
        let taken = |code: &u16| self.desktop.as_ref().is_some_and(|desktop| desktop.taken.keys.contains(code));
        self.held.keys().filter(|code| !taken(code)).flat_map(|code| u32::from(code).to_ne_bytes()).collect()
    }

    fn leave_keyboard(&mut self, surf_id: &ObjectId, serial: u32) {
        for seat in &mut self.seats {
            if seat.keyboard_focus.as_ref() == Some(surf_id) {
                if let Some(surface) = self.surfaces.get(surf_id) {
                    for keyboard in &seat.keyboards {
                        keyboard.leave(serial, &surface.resource);
                    }
                }
                seat.keyboard_focus = None;
            }
        }
    }

    fn enter_keyboard(&mut self, surf_id: &ObjectId, serial: u32) {
        let held = self.held_key_bytes();
        let Some(surface) = self.surfaces.get(surf_id) else { return };
        let client = surface.resource.client();
        let [depressed, latched, locked, group] = self.keyboard.modifiers();
        for seat in &mut self.seats {
            if seat.resource.client() != client {
                continue;
            }
            seat.keyboard_focus = Some(surf_id.clone());
            for keyboard in &seat.keyboards {
                keyboard.enter(serial, &surface.resource, held.clone());
                keyboard.modifiers(serial, depressed, latched, locked, group);
            }
        }
    }

    fn set_active(&mut self, top_id: ObjectId) {
        if self.active_toplevel.as_ref() == Some(&top_id) {
            return;
        }
        let old_top = self.active_toplevel.clone();
        let old_surface = self.active_surface();
        if let Some(old) = &old_surface {
            self.dismiss_popups(old);
        }
        let serial = self.next_serial();
        if let Some(old) = old_surface {
            self.leave_keyboard(&old, serial);
        }
        self.active_toplevel = Some(top_id.clone());
        self.toplevel_order.retain(|id| id != &top_id);
        self.toplevel_order.push(top_id.clone());
        if let Some(new_surface) = self.active_surface() {
            self.enter_keyboard(&new_surface, serial);
        }
        if let Some(old) = old_top.filter(|old| self.toplevels.get(old).is_some_and(|top| top.mapped && top.activated)) {
            self.configure_toplevel(&old, false);
        }
        if self.toplevels.get(&top_id).is_some_and(|top| top.configures.started() && !top.activated) {
            self.configure_toplevel(&top_id, true);
        }
        self.send_selection();
        self.refocus_pointer();
    }

    fn deactivate_surface(&mut self, surf_id: &ObjectId) {
        self.dismiss_popups(surf_id);
        let serial = self.next_serial();
        self.leave_keyboard(surf_id, serial);
        if self.desktop.is_some() {
            self.sync_desktop();
            return;
        }
        let active_gone = self
            .active_toplevel
            .as_ref()
            .is_some_and(|top| !self.toplevels.get(top).is_some_and(|top| top.mapped));
        if !active_gone && self.active_surface().as_ref() != Some(surf_id) {
            return;
        }
        if let Some(top) = self
            .toplevels
            .iter()
            .find(|(_, t)| &t.surface == surf_id)
            .map(|(id, _)| id.clone())
        {
            self.toplevel_order.retain(|id| id != &top);
            self.active_toplevel = None;
        } else {
            self.active_toplevel = None;
        }
        let next = self
            .toplevel_order
            .iter()
            .rev()
            .find(|id| {
                self.toplevels
                    .get(*id)
                    .is_some_and(|top| top.mapped)
            })
            .cloned()
            .or_else(|| {
                let mut mapped: Vec<ObjectId> = self
                    .toplevels
                    .iter()
                    .filter(|(_, t)| t.mapped)
                    .map(|(id, _)| id.clone())
                    .collect();
                mapped.sort_by_key(|id| id.protocol_id());
                mapped.into_iter().next()
            });
        if let Some(next) = next {
            self.set_active(next);
        }
        self.send_selection();
        self.refocus_pointer();
    }

    fn retire_toplevel(&mut self, top_id: &ObjectId) {
        let Some(top) = self.toplevels.get_mut(top_id) else { return };
        top.mapped = false;
        let surface = top.surface.clone();
        self.deactivate_surface(&surface);
        self.toplevels.remove(top_id);
        self.dismiss_orphans();
        self.toplevel_order.retain(|order| order != top_id);
        self.pending_present = true;
    }

    fn clear_focus(&mut self, id: &ObjectId) {
        self.deactivate_surface(id);
    }

    fn key(&mut self, code: u16, down: bool) {
        let before = self.keyboard.modifiers();
        let [depressed, latched, locked, group] = self.keyboard.update(code, down);
        if self.take_key(code, down) {
            if self.keyboard.modifiers() != before {
                self.publish_modifiers();
            }
            return;
        }
        let serial = self.next_serial();
        let Some(focused) = self.active_surface() else { return };
        for seat in &self.seats {
            if seat.keyboard_focus.as_ref() != Some(&focused) {
                continue;
            }
            for keyboard in &seat.keyboards {
                keyboard.key(serial, now_ms(), code as u32, if down {
                    wayland_server::protocol::wl_keyboard::KeyState::Pressed
                } else { wayland_server::protocol::wl_keyboard::KeyState::Released });
                keyboard.modifiers(serial, depressed, latched, locked, group);
            }
        }
    }

    fn drawing(&self) -> Vec<Drawn> {
        let unclipped = |(id, origin)| Drawn::Surface { id, origin, clip: None };
        let mut drawing = self.desktop_drawing();
        if self.desktop.is_none() {
            if let Some(surface) = self.active_surface() {
                let windows = std::iter::once(surface.clone()).chain(self.live_popups_of(&surface));
                drawing.extend(windows.filter_map(|id| self.surface_origin(&id).map(|origin| unclipped((id, origin)))));
            }
        }
        drawing.extend(self.cursor_placement().map(unclipped));
        if !self.remote_cursor {
            drawing.extend(self.arrow_placement().map(|at| Drawn::Arrow { at }));
        }
        drawing
    }

    fn arrow(&self) -> &[u8] {
        self.desktop.as_ref().map_or(&[], |desktop| &desktop.arrow)
    }

    #[cfg(any(test, feature = "headless"))]
    fn compose(&self) -> Vec<u8> {
        let (w, h) = self.out_size;
        let output = (0, 0, w, h);
        let mut fb = vec![0; w as usize * h as usize * 4];
        for drawn in self.drawing() {
            match drawn {
                Drawn::Surface { id, origin: (x, y), clip } => {
                    let clip = clip.map_or(Some(output), |clip| crate::damage::clip(clip, w, h));
                    if let Some(clip) = clip { self.blit_surface(&id, x, y, clip, &mut fb); }
                }
                Drawn::Fill { rect, color } => fill_clipped(&mut fb, w, rect, color, output),
                Drawn::Arrow { at: (x, y) } => blit_clipped(&mut fb, w, self.arrow(), ARROW_SIZE.0, ARROW_SIZE.1, ShmFormat::Argb8888, x, y, output),
            }
        }
        fb
    }

    /// Everything visible that has pixels, in drawing order, with its output extents.
    fn scene(&self) -> Vec<SceneItem> {
        let mut scene = Vec::new();
        let cursor = self.remote_cursor.then(|| self.cursor_placement().map(|(id, _)| id)).flatten();
        for drawn in self.drawing() {
            match drawn {
                Drawn::Surface { id, .. } if cursor.as_ref() == Some(&id) => {}
                Drawn::Surface { id, origin: (x, y), clip } => self.scene_surface(&id, x, y, clip, &mut scene),
                Drawn::Fill { rect, color } => scene.push(SceneItem { paint: Paint::Fill(color), at: rect, clip: None }),
                Drawn::Arrow { at: (x, y) } => {
                    let at = Rect { x, y, width: ARROW_SIZE.0 as i32, height: ARROW_SIZE.1 as i32 };
                    scene.push(SceneItem { paint: Paint::Arrow, at, clip: None });
                }
            }
        }
        scene
    }

    fn scene_surface(&self, surf_id: &ObjectId, ox: i32, oy: i32, clip: Option<Rect>, scene: &mut Vec<SceneItem>) {
        let Some(surface) = self.surfaces.get(surf_id) else { return; };
        let x = ox.saturating_add(surface.subsurface_pos.0);
        let y = oy.saturating_add(surface.subsurface_pos.1);
        let Some(pixels) = &surface.pixels else { return; };
        for id in &surface.stacking {
            if id == surf_id {
                let at = Rect { x, y, width: pixels.width as i32, height: pixels.height as i32 };
                scene.push(SceneItem { paint: Paint::Surface(id.clone()), at, clip });
            } else { self.scene_surface(id, x, y, clip, scene); }
        }
    }

    /// Brings `framebuffer` up to date and returns the output rectangles, as `(x0, y0, x1, y1)`, that changed.
    /// A surface keeping its place contributes its committed damage; anything that moved, appeared or
    /// disappeared contributes its old and new extents; a changed drawing order redraws everything.
    fn compose_damage(&mut self) -> Vec<(u32, u32, u32, u32)> {
        let (width, height) = self.out_size;
        let scene = self.scene();
        let fresh = self.framebuffer.len() != width as usize * height as usize * 4;
        let mut damage = Damage::default();
        match &self.last_scene {
            Some(previous) if !fresh && previous.len() == scene.len() && previous.iter().zip(&scene).all(|(a, b)| a.matches(b)) => {
                for (old, new) in previous.iter().zip(&scene) {
                    if old != new { damage.add(old.extent()); damage.add(new.extent()); continue; }
                    let Paint::Surface(id) = &new.paint else { continue };
                    let (surface, at) = (&self.surfaces[id], new.at);
                    if surface.damage.is_full() { damage.add(new.extent()); continue; }
                    for rect in surface.damage.rects() {
                        let Some((x0, y0, x1, y1)) = crate::damage::clip(*rect, at.width as u32, at.height as u32) else { continue };
                        let changed = Rect {
                            x: crate::positioner::clip_to_i32(i64::from(at.x) + i64::from(x0)),
                            y: crate::positioner::clip_to_i32(i64::from(at.y) + i64::from(y0)),
                            width: (x1 - x0) as i32, height: (y1 - y0) as i32,
                        };
                        damage.add(new.clip.map_or(changed, |clip| intersect(changed, clip)));
                    }
                }
            }
            _ => damage = Damage::full(),
        }
        if fresh { self.framebuffer = vec![0; width as usize * height as usize * 4]; }
        for surface in self.surfaces.values_mut() { surface.damage.clear(); }
        let rects = crate::damage::output_rects(&damage, width, height, MAX_OUTPUT_DAMAGE_RECTS);
        for &clip in &rects {
            let (x0, y0, x1, y1) = clip;
            for y in y0..y1 {
                let row = y as usize * width as usize * 4;
                self.framebuffer[row + x0 as usize * 4..row + x1 as usize * 4].fill(0);
            }
            let clip_rect = Rect { x: x0 as i32, y: y0 as i32, width: (x1 - x0) as i32, height: (y1 - y0) as i32 };
            for SceneItem { paint, at, clip: within } in &scene {
                let Some(clip) = within.map_or(Some(clip), |within| crate::damage::clip(intersect(within, clip_rect), width, height)) else { continue };
                match paint {
                    Paint::Surface(id) => {
                        let Some(pixels) = &self.surfaces[id].pixels else { continue };
                        blit_clipped(&mut self.framebuffer, width, &pixels.bytes, pixels.width, pixels.height, pixels.format, at.x, at.y, clip);
                    }
                    Paint::Fill(color) => fill_clipped(&mut self.framebuffer, width, *at, *color, clip),
                    Paint::Arrow => {
                        let arrow = self.desktop.as_ref().map_or(&[][..], |desktop| &desktop.arrow);
                        blit_clipped(&mut self.framebuffer, width, arrow, ARROW_SIZE.0, ARROW_SIZE.1, ShmFormat::Argb8888, at.x, at.y, clip);
                    }
                }
            }
        }
        self.last_scene = Some(scene);
        rects
    }

    /// Like `submit_frame`, but leaves the output in `framebuffer` and returns only the rectangles that changed.
    fn submit_damage(&mut self) -> Vec<(u32, u32, u32, u32)> {
        assert!(self.submitted.is_none(), "a frame was submitted while another was in flight");
        let rects = self.compose_damage();
        let callbacks = self.take_visible_callbacks();
        self.pending_present = false;
        self.framebuffer_locked = self.locked();
        self.submitted = Some(SubmittedFrame { callbacks });
        rects
    }

    #[cfg(any(test, feature = "headless"))]
    fn submit_frame(&mut self) -> Vec<u8> {
        assert!(self.submitted.is_none(), "a frame was submitted while another was in flight");
        let pixels = self.compose();
        let callbacks = self.take_visible_callbacks();
        self.pending_present = false;
        self.framebuffer_locked = self.locked();
        self.submitted = Some(SubmittedFrame { callbacks });
        pixels
    }

    fn complete_frame(&mut self, time: u32) {
        self.complete_callbacks(time);
        self.frame_shown();
    }

    fn complete_callbacks(&mut self, time: u32) {
        let frame = self.submitted.take().expect("a flip completed without a submitted frame");
        for (surface, callback) in frame.callbacks {
            if self.surfaces.contains_key(&surface) && callback.is_alive() {
                callback.done(time);
            }
        }
    }

    fn output_lost(&mut self) {
        self.suspended = true;
        self.lock_covers();
    }

    fn abandon_frame(&mut self) {
        let Some(frame) = self.submitted.take() else { return };
        for (surface, callback) in frame.callbacks.into_iter().rev() {
            if let Some(surface) = self.surfaces.get_mut(&surface) {
                surface.callbacks.insert(0, callback);
            }
        }
        self.pending_present = true;
    }

    fn take_visible_callbacks(&mut self) -> Vec<(ObjectId, wl_callback::WlCallback)> {
        let mut batch = Vec::new();
        let mut stack: Vec<ObjectId> = self.drawing().into_iter().filter_map(|drawn| match drawn {
            Drawn::Surface { id, .. } => Some(id),
            Drawn::Fill { .. } | Drawn::Arrow { .. } => None,
        }).collect();
        while let Some(id) = stack.pop() {
            if let Some(surface) = self.surfaces.get_mut(&id) {
                if surface.pixels.is_none() { continue; }
                batch.extend(surface.callbacks.drain(..).map(|callback| (id.clone(), callback)));
                stack.extend(surface.stacking.iter().filter(|child| **child != id).cloned());
            }
        }
        batch
    }

    fn input_event(&mut self, source: InputId, event: InputEvent) -> bool {
        if let Some(desktop) = &mut self.desktop { desktop.last_input = lock::since_boot(); }
        match event {
            InputEvent::Key { code, down } => {
                if !self.held.key(source, code, down) {
                    return false;
                }
                self.key(code, down);
                true
            }
            InputEvent::Pointer(mut frame) => {
                frame.buttons.retain(|(code, down)| self.held.button(source, *code, *down));
                if frame.is_empty() {
                    return false;
                }
                self.pointer_frame(frame);
                true
            }
            InputEvent::Touchpad(time, input) => {
                self.touchpad_input(source, time, input);
                true
            }
        }
    }

    fn input_lost(&mut self, source: InputId) {
        self.detach_touchpad(source);
        let released = self.held.lose(source);
        self.release(released);
    }

    fn suspend_input(&mut self) {
        self.detach_touchpads();
        self.release_input();
    }

    /// Lets go of every held key and button and of the workspaces.
    fn release_input(&mut self) {
        self.finish_swipe();
        let released = self.held.release_all();
        self.release(released);
        let before = self.keyboard.modifiers();
        if self.keyboard.reset_stuck() != before {
            self.publish_modifiers();
        }
    }

    fn release(&mut self, released: Released) {
        for code in released.keys {
            self.key(code, false);
        }
        if !released.buttons.is_empty() {
            self.pointer_frame(PointerFrame {
                buttons: released.buttons.into_iter().map(|code| (code, false)).collect(),
                ..Default::default()
            });
        }
    }

    fn publish_modifiers(&mut self) {
        let serial = self.next_serial();
        let [depressed, latched, locked, group] = self.keyboard.modifiers();
        let Some(focused) = self.active_surface() else { return };
        for seat in &self.seats {
            if seat.keyboard_focus.as_ref() != Some(&focused) {
                continue;
            }
            for keyboard in &seat.keyboards {
                keyboard.modifiers(serial, depressed, latched, locked, group);
            }
        }
    }

    #[cfg(any(test, feature = "headless"))]
    fn blit_surface(&self, surf_id: &ObjectId, ox: i32, oy: i32, clip: (u32, u32, u32, u32), fb: &mut [u8]) {
        let Some(surface) = self.surfaces.get(surf_id) else { return; };
        let x = ox.saturating_add(surface.subsurface_pos.0);
        let y = oy.saturating_add(surface.subsurface_pos.1);
        let Some(pixels) = &surface.pixels else { return; };
        for id in &surface.stacking {
            if id == surf_id {
                blit_clipped(fb, self.out_size.0, &pixels.bytes, pixels.width, pixels.height, pixels.format, x, y, clip);
            } else { self.blit_surface(id, x, y, clip, fb); }
        }
    }
}

#[cfg(test)]
fn blit_rows(
    fb: &mut [u8],
    out_w: u32,
    out_h: u32,
    rows: &[u8],
    src_w: u32,
    src_h: u32,
    ox: i32,
    oy: i32,
    format: ShmFormat,
) {
    blit_clipped(fb, out_w, rows, src_w, src_h, format, ox, oy, (0, 0, out_w, out_h));
}

fn fill_clipped(fb: &mut [u8], out_w: u32, rect: Rect, [blue, green, red]: [u8; 3], clip: (u32, u32, u32, u32)) {
    let Some((x0, y0, x1, y1)) = crate::damage::clip(rect, clip.2, clip.3) else { return };
    let (x0, y0) = (x0.max(clip.0), y0.max(clip.1));
    if x0 >= x1 { return; }
    for y in y0..y1 {
        let row = y as usize * out_w as usize * 4;
        for pixel in fb[row + x0 as usize * 4..row + x1 as usize * 4].chunks_exact_mut(4) {
            pixel.copy_from_slice(&[blue, green, red, 0xFF]);
        }
    }
}

/// Draws `rows` with its top-left at (`ox`, `oy`), touching only output pixels inside `clip` = `(x0, y0, x1, y1)`.
/// Alpha formats are premultiplied and composited over what is there; drawn pixels get an opaque fourth byte.
fn blit_clipped(fb: &mut [u8], out_w: u32, rows: &[u8], src_w: u32, src_h: u32, format: ShmFormat, ox: i32, oy: i32, clip: (u32, u32, u32, u32)) {
    let (ox, oy) = (i64::from(ox), i64::from(oy));
    let x0 = i64::from(clip.0).max(ox);
    let x1 = i64::from(clip.2).min(ox + i64::from(src_w));
    let y0 = i64::from(clip.1).max(oy);
    let y1 = i64::from(clip.3).min(oy + i64::from(src_h));
    if x0 >= x1 || y0 >= y1 { return; }
    let (blue, green, red) = format.channel_offsets();
    let alpha = format.has_alpha();
    let span = (x1 - x0) as usize * 4;
    for dy in y0..y1 {
        let s = ((dy - oy) as usize * src_w as usize + (x0 - ox) as usize) * 4;
        let d = (dy as usize * out_w as usize + x0 as usize) * 4;
        for (out, src) in fb[d..d + span].chunks_exact_mut(4).zip(rows[s..s + span].chunks_exact(4)) {
            let source = [src[blue], src[green], src[red]];
            let a = if alpha { u32::from(src[3]) } else { 255 };
            if a == 255 {
                out[..3].copy_from_slice(&source);
            } else {
                for (channel, value) in source.iter().enumerate() {
                    out[channel] = (u32::from(*value) + u32::from(out[channel]) * (255 - a) / 255).min(255) as u8;
                }
            }
            out[3] = 0xFF;
        }
    }
}

fn now_ms() -> u32 {
    use rustix::time::{clock_gettime, ClockId};
    let ts = clock_gettime(ClockId::Monotonic);
    (ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000) as u32
}

pub struct ServerConfig<'a> {
    pub mode: &'a str,
    pub device: &'a std::path::Path,
    pub width: u32,
    pub height: u32,
    pub socket_name: &'a std::ffi::OsString,
    pub command: &'a [std::ffi::OsString],
    pub shutdown: &'a crate::shutdown::Shutdown,
    pub seat_mode: bool,
    pub desktop: Option<&'a DesktopConfig>,
}

fn create_globals(dh: &DisplayHandle, dmabuf_version: u32, xdg_version: u32) {
    dh.create_global::<State, wl_compositor::WlCompositor, ()>(4, ());
    dh.create_global::<State, wl_subcompositor::WlSubcompositor, ()>(1, ());
    dh.create_global::<State, wl_shm::WlShm, ()>(1, ());
    dh.create_global::<State, wl_output::WlOutput, ()>(2, ());
    dh.create_global::<State, wl_seat::WlSeat, ()>(5, ());
    dh.create_global::<State, wl_data_device_manager::WlDataDeviceManager, ()>(3, ());
    dh.create_global::<State, xdg_wm_base::XdgWmBase, ()>(xdg_version, ());
    dh.create_global::<State, zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()>(dmabuf_version, ());
}

struct OpenInput {
    id: InputId,
    broker_id: Option<i32>,
    path: std::path::PathBuf,
    node: Option<NodeId>,
    device: InputDevice,
}

enum InputRead {
    Events(Vec<(std::time::SystemTime, InputEvent)>),
    Gone,
}

trait SeatDevices {
    fn read_inputs(&mut self) -> Result<Vec<(InputId, InputRead)>, String>;
    fn remove_input(&mut self, id: InputId, broker: Option<&Session<'_>>);
    fn input_count(&self) -> usize;
    fn release(&mut self, broker: &Session<'_>) -> Result<(), String>;
    fn reopen(&mut self, broker: &Session<'_>) -> Result<(), String>;
    /// Queues the nodes that came since the last look, if it is time for one, and returns the inputs they replace.
    fn look(&mut self, now: std::time::Instant) -> Vec<InputId>;
    /// Opens one queued node and returns whether more wait.
    fn open_queued(&mut self, broker: Option<&Session<'_>>) -> bool;
    fn has_pointer(&self) -> bool;
}

type OpenedInput = Result<Option<InputDevice>, String>;

struct Devices {
    output: Option<DrmOutput>,
    drm_id: Option<i32>,
    inputs: Vec<OpenInput>,
    next_input: u32,
    drm_path: std::path::PathBuf,
    width: u32,
    height: u32,
    touchpads: Touchpads,
    nodes: NodeWatch,
    /// Nodes that came while the session ran, still to be opened.
    queued: std::collections::VecDeque<std::path::PathBuf>,
    /// Nodes that turned out to be neither a keyboard nor a pointer.
    others: Vec<(std::path::PathBuf, NodeId)>,
    read_device: fn(std::os::fd::OwnedFd, &str, Touchpads) -> OpenedInput,
}

impl Devices {
    fn new(drm_path: &std::path::Path, width: u32, height: u32, touchpads: Touchpads) -> Self {
        Self {
            output: None, drm_id: None, inputs: Vec::new(), next_input: 0, drm_path: drm_path.to_path_buf(), width, height, touchpads,
            nodes: NodeWatch::new(std::path::Path::new("/dev/input")),
            queued: Default::default(), others: Vec::new(), read_device: input::device_from_fd,
        }
    }

    /// Opens every input that is there now. One of them has to be a keyboard.
    fn open_all_inputs(&mut self, broker: Option<&Session<'_>>) -> Result<(), String> {
        self.queued.clear();
        self.others.clear();
        self.nodes.start_over();
        for path in self.nodes.list()? { self.try_input(broker, &path); }
        input::require_keyboard(self.inputs.iter().map(|input| &input.device))
    }

    /// Opens an input, or leaves it out. A node often comes before its permissions, and their change leads to another look.
    fn try_input(&mut self, broker: Option<&Session<'_>>, path: &std::path::Path) {
        if let Err(error) = self.open_input(broker, path) {
            let what = if path.exists() { "REFUSED" } else { "VANISHED" };
            eprintln!("TINYLAND_INPUT_{what} {error}");
        }
    }

    fn open_input(&mut self, broker: Option<&Session<'_>>, path: &std::path::Path) -> Result<(), String> {
        let node = NodeId::of(path);
        let (fd, broker_id, origin) = match broker {
            Some(broker) => {
                let (fd, id) = broker.open_device(path)?;
                (fd, Some(id), format!("seat:{}", path.display()))
            }
            None => (input::open_node(path)?, None, path.display().to_string()),
        };
        let close = || broker.zip(broker_id).map_or(Ok(()), |(broker, id)| broker.close_device(id, &origin));
        match (self.read_device)(fd, &origin, self.touchpads) {
            Ok(Some(device)) => {
                let id = InputId(self.next_input);
                self.next_input += 1;
                self.inputs.push(OpenInput { id, broker_id, path: path.to_path_buf(), node, device });
                Ok(())
            }
            Ok(None) => {
                self.others.extend(node.map(|node| (path.to_path_buf(), node)));
                close()
            }
            Err(error) => {
                let _ = close();
                Err(error)
            }
        }
    }

    /// How long the loop may wait before it has to see to new nodes.
    fn wake(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        if self.queued.is_empty() { self.nodes.wake(now) } else { Some(std::time::Duration::ZERO) }
    }

    fn open_direct(&mut self) -> Result<(), String> {
        self.output = Some(
            DrmOutput::open(&self.drm_path, self.width, self.height)
                .map_err(|error| format!("display init failed: {error}"))?,
        );
        self.open_all_inputs(None).map_err(|error| format!("input discovery: {error}"))
    }
}

impl SeatDevices for Devices {
    fn read_inputs(&mut self) -> Result<Vec<(InputId, InputRead)>, String> {
        let mut reads = Vec::new();
        for input in &mut self.inputs {
            match input.device.read() {
                Ok(events) => reads.push((input.id, InputRead::Events(events))),
                Err(error) if input::is_gone(&error) => reads.push((input.id, InputRead::Gone)),
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(reads)
    }

    fn remove_input(&mut self, id: InputId, broker: Option<&Session<'_>>) {
        let Some(position) = self.inputs.iter().position(|input| input.id == id) else { return };
        let input = self.inputs.remove(position);
        drop(input.device);
        if let (Some(broker), Some(broker_id)) = (broker, input.broker_id) {
            let _ = broker.close_device(broker_id, "input");
        }
    }

    fn input_count(&self) -> usize {
        self.inputs.len()
    }

    fn release(&mut self, broker: &Session<'_>) -> Result<(), String> {
        self.output = None;
        for input in self.inputs.drain(..) {
            drop(input.device);
            if let Some(id) = input.broker_id {
                broker.close_device(id, "input")?;
            }
        }
        if let Some(id) = self.drm_id.take() {
            broker.close_device(id, "drm")?;
        }
        Ok(())
    }

    fn reopen(&mut self, broker: &Session<'_>) -> Result<(), String> {
        let (fd, id) = broker.open_device(&self.drm_path)?;
        let origin = format!("seat:{}", self.drm_path.display());
        self.drm_id = Some(id);
        self.output = Some(DrmOutput::open_from_file(File::from(fd), self.width, self.height, Some(origin))?);
        self.open_all_inputs(Some(broker))
    }

    fn look(&mut self, now: std::time::Instant) -> Vec<InputId> {
        // Every queued node gets its turn before the folder is listed again.
        if !self.queued.is_empty() || !self.nodes.due(now) { return Vec::new(); }
        let listed = self.nodes.list().unwrap_or_else(|error| {
            eprintln!("TINYLAND_INPUT_LOOK_FAILED {error}");
            Vec::new()
        });
        self.others.retain(|(path, node)| NodeId::of(path) == Some(*node));
        let mut replaced = Vec::new();
        for path in listed {
            let Some(node) = NodeId::of(&path) else { continue };
            if let Some(input) = self.inputs.iter().find(|input| input.path == path) {
                if input.node == Some(node) { continue; }
                replaced.push(input.id);
            } else if self.others.iter().any(|(other, _)| *other == path) {
                continue;
            }
            self.queued.push_back(path);
        }
        replaced
    }

    fn open_queued(&mut self, broker: Option<&Session<'_>>) -> bool {
        if let Some(path) = self.queued.pop_front() { self.try_input(broker, &path); }
        !self.queued.is_empty()
    }

    fn has_pointer(&self) -> bool {
        self.inputs.iter().any(|input| input.device.is_pointer())
    }
}

struct Seat<'a, D> {
    broker: Option<Session<'a>>,
    devices: D,
}

impl<D: SeatDevices> Seat<'_, D> {
    fn service_broker(&mut self, state: &mut State) -> Result<(), String> {
        let Some(broker) = self.broker.as_ref() else { return Ok(()) };
        broker.dispatch().map_err(|error| format!("seat dispatch failed: {error}"))?;
        if broker.take_disabled() {
            self.suspend(state)
        } else if broker.take_enabled() && state.suspended {
            self.resume(state)
        } else {
            Ok(())
        }
    }

    fn suspend(&mut self, state: &mut State) -> Result<(), String> {
        let broker = self.broker.as_ref().expect("a seat suspends only under a broker");
        // An enable from before this disable is over. The next one comes only after the acknowledgment.
        broker.take_enabled();
        state.suspend_input();
        state.abandon_frame();
        self.devices
            .release(broker)
            .and_then(|()| broker.acknowledge_disable())
            .map_err(|error| format!("seat disable failed: {error}"))?;
        eprintln!("TINYLAND_SEAT_DISABLED");
        seat_marker("laputa-seat-disabled");
        state.output_lost();
        Ok(())
    }

    fn resume(&mut self, state: &mut State) -> Result<(), String> {
        let broker = self.broker.as_ref().expect("a seat resumes only under a broker");
        if let Err(error) = self.devices.reopen(broker) {
            return match self.suspend_if_disabled(state) {
                Ok(true) => Ok(()),
                Ok(false) | Err(_) => Err(format!("seat resume failed: {error}")),
            };
        }
        state.pending_present = true;
        state.suspended = false;
        eprintln!("TINYLAND_SEAT_ENABLED");
        seat_marker("laputa-seat-enabled");
        Ok(())
    }

    /// Suspends if the broker took the devices away, and returns whether it did. That shows in a failed request before the
    /// notice arrives, so a failure counts only after this returns false.
    fn suspend_if_disabled(&mut self, state: &mut State) -> Result<bool, String> {
        let Some(broker) = self.broker.as_ref() else { return Ok(false) };
        if !broker.take_disabled() {
            broker.dispatch_wait(REVOKE_SETTLE).map_err(|error| format!("seat dispatch failed: {error}"))?;
            if !broker.take_disabled() {
                return Ok(false);
            }
        }
        self.suspend(state)?;
        Ok(true)
    }

    fn service_inputs(&mut self, state: &mut State) -> Result<(), String> {
        let mut arrived = Vec::new();
        let mut lost = Vec::new();
        let now = input::monotonic_now();
        for (id, read) in self.devices.read_inputs()? {
            match read {
                InputRead::Events(events) => {
                    arrived.extend(events.into_iter().map(|(time, event)| (time, id, event)));
                }
                InputRead::Gone => lost.push(id),
            }
        }
        if !lost.is_empty() && self.suspend_if_disabled(state)? {
            return Ok(());
        }
        arrived.sort_by_key(|(time, _, _)| *time);
        for (time, id, event) in arrived {
            let pressed = match &event {
                InputEvent::Key { code, down: true } => Some(*code),
                _ => None,
            };
            if state.input_event(id, event) {
                if let Some(code) = pressed {
                    state.key_typed(time, code);
                    self.request_vt_switch(state, code);
                }
            }
        }
        state.advance_touchpads(now);
        if !lost.is_empty() {
            for id in lost {
                state.input_lost(id);
                self.devices.remove_input(id, self.broker.as_ref());
            }
            let remaining = self.devices.input_count();
            eprintln!("TINYLAND_INPUT_LOST remaining={remaining}");
            if remaining == 0 {
                return Err("no input devices remain".into());
            }
        }
        Ok(())
    }

    /// Takes in the devices that were plugged in since the last look, one a turn, because opening one can take a while.
    /// Those that come while the seat is away are found by the resume.
    fn service_new_inputs(&mut self, state: &mut State, now: std::time::Instant) -> Result<(), String> {
        if state.suspended { return Ok(()); }
        // The broker hands out the device it has open under a path, so an old one is closed before its successor opens.
        for id in self.devices.look(now) {
            state.input_lost(id);
            self.devices.remove_input(id, self.broker.as_ref());
        }
        let more = self.devices.open_queued(self.broker.as_ref());
        // This also covers a pointer that a resume found.
        if self.devices.has_pointer() { state.pointer_arrived(); }
        if !more && self.devices.input_count() == 0 { return Err("no input devices remain".into()); }
        Ok(())
    }

    fn request_vt_switch(&mut self, state: &mut State, code: u16) {
        let Some(vt) = input::vt_switch_target(code, state.keyboard.modifiers()[0]) else { return };
        let Some(broker) = self.broker.as_ref() else { return };
        eprintln!("TINYLAND_VT_SWITCH vt={vt}");
        if let Err(error) = broker.switch_session(vt) {
            eprintln!("seat switch failed: {error}");
        }
    }
}

pub fn run(config: &ServerConfig<'_>) -> i32 {
    let device = config.device;
    let width = config.width;
    let height = config.height;
    let socket_name = config.socket_name;
    let shutdown = config.shutdown;
    let seat_mode = config.seat_mode;
    let runtime_dir = match validate_runtime_dir() {
        Ok(dir) => dir,
        Err(error) => {
            eprintln!("runtime dir: {error}");
            return 1;
        }
    };

    let cancelled = || shutdown.signal().is_some();
    let broker = if seat_mode {
        match Session::open(&cancelled) {
            Ok(session) => Some(session),
            Err(error) => {
                eprintln!("seat open failed: {error}");
                return 1;
            }
        }
    } else {
        None
    };

    let touchpads = if config.desktop.is_some() { Touchpads::Gestures } else { Touchpads::PlainPointers };
    let mut devices = Devices::new(device, width, height, touchpads);
    let opened = match broker.as_ref() {
        Some(broker) => devices.reopen(broker).map_err(|error| format!("brokered display init failed: {error}")),
        None => devices.open_direct(),
    };
    if let Err(error) = opened {
        eprintln!("{error}");
        return 1;
    }
    let mut seat = Seat { broker, devices };
    let Some(out) = seat.devices.output.as_mut() else {
        eprintln!("display init failed: no output");
        return 1;
    };
    let (w, h) = out.size();
    let dmabuf_dev = out.dev_id();
    if out.fill_solid(0, 0, 0).is_err() {
        eprintln!("initial clear failed");
        return 1;
    }
    eprintln!("TINYLAND_DRM_OK size={w}x{h} path={}", out.mode_path());

    let mut display = match new_display() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("wayland display init failed: {e}");
            return 1;
        }
    };
    let mut dh = display.handle();
    create_globals(&dh, if dmabuf_dev.is_some() { 4 } else { 3 }, xdg_version(config));
    if touchpads == Touchpads::Gestures {
        gestures::create_global(&dh);
    }

    let socket_name_str = socket_name.to_string_lossy().into_owned();
    let mut socket = match ClientSocket::bind(socket_name_str.as_str()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("socket bind failed: {e:?}");
            return 1;
        }
    };
    let sock_name = socket
        .socket
        .socket_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or(socket_name_str.clone());
    eprintln!("TINYLAND_SOCKET {sock_name:?}");

    let keyboard = match Keyboard::new() {
        Ok(keyboard) => keyboard,
        Err(error) => { eprintln!("keyboard init: {error}"); return 1; }
    };
    let mut state = State::new(dh.clone(), (w, h), keyboard);
    state.has_pointer = seat.devices.has_pointer();
    state.dmabuf_device = dmabuf_dev;

    let mut app = match start_session(&mut state, config, runtime_dir.as_str(), sock_name.as_str()) {
        Ok(app) => app,
        Err(error) => { eprintln!("foot spawn failed: {error}"); return 1; }
    };
    let ready_path = seat.devices.output.as_ref().map(|o| o.mode_path().to_string()).unwrap_or_else(|| "none".into());
    eprintln!("TINYLAND_COMPOSITOR_READY socket={sock_name} size={w}x{h} path={ready_path}");

    let display_fd = display.as_fd().try_clone_to_owned().expect("clone display fd");
    let base_timeout = rustix::time::Timespec { tv_sec: 0, tv_nsec: 500_000_000 };
    loop {
        if shutdown.signal().is_some() { return 0; }
        let poll_timeout = match seat.devices.output.as_ref().and_then(|o| o.flip_deadline()) {
            Some(deadline) => {
                let now = std::time::Instant::now();
                if now >= deadline {
                    base_timeout
                } else {
                    let remaining = deadline - now;
                    if remaining.as_nanos() < 500_000_000 {
                        rustix::time::Timespec::try_from(remaining).unwrap_or(base_timeout)
                    } else {
                        base_timeout
                    }
                }
            }
            None => base_timeout,
        };
        let now = std::time::Instant::now();
        let poll_timeout = state
            .wake_within(now)
            .into_iter()
            .chain(socket.wake())
            .chain(seat.devices.wake(now).filter(|_| !state.suspended))
            .min()
            .and_then(|hold| rustix::time::Timespec::try_from(hold).ok())
            .filter(|hold| (hold.tv_sec, hold.tv_nsec) < (poll_timeout.tv_sec, poll_timeout.tv_nsec))
            .unwrap_or(poll_timeout);
        {
            let seat_fd = seat.broker.as_ref().map(|b| b.poll_fd());
            let nodes_fd = seat.devices.nodes.poll_fd().filter(|_| !state.suspended);
            let mut fds = vec![rustix::event::PollFd::new(&display_fd, rustix::event::PollFlags::IN)];
            fds.extend(socket.poll_fds());
            if let Some(out) = seat.devices.output.as_ref() {
                fds.push(rustix::event::PollFd::new(out, rustix::event::PollFlags::IN));
            }
            if let Some(fd) = &seat_fd {
                fds.push(rustix::event::PollFd::new(fd, rustix::event::PollFlags::IN));
            }
            if let Some(fd) = &nodes_fd {
                fds.push(rustix::event::PollFd::new(fd, rustix::event::PollFlags::IN));
            }
            for input in &seat.devices.inputs {
                fds.push(rustix::event::PollFd::new(&input.device, rustix::event::PollFlags::IN));
            }
            fds.extend(state.selection.poll_fds());
            fds.extend(state.pending_dmabuf_poll_fds());
            fds.extend(state.control_poll_fds());
            match rustix::event::poll(&mut fds, Some(&poll_timeout)) {
                Ok(_) => {}
                Err(e) => {
                    if e == rustix::io::Errno::INTR {
                        continue;
                    }
                    eprintln!("poll failed: {e}");
                    return 1;
                }
            }
        }
        state.service_pending_dmabufs();
        if let Err(error) = seat.service_broker(&mut state) {
            eprintln!("{error}");
            return 1;
        }
        if let Some(out) = seat.devices.output.as_mut() {
            if out.has_pending_flip() {
                match out.poll_flip() {
                    Ok(Some(time)) => state.complete_frame(time),
                    Ok(None) => {}
                    Err(error) => {
                        if shutdown.signal().is_some() { return 0; }
                        eprintln!("present failed: {error}");
                        return 1;
                    }
                }
            }
        }
        if let Err(error) = seat.service_inputs(&mut state) {
            eprintln!("{error}");
            return 1;
        }
        if let Err(error) = seat.service_new_inputs(&mut state, std::time::Instant::now()) {
            eprintln!("{error}");
            return 1;
        }
        match service_session(&mut app, &mut state) {
            Ok(None) => {}
            Ok(Some(reason)) => { eprintln!("TINYLAND_SESSION_END {reason}"); return 0; }
            Err(error) => { eprintln!("{error}"); return 1; }
        }
        socket.accept(&mut dh);
        if let Err(e) = socket.dispatch(&mut display, &mut state) {
            eprintln!("dispatch failed: {e}");
            return 1;
        }
        state.selection.service_transfers();
        state.publish_state();
        if !seat.devices.output.as_ref().is_some_and(|o| o.has_pending_flip()) && state.presentable(std::time::Instant::now()) {
            if let Some(out) = seat.devices.output.as_mut() {
                let damage = state.submit_damage();
                if let Err(error) = out.queue_present(&state.framebuffer, w, h, &damage) {
                    if shutdown.signal().is_some() { return 0; }
                    if seat.suspend_if_disabled(&mut state) != Ok(true) {
                        eprintln!("present failed: {error}");
                        return 1;
                    }
                }
            }
        }
        if let Err(e) = socket.flush(&mut display) {
            eprintln!("flush failed: {e}");
            return 1;
        }
    }
}

fn seat_marker(name: &str) {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        let _ = std::fs::write(std::path::Path::new(&dir).join(name), b"1\n");
    }
}

fn validate_runtime_dir() -> Result<String, String> {
    let dir = std::env::var("XDG_RUNTIME_DIR").map_err(|_| "XDG_RUNTIME_DIR is not set".to_string())?;
    let path = std::path::Path::new(&dir);
    if !path.is_absolute() {
        return Err("XDG_RUNTIME_DIR is not absolute".into());
    }
    let metadata = std::fs::metadata(path).map_err(|e| format!("stat XDG_RUNTIME_DIR: {e}"))?;
    if !metadata.is_dir() {
        return Err("XDG_RUNTIME_DIR is not a directory".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let euid = rustix::process::getuid().as_raw();
        if metadata.uid() != euid {
            return Err(format!("XDG_RUNTIME_DIR is not owned by uid {euid}"));
        }
        let mode = metadata.mode() & 0o777;
        if mode != 0o700 {
            eprintln!("TINYLAND_RUNTIME_DIR_PERMS mode={mode:o} expected=700");
        }
    }
    Ok(dir)
}

struct App(Option<std::process::Child>);

impl App {
    fn exited(&self) -> bool {
        self.0.is_none()
    }

    fn reap(&mut self) -> Result<(), String> {
        if let Some(child) = &mut self.0 {
            if let Some(status) = child.try_wait().map_err(|e| format!("foot wait: {e}"))? {
                eprintln!("TINYLAND_CHILD_EXIT status={status}");
                self.0 = None;
                if !status.success() { return Err(format!("foot exited: {status}")); }
            }
        }
        Ok(())
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            if let Err(error) = child.kill() { eprintln!("foot cleanup kill: {error}"); }
            if let Err(error) = child.wait() { eprintln!("foot cleanup wait: {error}"); }
        }
    }
}

fn spawn_app(mode: &str, runtime_dir: &str, socket_name: &str, command: &[std::ffi::OsString]) -> std::io::Result<App> {
    if !command.is_empty() {
        eprintln!("TINYLAND_SPAWN_COMMAND command={command:?}");
        let child = std::process::Command::new(&command[0])
            .args(&command[1..])
            .env("XDG_RUNTIME_DIR", runtime_dir)
            .env("WAYLAND_DISPLAY", socket_name)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .spawn()?;
        return Ok(App(Some(child)));
    }
    let test_arg = if mode == "wayland-pixels" { "wayland-pixels" } else { "smoke" };
    eprintln!("TINYLAND_SPAWN_FOOT mode={test_arg} (legacy fallback)");
    let child = std::process::Command::new("foot")
        .arg("/usr/local/bin/guest-test")
        .arg(test_arg)
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .env("WAYLAND_DISPLAY", socket_name)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .spawn()?;
    Ok(App(Some(child)))
}

/// Desktop clients may use the tiled window states of version 2; the kiosk keeps the version it always had.
fn xdg_version(config: &ServerConfig<'_>) -> u32 {
    if config.desktop.is_some() { 2 } else { 1 }
}

/// Starts what the session runs: the kiosk's one application, or the desktop and its optional first program.
fn start_session(state: &mut State, config: &ServerConfig<'_>, runtime_dir: &str, socket_name: &str) -> Result<Option<App>, String> {
    let Some(desktop) = config.desktop else {
        return spawn_app(config.mode, runtime_dir, socket_name, config.command).map(Some).map_err(|error| error.to_string());
    };
    let control_path = std::path::Path::new(runtime_dir).join(format!("tinyland-{socket_name}.sock"));
    let control = control::Control::bind(&control_path)?;
    let environment = vec![
        ("XDG_RUNTIME_DIR", runtime_dir.into()),
        ("WAYLAND_DISPLAY", socket_name.into()),
        ("TINYLAND_CONTROL", control_path.clone().into()),
    ];
    let mut children = Children::new(environment);
    if let Some(bar) = &desktop.bar {
        if let Err(error) = children.spawn(&bar.command) {
            eprintln!("TINYLAND_BAR_FAILED {error}");
        }
    }
    if !config.command.is_empty() {
        children.spawn(config.command)?;
    }
    let mut desktop = Desktop::new(desktop.clone(), state.out_size, children);
    desktop.control = Some(control);
    let lock_marker = std::path::Path::new(runtime_dir).join(format!("tinyland-{socket_name}.locked"));
    let starts_locked = desktop.config.lock_at_start || lock_marker.exists();
    desktop.lock_marker = Some(lock_marker);
    state.desktop = Some(desktop);
    if starts_locked {
        state.hide_session();
    }
    eprintln!("TINYLAND_DESKTOP control={}", control_path.display());
    Ok(None)
}

/// Answers control requests, reaps finished programs and returns why the session is over, if it is.
fn service_session(app: &mut Option<App>, state: &mut State) -> Result<Option<&'static str>, String> {
    if let Some(app) = app {
        app.reap()?;
        if app.exited() { return Ok(Some("primary client exited")); }
    }
    state.service_control();
    state.service_lock(std::time::Instant::now(), lock::since_boot());
    state.service_notification(std::time::Instant::now());
    if let Some(desktop) = &mut state.desktop {
        desktop.children.reap();
        if desktop.exit { return Ok(Some("exit requested")); }
    }
    Ok(None)
}

pub mod remote;
mod actions;
mod children;
mod control;
mod desktop;
mod dispatch_impl;
mod display_error;
mod gestures;
mod lock;
mod notification;
mod pointer;
mod popup;
mod relay;
mod screenshot;
mod swipe;
mod touchpad;

pub use pointer::PointerState;

#[cfg(feature = "headless")]
pub mod headless;

#[cfg(test)]
mod tests;
