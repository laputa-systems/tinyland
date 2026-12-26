//! Follows random clients through commits, damage, composition and two scanout buffers, and compares every frame that
//! a flip shows with one drawn here from the clients' own pictures.
//!
//! Nothing of the compositor takes part in the expected frame: neither its scene, nor its damage, nor its blending.

use super::super::dmabuf::{insert_dmabuf, make_pipe};
use super::*;
use crate::output::ScanoutBuffers;
use std::collections::BTreeMap;
use std::io::Write;

const WIDTH: i32 = 64;
const HEIGHT: i32 = 40;
/// Longer than a row, as a driver may ask for.
const STRIDE: usize = WIDTH as usize * 4 + 12;

const DESTROY: u16 = 0;
const DAMAGE: u16 = 2;
const FRAME: u16 = 3;
const PLACE_ABOVE: u16 = 2;
const PLACE_BELOW: u16 = 3;
const SET_SYNC: u16 = 4;

#[derive(Clone)]
struct Picture { width: i32, height: i32, format: ShmFormat, bytes: Vec<u8> }

impl Picture {
    fn random(rng: &mut Lcg, width: i32, height: i32, formats: &[ShmFormat]) -> Self {
        let mut picture = Picture { width, height, format: formats[rng.below(formats.len() as u32) as usize], bytes: vec![0; (width * height * 4) as usize] };
        picture.paint(rng, 0, 0, width, height);
        picture
    }

    /// Changes every pixel of the part inside the picture. Colours are premultiplied.
    fn paint(&mut self, rng: &mut Lcg, x: i32, y: i32, width: i32, height: i32) {
        let alpha = [0, 90, 200, 255][rng.below(4) as usize];
        let colour = [rng.next() as u8, rng.next() as u8, rng.next() as u8];
        for row in y.max(0)..(y + height).min(self.height) {
            for column in x.max(0)..(x + width).min(self.width) {
                let pixel = &mut self.bytes[((row * self.width + column) * 4) as usize..][..4];
                let was = pixel[0];
                for (channel, value) in colour.iter().enumerate() { pixel[channel] = (*value).min(alpha); }
                if pixel[0] == was { pixel[0] = if was == 0 { alpha.min(1) } else { was - 1 }; }
                pixel[3] = alpha;
            }
        }
    }

    /// Blue, green, red and coverage.
    fn pixel(&self, x: i32, y: i32) -> [u32; 4] {
        let pixel = &self.bytes[((y * self.width + x) * 4) as usize..][..4];
        let [a, b, c, alpha] = [pixel[0], pixel[1], pixel[2], pixel[3]].map(u32::from);
        match self.format {
            ShmFormat::Argb8888 => [a, b, c, alpha],
            ShmFormat::Xrgb8888 => [a, b, c, 255],
            ShmFormat::Abgr8888 => [c, b, a, alpha],
            ShmFormat::Xbgr8888 => [c, b, a, 255],
        }
    }
}

/// What a commit changes.
#[derive(Clone, Default)]
struct Update { picture: Option<Option<Picture>>, callbacks: Vec<u32>, places: Vec<(Key, (i32, i32))>, order: Option<Vec<Key>> }

impl Update {
    fn merge(&mut self, newer: Update) {
        if newer.picture.is_some() { self.picture = newer.picture; }
        if newer.order.is_some() { self.order = newer.order; }
        self.callbacks.extend(newer.callbacks);
        self.places.extend(newer.places);
    }
}

/// How a buffer turns out: its picture is there at once or after a fence, or it is refused.
#[derive(Default)]
struct Delivery { fence: Option<UnixStream>, refused: bool }

type Key = usize;

/// Commits from one on whose picture is not ready yet.
struct Fenced {
    update: Update,
    fence: UnixStream,
    /// They don't wait for the parent: there was none to wait for, or its state came after them.
    released: bool,
    /// The parent's state came after them, and waits itself.
    aside: bool,
}

/// A surface as its client knows it.
struct Sheet {
    surface: wl_surface::WlSurface,
    role: Option<wl_subsurface::WlSubsurface>,
    synchronized: bool,
    parent: Option<Key>,
    /// What the client draws into next.
    picture: Option<Picture>,
    pending: Update,
    /// Commits that wait for the parent's.
    cached: Option<Update>,
    /// Those that the parent's have followed, which wait themselves.
    aside: Option<Update>,
    fenced: Option<Fenced>,
    shown: Option<Picture>,
    place: (i32, i32),
    /// Itself and its children, lowest first.
    order: Vec<Key>,
    /// Callbacks that wait for a frame with this surface.
    waiting: Vec<u32>,
}

impl Sheet {
    fn waiting_updates(&mut self) -> impl Iterator<Item = &mut Update> {
        self.aside.iter_mut().chain(&mut self.cached).chain([&mut self.pending]).chain(self.fenced.as_mut().map(|fenced| &mut fenced.update))
    }
}

struct Flight { back: usize, frame: Vec<u8>, callbacks: Vec<(Key, Vec<u32>)> }

struct Popup { key: Key, objects: [u32; 2] }

struct World {
    f: Fixture,
    rng: Lcg,
    next_id: u32,
    next_key: Key,
    sheets: BTreeMap<Key, Sheet>,
    /// Lowest first. Only the last one is on the output.
    windows: Vec<(Key, u32)>,
    popup: Option<Popup>,
    base: xdg_wm_base::XdgWmBase,
    pointer: wayland_server::protocol::wl_pointer::WlPointer,
    pointer_at: (i32, i32),
    enter: u32,
    cursor_sheet: Key,
    /// Where the cursor's hot spot is, once the client has set one since the pointer entered.
    cursor: Option<(i32, i32)>,
    scanout: ScanoutBuffers,
    buffers: [Vec<u8>; 2],
    front: usize,
    flight: Option<Flight>,
    done: Vec<(u32, u32)>,
    /// Nothing but callbacks since the last frame.
    quiet: bool,
    /// Sparse copies, frames without changes, answered callbacks, failed flips, flips, pictures that came late, those that
    /// a synchronized parent did not wait for, and refused ones.
    seen: [usize; 8],
}

impl World {
    fn new(seed: u32) -> Self {
        let mut f = Fixture::with_output((WIDTH as u32, HEIGHT as u32));
        f.state.dmabuf_require_sync = false;
        let pointer = f.pointer_seat();
        let base = f.client.create_resource::<xdg_wm_base::XdgWmBase, (), State>(&f.state.dh, 1, ()).unwrap();
        let mut world = World {
            f, rng: Lcg(seed), next_id: 2, next_key: 0, sheets: BTreeMap::new(), windows: Vec::new(), popup: None, base,
            pointer, pointer_at: (WIDTH / 2, HEIGHT / 2), enter: 0, cursor_sheet: 0, cursor: None, scanout: ScanoutBuffers::new(),
            buffers: [vec![0xee; STRIDE * HEIGHT as usize], vec![0xdd; STRIDE * HEIGHT as usize]], front: 0, flight: None,
            done: Vec::new(), quiet: false, seen: [0; 8],
        };
        world.cursor_sheet = world.sheet();
        world.open_window();
        let window = world.windows[0].0;
        for _ in 0..2 {
            let child = world.child_of(window);
            for _ in 0..2 { world.child_of(child); }
        }
        world
    }

    fn id(&mut self) -> u32 { self.next_id += 1; self.next_id - 1 }

    fn below(&mut self, limit: i32) -> i32 { self.rng.below(limit as u32) as i32 }

    fn between(&mut self, low: i32, high: i32) -> i32 { low + self.below(high - low) }

    /// Sends a request and takes note of what the client is told.
    fn send(&mut self, object: u32, opcode: u16, args: &[u32]) -> Vec<(u32, u16, Vec<u32>)> {
        let events = messages(&self.f.request_id(object, opcode, args));
        self.hear(&events);
        events
    }

    fn hear(&mut self, events: &[(u32, u16, Vec<u32>)]) {
        for (object, opcode, args) in events {
            assert!((*object, *opcode) != (1, 0), "protocol error {args:?}");
            if *object == self.pointer.id().protocol_id() && *opcode < 2 {
                // The cursor is undefined from here until the client sets one.
                self.quiet &= self.cursor.is_none();
                self.cursor = None;
                if *opcode == 0 { self.enter = args[0]; }
            } else if self.sheets.values().any(|sheet| sheet.waiting.contains(object)) || self.in_flight(*object) {
                assert_eq!(*opcode, 0);
                self.done.push((*object, args[0]));
            }
        }
    }

    fn in_flight(&self, callback: u32) -> bool {
        self.flight.as_ref().is_some_and(|flight| flight.callbacks.iter().any(|(_, callbacks)| callbacks.contains(&callback)))
    }

    fn sheet(&mut self) -> Key {
        let key = self.next_key;
        self.next_key += 1;
        let surface = self.f.surface();
        self.sheets.insert(key, Sheet {
            surface, role: None, synchronized: false, parent: None, picture: None, pending: Update::default(), cached: None, aside: None, fenced: None,
            shown: None, place: (0, 0), order: vec![key], waiting: Vec::new(),
        });
        key
    }

    fn surface(&self, key: Key) -> u32 { self.sheets[&key].surface.id().protocol_id() }

    fn child_of(&mut self, parent: Key) -> Key {
        let key = self.sheet();
        let id = self.id();
        let role = subsurface(&mut self.f, id, &self.sheets[&key].surface, &self.sheets[&parent].surface);
        let sheet = self.sheets.get_mut(&key).unwrap();
        sheet.role = Some(role);
        (sheet.synchronized, sheet.parent) = (true, Some(parent));
        let sheet = self.sheets.get_mut(&parent).unwrap();
        sheet.order.push(key);
        // It is on top in every order that still waits, too.
        for update in sheet.waiting_updates() { update.order.iter_mut().for_each(|order| order.push(key)); }
        key
    }

    fn open_window(&mut self) {
        let key = self.sheet();
        let surface = self.sheets[&key].surface.clone();
        let xdg = self.f.toplevel(&surface);
        self.send(xdg.id().protocol_id(), 4, &[7]);
        let (width, height) = (WIDTH + self.below(6), HEIGHT + self.below(6));
        self.windows.push((key, xdg.id().protocol_id()));
        let picture = Picture::random(&mut self.rng, width, height, &[ShmFormat::Xrgb8888, ShmFormat::Argb8888]);
        self.show(key, picture, &[(0, 0, width, height)], false, false);
        // It hides the window below, which ends that one's popup.
        self.close_popup();
    }

    fn close_window(&mut self) {
        let (key, _) = self.windows.pop().unwrap();
        self.close_popup();
        self.destroy(key);
    }

    fn destroy(&mut self, key: Key) {
        let surface = self.surface(key);
        // Its callbacks never come.
        self.sheets.remove(&key);
        if let Some(flight) = &mut self.flight { flight.callbacks.retain(|(of, _)| *of != key); }
        self.send(surface, DESTROY, &[]);
        self.quiet = false;
    }

    /// Ends a child's role, which takes it off its parent at once.
    fn detach(&mut self, key: Key) {
        let role = self.sheets.get_mut(&key).unwrap().role.take().unwrap();
        self.send(role.id().protocol_id(), DESTROY, &[]);
        let parent = self.sheets.get_mut(&key).unwrap().parent.take().unwrap();
        let sheet = self.sheets.get_mut(&parent).unwrap();
        sheet.order.retain(|child| *child != key);
        for update in sheet.waiting_updates() {
            update.places.retain(|(child, _)| *child != key);
            if let Some(order) = &mut update.order { order.retain(|child| *child != key); }
        }
        self.quiet = false;
    }

    fn open_popup(&mut self) {
        self.close_popup();
        let parent = self.windows.last().unwrap().1;
        let (positioner, xdg, popup) = (self.id(), self.id(), self.id());
        let (width, height) = (self.between(1, 30), self.between(1, 24));
        let (x, y) = (self.between(-10, WIDTH), self.between(-10, HEIGHT));
        let base = self.base.id().protocol_id();
        self.send(base, 1, &[positioner]);
        self.send(positioner, 1, &[width as u32, height as u32]);
        self.send(positioner, 2, &[x as u32, y as u32, 1, 1]);
        // Its top left corner is at the top left corner of the rectangle.
        self.send(positioner, 3, &[5]);
        self.send(positioner, 4, &[8]);
        let key = self.sheet();
        let surface = self.surface(key);
        self.send(base, 2, &[xdg, surface]);
        self.send(xdg, 2, &[popup, parent, positioner]);
        let events = self.send(surface, COMMIT, &[]);
        let serial = events.iter().find(|(object, opcode, _)| (*object, *opcode) == (xdg, 0)).unwrap().2[0];
        self.send(xdg, 4, &[serial]);
        self.sheets.get_mut(&key).unwrap().place = (x, y);
        self.popup = Some(Popup { key, objects: [popup, xdg] });
        let picture = Picture::random(&mut self.rng, width, height, &[ShmFormat::Argb8888, ShmFormat::Abgr8888]);
        self.show(key, picture, &[(0, 0, width, height)], false, false);
    }

    fn close_popup(&mut self) {
        let Some(popup) = self.popup.take() else { return };
        for object in popup.objects { self.send(object, DESTROY, &[]); }
        self.destroy(popup.key);
    }

    /// Attaches and commits a picture with this damage. A late one is ready some time after the commit, a refused one never.
    fn show(&mut self, key: Key, picture: Picture, damage: &[(i32, i32, i32, i32)], late: bool, refused: bool) {
        let (reader, fence) = if late { let (reader, fence) = make_pipe(); (Some(reader), Some(fence)) } else { (None, None) };
        let buffer = if late || refused {
            let buffer = insert_dmabuf(&mut self.f, &picture.bytes, picture.width, picture.height, picture.width as u32 * 4, 0, false, reader);
            let imported = &mut self.f.state.dmabuf_buffers.get_mut(&buffer.id()).unwrap().1;
            imported.format = picture.format;
            // Too small to hold the picture, which shows only when it is read.
            if refused { imported.size = 0; }
            buffer
        } else {
            pixel_buffer(&mut self.f, picture.width, picture.height, &picture.bytes, picture.format)
        };
        let surface = self.surface(key);
        self.send(surface, ATTACH, &[buffer.id().protocol_id(), 0, 0]);
        for &(x, y, width, height) in damage {
            // With an unscaled buffer both count the same pixels.
            let opcode = if self.below(2) == 0 { DAMAGE } else { DAMAGE_BUFFER };
            self.send(surface, opcode, &[x as u32, y as u32, width as u32, height as u32]);
        }
        let sheet = self.sheets.get_mut(&key).unwrap();
        sheet.picture = Some(picture.clone());
        sheet.pending.picture = Some(Some(picture));
        if self.below(3) == 0 { self.ask_for_a_frame(key); }
        self.commit_with(key, Delivery { fence, refused });
        self.send(buffer.id().protocol_id(), DESTROY, &[]);
    }

    fn ask_for_a_frame(&mut self, key: Key) {
        // A client may have only so many outstanding, and none is answered for a surface that stays hidden.
        let sheet = &self.sheets[&key];
        if sheet.waiting.len() + sheet.pending.callbacks.len() + sheet.cached.iter().chain(&sheet.aside).chain(sheet.fenced.as_ref().map(|fenced| &fenced.update)).map(|update| update.callbacks.len()).sum::<usize>() >= 8 { return; }
        let (surface, callback) = (self.surface(key), self.id());
        self.send(surface, FRAME, &[callback]);
        self.sheets.get_mut(&key).unwrap().pending.callbacks.push(callback);
    }

    fn effectively_synchronized(&self, key: Key) -> bool {
        let sheet = &self.sheets[&key];
        sheet.synchronized || sheet.parent.is_some_and(|parent| self.effectively_synchronized(parent))
    }

    fn commit(&mut self, key: Key) { self.commit_with(key, Delivery::default()); }

    fn commit_with(&mut self, key: Key, Delivery { fence, refused }: Delivery) {
        let synchronized = self.effectively_synchronized(key);
        // What the children have cached goes with this commit, however long that waits.
        if !synchronized { self.release(key); }
        if !synchronized || self.sheets[&key].fenced.as_ref().is_some_and(|fenced| fenced.released && self.sheets[&key].pending.picture.is_none()) { self.set_children_aside(key); }
        let sheet = self.sheets.get_mut(&key).unwrap();
        let mut update = std::mem::take(&mut sheet.pending);
        let earlier = sheet.fenced.take();
        match (earlier, fence) {
            // Without a picture of its own it joins the one that waits.
            (Some(mut earlier), None) if update.picture.is_none() => {
                earlier.update.merge(update);
                sheet.fenced = Some(earlier);
            }
            (earlier, fence) => {
                if let Some(earlier) = earlier {
                    let newer = std::mem::replace(&mut update, earlier.update);
                    update.merge(newer);
                }
                // The picture that this one replaces doesn't come back.
                if refused { update.picture = None; self.seen[7] += 1; }
                match fence {
                    Some(fence) => sheet.fenced = Some(Fenced { update, fence, released: !synchronized, aside: false }),
                    None if synchronized => self.sheets.get_mut(&key).unwrap().cached.get_or_insert_default().merge(update),
                    None => self.apply(key, update),
                }
            }
        }
        self.send(self.surface(key), COMMIT, &[]);
    }

    /// The picture that a commit waits for is ready.
    fn signal(&mut self, key: Key) {
        self.release(key);
        let Some(mut fenced) = self.sheets.get_mut(&key).unwrap().fenced.take() else { return };
        self.seen[5] += 1;
        self.seen[6] += usize::from(fenced.released && self.effectively_synchronized(key));
        fenced.fence.write_all(&[1]).unwrap();
        // Its fence may outlast the parent for which it waited.
        let sheet = self.sheets.get_mut(&key).unwrap();
        match fenced {
            Fenced { released: true, update, .. } => self.apply(key, update),
            Fenced { aside: true, update, .. } => sheet.aside.get_or_insert_default().merge(update),
            Fenced { update, .. } => sheet.cached.get_or_insert_default().merge(update),
        }
        self.f.state.service_held_commits();
        let events = self.f.events();
        self.hear(&events);
    }

    fn apply(&mut self, key: Key, update: Update) {
        self.show_update(key, update);
        for child in self.children_of(key) { self.apply_aside(child); }
    }

    fn show_update(&mut self, key: Key, update: Update) {
        self.quiet &= update.picture.is_none() && update.places.is_empty() && update.order.is_none();
        let sheet = self.sheets.get_mut(&key).unwrap();
        if let Some(picture) = update.picture { sheet.shown = picture; }
        if let Some(order) = update.order { sheet.order = order; }
        sheet.waiting.extend(update.callbacks);
        for (child, place) in update.places { self.sheets.get_mut(&child).unwrap().place = place; }
    }

    fn children_of(&self, key: Key) -> Vec<Key> { self.sheets[&key].order.iter().copied().filter(|child| *child != key).collect() }

    fn set_children_aside(&mut self, key: Key) {
        for child in self.children_of(key) { self.set_aside(child); }
    }

    /// What this surface and those below it have cached joins a commit of the parent.
    fn set_aside(&mut self, key: Key) {
        let sheet = self.sheets.get_mut(&key).unwrap();
        if let Some(cached) = sheet.cached.take() { sheet.aside.get_or_insert_default().merge(cached); }
        if let Some(fenced) = &mut sheet.fenced { fenced.aside = !fenced.released; }
        self.set_children_aside(key);
    }

    /// The parent's commit counts. The surfaces below wait on where a commit of this one still does.
    fn apply_aside(&mut self, key: Key) {
        let update = self.sheets.get_mut(&key).unwrap().aside.take().unwrap_or_default();
        self.show_update(key, update);
        if let Some(fenced) = &mut self.sheets.get_mut(&key).unwrap().fenced {
            fenced.released |= std::mem::take(&mut fenced.aside);
            if fenced.released { return; }
        }
        for child in self.children_of(key) { self.apply_aside(child); }
    }

    /// Applies what no longer has to wait, at this surface or else below it.
    fn release(&mut self, key: Key) {
        if self.effectively_synchronized(key) { return; }
        let sheet = &self.sheets[&key];
        if sheet.cached.is_some() || sheet.aside.is_some() || sheet.fenced.as_ref().is_some_and(|fenced| !fenced.released) {
            self.set_aside(key);
            self.apply_aside(key);
        }
        for child in self.children_of(key) { self.release(child); }
    }

    /// Draws something new and returns damage that covers it.
    fn redraw(&mut self, picture: &mut Picture) -> Vec<(i32, i32, i32, i32)> {
        let (width, height) = (picture.width, picture.height);
        let (x, y) = (self.below(width), self.below(height));
        match self.below(8) {
            0 => {
                // More than are kept apart, or more than one frame's rectangles.
                let count = [40, 20][self.below(2) as usize];
                (0..count).map(|_| {
                    let (x, y) = (self.below(width), self.below(height));
                    picture.paint(&mut self.rng, x, y, 1, 1);
                    (x, y, 1, 1)
                }).collect()
            }
            1 => { picture.paint(&mut self.rng, x, y, width, height); vec![(x, y, i32::MAX, i32::MAX)] }
            // A buffer without any damage is taken whole.
            4 if self.below(3) == 0 => { picture.paint(&mut self.rng, x, y, 9, 9); Vec::new() }
            2 => {
                picture.paint(&mut self.rng, 0, 0, x + 1, y + 1);
                vec![(-1000, -7, 1000 + x + 1, 7 + y + 1), (i32::MAX, i32::MAX, i32::MAX, i32::MAX), (i32::MIN, 0, i32::MAX, 1)]
            }
            3 => {
                picture.paint(&mut self.rng, x, y, 3, 2);
                vec![(0, 0, 0, 9), (0, 0, -4, -4), (x, y, 3, 2), (width, height, 5, 5)]
            }
            _ => {
                (0..self.between(1, 4)).map(|_| {
                    let (x, y) = (self.below(width), self.below(height));
                    let (w, h) = (self.between(1, 9), self.between(1, 7));
                    picture.paint(&mut self.rng, x, y, w, h);
                    (x, y, w, h)
                }).collect()
            }
        }
    }

    fn draw(&mut self, key: Key) {
        let known = self.sheets[&key].picture.clone();
        let window = self.windows.iter().any(|(window, _)| *window == key);
        let (resize, late, refused) = (self.below(8) == 0, self.below(4) == 0, self.below(12) == 0);
        match known {
            Some(ref known) if !resize => {
                let mut picture = known.clone();
                let damage = self.redraw(&mut picture);
                self.show(key, picture, &damage, late, refused);
            }
            _ => {
                let (width, height) = if window { (WIDTH + self.below(6), HEIGHT + self.below(6)) } else { (self.between(1, 34), self.between(1, 26)) };
                let picture = Picture::random(&mut self.rng, width, height, &[ShmFormat::Argb8888, ShmFormat::Xrgb8888, ShmFormat::Abgr8888, ShmFormat::Xbgr8888]);
                // Another size changes the whole surface, whatever the damage says.
                let resized = known.is_none_or(|old| (old.width, old.height) != (width, height));
                self.show(key, picture, &[if resized { (0, 0, 1, 1) } else { (0, 0, width, height) }], late, refused);
            }
        }
    }

    fn hide(&mut self, key: Key) {
        self.send(self.surface(key), ATTACH, &[0, 0, 0]);
        let sheet = self.sheets.get_mut(&key).unwrap();
        sheet.picture = None;
        sheet.pending.picture = Some(None);
        self.commit(key);
    }

    fn children(&self) -> Vec<Key> {
        self.sheets.iter().filter(|(_, sheet)| sheet.parent.is_some()).map(|(key, _)| *key).collect()
    }

    fn step(&mut self) {
        for key in self.sheets.keys().copied().collect::<Vec<_>>() { if self.below(6) == 0 { self.signal(key); } }
        let children = self.children();
        let child = children[self.below(children.len() as i32) as usize];
        let role = self.sheets[&child].role.as_ref().unwrap().id().protocol_id();
        let parent = self.sheets[&child].parent.unwrap();
        // Mostly what an app does all the time, so that most frames change little.
        let kind = if self.sheets[&parent].fenced.is_some() && self.below(3) == 0 { 10 } else if self.below(3) > 0 { [1, 4, 15, 18, 19][self.below(5) as usize] } else { self.below(20) };
        // With nothing left to draw, it shows if the next change asks for no frame.
        if matches!(kind, 7 | 11 | 16 | 17) && self.below(2) == 0 { self.settle(0); }
        match kind {
            0..=2 => { let window = self.below(self.windows.len() as i32) as usize; self.draw(self.windows[window].0) }
            3..=6 => self.draw(child),
            7 => if self.sheets[&child].picture.is_some() { self.hide(child) } else { self.draw(child) },
            8 | 9 => {
                let place = (self.between(-20, WIDTH + 5), self.between(-15, HEIGHT + 5));
                self.send(role, SET_POSITION, &[place.0 as u32, place.1 as u32]);
                self.sheets.get_mut(&parent).unwrap().pending.places.push((child, place));
                if self.below(3) > 0 { self.commit(parent); }
            }
            10 => {
                let sheet = &self.sheets[&parent];
                let mut order = sheet.pending.order.as_ref().or(sheet.fenced.as_ref().and_then(|fenced| fenced.update.order.as_ref())).or(sheet.cached.as_ref().and_then(|cached| cached.order.as_ref())).or(sheet.aside.as_ref().and_then(|aside| aside.order.as_ref())).unwrap_or(&sheet.order).clone();
                order.retain(|key| *key != child);
                let at = self.below(order.len() as i32) as usize;
                let (sibling, above) = (self.surface(order[at]), self.below(2) == 0);
                order.insert(at + usize::from(above), child);
                self.send(role, if above { PLACE_ABOVE } else { PLACE_BELOW }, &[sibling]);
                self.sheets.get_mut(&parent).unwrap().pending.order = Some(order);
                self.commit(parent);
            }
            11 => {
                let synchronized = !self.sheets[&child].synchronized;
                self.send(role, if synchronized { SET_SYNC } else { SET_DESYNC }, &[]);
                self.sheets.get_mut(&child).unwrap().synchronized = synchronized;
                self.release(child);
            }
            12 => if self.popup.is_none() || self.below(2) == 0 { self.open_popup() } else { self.close_popup() },
            16 if self.sheets[&child].order.len() == 1 => {
                self.detach(child);
                self.check_idle();
                self.destroy(child);
                self.child_of(parent);
            }
            13 => if let Some(popup) = &self.popup { self.draw(popup.key) },
            14 => match self.windows.len() {
                1 if self.below(3) == 0 => self.open_window(),
                2 => self.close_window(),
                _ => {}
            },
            15 => {
                self.pointer_at = (self.below(WIDTH), self.below(HEIGHT));
                self.f.move_pointer(f64::from(self.pointer_at.0) + 0.001, f64::from(self.pointer_at.1) + 0.001);
                let events = self.f.events();
                self.hear(&events);
                self.quiet = false;
            }
            17 => {
                let shape = if self.below(4) == 0 { 0 } else { self.surface(self.cursor_sheet) };
                let hotspot = (self.below(6), self.below(6));
                self.send(self.pointer.id().protocol_id(), 0, &[self.enter, shape, hotspot.0 as u32, hotspot.1 as u32]);
                self.cursor = (shape != 0).then_some(hotspot);
                self.quiet = false;
            }
            18 => self.draw(self.cursor_sheet),
            _ => {
                let keys: Vec<Key> = self.sheets.keys().copied().collect();
                let key = keys[self.below(keys.len() as i32) as usize];
                self.ask_for_a_frame(key);
                self.commit(key);
            }
        }
        assert!(self.done.is_empty(), "callbacks {:?} came without a flip", self.done);
    }

    /// Every surface on the output with its place, lowest first.
    fn visible(&self) -> Vec<(Key, (i32, i32))> {
        let mut visible = Vec::new();
        self.collect(self.windows.last().unwrap().0, (0, 0), &mut visible);
        if let Some(popup) = &self.popup { self.collect(popup.key, (0, 0), &mut visible); }
        if let Some(hotspot) = self.cursor { self.collect(self.cursor_sheet, (self.pointer_at.0 - hotspot.0, self.pointer_at.1 - hotspot.1), &mut visible); }
        visible
    }

    fn collect(&self, key: Key, origin: (i32, i32), visible: &mut Vec<(Key, (i32, i32))>) {
        let sheet = &self.sheets[&key];
        if sheet.shown.is_none() { return; }
        let at = (origin.0 + sheet.place.0, origin.1 + sheet.place.1);
        for part in &sheet.order {
            if *part == key { visible.push((key, at)); } else { self.collect(*part, at, visible); }
        }
    }

    fn frame(&self) -> Vec<u8> {
        let visible = self.visible();
        let mut frame = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let (mut colour, mut covered) = ([0; 3], 0);
                for (key, at) in &visible {
                    let picture = self.sheets[key].shown.as_ref().unwrap();
                    let (x, y) = (x - at.0, y - at.1);
                    if x < 0 || y < 0 || x >= picture.width || y >= picture.height { continue; }
                    let [blue, green, red, alpha] = picture.pixel(x, y);
                    for (below, above) in colour.iter_mut().zip([blue, green, red]) { *below = above + *below * (255 - alpha) / 255; }
                    covered = 255;
                }
                frame.extend(colour.map(|channel| channel as u8));
                frame.push(covered);
            }
        }
        frame
    }

    fn shown(&self) -> Vec<u8> {
        self.buffers[self.front].chunks_exact(STRIDE).flat_map(|row| &row[..WIDTH as usize * 4]).copied().collect()
    }

    /// What the compositor's loop does when it may draw: a frame goes into the buffer that is not shown.
    fn submit(&mut self) {
        let frame = self.frame();
        let damage = self.f.state.submit_damage();
        assert_same(&self.f.state.framebuffer, &frame, "the composed frame");
        if self.quiet { assert_eq!(damage, vec![], "nothing but callbacks came since the last frame"); }
        let area = |rects: &[(u32, u32, u32, u32)]| rects.iter().map(|rect| (rect.2 - rect.0) * (rect.3 - rect.1)).sum::<u32>();
        let back = 1 - self.front;
        let copied = self.scanout.copy(back, &self.f.state.framebuffer, &mut self.buffers[back], STRIDE, WIDTH as u32, HEIGHT as u32, &damage);
        let callbacks = self.visible().into_iter().map(|(key, _)| (key, std::mem::take(&mut self.sheets.get_mut(&key).unwrap().waiting))).collect();
        self.seen[0] += usize::from(area(&copied) * 2 < (WIDTH * HEIGHT) as u32);
        self.seen[1] += usize::from(self.quiet);
        self.flight = Some(Flight { back, frame, callbacks });
        self.quiet = true;
    }

    fn complete(&mut self, time: u32) {
        let events = self.f.events();
        self.hear(&events);
        assert!(self.done.is_empty(), "callbacks came before the flip");
        self.f.state.complete_frame(time);
        let events = self.f.events();
        self.hear(&events);
        let flight = self.flight.take().unwrap();
        self.front = flight.back;
        assert_same(&self.shown(), &flight.frame, "the shown buffer");
        let done = std::mem::take(&mut self.done);
        assert!(done.iter().all(|(_, at)| *at == time));
        assert_eq!(done.len(), flight.callbacks.iter().map(|(_, callbacks)| callbacks.len()).sum::<usize>());
        for (_, callbacks) in flight.callbacks {
            let order: Vec<u32> = done.iter().map(|(callback, _)| *callback).filter(|callback| callbacks.contains(callback)).collect();
            assert_eq!(order, callbacks, "each callback of a surface, in order");
        }
        self.seen[2] += done.len();
        self.seen[4] += 1;
    }

    /// A flip that never happens. Nothing is known about the buffers then, and with the session switched away there are
    /// new ones.
    fn fail(&mut self) {
        self.f.state.abandon_frame();
        let events = self.f.events();
        self.hear(&events);
        assert!(self.done.is_empty(), "callbacks came for a frame that nobody saw");
        for (key, callbacks) in self.flight.take().unwrap().callbacks { self.sheets.get_mut(&key).unwrap().waiting.splice(0..0, callbacks); }
        for buffer in &mut self.buffers { buffer.fill(0xcc); }
        if self.below(2) == 0 { self.scanout.invalidate(); } else { (self.scanout, self.front) = (ScanoutBuffers::new(), 0); }
        self.seen[3] += 1;
    }

    fn settle(&mut self, time: u32) {
        for _ in 0..3 {
            if self.flight.is_none() && self.f.state.pending_present { self.submit(); }
            if self.flight.is_some() { self.complete(time); }
        }
        assert!(!self.f.state.pending_present, "frames without end");
        self.check_idle();
    }

    fn check_idle(&self) {
        if self.flight.is_some() || self.f.state.pending_present { return; }
        assert_same(&self.shown(), &self.frame(), "a change that no frame is due for");
        for (key, _) in self.visible() { assert!(self.sheets[&key].waiting.is_empty(), "a callback waits and no frame is due"); }
    }
}

fn assert_same(got: &[u8], expected: &[u8], what: &str) {
    assert_eq!(got.len(), expected.len());
    if let Some(at) = got.iter().zip(expected).position(|(a, b)| a != b) {
        let (pixel, width) = (at / 4, WIDTH as usize);
        panic!("{what} differs at {},{}: {:?} instead of {:?}", pixel % width, pixel / width, &got[pixel * 4..][..4], &expected[pixel * 4..][..4]);
    }
}

#[test]
fn every_flip_shows_what_the_clients_drew_and_answers_their_callbacks() {
    let mut seen = [0; 8];
    for seed in 1..=4 {
        let mut world = World::new(seed);
        for step in 0..500 {
            world.step();
            match (world.flight.is_some(), world.below(20)) {
                (false, 0..=14) if world.f.state.pending_present => world.submit(),
                (true, 0) => world.fail(),
                (true, 1..=12) => world.complete(step),
                _ => {}
            }
            world.check_idle();
            let bytes: usize = world.f.state.surfaces.values().map(|surface| surface.pixels.as_ref().map_or(0, |pixels| pixels.bytes.len()) + surface.cached.bytes() + surface.aside.bytes()).sum();
            assert_eq!(world.f.state.total_bytes, bytes, "the bytes of pictures that are kept");
        }
        for key in world.sheets.keys().copied().collect::<Vec<_>>() { world.signal(key); }
        world.settle(500);
        for (sum, count) in seen.iter_mut().zip(world.seen) { *sum += count; }
    }
    let [sparse, unchanged, callbacks, failed, flips, late, released, refused] = seen;
    // Otherwise the runs above prove little.
    assert!(sparse * 4 > flips && unchanged > 10 && callbacks > 300 && failed > 20 && flips > 500 && late > 100 && released > 10 && refused > 50, "{seen:?}");
}
