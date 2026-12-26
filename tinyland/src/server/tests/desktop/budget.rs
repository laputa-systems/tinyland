use super::super::dmabuf::{commit_fenced, configured_surface, insert_dmabuf, signal};
use super::*;
use crate::server::budget::{mem_total, physical_memory, PixelLimits};

const MIB: usize = 1024 * 1024;
const GIB: usize = 1024 * MIB;

impl World {
    pub(super) fn pixels(&self, at: (usize, usize)) -> Option<&crate::shm::SurfacePixels> {
        let client = self.apps[at.0].peer.client.id();
        let own = |id: &&ObjectId| id.protocol_id() == self.window(at).surface && self.f.state.client_of_surface(id).as_ref() == Some(&client);
        self.f.state.surfaces[self.f.state.surfaces.keys().find(own).unwrap()].pixels.as_ref()
    }
}

#[test]
fn the_limits_follow_the_output_as_far_as_the_memory_allows() {
    let limits = |width, height, memory| {
        let limits = PixelLimits::new((width, height), memory);
        (limits.program, limits.total)
    };
    let least = (64 * MIB, 256 * MIB);
    let screen = 3840 * 2160 * 4;
    assert_eq!(limits(3840, 2160, None), least);
    assert_eq!(limits(7680, 4320, None), (4 * screen, 256 * MIB), "one full window");
    assert_eq!(limits(3840, 2160, Some(16 * GIB)), (8 * screen, 32 * screen));
    assert_eq!(limits(3840, 2160, Some(2 * GIB)), (8 * screen, 512 * MIB));
    assert_eq!(limits(3840, 2160, Some(GIB + GIB / 2)), (192 * MIB, 384 * MIB));
    assert_eq!(limits(3840, 2160, Some(GIB)), (128 * MIB, 256 * MIB));
    assert_eq!(limits(3840, 2160, Some(0)), (128 * MIB, 256 * MIB));
    assert_eq!(limits(1280, 720, Some(16 * GIB)), least);
    assert_eq!(limits(1, 1, Some(usize::MAX)), least);
    assert_eq!(limits(u32::MAX, u32::MAX, Some(usize::MAX)), (usize::MAX / 8, usize::MAX / 4));
}

#[test]
fn the_memory_is_read_or_unknown() {
    assert!(physical_memory().is_some_and(|bytes| bytes > 64 * MIB));
    assert_eq!(mem_total("MemTotal:       16473144 kB\nMemFree:        15587400 kB\n"), Some(16473144 * 1024));
    assert_eq!(mem_total("MemFree: 1 kB\nMemTotal: 2 kB\n"), Some(2048));
    for unknown in ["", "MemFree: 1 kB\n", "MemTotal:\n", "MemTotal: many kB\n", "MemTotal: 5 MB\n", "MemTotal: 18446744073709551615 kB\n"] {
        assert_eq!(mem_total(unknown), None, "{unknown}");
    }
}

/// An app with a full window on each of six workspaces, and an output that then gets smaller.
#[test]
fn an_app_with_too_much_for_a_smaller_output_goes_on_with_what_it_shows() {
    let mut w = World::new((3840, 2160), "");
    w.f.state.memory = Some(16 * GIB);
    let app = w.connect();
    let mut windows = Vec::new();
    for workspace in 1..=6 {
        w.f.state.run_action(&Action::Workspace(workspace)).unwrap();
        windows.push(w.open(app, workspace as u8));
    }
    w.alive(app);
    let held = w.f.state.total_bytes;
    assert!(held > 6 * 3800 * 2100 * 4, "{held}");

    w.f.state.out_size = (1280, 720);
    // Neither a larger picture nor another window fits, and both leave the app alone.
    let size = w.window(windows[5]).configured;
    assert_eq!(display_errors(&w.paint(windows[5], (size.0, size.1 + 1))), []);
    let late = w.open(app, 7);
    w.alive(app);
    assert_eq!(w.f.state.held_commits.len(), 2);
    assert_eq!(w.f.state.total_bytes, held);
    assert!(w.pixels(late).is_none());
    assert_eq!(w.pixels(windows[5]).unwrap().height, size.1 as u32);
    // Another client has its own room.
    let other = w.connect();
    let small = w.open(other, 8);
    assert!(w.pixels(small).is_some());
    assert_eq!(display_errors(&w.paint(small, (30, 20))), []);
    // Less than before is always fine, and once enough is gone everything is.
    for window in &windows { assert_eq!(display_errors(&w.paint(*window, (1280, 720))), []); }
    assert!(w.pixels(late).is_none());
    w.f.state.service_held_commits();
    assert!(w.pixels(late).is_some(), "what waited is shown");
    assert!(w.f.state.held_commits.is_empty());
    // From here on the limits hold as ever.
    assert_eq!(display_errors(&w.paint(small, (4000, 4100))).len(), 0);
    assert_eq!(display_errors(&w.paint(small, (4096, 4097))).len(), 1);
}

#[test]
fn a_dmabuf_without_room_waits_and_is_shown_when_there_is_some() {
    for (late, everyone) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut f = Fixture::with_output((8, 8));
        f.state.dmabuf_require_sync = false;
        let window = configured_surface(&mut f);
        let first = insert_dmabuf(&mut f, &[9; 16], 2, 2, 8, 0, false, None);
        f.request(&window, 1, &[first.id().protocol_id(), 0, 0]);
        f.request(&window, 6, &[]);
        let client = f.client.id();
        let fence = late.then(|| commit_fenced(&mut f, &window, 1).1);
        // Either this client has too much, or all of them together.
        let before = if everyone { 16 } else { PixelLimits::LEAST.program + 1 };
        f.state.client_bytes.insert(client.clone(), before);
        f.state.total_bytes = if everyone { PixelLimits::LEAST.total + 1 } else { before };
        let events = if let Some(fence) = fence {
            signal(&mut f, fence);
            f.events()
        } else {
            let buffer = insert_dmabuf(&mut f, &[1; 64], 4, 4, 16, 0, false, None);
            f.request(&window, 1, &[buffer.id().protocol_id(), 0, 0]);
            messages(&f.request(&window, 6, &[]))
        };
        let released = |events: &[(u32, u16, Vec<u32>)]| events.iter().filter(|(_, opcode, args)| *opcode == 0 && args.is_empty()).count();
        assert_eq!((display_errors(&events), released(&events)), (vec![], 0), "the buffer stays here");
        assert_eq!(f.state.surfaces[&window.id()].pixels.as_ref().unwrap().bytes, [9; 16]);
        assert_eq!(f.state.client_bytes[&client], before);
        assert!(f.state.held_commit_poll_fds().is_empty(), "nothing to be woken by");
        f.state.service_held_commits();
        assert_eq!(released(&f.events()), 0);
        // Once there is room, it's shown without another commit, whole though it is of another size.
        f.state.client_bytes.insert(client.clone(), 16);
        f.state.total_bytes = 16;
        f.state.service_held_commits();
        assert_eq!(released(&f.events()), 1);
        let pixels = f.state.surfaces[&window.id()].pixels.as_ref().unwrap();
        assert!(pixels.bytes.iter().all(|byte| *byte == 1), "{pixels:?}");
        assert_eq!((f.state.client_bytes[&client], f.state.total_bytes), (pixels.bytes.len(), pixels.bytes.len()));
        assert!(f.state.held_commits.is_empty());
    }
}

#[test]
fn a_picture_may_fill_the_limits_and_not_go_beyond() {
    let least = PixelLimits::LEAST;
    #[derive(Debug, PartialEq)]
    enum Fate { Shown, Waits, Refused }
    for late in [false, true] {
        // What the client and all clients have beside a picture of 64 bytes.
        for (client, total, fate) in [
            (least.program - 64, least.program - 64, Fate::Shown), (least.program - 63, least.program - 63, Fate::Refused),
            (8, least.total - 64, Fate::Shown), (8, least.total - 63, Fate::Waits),
            // More than one output full, and as much would stay free or not.
            (1024, least.total - 64 - 1088, Fate::Shown), (1024, least.total - 63 - 1088, Fate::Waits),
        ] {
            let mut f = Fixture::with_output((8, 8));
            f.state.dmabuf_require_sync = false;
            let window = configured_surface(&mut f);
            let id = f.client.id();
            let events = if late {
                let (_, fence) = commit_fenced(&mut f, &window, 1);
                f.state.client_bytes.insert(id.clone(), client);
                f.state.total_bytes = total;
                signal(&mut f, fence);
                f.events()
            } else {
                f.state.client_bytes.insert(id.clone(), client);
                f.state.total_bytes = total;
                let buffer = insert_dmabuf(&mut f, &[1; 64], 4, 4, 16, 0, false, None);
                f.request(&window, 1, &[buffer.id().protocol_id(), 0, 0]);
                messages(&f.request(&window, 6, &[]))
            };
            let found = if !display_errors(&events).is_empty() { Fate::Refused } else if f.state.held_commits.is_empty() { Fate::Shown } else { Fate::Waits };
            assert_eq!(found, fate, "late: {late}, {client} of {total}");
            if fate == Fate::Refused { continue; }
            let more = if fate == Fate::Shown { 64 } else { 0 };
            assert_eq!((f.state.client_bytes[&id], f.state.total_bytes), (client + more, total + more));
            // A window that hides gives its part back, and what waited is dropped.
            f.request(&window, 1, &[0, 0, 0]);
            f.request(&window, 6, &[]);
            assert_eq!((f.state.client_bytes[&id], f.state.total_bytes), (client, total));
            assert!(f.state.held_commits.is_empty());
        }
    }
}
