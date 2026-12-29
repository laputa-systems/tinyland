use std::path::Path;

#[derive(Debug)]
pub(super) struct Image {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

pub(super) fn decode(path: &Path) -> Result<Image, String> {
    bounded(path, img::still::MAX_DIMENSION, img::still::MAX_DIMENSION)
}

pub(super) fn bounded(path: &Path, width: u32, height: u32) -> Result<Image, String> {
    let fd = rustix::fs::open(path, rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC | rustix::fs::OFlags::NOFOLLOW, rustix::fs::Mode::empty()).map_err(|e| e.to_string())?;
    let file = std::fs::File::from(fd);
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() > img::still::MAX_INPUT_BYTES {
        return Err("image must be a regular file within the input limit".into());
    }
    let data = img::still::read_bounded(file).map_err(|e| e.to_string())?;
    let bound = |side: u32| std::num::NonZeroU32::new(side).expect("positive display bound");
    let image = img::still::DisplayImage::decode(&data, bound(width), bound(height)).map_err(|e| e.to_string())?;
    let (width, height) = image.dimensions();
    Ok(Image { width: width as usize, height: height as usize, rgba: image.into_rgba() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use img::{jpeg_stream as jpeg, png_stream as png};

    fn file(data: &[u8]) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut file, data).unwrap();
        file
    }

    #[test]
    fn png_pixels_and_truncation() {
        let pixels = [255, 0, 20, 128, 0, 100, 255, 255];
        let bytes = png::encode(2, 1, png::ColorType::Rgba, png::BitDepth::Eight, &pixels, png::Compression::Low).unwrap();
        let decoded = decode(file(&bytes).path()).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.rgba, pixels);
        assert!(decode(file(&bytes[..bytes.len() - 8]).path()).is_err());
    }

    #[test]
    fn jpeg_pixels_and_truncation() {
        let pixels = [200, 20, 30].repeat(64);
        let options = jpeg::EncodeOptions { quality: 100, downsample: jpeg::Downsample::S444, blend_on_black: false, icc: None };
        let bytes = jpeg::encode_stream(8, 8, &pixels, jpeg::EncodeColorSpace::Rgb, &options).unwrap();
        let decoded = decode(file(&bytes).path()).unwrap();
        assert_eq!((decoded.width, decoded.height), (8, 8));
        for pixel in decoded.rgba.chunks_exact(4) {
            assert!((198..=202).contains(&pixel[0]));
            assert!((18..=22).contains(&pixel[1]));
            assert!((28..=32).contains(&pixel[2]));
            assert_eq!(pixel[3], 255);
        }
        assert!(decode(file(&bytes[..bytes.len() / 2]).path()).is_err());
    }

    #[test]
    fn limits_and_non_regular_files_are_rejected() {
        let side = img::still::MAX_DIMENSION + 1;
        let bytes = png::encode(side, 1, png::ColorType::Grayscale, png::BitDepth::Eight, &vec![0; side as usize], png::Compression::Low).unwrap();
        assert!(decode(file(&bytes).path()).is_err());
        let bytes = png::encode(4097, 1024, png::ColorType::Grayscale, png::BitDepth::Eight, &vec![0; 4097 * 1024], png::Compression::Low).unwrap();
        let scaled = bounded(file(&bytes).path(), 144, 88).unwrap();
        assert_eq!((scaled.width, scaled.height), (144, 35));
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(img::still::MAX_INPUT_BYTES + 1).unwrap();
        assert!(decode(file.path()).is_err());
        let directory = tempfile::tempdir().unwrap();
        assert!(decode(directory.path()).is_err());
        let valid = png::encode(1, 1, png::ColorType::Grayscale, png::BitDepth::Eight, &[42], png::Compression::Low).unwrap();
        let target = directory.path().join("image.png");
        std::fs::write(&target, valid).unwrap();
        assert!(decode(&target).is_ok());
        let link = directory.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(decode(&link).is_err());
        let fifo = directory.path().join("fifo");
        rustix::fs::mkfifoat(rustix::fs::CWD, &fifo, rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR).unwrap();
        assert!(decode(&fifo).is_err());
    }
}
