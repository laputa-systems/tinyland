use crate::layout::{Kind, Limits, WindowId};
use crate::positioner::{Complete, Rect};
use wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::{Mode, ZxdgToplevelDecorationV1};
use wayland_protocols::xdg::shell::server::{xdg_popup, xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_server::backend::ObjectId;

pub(crate) const MAX_UNACKED_CONFIGURES: usize = 32;

#[derive(Debug, Default)]
pub(crate) struct Configures {
    sent: Vec<u32>,
    /// The last one that `sent` had no room for. The client may still answer those.
    dropped: Option<u32>,
    acked: Option<u32>,
    /// The last one sent before the window was unmapped. An answer may have crossed that.
    void: Option<u32>,
}

impl Configures {
    pub(crate) fn send(&mut self, serial: u32) {
        if self.sent.len() == MAX_UNACKED_CONFIGURES {
            self.dropped = Some(self.sent.remove(0));
        }
        self.sent.push(serial);
    }

    pub(crate) fn ack(&mut self, serial: u32) -> bool {
        if let Some(index) = self.sent.iter().position(|sent| *sent == serial) {
            self.sent.drain(..=index);
            self.void = None;
            self.acked = Some(serial);
        } else if self.void.is_some_and(|last| serial <= last) {
            // After its next first commit a client cannot tell which configure answers that, so either does.
            if self.started() { self.acked = Some(serial); }
        } else if self.dropped.is_some_and(|last| serial <= last) && self.acked.is_none_or(|acked| acked < serial) {
            self.acked = Some(serial);
        } else {
            return false;
        }
        true
    }

    pub(crate) fn acked(&self) -> bool {
        self.acked.is_some()
    }

    pub(crate) fn started(&self) -> bool {
        self.acked.is_some() || !self.sent.is_empty()
    }

    pub(crate) fn outstanding(&self, serial: u32) -> bool {
        self.sent.contains(&serial)
    }

    pub(crate) fn unacked(&self) -> usize {
        self.sent.len()
    }

    pub(crate) fn reset(&mut self) {
        let void = self.sent.last().copied().or(self.void);
        *self = Configures { void, ..Default::default() };
    }
}

/// What a desktop configure told the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Configured {
    pub size: (i32, i32),
    pub kind: Kind,
    pub activated: bool,
    pub resizing: bool,
}

/// The longest title or app ID that is kept.
pub(crate) const MAX_LABEL_BYTES: usize = 256;

/// Desktop state of a toplevel; the kiosk leaves it at its default.
#[derive(Debug, Default)]
pub(crate) struct Managed {
    /// The window's identity while it is mapped.
    pub window: Option<WindowId>,
    pub title: String,
    pub app_id: String,
    pub parent: Option<WindowId>,
    pub limits: Limits,
    pub pending_limits: Limits,
    pub wants_fullscreen: bool,
    pub wants_maximized: bool,
    pub sent: Option<Configured>,
    /// A client request that must be answered with a configure even when nothing changed.
    pub owed: bool,
    /// The last configure that changed the size, until a commit follows its acknowledgment.
    pub resize: Option<u32>,
    /// The client missed a resize deadline and has not acknowledged anything since.
    pub late: bool,
}

#[derive(Debug)]
pub(crate) struct ToplevelData {
    pub resource: xdg_toplevel::XdgToplevel,
    pub xdg_surface: xdg_surface::XdgSurface,
    pub surface: ObjectId,
    pub configures: Configures,
    pub activated: bool,
    pub mapped: bool,
    pub managed: Managed,
    pub decoration: Option<Decoration>,
}

/// Who draws a window's title bar, for a client that asked.
#[derive(Debug)]
pub(crate) struct Decoration {
    pub resource: ZxdgToplevelDecorationV1,
    pub mode: Mode,
    /// The next configure has to say the mode.
    pub owed: bool,
}

impl ToplevelData {
    pub(crate) fn new(
        resource: xdg_toplevel::XdgToplevel,
        xdg_surface: xdg_surface::XdgSurface,
        surface: ObjectId,
    ) -> Self {
        ToplevelData {
            resource,
            xdg_surface,
            surface,
            configures: Configures::default(),
            activated: false,
            mapped: false,
            managed: Managed::default(),
            decoration: None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct PopupData {
    pub resource: xdg_popup::XdgPopup,
    pub xdg_surface: xdg_surface::XdgSurface,
    pub surface: ObjectId,
    pub parent: ObjectId,
    pub placement: Complete,
    pub geometry: Rect,
    pub configures: Configures,
    pub mapped: bool,
    pub dismissed: bool,
}

impl PopupData {
    pub(crate) fn live(&self) -> bool {
        self.mapped && !self.dismissed
    }
}

#[derive(Debug)]
pub(crate) struct XdgSurfaceData {
    pub wm_base: xdg_wm_base::XdgWmBase,
    pub surface: ObjectId,
    pub has_toplevel: bool,
    pub has_popup: bool,
    pub geometry: Option<(i32, i32, i32, i32)>,
    pub pending_geometry: Option<(i32, i32, i32, i32)>,
}

impl XdgSurfaceData {
    pub(crate) fn new(wm_base: xdg_wm_base::XdgWmBase, surface: ObjectId) -> Self {
        XdgSurfaceData {
            wm_base,
            surface,
            has_toplevel: false,
            has_popup: false,
            geometry: None,
            pending_geometry: None,
        }
    }
}
