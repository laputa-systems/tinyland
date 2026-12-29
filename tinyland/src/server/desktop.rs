use super::actions::{Drag, Repeat, Taken};
use super::children::Children;
use super::control::Control;
use super::notification::Notification;
use super::lock::{since_boot, Lock};
use super::screenshot::Writing;
use super::swipe::Swipe;
use super::State;
use crate::config::{Bar, DesktopConfig};
use crate::layout::{Kind, Layout, Limits, NewWindow, Placement, Reserved, WindowId, MAX_FLOAT_SIDE};
use crate::positioner::Rect;
use crate::shell::{Configured, Managed, MAX_LABEL_BYTES};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use wayland_protocols::xdg::shell::server::xdg_toplevel;
use wayland_server::backend::ObjectId;
use wayland_server::Resource;

/// How long resized windows may keep the previous frame on the output.
pub(super) const RESIZE_HOLD: Duration = Duration::from_millis(100);
const MAX_CONFIGURES_IN_FLIGHT: usize = 4;
/// The xdg_toplevel version whose clients know the tiled states.
const TILED_STATES_SINCE: u32 = 2;
const BACKDROP: [u8; 3] = [0, 0, 0];

const ARROW: [&str; 16] = [
    "#...........",
    "##..........",
    "#o#.........",
    "#oo#........",
    "#ooo#.......",
    "#oooo#......",
    "#ooooo#.....",
    "#oooooo#....",
    "#ooooooo#...",
    "#oooooooo#..",
    "#ooooo#####.",
    "#oo#oo#.....",
    "#o#.#oo#....",
    "##..#oo#....",
    "#....#oo#...",
    ".....###....",
];
pub(super) const ARROW_SIZE: (u32, u32) = (ARROW[0].len() as u32, ARROW.len() as u32);

fn arrow_pixels() -> Vec<u8> {
    ARROW
        .iter()
        .flat_map(|row| row.bytes())
        .flat_map(|cell| match cell {
            b'#' => [0, 0, 0, 255],
            b'o' => [255, 255, 255, 255],
            _ => [0; 4],
        })
        .collect()
}

/// One thing on the output, in drawing order.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Drawn {
    Surface { id: ObjectId, origin: (i32, i32), clip: Option<Rect> },
    Fill { rect: Rect, color: [u8; 3] },
    Arrow { at: (i32, i32) },
}

pub(super) struct Desktop {
    pub(super) layout: Layout,
    pub(super) config: DesktopConfig,
    pub(super) children: Children,
    pub(super) control: Option<Control>,
    pub(super) arrow: Vec<u8>,
    next_window: WindowId,
    hold_until: Option<Instant>,
    pub(super) drag: Option<Drag>,
    pub(super) taken: Taken,
    pub(super) repeat: Option<Repeat>,
    pub(super) swipe: Option<Swipe>,
    pub(super) lock: Option<Lock>,
    /// The toplevel that has the reserved rows, while it is mapped.
    pub(super) bar: Option<ObjectId>,
    /// Exists while the session is locked, so that a compositor started after a crash comes back locked.
    pub(super) lock_marker: Option<PathBuf>,
    /// The time since boot of the last input.
    pub(super) last_input: Duration,
    pub(super) screenshot: Writing,
    pub(super) notification: Option<Notification>,
    /// What was wrong in the configuration, until a bar has shown it.
    pub(super) problem_to_tell: Option<String>,
    pub(super) exit: bool,
}

impl Desktop {
    pub(super) fn new(config: DesktopConfig, output: (u32, u32), children: Children) -> Self {
        Desktop {
            layout: Layout::new(output, config.style),
            children,
            control: None,
            arrow: arrow_pixels(),
            next_window: 1,
            hold_until: None,
            drag: None,
            taken: Taken::default(),
            repeat: None,
            swipe: None,
            lock: None,
            bar: None,
            lock_marker: None,
            last_input: since_boot(),
            screenshot: Writing::default(),
            notification: None,
            problem_to_tell: config.first_problem(),
            exit: false,
            config,
        }
    }
}

#[derive(Clone, Copy)]
enum Asked {
    Fullscreen(bool),
    Maximized(bool),
    Minimized,
}

fn bounded(mut text: String) -> String {
    let mut end = text.len().min(MAX_LABEL_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

fn frame(content: Rect, border: i32) -> [Rect; 4] {
    let (width, height) = (content.width + 2 * border, content.height);
    let (left, top) = (content.x - border, content.y - border);
    [
        Rect { x: left, y: top, width, height: border },
        Rect { x: left, y: content.y + height, width, height: border },
        Rect { x: left, y: content.y, width: border, height },
        Rect { x: content.x + content.width, y: content.y, width: border, height },
    ]
}

impl State {
    pub(super) fn toplevel_of(&self, window: WindowId) -> Option<ObjectId> {
        self.toplevels.iter().find(|(_, top)| top.managed.window == Some(window)).map(|(id, _)| id.clone())
    }

    pub(super) fn window_of(&self, surface: &ObjectId) -> Option<WindowId> {
        self.toplevels.values().find(|top| top.surface == *surface)?.managed.window
    }

    /// The size of a window's geometry: what its client says, up to the largest side a window may have, or else its whole surface.
    pub(super) fn window_size(&self, surface: &ObjectId) -> (i32, i32) {
        let geometry = self.xdg_surfaces.values().find(|xdg| xdg.surface == *surface).and_then(|xdg| xdg.geometry);
        if let Some((_, _, width, height)) = geometry {
            return (width.min(MAX_FLOAT_SIDE), height.min(MAX_FLOAT_SIDE));
        }
        self.surfaces
            .get(surface)
            .and_then(|surface| surface.pixels.as_ref())
            .map_or((1, 1), |pixels| (pixels.width as i32, pixels.height as i32))
    }

    /// Where a window's geometry starts on the output, and the part of the output its contents may cover.
    pub(super) fn shown(&self, placement: &Placement, surface: &ObjectId) -> Rect {
        match placement.kind {
            Kind::Tiled | Kind::Maximized => placement.content,
            Kind::Floating => match &self.desktop {
                Some(desktop) => desktop.layout.float_shown(placement.window, self.window_size(surface)),
                None => placement.content,
            },
            Kind::Fullscreen => {
                let size = self.window_size(surface);
                let side = |output: i32, size: i32| ((output - size).max(0) / 2, output.min(size));
                let (x, width) = side(placement.content.width, size.0);
                let (y, height) = side(placement.content.height, size.1);
                Rect { x, y, width, height }
            }
        }
    }

    /// Where the bar goes, if one is set.
    pub(super) fn bar_area(&self) -> Option<Rect> {
        let Reserved { top, bottom } = self.desktop.as_ref()?.config.bar.as_ref()?.reserved;
        let y = if bottom > 0 { self.out_size.1 as i32 - bottom } else { 0 };
        Some(Rect { x: 0, y, width: self.out_size.0 as i32, height: top + bottom })
    }

    /// The surface of the bar that is mapped, and where it goes.
    fn mapped_bar(&self) -> Option<(&ObjectId, Rect)> {
        let bar = self.toplevels.get(self.desktop.as_ref()?.bar.as_ref()?)?;
        Some((&bar.surface, self.bar_area()?))
    }

    /// The bar lies below the windows, which leave its place free unless one is fullscreen or moved over it.
    pub(super) fn bar_drawing(&self) -> Option<Drawn> {
        let (surface, area) = self.mapped_bar()?;
        Some(Drawn::Surface { id: surface.clone(), origin: self.surface_origin(surface)?, clip: Some(area) })
    }

    pub(super) fn desktop_origin(&self, surface: &ObjectId) -> Option<(i32, i32)> {
        if let Some((_, area)) = self.mapped_bar().filter(|(bar, _)| *bar == surface) {
            return Some((area.x, area.y));
        }
        let placement = self.desktop.as_ref()?.layout.placement(self.window_of(surface)?)?;
        let shown = self.shown(&placement, surface);
        Some((shown.x, shown.y))
    }

    pub(super) fn workspace_drawing(&self, index: usize) -> Vec<Drawn> {
        let Some(desktop) = &self.desktop else { return Vec::new() };
        let focus = desktop.layout.focus();
        let mut drawing = Vec::new();
        let mut windows = Vec::new();
        for placement in desktop.layout.shown_on(index) {
            let Some(surface) = self.toplevel_of(placement.window).map(|top| self.toplevels[&top].surface.clone()) else { continue };
            let Some(origin) = self.surface_origin(&surface) else { continue };
            let shown = self.shown(&placement, &surface);
            if placement.kind == Kind::Fullscreen {
                drawing.push(Drawn::Fill { rect: placement.content, color: BACKDROP });
            }
            if placement.border > 0 {
                let color = if focus == Some(placement.window) { desktop.config.focused_border } else { desktop.config.normal_border };
                drawing.extend(frame(shown, placement.border).map(|rect| Drawn::Fill { rect, color }));
            }
            drawing.push(Drawn::Surface { id: surface.clone(), origin, clip: Some(shown) });
            windows.push(surface);
        }
        // A menu lies above every window, also when a floating one is over its own.
        let popups = self.live_popups_of(&windows).into_iter();
        drawing.extend(popups.filter_map(|id| self.surface_origin(&id).map(|origin| Drawn::Surface { id, origin, clip: None })));
        drawing
    }

    /// The compositor's own pointer, for the places where no client sets one.
    pub(super) fn arrow_placement(&self) -> Option<(i32, i32)> {
        let shown = self.desktop.is_some() && !self.locked() && self.has_pointer && self.pointer.cursor.is_none();
        shown.then_some((self.pointer.position.0 as i32, self.pointer.position.1 as i32))
    }

    pub(super) fn desktop_hit(&self, x: f64, y: f64) -> Option<ObjectId> {
        for drawn in self.desktop_drawing().into_iter().rev() {
            match drawn {
                Drawn::Surface { id, clip, .. } if clip.is_none_or(|clip| clip.contains(x, y)) => {
                    let hit = self.surface_origin_wide(&id).and_then(|origin| self.hit_in_tree(&id, origin, x, y, 0));
                    if hit.is_some() {
                        return hit;
                    }
                }
                Drawn::Fill { rect, .. } if rect.contains(x, y) => return None,
                _ => {}
            }
        }
        None
    }

    fn is_launcher(&self, managed: &Managed) -> bool {
        let launcher = self.desktop.as_ref().and_then(|desktop| desktop.config.launcher.as_ref());
        launcher.is_some_and(|launcher| managed.app_id == *launcher)
    }

    /// Whether a toplevel is the bar or, before it is mapped, would become it.
    fn is_bar(&self, top: &ObjectId) -> bool {
        let Some(desktop) = &self.desktop else { return false };
        let named = |bar: &Bar| self.toplevels.get(top).is_some_and(|top| top.managed.window.is_none() && top.managed.app_id == bar.app_id);
        desktop.bar.as_ref() == Some(top) || desktop.config.bar.as_ref().is_some_and(named)
    }

    pub(super) fn is_bar_surface(&self, surface: &ObjectId) -> bool {
        self.toplevel_for_surface(surface).is_some_and(|top| self.is_bar(&top))
    }

    /// Asks a launcher that does not have the focus, or that a lock hides, to close.
    pub(super) fn close_launchers(&self) {
        let Some(desktop) = &self.desktop else { return };
        let kept = desktop.layout.focus().filter(|_| desktop.lock.is_none());
        for top in self.toplevels.values().filter(|top| top.managed.window.is_some() && self.is_launcher(&top.managed)) {
            if top.managed.window != kept {
                top.resource.close();
            }
        }
    }

    fn describe(&self, top: &ObjectId, id: WindowId, size: (i32, i32)) -> NewWindow {
        let managed = &self.toplevels[top].managed;
        NewWindow {
            id,
            parent: managed.parent,
            limits: managed.limits,
            size,
            floating: self.is_launcher(managed),
            fullscreen: managed.wants_fullscreen,
            maximized: managed.wants_maximized,
        }
    }

    /// Tells an unmapped client the size it will have; a floating one chooses for itself.
    pub(super) fn configure_unmapped(&mut self, top: &ObjectId) {
        if let Some(area) = self.bar_area().filter(|_| self.is_bar(top)) {
            self.send_configure(top, Configured { size: (area.width, area.height), kind: Kind::Tiled, activated: false, resizing: false });
            return;
        }
        let Some(desktop) = &self.desktop else { return };
        let id = desktop.next_window;
        let mut probe = desktop.layout.clone();
        probe.insert(self.describe(top, id, (0, 0)));
        let activated = probe.focus() == Some(id);
        let Some(placement) = probe.placement(id) else { return };
        let mut configured = self.wanted(&placement, top, activated);
        if placement.kind == Kind::Floating {
            configured.size = (0, 0);
        }
        self.send_configure(top, configured);
    }

    pub(super) fn map_window(&mut self, top: &ObjectId) {
        if self.is_bar(top) {
            self.map_bar(top);
            return;
        }
        let size = self.window_size(&self.toplevels[top].surface);
        let Some(id) = self.desktop.as_ref().map(|desktop| desktop.next_window) else { return };
        let new = self.describe(top, id, size);
        let Some(desktop) = &mut self.desktop else { return };
        desktop.next_window += 1;
        desktop.layout.insert(new);
        if let Some(top) = self.toplevels.get_mut(top) {
            top.managed.window = Some(id);
            if let Some(sent) = top.managed.sent.as_mut().filter(|sent| sent.size == (0, 0)) {
                sent.size = size;
            }
        }
        self.sync_desktop();
    }

    /// Gives the reserved rows to the first bar. A further one is never shown.
    fn map_bar(&mut self, top: &ObjectId) {
        let Some(desktop) = &mut self.desktop else { return };
        if desktop.bar.is_some() {
            self.toplevels[top].resource.close();
            return;
        }
        desktop.bar = Some(top.clone());
        self.sync_desktop();
    }

    /// Brings focus, configures and the scene in line with the layout, dropping windows that are gone.
    pub(super) fn sync_desktop(&mut self) {
        let live: BTreeSet<WindowId> = self.toplevels.values().filter(|top| top.mapped).filter_map(|top| top.managed.window).collect();
        let Some(desktop) = &mut self.desktop else { return };
        desktop.bar = desktop.bar.take().filter(|bar| self.toplevels.get(bar).is_some_and(|top| top.mapped));
        let bar = desktop.config.bar.as_ref().filter(|_| desktop.bar.is_some());
        desktop.layout.reserve(bar.map(|bar| bar.reserved).unwrap_or_default());
        for id in desktop.layout.ids() {
            if !live.contains(&id) {
                desktop.layout.remove(id);
            }
        }
        let floats = |window| desktop.layout.visible().iter().any(|placement| placement.window == window && placement.kind == Kind::Floating);
        if desktop.drag.is_some_and(|drag| !floats(drag.window)) {
            desktop.drag = None;
        }
        desktop.drop_stale_swipe();
        let placements: Vec<Placement> = desktop.layout.placements();
        let focus = desktop.layout.focus();
        let target = focus.and_then(|id| self.toplevel_of(id));
        if target != self.active_toplevel {
            self.move_focus(target);
        }
        for placement in &placements {
            self.configure_window(placement);
        }
        self.close_launchers();
        self.pending_present = true;
        self.refocus_pointer();
    }

    fn move_focus(&mut self, target: Option<ObjectId>) {
        let serial = self.next_serial();
        if let Some(old) = self.active_surface() {
            self.dismiss_popups(&old);
            self.leave_keyboard(&old, serial);
        }
        self.active_toplevel = target;
        if let Some(new) = self.active_surface() {
            self.enter_keyboard(&new, serial);
        }
        self.send_selection();
    }

    fn wanted(&self, placement: &Placement, top: &ObjectId, activated: bool) -> Configured {
        let size = (placement.content.width, placement.content.height);
        let size = if placement.kind == Kind::Tiled { self.toplevels[top].managed.limits.clamp(size) } else { size };
        let resizing = self.desktop.as_ref().and_then(|desktop| desktop.drag).is_some_and(|drag| drag.resizes(placement.window));
        Configured { size, kind: placement.kind, activated, resizing }
    }

    fn configure_window(&mut self, placement: &Placement) {
        let Some(top) = self.toplevel_of(placement.window) else { return };
        let wanted = self.wanted(placement, &top, self.active_toplevel.as_ref() == Some(&top));
        let data = &self.toplevels[&top];
        let settled = data.managed.sent == Some(wanted) && !data.managed.owed;
        if !settled && data.configures.unacked() < MAX_CONFIGURES_IN_FLIGHT {
            self.send_configure(&top, wanted);
        }
    }

    fn send_configure(&mut self, top: &ObjectId, configured: Configured) {
        let serial = self.next_serial();
        let Some(top) = self.toplevels.get_mut(top) else { return };
        let mut states = match configured.kind {
            Kind::Floating => vec![],
            Kind::Fullscreen => vec![xdg_toplevel::State::Fullscreen],
            Kind::Tiled if top.resource.version() >= TILED_STATES_SINCE => vec![
                xdg_toplevel::State::TiledLeft,
                xdg_toplevel::State::TiledRight,
                xdg_toplevel::State::TiledTop,
                xdg_toplevel::State::TiledBottom,
            ],
            Kind::Tiled | Kind::Maximized => vec![xdg_toplevel::State::Maximized],
        };
        if configured.activated {
            states.push(xdg_toplevel::State::Activated);
        }
        if configured.resizing {
            states.push(xdg_toplevel::State::Resizing);
        }
        let (width, height) = configured.size;
        if let Some(decoration) = &mut top.decoration {
            if std::mem::take(&mut decoration.owed) { decoration.resource.configure(decoration.mode); }
        }
        top.resource.configure(width, height, states.into_iter().flat_map(|state| (state as u32).to_ne_bytes()).collect());
        top.xdg_surface.configure(serial);
        top.configures.send(serial);
        top.activated = configured.activated;
        let resized = top.managed.sent.is_none_or(|sent| sent.size != configured.size);
        if resized && !top.managed.late {
            top.managed.resize = Some(serial);
        }
        top.managed.sent = Some(configured);
        top.managed.owed = false;
    }

    /// Sends the configure that a window still waits for, if it can have another one.
    pub(super) fn answer_window(&mut self, surface: &ObjectId) {
        let Some(desktop) = &self.desktop else { return };
        let Some((id, top)) = self.toplevels.iter().find(|(_, top)| top.surface == *surface) else { return };
        let id = id.clone();
        match top.managed.window.and_then(|window| desktop.layout.placement(window)) {
            Some(placement) => self.configure_window(&placement),
            None => self.answer_unmapped(&id),
        }
    }

    /// Applies the double-buffered xdg state of a commit. Returns false after a protocol error.
    pub(super) fn commit_window_state(&mut self, surface: &ObjectId) -> bool {
        if self.desktop.is_none() {
            return true;
        }
        if let Some(xdg) = self.xdg_surfaces.values_mut().find(|xdg| xdg.surface == *surface) {
            xdg.geometry = xdg.pending_geometry.or(xdg.geometry);
        }
        let Some(top) = self.toplevels.values_mut().find(|top| top.surface == *surface) else { return true };
        let limits = top.managed.pending_limits;
        if !limits.valid() {
            top.resource.post_error(xdg_toplevel::Error::InvalidSize as u32, "minimum size exceeds the maximum size");
            return false;
        }
        if limits != top.managed.limits {
            top.managed.limits = limits;
            if let Some((desktop, window)) = self.desktop.as_mut().zip(top.managed.window) {
                desktop.layout.set_limits(window, limits);
                self.sync_desktop();
            }
        }
        true
    }

    pub(super) fn window_committed(&mut self, top: &ObjectId) {
        let Some(data) = self.toplevels.get_mut(top) else { return };
        let Some(window) = data.managed.window else { return };
        if data.managed.resize.is_some_and(|serial| !data.configures.outstanding(serial)) {
            data.managed.resize = None;
        }
        let answered = data.configures.unacked() == 0;
        let surface = data.surface.clone();
        let size = self.window_size(&surface);
        if let Some(managed) = self.toplevels.get_mut(top).map(|top| &mut top.managed) {
            if managed.sent.is_some_and(|sent| sent.size == size) {
                managed.late = false;
            }
        }
        let Some(desktop) = &mut self.desktop else { return };
        let Some(placement) = desktop.layout.placement(window) else { return };
        if answered && placement.kind == Kind::Floating && size != (placement.content.width, placement.content.height) {
            desktop.layout.adopt_size(window, size);
            if let Some(sent) = self.toplevels.get_mut(top).and_then(|top| top.managed.sent.as_mut()) {
                sent.size = size;
            }
            self.sync_desktop();
        }
    }

    /// Whether the scene may be presented now. A resized tile keeps the previous frame on the output until its client
    /// answers or the hold ends, unless the client is itself waiting for a frame to be presented.
    pub(super) fn presentable(&mut self, now: Instant) -> bool {
        self.settle_swipe(now);
        if !self.pending_present {
            return false;
        }
        let Some(desktop) = &mut self.desktop else { return true };
        if desktop.lock.is_some() {
            desktop.hold_until = None;
            return true;
        }
        let Some(desktop) = &self.desktop else { return true };
        let waiting: Vec<ObjectId> = desktop
            .layout
            .visible()
            .into_iter()
            .filter(|placement| placement.kind != Kind::Floating)
            .filter_map(|placement| self.toplevel_of(placement.window))
            .filter(|top| {
                let top = &self.toplevels[top];
                top.managed.resize.is_some()
                    && top.managed.sent.is_some_and(|sent| sent.size != self.window_size(&top.surface))
                    && self.surfaces.get(&top.surface).is_some_and(|surface| surface.callbacks.is_empty())
            })
            .collect();
        let Some(desktop) = &mut self.desktop else { return true };
        if !waiting.is_empty() && now < *desktop.hold_until.get_or_insert(now + RESIZE_HOLD) {
            return false;
        }
        desktop.hold_until = None;
        for top in waiting {
            if let Some(top) = self.toplevels.get_mut(&top) {
                top.managed.late = true;
                top.managed.resize = None;
            }
        }
        true
    }

    /// How long a held frame may still wait.
    pub(super) fn hold_timeout(&self, now: Instant) -> Option<Duration> {
        self.desktop.as_ref()?.hold_until.map(|until| until.saturating_duration_since(now))
    }

    /// What the session loop waits for on behalf of the session, beside the clients' sockets and its own devices.
    pub(super) fn poll_fds(&self) -> Vec<rustix::event::PollFd<'_>> {
        let mut fds = self.selection.poll_fds();
        fds.extend(self.held_commit_poll_fds());
        fds.extend(self.control_poll_fds());
        fds.extend(self.desktop.iter().flat_map(|desktop| desktop.children.poll_fds()));
        fds
    }

    /// How soon the session loop must run again without any event. The loop sleeps for as long as nothing asks for it here,
    /// so whatever depends on the time has to. Two things stand apart: [`State::lock_at`], and
    /// [`State::hold_timeout`], which counts only while the output could take a frame.
    pub(super) fn wake_within(&self, now: Instant) -> Option<Duration> {
        let timeouts = [
            self.control_wake(), self.touchpad_timeout(), self.settle_wake(), self.lock_wake(now),
            self.selection.wake(now), self.held_commit_wake(now), self.notification_wake(now), self.repeat_wake(now),
            self.desktop.as_ref().and_then(|desktop| desktop.children.wake()),
        ];
        timeouts.into_iter().flatten().min()
    }

    pub(super) fn toplevel_request(&mut self, resource: &xdg_toplevel::XdgToplevel, request: xdg_toplevel::Request) {
        if self.desktop.is_none() || !self.toplevels.contains_key(&resource.id()) {
            return;
        }
        let top = resource.id();
        match request {
            xdg_toplevel::Request::SetParent { parent } => self.set_window_parent(resource, parent.map(|parent| parent.id())),
            xdg_toplevel::Request::SetTitle { title } => self.label_window(&top, |managed| managed.title = bounded(title)),
            xdg_toplevel::Request::SetAppId { app_id } => self.label_window(&top, |managed| managed.app_id = bounded(app_id)),
            xdg_toplevel::Request::SetMinSize { width, height } => self.limit_window(resource, (width, height), |limits| &mut limits.min),
            xdg_toplevel::Request::SetMaxSize { width, height } => self.limit_window(resource, (width, height), |limits| &mut limits.max),
            xdg_toplevel::Request::SetFullscreen { .. } => self.ask_window(&top, Asked::Fullscreen(true)),
            xdg_toplevel::Request::UnsetFullscreen => self.ask_window(&top, Asked::Fullscreen(false)),
            xdg_toplevel::Request::SetMaximized => self.ask_window(&top, Asked::Maximized(true)),
            xdg_toplevel::Request::UnsetMaximized => self.ask_window(&top, Asked::Maximized(false)),
            xdg_toplevel::Request::SetMinimized => self.ask_window(&top, Asked::Minimized),
            xdg_toplevel::Request::Move { serial, .. } => self.drag_for_client(resource, serial, None),
            xdg_toplevel::Request::Resize { serial, edges, .. } => self.drag_for_client(resource, serial, Some(edges)),
            _ => {}
        }
    }

    fn set_window_parent(&mut self, resource: &xdg_toplevel::XdgToplevel, parent: Option<ObjectId>) {
        let top = resource.id();
        let own_child = parent.as_ref() == Some(&top);
        let parent = parent.and_then(|parent| self.toplevels.get(&parent)?.managed.window);
        let Some((desktop, data)) = self.desktop.as_mut().zip(self.toplevels.get_mut(&top)) else { return };
        let accepted = !own_child && data.managed.window.is_none_or(|window| desktop.layout.set_parent(window, parent));
        if !accepted {
            resource.post_error(xdg_toplevel::Error::InvalidParent as u32, "a window cannot be its own ancestor");
            return;
        }
        data.managed.parent = parent;
        if data.managed.window.is_some() {
            self.sync_desktop();
        }
    }

    fn label_window(&mut self, top: &ObjectId, label: impl FnOnce(&mut Managed)) {
        if let Some(top) = self.toplevels.get_mut(top) {
            label(&mut top.managed);
        }
        #[cfg(feature = "cua-qualification")]
        self.sync_discovery();
    }

    fn limit_window(&mut self, resource: &xdg_toplevel::XdgToplevel, size: (i32, i32), side: impl FnOnce(&mut Limits) -> &mut (i32, i32)) {
        if size.0 < 0 || size.1 < 0 {
            resource.post_error(xdg_toplevel::Error::InvalidSize as u32, "negative size limit");
            return;
        }
        if let Some(top) = self.toplevels.get_mut(&resource.id()) {
            *side(&mut top.managed.pending_limits) = size;
        }
    }

    /// Applies a client's request for a window state and answers it with a configure, as xdg-shell requires.
    /// Nothing is minimized here, but Chromium stops drawing when it asks for that and goes on after a configure.
    fn ask_window(&mut self, top: &ObjectId, asked: Asked) {
        let Some((desktop, data)) = self.desktop.as_mut().zip(self.toplevels.get_mut(top)) else { return };
        data.managed.owed = true;
        match asked {
            Asked::Fullscreen(on) => data.managed.wants_fullscreen = on,
            Asked::Maximized(on) => data.managed.wants_maximized = on,
            Asked::Minimized => {}
        }
        if let Some(window) = data.managed.window {
            match asked {
                Asked::Fullscreen(on) => desktop.layout.set_fullscreen(window, on),
                Asked::Maximized(on) => desktop.layout.set_maximized(window, on),
                Asked::Minimized => {}
            }
            self.sync_desktop();
        } else {
            self.answer_unmapped(top);
        }
    }

    fn answer_unmapped(&mut self, top: &ObjectId) {
        let owed = self.toplevels.get(top).is_some_and(|top| {
            top.managed.owed && top.configures.started() && top.configures.unacked() < MAX_CONFIGURES_IN_FLIGHT
        });
        if owed {
            self.configure_unmapped(top);
        }
    }
}
