//! Children whose parent has a commit that waits for its picture. Whatever comes late, the two show what they would have
//! shown together if every picture had been there at once.

use super::*;

fn signal(f: &mut Fixture, mut fence: UnixStream) {
    fence.write_all(&[1]).unwrap();
    f.state.service_held_commits();
}

/// A window that shows 1, and a surface to put on it.
fn with_child() -> (Fixture, wl_surface::WlSurface, wl_surface::WlSurface) {
    let mut f = Fixture::with_output((4, 4));
    f.state.dmabuf_require_sync = false;
    let window = configured_surface(&mut f);
    f.show(&window, 4, 4, 1);
    let child = f.surface();
    (f, window, child)
}

#[test]
fn a_child_goes_with_the_commit_of_its_parent_that_follows_it() {
    let (mut f, window, child) = with_child();
    subsurface(&mut f, 2, &child, &window);
    f.show(&child, 4, 4, 2);
    f.request(&window, 6, &[]);
    assert_eq!(shown(&mut f), 2);
    let window_shows = |f: &Fixture| f.state.surfaces[&window.id()].pixels.as_ref().unwrap().bytes[0];

    f.show(&child, 4, 4, 3);
    let (_, fence) = commit_fenced(&mut f, &window, 11);
    assert_eq!((window_shows(&f), shown(&mut f)), (1, 2), "the child waits with its parent");
    f.show(&child, 4, 4, 4);
    signal(&mut f, fence);
    assert_eq!((window_shows(&f), shown(&mut f)), (11, 3), "what the child has shown since waits for the next commit");
    f.request(&window, 6, &[]);
    assert_eq!(shown(&mut f), 4);

    // A commit that joins the waiting one, or replaces it, takes the child along.
    for replace in [false, true] {
        f.show(&child, 4, 4, 5);
        let mut fence = commit_fenced(&mut f, &window, 12).1;
        f.show(&child, 4, 4, 6);
        if replace { fence = commit_fenced(&mut f, &window, 13).1; } else { f.request(&window, 6, &[]); }
        f.show(&child, 4, 4, 7);
        signal(&mut f, fence);
        assert_eq!(shown(&mut f), 6, "replace: {replace}");
        f.request(&window, 6, &[]);
        assert_eq!(shown(&mut f), 7);
    }
    assert_eq!(f.state.total_bytes, 2 * 64);
}

#[test]
fn a_late_picture_of_a_child_goes_with_the_late_one_of_its_parent() {
    for child_first in [false, true] {
        let (mut f, window, child) = with_child();
        subsurface(&mut f, 2, &child, &window);
        let (_, child_fence) = commit_fenced(&mut f, &child, 2);
        let (_, window_fence) = commit_fenced(&mut f, &window, 11);
        if child_first {
            signal(&mut f, child_fence);
            assert_eq!(shown(&mut f), 1, "the child waits with its parent");
            f.show(&child, 4, 4, 3);
            signal(&mut f, window_fence);
        } else {
            signal(&mut f, window_fence);
            assert_eq!(shown(&mut f), 11);
            signal(&mut f, child_fence);
        }
        assert_eq!(shown(&mut f), 2, "it has nothing more to wait for");
        assert_eq!(f.state.total_bytes, 64 * (2 + usize::from(child_first)));
        f.request(&window, 6, &[]);
        assert_eq!(shown(&mut f), if child_first { 3 } else { 2 });
    }
}

#[test]
fn a_child_that_leaves_drops_what_was_set_aside() {
    let (mut f, window, child) = with_child();
    let role = subsurface(&mut f, 2, &child, &window);
    f.show(&child, 4, 4, 2);
    let (_, fence) = commit_fenced(&mut f, &window, 11);
    f.show(&child, 4, 4, 3);
    assert_eq!(f.state.total_bytes, 3 * 64);
    f.request(&role, 0, &[]);
    assert_eq!(f.state.total_bytes, 64);
    signal(&mut f, fence);
    assert_eq!(shown(&mut f), 11);

    // Without waiting for its parent, it shows everything at once.
    subsurface(&mut f, 3, &child, &window);
    f.show(&child, 4, 4, 4);
    let (_, fence) = commit_fenced(&mut f, &window, 12);
    f.request_id(3, 5, &[]);
    assert_eq!(shown(&mut f), 4);
    signal(&mut f, fence);
    assert_eq!((shown(&mut f), f.state.total_bytes), (4, 2 * 64));
}

#[test]
fn what_waits_with_a_child_that_leaves_waits_no_more() {
    let (mut f, window, child) = with_child();
    let role = subsurface(&mut f, 2, &child, &window);
    let (_, child_fence) = commit_fenced(&mut f, &child, 2);
    let (_, window_fence) = commit_fenced(&mut f, &window, 11);
    f.request(&role, 0, &[]);
    let again = subsurface(&mut f, 3, &child, &window);
    signal(&mut f, child_fence);
    signal(&mut f, window_fence);
    assert_eq!(shown(&mut f), 11, "with its new role it waits for the parent's next commit");
    f.request(&window, 6, &[]);
    assert_eq!(shown(&mut f), 2);

    // Without a role there is nothing to wait for.
    let (_, fence) = commit_fenced(&mut f, &child, 3);
    f.request(&again, 0, &[]);
    signal(&mut f, fence);
    assert_eq!(f.state.surfaces[&child.id()].pixels.as_ref().unwrap().bytes[0], 3);

    // A surface that is destroyed gives back what was set aside for it.
    subsurface(&mut f, 4, &child, &window);
    f.show(&child, 4, 4, 4);
    let (_, fence) = commit_fenced(&mut f, &window, 12);
    f.show(&child, 4, 4, 5);
    assert_eq!(f.state.total_bytes, 4 * 64);
    f.request(&child, 0, &[]);
    signal(&mut f, fence);
    assert_eq!((shown(&mut f), f.state.total_bytes), (12, 64));
}

#[test]
fn an_order_that_was_set_aside_goes_on_with_the_children() {
    let (mut f, window, child) = with_child();
    subsurface(&mut f, 2, &child, &window);
    let below: Vec<_> = (0..3).map(|_| f.surface()).collect();
    let first = subsurface(&mut f, 3, &below[0], &child);
    subsurface(&mut f, 4, &below[1], &child);
    f.request(&first, 2, &[below[1].id().protocol_id()]);
    f.request(&child, 6, &[]);
    let (_, fence) = commit_fenced(&mut f, &window, 11);
    // One more comes, and goes between the two whose order has changed.
    let last = subsurface(&mut f, 5, &below[2], &child);
    f.request(&last, 2, &[below[1].id().protocol_id()]);
    signal(&mut f, fence);
    let ids = |surfaces: [&wl_surface::WlSurface; 4]| surfaces.map(|surface| surface.id());
    assert_eq!(f.state.surfaces[&child.id()].stacking, ids([&child, &below[1], &below[0], &below[2]]));
    f.request(&child, 6, &[]);
    f.request(&window, 6, &[]);
    assert_eq!(f.state.surfaces[&child.id()].stacking, ids([&child, &below[1], &below[2], &below[0]]));
}

#[test]
fn a_grandchild_goes_with_the_late_picture_of_a_child() {
    let (mut f, window, child) = with_child();
    let role = subsurface(&mut f, 2, &child, &window);
    let grandchild = f.surface();
    let below = subsurface(&mut f, 3, &grandchild, &child);
    let state = |f: &Fixture| {
        let surface = &f.state.surfaces[&grandchild.id()];
        (surface.pixels.as_ref().map_or(0, |pixels| pixels.bytes[0]), surface.subsurface_pos)
    };

    // The window's commit waits, too, and its fence comes last.
    f.show(&grandchild, 4, 4, 5);
    f.request(&below, 1, &[1, 1]);
    let (_, child_fence) = commit_fenced(&mut f, &child, 2);
    let (_, window_fence) = commit_fenced(&mut f, &window, 11);
    signal(&mut f, child_fence);
    assert_eq!(state(&f), (0, (0, 0)));
    signal(&mut f, window_fence);
    assert_eq!(state(&f), (5, (1, 1)));

    // Or the child's fence does, and another commit of the child has joined the one that waits.
    let (_, child_fence) = commit_fenced(&mut f, &child, 3);
    f.request(&window, 6, &[]);
    f.show(&grandchild, 4, 4, 6);
    f.request(&below, 1, &[2, 2]);
    f.request(&child, 6, &[]);
    assert_eq!(state(&f), (5, (1, 1)));
    signal(&mut f, child_fence);
    assert_eq!(state(&f), (6, (2, 2)));

    // Neither waits for its parent any more.
    f.request(&below, 5, &[]);
    f.show(&grandchild, 4, 4, 7);
    assert_eq!(state(&f).0, 6, "the child still waits for the window");
    f.request(&role, 5, &[]);
    assert_eq!(state(&f).0, 7);
}
