use crate::canvas::Font;
use crate::client::{self, Toplevel};
use crate::control;
use crate::keyboard::{Keyboard, Press};
use crate::menu::{Menu, ROWS};
use crate::view::{self, HEIGHT, ROW, WIDTH};
use std::fs::File;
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

struct Window {
    menu: Menu,
    font: Font,
    control: PathBuf,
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
    let (connection, globals, mut queue) = client::connect::<Window>()?;
    let handle = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&handle, 4..=5, ()).map_err(client::missing)?;
    let toplevel = Toplevel::new(&globals, &handle, APP_ID, "Launcher")?;
    toplevel.role.set_min_size(WIDTH, HEIGHT);
    toplevel.role.set_max_size(WIDTH, HEIGHT);
    toplevel.surface.commit();
    seat.get_keyboard(&handle, ());
    seat.get_pointer(&handle, ());

    let mut window = Window {
        menu, font, control, toplevel,
        configured: false, dirty: true, keyboard: Keyboard::default(), pointer: (-1.0, -1.0), stepped: false, scrolled: 0.0, done: false, failure: None,
    };
    while !window.done {
        window.turn(&connection, &mut queue)?;
    }
    window.failure.map_or(Ok(()), Err)
}

impl Window {
    fn turn(&mut self, connection: &Connection, queue: &mut EventQueue<Window>) -> Result<(), String> {
        client::dispatch(queue, self)?;
        if self.done {
            return Ok(());
        }
        if self.configured && self.dirty {
            self.dirty = !self.toplevel.show(&queue.handle(), (WIDTH, HEIGHT), || view::draw(&self.menu, &self.font))?;
        }
        let limit = self.keyboard.next_repeat().map(|at| at.saturating_duration_since(Instant::now()));
        client::wait(connection, queue, &[], limit)?;
        if let Some(press) = self.keyboard.repeated(Instant::now()) {
            self.act(press);
        }
        Ok(())
    }

    fn act(&mut self, press: Press) {
        match press {
            Press::Character(character) => self.menu.insert(character),
            Press::Erase => self.menu.erase(),
            Press::Up => self.menu.step(-1),
            Press::Down => self.menu.step(1),
            Press::PageUp => self.menu.step(-(ROWS as isize)),
            Press::PageDown => self.menu.step(ROWS as isize),
            Press::First => self.menu.step(-isize::MAX),
            Press::Last => self.menu.step(isize::MAX),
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

    /// Moves the list by rows. The entry that comes under the pointer is selected.
    fn scroll(&mut self, rows: f64) {
        self.scrolled += rows;
        let whole = self.scrolled.trunc();
        self.scrolled -= whole;
        self.menu.scroll(whole as isize);
        self.point();
        self.dirty = true;
    }

    fn point(&mut self) -> bool {
        let found = view::row_at(self.pointer.0, self.pointer.1).is_some_and(|row| self.menu.point(row));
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
