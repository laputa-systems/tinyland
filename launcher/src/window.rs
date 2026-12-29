use crate::canvas::Font;
use crate::client::{self, Toplevel};
use crate::control;
use crate::files::Browser;
use crate::keyboard::{Keyboard, Press};
use crate::menu::{Menu, ROWS};
use crate::shutdown::Shutdown;
use crate::view::{self, HEIGHT, ROW, WIDTH};
use std::fs::File;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::time::Instant;
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_seat};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel};

/// The app ID that the `launcher` setting of a desktop names.
pub const APP_ID: &str = "tinyland-launcher";
const BTN_LEFT: u32 = 0x110;
/// How many rows a step of a wheel moves the list.
const WHEEL_ROWS: i32 = 3;

enum Content {
    Launcher { menu: Menu, control: PathBuf },
    Files(Box<Browser>),
}

struct Window {
    content: Content,
    font: Font,
    size: (i32, i32),
    toplevel: Toplevel,
    configured: bool,
    dirty: bool,
    keyboard: Keyboard,
    pointer: (f64, f64),
    /// Whether a wheel's steps have come, which the distance that follows them repeats.
    stepped: bool,
    /// The part of a row that a touchpad has moved the list by.
    scrolled: f64,
    done: bool,
    failure: Option<String>,
}

/// Shows the menu until a program is started or the window is closed.
pub fn run(menu: Menu, font: Font, control: PathBuf) -> Result<(), String> {
    show(Content::Launcher { menu, control }, font, APP_ID, "Launcher", None)
}

pub(crate) fn files(browser: Browser, font: Font, name: &str) -> Result<(), String> {
    let shutdown = Shutdown::new().map_err(|e| e.to_string())?;
    let result = show(Content::Files(Box::new(browser)), font, name, name, Some(&shutdown));
    let signal = shutdown.signal();
    drop(shutdown);
    if let Some(signal) = signal {
        signal_hook::low_level::emulate_default_handler(signal).map_err(|e| e.to_string())?;
        std::process::exit(128 + signal);
    }
    result
}

fn show(content: Content, font: Font, id: &str, title: &str, shutdown: Option<&Shutdown>) -> Result<(), String> {
    let (connection, globals, mut queue) = client::connect::<Window>()?;
    let handle = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&handle, 4..=5, ()).map_err(client::missing)?;
    let toplevel = Toplevel::new(&globals, &handle, id, title)?;
    let size = match content {
        Content::Launcher { .. } => {
            toplevel.role.set_min_size(WIDTH, HEIGHT);
            toplevel.role.set_max_size(WIDTH, HEIGHT);
            (WIDTH, HEIGHT)
        }
        Content::Files(_) => (800, 560),
    };
    toplevel.surface.commit();
    seat.get_keyboard(&handle, ());
    seat.get_pointer(&handle, ());

    let mut window = Window {
        content, size, font, toplevel,
        configured: false, dirty: true, keyboard: Keyboard::default(), pointer: (-1.0, -1.0), stepped: false, scrolled: 0.0, done: false, failure: None,
    };
    while !window.done && shutdown.and_then(Shutdown::signal).is_none() {
        window.turn(&connection, &mut queue, shutdown)?;
    }
    window.failure.map_or(Ok(()), Err)
}

impl Window {
    fn turn(&mut self, connection: &Connection, queue: &mut EventQueue<Window>, shutdown: Option<&Shutdown>) -> Result<(), String> {
        client::dispatch(queue, self)?;
        if self.done {
            return Ok(());
        }
        if self.configured && self.dirty {
            self.dirty = !self.toplevel.show(&queue.handle(), self.size, || match &mut self.content {
                Content::Launcher { menu, .. } => view::draw(menu, &self.font),
                Content::Files(browser) => browser.draw(&self.font, self.size),
            })?;
        }
        let limit = self.keyboard.next_repeat().map(|at| at.saturating_duration_since(Instant::now()));
        match &mut self.content {
            Content::Launcher { .. } => { client::wait(connection, queue, &[], limit)?; }
            Content::Files(browser) => {
                let stop = shutdown.expect("file client owns signal handling").poll_fd();
                let ready = client::wait_for(connection, queue, &browser.sources(stop.as_fd()), limit)?;
                if ready[1] { return Ok(()); }
                if ready[2..].iter().any(|&changed| changed) {
                    browser.refresh();
                    self.dirty = true;
                }
                if ready[0] {
                    self.dirty |= browser.receive()?;
                }
            }
        }
        if let Some(press) = self.keyboard.repeated(Instant::now()) {
            self.act(press);
        }
        Ok(())
    }

    fn act(&mut self, press: Press) {
        self.dirty = true;
        let menu = match &mut self.content {
            Content::Launcher { menu, .. } => menu,
            Content::Files(browser) => {
                if matches!(press, Press::Character(_)) {
                    self.keyboard.release_all();
                }
                match browser.press(press) {
                    Ok(done) => self.done = done,
                    Err(error) => {
                        self.failure = Some(error);
                        self.done = true;
                    }
                }
                return;
            }
        };
        match press {
            Press::Character(character) => menu.insert(character),
            Press::Erase => menu.erase(),
            Press::Up => menu.step(-1),
            Press::Down => menu.step(1),
            Press::PageUp => menu.step(-(ROWS as isize)),
            Press::PageDown => menu.step(ROWS as isize),
            Press::First => menu.step(-isize::MAX),
            Press::Last => menu.step(isize::MAX),
            Press::Tab | Press::Left | Press::Right => {}
            Press::Start => self.start(),
            Press::Close => self.done = true,
        }
    }

    fn start(&mut self) {
        let Content::Launcher { menu, control } = &mut self.content else { return };
        let Some(entry) = menu.selected() else { return };
        match control::spawn(control, &entry.command) {
            Ok(()) => self.done = true,
            Err(error) => {
                eprintln!("tinyland-launcher: start {:?}: {error}", entry.name);
                menu.notice = Some(format!("Could not start {}", entry.name));
            }
        }
    }

    /// Moves the list by rows. The entry that comes under the pointer is selected.
    fn scroll(&mut self, rows: f64) {
        self.scrolled += rows;
        let whole = self.scrolled.trunc();
        self.scrolled -= whole;
        match &mut self.content {
            Content::Launcher { menu, .. } => {
                menu.scroll(whole as isize);
                self.point();
            }
            Content::Files(browser) => browser.scroll(whole as isize),
        }
        self.dirty = true;
    }

    fn point(&mut self) -> bool {
        let Content::Launcher { menu, .. } = &mut self.content else { return false };
        let found = view::row_at(self.pointer.0, self.pointer.1).is_some_and(|row| menu.point(row));
        self.dirty |= found;
        found
    }
}

client::delegate_common!(Window);
delegate_noop!(Window: ignore wl_seat::WlSeat);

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
        match event {
            xdg_toplevel::Event::Close => window.done = true,
            xdg_toplevel::Event::Configure { width, height, .. } if matches!(window.content, Content::Files(_)) => {
                if width > 0 { window.size.0 = width.min(4096); }
                if height > 0 { window.size.1 = height.min(4096); }
            }
            _ => {}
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
                if let Content::Files(browser) = &mut window.content {
                    if browser.click(window.pointer, Instant::now()) {
                        window.act(Press::Start);
                    }
                    window.dirty = true;
                } else if window.point() {
                    window.start();
                    window.dirty = true;
                }
            }
            wl_pointer::Event::AxisDiscrete { axis: WEnum::Value(wl_pointer::Axis::VerticalScroll), discrete } => {
                window.stepped = true;
                window.scroll(f64::from(discrete.saturating_mul(WHEEL_ROWS)));
            }
            wl_pointer::Event::Axis { axis: WEnum::Value(wl_pointer::Axis::VerticalScroll), value, .. } if !window.stepped => {
                window.scroll(value / f64::from(ROW));
            }
            wl_pointer::Event::AxisStop { .. } => window.scrolled = 0.0,
            wl_pointer::Event::Frame => window.stepped = false,
            _ => {}
        }
    }
}
