//! The requests of linux-dmabuf as a program sends them, from the registry to the picture.

use super::*;
use rustix::net::{recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};

const REGISTRY: u32 = 2;
const DMABUF: u32 = 3;
const PARAMS: u32 = 4;
const DEVICE: u64 = 0xe280;

/// A session whose program has bound linux-dmabuf, and what it was told then.
fn bound(version: u32) -> (Fixture, Events) {
    let mut f = Fixture::with_output((2, 1));
    f.state.dmabuf_require_sync = false;
    f.state.dmabuf_device = Some(DEVICE);
    create_globals(&f.state.dh, 4, 2);
    let globals = messages(&f.request_id(1, 1, &[REGISTRY]));
    let name = "zwp_linux_dmabuf_v1\0";
    let words: Vec<u32> = name.as_bytes().chunks(4).map(|word| u32::from_ne_bytes(word.try_into().unwrap())).collect();
    let global = globals.iter().find(|(_, _, args)| args[1] == name.len() as u32 && args[2..].starts_with(&words)).expect("the global");
    assert_eq!(global.2.last(), Some(&4), "the version");
    let mut args = vec![global.2[0], name.len() as u32];
    args.extend(&words);
    args.extend([version, DMABUF]);
    let told = messages(&f.request_id(REGISTRY, 0, &args));
    (f, told)
}

type Events = Vec<(u32, u16, Vec<u32>)>;

/// zwp_linux_buffer_params_v1.add with the file of the plane.
fn add(f: &mut Fixture, params: u32, args: [u32; 5], bytes: &[u8]) -> Events {
    let file = make_backing(bytes);
    let message: Vec<u8> = [params, 28 << 16 | 1].iter().chain(&args).flat_map(|word| word.to_ne_bytes()).collect();
    let fds = [file.as_fd()];
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    assert!(ancillary.push(SendAncillaryMessage::ScmRights(&fds)));
    assert_eq!(sendmsg(&f.socket, &[std::io::IoSlice::new(&message)], &mut ancillary, SendFlags::empty()).unwrap(), message.len());
    f.display.dispatch_clients(&mut f.state).unwrap();
    f.events()
}

/// The code of the protocol error on an object, if there is one.
fn error_on(events: &Events, object: u32) -> Option<u32> {
    events.iter().find(|(id, opcode, args)| *id == 1 && *opcode == 0 && args[0] == object).map(|(_, _, args)| args[1])
}

const FORMATS: [u32; 4] = [dmabuf::DRM_FORMAT_ARGB8888, DRM_FORMAT_XRGB8888, dmabuf::DRM_FORMAT_ABGR8888, dmabuf::DRM_FORMAT_XBGR8888];

#[test]
fn each_version_learns_the_formats_in_its_own_way() {
    let formats = || FORMATS.iter().map(|format| (DMABUF, 0, vec![*format]));
    assert_eq!(bound(1).1, formats().collect::<Events>());
    let with_modifiers: Events = FORMATS.iter().flat_map(|format| [(DMABUF, 0, vec![*format]), (DMABUF, 1, vec![*format, 0, 0])]).collect();
    assert_eq!(bound(3).1, with_modifiers);
    assert_eq!(bound(4).1, vec![], "version 4 asks for feedback");
}

#[test]
fn feedback_names_the_device_and_a_table_of_the_formats() {
    let (mut f, _) = bound(4);
    let surface = f.surface();
    for (opcode, args) in [(2, vec![4]), (3, vec![5, surface.id().protocol_id()])] {
        let feedback = args[0];
        let message: Vec<u8> = [DMABUF, ((8 + 4 * args.len()) as u32) << 16 | opcode].iter().chain(&args).flat_map(|word| word.to_ne_bytes()).collect();
        f.socket.write_all(&message).unwrap();
        f.display.dispatch_clients(&mut f.state).unwrap();
        f.display.flush_clients().unwrap();
        let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
        let mut ancillary = RecvAncillaryBuffer::new(&mut space);
        let mut bytes = [0; 4096];
        let count = recvmsg(&f.socket, &mut [std::io::IoSliceMut::new(&mut bytes)], &mut ancillary, RecvFlags::empty()).unwrap().bytes;
        let table = ancillary.drain().find_map(|message| match message {
            RecvAncillaryMessage::ScmRights(mut files) => files.next(),
            _ => None,
        }).expect("a format table");
        let mut entries = [0; 64];
        rustix::io::pread(&table, &mut entries, 0).unwrap();
        let expected: Vec<u8> = FORMATS.iter().flat_map(|format| [*format, 0, 0, 0]).flat_map(u32::to_ne_bytes).collect();
        assert_eq!(entries.as_slice(), expected);
        let device = vec![8, DEVICE as u32, (DEVICE >> 32) as u32];
        let indices = vec![8, u32::from_ne_bytes([0, 0, 1, 0]), u32::from_ne_bytes([2, 0, 3, 0])];
        // format_table, main_device, tranche_target_device, tranche_flags, tranche_formats, tranche_done, done
        let expected = [(1, vec![64]), (2, device.clone()), (4, device), (6, vec![0]), (5, indices), (3, vec![]), (0, vec![])];
        assert_eq!(messages(&bytes[..count]), expected.map(|(opcode, args)| (feedback, opcode, args)));
    }
}

#[test]
fn a_buffer_from_a_program_shows_its_pixels_whichever_way_it_was_made() {
    for at_once in [false, true] {
        let (mut f, _) = bound(3);
        let surface = configured_surface(&mut f);
        f.request_id(DMABUF, 1, &[PARAMS]);
        // Eight bytes come before the picture.
        let bytes: Vec<u8> = [[9; 8], [1; 8]].concat();
        assert_eq!(add(&mut f, PARAMS, [0, 8, 8, 0, 0], &bytes), vec![]);
        let buffer = if at_once {
            assert_eq!(messages(&f.request_id(PARAMS, 3, &[5, 2, 1, DRM_FORMAT_XRGB8888, 0])), vec![]);
            5
        } else {
            let events = messages(&f.request_id(PARAMS, 2, &[2, 1, DRM_FORMAT_XRGB8888, 0]));
            assert_eq!(events.len(), 1);
            assert_eq!((events[0].0, events[0].1), (PARAMS, 0), "created");
            events[0].2[0]
        };
        f.request_id(PARAMS, 0, &[]);
        assert!(f.state.dmabuf_params.is_empty());
        f.request(&surface, 1, &[buffer, 0, 0]);
        f.request(&surface, 6, &[]);
        assert_eq!(f.state.submit_frame(), [1, 1, 1, 255, 1, 1, 1, 255]);
        f.request_id(buffer, 0, &[]);
        assert!(f.state.dmabuf_buffers.is_empty(), "the file is closed with its buffer");
    }
}

#[test]
fn planes_that_make_no_sense_are_protocol_errors() {
    use zwp_linux_buffer_params_v1::Error;
    let with_plane = || {
        let (mut f, _) = bound(3);
        f.request_id(DMABUF, 1, &[PARAMS]);
        assert_eq!(add(&mut f, PARAMS, [0, 0, 8, 0, 0], &[0; 8]), vec![]);
        f
    };
    let twice = add(&mut with_plane(), PARAMS, [0, 0, 8, 0, 0], &[0; 8]);
    assert_eq!(error_on(&twice, PARAMS), Some(Error::PlaneSet as u32));
    assert_eq!(add(&mut with_plane(), PARAMS, [3, 0, 8, 0, 0], &[0; 8]), vec![], "the last plane there can be");
    let beyond = add(&mut with_plane(), PARAMS, [4, 0, 8, 0, 0], &[0; 8]);
    assert_eq!(error_on(&beyond, PARAMS), Some(Error::PlaneIdx as u32));
    let mut used = with_plane();
    used.request_id(PARAMS, 2, &[2, 1, DRM_FORMAT_XRGB8888, 0]);
    let again = add(&mut used, PARAMS, [1, 0, 8, 0, 0], &[0; 8]);
    assert_eq!(error_on(&again, PARAMS), Some(Error::AlreadyUsed as u32));
    for (opcode, args) in [(2, vec![2, 2, DRM_FORMAT_XRGB8888, 0]), (3, vec![5, 2, 2, DRM_FORMAT_XRGB8888, 0])] {
        let too_large = messages(&with_plane().request_id(PARAMS, opcode, &args));
        assert_eq!(error_on(&too_large, PARAMS), Some(Error::OutOfBounds as u32));
    }
}

#[test]
fn a_modifier_is_read_whole_and_what_cannot_be_shown_is_refused_kindly() {
    // Either half of a modifier other than linear is enough.
    for (high, low) in [(0, 0), (1, 0), (0, 1)] {
        for (opcode, args) in [(2, vec![2, 1, DRM_FORMAT_XRGB8888, 0]), (3, vec![5, 2, 1, DRM_FORMAT_XRGB8888, 0])] {
            let (mut f, _) = bound(3);
            f.request_id(DMABUF, 1, &[PARAMS]);
            add(&mut f, PARAMS, [0, 0, 8, high, low], &[0; 8]);
            let events = messages(&f.request_id(PARAMS, opcode, &args));
            let refused = events.iter().any(|(object, opcode, _)| (*object, *opcode) == (PARAMS, 1));
            assert_eq!(refused, (high, low) != (0, 0), "{events:?}");
            assert_eq!(f.state.dmabuf_buffers.is_empty(), refused);
            assert_eq!(error_on(&events, PARAMS), None);
        }
    }
}

#[test]
fn a_program_has_a_limit_of_planes_and_of_buffers() {
    let no_memory = super::super::super::display_error::DisplayError::NoMemory as u32;
    let (mut f, _) = bound(3);
    for number in 0..MAX_DMABUF_PARAMS_PER_PROGRAM as u32 {
        assert_eq!(messages(&f.request_id(DMABUF, 1, &[PARAMS + number])), vec![]);
    }
    let one_more = messages(&f.request_id(DMABUF, 1, &[PARAMS + MAX_DMABUF_PARAMS_PER_PROGRAM as u32]));
    assert_eq!(error_on(&one_more, 1), Some(no_memory));

    for at_once in [false, true] {
        let (mut f, _) = bound(3);
        let (mut next, mut before) = (PARAMS, None);
        let mut make = |f: &mut Fixture| {
            before.replace(next).map(|params| f.request_id(params, 0, &[]));
            f.request_id(DMABUF, 1, &[next]);
            add(f, next, [0, 0, 8, 0, 0], &[0; 8]);
            let events = if at_once {
                f.request_id(next, 3, &[next + 1, 2, 1, DRM_FORMAT_XRGB8888, 0])
            } else {
                f.request_id(next, 2, &[2, 1, DRM_FORMAT_XRGB8888, 0])
            };
            next += if at_once { 2 } else { 1 };
            messages(&events)
        };
        for _ in 0..MAX_BUFFER_FILES_PER_PROGRAM {
            assert_eq!(error_on(&make(&mut f), 1), None);
        }
        assert_eq!(f.state.dmabuf_buffers.len(), MAX_BUFFER_FILES_PER_PROGRAM);
        assert_eq!(error_on(&make(&mut f), 1), Some(no_memory));
    }
}
