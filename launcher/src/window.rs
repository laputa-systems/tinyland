use crate::canvas::Font;
use crate::control;
use crate::keyboard::{Keyboard, Press};
use crate::menu::Menu;
use crate::view::{self, HEIGHT, WIDTH};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::fs::File;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use wayland_client::backend::WaylandError;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

/// The app ID that the `launcher` setting of a desktop names.
pub const APP_ID: &str = "tinyland-launcher";
const BUFFERS: usize = 2;
const FRAME_BYTES: i32 = WIDTH * HEIGHT * 4;
const BTN_LEFT: u32 = 0x110;

struct Window {
    menu: Menu,
    font: Font,
    control: PathBuf,
    surface: wl_surface::WlSurface,
    memory: File,
    buffers: Vec<wl_buffer::WlBuffer>,
    free: [bool; BUFFERS],
    configured: bool,
    dirty: bool,
    keyboard: Keyboard,
    pointer: (f64, f64),
    done: bool,
    failure: Option<String>,
}

/// Shows the menu until a program is started or the window is closed.
pub fn run(menu: Menu, font: Font, control: PathBuf) -> Result<(), String> {
    let connection = Connection::connect_to_env().map_err(|error| format!("connect to the compositor: {error}"))?;
    let (globals, mut queue) = registry_queue_init::<Window>(&connection).map_err(|error| format!("list the compositor's globals: {error}"))?;
    let handle = queue.handle();
    let missing = |error: wayland_client::globals::BindError| format!("bind a global: {error}");
    let compositor: wl_compositor::WlCompositor = globals.bind(&handle, 4..=4, ()).map_err(missing)?;
    let shm: wl_shm::WlShm = globals.bind(&handle, 1..=1, ()).map_err(missing)?;
    let shell: xdg_wm_base::XdgWmBase = globals.bind(&handle, 1..=1, ()).map_err(missing)?;
    let seat: wl_seat::WlSeat = globals.bind(&handle, 4..=5, ()).map_err(missing)?;

    let memory = File::from(rustix::fs::memfd_create("tinyland-launcher", rustix::fs::MemfdFlags::CLOEXEC).map_err(|error| format!("memfd: {error}"))?);
    let bytes = FRAME_BYTES * BUFFERS as i32;
    memory.set_len(bytes as u64).map_err(|error| format!("memfd: {error}"))?;
    let pool = shm.create_pool(memory.as_fd(), bytes, &handle, ());
    let buffers = (0..BUFFERS).map(|index| pool.create_buffer(index as i32 * FRAME_BYTES, WIDTH, HEIGHT, WIDTH * 4, wl_shm::Format::Xrgb8888, &handle, index)).collect();

    let surface = compositor.create_surface(&handle, ());
    let xdg = shell.get_xdg_surface(&surface, &handle, ());
    let toplevel = xdg.get_toplevel(&handle, ());
    toplevel.set_app_id(APP_ID.into());
    toplevel.set_title("Launcher".into());
    toplevel.set_min_size(WIDTH, HEIGHT);
    toplevel.set_max_size(WIDTH, HEIGHT);
    surface.commit();
    seat.get_keyboard(&handle, ());
    seat.get_pointer(&handle, ());

    let mut window = Window {
        menu, font, control, surface, memory, buffers,
        free: [true; BUFFERS], configured: false, dirty: true, keyboard: Keyboard::default(), pointer: (-1.0, -1.0), done: false, failure: None,
    };
    while !window.done {
        window.turn(&connection, &mut queue)?;
    }
    window.failure.map_or(Ok(()), Err)
}

impl Window {
    fn turn(&mut self, connection: &Connection, queue: &mut EventQueue<Window>) -> Result<(), String> {
        let lost = |error: &dyn std::fmt::Display| format!("lost the compositor: {error}");
        queue.dispatch_pending(self).map_err(|error| lost(&error))?;
        if self.done {
            return Ok(());
        }
        self.draw()?;
        match connection.flush() {
            Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            result => result.map_err(|error| lost(&error))?,
        }
        let Some(guard) = queue.prepare_read() else { return Ok(()) };
        let wait = self.keyboard.next_repeat().map(|at| at.saturating_duration_since(Instant::now()));
        let descriptor = guard.connection_fd();
        let mut ready = [PollFd::new(&descriptor, PollFlags::IN)];
        match poll(&mut ready, wait.map(timespec).as_ref()) {
            Err(rustix::io::Errno::INTR) | Ok(0) => drop(guard),
            Err(error) => return Err(lost(&error)),
            Ok(_) => match guard.read() {
                Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                result => {
                    result.map_err(|error| lost(&error))?;
                }
            },
        }
        if let Some(press) = self.keyboard.repeated(Instant::now()) {
            self.act(press);
        }
        Ok(())
    }

    fn draw(&mut self) -> Result<(), String> {
        let Some(index) = self.free.iter().position(|free| *free).filter(|_| self.configured && self.dirty) else { return Ok(()) };
        let canvas = view::draw(&self.menu, &self.font);
        self.memory.write_all_at(&canvas.pixels, (index as i32 * FRAME_BYTES) as u64).map_err(|error| format!("write a frame: {error}"))?;
        self.surface.attach(Some(&self.buffers[index]), 0, 0);
        self.surface.damage_buffer(0, 0, WIDTH, HEIGHT);
        self.surface.commit();
        self.free[index] = false;
        self.dirty = false;
        Ok(())
    }

    fn act(&mut self, press: Press) {
        match press {
            Press::Character(character) => self.menu.insert(character),
            Press::Erase => self.menu.erase(),
            Press::Up => self.menu.step(false),
            Press::Down => self.menu.step(true),
            Press::Start => self.start(),
            Press::Close => self.done = true,
        }
        self.dirty = true;
    }

    fn start(&mut self) {
        let Some(entry) = self.menu.selected() else { return };
        match control::spawn(&self.control, &entry.command) {
            Ok(()) => self.done = true,
            Err(error) => {
                eprintln!("tinyland-launcher: start {:?}: {error}", entry.name);
                self.menu.notice = Some(format!("Could not start {}", entry.name));
            }
        }
    }

    fn point(&mut self) -> bool {
        let found = view::row_at(self.pointer.0, self.pointer.1).is_some_and(|row| self.menu.point(row));
        self.dirty |= found;
        found
    }
}

fn timespec(duration: Duration) -> Timespec {
    Timespec { tv_sec: duration.as_secs() as i64, tv_nsec: i64::from(duration.subsec_nanos()) }
}

delegate_noop!(Window: wl_compositor::WlCompositor);
delegate_noop!(Window: wl_shm_pool::WlShmPool);
delegate_noop!(Window: ignore wl_shm::WlShm);
delegate_noop!(Window: ignore wl_seat::WlSeat);
delegate_noop!(Window: ignore wl_surface::WlSurface);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Window {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<wl_buffer::WlBuffer, usize> for Window {
    fn event(window: &mut Self, _: &wl_buffer::WlBuffer, event: wl_buffer::Event, index: &usize, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = event {
            window.free[*index] = true;
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Window {
    fn event(_: &mut Self, shell: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Window {
    fn event(window: &mut Self, surface: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            window.configured = true;
            window.dirty = true;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Window {
    fn event(window: &mut Self, _: &xdg_toplevel::XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Close = event {
            window.done = true;
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Window {
    fn event(window: &mut Self, _: &wl_keyboard::WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_keyboard::Event::Keymap { format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1), fd, size } => {
                if let Err(error) = window.keyboard.set_keymap(&File::from(fd), size) {
                    window.failure = Some(error);
                    window.done = true;
                }
            }
            wl_keyboard::Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                window.keyboard.set_modifiers(mods_depressed | mods_latched | mods_locked, group);
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => window.keyboard.set_pace(rate, delay),
            wl_keyboard::Event::Leave { .. } => window.keyboard.release_all(),
            wl_keyboard::Event::Key { key, state: WEnum::Value(wl_keyboard::KeyState::Released), .. } => window.keyboard.release(key),
            wl_keyboard::Event::Key { key, state: WEnum::Value(wl_keyboard::KeyState::Pressed), .. } if !window.done => {
                if let Some(press) = window.keyboard.press(key, Instant::now()) {
                    window.act(press);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Window {
    fn event(window: &mut Self, _: &wl_pointer::WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_pointer::Event::Enter { surface_x, surface_y, .. } => window.pointer = (surface_x, surface_y),
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                window.pointer = (surface_x, surface_y);
                window.point();
            }
            wl_pointer::Event::Button { button: BTN_LEFT, state: WEnum::Value(wl_pointer::ButtonState::Released), .. } if !window.done => {
                if window.point() {
                    window.start();
                    window.dirty = true;
                }
            }
            _ => {}
        }
    }
}
