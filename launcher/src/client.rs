//! A window that is drawn into shared memory, and the wait for what concerns it.
use crate::canvas::Canvas;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use wayland_client::backend::WaylandError;
use wayland_client::globals::{registry_queue_init, BindError, GlobalList, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const BUFFERS: usize = 2;

/// Whether the compositor has given a buffer back.
pub type Free = Arc<AtomicBool>;

/// Handles the events that mean the same to every program here.
pub struct Common;

macro_rules! delegate_common {
    ($state:ty) => {
        wayland_client::delegate_noop!($state: wayland_client::protocol::wl_compositor::WlCompositor);
        wayland_client::delegate_noop!($state: wayland_client::protocol::wl_shm_pool::WlShmPool);
        wayland_client::delegate_noop!($state: ignore wayland_client::protocol::wl_shm::WlShm);
        wayland_client::delegate_noop!($state: ignore wayland_client::protocol::wl_surface::WlSurface);
        wayland_client::delegate_dispatch!($state: [wayland_client::protocol::wl_registry::WlRegistry: wayland_client::globals::GlobalListContents] => $crate::client::Common);
        wayland_client::delegate_dispatch!($state: [wayland_client::protocol::wl_buffer::WlBuffer: $crate::client::Free] => $crate::client::Common);
        wayland_client::delegate_dispatch!($state: [wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase: ()] => $crate::client::Common);
    };
}
pub(crate) use delegate_common;

impl<S: Dispatch<wl_registry::WlRegistry, GlobalListContents>> Dispatch<wl_registry::WlRegistry, GlobalListContents, S> for Common {
    fn event(_: &mut S, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<S>) {}
}

impl<S: Dispatch<wl_buffer::WlBuffer, Free>> Dispatch<wl_buffer::WlBuffer, Free, S> for Common {
    fn event(_: &mut S, _: &wl_buffer::WlBuffer, event: wl_buffer::Event, free: &Free, _: &Connection, _: &QueueHandle<S>) {
        if let wl_buffer::Event::Release = event {
            free.store(true, Ordering::Relaxed);
        }
    }
}

impl<S: Dispatch<xdg_wm_base::XdgWmBase, ()>> Dispatch<xdg_wm_base::XdgWmBase, (), S> for Common {
    fn event(_: &mut S, shell: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<S>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
        }
    }
}

pub trait State:
    Dispatch<wl_registry::WlRegistry, GlobalListContents>
    + Dispatch<wl_compositor::WlCompositor, ()>
    + Dispatch<wl_shm::WlShm, ()>
    + Dispatch<wl_shm_pool::WlShmPool, ()>
    + Dispatch<wl_surface::WlSurface, ()>
    + Dispatch<wl_buffer::WlBuffer, Free>
    + Dispatch<xdg_wm_base::XdgWmBase, ()>
    + Dispatch<xdg_surface::XdgSurface, ()>
    + Dispatch<xdg_toplevel::XdgToplevel, ()>
    + 'static
{
}

impl<S> State for S where
    S: Dispatch<wl_registry::WlRegistry, GlobalListContents>
        + Dispatch<wl_compositor::WlCompositor, ()>
        + Dispatch<wl_shm::WlShm, ()>
        + Dispatch<wl_shm_pool::WlShmPool, ()>
        + Dispatch<wl_surface::WlSurface, ()>
        + Dispatch<wl_buffer::WlBuffer, Free>
        + Dispatch<xdg_wm_base::XdgWmBase, ()>
        + Dispatch<xdg_surface::XdgSurface, ()>
        + Dispatch<xdg_toplevel::XdgToplevel, ()>
        + 'static
{
}

struct Frames {
    size: (i32, i32),
    memory: File,
    buffers: Vec<(wl_buffer::WlBuffer, Free)>,
}

impl Frames {
    fn new<S: State>(shm: &wl_shm::WlShm, size: (i32, i32), handle: &QueueHandle<S>) -> Result<Self, String> {
        let bytes = size.0 * size.1 * 4;
        let describe = |error: std::io::Error| format!("memfd: {error}");
        let memory = File::from(rustix::fs::memfd_create("tinyland-frames", rustix::fs::MemfdFlags::CLOEXEC).map_err(|error| describe(error.into()))?);
        memory.set_len(bytes as u64 * BUFFERS as u64).map_err(describe)?;
        let pool = shm.create_pool(memory.as_fd(), bytes * BUFFERS as i32, handle, ());
        let buffers = (0..BUFFERS as i32)
            .map(|index| {
                let free = Free::new(AtomicBool::new(true));
                (pool.create_buffer(index * bytes, size.0, size.1, size.0 * 4, wl_shm::Format::Xrgb8888, handle, Arc::clone(&free)), free)
            })
            .collect();
        pool.destroy();
        Ok(Frames { size, memory, buffers })
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        for (buffer, _) in &self.buffers {
            buffer.destroy();
        }
    }
}

pub struct Toplevel {
    pub surface: wl_surface::WlSurface,
    pub role: xdg_toplevel::XdgToplevel,
    shm: wl_shm::WlShm,
    frames: Option<Frames>,
}

pub fn missing(error: BindError) -> String {
    format!("bind a global: {error}")
}

pub fn connect<S: State>() -> Result<(Connection, GlobalList, EventQueue<S>), String> {
    let connection = Connection::connect_to_env().map_err(|error| format!("connect to the compositor: {error}"))?;
    let (globals, queue) = registry_queue_init::<S>(&connection).map_err(|error| format!("list the compositor's globals: {error}"))?;
    Ok((connection, globals, queue))
}

impl Toplevel {
    /// Creates a window. It appears once it has been committed without a frame, configured and shown.
    pub fn new<S: State>(globals: &GlobalList, handle: &QueueHandle<S>, app_id: &str, title: &str) -> Result<Self, String> {
        let compositor: wl_compositor::WlCompositor = globals.bind(handle, 4..=4, ()).map_err(missing)?;
        let shm = globals.bind(handle, 1..=1, ()).map_err(missing)?;
        let shell: xdg_wm_base::XdgWmBase = globals.bind(handle, 1..=1, ()).map_err(missing)?;
        let surface = compositor.create_surface(handle, ());
        let role = shell.get_xdg_surface(&surface, handle, ()).get_toplevel(handle, ());
        role.set_app_id(app_id.into());
        role.set_title(title.into());
        Ok(Toplevel { surface, role, shm, frames: None })
    }

    /// Shows a frame, unless the compositor still reads all the buffers.
    pub fn show<S: State>(&mut self, handle: &QueueHandle<S>, size: (i32, i32), draw: impl FnOnce() -> Canvas) -> Result<bool, String> {
        let frames = match self.frames.take().filter(|frames| frames.size == size) {
            Some(frames) => frames,
            None => Frames::new(&self.shm, size, handle)?,
        };
        let frames = self.frames.insert(frames);
        let Some(index) = frames.buffers.iter().position(|(_, free)| free.load(Ordering::Relaxed)) else { return Ok(false) };
        let (canvas, (buffer, free)) = (draw(), &frames.buffers[index]);
        frames.memory.write_all_at(&canvas.pixels, index as u64 * canvas.pixels.len() as u64).map_err(|error| format!("write a frame: {error}"))?;
        free.store(false, Ordering::Relaxed);
        self.surface.attach(Some(buffer), 0, 0);
        self.surface.damage_buffer(0, 0, size.0, size.1);
        self.surface.commit();
        Ok(true)
    }
}

fn lost(error: &dyn std::fmt::Display) -> String {
    format!("lost the compositor: {error}")
}

pub fn dispatch<S>(queue: &mut EventQueue<S>, state: &mut S) -> Result<(), String> {
    queue.dispatch_pending(state).map(|_| ()).map_err(|error| lost(&error))
}

/// Sleeps until the compositor sends something, one of the others can be read, or the limit is over. Says which of the
/// others can be read.
pub fn wait<S>(connection: &Connection, queue: &EventQueue<S>, others: &[BorrowedFd<'_>], limit: Option<Duration>) -> Result<Vec<bool>, String> {
    match connection.flush() {
        Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        result => result.map_err(|error| lost(&error))?,
    }
    let nothing = vec![false; others.len()];
    let Some(guard) = queue.prepare_read() else { return Ok(nothing) };
    let descriptor = guard.connection_fd();
    let mut polled: Vec<PollFd> = std::iter::once(&descriptor).chain(others).map(|fd| PollFd::new(fd, PollFlags::IN)).collect();
    let limit = limit.map(|limit| Timespec { tv_sec: limit.as_secs() as i64, tv_nsec: i64::from(limit.subsec_nanos()) });
    match poll(&mut polled, limit.as_ref()) {
        Err(rustix::io::Errno::INTR) => return Ok(nothing),
        Err(error) => return Err(lost(&error)),
        Ok(_) => {}
    }
    let ready: Vec<bool> = polled.iter().map(|fd| !fd.revents().is_empty()).collect();
    drop(polled);
    if ready[0] {
        match guard.read() {
            Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            result => {
                result.map_err(|error| lost(&error))?;
            }
        }
    }
    Ok(ready[1..].to_vec())
}
