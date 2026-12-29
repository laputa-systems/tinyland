//! A window that is drawn into shared memory, and the wait for what concerns it.
use crate::canvas::Canvas;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::os::fd::BorrowedFd;
use std::time::Duration;
use wayland_client::backend::WaylandError;
use wayland_client::globals::{registry_queue_init, BindError, GlobalList, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_client_core::{Release, ShmBuffer};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const BUFFERS: usize = 2;

/// Handles the events that mean the same to every program here.
pub struct Common;

macro_rules! delegate_common {
    ($state:ty) => {
        wayland_client::delegate_noop!($state: wayland_client::protocol::wl_compositor::WlCompositor);
        wayland_client::delegate_noop!($state: wayland_client::protocol::wl_shm_pool::WlShmPool);
        wayland_client::delegate_noop!($state: ignore wayland_client::protocol::wl_shm::WlShm);
        wayland_client::delegate_noop!($state: ignore wayland_client::protocol::wl_surface::WlSurface);
        wayland_client::delegate_dispatch!($state: [wayland_client::protocol::wl_registry::WlRegistry: wayland_client::globals::GlobalListContents] => $crate::client::Common);
        wayland_client::delegate_dispatch!($state: [wayland_client::protocol::wl_buffer::WlBuffer: wayland_client_core::Release] => wayland_client_core::ShmBuffer);
        wayland_client::delegate_dispatch!($state: [wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase: ()] => $crate::client::Common);
    };
}
pub(crate) use delegate_common;

impl<S: Dispatch<wl_registry::WlRegistry, GlobalListContents>> Dispatch<wl_registry::WlRegistry, GlobalListContents, S> for Common {
    fn event(_: &mut S, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<S>) {}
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
    + Dispatch<wl_buffer::WlBuffer, Release>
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
        + Dispatch<wl_buffer::WlBuffer, Release>
        + Dispatch<xdg_wm_base::XdgWmBase, ()>
        + Dispatch<xdg_surface::XdgSurface, ()>
        + Dispatch<xdg_toplevel::XdgToplevel, ()>
        + 'static
{
}

pub struct Toplevel {
    pub surface: wl_surface::WlSurface,
    pub role: xdg_toplevel::XdgToplevel,
    shm: wl_shm::WlShm,
    buffers: Vec<ShmBuffer>,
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
        Ok(Toplevel { surface, role, shm, buffers: Vec::new() })
    }

    /// Shows a frame, unless the compositor still reads all the buffers.
    pub fn show<S: State>(&mut self, handle: &QueueHandle<S>, size: (i32, i32), draw: impl FnOnce() -> Canvas) -> Result<bool, String> {
        let size = (size.0 as u32, size.1 as u32);
        self.buffers.retain(|buffer| buffer.size() == size || !buffer.is_free());
        let describe = |error: std::io::Error| format!("show a frame: {error}");
        let index = match self.buffers.iter().position(ShmBuffer::is_free) {
            Some(index) => index,
            None if self.buffers.len() == BUFFERS => return Ok(false),
            None => {
                self.buffers.push(ShmBuffer::new(&self.shm, size, wl_shm::Format::Xrgb8888, handle).map_err(describe)?);
                self.buffers.len() - 1
            }
        };
        let buffer = &mut self.buffers[index];
        buffer.write_all_at(&draw().pixels, 0).map_err(describe)?;
        buffer.attach(&self.surface, [(0, 0, size.0, size.1)]).map_err(describe)?;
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
    wait_for(connection, queue, &others.iter().map(|&fd| (fd, PollFlags::IN)).collect::<Vec<_>>(), limit)
}

pub(crate) fn wait_for<S>(connection: &Connection, queue: &EventQueue<S>, others: &[(BorrowedFd<'_>, PollFlags)], limit: Option<Duration>) -> Result<Vec<bool>, String> {
    match connection.flush() {
        Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        result => result.map_err(|error| lost(&error))?,
    }
    let nothing = vec![false; others.len()];
    let Some(guard) = queue.prepare_read() else { return Ok(nothing) };
    let descriptor = guard.connection_fd();
    let mut polled = vec![PollFd::new(&descriptor, PollFlags::IN)];
    polled.extend(others.iter().map(|(fd, events)| PollFd::new(fd, *events)));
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
