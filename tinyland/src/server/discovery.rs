use std::collections::HashMap;
use wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1};
use wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use wayland_server::backend::{ClientId, GlobalId, ObjectId};
use super::{Connection, State};

#[derive(Default)]
pub(super) struct Discovery {
    global: Option<GlobalId>,
    next_id: u64,
    windows: HashMap<ObjectId, Window>,
    lists: Vec<List>,
}

struct Window { identifier: String, title: String, app_id: String }
struct List { resource: ExtForeignToplevelListV1, stopped: bool, handles: HashMap<ObjectId, ExtForeignToplevelHandleV1> }

impl Discovery {
    /// The identifier of the window a handle names, while it is open.
    pub(super) fn identifier(&self, handle: &ExtForeignToplevelHandleV1) -> Option<String> {
        let (id, _) = self.lists.iter().flat_map(|list| &list.handles).find(|(_, known)| *known == handle)?;
        self.identifier_of(id).map(str::to_owned)
    }

    pub(super) fn identifier_of(&self, toplevel: &ObjectId) -> Option<&str> {
        Some(&self.windows.get(toplevel)?.identifier)
    }

    pub(super) fn window(&self, identifier: &str) -> Option<&ObjectId> {
        self.windows.iter().find(|(_, window)| window.identifier == identifier).map(|(id, _)| id)
    }
}

impl State {
    pub(super) fn sync_discovery(&mut self) {
        if !self.agents.offered.observe { return; }
        let live: HashMap<_, _> = self.toplevels.iter().filter(|(_, top)| top.mapped).map(|(id, top)| (id.clone(), (top.managed.title.clone(), top.managed.app_id.clone()))).collect();
        self.discovery.windows.retain(|id, _| live.contains_key(id));
        if !self.observable() {
            for list in self.discovery.lists.drain(..) {
                for handle in list.handles.into_values() { if handle.is_alive() { handle.closed(); } }
                if list.resource.is_alive() && !list.stopped { list.resource.finished(); }
            }
            return;
        }
        if self.discovery.global.is_none() {
            self.discovery.global = Some(self.dh.create_global::<State, ExtForeignToplevelListV1, ()>(1, ()));
        }
        self.discovery.lists.retain(|list| list.resource.is_alive() || list.handles.values().any(Resource::is_alive));
        for list in &mut self.discovery.lists {
            list.handles.retain(|id, handle| {
                if !live.contains_key(id) { if handle.is_alive() { handle.closed(); } false } else { true }
            });
        }
        for (id, (title, app_id)) in live {
            let window = self.discovery.windows.entry(id.clone()).or_insert_with(|| {
                self.discovery.next_id = self.discovery.next_id.checked_add(1).expect("toplevel identifier exhaustion");
                Window { identifier: self.discovery.next_id.to_string(), title: title.clone(), app_id: app_id.clone() }
            });
            for list in &mut self.discovery.lists {
                if let Some(handle) = list.handles.get(&id) {
                    if handle.is_alive() && (window.title != title || window.app_id != app_id) {
                        if window.title != title { handle.title(title.clone()); }
                        if window.app_id != app_id { handle.app_id(app_id.clone()); }
                        handle.done();
                    }
                } else if !list.stopped && list.resource.is_alive() {
                    let Ok(client) = self.dh.get_client(list.resource.id()) else { continue };
                    let Ok(handle) = client.create_resource::<ExtForeignToplevelHandleV1, (), State>(&self.dh, 1, ()) else {
                        super::display_error::post(&list.resource, super::display_error::DisplayError::NoMemory, "cannot create toplevel handle");
                        continue;
                    };
                    list.resource.toplevel(&handle);
                    handle.identifier(window.identifier.clone());
                    handle.title(title.clone());
                    handle.app_id(app_id.clone());
                    handle.done();
                    list.handles.insert(id.clone(), handle);
                }
            }
            window.title = title;
            window.app_id = app_id;
        }
    }
}

impl GlobalDispatch<ExtForeignToplevelListV1, ()> for State {
    fn bind(state: &mut Self, _: &DisplayHandle, _: &Client, resource: New<ExtForeignToplevelListV1>, _: &(), init: &mut DataInit<'_, Self>) {
        let resource = init.init(resource, ());
        if state.locked() { resource.finished(); return; }
        state.discovery.lists.push(List { resource, stopped: false, handles: HashMap::new() });
        state.sync_discovery();
    }
    fn can_view(client: Client, _: &()) -> bool { client.get_data::<Connection>().is_some_and(|connection| connection.observer) }
}
impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn request(state: &mut Self, _: &Client, resource: &ExtForeignToplevelListV1, request: ext_foreign_toplevel_list_v1::Request, _: &(), _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        if let ext_foreign_toplevel_list_v1::Request::Stop = request {
            if let Some(list) = state.discovery.lists.iter_mut().find(|list| list.resource == *resource && !list.stopped) {
                list.stopped = true;
                resource.finished();
            }
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &ExtForeignToplevelListV1, _: &()) {
        if let Some(list) = state.discovery.lists.iter_mut().find(|list| list.resource == *resource) { list.stopped = true; }
    }
}
impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn request(_: &mut Self, _: &Client, _: &ExtForeignToplevelHandleV1, _: ext_foreign_toplevel_handle_v1::Request, _: &(), _: &DisplayHandle, _: &mut DataInit<'_, Self>) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{ToplevelData, XdgSurfaceData};
    use super::super::{agent_grants::Grants, new_display, Keyboard};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use wayland_protocols::xdg::shell::server::{xdg_surface, xdg_toplevel, xdg_wm_base};
    use wayland_server::protocol::wl_surface;

    #[test]
    fn mapping_and_remapping_keep_handles_unique_and_consistent() {
        let mut display = new_display().unwrap();
        let mut dh = display.handle();
        let (mut socket, server) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        let client = dh.insert_client(server, Arc::new(Connection { observer: true, ..Default::default() })).unwrap();
        let mut state = State::new(dh.clone(), (2, 1), Keyboard::new().unwrap());
        state.sync_discovery();
        assert!(state.discovery.global.is_none());
        state.offer_agents(Grants { observe: true, input: false });
        let surface = client.create_resource::<wl_surface::WlSurface, (), State>(&dh, 1, ()).unwrap();
        let base = client.create_resource::<xdg_wm_base::XdgWmBase, (), State>(&dh, 1, ()).unwrap();
        let xdg = client.create_resource::<xdg_surface::XdgSurface, (), State>(&dh, 1, ()).unwrap();
        let top = client.create_resource::<xdg_toplevel::XdgToplevel, (), State>(&dh, 1, ()).unwrap();
        state.xdg_surfaces.insert(xdg.id(), XdgSurfaceData::new(base, surface.id()));
        state.toplevels.insert(top.id(), ToplevelData::new(top.clone(), xdg, surface.id()));
        for _ in 0..2 {
            let resource = client.create_resource::<ExtForeignToplevelListV1, (), State>(&dh, 1, ()).unwrap();
            state.discovery.lists.push(List { resource, stopped: false, handles: HashMap::new() });
        }
        state.sync_discovery();
        assert!(state.discovery.windows.is_empty());
        assert!(state.discovery.lists.iter().all(|list| list.handles.is_empty()));
        state.toplevels.get_mut(&top.id()).unwrap().mapped = true;
        state.sync_discovery();
        let first = state.discovery.windows[&top.id()].identifier.clone();
        assert!(state.discovery.lists.iter().all(|list| list.handles.len() == 1));
        assert_ne!(state.discovery.lists[0].handles[&top.id()].id(), state.discovery.lists[1].handles[&top.id()].id());
        let handle_id = state.discovery.lists[0].handles[&top.id()].id().protocol_id();
        display.flush_clients().unwrap();
        let mut bytes = Vec::new();
        let _ = socket.read_to_end(&mut bytes);
        let mut events = Vec::new();
        let mut offset = 0;
        while offset < bytes.len() {
            let id = u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap());
            let header = u32::from_ne_bytes(bytes[offset + 4..offset + 8].try_into().unwrap());
            if id == handle_id { events.push(header as u16); }
            offset += (header >> 16) as usize;
        }
        assert_eq!(events, [4, 2, 3, 1]);
        let list_id = state.discovery.lists[0].resource.id().protocol_id();
        socket.write_all(&list_id.to_ne_bytes()).unwrap();
        socket.write_all(&(8u32 << 16).to_ne_bytes()).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        assert!(state.discovery.lists[0].stopped);
        assert_eq!(state.discovery.lists[0].handles.len(), 1);
        state.toplevels.get_mut(&top.id()).unwrap().mapped = false;
        state.sync_discovery();
        assert!(state.discovery.lists.iter().all(|list| list.handles.is_empty()));
        display.flush_clients().unwrap();
        let mut bytes = Vec::new();
        let _ = socket.read_to_end(&mut bytes);
        assert!(bytes.windows(8).any(|message| message[..4] == handle_id.to_ne_bytes() && message[4..] == (8u32 << 16).to_ne_bytes()));
        state.toplevels.get_mut(&top.id()).unwrap().mapped = true;
        state.sync_discovery();
        assert_ne!(state.discovery.windows[&top.id()].identifier, first);
        assert!(state.discovery.lists[0].handles.is_empty());
        assert_eq!(state.discovery.lists[1].handles.len(), 1);
    }

    #[test]
    fn lock_removes_discovery_and_closes_existing_handles() {
        use crate::config::DesktopConfig;
        use super::super::{desktop::Desktop, lock::Lock, children::Children};
        let mut display = new_display().unwrap();
        let mut dh = display.handle();
        let (mut socket, server) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        let client = dh.insert_client(server, Arc::new(Connection { observer: true, ..Default::default() })).unwrap();
        let mut state = State::new(dh.clone(), (2, 1), Keyboard::new().unwrap());
        let config = DesktopConfig::parse("gap 4\nborder 2\nmaster-percent 50\nfocused-border f0f0f0\nnormal-border 707070\npointer-modifier super\n").unwrap();
        state.desktop = Some(Desktop::new(config, (2, 1), Children::new(Vec::new())));
        state.offer_agents(Grants { observe: true, input: false });
        state.sync_discovery();
        assert!(state.discovery.global.is_some());
        let global = state.discovery.global.clone();
        let resource = client.create_resource::<ExtForeignToplevelListV1, (), State>(&dh, 1, ()).unwrap();
        state.discovery.lists.push(List { resource, stopped: false, handles: HashMap::new() });
        let surface = client.create_resource::<wl_surface::WlSurface, (), State>(&dh, 1, ()).unwrap();
        let xdg = client.create_resource::<xdg_surface::XdgSurface, (), State>(&dh, 1, ()).unwrap();
        let top = client.create_resource::<xdg_toplevel::XdgToplevel, (), State>(&dh, 1, ()).unwrap();
        let mut window = ToplevelData::new(top.clone(), xdg, surface.id());
        window.mapped = true;
        state.toplevels.insert(top.id(), window);
        state.sync_discovery();
        let identifier = state.discovery.windows[&top.id()].identifier.clone();
        let handle_id = state.discovery.lists[0].handles[&top.id()].id().protocol_id();
        display.flush_clients().unwrap();
        let mut bytes = Vec::new();
        let _ = socket.read_to_end(&mut bytes);
        state.desktop.as_mut().unwrap().lock = Some(Lock::new());
        state.sync_discovery();
        assert!(state.discovery.global.is_some());
        assert!(state.discovery.lists.is_empty());
        display.flush_clients().unwrap();
        bytes.clear();
        let _ = socket.read_to_end(&mut bytes);
        assert!(bytes.windows(8).any(|message| message[..4] == handle_id.to_ne_bytes() && message[4..] == (8u32 << 16).to_ne_bytes()));
        socket.write_all(&1u32.to_ne_bytes()).unwrap();
        socket.write_all(&((12u32 << 16) | 1).to_ne_bytes()).unwrap();
        socket.write_all(&2u32.to_ne_bytes()).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        display.flush_clients().unwrap();
        bytes.clear();
        let _ = socket.read_to_end(&mut bytes);
        let global_name = u32::from_ne_bytes(bytes[8..12].try_into().unwrap());
        let interface = b"ext_foreign_toplevel_list_v1\0";
        let mut request = Vec::new();
        request.extend_from_slice(&2u32.to_ne_bytes());
        let padded = (interface.len() + 3) & !3;
        request.extend_from_slice(&(((8 + 4 + 4 + padded + 4 + 4) as u32) << 16).to_ne_bytes());
        request.extend_from_slice(&global_name.to_ne_bytes());
        request.extend_from_slice(&(interface.len() as u32).to_ne_bytes());
        request.extend_from_slice(interface);
        request.resize(8 + 4 + 4 + padded, 0);
        request.extend_from_slice(&1u32.to_ne_bytes());
        request.extend_from_slice(&3u32.to_ne_bytes());
        socket.write_all(&request).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        display.flush_clients().unwrap();
        bytes.clear();
        let _ = socket.read_to_end(&mut bytes);
        assert_eq!(bytes, [3u32.to_ne_bytes(), ((8u32 << 16) | 1).to_ne_bytes()].concat());
        assert!(state.discovery.lists.is_empty());
        state.desktop.as_mut().unwrap().lock = None;
        state.sync_discovery();
        assert_eq!(state.discovery.global, global);
        assert!(state.discovery.lists.is_empty());
        assert_eq!(state.discovery.windows[&top.id()].identifier, identifier);
        state.desktop.as_mut().unwrap().lock = Some(Lock::new());
        state.sync_discovery();
        assert_eq!(state.discovery.global, global);
    }
}
