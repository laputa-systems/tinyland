//! The part of the dma-buf proof that runs inside its disposable guest. See `harness/dmabuf-proof.sh`.
//!
//! The kernel's `vgem` driver exports real dma-bufs and attaches fences to them that signal on request,
//! or on their own after 10 seconds. Each step gives a remote session a buffer whose fence is pending.

mod wire;

use drm::buffer::{Buffer, DrmFourcc};
use drm::control::Device as _;
use rustix::ioctl::{ioctl, Setter, Updater};
use std::error::Error;
use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tinyland_remote::{read_compositor, write_host, CompositorMessage, HostMessage, Size};
use wire::{text, Wire};

type Outcome<T> = Result<T, Box<dyn Error>>;

const SIDE: u32 = 16;
/// Far below the 10 seconds after which vgem signals a fence itself, and far above a round trip in an emulated guest.
const PROMPT: Duration = Duration::from_secs(3);

/// How long a fence that comes just after a request stays pending unless the other client is served.
const LATE: Duration = Duration::from_secs(1);

struct Vgem(File);

impl AsFd for Vgem {
    fn as_fd(&self) -> BorrowedFd<'_> { self.0.as_fd() }
}
impl drm::Device for Vgem {}
impl drm::control::Device for Vgem {}

/// `struct drm_vgem_fence_attach` from Linux's <drm/vgem_drm.h>.
#[repr(C)]
struct FenceAttach { handle: u32, flags: u32, out_fence: u32, pad: u32 }
/// `struct drm_vgem_fence_signal`.
#[repr(C)]
struct FenceSignal { fence: u32, flags: u32 }
const FENCE_ATTACH: u32 = 0xc010_6441;
const FENCE_SIGNAL: u32 = 0x4008_6442;
const FENCE_WRITE: u32 = 1;

struct Pixels { file: OwnedFd, handle: u32, stride: u32 }

struct Fence { id: u32, attached: Instant }

impl Vgem {
    fn pixels(&self, colour: [u8; 4]) -> Outcome<Pixels> {
        let mut buffer = self.create_dumb_buffer((SIDE, SIDE), DrmFourcc::Xrgb8888, 32)?;
        self.map_dumb_buffer(&mut buffer)?.chunks_exact_mut(4).for_each(|pixel| pixel.copy_from_slice(&colour));
        let file = self.buffer_to_prime_fd(buffer.handle(), rustix::fs::OFlags::CLOEXEC.bits())?;
        Ok(Pixels { file, handle: buffer.handle().into(), stride: buffer.pitch() })
    }

    fn attach(&self, pixels: &Pixels) -> Outcome<Fence> {
        let mut attach = FenceAttach { handle: pixels.handle, flags: FENCE_WRITE, out_fence: 0, pad: 0 };
        // SAFETY: `FenceAttach` is the structure this request reads and writes.
        unsafe { ioctl(&self.0, Updater::<FENCE_ATTACH, _>::new(&mut attach))? };
        Ok(Fence { id: attach.out_fence, attached: Instant::now() })
    }

    fn signal(&self, fence: Fence) -> Outcome<()> {
        // SAFETY: `FenceSignal` is the structure this request reads.
        unsafe { ioctl(&self.0, Setter::<FENCE_SIGNAL, _>::new(FenceSignal { fence: fence.id, flags: 0 })) }
            .map_err(|error| format!("the fence was gone after {:?}: {error}", fence.attached.elapsed()))?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Create { Created, Immediate }

struct Client { wire: Wire, dmabuf: u32, surface: u32, xdg: u32, events: Vec<(u32, u32, Vec<u32>)> }

impl Client {
    fn connect(socket: &Path) -> Outcome<Self> {
        let mut wire = Wire::connect(socket)?;
        wire.socket.set_read_timeout(Some(Duration::from_secs(30)))?;
        let registry = wire.id();
        wire.send(1, 1, &[registry])?;
        let mut client = Client { wire, dmabuf: 0, surface: 0, xdg: 0, events: Vec::new() };
        client.round_trip()?;
        let globals: Vec<Vec<u32>> = std::mem::take(&mut client.events).into_iter().filter(|(id, ..)| *id == registry).map(|(_, _, global)| global).collect();
        let mut bind = |interface: &str, version: u32| -> Outcome<u32> {
            let wanted = text(interface);
            let global = globals.iter().find(|global| global[1..].starts_with(&wanted)).ok_or_else(|| format!("no {interface}"))?;
            let id = client.wire.id();
            client.wire.send(registry, 0, &[&[global[0]], &wanted[..], &[version, id]].concat())?;
            Ok(id)
        };
        let (compositor, base) = (bind("wl_compositor", 4)?, bind("xdg_wm_base", 1)?);
        client.dmabuf = bind("zwp_linux_dmabuf_v1", 3)?;
        let toplevel;
        (client.surface, client.xdg, toplevel) = (client.wire.id(), client.wire.id(), client.wire.id());
        client.wire.send(compositor, 0, &[client.surface])?;
        client.wire.send(base, 2, &[client.xdg, client.surface])?;
        client.wire.send(client.xdg, 1, &[toplevel])?;
        client.wire.send(client.surface, 6, &[])?;
        let configure = client.event(client.xdg, 0)?;
        client.wire.send(client.xdg, 4, &configure)?;
        client.round_trip()?;
        Ok(client)
    }

    /// The arguments of the next `opcode` event of `object`, now or later.
    fn event(&mut self, object: u32, opcode: u32) -> Outcome<Vec<u32>> {
        loop {
            if let Some(at) = self.events.iter().position(|(id, code, _)| (*id, *code) == (object, opcode)) {
                return Ok(self.events.remove(at).2);
            }
            let event = self.wire.receive()?;
            if (event.0, event.1) == (1, 0) { return Err(format!("protocol error {:?}", event.2).into()); }
            self.events.push(event);
        }
    }

    fn round_trip(&mut self) -> Outcome<Duration> {
        let start = Instant::now();
        let callback = self.wire.id();
        self.wire.send(1, 0, &[callback])?;
        self.event(callback, 0)?;
        Ok(start.elapsed())
    }

    fn request_buffer(&mut self, how: Create, file: &impl AsFd, stride: u32) -> Outcome<(u32, u32)> {
        let params = self.wire.id();
        self.wire.send(self.dmabuf, 1, &[params])?;
        self.wire.send_file(params, 1, &[0, 0, stride, 0, 0], file)?;
        let layout = [SIDE, SIDE, DrmFourcc::Xrgb8888 as u32, 0];
        let mut buffer = 0;
        match how {
            Create::Created => self.wire.send(params, 2, &layout)?,
            Create::Immediate => {
                buffer = self.wire.id();
                self.wire.send(params, 3, &[&[buffer], &layout[..]].concat())?;
            }
        }
        Ok((params, buffer))
    }

    fn commit(&mut self, buffer: u32) -> Outcome<()> {
        self.wire.send(self.surface, 1, &[buffer, 0, 0])?;
        self.wire.send(self.surface, 9, &[0, 0, SIDE, SIDE])?;
        self.wire.send(self.surface, 6, &[])
    }
}

struct Proof { vgem: Vgem, socket: PathBuf, screen: Arc<Mutex<Vec<u8>>> }

fn prompt(what: &str, took: Duration) -> Outcome<()> {
    if took < PROMPT { Ok(()) } else { Err(format!("{what} took {took:?} while the fence was pending").into()) }
}

impl Proof {
    fn shows(&self, colour: [u8; 4]) -> bool {
        self.screen.lock().unwrap().chunks_exact(4).all(|pixel| pixel[..3] == colour[..3])
    }

    fn wait_for(&self, colour: [u8; 4]) -> Outcome<()> {
        let start = Instant::now();
        while !self.shows(colour) {
            if start.elapsed() > PROMPT { return Err("the pixels never reached the screen".into()); }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    /// Creates and commits a buffer with a pending fence, serves another client, and shows the pixels once it signals.
    fn pending(&self, how: Create, colour: [u8; 4]) -> Outcome<String> {
        let (mut producer, mut other) = (Client::connect(&self.socket)?, Client::connect(&self.socket)?);
        let pixels = self.vgem.pixels(colour)?;
        let fence = self.vgem.attach(&pixels)?;
        let (params, mut buffer) = producer.request_buffer(how, &pixels.file, pixels.stride)?;
        let created = other.round_trip()?;
        prompt("another client's request after the buffer's", created)?;
        if let Create::Created = how { buffer = producer.event(params, 0)?[0]; }
        producer.commit(buffer)?;
        producer.round_trip()?;
        let committed = other.round_trip()?;
        prompt("another client's request after the commit", committed)?;
        if producer.events.iter().any(|(id, ..)| *id == buffer) { return Err("the buffer was released before its fence signaled".into()); }
        if self.shows(colour) { return Err("the pixels were shown before their fence signaled".into()); }
        self.vgem.signal(fence)?;
        producer.event(buffer, 0)?;
        self.wait_for(colour)?;
        Ok(format!("other client served in {} ms and {} ms", created.as_millis(), committed.as_millis()))
    }

    /// Attaches a fence just after each request that makes the compositor read a buffer without one. Some come between
    /// its last look at the fences and the read.
    fn late(&self, commits: bool) -> Outcome<String> {
        const REQUESTS: usize = 2000;
        let (mut producer, mut other) = (Client::connect(&self.socket)?, Client::connect(&self.socket)?);
        let colours = [[0x70, 0x80, 0x90, 0], [0xa0, 0xb0, 0xc0, 0]];
        let mut buffers = Vec::new();
        for colour in colours {
            let pixels = self.vgem.pixels(colour)?;
            let (_, buffer) = producer.request_buffer(Create::Immediate, &pixels.file, pixels.stride)?;
            buffers.push((buffer, pixels));
        }
        producer.round_trip()?;
        let mut slowest = Duration::ZERO;
        for number in 0..REQUESTS {
            let (buffer, pixels) = &buffers[number % 2];
            let mut params = None;
            if commits {
                producer.commit(*buffer)?;
            } else {
                params = Some(producer.request_buffer(Create::Created, &pixels.file, pixels.stride)?.0);
            }
            let sent = Instant::now();
            while sent.elapsed() < Duration::from_micros(number as u64 % 40 * 25) {}
            let fence = self.vgem.attach(pixels)?;
            let (served, waits) = std::sync::mpsc::channel::<()>();
            let took = std::thread::scope(|scope| -> Outcome<Duration> {
                let signal = scope.spawn(move || {
                    let _ = waits.recv_timeout(LATE);
                    self.vgem.signal(fence).map_err(|error| error.to_string())
                });
                let took = other.round_trip()?;
                drop(served);
                signal.join().unwrap()?;
                Ok(took)
            })?;
            if took >= LATE / 2 { return Err(format!("another client waited {took:?} for the fence of request {number}").into()); }
            slowest = slowest.max(took);
            producer.round_trip()?;
            if let Some(params) = params {
                let created = producer.event(params, 0)?[0];
                for object in [created, params] { producer.wire.send(object, 0, &[])?; }
            }
        }
        if commits { self.wait_for(colours[(REQUESTS - 1) % 2])?; }
        Ok(format!("other client served in {} ms at most, {REQUESTS} times", slowest.as_millis()))
    }

    fn disconnect(&self) -> Outcome<String> {
        let (mut producer, mut other) = (Client::connect(&self.socket)?, Client::connect(&self.socket)?);
        let pixels = self.vgem.pixels([1, 2, 3, 0])?;
        let fence = self.vgem.attach(&pixels)?;
        let (_, buffer) = producer.request_buffer(Create::Immediate, &pixels.file, pixels.stride)?;
        producer.commit(buffer)?;
        drop(producer);
        let left = other.round_trip()?;
        prompt("another client's request after the disconnect", left)?;
        self.vgem.signal(fence)?;
        other.round_trip()?;
        Ok(format!("other client served in {} ms", left.as_millis()))
    }

    fn impostors(&self) -> Outcome<String> {
        let mut client = Client::connect(&self.socket)?;
        let memfd = File::from(rustix::fs::memfd_create(c"impostor", rustix::fs::MemfdFlags::CLOEXEC)?);
        memfd.set_len(u64::from(SIDE * SIDE * 4))?;
        let path = self.socket.with_file_name("impostor");
        std::fs::write(&path, [0; (SIDE * SIDE * 4) as usize])?;
        for file in [&memfd, &File::open(&path)?] {
            let (params, _) = client.request_buffer(Create::Created, file, SIDE * 4)?;
            client.event(params, 1)?;
        }
        client.round_trip()?;
        Ok("a memfd and an ordinary file refused".into())
    }
}

fn main() -> Outcome<()> {
    let binary = std::env::args_os().nth(1).ok_or("usage: dmabuf_proof TINYLAND")?;
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("no XDG_RUNTIME_DIR")?);
    let vgem = Vgem(File::options().read(true).write(true).open("/dev/dri/card0")?);
    let side = SIDE.to_string();
    let mut compositor = Command::new(binary)
        .args(["--remote", "--width", &side, "--height", &side, "--socket", "wayland-proof", "--", "sleep", "600"])
        .stdin(Stdio::piped()).stdout(Stdio::piped())
        .spawn()?;
    let size = Size::new(SIDE, SIDE).ok_or("bad size")?;
    let (mut host, mut output) = (compositor.stdin.take().ok_or("no stdin")?, compositor.stdout.take().ok_or("no stdout")?);
    read_compositor(&mut output, None)?.ok_or("the session ended")?;
    let screen = Arc::new(Mutex::new(vec![0; size.pixel_len()]));
    let shown = Arc::clone(&screen);
    std::thread::spawn(move || {
        while let Ok(Some(message)) = read_compositor(&mut output, Some(size)) {
            let serial = match message {
                CompositorMessage::Frame { serial, pixels } => { *shown.lock().unwrap() = pixels; serial }
                CompositorMessage::Damage { serial, rects } => {
                    let mut screen = shown.lock().unwrap();
                    for (rect, pixels) in rects {
                        let row = rect.width as usize * 4;
                        for (y, line) in pixels.chunks_exact(row).enumerate() {
                            let at = ((rect.y as usize + y) * SIDE as usize + rect.x as usize) * 4;
                            screen[at..at + row].copy_from_slice(line);
                        }
                    }
                    serial
                }
                _ => continue,
            };
            if write_host(&mut host, &HostMessage::Presented { serial }).is_err() { return; }
        }
    });
    let proof = Proof { vgem, socket: runtime.join("wayland-proof"), screen };
    let steps = [
        ("create", proof.pending(Create::Created, [0x10, 0x20, 0x30, 0])),
        ("create_immed", proof.pending(Create::Immediate, [0x40, 0x50, 0x60, 0])),
        ("disconnect", proof.disconnect()),
        ("late_commit", proof.late(true)),
        ("late_create", proof.late(false)),
        ("impostors", proof.impostors()),
    ];
    let mut failed = compositor.try_wait()?.is_some();
    for (name, outcome) in steps {
        match outcome {
            Ok(detail) => println!("DMABUF_PROOF ok {name}: {detail}"),
            Err(error) => { failed = true; println!("DMABUF_PROOF WRONG {name}: {error}"); }
        }
    }
    let _ = compositor.kill();
    compositor.wait()?;
    println!("DMABUF_PROOF_{}", if failed { "FAILED" } else { "OK" });
    Ok(())
}
