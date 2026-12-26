use super::surfaces::{wire, Peer};
use super::*;
use wayland_server::protocol::{wl_data_device, wl_data_source};

const SOURCE_TARGET: u16 = 0;
const SOURCE_SEND: u16 = 1;
const DEVICE_SET_SELECTION: u16 = 1;
const OFFER_ACCEPT: u16 = 0;
const OFFER_RECEIVE: u16 = 1;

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

fn send_with_fd(socket: &UnixStream, bytes: &[u8], fd: impl std::os::fd::AsFd) {
    use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    let fds = [fd.as_fd()];
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    assert!(ancillary.push(SendAncillaryMessage::ScmRights(&fds)));
    assert_eq!(sendmsg(socket, &[std::io::IoSlice::new(bytes)], &mut ancillary, SendFlags::empty()).unwrap(), bytes.len());
}
