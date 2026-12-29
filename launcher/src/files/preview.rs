use super::image::{self, Image};
use crate::canvas::Canvas;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};

const THUMBNAILS: usize = 128;
const THUMB_WIDTH: usize = 144;
const THUMB_HEIGHT: usize = 88;

#[derive(PartialEq, Eq)]
struct Request {
    path: PathBuf,
    full: bool,
    generation: u64,
}

type Decoded = (Request, Result<Image, String>);

pub(super) struct Pictures {
    pub wake: UnixStream,
    requests: Option<SyncSender<Request>>,
    worker: Option<std::thread::JoinHandle<()>>,
    results: Receiver<Decoded>,
    pending: bool,
    generation: u64,
    thumbnails: VecDeque<Decoded>,
    full: Option<Decoded>,
}

impl Pictures {
    pub fn new() -> std::io::Result<Self> {
        let (wake, mut signal) = UnixStream::pair()?;
        let (requests, work) = mpsc::sync_channel::<Request>(1);
        let (send, results) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new().name("img".into()).spawn(move || {
            for request in work {
                let result = image::decode(&request.path).map(|image| {
                    if request.full { image } else { thumbnail(image) }
                });
                if send.send((request, result)).is_err() || signal.write_all(&[1]).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self {
            wake, requests: Some(requests), worker: Some(worker), results, pending: false, generation: 0,
            thumbnails: VecDeque::new(), full: None,
        })
    }

    pub fn clear(&mut self) {
        self.generation += 1;
        self.thumbnails.clear();
        self.full = None;
    }

    pub fn close(&mut self) {
        self.full = None;
    }

    pub fn receive(&mut self, current: Option<&Path>) -> Result<bool, String> {
        let mut byte = [0];
        self.wake.read_exact(&mut byte).map_err(|e| format!("image worker stopped: {e}"))?;
        self.pending = false;
        let result = self.results.try_recv().map_err(|e| e.to_string())?;
        let request = &result.0;
        if request.generation == self.generation {
            if request.full {
                if current == Some(&request.path) {
                    self.full = Some(result);
                }
            } else {
                if self.thumbnails.len() == THUMBNAILS {
                    self.thumbnails.pop_back();
                }
                self.thumbnails.push_front(result);
            }
        }
        Ok(true)
    }

    pub fn get(&mut self, path: &Path, full: bool) -> Option<&Result<Image, String>> {
        if full {
            if self.full.as_ref().is_some_and(|(req, _)| req.path == path) {
                return self.full.as_ref().map(|(_, image)| image);
            }
            self.full = None;
        } else if let Some(index) = self.thumbnails.iter().position(|(req, _)| req.path == path) {
            if index > 0 {
                let item = self.thumbnails.remove(index).expect("matched cache entry");
                self.thumbnails.push_front(item);
            }
            return self.thumbnails.front().map(|(_, image)| image);
        }
        if !self.pending {
            let request = Request { path: path.into(), full, generation: self.generation };
            self.pending = self.requests.as_ref()?.try_send(request).is_ok();
        }
        None
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn fit(image: &Image, width: usize, height: usize) -> (usize, usize) {
    let factor = (width as f64 / image.width as f64).min(height as f64 / image.height as f64);
    ((image.width as f64 * factor).round().max(1.0) as usize,
     (image.height as f64 * factor).round().max(1.0) as usize)
}

fn thumbnail(image: Image) -> Image {
    if image.width <= THUMB_WIDTH && image.height <= THUMB_HEIGHT {
        return image;
    }
    let (width, height) = fit(&image, THUMB_WIDTH, THUMB_HEIGHT);
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let at = ((y * image.height / height) * image.width + x * image.width / width) * 4;
            rgba.extend_from_slice(&image.rgba[at..at + 4]);
        }
    }
    Image { width, height, rgba }
}

#[derive(Default)]
pub(super) struct Transform {
    pub zoom: i32,
    pub rotation: usize,
    pub offset: (i32, i32),
}

pub(super) fn paint(canvas: &mut Canvas, image: &Image, area: (i32, i32, i32, i32), transform: &Transform) {
    let (left, top, w, h) = area;
    if w <= 0 || h <= 0 { return; }
    let rotation = transform.rotation % 4;
    let (iw, ih) = if rotation % 2 == 0 { (image.width, image.height) } else { (image.height, image.width) };
    let scale = (w as f64 / iw as f64).min(h as f64 / ih as f64) * 2f64.powi(transform.zoom);
    let width = ((iw as f64 * scale).round() as i32).max(1);
    let height = ((ih as f64 * scale).round() as i32).max(1);
    let start_x = left + (w - width) / 2 + transform.offset.0;
    let start_y = top + (h - height) / 2 + transform.offset.1;
    for y in top.max(start_y).max(0)..(top + h).min(start_y + height).min(canvas.height) {
        let v = (y - start_y) as usize * ih / height as usize;
        for x in left.max(start_x).max(0)..(left + w).min(start_x + width).min(canvas.width) {
            let u = (x - start_x) as usize * iw / width as usize;
            let (sx, sy) = match rotation {
                0 => (u, v),
                1 => (v, image.height - 1 - u),
                2 => (image.width - 1 - u, image.height - 1 - v),
                _ => (image.width - 1 - v, u),
            };
            let source = (sy * image.width + sx) * 4;
            let dest = ((y * canvas.width + x) * 4) as usize;
            let alpha = u16::from(image.rgba[source + 3]);
            for i in 0..3 {
                let pixel = &mut canvas.pixels[dest + i];
                let sample = u16::from(image.rgba[source + 2 - i]);
                *pixel = ((sample * alpha + u16::from(*pixel) * (255 - alpha) + 127) / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_a_directory_discards_an_in_flight_decode() {
        let mut pictures = Pictures::new().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("corrupt.jpg");
        std::fs::write(&path, b"not an image").unwrap();
        assert!(pictures.get(&path, false).is_none());
        pictures.clear();
        pictures.receive(None).unwrap();
        assert!(pictures.thumbnails.is_empty());
        assert!(pictures.get(&path, true).is_none());
        pictures.receive(None).unwrap();
        assert!(pictures.full.is_none());
    }

    #[test]
    fn rotate_and_composite_rgba_into_wayland_xrgb() {
        let input = Image { width: 2, height: 1, rgba: vec![200, 20, 0, 255, 0, 0, 220, 128] };
        let mut canvas = Canvas::new(1, 2);
        paint(&mut canvas, &input, (0, 0, 1, 2), &Transform { rotation: 1, ..Default::default() });
        assert_eq!(canvas.pixels, [0, 20, 200, 0, 110, 0, 0, 0]);
    }

    #[test]
    fn retain_only_bounded_thumbnails_even_for_extreme_aspect_ratios() {
        let input = Image { width: 1, height: 8000, rgba: vec![0; 32000] };
        let image = thumbnail(input);
        assert_eq!((image.width, image.height, image.rgba.len()), (1, 88, 352));
    }
}
