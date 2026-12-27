use super::surfaces::{wire, Peer};
use super::*;
use wayland_server::protocol::{wl_data_device, wl_data_offer, wl_data_source};

const SOURCE_TARGET: u16 = 0;
const SOURCE_SEND: u16 = 1;
const DEVICE_SELECTION: u16 = 5;
const DEVICE_SET_SELECTION: u16 = 1;
const OFFER_ACCEPT: u16 = 0;
const OFFER_RECEIVE: u16 = 1;
const OFFER_DESTROY: u16 = 2;

fn string(text: &str) -> Vec<u32> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    let length = bytes.len() as u32;
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    std::iter::once(length).chain(bytes.chunks(4).map(|word| u32::from_ne_bytes(word.try_into().unwrap()))).collect()
}

/// A window that takes part in copy and paste. Its client speaks the wire protocol; its objects are made on the server side.
struct Window {
    top: ObjectId,
    device: wl_data_device::WlDataDevice,
}

fn window(f: &mut Fixture, client: &Client) -> Window {
    let dh = f.state.dh.clone();
    let surface = client.create_resource::<wl_surface::WlSurface, (), State>(&dh, 4, ()).unwrap();
    f.state.surfaces.insert(surface.id(), SurfaceData::new(surface.clone()));
    let xdg = client.create_resource::<xdg_surface::XdgSurface, (), State>(&dh, 1, ()).unwrap();
    let base = client.create_resource::<xdg_wm_base::XdgWmBase, (), State>(&dh, 1, ()).unwrap();
    f.state.xdg_surfaces.insert(xdg.id(), XdgSurfaceData::new(base, surface.id()));
    let top = client.create_resource::<xdg_toplevel::XdgToplevel, (), State>(&dh, 1, ()).unwrap();
    let mut data = ToplevelData::new(top.clone(), xdg, surface.id());
    data.mapped = true;
    f.state.toplevels.insert(top.id(), data);
    let device = client.create_resource::<wl_data_device::WlDataDevice, (), State>(&dh, 3, ()).unwrap();
    f.state.selection.devices.insert(device.id(), device.clone());
    Window { top: top.id(), device }
}

fn source(f: &mut Fixture, client: &Client, mime_types: &[&str]) -> wl_data_source::WlDataSource {
    let source = client.create_resource::<wl_data_source::WlDataSource, (), State>(&f.state.dh, 3, ()).unwrap();
    let mime_types = mime_types.iter().map(|mime_type| mime_type.to_string()).collect();
    f.state.selection.sources.insert(source.id(), crate::selection::DataSourceData { resource: source.clone(), mime_types });
    source
}

/// Whether the client of the fixture is still connected and gets an answer. Call it once.
fn answered(f: &mut Fixture) -> bool {
    f.display.flush_clients().unwrap();
    drain_socket(&mut f.socket);
    let sync = [1u32, 12 << 16, 2];
    let bytes: Vec<u8> = sync.iter().flat_map(|word| word.to_ne_bytes()).collect();
    if f.socket.write_all(&bytes).is_err() { return false; }
    f.display.dispatch_clients(&mut f.state).unwrap();
    f.events().iter().any(|(object, opcode, _)| (*object, *opcode) == (2, 0))
}

fn from_peer(f: &mut Fixture, peer: &mut Peer, id: u32, opcode: u16, args: &[u32]) -> Events {
    messages(&wire(&mut f.display, &mut f.state, &mut peer.socket, id, opcode, args))
}

#[test]
fn a_source_hears_only_of_types_it_offered() {
    let mut f = Fixture::new();
    let mut other = f.peer();
    let (client, faulty) = (f.client.clone(), other.client.clone());
    let owner = window(&mut f, &client);
    let reader = window(&mut f, &faulty);
    let source = source(&mut f, &client, &["image/png"]);
    f.state.set_active(owner.top);
    f.request(&owner.device, DEVICE_SET_SELECTION, &[source.id().protocol_id(), 0]);
    f.state.set_active(reader.top);
    f.events();
    let offer = f.state.selection.offers.keys().find(|offer| f.state.client_of_surface(offer) == Some(faulty.id())).unwrap().clone();
    let targets = |events: &Events| sent(events, &source, SOURCE_TARGET).iter().map(|args| args[0]).collect::<Vec<_>>();

    from_peer(&mut f, &mut other, offer.protocol_id(), OFFER_ACCEPT, &[&[0][..], &string("image/png")].concat());
    assert_eq!(targets(&f.events()), ["image/png".len() as u32 + 1]);
    from_peer(&mut f, &mut other, offer.protocol_id(), OFFER_ACCEPT, &[&[0][..], &string("text/html")].concat());
    assert_eq!(targets(&f.events()), [0], "an unknown type is told as none");

    let (mut unread, writer) = std::io::pipe().unwrap();
    let receive = |mime_type: &str| {
        let args = string(mime_type);
        let header = [offer.protocol_id(), ((8 + args.len() * 4) as u32) << 16 | u32::from(OFFER_RECEIVE)];
        header.iter().chain(&args).flat_map(|word| word.to_ne_bytes()).collect::<Vec<u8>>()
    };
    send_with_fd(&other.socket, &receive("text/html"), writer);
    f.display.dispatch_clients(&mut f.state).unwrap();
    assert!(sent(&f.events(), &source, SOURCE_SEND).is_empty());
    assert_eq!(unread.read(&mut [0; 1]).unwrap(), 0, "the reader is told that there is nothing");
}

#[test]
fn a_client_that_keeps_every_offer_stays_connected_without_a_selection() {
    use crate::selection::Offer;
    let mut f = Fixture::new();
    let client = f.client.clone();
    let window = window(&mut f, &client);
    let sources = [source(&mut f, &client, &["image/png"]), source(&mut f, &client, &["image/png"])];
    f.state.set_active(window.top);
    for _ in 1..MAX_OFFERS_PER_CLIENT {
        let kept = client.create_resource::<wl_data_offer::WlDataOffer, (), State>(&f.state.dh, 3, ()).unwrap();
        f.state.selection.offers.insert(kept.id(), Offer::Client(sources[0].clone()));
    }
    // Replaces the selection and tells which offer the window hears of last; 0 is none.
    let select = |f: &mut Fixture, turn: usize| {
        let events = messages(&f.request(&window.device, DEVICE_SET_SELECTION, &[sources[turn].id().protocol_id(), 0]));
        assert!(display_errors(&events).is_empty(), "{events:?}");
        assert!(f.state.selection.offers.len() <= MAX_OFFERS_PER_CLIENT);
        sent(&events, &window.device, DEVICE_SELECTION).last().unwrap()[0]
    };
    let last = select(&mut f, 0);
    assert_ne!(last, 0);
    assert_eq!(select(&mut f, 1), 0, "a full client gets no further offer");
    assert_eq!(select(&mut f, 0), 0);
    f.request_id(last, OFFER_DESTROY, &[]);
    assert_ne!(select(&mut f, 1), 0, "a destroyed offer makes room");
    assert!(answered(&mut f));
}

pub(super) fn send_with_fd(socket: &UnixStream, bytes: &[u8], fd: impl std::os::fd::AsFd) {
    use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    let fds = [fd.as_fd()];
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    assert!(ancillary.push(SendAncillaryMessage::ScmRights(&fds)));
    assert_eq!(sendmsg(socket, &[std::io::IoSlice::new(bytes)], &mut ancillary, SendFlags::empty()).unwrap(), bytes.len());
}

/// A paste of kept text that is still under way, as the program that pastes sees it: its offer, and where the text arrives.
fn paste_under_way(f: &mut Fixture, text: &[u8]) -> (Window, u32, std::io::PipeReader) {
    let mut other = f.peer();
    let from = other.client.clone();
    let copied = source(f, &from, &["text/plain;charset=utf-8"]);
    f.state.selection.replace(Some(copied.id()));
    f.display.flush_clients().unwrap();
    let mut writer = std::io::PipeWriter::from(sent_fd(&other.socket));
    for part in text.chunks(4096) {
        writer.write_all(part).unwrap();
        f.state.selection.service_transfers();
    }
    drop(writer);
    from_peer(f, &mut other, copied.id().protocol_id(), 1, &[]);
    let client = f.client.clone();
    let window = window(f, &client);
    f.state.set_active(window.top.clone());
    let events = f.events();
    let offer = sent(&events, &window.device, DEVICE_SELECTION).last().unwrap()[0];
    let (reader, writer) = std::io::pipe().unwrap();
    let args = string("text/plain;charset=utf-8");
    let header = [offer, ((8 + args.len() * 4) as u32) << 16 | u32::from(OFFER_RECEIVE)];
    let message: Vec<u8> = header.iter().chain(&args).flat_map(|word| word.to_ne_bytes()).collect();
    send_with_fd(&f.socket, &message, writer);
    f.display.dispatch_clients(&mut f.state).unwrap();
    f.state.selection.service_transfers();
    (window, offer, reader)
}

fn rest_of(f: &mut Fixture, mut reader: std::io::PipeReader) -> Vec<u8> {
    let mut received = Vec::new();
    let mut chunk = [0; 65536];
    loop {
        let count = reader.read(&mut chunk).unwrap();
        if count == 0 { return received; }
        received.extend_from_slice(&chunk[..count]);
        f.state.selection.service_transfers();
    }
}

#[test]
fn a_paste_arrives_whole_whatever_happens_to_its_offer() {
    let text = "Größe 漢字\n".repeat(20_000).into_bytes();
    // Toolkits destroy an offer as soon as they hear of the next one, and read on.
    let mut f = Fixture::new();
    let (_window, offer, reader) = paste_under_way(&mut f, &text);
    f.request_id(offer, OFFER_DESTROY, &[]);
    assert!(rest_of(&mut f, reader) == text, "its offer was destroyed");

    let mut f = Fixture::new();
    let (window, _, reader) = paste_under_way(&mut f, &text);
    let client = f.client.clone();
    let next = source(&mut f, &client, &["text/plain"]);
    f.request(&window.device, DEVICE_SET_SELECTION, &[next.id().protocol_id(), 0]);
    assert_eq!(f.state.selection.selection, Some(next.id()));
    assert!(rest_of(&mut f, reader) == text, "something else was copied");
}

#[test]
fn text_from_a_program_that_hangs_can_be_pasted() {
    let mut f = Fixture::new();
    let mut hung = f.peer();
    let from = hung.client.clone();
    let types = ["image/png", "text/plain", "text/plain;charset=utf-8"];
    let copied = source(&mut f, &from, &types);
    f.state.selection.replace(Some(copied.id()));
    f.display.flush_clients().unwrap();
    let mut writer = std::io::PipeWriter::from(sent_fd(&hung.socket));
    let client = f.client.clone();
    let window = window(&mut f, &client);
    f.state.set_active(window.top.clone());
    let offer = sent(&f.events(), &window.device, DEVICE_SELECTION).last().unwrap()[0];
    // What a program gets that asks for a type, and whether the source was asked for it.
    let paste = |f: &mut Fixture, hung: &mut Peer, mime_type: &str| {
        let (mut reader, writer) = std::io::pipe().unwrap();
        let args = string(mime_type);
        let header = [offer, ((8 + args.len() * 4) as u32) << 16 | u32::from(OFFER_RECEIVE)];
        let message: Vec<u8> = header.iter().chain(&args).flat_map(|word| word.to_ne_bytes()).collect();
        send_with_fd(&f.socket, &message, writer);
        f.display.dispatch_clients(&mut f.state).unwrap();
        f.state.selection.service_transfers();
        f.display.flush_clients().unwrap();
        let asked = !sent(&messages(&drain_socket(&mut hung.socket)), &copied, SOURCE_SEND).is_empty();
        let mut received = Vec::new();
        if !asked { reader.read_to_end(&mut received).unwrap(); }
        (asked, received)
    };
    writer.write_all(b"half").unwrap();
    f.state.selection.service_transfers();
    assert!(paste(&mut f, &mut hung, types[2]).0, "the text is not complete");
    writer.write_all(b" and half").unwrap();
    drop(writer);
    f.state.selection.service_transfers();
    assert_eq!(paste(&mut f, &mut hung, types[2]), (false, b"half and half".to_vec()));
    assert!(paste(&mut f, &mut hung, types[0]).0, "only the text is kept");
    assert!(paste(&mut f, &mut hung, types[1]).0, "it may differ from the text in UTF-8");

    let (_, socket) = UnixStream::pair().unwrap();
    let args = string(types[2]);
    let header = [offer, ((8 + args.len() * 4) as u32) << 16 | u32::from(OFFER_RECEIVE)];
    send_with_fd(&f.socket, &header.iter().chain(&args).flat_map(|word| word.to_ne_bytes()).collect::<Vec<u8>>(), socket);
    f.display.dispatch_clients(&mut f.state).unwrap();
    f.display.flush_clients().unwrap();
    let events = messages(&drain_socket(&mut hung.socket));
    assert_eq!(sent(&events, &copied, SOURCE_SEND).len(), 1, "only the source can write to something else than a pipe");

    let next = source(&mut f, &from, &types);
    f.state.selection.replace(Some(next.id()));
    f.display.flush_clients().unwrap();
    drain_socket(&mut hung.socket);
    f.state.selection.service_transfers();
    assert!(paste(&mut f, &mut hung, types[2]).0, "an old offer does not give the new text");
}

#[test]
fn a_picture_replaces_the_text_copied_before_it() {
    let mut f = Fixture::new();
    let client = f.client.clone();
    let (text, writer) = f.offer_text(&client, b"the text before");
    drop(writer);
    f.state.selection.service_transfers();
    let picture = source(&mut f, &client, &["image/bmp"]);
    f.state.selection.replace(Some(picture.id()));
    assert!(sent(&f.events(), &picture, SOURCE_SEND).is_empty(), "this kind is not kept");
    let window = window(&mut f, &client);
    f.state.set_active(window.top.clone());
    f.events();
    f.request(&text, 1, &[]);
    assert!(sent(&f.events(), &window.device, DEVICE_SELECTION).is_empty(), "the end of an old source is no news");
    let events = messages(&f.request(&picture, 1, &[]));
    assert_eq!(sent(&events, &window.device, DEVICE_SELECTION).last().unwrap(), &[0], "the picture ends with its program");
    assert!(f.state.selection.host.is_none());

    let plain = source(&mut f, &client, &["image/png", "text/plain"]);
    f.state.selection.replace(Some(plain.id()));
    assert_eq!(sent(&f.events(), &plain, SOURCE_SEND), [string("text/plain")], "it is asked in a type that it has");
}

#[test]
fn a_copied_picture_outlives_its_program() {
    let mut f = Fixture::new();
    let mut other = f.peer();
    let from = other.client.clone();
    let copied = source(&mut f, &from, &["text/html", "image/png"]);
    f.state.selection.replace(Some(copied.id()));
    f.display.flush_clients().unwrap();
    let picture: Vec<u8> = (0..200_000u32).flat_map(u32::to_ne_bytes).collect();
    let mut writer = std::io::PipeWriter::from(sent_fd(&other.socket));
    for part in picture.chunks(4096) {
        writer.write_all(part).unwrap();
        f.state.selection.service_transfers();
    }
    drop(writer);
    // Whatever it says of itself later does not change what it handed over.
    from_peer(&mut f, &mut other, copied.id().protocol_id(), 0, &string("text/plain"));
    from_peer(&mut f, &mut other, copied.id().protocol_id(), 1, &[]);

    let client = f.client.clone();
    let window = window(&mut f, &client);
    f.state.set_active(window.top.clone());
    let events = f.events();
    let offer = sent(&events, &window.device, DEVICE_SELECTION).last().unwrap()[0];
    let types: Vec<_> = events.iter().filter(|(id, opcode, _)| (*id, *opcode) == (offer, 0)).map(|(_, _, args)| args.clone()).collect();
    assert_eq!(types, [string("image/png")], "it is offered as a picture and as nothing else");
    for (mime_type, expected) in [("text/plain", &[][..]), ("image/png", &picture)] {
        let (reader, writer) = std::io::pipe().unwrap();
        let args = string(mime_type);
        let header = [offer, ((8 + args.len() * 4) as u32) << 16 | u32::from(OFFER_RECEIVE)];
        send_with_fd(&f.socket, &header.iter().chain(&args).flat_map(|word| word.to_ne_bytes()).collect::<Vec<u8>>(), writer);
        f.display.dispatch_clients(&mut f.state).unwrap();
        f.state.selection.service_transfers();
        assert!(rest_of(&mut f, reader) == expected, "{mime_type}");
    }
}
