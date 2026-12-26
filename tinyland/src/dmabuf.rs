use crate::positioner::Rect;
use crate::shm::{ShmFormat, SurfacePixels};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_buffer_params_v1;

pub const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
pub const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
pub const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");
pub const DRM_FORMAT_XBGR8888: u32 = u32::from_le_bytes(*b"XB24");

pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub const MAX_PLANES: usize = 4;

pub const SUPPORTED_FORMATS: &[(u32, ShmFormat)] = &[
    (DRM_FORMAT_ARGB8888, ShmFormat::Argb8888),
    (DRM_FORMAT_XRGB8888, ShmFormat::Xrgb8888),
    (DRM_FORMAT_ABGR8888, ShmFormat::Abgr8888),
    (DRM_FORMAT_XBGR8888, ShmFormat::Xbgr8888),
];

pub fn format_from_fourcc(fourcc: u32) -> Option<ShmFormat> {
    SUPPORTED_FORMATS
        .iter()
        .find(|(code, _)| *code == fourcc)
        .map(|(_, fmt)| *fmt)
}

/// Build the sealed read-only memfd format table required by `zwp_linux_dmabuf_feedback_v1`.
///
/// Each entry is 16 bytes: `u32 format`, `u32 pad (0)`, `u64 modifier` in native endianness.
pub fn build_format_table() -> io::Result<(OwnedFd, u32)> {
    use rustix::fs::{fcntl_add_seals, memfd_create, MemfdFlags, SealFlags};
    use std::io::Write;

    let fd = memfd_create(
        c"tinyland-dmabuf-formats",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )
    .map_err(io::Error::from)?;

    let mut bytes = Vec::with_capacity(SUPPORTED_FORMATS.len() * 16);
    for &(fourcc, _) in SUPPORTED_FORMATS {
        bytes.extend_from_slice(&fourcc.to_ne_bytes());
        bytes.extend_from_slice(&0u32.to_ne_bytes());
        bytes.extend_from_slice(&DRM_FORMAT_MOD_LINEAR.to_ne_bytes());
    }

    let mut file = File::from(fd);
    file.write_all(&bytes)?;
    let fd: OwnedFd = file.into();
    let _ = fcntl_add_seals(
        &fd,
        SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE | SealFlags::SEAL,
    );
    Ok((fd, bytes.len() as u32))
}

/// Encode tranche format indices (native-endian `u16` per supported format).
pub fn format_table_indices() -> Vec<u8> {
    let mut out = Vec::with_capacity(SUPPORTED_FORMATS.len() * 2);
    for i in 0..SUPPORTED_FORMATS.len() {
        out.extend_from_slice(&(i as u16).to_ne_bytes());
    }
    out
}

pub(crate) struct DmabufPlane {
    pub file: Arc<File>,
    pub offset: u32,
    pub stride: u32,
    pub modifier: u64,
}

#[derive(Default)]
pub(crate) struct DmabufParams {
    pub planes: [Option<DmabufPlane>; MAX_PLANES],
    pub used: bool,
}

#[derive(Clone)]
pub(crate) struct DmabufBufferData {
    pub file: Arc<File>,
    #[cfg(test)]
    pub fence_fd: Option<Arc<File>>,
    pub host_pixels: Option<Arc<dmabuf_io::HostPixels>>,
    pub size: u64,
    pub offset: u32,
    pub width: i32,
    pub height: i32,
    pub stride: u32,
    pub format: ShmFormat,
    pub y_invert: bool,
}

impl DmabufBufferData {
    pub(crate) fn fence_file(&self) -> &File {
        #[cfg(test)]
        if let Some(ref f) = self.fence_fd {
            return f;
        }
        &self.file
    }

    /// Asks for whatever has to happen before a commit's pixels can be read. The buffer's fence then tells when it has.
    pub(crate) fn start_read(&self) -> io::Result<()> {
        match &self.host_pixels {
            Some(pixels) => pixels.queue_copy(self.width as u32, self.height as u32),
            None => Ok(()),
        }
    }

    pub(crate) fn fence_ready(&self) -> io::Result<bool> {
        dmabuf_io::dmabuf_fence_ready(self.fence_file().as_fd())
    }

    pub(crate) fn read_rows(&self, require_sync: bool) -> Result<SurfacePixels, ReadError> {
        let bytes = dmabuf_io::dmabuf_read_rows(
            self.file.as_fd(),
            self.size,
            self.offset,
            self.width as u32,
            self.height as u32,
            self.stride,
            self.y_invert,
            require_sync,
        )
        .map_err(|e| ReadError::new("dmabuf read failed", e))?;
        Ok(SurfacePixels {
            width: self.width as u32,
            height: self.height as u32,
            format: self.format,
            bytes,
        })
    }

    pub(crate) fn read_rects(
        &self,
        pixels: &mut SurfacePixels,
        rects: &[Rect],
        require_sync: bool,
    ) -> Result<(), ReadError> {
        if pixels.width != self.width as u32 || pixels.height != self.height as u32 {
            return Err(ReadError::Failed("dmabuf partial read size mismatch".into()));
        }
        let copy_rects: Vec<dmabuf_io::CopyRect> = rects
            .iter()
            .filter_map(|r| {
                let x0 = r.x.max(0);
                let y0 = r.y.max(0);
                let x1 = r.x.saturating_add(r.width).min(self.width);
                let y1 = r.y.saturating_add(r.height).min(self.height);
                if x1 <= x0 || y1 <= y0 {
                    return None;
                }
                Some(dmabuf_io::CopyRect {
                    x: x0 as u32,
                    y: y0 as u32,
                    w: (x1 - x0) as u32,
                    h: (y1 - y0) as u32,
                })
            })
            .collect();
        dmabuf_io::dmabuf_read_rects(
            self.file.as_fd(),
            self.size,
            self.offset,
            self.width as u32,
            self.height as u32,
            self.stride,
            self.y_invert,
            require_sync,
            &mut pixels.bytes,
            &copy_rects,
        )
        .map_err(|e| ReadError::new("dmabuf partial read failed", e))?;
        pixels.format = self.format;
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) enum ReadError {
    /// The buffer got another write fence after the last look at them. They tell when to read again.
    Pending,
    Failed(String),
}

impl ReadError {
    fn new(what: &str, error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::WouldBlock { Self::Pending } else { Self::Failed(format!("{what}: {error}")) }
    }
}

pub(crate) enum ValidateOutcome {
    Ok(DmabufBufferData),
    ProtocolError(zwp_linux_buffer_params_v1::Error, &'static str),
    Failed(String),
}

pub(crate) fn validate_params(
    params: &mut DmabufParams,
    width: i32,
    height: i32,
    format: u32,
    flags: u32,
    require_sync: bool,
) -> ValidateOutcome {
    if params.used {
        return ValidateOutcome::ProtocolError(
            zwp_linux_buffer_params_v1::Error::AlreadyUsed,
            "dmabuf params already used",
        );
    }
    params.used = true;

    let Some(plane0) = params.planes[0].take() else {
        return ValidateOutcome::ProtocolError(
            zwp_linux_buffer_params_v1::Error::Incomplete,
            "dmabuf missing plane 0",
        );
    };
    if params.planes[1..].iter().any(|p| p.is_some()) {
        return ValidateOutcome::ProtocolError(
            zwp_linux_buffer_params_v1::Error::Incomplete,
            "multi-plane dmabuf is not supported",
        );
    }

    if width <= 0 || height <= 0 || width > dmabuf_io::MAX_DIM as i32 || height > dmabuf_io::MAX_DIM as i32 {
        return ValidateOutcome::ProtocolError(
            zwp_linux_buffer_params_v1::Error::InvalidDimensions,
            "invalid dmabuf dimensions",
        );
    }

    let y_invert_bit = zwp_linux_buffer_params_v1::Flags::YInvert.bits();
    if flags & !y_invert_bit != 0 {
        return ValidateOutcome::Failed(format!("unsupported dmabuf flags {flags:#x}"));
    }

    let Some(shm_format) = format_from_fourcc(format) else {
        return ValidateOutcome::Failed(format!("unsupported dmabuf format {format:#x}"));
    };

    if plane0.modifier != DRM_FORMAT_MOD_LINEAR {
        return ValidateOutcome::Failed(format!(
            "unsupported dmabuf modifier {:#x}",
            plane0.modifier
        ));
    }

    let row_bytes = (width as u32).saturating_mul(4);
    if plane0.stride < row_bytes || plane0.stride % 4 != 0 || plane0.stride > dmabuf_io::MAX_STRIDE {
        return ValidateOutcome::ProtocolError(
            zwp_linux_buffer_params_v1::Error::OutOfBounds,
            "invalid dmabuf stride",
        );
    }

    let size = match dmabuf_io::dmabuf_size(plane0.file.as_fd()) {
        Ok(sz) => sz,
        Err(err) => return ValidateOutcome::Failed(format!("dmabuf size query failed: {err}")),
    };

    let Some(span) = u64::from(plane0.stride).checked_mul(u64::from(height as u32)) else {
        return ValidateOutcome::ProtocolError(
            zwp_linux_buffer_params_v1::Error::OutOfBounds,
            "dmabuf size overflow",
        );
    };
    let Some(end) = u64::from(plane0.offset).checked_add(span) else {
        return ValidateOutcome::ProtocolError(
            zwp_linux_buffer_params_v1::Error::OutOfBounds,
            "dmabuf offset overflow",
        );
    };
    if end > size {
        return ValidateOutcome::ProtocolError(
            zwp_linux_buffer_params_v1::Error::OutOfBounds,
            "dmabuf plane exceeds backing size",
        );
    }

    if require_sync {
        if let Err(err) = dmabuf_io::dmabuf_probe_sync(plane0.file.as_fd()) {
            return ValidateOutcome::Failed(format!("dmabuf sync probe failed: {err}"));
        }
    }

    let host_pixels = match dmabuf_io::HostPixels::of(plane0.file.as_fd()) {
        Ok(pixels) => pixels.map(Arc::new),
        Err(err) => return ValidateOutcome::Failed(format!("dmabuf pixels are out of reach: {err}")),
    };

    ValidateOutcome::Ok(DmabufBufferData {
        file: plane0.file,
        #[cfg(test)]
        fence_fd: None,
        host_pixels,
        size,
        offset: plane0.offset,
        width,
        height,
        stride: plane0.stride,
        format: shm_format,
        y_invert: (flags & y_invert_bit) != 0,
    })
}
