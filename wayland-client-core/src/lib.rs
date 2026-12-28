//! Wayland buffers and keyboard protocol handling. The caller owns scheduling, pixel conversion and surface commits.
//!
//! ```
//! use wayland_client::protocol::wl_surface::WlSurface;
//! use wayland_client_core::ShmBuffer;
//!
//! fn present(surface: &WlSurface, frame: &mut ShmBuffer, pixels: &[u8]) -> std::io::Result<()> {
//!     let (width, height) = frame.size();
//!     frame.write_all_at(pixels, 0)?;
//!     frame.attach(surface, [(0, 0, width, height)])?;
//!     surface.commit();
//!     Ok(())
//! }
//! ```

pub mod keyboard;

use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rustix::fs::{memfd_create, MemfdFlags};
use wayland_client::protocol::{wl_buffer, wl_shm, wl_shm_pool, wl_surface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

/// Delegate `Dispatch<WlBuffer, Release>` to `ShmBuffer` on the client's queue.
#[derive(Debug)]
pub struct Release(Arc<AtomicBool>);

impl<S: Dispatch<wl_buffer::WlBuffer, Release>> Dispatch<wl_buffer::WlBuffer, Release, S> for ShmBuffer {
    fn event(_: &mut S, _: &wl_buffer::WlBuffer, event: wl_buffer::Event, release: &Release, _: &Connection, _: &QueueHandle<S>) {
        if let wl_buffer::Event::Release = event {
            release.0.store(true, Ordering::Relaxed);
        }
    }
}

/// A tightly packed 32-bit frame with its own backing file.
#[derive(Debug)]
pub struct ShmBuffer {
    size: (u32, u32),
    memory: File,
    buffer: wl_buffer::WlBuffer,
    free: Arc<AtomicBool>,
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

impl ShmBuffer {
    /// The compositor must advertise the chosen format (XRGB8888, ARGB8888 or ABGR8888).
    ///
    /// # Errors
    /// Rejects other formats, empty dimensions and lengths outside the signed Wayland
    /// pool range. Propagates errors creating or sizing the backing file.
    pub fn new<S>(
        shm: &wl_shm::WlShm,
        size: (u32, u32),
        format: wl_shm::Format,
        handle: &QueueHandle<S>,
    ) -> io::Result<Self>
    where
        S: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, Release> + 'static,
    {
        if !matches!(format, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888 | wl_shm::Format::Abgr8888) {
            return Err(invalid("unsupported 32-bit buffer format"));
        }
        let bytes = size.0.checked_mul(size.1)
            .and_then(|pixels| pixels.checked_mul(4))
            .and_then(|bytes| i32::try_from(bytes).ok())
            .filter(|&bytes| bytes > 0)
            .ok_or_else(|| invalid("invalid Wayland SHM buffer size"))?;
        let memory = File::from(memfd_create("wayland-frame", MemfdFlags::CLOEXEC)?);
        memory.set_len(bytes as u64)?;
        let pool = shm.create_pool(memory.as_fd(), bytes, handle, ());
        let free = Arc::new(AtomicBool::new(true));
        let buffer = pool.create_buffer(0, size.0 as i32, size.1 as i32, (size.0 * 4) as i32, format, handle, Release(free.clone()));
        pool.destroy();
        Ok(Self { size, memory, buffer, free })
    }

    /// Width and height in buffer pixels.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// True before the first attachment and after dispatching each release.
    pub fn is_free(&self) -> bool {
        self.free.load(Ordering::Relaxed)
    }

    fn require_free(&self) -> io::Result<()> {
        if self.is_free() {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::WouldBlock, "buffer awaiting wl_buffer.release"))
        }
    }

    /// Write bytes in the selected wire format at a byte offset, only while released.
    ///
    /// # Errors
    /// Returns `WouldBlock` if busy, `InvalidInput` for out-of-bounds writes,
    /// or the backing file's write error.
    pub fn write_all_at(&mut self, pixels: &[u8], offset: u64) -> io::Result<()> {
        self.require_free()?;
        let bytes = u64::from(self.size.0 * self.size.1 * 4);
        if offset.checked_add(pixels.len() as u64).is_none_or(|end| end > bytes) {
            return Err(invalid("write exceeds Wayland SHM buffer"));
        }
        self.memory.write_all_at(pixels, offset)
    }

    /// Attach and damage in buffer pixels (x, y, width, height).
    ///
    /// Damage is clipped to the buffer. Commit this attachment before replacing it,
    /// or the compositor cannot send a release for this buffer.
    ///
    /// # Errors
    /// Returns `WouldBlock` if busy or `InvalidInput` for surfaces below version 4.
    pub fn attach(
        &mut self,
        surface: &wl_surface::WlSurface,
        damage: impl IntoIterator<Item = (u32, u32, u32, u32)>,
    ) -> io::Result<()> {
        self.require_free()?;
        if surface.version() < 4 {
            return Err(invalid("damage_buffer requires wl_surface version 4"));
        }
        self.free.store(false, Ordering::Relaxed);
        surface.attach(Some(&self.buffer), 0, 0);
        for (x, y, width, height) in damage {
            let width = width.min(self.size.0.saturating_sub(x));
            let height = height.min(self.size.1.saturating_sub(y));
            if width > 0 && height > 0 {
                surface.damage_buffer(x as i32, y as i32, width as i32, height as i32);
            }
        }
        Ok(())
    }
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use wayland_client::protocol::{wl_compositor, wl_registry};
    use wayland_client::{delegate_dispatch, delegate_noop};

    struct Client;
    delegate_noop!(Client: ignore wl_registry::WlRegistry);
    delegate_noop!(Client: wl_compositor::WlCompositor);
    delegate_noop!(Client: ignore wl_surface::WlSurface);
    delegate_noop!(Client: ignore wl_shm::WlShm);
    delegate_noop!(Client: wl_shm_pool::WlShmPool);
    delegate_dispatch!(Client: [wl_buffer::WlBuffer: Release] => ShmBuffer);

    fn requests(connection: &Connection, peer: &mut UnixStream) -> Vec<u32> {
        connection.flush().unwrap();
        let mut bytes = Vec::new();
        assert_eq!(peer.read_to_end(&mut bytes).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        bytes.chunks(4).map(|word| u32::from_ne_bytes(word.try_into().unwrap())).collect()
    }

    #[test]
    fn only_release_allows_reuse_and_damage_is_in_buffer_coordinates() {
        let (socket, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let connection = Connection::from_socket(socket).unwrap();
        let mut queue = connection.new_event_queue::<Client>();
        let handle = queue.handle();
        let registry = connection.display().get_registry(&handle, ());
        let shm: wl_shm::WlShm = registry.bind(1, 1, &handle, ());
        let compositor: wl_compositor::WlCompositor = registry.bind(2, 4, &handle, ());
        let surface = compositor.create_surface(&handle, ());
        let format = wl_shm::Format::Xrgb8888;
        for size in [(0, 3), (3, 0), (1 << 29, 1), (u32::MAX, 2)] {
            assert_eq!(ShmBuffer::new(&shm, size, format, &handle).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
        let mut frame = ShmBuffer::new(&shm, (5, 3), format, &handle).unwrap();
        requests(&connection, &mut peer);
        frame.write_all_at(&[1; 4], 56).unwrap();
        for offset in [57, u64::MAX] {
            assert_eq!(frame.write_all_at(&[2; 4], offset).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }

        frame.attach(&surface, [(2, 1, u32::MAX, 3), (5, 0, 1, 1), (0, 0, 0, 1)]).unwrap();
        assert!(!frame.is_free());
        assert_eq!(frame.write_all_at(&[3; 4], 56).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(frame.attach(&surface, []).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        let mut pixel = [0; 4];
        frame.memory.read_exact_at(&mut pixel, 56).unwrap();
        assert_eq!(pixel, [1; 4]);

        let id = frame.buffer.id().protocol_id();
        let target = surface.id().protocol_id();
        assert_eq!(requests(&connection, &mut peer), [
            target, (20 << 16) | u32::from(wl_surface::REQ_ATTACH_OPCODE), id, 0, 0,
            target, (24 << 16) | u32::from(wl_surface::REQ_DAMAGE_BUFFER_OPCODE), 2, 1, 3, 2,
        ]);
        surface.commit();
        requests(&connection, &mut peer);
        let release = (8u32 << 16) | u32::from(wl_buffer::EVT_RELEASE_OPCODE);
        peer.write_all(&[id.to_ne_bytes(), release.to_ne_bytes()].concat()).unwrap();
        queue.prepare_read().unwrap().read().unwrap();
        assert!(!frame.is_free());
        queue.dispatch_pending(&mut Client).unwrap();
        frame.write_all_at(&[4; 4], 56).unwrap();
        drop(frame);
        assert_eq!(requests(&connection, &mut peer), [id, (8 << 16) | u32::from(wl_buffer::REQ_DESTROY_OPCODE)]);
    }
}
