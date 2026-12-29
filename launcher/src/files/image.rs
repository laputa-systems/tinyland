use std::io::Read;
use std::path::Path;

use img::{jpeg_stream as jpeg, png_stream as png};

const MAX_INPUT: usize = 16 * 1024 * 1024;
const MAX_PIXELS: usize = 4 * 1024 * 1024;
const MAX_DIMENSION: usize = 4096;

#[derive(Debug)]
pub(super) struct Image {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

pub(super) fn decode(path: &Path) -> Result<Image, String> {
    let fd = rustix::fs::open(path, rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC | rustix::fs::OFlags::NOFOLLOW, rustix::fs::Mode::empty()).map_err(|e| e.to_string())?;
    let file = std::fs::File::from(fd);
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_INPUT as u64 {
        return Err("image must be a regular file within the input limit".into());
    }
    let mut data = Vec::new();
    file.take((MAX_INPUT + 1) as u64).read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.len() > MAX_INPUT { return Err("image exceeds the input limit".into()); }
    if data.starts_with(b"\x89PNG\r\n\x1a\n") { decode_png(&data) }
    else if data.starts_with(&[0xff, 0xd8]) { decode_jpeg(&data) }
    else { Err("unsupported image format".into()) }
}

fn image(width: u32, height: u32) -> Result<Image, String> {
    let (width, height) = (width as usize, height as usize);
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION || width.checked_mul(height).is_none_or(|n| n > MAX_PIXELS) {
        return Err("image dimensions exceed the limit".into());
    }
    Ok(Image { width, height, rgba: vec![0; width * height * 4] })
}

fn decode_png(data: &[u8]) -> Result<Image, String> {
    let mut decoder = png::Decoder::new(MAX_INPUT);
    decoder.push(data).map_err(|e| e.to_string())?;
    decoder.finish();
    let info = match decoder.next_event().map_err(|e| e.to_string())? {
        png::Event::Header(info) => info,
        _ => return Err("missing PNG header".into()),
    };
    if info.animation_control.is_some() { return Err("animated PNG is unsupported".into()); }
    let mut image = image(info.width, info.height)?;
    let channels = match info.color_type {
        png::ColorType::Grayscale => if info.trns.is_some() { 2 } else { 1 },
        png::ColorType::Rgb => if info.trns.is_some() { 4 } else { 3 },
        png::ColorType::Indexed => if info.trns.is_some() { 4 } else { 3 },
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgba => 4,
    };
    let passes: &[(usize, usize, usize, usize)] = if info.interlaced {
        &[(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)]
    } else { &[(0, 0, 1, 1)] };
    let mut pass = 0;
    let mut y = 0;
    let mut rows = 0;
    loop {
        match decoder.next_event().map_err(|e| e.to_string())? {
            png::Event::Row { data, .. } => {
                while pass < passes.len() {
                    let (x0, y0, _, dy) = passes[pass];
                    if x0 < image.width && y0 + y * dy < image.height { break; }
                    pass += 1;
                    y = 0;
                }
                let &(x0, y0, dx, dy) = passes.get(pass).ok_or("unexpected PNG row")?;
                let count = (image.width - x0).div_ceil(dx);
                if data.len() != count * channels { return Err("invalid PNG row length".into()); }
                for (x, pixel) in data.chunks_exact(channels).enumerate() {
                    let offset = ((y0 + y * dy) * image.width + x0 + x * dx) * 4;
                    let rgba = match channels {
                        1 => [pixel[0], pixel[0], pixel[0], 255],
                        2 => [pixel[0], pixel[0], pixel[0], pixel[1]],
                        3 => [pixel[0], pixel[1], pixel[2], 255],
                        4 => [pixel[0], pixel[1], pixel[2], pixel[3]],
                        _ => unreachable!(),
                    };
                    image.rgba[offset..offset + 4].copy_from_slice(&rgba);
                }
                y += 1;
                rows += 1;
            }
            png::Event::FrameEnd => {},
            png::Event::Complete if rows > 0 => return Ok(image),
            _ => return Err("incomplete PNG".into()),
        }
    }
}

struct JpegSource<'a> { data: &'a [u8], supplied: bool }

impl jpeg::Source for JpegSource<'_> {
    fn data(&self) -> &[u8] { self.data }
    fn fill_input_buffer(&mut self, state: &mut jpeg::SourceState) -> bool {
        if self.supplied { return false; }
        self.supplied = true;
        state.next_input_byte = 0;
        state.bytes_in_buffer = self.data.len();
        true
    }
    fn skip_input_data(&mut self, state: &mut jpeg::SourceState, count: i64) {
        let count = (count as usize).min(state.bytes_in_buffer);
        state.next_input_byte += count;
        state.bytes_in_buffer -= count;
    }
    fn term_source(&mut self) {}
}

fn decode_jpeg(data: &[u8]) -> Result<Image, String> {
    let mut decoder = jpeg::Decompress::new(JpegSource { data, supplied: false });
    decoder.count_corrupt_warnings = true;
    if decoder.read_header(true).map_err(|e| e.to_string())? != jpeg::ReadHeader::HeaderOk { return Err("incomplete JPEG header".into()); }
    if !(1..=4).contains(&decoder.num_components) { return Err("unsupported JPEG component count".into()); }
    let mut image = image(decoder.image_width, decoder.image_height)?;
    decoder.out_color_space = jpeg::ColorSpace::ExtBgra;
    if !decoder.start_decompress().map_err(|e| e.to_string())? { return Err("incomplete JPEG".into()); }
    let stride = image.width * 4;
    while decoder.output_scanline < decoder.output_height {
        let row = decoder.output_scanline as usize;
        if decoder.read_scanlines(&mut image.rgba[row * stride..(row + 1) * stride]).map_err(|e| e.to_string())? != 1 { return Err("incomplete JPEG".into()); }
    }
    if !decoder.finish_decompress().map_err(|e| e.to_string())? || decoder.corrupt_warnings != 0 { return Err("incomplete or corrupt JPEG".into()); }
    for pixel in image.rgba.chunks_exact_mut(4) { pixel.swap(0, 2); }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(image(4097, 1).is_err());
        assert!(image(4096, 1025).is_err());
        let bytes = png::encode(4097, 1, png::ColorType::Grayscale, png::BitDepth::Eight, &vec![0; 4097], png::Compression::Low).unwrap();
        assert!(decode(file(&bytes).path()).is_err());
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len((MAX_INPUT + 1) as u64).unwrap();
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
