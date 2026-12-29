//! The strip along one side of the output that says what the desktop and the machine do.
mod status;
mod zone;

use crate::canvas::{Canvas, Font};
use crate::client::{self, Toplevel};
use crate::control::Subscription;
use crate::json::Value;
use crate::view::{ACCENT, BACKGROUND, DIM, SELECTED, TEXT};
use status::{Clock, NetworkChanges, Volume};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use wayland_client::protocol::wl_callback;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel};

/// The app ID that the `bar` setting of a desktop names.
pub const APP_ID: &str = "tinyland-bar";
const MAX_TITLE_CHARACTERS: usize = 256;

/// What the bar says about the desktop.
#[derive(Clone, Debug, Default, PartialEq)]
struct Desktop {
    /// The workspaces that are visible or have windows, and whether each is the visible one.
    workspaces: Vec<(u32, bool)>,
    title: String,
    /// Takes the place of the title for a while.
    notification: Option<String>,
}

fn printable(title: &str) -> String {
    title.chars().take(MAX_TITLE_CHARACTERS).map(|character| if character.is_control() { ' ' } else { character }).collect()
}

impl Desktop {
    fn read(state: &Value) -> Option<Self> {
        let number = |value: &Value, name: &str| match value.get(name) {
            Some(Value::Number(number)) => Some(*number as u32),
            _ => None,
        };
        let visible = number(state, "workspace")?;
        let mut workspaces = Vec::new();
        for workspace in state.get("workspaces")?.as_array()? {
            let here = number(workspace, "number")?;
            let selected = visible == 0 || here == visible;
            if selected || !workspace.get("windows")?.as_array()?.is_empty() {
                workspaces.push((here, selected));
            }
        }
        let focused = state.get("windows")?.as_array()?.iter().find(|window| window.get("focused") == Some(&Value::Bool(true)));
        let title = focused.and_then(|window| window.get("title")?.as_str()).map(printable).unwrap_or_default();
        let notification = state.get("notification").and_then(Value::as_str).map(printable);
        Some(Desktop { workspaces, title, notification })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Content {
    desktop: Desktop,
    volume: Option<String>,
    network: String,
    battery: Option<String>,
    time: String,
}

fn draw(content: &Content, font: &Font, (width, height): (i32, i32)) -> Canvas {
    let mut canvas = Canvas::new(width, height);
    canvas.fill((0, 0, width, height), BACKGROUND);
    let (size, middle, space) = (height as f32 * 0.55, height / 2, height / 2);
    let mut right = width - space;
    for text in [Some(&content.time), content.battery.as_ref(), Some(&content.network), content.volume.as_ref()].into_iter().flatten() {
        let left = right - Canvas::width_of(font, size, text);
        if left < space {
            break;
        }
        canvas.text(font, size, (left, middle, right), text, TEXT);
        right = left - 2 * space;
    }
    let mut left = 0;
    for (number, visible) in &content.desktop.workspaces {
        let text = number.to_string();
        let end = left + Canvas::width_of(font, size, &text) + 2 * space;
        if end > right {
            return canvas;
        }
        if *visible {
            canvas.fill((left, 0, end - left, height), SELECTED);
        }
        canvas.text(font, size, (left + space, middle, end), &text, if *visible { TEXT } else { DIM });
        left = end;
    }
    let place = (left + space, middle, right);
    if let Some(notification) = &content.desktop.notification {
        let end = right.min(place.0 + Canvas::width_of(font, size, notification) + space);
        canvas.fill((left, 0, end - left, height), ACCENT);
        canvas.text(font, size, place, notification, BACKGROUND);
    } else {
        canvas.text(font, size, place, &content.desktop.title, TEXT);
    }
    canvas
}

struct Bar {
    toplevel: Toplevel,
    size: (i32, i32),
    configured: bool,
    /// A shown frame has not reached the output. While the bar is hidden this stays so, and nothing is drawn.
    waiting: bool,
    closed: bool,
}

/// Shows the bar until the session ends or asks it to close.
pub fn run(font: &Font, control: &Path, volume: Option<PathBuf>) -> Result<(), String> {
    let mut desk = Subscription::new(control)?;
    let (connection, globals, mut queue) = client::connect::<Bar>()?;
    let handle = queue.handle();
    let toplevel = Toplevel::new(&globals, &handle, APP_ID, "Bar")?;
    toplevel.surface.commit();
    let mut bar = Bar { toplevel, size: (0, 0), configured: false, waiting: false, closed: false };

    let (clock, changes, mut volume) = (Clock::new()?, NetworkChanges::new()?, Volume::new(volume));
    let root = Path::new("/");
    volume.open();
    let mut content = Content { desktop: Desktop::default(), volume: volume.read(), network: status::network(root), battery: status::battery(root), time: clock.next(root)? };
    let mut shown = None;
    loop {
        client::dispatch(&mut queue, &mut bar)?;
        if bar.closed {
            return Ok(());
        }
        let wanted = (content.clone(), bar.size);
        if bar.configured && !bar.waiting && shown.as_ref() != Some(&wanted) {
            bar.toplevel.surface.frame(&handle, ());
            bar.waiting = bar.toplevel.show(&handle, bar.size, || draw(&content, font, bar.size))?;
            shown = bar.waiting.then_some(wanted);
        }
        let sources = [desk.as_fd(), clock.as_fd(), changes.as_fd()];
        let ready = client::wait(&connection, &queue, &sources.into_iter().chain(volume.changes()).collect::<Vec<_>>(), None)?;
        if ready[0] {
            if let Some(state) = desk.latest()? {
                content.desktop = Desktop::read(&state).ok_or("Tinyland sent an unknown state")?;
            }
        }
        if ready[1] {
            content.time = clock.next(root)?;
            content.battery = status::battery(root);
            volume.open();
        }
        if ready[2] {
            changes.take();
            content.network = status::network(root);
        }
        if ready.get(3) == Some(&true) {
            volume.take_changes();
        }
        if ready[1] || ready.get(3) == Some(&true) {
            content.volume = volume.read();
        }
    }
}

client::delegate_common!(Bar);

impl Dispatch<wl_callback::WlCallback, ()> for Bar {
    fn event(bar: &mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        bar.waiting = false;
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Bar {
    fn event(bar: &mut Self, surface: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            bar.configured = bar.size.0 > 0 && bar.size.1 > 0;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Bar {
    fn event(bar: &mut Self, _: &xdg_toplevel::XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => bar.size = (width, height),
            xdg_toplevel::Event::Close => bar.closed = true,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    const SIZE: (i32, i32) = (640, 24);

    fn content(title: &str) -> Content {
        let desktop = Desktop { workspaces: vec![(1, false), (3, true)], title: title.into(), notification: None };
        Content { desktop, volume: Some("Volume 45%".into()), network: "Wired".into(), battery: None, time: "15:44".into() }
    }

    fn drawn(content: &Content) -> Vec<u8> {
        draw(content, &crate::canvas::tests::font(), SIZE).pixels
    }

    /// The columns in which two bars differ, from the first to the last.
    fn differs(one: &Content, other: &Content) -> Option<(i32, i32)> {
        let (one, other) = (drawn(one), drawn(other));
        let columns = (0..one.len()).filter(|at| one[*at] != other[*at]).map(|at| at as i32 / 4 % SIZE.0);
        columns.fold(None, |span, column| Some(span.map_or((column, column), |(from, to): (i32, i32)| (from.min(column), to.max(column)))))
    }

    #[test]
    fn the_state_gives_the_workspaces_in_use_and_the_focused_title() {
        let state = |focused: bool| json::parse(&format!(
            "{{\"workspace\":3,\"workspaces\":[{{\"number\":1,\"windows\":[7]}},{{\"number\":2,\"windows\":[]}},{{\"number\":3,\"windows\":[]}}],\"windows\":[{{\"title\":\"a\\nb\\u001b\",\"focused\":{focused}}}]}}"
        )).unwrap();
        let workspaces = vec![(1, false), (3, true)];
        assert_eq!(Desktop::read(&state(true)), Some(Desktop { workspaces: workspaces.clone(), title: "a b ".into(), notification: None }));
        assert_eq!(Desktop::read(&state(false)), Some(Desktop { workspaces, title: String::new(), notification: None }));
        assert_eq!(Desktop::read(&json::parse("{}").unwrap()), None);
        let all = json::parse("{\"workspace\":0,\"workspaces\":[{\"number\":1,\"windows\":[7]},{\"number\":2,\"windows\":[]}],\"windows\":[]}").unwrap();
        assert_eq!(Desktop::read(&all).unwrap().workspaces, [(1, true), (2, true)]);
        let notified = json::parse("{\"workspace\":1,\"workspaces\":[],\"windows\":[],\"notification\":\"sdb1\\u001b[2J\"}").unwrap();
        assert_eq!(Desktop::read(&notified).unwrap().notification.as_deref(), Some("sdb1 [2J"));
        assert_eq!(printable(&"x".repeat(9000)).len(), MAX_TITLE_CHARACTERS);
    }

    #[test]
    fn a_long_title_ends_before_the_status() {
        let (from, to) = differs(&content(""), &content(&"W".repeat(MAX_TITLE_CHARACTERS))).unwrap();
        let status = differs(&content(""), &Content { volume: None, ..content("") }).unwrap().0;
        assert!(from > 40 && to < status, "the title is at {from} to {to}, the status starts at {status}");
    }

    #[test]
    fn a_notification_covers_the_title_and_nothing_else() {
        let status = differs(&content(""), &Content { volume: None, ..content("") }).unwrap().0;
        let with = |title: &str, text: &str| {
            let mut content = content(title);
            content.desktop.notification = Some(text.into());
            content
        };
        assert_eq!(differs(&with("a title", "ejected"), &with("another", "ejected")), None);
        for text in ["ejected".to_string(), "W".repeat(MAX_TITLE_CHARACTERS)] {
            let (from, to) = differs(&content(&text), &with("", &text)).unwrap();
            assert!(from > 40 && to < status, "it is at {from} to {to}, the status starts at {status}");
        }
    }

    #[test]
    fn each_part_changes_only_its_own_place() {
        let base = content("title");
        let clock = differs(&base, &Content { time: "15:45".into(), ..base.clone() }).unwrap();
        assert!(clock.0 > SIZE.0 - 100);
        let mut moved = base.clone();
        moved.desktop.workspaces = vec![(1, true), (3, false)];
        let (from, to) = differs(&base, &moved).unwrap();
        assert!(from == 0 && to < 80, "the workspaces are at {from} to {to}");
        let battery = differs(&base, &Content { battery: Some("Battery 9%".into()), ..base.clone() }).unwrap();
        assert!(battery.1 < clock.0);
    }

    #[test]
    fn a_bar_too_small_for_its_text_is_drawn_without_it() {
        for size in [(1, 1), (30, 24), (60, 24), (640, 1), (90, 256)] {
            assert_eq!(draw(&content("title"), &crate::canvas::tests::font(), size).pixels.len(), (size.0 * size.1 * 4) as usize);
        }
    }
}
