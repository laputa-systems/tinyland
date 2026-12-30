//! Copies of the output and of single windows, for clients of the observer socket (`ext-image-copy-capture-v1`).

use super::{Connection, Paint, SceneItem, State};
use crate::positioner::clip_to_i32;
use crate::shm::{ShmBufferData, ShmFormat};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use wayland_protocols::ext::image_capture_source::v1::server::{
    ext_foreign_toplevel_image_capture_source_manager_v1::{self, ExtForeignToplevelImageCaptureSourceManagerV1},
    ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
    ext_output_image_capture_source_manager_v1::{self, ExtOutputImageCaptureSourceManagerV1},
};
use wayland_protocols::ext::image_copy_capture::v1::server::{
    ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1, Options},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use wayland_server::protocol::{wl_buffer::WlBuffer, wl_output, wl_shm};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum};

/// More sessions than this are stopped as they are made, and not kept. One that has ended counts until it is destroyed.
pub(super) const MAX_CAPTURE_SESSIONS_PER_CLIENT: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Source {
    Output,
    /// The identifier that the window list gave the window. One that is mapped again has another.
    Window(String),
    /// What a handle of a closed window names, or a cursor.
    Nothing,
}

enum Stage {
    Preparing(Option<WlBuffer>),
    Waiting(WlBuffer),
    Answered,
}

struct Frame {
    resource: ExtImageCopyCaptureFrameV1,
    stage: Stage,
}

/// What a copy showed: the scene, and which commit of each surface.
type Content = Vec<(SceneItem, u64)>;

pub(super) struct Session {
    resource: ExtImageCopyCaptureSessionV1,
    source: Source,
    paint_cursors: bool,
    stopped: bool,
    /// The buffer size the client was last told.
    size: Option<(u32, u32)>,
    frame: Option<Frame>,
    copied: Option<Content>,
}

impl Session {
    fn live(&self) -> bool {
        self.resource.is_alive() || self.frame.as_ref().is_some_and(|frame| frame.resource.is_alive())
    }

    fn stop(&mut self) {
        if !std::mem::replace(&mut self.stopped, true) && self.resource.is_alive() {
            self.resource.stopped();
        }
        self.copied = None;
    }

    fn announce(&mut self, size: (u32, u32)) {
        if self.size.replace(size) != Some(size) && self.resource.is_alive() {
            self.resource.buffer_size(size.0, size.1);
            self.resource.shm_format(wl_shm::Format::Xrgb8888);
            self.resource.done();
        }
    }

    /// The buffer of a frame that waits for a copy.
    fn waiting(&self) -> Option<&WlBuffer> {
        match &self.frame.as_ref()?.stage {
            Stage::Waiting(buffer) => Some(buffer),
            _ => None,
        }
    }

    fn fail(&mut self, reason: FailureReason) {
        let Some(frame) = &mut self.frame else { return };
        frame.stage = Stage::Answered;
        if frame.resource.is_alive() { frame.resource.failed(reason); }
    }

    fn succeed(&mut self, content: Content, (width, height): (u32, u32)) {
        self.copied = Some(content);
        let Some(frame) = &mut self.frame else { return };
        frame.stage = Stage::Answered;
        if !frame.resource.is_alive() { return; }
        let time = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let seconds = time.tv_sec as u64;
        frame.resource.transform(wl_output::Transform::Normal);
        frame.resource.damage(0, 0, width as i32, height as i32);
        frame.resource.presentation_time((seconds >> 32) as u32, seconds as u32, time.tv_nsec as u32);
        frame.resource.ready();
    }
}

fn write_rows(buffer: &ShmBufferData, pixels: &[u8]) -> std::io::Result<()> {
    for (y, row) in pixels.chunks_exact(buffer.width as usize * 4).enumerate() {
        buffer.file.write_all_at(row, buffer.offset as u64 + y as u64 * buffer.stride as u64)?;
    }
    Ok(())
}

impl State {
    pub(super) fn create_capture_globals(&self) {
        self.dh.create_global::<State, ExtOutputImageCaptureSourceManagerV1, ()>(1, ());
        self.dh.create_global::<State, ExtForeignToplevelImageCaptureSourceManagerV1, ()>(1, ());
        self.dh.create_global::<State, ExtImageCopyCaptureManagerV1, ()>(1, ());
    }

    /// The size of a source and what it shows, or nothing once it is gone.
    fn capture_view(&self, source: &Source, cursor: bool) -> Option<((u32, u32), Content)> {
        let (size, scene) = match source {
            Source::Output => (self.out_size, self.scene_with(cursor)),
            Source::Window(identifier) => {
                let surface = &self.toplevels.get(self.discovery.window(identifier)?)?.surface;
                let (width, height) = self.window_size(surface);
                let (x, y) = self.window_offset(surface);
                let mut scene = Vec::new();
                self.scene_surface(surface, clip_to_i32(-x), clip_to_i32(-y), None, &mut scene);
                ((width as u32, height as u32), scene)
            }
            Source::Nothing => return None,
        };
        let commits = |item: &SceneItem| match &item.paint {
            Paint::Surface(id) => self.surfaces[id].commits,
            Paint::Fill(_) | Paint::Arrow => 0,
        };
        Some((size, scene.into_iter().map(|item| { let commits = commits(&item); (item, commits) }).collect()))
    }

    /// Answers the frames whose source shows something new, and ends the sessions whose source is gone or locked away.
    pub(super) fn service_captures(&mut self) {
        let mut sessions = std::mem::take(&mut self.captures);
        sessions.retain(Session::live);
        for session in &mut sessions {
            let view = if self.locked() || session.stopped { None } else { self.capture_view(&session.source, session.paint_cursors) };
            let Some((size, content)) = view else {
                session.stop();
                if session.waiting().is_some() { session.fail(FailureReason::Stopped); }
                continue;
            };
            session.announce(size);
            let Some(buffer) = session.waiting() else { continue };
            let fitting = self.buffers.get(&buffer.id()).map(|(_, data)| data)
                .filter(|data| (data.width as u32, data.height as u32) == size && data.format == ShmFormat::Xrgb8888);
            let Some(buffer) = fitting else {
                session.fail(FailureReason::BufferConstraints);
                continue;
            };
            if session.copied.as_ref() == Some(&content) { continue; }
            let mut pixels = vec![0; size.0 as usize * size.1 as usize * 4];
            self.paint_scene(&mut pixels, size, (0, 0, size.0, size.1), content.iter().map(|(item, _)| item));
            match write_rows(buffer, &pixels) {
                Ok(()) => session.succeed(content, size),
                Err(error) => {
                    eprintln!("capture: {error}");
                    session.fail(FailureReason::Unknown);
                }
            }
        }
        self.captures = sessions;
    }

    fn start_capture(&mut self, resource: ExtImageCopyCaptureSessionV1, source: Source, paint_cursors: bool) {
        let id = resource.id();
        let held = self.captures.iter().filter(|session| session.live() && session.resource.id().same_client_as(&id)).count();
        if held >= MAX_CAPTURE_SESSIONS_PER_CLIENT {
            resource.stopped();
            return;
        }
        self.captures.push(Session { resource, source, paint_cursors, stopped: false, size: None, frame: None, copied: None });
    }

    fn capture_of(&mut self, frame: &ExtImageCopyCaptureFrameV1) -> Option<&mut Frame> {
        self.captures.iter_mut().filter_map(|session| session.frame.as_mut()).find(|held| held.resource == *frame)
    }
}

fn observes(client: &Client) -> bool {
    client.get_data::<Connection>().is_some_and(|connection| connection.observer)
}

macro_rules! observer_global {
    ($($manager:ty),*) => {$(
        impl GlobalDispatch<$manager, ()> for State {
            fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, resource: New<$manager>, _: &(), init: &mut DataInit<'_, Self>) {
                init.init(resource, ());
            }
            fn can_view(client: Client, _: &()) -> bool { observes(&client) }
        }
    )*};
}

observer_global!(ExtOutputImageCaptureSourceManagerV1, ExtForeignToplevelImageCaptureSourceManagerV1, ExtImageCopyCaptureManagerV1);

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for State {
    fn request(_: &mut Self, _: &Client, _: &ExtOutputImageCaptureSourceManagerV1, request: ext_output_image_capture_source_manager_v1::Request, _: &(), _: &DisplayHandle, init: &mut DataInit<'_, Self>) {
        if let ext_output_image_capture_source_manager_v1::Request::CreateSource { source, .. } = request {
            init.init(source, Source::Output);
        }
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for State {
    fn request(state: &mut Self, _: &Client, _: &ExtForeignToplevelImageCaptureSourceManagerV1, request: ext_foreign_toplevel_image_capture_source_manager_v1::Request, _: &(), _: &DisplayHandle, init: &mut DataInit<'_, Self>) {
        if let ext_foreign_toplevel_image_capture_source_manager_v1::Request::CreateSource { source, toplevel_handle } = request {
            init.init(source, state.discovery.identifier(&toplevel_handle).map_or(Source::Nothing, Source::Window));
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, Source> for State {
    fn request(_: &mut Self, _: &Client, _: &ExtImageCaptureSourceV1, _: ext_image_capture_source_v1::Request, _: &Source, _: &DisplayHandle, _: &mut DataInit<'_, Self>) {}
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for State {
    fn request(state: &mut Self, _: &Client, manager: &ExtImageCopyCaptureManagerV1, request: ext_image_copy_capture_manager_v1::Request, _: &(), _: &DisplayHandle, init: &mut DataInit<'_, Self>) {
        match request {
            ext_image_copy_capture_manager_v1::Request::CreateSession { session, source, options } => {
                let session = init.init(session, ());
                let WEnum::Value(options) = options else {
                    manager.post_error(ext_image_copy_capture_manager_v1::Error::InvalidOption, "unknown capture option");
                    return;
                };
                let source = source.data::<Source>().cloned().unwrap_or(Source::Nothing);
                state.start_capture(session, source, options.contains(Options::PaintCursors));
            }
            ext_image_copy_capture_manager_v1::Request::CreatePointerCursorSession { session, .. } => { init.init(session, AtomicBool::new(false)); }
            _ => {}
        }
    }
}

/// The picture of the cursor alone is not offered: its session stops at once.
impl Dispatch<ExtImageCopyCaptureCursorSessionV1, AtomicBool> for State {
    fn request(state: &mut Self, _: &Client, cursor: &ExtImageCopyCaptureCursorSessionV1, request: ext_image_copy_capture_cursor_session_v1::Request, asked: &AtomicBool, _: &DisplayHandle, init: &mut DataInit<'_, Self>) {
        if let ext_image_copy_capture_cursor_session_v1::Request::GetCaptureSession { session } = request {
            let session = init.init(session, ());
            if asked.swap(true, Ordering::Relaxed) {
                cursor.post_error(ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession, "the capture session was already made");
                return;
            }
            state.start_capture(session, Source::Nothing, false);
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
    fn request(state: &mut Self, _: &Client, resource: &ExtImageCopyCaptureSessionV1, request: ext_image_copy_capture_session_v1::Request, _: &(), _: &DisplayHandle, init: &mut DataInit<'_, Self>) {
        let ext_image_copy_capture_session_v1::Request::CreateFrame { frame } = request else { return };
        let frame = init.init(frame, ());
        let Some(session) = state.captures.iter_mut().find(|session| session.resource == *resource) else { return };
        if session.frame.as_ref().is_some_and(|frame| frame.resource.is_alive()) {
            resource.post_error(ext_image_copy_capture_session_v1::Error::DuplicateFrame, "the last frame still exists");
            return;
        }
        session.frame = Some(Frame { resource: frame, stage: Stage::Preparing(None) });
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for State {
    fn request(state: &mut Self, _: &Client, resource: &ExtImageCopyCaptureFrameV1, request: ext_image_copy_capture_frame_v1::Request, _: &(), _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        use ext_image_copy_capture_frame_v1::{Error, Request};
        if matches!(request, Request::Destroy) { return; }
        let Some(frame) = state.capture_of(resource) else {
            if matches!(request, Request::Capture) { resource.failed(FailureReason::Stopped); }
            return;
        };
        let Stage::Preparing(buffer) = &mut frame.stage else {
            resource.post_error(Error::AlreadyCaptured, "the frame was captured");
            return;
        };
        match request {
            Request::AttachBuffer { buffer: attached } => *buffer = Some(attached),
            // Every copy fills the whole buffer.
            Request::DamageBuffer { x, y, width, height } if x < 0 || y < 0 || width <= 0 || height <= 0 => {
                resource.post_error(Error::InvalidBufferDamage, "damage outside the buffer");
            }
            Request::Capture => match buffer.take() {
                Some(buffer) => frame.stage = Stage::Waiting(buffer),
                None => resource.post_error(Error::NoBuffer, "no buffer is attached"),
            },
            _ => {}
        }
    }
}
