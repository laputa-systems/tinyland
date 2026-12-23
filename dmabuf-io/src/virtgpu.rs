//! Read-back of virtio-gpu buffers whose pixels exist only on the host.
//!
//! A resource that virgl renders to lives on the host, and the guest pages behind its dma-buf stay
//! empty until the guest asks for a copy. The virtio-gpu driver implements no
//! `begin_cpu_access`, so `DMA_BUF_IOCTL_SYNC` succeeds without making that copy. Blob resources
//! need none: their mapping is the host memory itself, or guest memory the GPU writes.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::ptr;

const DRIVER: &str = "virtio_gpu";

// _IOWR('d', nr, size) from Linux's <drm/drm.h> and <drm/virtgpu_drm.h>.
const DRM_IOCTL_VERSION: u32 = 0xc040_6400;
const DRM_IOCTL_GEM_CLOSE: u32 = 0x4008_6409;
const DRM_IOCTL_PRIME_FD_TO_HANDLE: u32 = 0xc00c_642e;
const DRM_IOCTL_VIRTGPU_GETPARAM: u32 = 0xc010_6443;
const DRM_IOCTL_VIRTGPU_RESOURCE_INFO: u32 = 0xc010_6445;
const DRM_IOCTL_VIRTGPU_TRANSFER_FROM_HOST: u32 = 0xc02c_6446;
const DRM_IOCTL_VIRTGPU_CONTEXT_INIT: u32 = 0xc010_644b;
const VIRTGPU_PARAM_3D_FEATURES: u64 = 1;

#[repr(C)]
struct Version {
    major: libc::c_int,
    minor: libc::c_int,
    patch: libc::c_int,
    name_len: usize,
    name: *mut u8,
    date_len: usize,
    date: *mut u8,
    desc_len: usize,
    desc: *mut u8,
}

#[repr(C)]
struct GemClose {
    handle: u32,
    pad: u32,
}

#[repr(C)]
struct PrimeHandle {
    handle: u32,
    flags: u32,
    fd: i32,
}

#[repr(C)]
struct GetParam {
    param: u64,
    value: *mut libc::c_int,
}

#[repr(C)]
#[derive(Default)]
struct ResourceInfo {
    bo_handle: u32,
    res_handle: u32,
    size: u32,
    blob_mem: u32,
}

#[repr(C)]
struct TransferFromHost {
    bo_handle: u32,
    x: u32,
    y: u32,
    z: u32,
    w: u32,
    h: u32,
    d: u32,
    level: u32,
    offset: u32,
    stride: u32,
    layer_stride: u32,
}

#[repr(C)]
struct ContextInit {
    num_params: u32,
    pad: u32,
    params: u64,
}

const _: () = {
    assert!(size_of::<GemClose>() == 0x08);
    assert!(size_of::<ContextInit>() == 0x10);
    assert!(size_of::<Version>() == 0x40);
    assert!(size_of::<PrimeHandle>() == 0x0c);
    assert!(size_of::<GetParam>() == 0x10);
    assert!(size_of::<ResourceInfo>() == 0x10);
    assert!(size_of::<TransferFromHost>() == 0x2c);
};

/// # Safety
///
/// `T` must be the structure `request` names, and every pointer in it must be valid for what the
/// kernel reads or writes through it.
unsafe fn ioctl<T>(device: &File, request: u32, arg: &mut T) -> io::Result<()> {
    loop {
        // SAFETY: the caller guarantees that `arg` matches `request`.
        let rc = unsafe { libc::ioctl(device.as_raw_fd(), request as libc::Ioctl, ptr::from_mut(arg)) };
        if rc == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn is_virtio_gpu(device: &File) -> io::Result<bool> {
    let mut name = [0u8; 32];
    let mut version = Version {
        major: 0,
        minor: 0,
        patch: 0,
        name_len: name.len(),
        name: name.as_mut_ptr(),
        date_len: 0,
        date: ptr::null_mut(),
        desc_len: 0,
        desc: ptr::null_mut(),
    };
    // SAFETY: `Version` is `struct drm_version`; `name` holds `name_len` bytes and the other lengths are zero.
    unsafe { ioctl(device, DRM_IOCTL_VERSION, &mut version)? };
    Ok(name.get(..version.name_len) == Some(DRIVER.as_bytes()))
}

fn has_3d(device: &File) -> io::Result<bool> {
    let mut value: libc::c_int = 0;
    let mut arg = GetParam { param: VIRTGPU_PARAM_3D_FEATURES, value: &raw mut value };
    // SAFETY: `GetParam` is `struct drm_virtgpu_getparam`, whose value is the address of an int.
    unsafe { ioctl(device, DRM_IOCTL_VIRTGPU_GETPARAM, &mut arg)? };
    Ok(value != 0)
}

fn import(device: &File, dmabuf: BorrowedFd<'_>) -> io::Result<u32> {
    let mut arg = PrimeHandle { handle: 0, flags: 0, fd: dmabuf.as_raw_fd() };
    // SAFETY: `PrimeHandle` is `struct drm_prime_handle`.
    unsafe { ioctl(device, DRM_IOCTL_PRIME_FD_TO_HANDLE, &mut arg)? };
    Ok(arg.handle)
}

/// Imports `dmabuf` again, now into a host context that can copy it.
///
/// The driver attaches a buffer to the file's host context when it is imported, and a new file has
/// no context until something asks for one.
fn import_into_context(device: &File, dmabuf: BorrowedFd<'_>, handle: u32) -> io::Result<u32> {
    let mut close = GemClose { handle, pad: 0 };
    // SAFETY: `GemClose` is `struct drm_gem_close`.
    unsafe { ioctl(device, DRM_IOCTL_GEM_CLOSE, &mut close)? };
    let mut init = ContextInit { num_params: 0, pad: 0, params: 0 };
    // SAFETY: `ContextInit` is `struct drm_virtgpu_context_init`, and it names no parameters to read.
    match unsafe { ioctl(device, DRM_IOCTL_VIRTGPU_CONTEXT_INIT, &mut init) } {
        // A device without this request creates the context on import.
        Err(error) if error.raw_os_error() != Some(libc::EINVAL) => return Err(error),
        _ => {}
    }
    import(device, dmabuf)
}

/// The driver that exported a dma-buf, or `None` for another kind of file.
fn exporter(fd: BorrowedFd<'_>) -> io::Result<Option<String>> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd()))?;
    Ok(info.lines().find_map(|line| line.strip_prefix("exp_name:")).map(|name| name.trim().to_owned()))
}

/// A dma-buf whose pixels the host has to copy into guest memory before the CPU reads them.
///
/// Each holds a DRM file of its own. The host stops serving a context after an invalid copy, and a
/// client chooses the size of its buffer, so clients must not share one.
pub struct HostPixels {
    device: File,
    handle: u32,
}

impl HostPixels {
    /// Finds out whether `dmabuf` needs a copy. `None` means its mapping already shows the pixels.
    ///
    /// Fails when virtio-gpu exported the buffer and no render node this process may open owns it,
    /// because nothing then tells whether the CPU can see the pixels.
    pub fn of(dmabuf: BorrowedFd<'_>) -> io::Result<Option<Self>> {
        if exporter(dmabuf)?.as_deref() != Some(DRIVER) {
            return Ok(None);
        }
        for entry in fs::read_dir("/dev/dri")? {
            let entry = entry?;
            if !entry.file_name().as_encoded_bytes().starts_with(b"renderD") {
                continue;
            }
            let Ok(device) = OpenOptions::new().read(true).write(true).open(entry.path()) else { continue };
            if !is_virtio_gpu(&device)? {
                continue;
            }
            // The driver imports only the buffers of its own device.
            let Ok(handle) = import(&device, dmabuf) else { continue };
            let mut info = ResourceInfo { bo_handle: handle, ..ResourceInfo::default() };
            // SAFETY: `ResourceInfo` is `struct drm_virtgpu_resource_info`.
            unsafe { ioctl(&device, DRM_IOCTL_VIRTGPU_RESOURCE_INFO, &mut info)? };
            if info.blob_mem != 0 || !has_3d(&device)? {
                return Ok(None);
            }
            let handle = import_into_context(&device, dmabuf, handle)?;
            return Ok(Some(Self { device, handle }));
        }
        Err(io::Error::new(io::ErrorKind::NotFound, "no render node owns this virtio-gpu buffer"))
    }

    /// Queues a copy of the top-left `width` by `height` pixels into guest memory.
    ///
    /// The copy runs after the work already queued for the buffer and adds a write fence to it, so
    /// [`dmabuf_fence_ready`](crate::dmabuf_fence_ready) reports when the pixels are there.
    pub fn queue_copy(&self, width: u32, height: u32) -> io::Result<()> {
        let mut transfer = TransferFromHost {
            bo_handle: self.handle,
            x: 0,
            y: 0,
            z: 0,
            w: width,
            h: height,
            d: 1,
            level: 0,
            offset: 0,
            stride: 0,
            layer_stride: 0,
        };
        // SAFETY: `TransferFromHost` is `struct drm_virtgpu_3d_transfer_from_host`.
        unsafe { ioctl(&self.device, DRM_IOCTL_VIRTGPU_TRANSFER_FROM_HOST, &mut transfer) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    #[test]
    fn a_file_that_is_no_dma_buf_needs_no_copy() {
        let file = File::open("/proc/self/exe").unwrap();
        assert_eq!(exporter(file.as_fd()).unwrap(), None);
        assert!(HostPixels::of(file.as_fd()).unwrap().is_none());
    }
}
