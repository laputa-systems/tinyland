//! Requests that a program may not make, or whose answer nothing else checks.

use super::*;
use wayland_protocols::xdg::shell::server::xdg_positioner;
use wayland_server::protocol::{wl_shm, wl_subcompositor};

/// Which object the program was told to have misused, and with which code. It is disconnected then.
fn error(bytes: &[u8]) -> Option<(u32, u32)> {
    messages(bytes).iter().find(|(object, opcode, _)| (*object, *opcode) == (1, 0)).map(|(_, _, args)| (args[0], args[1]))
}

const BASE: u32 = 3;

/// A program that has bound a global as object 3.
fn bound(interface: &str, version: u32) -> Fixture {
    let mut f = Fixture::with_output((100, 50));
    create_globals(&f.state.dh, 4, 2);
    let mut name = interface.as_bytes().to_vec();
    name.push(0);
    let length = name.len() as u32;
    name.resize(name.len().next_multiple_of(4), 0);
    let words: Vec<u32> = name.chunks(4).map(|word| u32::from_ne_bytes(word.try_into().unwrap())).collect();
    let globals = messages(&f.request_id(1, 1, &[2]));
    let global = globals.iter().find(|(_, _, args)| args[1] == length && args[2..].starts_with(&words)).unwrap().2[0];
    let mut args = vec![global, length];
    args.extend(&words);
    args.extend([version, BASE]);
    f.request_id(2, 0, &args);
    f
}

const GET_XDG_SURFACE: u16 = 2;
const GET_TOPLEVEL: u16 = 1;
const GET_POPUP: u16 = 2;
const SET_GEOMETRY: u16 = 3;
const ACK: u16 = 4;

#[test]
fn an_xdg_surface_has_one_role_and_a_real_geometry() {
    use xdg_surface::Error;
    const XDG: u32 = 4;
    let started = || {
        let mut f = bound("xdg_wm_base", 2);
        let surface = f.surface().id().protocol_id();
        assert_eq!(error(&f.request_id(BASE, GET_XDG_SURFACE, &[XDG, surface])), None);
        f
    };
    let with_positioner = |f: &mut Fixture, id: u32| {
        f.request_id(BASE, 1, &[id]);
        f.request_id(id, 1, &[10, 10]);
        f.request_id(id, 2, &[0, 0, 1, 1]);
    };
    let constructed = Some((XDG, Error::AlreadyConstructed as u32));

    let mut f = started();
    assert_eq!(error(&f.request_id(XDG, ACK, &[1])), Some((XDG, Error::NotConstructed as u32)));
    let mut f = started();
    f.request_id(XDG, GET_TOPLEVEL, &[5]);
    assert_eq!(error(&f.request_id(XDG, GET_TOPLEVEL, &[6])), constructed);
    let mut f = started();
    f.request_id(XDG, GET_TOPLEVEL, &[5]);
    with_positioner(&mut f, 6);
    assert_eq!(error(&f.request_id(XDG, GET_POPUP, &[7, 0, 6])), constructed);

    let with_popup = || {
        let mut f = started();
        f.request_id(XDG, GET_TOPLEVEL, &[5]);
        let surface = f.surface().id().protocol_id();
        f.request_id(BASE, GET_XDG_SURFACE, &[6, surface]);
        with_positioner(&mut f, 7);
        assert_eq!(error(&f.request_id(6, GET_POPUP, &[8, XDG, 7])), None);
        f
    };
    let constructed = Some((6, Error::AlreadyConstructed as u32));
    assert_eq!(error(&with_popup().request_id(6, GET_TOPLEVEL, &[9])), constructed);
    assert_eq!(error(&with_popup().request_id(6, GET_POPUP, &[9, XDG, 7])), constructed);

    for (width, height) in [(0, 1), (1, 0), (-1i32 as u32, 1), (1, -1i32 as u32)] {
        let refused = error(&started().request_id(XDG, SET_GEOMETRY, &[0, 0, width, height]));
        assert_eq!(refused, Some((XDG, Error::InvalidSize as u32)), "{width} x {height}");
    }
    assert_eq!(error(&started().request_id(XDG, SET_GEOMETRY, &[0, 0, 1, 1])), None);
}

#[test]
fn a_positioner_refuses_what_no_popup_could_follow() {
    const POSITIONER: u32 = 4;
    let ask = |opcode: u16, args: &[u32]| {
        let mut f = bound("xdg_wm_base", 2);
        f.request_id(BASE, 1, &[POSITIONER]);
        error(&f.request_id(POSITIONER, opcode, args))
    };
    let invalid = Some((POSITIONER, xdg_positioner::Error::InvalidInput as u32));
    let minus = -1i32 as u32;
    for size in [[0, 1], [1, 0]] { assert_eq!(ask(1, &size), invalid, "size {size:?}"); }
    for size in [[minus, 0], [0, minus]] { assert_eq!(ask(2, &[0, 0, size[0], size[1]]), invalid, "anchor rectangle {size:?}"); }
    assert_eq!(ask(2, &[minus, minus, 0, 0]), None, "a point outside of the window is a place");
    for opcode in [3, 4] {
        assert_eq!(ask(opcode, &[8]), None);
        assert_eq!(ask(opcode, &[9]), invalid, "there is no ninth side");
    }
    assert_eq!(ask(5, &[63]), None);
    assert_eq!(ask(5, &[64]), None, "what a later version adds is left out");
}

#[test]
fn subsurfaces_need_another_parent_and_nest_only_so_deep() {
    let refused = |object: &wl_subcompositor::WlSubcompositor| Some((object.id().protocol_id(), wl_subcompositor::Error::BadSurface as u32));
    let made = || {
        let mut f = Fixture::new();
        let object = f.client.create_resource::<wl_subcompositor::WlSubcompositor, (), State>(&f.state.dh, 1, ()).unwrap();
        let surface = f.surface().id().protocol_id();
        (f, object, surface)
    };
    let (mut f, object, surface) = made();
    assert_eq!(error(&f.request(&object, 1, &[2, surface, surface])), refused(&object));

    // From the top down, and then a chain below a chain.
    let (mut f, object, mut parent) = made();
    for id in 2.. {
        let child = f.surface().id().protocol_id();
        let answer = error(&f.request(&object, 1, &[id, child, parent]));
        if answer.is_some() {
            assert_eq!((id, answer), (65, refused(&object)), "63 below the first are allowed");
            break;
        }
        parent = child;
    }
    let (mut f, object, top) = made();
    let mut chains = [top, f.surface().id().protocol_id()];
    let roots = chains;
    for id in 2..66 {
        let chain = &mut chains[id as usize % 2];
        let child = f.surface().id().protocol_id();
        assert_eq!(error(&f.request(&object, 1, &[id, child, *chain])), None);
        *chain = child;
    }
    assert_eq!(error(&f.request(&object, 1, &[66, roots[1], chains[0]])), refused(&object), "33 below 33 are too many");
}

#[test]
fn each_pixel_format_is_taken_as_what_it_is() {
    use wl_shm::Format;
    const POOL: u32 = 4;
    let make = |format: u32| {
        let mut f = bound("wl_shm", 1);
        let file = tempfile::tempfile().unwrap();
        file.set_len(8).unwrap();
        super::clipboard::send_with_fd(&f.socket, &[BASE, 16 << 16, POOL, 8].iter().flat_map(|word| word.to_ne_bytes()).collect::<Vec<u8>>(), file);
        f.display.dispatch_clients(&mut f.state).unwrap();
        assert!(f.events().is_empty());
        let answer = error(&f.request_id(POOL, 0, &[5, 0, 2, 1, 8, format]));
        (answer, f.state.buffers.values().next().map(|(_, data)| data.format))
    };
    assert_eq!(make(Format::Argb8888 as u32), (None, Some(ShmFormat::Argb8888)));
    assert_eq!(make(Format::Xrgb8888 as u32), (None, Some(ShmFormat::Xrgb8888)));
    assert_eq!(make(Format::Abgr8888 as u32), (None, Some(ShmFormat::Abgr8888)));
    assert_eq!(make(Format::Xbgr8888 as u32), (None, Some(ShmFormat::Xbgr8888)));
    for other in [Format::Rgb565 as u32, 12345] {
        assert_eq!(make(other), (Some((POOL, wl_shm::Error::InvalidFormat as u32)), None));
    }
}

#[test]
fn a_window_enters_the_outputs_that_its_own_program_knows() {
    let mut f = bound("wl_output", 2);
    let mut other = f.peer();
    let theirs = other.client.create_resource::<wl_output::WlOutput, (), State>(&f.state.dh, 2, ()).unwrap();
    f.state.outputs.push((other.client.id(), theirs));
    let (_, _, events) = mapped_toplevel(&mut f, 10);
    let entered: Vec<_> = events.iter().filter(|(object, opcode, args)| *object >= 0xff00_0000 && *opcode == 0 && *args == [BASE]).collect();
    assert_eq!(entered.len(), 1, "{events:?}");
    f.display.flush_clients().unwrap();
    assert!(drain_socket(&mut other.socket).is_empty());

    for id in 4.. {
        let answer = wire_bind(&mut f, id);
        if answer.is_some() {
            assert_eq!((id, answer), (BASE + MAX_OUTPUTS_PER_CLIENT as u32, Some((1, DISPLAY_NO_MEMORY))));
            break;
        }
        assert_eq!(f.state.outputs.len(), (id - 1) as usize);
    }
}

/// Binds the output once more.
fn wire_bind(f: &mut Fixture, id: u32) -> Option<(u32, u32)> {
    let mut args = vec![4, 10];
    args.extend(b"wl_output\0\0\0".chunks(4).map(|word| u32::from_ne_bytes(word.try_into().unwrap())));
    args.extend([2, id]);
    error(&f.request_id(2, 0, &args))
}

#[test]
fn a_program_has_a_limit_of_sources_and_devices_for_copies() {
    for (opcode, limit) in [(0, MAX_SOURCES_PER_CLIENT), (1, MAX_DEVICES_PER_CLIENT)] {
        let mut f = bound("wl_data_device_manager", 3);
        let seat = f.client.create_resource::<wl_seat::WlSeat, (), State>(&f.state.dh, 5, ()).unwrap();
        let args = |id: u32| if opcode == 0 { vec![id] } else { vec![id, seat.id().protocol_id()] };
        let first = BASE + 1;
        for number in 0..limit as u32 {
            assert_eq!(error(&f.request_id(BASE, opcode, &args(first + number))), None);
        }
        let held = |f: &Fixture| f.state.selection.sources.len() + f.state.selection.devices.len();
        assert_eq!(held(&f), limit);
        f.request_id(first, if opcode == 0 { 1 } else { 2 }, &[]);
        assert_eq!(held(&f), limit - 1);
        assert_eq!(error(&f.request_id(BASE, opcode, &args(first))), None, "one that is gone makes room");
        assert_eq!(error(&f.request_id(BASE, opcode, &args(first + limit as u32))), Some((1, DISPLAY_NO_MEMORY)));
    }
}

#[test]
fn a_program_has_a_limit_of_surfaces() {
    let mut f = bound("wl_compositor", 4);
    for id in 4..4 + MAX_SURFACES_PER_CLIENT as u32 {
        assert_eq!(error(&f.request_id(BASE, 0, &[id])), None);
    }
    assert_eq!(error(&f.request_id(BASE, 0, &[4 + MAX_SURFACES_PER_CLIENT as u32])), Some((1, DISPLAY_NO_MEMORY)));
}

#[test]
fn a_source_keeps_as_many_types_as_fit() {
    use crate::server::{MAX_MIME_BYTES_PER_SOURCE, MAX_MIME_TYPES_PER_SOURCE};
    let kept = |length: usize| {
        let mut f = bound("wl_data_device_manager", 3);
        f.request_id(BASE, 0, &[4]);
        for number in 0..MAX_MIME_TYPES_PER_SOURCE + 2 {
            let mut args = vec![length as u32 + 1];
            args.extend(format!("{number:0length$}\0\0\0\0").as_bytes().chunks_exact(4).map(|word| u32::from_ne_bytes(word.try_into().unwrap())));
            assert_eq!(error(&f.request_id(4, 0, &args)), None);
        }
        let count = f.state.selection.sources.values().next().unwrap().mime_types.len();
        count
    };
    assert_eq!(kept(4), MAX_MIME_TYPES_PER_SOURCE);
    let long = 2 * MAX_MIME_BYTES_PER_SOURCE / MAX_MIME_TYPES_PER_SOURCE;
    assert_eq!(kept(long), MAX_MIME_BYTES_PER_SOURCE / long);
}
