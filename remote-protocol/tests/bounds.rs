//! Damage messages stay within one frame, whatever their sender claims. Allocations are counted, so this file is a
//! test binary of its own.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use tinyland_remote::{read_compositor, write_compositor, write_damage, write_tiled_damage, CompositorMessage, Rect, Size, DAMAGE_TILE, MAX_DAMAGE_RECTS};

thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

struct Counting;

// SAFETY: every call goes to the system allocator unchanged. The counters are plain cells that need no destructor.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.get() + layout.size() as isize;
        LIVE.set(live);
        PEAK.set(PEAK.get().max(live));
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        LIVE.set(LIVE.get() - layout.size() as isize);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const PLAIN: u8 = 3;
const TILED: u8 = 4;
/// Room for the rectangle table and what is built from it.
const SMALL: usize = 16 * 1024;

fn side() -> Size { Size::new(1024, 1024).unwrap() }
fn whole(size: Size) -> Rect { Rect { x: 0, y: 0, width: size.width(), height: size.height() } }

/// What reading `wire` gives, and the most bytes it held at once beyond `wire` itself.
fn read(wire: &[u8], size: Size) -> (std::io::Result<Option<CompositorMessage>>, usize) {
    let before = LIVE.get();
    PEAK.set(before);
    let message = read_compositor(&mut &wire[..], Some(size));
    (message, (PEAK.get() - before) as usize)
}

/// A damage message as an untrusted sender may build it: nothing checks the rectangles or the body.
fn forge(tag: u8, rects: &[Rect], claimed: usize, body: &[u8]) -> Vec<u8> {
    let mut wire = b"TLR1".to_vec();
    wire.push(tag);
    wire.extend(((12 + rects.len() * 16 + claimed) as u32).to_le_bytes());
    wire.extend(1u64.to_le_bytes());
    wire.extend((rects.len() as u32).to_le_bytes());
    for r in rects { for v in [r.x, r.y, r.width, r.height] { wire.extend(v.to_le_bytes()); } }
    wire.extend(body);
    wire
}

fn solid_tiles(rects: &[Rect]) -> Vec<u8> {
    let tiles: u32 = rects.iter().map(|r| r.width.div_ceil(DAMAGE_TILE) * r.height.div_ceil(DAMAGE_TILE)).sum();
    [1, 9, 9, 9, 0].repeat(tiles as usize)
}

#[track_caller]
fn refused(wire: &[u8], size: Size) {
    let (message, peak) = read(wire, size);
    assert!(message.is_err(), "accepted, holding {peak} bytes for a message of {}", wire.len());
    assert!(peak < SMALL, "held {peak} bytes before refusing a message of {}", wire.len());
}

#[test]
fn rectangles_larger_than_the_output_together_are_refused_before_their_pixels_are_held() {
    let size = side();
    let repeated = vec![whole(size); MAX_DAMAGE_RECTS];
    let overlapping: Vec<Rect> = (0..MAX_DAMAGE_RECTS as u32).map(|n| Rect { x: n, y: n, width: 512, height: 512 }).collect();
    let one_pixel_more = vec![whole(size), Rect { x: 5, y: 5, width: 1, height: 1 }];
    for rects in [repeated, overlapping, one_pixel_more] {
        let body = solid_tiles(&rects);
        refused(&forge(TILED, &rects, body.len(), &body), size);
        let pixels: usize = rects.iter().map(|r| r.width as usize * r.height as usize * 4).sum();
        refused(&forge(PLAIN, &rects, pixels, &vec![0; pixels]), size);
        let framebuffer = vec![0; size.pixel_len()];
        assert!(write_damage(&mut Vec::new(), 1, size, &framebuffer, &rects).is_err());
        assert!(write_tiled_damage(&mut Vec::new(), 1, size, &framebuffer, &rects).is_err());
    }
}

#[test]
fn a_body_longer_than_its_rectangles_allow_is_refused_before_it_is_held() {
    let size = side();
    let pixel = Rect { x: 0, y: 0, width: 1, height: 1 };
    let body = vec![0; 4 * SMALL];
    for tag in [PLAIN, TILED] {
        for rects in [&[][..], &[pixel]] {
            refused(&forge(tag, rects, u32::MAX as usize - 28, &body), size);
            refused(&forge(tag, rects, body.len(), &body), size);
        }
        refused(&forge(tag, &[whole(size)], size.pixel_len() + 257, &body), size);
    }
}

#[test]
fn whole_outputs_are_read_within_two_frames_of_memory() {
    let size = side();
    let noise: Vec<u8> = (0..size.pixel_len() as u32).map(|n| (n.wrapping_mul(2654435761) >> 24) as u8).collect();
    let grid: Vec<Rect> = (0..64).map(|n| Rect { x: n % 8 * 128, y: n / 8 * 128, width: 128, height: 128 }).collect();
    let slivers: Vec<Rect> = (0..64).map(|n| Rect { x: n, y: 0, width: 1, height: 1024 }).collect();
    for rects in [vec![whole(size)], grid, slivers] {
        for framebuffer in [&noise, &vec![7; size.pixel_len()]] {
            let (mut plain, mut tiled) = (Vec::new(), Vec::new());
            write_damage(&mut plain, 2, size, framebuffer, &rects).unwrap();
            write_tiled_damage(&mut tiled, 2, size, framebuffer, &rects).unwrap();
            let (from_plain, plain_peak) = read(&plain, size);
            let (from_tiled, tiled_peak) = read(&tiled, size);
            let message = from_plain.unwrap().unwrap();
            assert_eq!(from_tiled.unwrap().unwrap(), message);
            let mut again = Vec::new();
            write_compositor(&mut again, &message, Some(size)).unwrap();
            assert!(again == plain);
            for peak in [plain_peak, tiled_peak] { assert!(peak < 2 * size.pixel_len() + SMALL, "held {peak} bytes"); }
        }
    }
}
