use super::{State, REPEATS_PER_SECOND, REPEAT_DELAY};
use crate::config::Action;
use crate::input::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT};
use crate::layout::{Edges, Kind, WindowId};
use crate::positioner::Rect;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};
use wayland_protocols::xdg::shell::server::xdg_toplevel;
use wayland_server::WEnum;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragKind {
    Move,
    Resize(Edges),
}

/// A floating window following the pointer until every button of the drag is released.
#[derive(Clone, Copy, Debug)]
pub(super) struct Drag {
    pub(super) window: WindowId,
    kind: DragKind,
    from: (f64, f64),
    start: Rect,
}

impl Drag {
    pub(super) fn resizes(&self, window: WindowId) -> bool {
        self.window == window && self.kind != DragKind::Move
    }
}

/// Input the desktop took for itself, whose releases must not reach a client either.
#[derive(Debug, Default)]
pub(super) struct Taken {
    pub(super) keys: BTreeSet<u16>,
    buttons: BTreeSet<u16>,
}

/// KEY_VOLUMEDOWN, KEY_VOLUMEUP, KEY_BRIGHTNESSDOWN and KEY_BRIGHTNESSUP: the keys that a person holds for more of the same.
const REPEATING: [u16; 4] = [114, 115, 224, 225];

/// The binding of a held key that runs again and again. Any other key ends it, and so does whatever lets go of the held keys.
pub(super) struct Repeat {
    code: u16,
    action: Action,
    next: Instant,
    /// The program that the action started last.
    program: Option<u32>,
}

fn edges(edge: xdg_toplevel::ResizeEdge) -> Option<Edges> {
    use xdg_toplevel::ResizeEdge as E;
    let edges = Edges {
        left: matches!(edge, E::Left | E::TopLeft | E::BottomLeft),
        right: matches!(edge, E::Right | E::TopRight | E::BottomRight),
        top: matches!(edge, E::Top | E::TopLeft | E::TopRight),
        bottom: matches!(edge, E::Bottom | E::BottomLeft | E::BottomRight),
    };
    (edges != Edges::default()).then_some(edges)
}

impl State {
    pub(super) fn run_action(&mut self, action: &Action) -> Result<(), String> {
        if self.locked() && *action != Action::Lock {
            return Err("the session is locked".into());
        }
        self.finish_swipe();
        let Some(desktop) = &mut self.desktop else { return Err("not a desktop session".into()) };
        let focus = desktop.layout.focus();
        let focused = || focus.ok_or_else(|| "no focused window".to_string());
        match action {
            Action::Lock => return self.lock(),
            Action::Screenshot(shot) => return self.screenshot(*shot),
            Action::Spawn(command) => return desktop.children.spawn(command),
            Action::Exit => {
                desktop.exit = true;
                return Ok(());
            }
            Action::Close => {
                let window = focused()?;
                if let Some(top) = self.toplevel_of(window).and_then(|top| self.toplevels.get(&top)) {
                    top.resource.close();
                }
                return Ok(());
            }
            Action::Focus(step) => desktop.layout.focus_step(*step),
            Action::FocusWindow(window) => {
                if !desktop.layout.focus_window(*window) {
                    return Err(format!("no window {window}"));
                }
            }
            Action::Swap(swap) => {
                focused()?;
                desktop.layout.swap(*swap);
            }
            Action::ResizeMaster(percent) => desktop.layout.resize_master(*percent),
            Action::MasterCount(change) => desktop.layout.change_master_count(*change),
            Action::Arrange(arrangement) => desktop.layout.set_arrangement(*arrangement),
            Action::ToggleLayout => desktop.layout.toggle_layout(),
            Action::PreviousView => desktop.layout.previous(),
            Action::Relative(step) => desktop.layout.show_workspace(desktop.layout.relative(*step)),
            Action::MoveRelative(step) => desktop.layout.move_to_workspace(focused()?, desktop.layout.relative(*step)),
            Action::Workspace(index) | Action::MoveToWorkspace(index)
                if (*index == crate::layout::ALL || desktop.config.style.tags.is_some()) && !desktop.layout.accepts(*index) => return Err("tag out of range".into()),
            Action::ToggleFloating => {
                let window = focused()?;
                desktop.layout.toggle_floating(window);
            }
            Action::ToggleFullscreen => {
                let window = focused()?;
                desktop.layout.set_fullscreen(window, !desktop.layout.is_fullscreen(window));
            }
            Action::Workspace(index) => desktop.layout.show_workspace(*index),
            Action::MoveToWorkspace(index) => {
                let window = focused()?;
                desktop.layout.move_to_workspace(window, *index);
            }
        }
        self.sync_desktop();
        Ok(())
    }

    /// Returns whether the desktop took the key, so that no client may see it.
    pub(super) fn take_key(&mut self, code: u16, down: bool) -> bool {
        let depressed = self.keyboard.modifiers()[0];
        let Some(desktop) = &mut self.desktop else { return false };
        if !down {
            desktop.repeat.take_if(|repeat| repeat.code == code);
            return desktop.taken.keys.remove(&code);
        }
        desktop.repeat = None;
        if desktop.lock.is_some() {
            desktop.taken.keys.insert(code);
            self.type_password(code);
            return true;
        }
        let Some(action) = desktop.config.binding(depressed, code).cloned() else { return false };
        desktop.taken.keys.insert(code);
        if REPEATING.contains(&code) {
            desktop.repeat = Some(Repeat { code, action: action.clone(), next: Instant::now() + REPEAT_DELAY, program: None });
        }
        self.run_bound(&action);
        true
    }

    fn run_bound(&mut self, action: &Action) {
        let failed = self.run_action(action).inspect_err(|error| eprintln!("TINYLAND_ACTION_FAILED {error}")).is_err();
        if failed && matches!(action, Action::Screenshot(_)) {
            self.screenshot_failed();
        }
        let Some(desktop) = &mut self.desktop else { return };
        if failed {
            desktop.repeat = None;
        } else if let (Some(repeat), Action::Spawn(_)) = (&mut desktop.repeat, action) {
            repeat.program = desktop.children.newest();
        }
    }

    pub(super) fn repeat_wake(&self, now: Instant) -> Option<Duration> {
        Some(self.desktop.as_ref()?.repeat.as_ref()?.next.saturating_duration_since(now))
    }

    /// Runs the binding of a held volume or brightness key again. It is not made up for if this comes late.
    pub(super) fn service_repeat(&mut self, now: Instant) {
        let depressed = self.keyboard.modifiers()[0];
        let Some(desktop) = &mut self.desktop else { return };
        let Some(repeat) = desktop.repeat.as_mut().filter(|repeat| repeat.next <= now) else { return };
        if desktop.config.binding(depressed, repeat.code) != Some(&repeat.action) {
            desktop.repeat = None;
            return;
        }
        repeat.next = now + Duration::from_secs(1) / REPEATS_PER_SECOND;
        // Programs that take longer than that would go on after the key is released.
        if repeat.program.is_some_and(|program| desktop.children.runs(program)) {
            return;
        }
        let action = repeat.action.clone();
        self.run_bound(&action);
    }

    fn window_at_pointer(&self) -> Option<WindowId> {
        let (x, y) = self.pointer.position;
        let popup_root = self
            .surface_at(x, y)
            .and_then(|surface| self.tree_root(&surface))
            .and_then(|(root, _)| self.popup_root(&root));
        if let Some(window) = popup_root.and_then(|root| self.window_of(&root)) {
            return Some(window);
        }
        let shown = self.desktop.as_ref()?.layout.visible();
        shown.iter().rev().find(|placement| placement.outer().contains(x, y)).map(|placement| placement.window)
    }

    pub(super) fn follow_pointer(&mut self) {
        if !self.pointer.pressed.is_empty() || self.swiping() || self.dragging() || self.locked()
            || !self.desktop.as_ref().is_some_and(|desktop| desktop.config.focus_follows_pointer) {
            return;
        }
        let Some(window) = self.window_at_pointer() else { return };
        if self.desktop.as_ref().and_then(|desktop| desktop.layout.focus()) != Some(window) {
            self.run_bound(&Action::FocusWindow(window));
        }
    }

    pub(super) fn focus_scroll(&mut self, down: bool) -> bool {
        if self.locked() || self.dragging() || !self.pointer.pressed.is_empty()
            || !self.desktop.as_ref().is_some_and(|desktop| desktop.config.grabs_pointer(self.keyboard.modifiers()[0])) {
            return false;
        }
        self.run_bound(&Action::Focus(if down { crate::layout::Step::Next } else { crate::layout::Step::Previous }));
        true
    }

    /// Returns whether the desktop took the button, so that no client may see it.
    pub(super) fn take_button(&mut self, button: u16, down: bool) -> bool {
        let depressed = self.keyboard.modifiers()[0];
        let Some(desktop) = &mut self.desktop else { return false };
        if !down {
            let taken = desktop.taken.buttons.remove(&button);
            if taken && desktop.taken.buttons.is_empty() && desktop.drag.take().is_some() {
                self.sync_desktop();
            }
            return taken;
        }
        if desktop.lock.is_some() || desktop.drag.is_some() || desktop.taken.buttons.contains(&button) {
            desktop.taken.buttons.insert(button);
            return true;
        }
        if !self.pointer.pressed.is_empty() {
            return false;
        }
        let grabs = desktop.config.grabs_pointer(depressed) && matches!(button, BTN_LEFT | BTN_MIDDLE | BTN_RIGHT);
        let Some(window) = self.window_at_pointer() else { return false };
        let Some(desktop) = &mut self.desktop else { return false };
        if desktop.layout.focus() != Some(window) {
            desktop.layout.focus_window(window);
            self.sync_desktop();
        }
        if !grabs {
            return false;
        }
        if let Some(desktop) = &mut self.desktop {
            desktop.taken.buttons.insert(button);
        }
        if button == BTN_MIDDLE {
            self.run_bound(&Action::ToggleFloating);
        } else {
            self.drag_from_anywhere(window, button);
        }
        true
    }

    /// Starts the modifier drag: the left button moves a window and the right one resizes its nearest corner.
    fn drag_from_anywhere(&mut self, window: WindowId, button: u16) {
        let Some(desktop) = &mut self.desktop else { return };
        let Some(placement) = desktop.layout.placement(window) else { return };
        let (x, y) = self.pointer.position;
        if placement.kind == Kind::Tiled {
            // A resize starts from the size the window has, and the user gives it the new one.
            if button == BTN_RIGHT {
                desktop.layout.float_at(window, placement.content);
            } else {
                desktop.layout.float_from(window, placement.content, (x as i32, y as i32));
            }
        }
        let rect = placement.content;
        let left = x < f64::from(rect.x) + f64::from(rect.width) / 2.0;
        let top = y < f64::from(rect.y) + f64::from(rect.height) / 2.0;
        let corner = Edges { left, right: !left, top, bottom: !top };
        self.start_drag(window, if button == BTN_RIGHT { DragKind::Resize(corner) } else { DragKind::Move });
    }

    fn start_drag(&mut self, window: WindowId, kind: DragKind) {
        let from = self.pointer.position;
        let Some(desktop) = &mut self.desktop else { return };
        let Some(placement) = desktop.layout.placement(window).filter(|placement| placement.kind == Kind::Floating) else { return };
        if let DragKind::Resize(edges) = kind {
            desktop.layout.hold_opposite_edges(window, edges);
        }
        desktop.taken.buttons.extend(self.pointer.pressed.drain(..));
        desktop.drag = Some(Drag { window, kind, from, start: placement.content });
        self.sync_desktop();
    }

    pub(super) fn dragging(&self) -> bool {
        self.desktop.as_ref().is_some_and(|desktop| desktop.drag.is_some())
    }

    /// Moves or resizes the dragged window to follow the pointer. Returns false when nothing is dragged.
    pub(super) fn drag_window(&mut self) -> bool {
        let (x, y) = self.pointer.position;
        let Some(desktop) = &mut self.desktop else { return false };
        let Some(drag) = desktop.drag else { return false };
        let (dx, dy) = ((x - drag.from.0).round() as i32, (y - drag.from.1).round() as i32);
        match drag.kind {
            DragKind::Move => desktop.layout.move_float(drag.window, drag.start.x + dx, drag.start.y + dy),
            DragKind::Resize(edges) => {
                let side = |size: i32, change: i32, near: bool, far: bool| size + i32::from(far) * change - i32::from(near) * change;
                let width = side(drag.start.width, dx, edges.left, edges.right);
                let height = side(drag.start.height, dy, edges.top, edges.bottom);
                desktop.layout.resize_float(drag.window, (width, height));
            }
        }
        self.sync_desktop();
        true
    }

    /// Starts the move or resize a client asked for while it holds the pointer button on its own floating window.
    pub(super) fn drag_for_client(&mut self, resource: &xdg_toplevel::XdgToplevel, serial: u32, edge: Option<WEnum<xdg_toplevel::ResizeEdge>>) {
        use wayland_server::Resource;
        let kind = match edge {
            None => DragKind::Move,
            Some(WEnum::Value(edge)) => match edges(edge) {
                Some(edges) => DragKind::Resize(edges),
                None => return,
            },
            Some(WEnum::Unknown(_)) => {
                resource.post_error(xdg_toplevel::Error::InvalidResizeEdge as u32, "unknown resize edge");
                return;
            }
        };
        let Some(top) = self.toplevels.get(&resource.id()) else { return };
        let holds_button = serial <= self.serial
            && !self.pointer.pressed.is_empty()
            && self.pointer.focus.as_ref().and_then(|focus| self.tree_root(focus)).is_some_and(|(root, _)| root == top.surface);
        if let Some(window) = top.managed.window.filter(|_| holds_button) {
            self.start_drag(window, kind);
        }
    }
}
