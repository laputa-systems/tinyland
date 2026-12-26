//! Tells apps to leave out their title bars. Nothing is drawn in place of them: a window has its border, the bar names
//! the focused one, and bindings close and move windows.

use super::State;
use crate::shell::Decoration;
use wayland_protocols::xdg::decoration::zv1::server::zxdg_decoration_manager_v1::{self, ZxdgDecorationManagerV1};
use wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::{self, Mode, ZxdgToplevelDecorationV1};
use wayland_server::backend::ClientId;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum};

const VERSION: u32 = 2;

pub(super) fn create_global(dh: &DisplayHandle) {
    dh.create_global::<State, ZxdgDecorationManagerV1, ()>(VERSION, ());
}

impl State {
    fn wish_decoration(&mut self, resource: &ZxdgToplevelDecorationV1, mode: Mode) {
        let own = |decoration: &Decoration| decoration.resource == *resource;
        let Some(top) = self.toplevels.values_mut().find(|top| top.decoration.as_ref().is_some_and(own)) else { return };
        if let Some(decoration) = &mut top.decoration {
            decoration.mode = mode;
            decoration.owed = true;
        }
        top.managed.owed = true;
        let surface = top.surface.clone();
        self.answer_window(&surface);
    }
}

impl GlobalDispatch<ZxdgDecorationManagerV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZxdgDecorationManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZxdgDecorationManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZxdgDecorationManagerV1,
        request: zxdg_decoration_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let zxdg_decoration_manager_v1::Request::GetToplevelDecoration { id, toplevel } = request else { return };
        let resource = data_init.init(id, ());
        let Some(top) = state.toplevels.get_mut(&toplevel.id()) else { return };
        if top.decoration.is_some() {
            resource.post_error(zxdg_toplevel_decoration_v1::Error::AlreadyConstructed as u32, "the window already has a decoration object");
            return;
        }
        // Version 1 forbids this for a window that has a picture, and version 2 allows it. We don't mind either way.
        top.decoration = Some(Decoration { resource: resource.clone(), mode: Mode::ServerSide, owed: true });
        state.wish_decoration(&resource, Mode::ServerSide);
    }
}

impl Dispatch<ZxdgToplevelDecorationV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZxdgToplevelDecorationV1,
        request: zxdg_toplevel_decoration_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            // An app that insists on its own title bar keeps it.
            zxdg_toplevel_decoration_v1::Request::SetMode { mode: WEnum::Value(mode) } => state.wish_decoration(resource, mode),
            zxdg_toplevel_decoration_v1::Request::SetMode { .. } => {
                resource.post_error(zxdg_toplevel_decoration_v1::Error::InvalidMode as u32, "unknown decoration mode");
            }
            zxdg_toplevel_decoration_v1::Request::UnsetMode => state.wish_decoration(resource, Mode::ServerSide),
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &ZxdgToplevelDecorationV1, _data: &()) {
        let own = |decoration: &mut Decoration| decoration.resource == *resource;
        for top in state.toplevels.values_mut() { top.decoration.take_if(own); }
    }
}
