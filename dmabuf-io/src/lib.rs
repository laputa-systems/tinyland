//! Safe Linux dma-buf synchronization, fence polling, and CPU readback boundary.
//!
//! Keeps `unsafe` syscalls (`ioctl`, `mmap`, `munmap`, `lseek`, `poll`, `setitimer`) isolated
//! from the `tinyland` compositor crate.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::ptr;

const DMA_BUF_SYNC_READ: u64 = 1 << 0;
const DMA_BUF_SYNC_START: u64 = 0 << 2;
const DMA_BUF_SYNC_END: u64 = 1 << 2;
// _IOW('b', 0, struct dma_buf_sync) on Linux x86_64 and aarch64.
const DMA_BUF_IOCTL_SYNC: u32 = 0x4008_6200;

// `DMA_BUF_MAGIC` in <linux/magic.h>.
const DMA_BUF_MAGIC: u64 = 0x444d_4142;

mod limit;
mod virtgpu;
pub use virtgpu::HostPixels;

pub const MAX_DIM: u32 = 8192;
pub const MAX_STRIDE: u32 = 32768;

#[repr(C)]
struct DmaBufSync {
    flags: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CopyRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

fn ioctl_sync(fd: BorrowedFd<'_>, flags: u64) -> io::Result<()> {
    let mut arg = DmaBufSync { flags };
    // SAFETY: `DMA_BUF_IOCTL_SYNC` takes a pointer to `struct dma_buf_sync`
    // matching Linux's `<linux/dma-buf.h>` UAPI.
    let rc = unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            DMA_BUF_IOCTL_SYNC as libc::Ioctl,
            &mut arg as *mut DmaBufSync,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    Err(io::Error::last_os_error())
}

struct SyncGuard<'a> {
    fd: BorrowedFd<'a>,
    active: bool,
}

impl<'a> SyncGuard<'a> {
    /// The kernel waits here for every write fence that the buffer has by now, however recent. If one takes longer than
    /// [`limit::WAIT`], this fails with `WouldBlock`, and [`dmabuf_fence_ready`] tells when to try again.
    fn start_read(fd: BorrowedFd<'a>, require_sync: bool) -> io::Result<Self> {
        let started = {
            let _limit = limit::Limit::start();
            ioctl_sync(fd, DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ)
        };
        match started {
            Ok(()) => Ok(Self { fd, active: true }),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => Err(io::ErrorKind::WouldBlock.into()),
            Err(err) if !require_sync && err.raw_os_error() == Some(libc::ENOTTY) => {
                Ok(Self { fd, active: false })
            }
            Err(err) => Err(err),
        }
    }
}

impl Drop for SyncGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let end = || ioctl_sync(self.fd, DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ);
            while end().is_err_and(|err| err.kind() == io::ErrorKind::Interrupted) {}
        }
    }
}

struct MmapGuard {
    ptr: *mut libc::c_void,
    len: usize,
}

impl MmapGuard {
    fn map_readonly(fd: BorrowedFd<'_>, len: usize) -> io::Result<Self> {
        // SAFETY: `fd` is a valid borrowed file descriptor, `len > 0`, and the
        // mapping is read-only and unmapped in `Drop`.
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { ptr, len })
    }

    fn as_ptr(&self) -> *const u8 {
        self.ptr as *const u8
    }
}

impl Drop for MmapGuard {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` came from a successful `mmap`.
        unsafe {
            let _ = libc::munmap(self.ptr, self.len);
        }
    }
}

/// Query the total byte size of a dma-buf (or regular file / memfd) via `lseek(SEEK_END)`.
pub fn dmabuf_size(fd: BorrowedFd<'_>) -> io::Result<u64> {
    // SAFETY: `fd` is a valid open file descriptor.
    let end = unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END) };
    if end < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(end as u64)
}

/// Whether `fd` belongs to the kernel's dma-buf file system, which holds nothing else.
fn is_dmabuf(fd: BorrowedFd<'_>) -> io::Result<bool> {
    // SAFETY: `statfs` is plain data, and `fd` is a valid open file descriptor.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat.f_type as u64 == DMA_BUF_MAGIC)
}

/// Verify that `fd` is a dma-buf the CPU can read (rejecting ordinary files and truncatable
/// memfds with `ENOTTY`), without waiting for its producer.
///
/// `DMA_BUF_IOCTL_SYNC` waits for the buffer's write fences, so while one is pending only the
/// file's type is checked. A read after the fence signals still reports a failing exporter.
pub fn dmabuf_probe_sync(fd: BorrowedFd<'_>) -> io::Result<()> {
    if !is_dmabuf(fd)? {
        return Err(io::Error::from_raw_os_error(libc::ENOTTY));
    }
    if !dmabuf_fence_ready(fd)? {
        return Ok(());
    }
    match SyncGuard::start_read(fd, true) {
        // A fence came after the look at them.
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => Ok(()),
        started => started.map(drop),
    }
}

/// Non-blocking check whether a dma-buf's implicit write fences have signaled.
///
/// Returns `Ok(true)` when readable (`POLLIN`), `Ok(false)` when still pending,
/// or `Err` if `poll()` reports `POLLERR` or `POLLNVAL`.
pub fn dmabuf_fence_ready(fd: BorrowedFd<'_>) -> io::Result<bool> {
    let mut pfd = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: `pfd` points to a single valid `pollfd`.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Ok(false);
        }
        if pfd.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "dmabuf fence signaled error",
            ));
        }
        return Ok(pfd.revents & (libc::POLLIN | libc::POLLHUP) != 0);
    }
}

fn validate_layout(
    size: u64,
    offset: u32,
    width: u32,
    height: u32,
    stride: u32,
) -> io::Result<usize> {
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dmabuf dimensions out of range",
        ));
    }
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "dmabuf row overflow"))?;
    if stride < row_bytes || stride % 4 != 0 || stride > MAX_STRIDE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dmabuf stride invalid",
        ));
    }
    let span = u64::from(stride)
        .checked_mul(u64::from(height))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "dmabuf span overflow"))?;
    let end = u64::from(offset)
        .checked_add(span)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "dmabuf offset overflow"))?;
    if end > size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dmabuf plane exceeds fd size",
        ));
    }
    usize::try_from(end)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "dmabuf map size overflow"))
}

/// Copy a full linear 32-bpp dma-buf into a newly allocated tightly-packed `Vec<u8>`.
///
/// Fails with `WouldBlock`, before reading anything, while a write fence is pending.
pub fn dmabuf_read_rows(
    fd: BorrowedFd<'_>,
    size: u64,
    offset: u32,
    width: u32,
    height: u32,
    stride: u32,
    y_invert: bool,
    require_sync: bool,
) -> io::Result<Vec<u8>> {
    let map_len = validate_layout(size, offset, width, height, stride)?;
    let row_bytes = (width as usize) * 4;
    let total = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "dmabuf pixel size overflow"))?;

    let _sync = SyncGuard::start_read(fd, require_sync)?;
    let map = MmapGuard::map_readonly(fd, map_len)?;

    let mut out = vec![0u8; total];
    let base = map.as_ptr();
    let off = offset as usize;
    let stride_usize = stride as usize;
    let h = height as usize;

    for dst_y in 0..h {
        let src_y = if y_invert { h - 1 - dst_y } else { dst_y };
        let src_off = off + src_y * stride_usize;
        let dst_off = dst_y * row_bytes;
        // SAFETY: `validate_layout` guaranteed `src_off + row_bytes <= map_len`,
        // `out` is a distinct heap allocation of size `h * row_bytes`, and the
        // mapping stays alive for the duration of the loop.
        unsafe {
            ptr::copy_nonoverlapping(base.add(src_off), out.as_mut_ptr().add(dst_off), row_bytes);
        }
    }
    Ok(out)
}

/// Copy damaged rectangles from a linear 32-bpp dma-buf into an existing tightly-packed buffer.
///
/// Fails with `WouldBlock`, before writing anything, while a write fence is pending.
pub fn dmabuf_read_rects(
    fd: BorrowedFd<'_>,
    size: u64,
    offset: u32,
    width: u32,
    height: u32,
    stride: u32,
    y_invert: bool,
    require_sync: bool,
    dst: &mut [u8],
    rects: &[CopyRect],
) -> io::Result<()> {
    let map_len = validate_layout(size, offset, width, height, stride)?;
    let row_bytes = (width as usize) * 4;
    let expected = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "dmabuf pixel size overflow"))?;
    if dst.len() != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination buffer size mismatch",
        ));
    }
    if rects.is_empty() {
        return Ok(());
    }

    let _sync = SyncGuard::start_read(fd, require_sync)?;
    let map = MmapGuard::map_readonly(fd, map_len)?;

    let base = map.as_ptr();
    let off = offset as usize;
    let stride_usize = stride as usize;
    let h = height as usize;

    for r in rects {
        if r.w == 0 || r.h == 0 || r.x >= width || r.y >= height {
            continue;
        }
        let x0 = r.x as usize;
        let y0 = r.y as usize;
        let cw = (r.w as usize).min(width as usize - x0);
        let ch = (r.h as usize).min(height as usize - y0);
        let copy_bytes = cw * 4;
        for dy in 0..ch {
            let dst_y = y0 + dy;
            let src_y = if y_invert { h - 1 - dst_y } else { dst_y };
            let src_off = off + src_y * stride_usize + x0 * 4;
            let dst_off = dst_y * row_bytes + x0 * 4;
            // SAFETY: `x0 + cw <= width`, `src_y < height`, and `validate_layout`
            // guaranteed `off + (height - 1) * stride + width * 4 <= map_len`.
            unsafe {
                ptr::copy_nonoverlapping(
                    base.add(src_off),
                    dst.as_mut_ptr().add(dst_off),
                    copy_bytes,
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::{AsFd, FromRawFd};

    fn make_memfile(data: &[u8]) -> File {
        let mut f = tempfile_fd();
        f.write_all(data).unwrap();
        f
    }

    fn tempfile_fd() -> File {
        let name = b"dmabuf-io-test\0";
        // SAFETY: valid NUL-terminated name; returns owned fd or -1.
        let fd = unsafe { libc::memfd_create(name.as_ptr() as *const libc::c_char, 0) };
        assert!(fd >= 0, "memfd_create failed");
        // SAFETY: `fd` is a newly created owned descriptor.
        unsafe { File::from_raw_fd(fd) }
    }

    fn make_pipe() -> (File, File) {
        let mut fds = [0i32; 2];
        // SAFETY: valid 2-element array for `pipe`.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: newly created owned descriptors.
        unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
    }

    #[test]
    fn size_and_read_rows_with_offset_stride_and_y_invert() {
        // 2x2 image with offset=8, stride=12 (4 bytes padding per row)
        let mut raw = vec![0u8; 8 + 12 * 2];
        // row 0: pixel(0,0)=[1,2,3,4], pixel(1,0)=[5,6,7,8]
        raw[8..16].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        // row 1: pixel(0,1)=[9,10,11,12], pixel(1,1)=[13,14,15,16]
        raw[20..28].copy_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16]);

        let f = make_memfile(&raw);
        let sz = dmabuf_size(f.as_fd()).unwrap();
        assert_eq!(sz, raw.len() as u64);

        let normal = dmabuf_read_rows(f.as_fd(), sz, 8, 2, 2, 12, false, false).unwrap();
        assert_eq!(
            normal,
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]
        );

        let inverted = dmabuf_read_rows(f.as_fd(), sz, 8, 2, 2, 12, true, false).unwrap();
        assert_eq!(
            inverted,
            vec![9, 10, 11, 12, 13, 14, 15, 16, 1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    #[test]
    fn read_rects_updates_only_damaged_region() {
        let mut raw = vec![0u8; 16];
        raw.copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        let f = make_memfile(&raw);
        let mut dst = vec![0xffu8; 16];
        dmabuf_read_rects(
            f.as_fd(),
            16,
            0,
            2,
            2,
            8,
            false,
            false,
            &mut dst,
            &[CopyRect {
                x: 1,
                y: 1,
                w: 1,
                h: 1,
            }],
        )
        .unwrap();
        assert_eq!(&dst[0..12], &[0xff; 12]);
        assert_eq!(&dst[12..16], &[13, 14, 15, 16]);
    }

    #[test]
    fn probe_sync_rejects_non_dmabuf_fd() {
        let f = make_memfile(&[0u8; 16]);
        let err = dmabuf_probe_sync(f.as_fd()).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOTTY));
    }

    #[test]
    fn fence_ready_tracks_pipe_signal() {
        let (r, mut w) = make_pipe();
        assert!(!dmabuf_fence_ready(r.as_fd()).unwrap());
        w.write_all(&[1u8]).unwrap();
        assert!(dmabuf_fence_ready(r.as_fd()).unwrap());
    }

    #[test]
    fn rejects_out_of_bounds_layout() {
        let f = make_memfile(&[0u8; 12]);
        assert!(dmabuf_read_rows(f.as_fd(), 12, 0, 2, 2, 8, false, false).is_err());
        assert!(dmabuf_read_rows(f.as_fd(), 12, 0, 0, 2, 8, false, false).is_err());
        assert!(dmabuf_read_rows(f.as_fd(), 12, 0, 2, 2, 6, false, false).is_err());
    }
}
