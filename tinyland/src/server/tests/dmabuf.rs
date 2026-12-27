use super::*;
use super::damage::{pixel_buffer, subsurface};
use crate::dmabuf::{
    self, DmabufBufferData, DmabufParams, DmabufPlane, ValidateOutcome, DRM_FORMAT_MOD_LINEAR,
    DRM_FORMAT_XRGB8888,
};
use std::io::Write;
use std::os::fd::OwnedFd;
use wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_buffer_params_v1;
use wayland_server::protocol::wl_callback;

mod children;
mod wire;

fn make_backing(bytes: &[u8]) -> Arc<File> {
    let file = tempfile::tempfile().unwrap();
    file.set_len(bytes.len() as u64).unwrap();
    std::os::unix::fs::FileExt::write_all_at(&file, bytes, 0).unwrap();
    Arc::new(file)
}

pub(super) fn make_pipe() -> (Arc<File>, UnixStream) {
    let (r, w) = UnixStream::pair().unwrap();
    (Arc::new(File::from(OwnedFd::from(r))), w)
}

pub(super) fn configured_surface(f: &mut Fixture) -> wl_surface::WlSurface {
    let surface = f.surface();
    let xdg = f.toplevel(&surface);
    f.request(&xdg, 4, &[7]);
    surface
}

/// Makes the buffer of a held commit fail when it is read.
fn break_held_dmabuf(f: &mut Fixture, window: &wl_surface::WlSurface) {
    let Picture::Dmabuf(dmabuf) = &mut f.state.held_commits.get_mut(&window.id()).unwrap().picture else { panic!("not a dma-buf") };
    dmabuf.size = 0;
}

pub(super) fn insert_dmabuf(
    f: &mut Fixture,
    bytes: &[u8],
    width: i32,
    height: i32,
    stride: u32,
    offset: u32,
    y_invert: bool,
    fence_fd: Option<Arc<File>>,
) -> wl_buffer::WlBuffer {
    let file = make_backing(bytes);
    let buffer = f
        .client
        .create_resource::<wl_buffer::WlBuffer, (), State>(&f.state.dh, 1, ())
        .unwrap();
    f.state.dmabuf_buffers.insert(
        buffer.id(),
        (
            buffer.clone(),
            DmabufBufferData {
                file,
                fence_fd,
                host_pixels: None,
                size: bytes.len() as u64,
                offset,
                width,
                height,
                stride,
                format: ShmFormat::Xrgb8888,
                y_invert,
            },
        ),
    );
    buffer
}

#[test]
fn dmabuf_import_presents_exact_pixels_with_offset_stride_and_y_invert() {
    let mut f = Fixture::with_output((2, 2));
    f.state.dmabuf_require_sync = false;
    let surface = configured_surface(&mut f);

    // 2x2 image with offset=8, stride=12 (4 bytes padding per row), y_invert=true
    let mut raw = vec![0u8; 8 + 12 * 2];
    // row 0 (bottom when y_invert=true): [10,20,30,255], [40,50,60,255]
    raw[8..16].copy_from_slice(&[10, 20, 30, 255, 40, 50, 60, 255]);
    // row 1 (top when y_invert=true): [70,80,90,255], [100,110,120,255]
    raw[20..28].copy_from_slice(&[70, 80, 90, 255, 100, 110, 120, 255]);

    let buffer = insert_dmabuf(&mut f, &raw, 2, 2, 12, 8, true, None);
    f.request(&surface, 1, &[buffer.id().protocol_id(), 0, 0]);
    let events = messages(&f.request(&surface, 6, &[]));
    assert!(
        events.iter().any(|(id, op, _)| *id == buffer.id().protocol_id() && *op == 0),
        "ready dmabuf commit must release wl_buffer immediately"
    );
    assert!(f.state.pending_present);
    let fb = f.state.submit_frame();
    assert_eq!(
        fb,
        vec![70, 80, 90, 255, 100, 110, 120, 255, 10, 20, 30, 255, 40, 50, 60, 255]
    );
    assert_eq!(f.state.total_bytes, 16);
}

#[test]
fn dmabuf_incremental_damage_updates_only_damaged_region() {
    let mut f = Fixture::with_output((2, 2));
    f.state.dmabuf_require_sync = false;
    let surface = configured_surface(&mut f);

    let initial = vec![
        1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255,
    ];
    let b1 = insert_dmabuf(&mut f, &initial, 2, 2, 8, 0, false, None);
    f.request(&surface, 1, &[b1.id().protocol_id(), 0, 0]);
    f.request(&surface, 6, &[]);
    let fb = f.state.submit_frame();
    assert_eq!(fb, initial);
    f.state.complete_frame(1);

    // Second frame has all 0xee, but only damages bottom-right pixel (1,1,1,1)
    let updated = vec![0xeeu8; 16];
    let b2 = insert_dmabuf(&mut f, &updated, 2, 2, 8, 0, false, None);
    f.request(&surface, 1, &[b2.id().protocol_id(), 0, 0]);
    // wl_surface.damage_buffer = opcode 9 (x, y, width, height)
    f.request(&surface, 9, &[1, 1, 1, 1]);
    f.request(&surface, 6, &[]);
    let fb = f.state.submit_frame();
    assert_eq!(
        fb,
        vec![1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 0xee, 0xee, 0xee, 255]
    );
}

#[test]
fn dmabuf_unsupported_modifier_fails_recoverably_and_allows_wl_shm_fallback() {
    let mut f = Fixture::with_output((2, 1));
    f.state.dmabuf_require_sync = false;
    let params = f
        .client
        .create_resource::<zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, (), State>(
            &f.state.dh,
            3,
            (),
        )
        .unwrap();
    let mut state_params = DmabufParams::default();
    state_params.planes[0] = Some(DmabufPlane {
        file: make_backing(&[0u8; 8]),
        offset: 0,
        stride: 8,
        modifier: 0x0100_0000_0000_0001, // non-linear tiled modifier
    });
    f.state.dmabuf_params.insert(params.id(), state_params);

    // zwp_linux_buffer_params_v1.create = opcode 2 (width, height, format, flags)
    let events = messages(&f.request(&params, 2, &[2, 1, DRM_FORMAT_XRGB8888, 0]));
    // failed event = opcode 1 on zwp_linux_buffer_params_v1
    assert!(
        events.iter().any(|(id, op, _)| *id == params.id().protocol_id() && *op == 1),
        "unsupported modifier must emit non-fatal params.failed event"
    );
    // Client is NOT disconnected: it can fall back to wl_shm on the same session!
    let surface = configured_surface(&mut f);
    let shm_events = f.show(&surface, 2, 1, 0x55);
    assert!(
        !shm_events.is_empty(),
        "wl_shm fallback must succeed on the same client session"
    );
    let fb = f.state.submit_frame();
    assert_eq!(fb, vec![0x55, 0x55, 0x55, 255, 0x55, 0x55, 0x55, 255]);
}

#[test]
fn dmabuf_strict_sync_rejects_non_dmabuf_fd_without_disconnect() {
    let mut f = Fixture::with_output((2, 1));
    // Production default: dmabuf_require_sync == true
    assert!(f.state.dmabuf_require_sync);
    let params = f
        .client
        .create_resource::<zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, (), State>(
            &f.state.dh,
            3,
            (),
        )
        .unwrap();
    let mut state_params = DmabufParams::default();
    state_params.planes[0] = Some(DmabufPlane {
        file: make_backing(&[0u8; 8]),
        offset: 0,
        stride: 8,
        modifier: DRM_FORMAT_MOD_LINEAR,
    });
    f.state.dmabuf_params.insert(params.id(), state_params);

    let events = messages(&f.request(&params, 2, &[2, 1, DRM_FORMAT_XRGB8888, 0]));
    assert!(
        events.iter().any(|(id, op, _)| *id == params.id().protocol_id() && *op == 1),
        "non-dmabuf fd must fail DMA_BUF_IOCTL_SYNC probe with params.failed"
    );
    assert!(f.state.dmabuf_buffers.is_empty());

    // Same client stays connected and can fall back to wl_shm
    let surface = configured_surface(&mut f);
    f.show(&surface, 2, 1, 0x33);
    let fb = f.state.submit_frame();
    assert_eq!(fb, vec![0x33, 0x33, 0x33, 255, 0x33, 0x33, 0x33, 255]);
}

#[test]
fn dmabuf_validation_rejects_malformed_params() {
    // Missing plane 0 -> Incomplete
    let mut empty = DmabufParams::default();
    assert!(matches!(
        dmabuf::validate_params(&mut empty, 2, 2, DRM_FORMAT_XRGB8888, 0, false),
        ValidateOutcome::ProtocolError(zwp_linux_buffer_params_v1::Error::Incomplete, _)
    ));
    // Reusing already-used params -> AlreadyUsed
    assert!(matches!(
        dmabuf::validate_params(&mut empty, 2, 2, DRM_FORMAT_XRGB8888, 0, false),
        ValidateOutcome::ProtocolError(zwp_linux_buffer_params_v1::Error::AlreadyUsed, _)
    ));

    // Invalid dimensions -> InvalidDimensions
    let mut bad_dim = DmabufParams::default();
    bad_dim.planes[0] = Some(DmabufPlane {
        file: make_backing(&[0u8; 16]),
        offset: 0,
        stride: 8,
        modifier: DRM_FORMAT_MOD_LINEAR,
    });
    assert!(matches!(
        dmabuf::validate_params(&mut bad_dim, 0, 2, DRM_FORMAT_XRGB8888, 0, false),
        ValidateOutcome::ProtocolError(zwp_linux_buffer_params_v1::Error::InvalidDimensions, _)
    ));

    // Plane exceeds backing size -> OutOfBounds
    let mut oob = DmabufParams::default();
    oob.planes[0] = Some(DmabufPlane {
        file: make_backing(&[0u8; 8]),
        offset: 0,
        stride: 8,
        modifier: DRM_FORMAT_MOD_LINEAR,
    });
    assert!(matches!(
        dmabuf::validate_params(&mut oob, 2, 2, DRM_FORMAT_XRGB8888, 0, false),
        ValidateOutcome::ProtocolError(zwp_linux_buffer_params_v1::Error::OutOfBounds, _)
    ));

    // Interlaced flag -> recoverable Failed
    let mut interlaced = DmabufParams::default();
    interlaced.planes[0] = Some(DmabufPlane {
        file: make_backing(&[0u8; 16]),
        offset: 0,
        stride: 8,
        modifier: DRM_FORMAT_MOD_LINEAR,
    });
    assert!(matches!(
        dmabuf::validate_params(
            &mut interlaced,
            2,
            2,
            DRM_FORMAT_XRGB8888,
            zwp_linux_buffer_params_v1::Flags::Interlaced.bits(),
            false
        ),
        ValidateOutcome::Failed(_)
    ));
}

#[test]
fn dmabuf_delayed_producer_fence_does_not_block_and_presents_on_signal() {
    let mut f = Fixture::with_output((2, 1));
    f.state.dmabuf_require_sync = false;
    let surface = configured_surface(&mut f);
    let (fence_r, mut fence_w) = make_pipe();

    let pixels = vec![0x11, 0x22, 0x33, 255, 0x44, 0x55, 0x66, 255];
    let buffer = insert_dmabuf(&mut f, &pixels, 2, 1, 8, 0, false, Some(fence_r));
    let cb = f
        .client
        .create_resource::<wl_callback::WlCallback, (), State>(&f.state.dh, 1, ())
        .unwrap();
    f.state
        .surfaces
        .get_mut(&surface.id())
        .unwrap()
        .pending
        .callbacks
        .push(cb.clone());

    f.request(&surface, 1, &[buffer.id().protocol_id(), 0, 0]);
    let events_before = messages(&f.request(&surface, 6, &[]));
    // Fence is unsignaled: buffer must NOT be released, surface NOT updated, poll_fds exposes fence
    assert!(
        !events_before
            .iter()
            .any(|(id, op, _)| *id == buffer.id().protocol_id() && *op == 0),
        "buffer must not be released before fence signals"
    );
    assert_eq!(f.state.held_commits.len(), 1);
    assert_eq!(f.state.held_commit_poll_fds().len(), 1);
    assert!(!f.state.pending_present);
    assert!(f.state.surfaces[&surface.id()].pixels.is_none());

    // Polling while still unsignaled must not block or complete
    f.state.service_held_commits();
    assert_eq!(f.state.held_commits.len(), 1);
    assert!(!f.state.pending_present);

    // Signal the producer fence
    fence_w.write_all(&[1u8]).unwrap();
    f.state.service_held_commits();
    assert!(f.state.held_commits.is_empty());
    assert!(f.state.pending_present);

    let release_events = f.events();
    assert!(
        release_events
            .iter()
            .any(|(id, op, _)| *id == buffer.id().protocol_id() && *op == 0),
        "buffer must be released once fence signals and pixels are read"
    );

    let fb = f.state.submit_frame();
    assert_eq!(fb, pixels);
    f.state.complete_frame(123);
    let cb_events = f.events();
    assert!(
        cb_events
            .iter()
            .any(|(id, op, args)| *id == cb.id().protocol_id() && *op == 0 && args == &[123]),
        "frame callback must fire after confirmed presentation"
    );
}

#[test]
fn dmabuf_second_client_receives_service_while_first_client_fence_is_stalled() {
    let mut f = Fixture::with_output((2, 1));
    f.state.dmabuf_require_sync = false;

    // Client A stalls on an unsignaled dmabuf fence
    let surf_a = configured_surface(&mut f);
    let (fence_r, mut fence_w) = make_pipe();
    let pixels_a = vec![0xaa; 8];
    let buf_a = insert_dmabuf(&mut f, &pixels_a, 2, 1, 8, 0, false, Some(fence_r));
    f.request(&surf_a, 1, &[buf_a.id().protocol_id(), 0, 0]);
    f.request(&surf_a, 6, &[]);
    assert_eq!(f.state.held_commits.len(), 1);
    assert!(!f.state.pending_present);

    // Client B connects and commits a wl_shm buffer while Client A is stalled
    let (mut sock_b, server_b) = UnixStream::pair().unwrap();
    sock_b.set_nonblocking(true).unwrap();
    let client_b = f
        .state
        .dh
        .insert_client(server_b, Arc::<Connection>::default())
        .unwrap();
    let surf_b = client_b
        .create_resource::<wl_surface::WlSurface, (), State>(&f.state.dh, 4, ())
        .unwrap();
    f.state
        .surfaces
        .insert(surf_b.id(), SurfaceData::new(surf_b.clone()));
    let xdg_b = client_b
        .create_resource::<xdg_surface::XdgSurface, (), State>(&f.state.dh, 1, ())
        .unwrap();
    let base_b = client_b
        .create_resource::<xdg_wm_base::XdgWmBase, (), State>(&f.state.dh, 1, ())
        .unwrap();
    let mut xdg_data_b = XdgSurfaceData::new(base_b, surf_b.id());
    xdg_data_b.has_toplevel = true;
    f.state.xdg_surfaces.insert(xdg_b.id(), xdg_data_b);
    let top_b = client_b
        .create_resource::<xdg_toplevel::XdgToplevel, (), State>(&f.state.dh, 1, ())
        .unwrap();
    let mut top_data_b = ToplevelData::new(top_b.clone(), xdg_b.clone(), surf_b.id());
    top_data_b.configures.send(9);
    top_data_b.configures.ack(9);
    f.state.toplevels.insert(top_b.id(), top_data_b);

    let buf_b = client_b
        .create_resource::<wl_buffer::WlBuffer, (), State>(&f.state.dh, 1, ())
        .unwrap();
    let file_b = make_backing(&[0x22, 0x33, 0x44, 255, 0x55, 0x66, 0x77, 255]);
    f.state.buffers.insert(
        buf_b.id(),
        (
            buf_b.clone(),
            ShmBufferData {
                file: file_b,
                offset: 0,
                width: 2,
                height: 1,
                stride: 8,
                format: ShmFormat::Xrgb8888,
            },
        ),
    );
    let cb_b = client_b
        .create_resource::<wl_callback::WlCallback, (), State>(&f.state.dh, 1, ())
        .unwrap();
    f.state
        .surfaces
        .get_mut(&surf_b.id())
        .unwrap()
        .pending
        .callbacks
        .push(cb_b.clone());

    let mut req = Vec::new();
    // attach + commit on surf_b
    req.extend(surf_b.id().protocol_id().to_ne_bytes());
    req.extend(((20u32 << 16) | 1u32).to_ne_bytes());
    req.extend(buf_b.id().protocol_id().to_ne_bytes());
    req.extend(0u32.to_ne_bytes());
    req.extend(0u32.to_ne_bytes());
    req.extend(surf_b.id().protocol_id().to_ne_bytes());
    req.extend(((8u32 << 16) | 6u32).to_ne_bytes());
    sock_b.write_all(&req).unwrap();
    f.display.dispatch_clients(&mut f.state).unwrap();

    // Client B presents immediately even though Client A is still stalled
    assert!(f.state.pending_present);
    assert_eq!(f.state.held_commits.len(), 1);
    let fb = f.state.submit_frame();
    assert_eq!(
        fb,
        vec![0x22, 0x33, 0x44, 255, 0x55, 0x66, 0x77, 255]
    );
    f.state.complete_frame(77);
    f.display.flush_clients().unwrap();
    let ev_b = messages(&drain_socket(&mut sock_b));
    assert!(
        ev_b.iter()
            .any(|(id, op, args)| *id == cb_b.id().protocol_id() && *op == 0 && args == &[77]),
        "second client must receive frame callback while first client is stalled"
    );

    // Finally signal Client A and verify it completes cleanly
    fence_w.write_all(&[1u8]).unwrap();
    f.state.service_held_commits();
    assert!(f.state.held_commits.is_empty());
    assert!(f.state.surfaces[&surf_a.id()].pixels.is_some());
}

#[test]
fn dmabuf_rapid_buffer_replacement_releases_superseded_buffer_and_presents_latest() {
    let mut f = Fixture::with_output((2, 1));
    f.state.dmabuf_require_sync = false;
    let surface = configured_surface(&mut f);

    // Commit 1: unsignaled fence + callback 1
    let (fence1_r, _fence1_w) = make_pipe();
    let b1 = insert_dmabuf(&mut f, &[0x11; 8], 2, 1, 8, 0, false, Some(fence1_r));
    let cb1 = f
        .client
        .create_resource::<wl_callback::WlCallback, (), State>(&f.state.dh, 1, ())
        .unwrap();
    f.state
        .surfaces
        .get_mut(&surface.id())
        .unwrap()
        .pending
        .callbacks
        .push(cb1.clone());
    f.request(&surface, 1, &[b1.id().protocol_id(), 0, 0]);
    f.request(&surface, 6, &[]);
    assert_eq!(f.state.held_commits.len(), 1);

    // Commit 2: rapid replacement with a ready dmabuf b2 + callback 2 before b1 ever signals
    let b2_pixels = vec![0x99, 0x88, 0x77, 255, 0x66, 0x55, 0x44, 255];
    let b2 = insert_dmabuf(&mut f, &b2_pixels, 2, 1, 8, 0, false, None);
    let cb2 = f
        .client
        .create_resource::<wl_callback::WlCallback, (), State>(&f.state.dh, 1, ())
        .unwrap();
    f.state
        .surfaces
        .get_mut(&surface.id())
        .unwrap()
        .pending
        .callbacks
        .push(cb2.clone());
    f.request(&surface, 1, &[b2.id().protocol_id(), 0, 0]);
    let events = messages(&f.request(&surface, 6, &[]));

    assert!(
        events.iter().any(|(id, op, _)| *id == b1.id().protocol_id() && *op == 0),
        "superseded pending dmabuf must be released immediately"
    );
    assert!(
        events.iter().any(|(id, op, _)| *id == b2.id().protocol_id() && *op == 0),
        "replacement ready dmabuf must be released after copy"
    );
    assert!(f.state.held_commits.is_empty());

    let fb = f.state.submit_frame();
    assert_eq!(fb, b2_pixels);
    f.state.complete_frame(200);
    let cb_events = f.events();
    assert!(cb_events
        .iter()
        .any(|(id, op, args)| *id == cb1.id().protocol_id() && *op == 0 && args == &[200]));
    assert!(cb_events
        .iter()
        .any(|(id, op, args)| *id == cb2.id().protocol_id() && *op == 0 && args == &[200]));
}

#[test]
fn a_child_that_leaves_while_a_fence_is_pending_does_not_return_with_the_commit() {
    use wayland_server::protocol::wl_subcompositor;
    let mut f = Fixture::with_output((2, 1));
    f.state.dmabuf_require_sync = false;
    let (parent, child) = (f.surface(), f.surface());
    let subcompositor = f
        .client
        .create_resource::<wl_subcompositor::WlSubcompositor, (), State>(&f.state.dh, 1, ())
        .unwrap();
    f.request(&subcompositor, 1, &[2, child.id().protocol_id(), parent.id().protocol_id()]);
    f.request_id(2, 3, &[parent.id().protocol_id()]);
    let (fence_r, mut fence_w) = make_pipe();
    let buffer = insert_dmabuf(&mut f, &[7; 8], 2, 1, 8, 0, false, Some(fence_r));
    f.request(&parent, 1, &[buffer.id().protocol_id(), 0, 0]);
    f.request(&parent, 6, &[]);
    assert_eq!(f.state.held_commits.len(), 1);

    // The child leaves and becomes the parent of its former parent, so an order that still names it closes a loop.
    f.request_id(2, 0, &[]);
    f.request(&subcompositor, 1, &[3, parent.id().protocol_id(), child.id().protocol_id()]);
    fence_w.write_all(&[1u8]).unwrap();
    f.state.service_held_commits();
    assert!(f.state.held_commits.is_empty());
    // It was committed when it had no parent to wait for.
    assert_eq!(f.state.surfaces[&parent.id()].stacking, [parent.id()]);
    f.request(&child, 6, &[]);
    assert_eq!(f.state.surfaces[&child.id()].stacking, [child.id(), parent.id()]);
}

/// Commits a picture whose bytes are all `value` and that is ready once the returned end is written to.
pub(super) fn commit_fenced(f: &mut Fixture, surface: &wl_surface::WlSurface, value: u8) -> (wl_buffer::WlBuffer, UnixStream) {
    let (fence, writer) = make_pipe();
    let buffer = insert_dmabuf(f, &[value; 64], 4, 4, 16, 0, false, Some(fence));
    f.request(surface, 1, &[buffer.id().protocol_id(), 0, 0]);
    f.request(surface, 6, &[]);
    assert!(f.state.held_commits.contains_key(&surface.id()));
    (buffer, writer)
}

pub(super) fn signal(f: &mut Fixture, mut writer: UnixStream) {
    writer.write_all(&[1]).unwrap();
    f.state.service_held_commits();
    assert!(f.state.held_commits.values().all(|commit| !commit.fenced));
}

fn shown(f: &mut Fixture) -> u8 {
    let frame = f.state.submit_frame();
    f.state.complete_frame(1);
    frame[0]
}

#[test]
fn a_new_order_builds_on_one_that_waits_for_a_fence() {
    // The second order comes with a commit that joins the waiting one, or with one that replaces it.
    for replace in [false, true] {
        let mut f = Fixture::with_output((4, 4));
        f.state.dmabuf_require_sync = false;
        let window = configured_surface(&mut f);
        let (first, second) = (f.surface(), f.surface());
        let roles = [subsurface(&mut f, 2, &first, &window), subsurface(&mut f, 3, &second, &window)];
        let below = window.id().protocol_id();
        f.request(&roles[0], 3, &[below]);
        let mut fence = commit_fenced(&mut f, &window, 1).1;
        f.request(&roles[1], 3, &[below]);
        if replace { fence = commit_fenced(&mut f, &window, 2).1; } else { f.request(&window, 6, &[]); }
        if replace { fence = commit_fenced(&mut f, &window, 3).1; }
        signal(&mut f, fence);
        assert_eq!(f.state.surfaces[&window.id()].stacking, [first.id(), second.id(), window.id()], "replace: {replace}");
    }
}

#[test]
fn an_input_region_that_waits_for_a_fence_is_kept_until_a_newer_one() {
    let takes_input = |f: &Fixture, window: &wl_surface::WlSurface| f.state.surfaces[&window.id()].input_region.as_ref().is_none_or(|region| region.contains(1.0, 1.0));
    let mut f = Fixture::with_output((4, 4));
    f.state.dmabuf_require_sync = false;
    let window = configured_surface(&mut f);
    let compositor = f.client.create_resource::<wl_compositor::WlCompositor, (), State>(&f.state.dh, 4, ()).unwrap();
    f.request(&compositor, 1, &[2]);
    f.request(&window, 5, &[2]);
    let _replaced = commit_fenced(&mut f, &window, 1);
    let (_, fence) = commit_fenced(&mut f, &window, 2);
    assert!(takes_input(&f, &window));
    signal(&mut f, fence);
    assert!(!takes_input(&f, &window), "the empty region came with the first picture");

    f.request(&window, 5, &[2]);
    let _replaced = commit_fenced(&mut f, &window, 3);
    f.request(&window, 5, &[0]);
    let (_, fence) = commit_fenced(&mut f, &window, 4);
    signal(&mut f, fence);
    assert!(takes_input(&f, &window), "the newer one counts");
}

#[test]
fn a_commit_whose_buffer_fails_after_its_fence_still_answers_the_client() {
    let mut f = Fixture::with_output((4, 4));
    f.state.dmabuf_require_sync = false;
    let window = configured_surface(&mut f);
    f.show(&window, 4, 4, 1);
    let child = f.surface();
    let role = subsurface(&mut f, 2, &child, &window);
    shown(&mut f);
    f.request(&role, 3, &[window.id().protocol_id()]);
    f.request(&window, 3, &[3]);
    let (_, fence) = commit_fenced(&mut f, &window, 2);
    break_held_dmabuf(&mut f, &window);
    signal(&mut f, fence);
    f.state.submit_frame();
    f.state.complete_frame(1);
    assert_eq!(f.state.surfaces[&window.id()].stacking, [child.id(), window.id()]);
    assert!(f.events().iter().any(|(id, opcode, _)| (*id, *opcode) == (3, 0)), "the callback is lost");
}

#[test]
fn a_picture_that_was_not_ready_when_the_parent_committed_shows_once_it_is() {
    let mut f = Fixture::with_output((4, 4));
    f.state.dmabuf_require_sync = false;
    let window = configured_surface(&mut f);
    f.show(&window, 4, 4, 1);
    let child = f.surface();
    subsurface(&mut f, 2, &child, &window);
    let (_, fence) = commit_fenced(&mut f, &child, 2);
    f.request(&window, 6, &[]);
    signal(&mut f, fence);
    assert_eq!(shown(&mut f), 2);
}

#[test]
fn a_picture_with_a_fence_is_not_undone_by_one_that_waited_for_the_parent() {
    let mut f = Fixture::with_output((4, 4));
    f.state.dmabuf_require_sync = false;
    let window = configured_surface(&mut f);
    f.show(&window, 4, 4, 1);
    let (child, grandchild) = (f.surface(), f.surface());
    let roles = [subsurface(&mut f, 2, &child, &window), subsurface(&mut f, 3, &grandchild, &child)];
    f.request(&roles[1], 5, &[]);
    f.show(&grandchild, 4, 4, 2);
    let (_, fence) = commit_fenced(&mut f, &grandchild, 3);
    f.request(&roles[0], 0, &[]);
    signal(&mut f, fence);
    f.request(&child, 6, &[]);
    assert_eq!(f.state.surfaces[&grandchild.id()].pixels.as_ref().unwrap().bytes[0], 3);
}

#[test]
fn the_picture_after_a_refused_one_is_read_whole() {
    // The buffer fails at once or after its fence, and the next picture comes in either kind of buffer.
    for (late, shm) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut f = Fixture::with_output((4, 4));
        f.state.dmabuf_require_sync = false;
        let window = configured_surface(&mut f);
        f.show(&window, 4, 4, 1);
        let fence = if late {
            let fence = commit_fenced(&mut f, &window, 2).1;
            break_held_dmabuf(&mut f, &window);
            Some(fence)
        } else {
            let buffer = insert_dmabuf(&mut f, &[2; 64], 4, 4, 16, 0, false, None);
            f.state.dmabuf_buffers.get_mut(&buffer.id()).unwrap().1.size = 0;
            f.request(&window, 1, &[buffer.id().protocol_id(), 0, 0]);
            f.request(&window, 6, &[]);
            None
        };
        if let Some(fence) = fence { signal(&mut f, fence); }
        assert_eq!(f.state.surfaces[&window.id()].pixels.as_ref().unwrap().bytes, [1; 64]);
        // The client goes on from the picture that failed and says only what changed since.
        let mut picture = [2; 64];
        picture[60..].fill(3);
        let buffer = if shm { pixel_buffer(&mut f, 4, 4, &picture, ShmFormat::Xrgb8888) } else { insert_dmabuf(&mut f, &picture, 4, 4, 16, 0, false, None) };
        f.request(&window, 1, &[buffer.id().protocol_id(), 0, 0]);
        f.request(&window, 9, &[3, 3, 1, 1]);
        f.request(&window, 6, &[]);
        assert_eq!(f.state.surfaces[&window.id()].pixels.as_ref().unwrap().bytes, picture, "late: {late}, shm: {shm}");
        assert!(!f.state.surfaces[&window.id()].missed_buffer, "damage counts again");
    }
}

#[test]
fn a_place_waits_for_the_commit_that_follows_it() {
    let mut f = Fixture::with_output((8, 8));
    f.state.dmabuf_require_sync = false;
    let window = configured_surface(&mut f);
    let child = f.surface();
    let role = subsurface(&mut f, 2, &child, &window);
    let place = |f: &Fixture| f.state.surfaces[&child.id()].subsurface_pos;
    f.request(&role, 1, &[1, 1]);
    let (_, fence) = commit_fenced(&mut f, &window, 1);
    f.request(&role, 1, &[2, 2]);
    // It's the parent's commit that counts.
    f.request(&child, 6, &[]);
    signal(&mut f, fence);
    assert_eq!(place(&f), (1, 1), "the second place is not committed yet");
    let (_, fence) = commit_fenced(&mut f, &window, 2);
    assert_eq!(place(&f), (1, 1));
    signal(&mut f, fence);
    assert_eq!(place(&f), (2, 2));
    f.request(&role, 1, &[3, 3]);
    let (_, fence) = commit_fenced(&mut f, &window, 3);
    f.request(&role, 0, &[]);
    subsurface(&mut f, 3, &child, &window);
    signal(&mut f, fence);
    assert_eq!(place(&f), (0, 0), "a new role starts there");
}

#[test]
fn dmabuf_client_disconnect_with_pending_fence_cleans_up_without_leaks() {
    let mut f = Fixture::with_output((2, 1));
    f.state.dmabuf_require_sync = false;
    let surface = configured_surface(&mut f);
    let (fence_r, _fence_w) = make_pipe();
    let buf = insert_dmabuf(&mut f, &[0x44; 8], 2, 1, 8, 0, false, Some(fence_r));
    f.request(&surface, 1, &[buf.id().protocol_id(), 0, 0]);
    f.request(&surface, 6, &[]);
    assert_eq!(f.state.held_commits.len(), 1);

    // Drop the client socket to simulate abrupt disconnect with work outstanding
    drop(f.socket);
    let _ = f.display.dispatch_clients(&mut f.state);
    f.state.service_held_commits();
    assert!(f.state.held_commits.is_empty());
    assert!(f.state.surfaces.is_empty());
    assert!(f.state.dmabuf_buffers.is_empty());
    assert_eq!(f.state.total_bytes, 0);
}

#[test]
fn dmabuf_format_table_has_valid_linear_entries() {
    let (fd, size) = dmabuf::build_format_table().unwrap();
    assert_eq!(size as usize, dmabuf::SUPPORTED_FORMATS.len() * 16);
    let file = File::from(fd);
    let mut buf = vec![0u8; size as usize];
    std::os::unix::fs::FileExt::read_exact_at(&file, &mut buf, 0).unwrap();
    for (idx, &(expected_fourcc, _)) in dmabuf::SUPPORTED_FORMATS.iter().enumerate() {
        let entry = &buf[idx * 16..(idx + 1) * 16];
        let fourcc = u32::from_ne_bytes(entry[0..4].try_into().unwrap());
        let pad = u32::from_ne_bytes(entry[4..8].try_into().unwrap());
        let modifier = u64::from_ne_bytes(entry[8..16].try_into().unwrap());
        assert_eq!(fourcc, expected_fourcc);
        assert_eq!(pad, 0);
        assert_eq!(modifier, DRM_FORMAT_MOD_LINEAR);
    }
}
