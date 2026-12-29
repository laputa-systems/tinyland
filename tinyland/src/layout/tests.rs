use super::*;

struct Lcg(u32);

impl Lcg {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        (self.0 >> 8) % n
    }

    fn side(&mut self, output: i32) -> i32 {
        1 + self.below(output as u32 * 2) as i32
    }
}

fn overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

fn inside(inner: Rect, area: Rect) -> bool {
    let ends = |rect: Rect| (rect.x + rect.width, rect.y + rect.height);
    inner.x >= area.x && inner.y >= area.y && inner.width > 0 && inner.height > 0 && ends(inner).0 <= ends(area).0 && ends(inner).1 <= ends(area).1
}

fn check(layout: &Layout, live: &[WindowId], context: &str) {
    let mut listed: Vec<WindowId> = (0..WORKSPACES).flat_map(|index| layout.workspace(index).windows.to_vec()).collect();
    listed.sort_unstable();
    let mut expected = live.to_vec();
    expected.sort_unstable();
    assert_eq!(listed, expected, "every live window is on exactly one workspace: {context}");

    let shown = layout.visible();
    let here = layout.workspace(layout.visible_workspace());
    match layout.focus() {
        Some(focus) => {
            assert!(here.windows.contains(&focus), "focus is on the visible workspace: {context}");
            assert!(shown.iter().any(|placement| placement.window == focus), "focus is shown: {context}");
        }
        None => assert!(here.windows.is_empty(), "a workspace with windows has a focus: {context}"),
    }
    for index in 0..WORKSPACES {
        let view = layout.workspace(index);
        assert_eq!(view.focused.is_some(), !view.windows.is_empty(), "{context}");
        assert!(view.focused.is_none_or(|focused| view.windows.contains(&focused)), "{context}");
        assert!(view.windows.iter().filter(|id| layout.is_fullscreen(**id)).count() <= 1, "{context}");
    }

    let tiles: Vec<&Placement> = shown.iter().filter(|placement| placement.kind == Kind::Tiled).collect();
    for (index, tile) in tiles.iter().enumerate() {
        assert!(inside(tile.outer(), layout.free()), "tile {tile:?} leaves the free area: {context}");
        assert!(tile.content.width > 0 && tile.content.height > 0, "{context}");
        for other in &tiles[index + 1..] {
            assert!(!overlap(tile.outer(), other.outer()), "{tile:?} overlaps {other:?}: {context}");
        }
    }
    for placement in &shown {
        assert!(overlap(placement.content, layout.output()), "{placement:?} cannot be reached: {context}");
    }
    for (position, placement) in shown.iter().enumerate() {
        if let Some(parent) = layout.parent_of(placement.window) {
            assert_eq!(layout.workspace_of(parent), layout.workspace_of(placement.window), "{context}");
            if let Some(below) = shown.iter().position(|other| other.window == parent) {
                assert!(below < position, "a dialog is above its parent: {context}");
            }
        }
    }
}

fn random_step(layout: &mut Layout, live: &mut Vec<WindowId>, next: &mut WindowId, rng: &mut Lcg) -> String {
    let area = layout.area;
    let pick = |rng: &mut Lcg, live: &[WindowId]| (!live.is_empty()).then(|| live[rng.below(live.len() as u32) as usize]);
    let step = if rng.below(2) == 0 { Step::Next } else { Step::Previous };
    match (rng.below(21), pick(rng, live)) {
        (20, _) => {
            let reserved = [Reserved::default(), Reserved { top: 24, bottom: 0 }, Reserved { top: 0, bottom: 24 }][rng.below(3) as usize];
            layout.reserve(reserved);
            format!("{reserved:?}")
        }
        (0..=4, target) | (_, target @ None) => {
            let fixed = (rng.side(area.0), rng.side(area.1));
            let limits = if rng.below(5) == 0 { Limits { min: fixed, max: fixed } } else { Limits::default() };
            let parent = target.filter(|_| rng.below(3) == 0);
            let new = NewWindow {
                id: *next,
                parent,
                limits,
                size: (rng.side(area.0), rng.side(area.1)),
                floating: rng.below(8) == 0,
                fullscreen: rng.below(8) == 0,
                maximized: rng.below(8) == 0,
            };
            let text = format!("insert {new:?}");
            layout.insert(new);
            live.push(*next);
            *next += 1;
            text
        }
        (5..=6, Some(id)) => {
            layout.remove(id);
            live.retain(|other| *other != id);
            format!("remove {id}")
        }
        (7, Some(id)) => {
            assert!(layout.focus_window(id));
            assert_eq!(layout.focus(), Some(id));
            format!("focus {id}")
        }
        (8, _) => {
            layout.focus_step(step);
            format!("focus {step:?}")
        }
        (9, _) => {
            layout.swap([Swap::Step(step), Swap::Master][rng.below(2) as usize]);
            "swap".into()
        }
        (10, _) => {
            let percent = rng.below(400) as i32 - 200;
            layout.resize_master(percent);
            layout.change_master_count(rng.below(5) as i32 - 2);
            format!("resize master {percent}")
        }
        (11, _) => {
            let arrangement = [Arrangement::Tile, Arrangement::Monocle, Arrangement::Floating][rng.below(3) as usize];
            layout.set_arrangement(arrangement);
            format!("{arrangement:?}")
        }
        (12, _) => {
            let index = rng.below(3) as usize;
            layout.show_workspace(index);
            format!("workspace {index}")
        }
        (13, Some(id)) => {
            let index = rng.below(3) as usize;
            layout.move_to_workspace(id, index);
            assert_eq!(layout.workspace_of(id), Some(index));
            format!("move {id} to workspace {index}")
        }
        (14, Some(id)) => {
            let on = rng.below(2) == 0;
            layout.set_fullscreen(id, on);
            assert_eq!(layout.is_fullscreen(id), on);
            format!("fullscreen {id} {on}")
        }
        (15, Some(id)) => {
            layout.toggle_floating(id);
            format!("toggle floating {id}")
        }
        (16, Some(id)) => {
            let (x, y) = (rng.below(4000) as i32 - 2000, rng.below(4000) as i32 - 2000);
            layout.move_float(id, x, y);
            format!("move {id} {x},{y}")
        }
        (17, Some(id)) => {
            layout.hold_opposite_edges(id, Edges { left: rng.below(2) == 0, top: rng.below(2) == 0, ..Edges::default() });
            let size = (rng.side(area.0), rng.side(area.1));
            layout.resize_float(id, size);
            layout.adopt_size(id, (rng.side(size.0), rng.side(size.1)));
            format!("resize {id} {size:?}")
        }
        (18, Some(id)) => {
            let on = rng.below(2) == 0;
            layout.set_maximized(id, on);
            format!("maximize {id} {on}")
        }
        (_, Some(id)) => {
            let parent = pick(rng, live).filter(|_| rng.below(4) != 0);
            let accepted = layout.set_parent(id, parent);
            if accepted {
                assert_eq!(layout.parent_of(id), parent);
            }
            format!("parent of {id} is {parent:?}: {accepted}")
        }
    }
}

#[test]
fn random_operations_keep_tiles_apart_and_focus_on_a_live_visible_window() {
    for (area, gap, border) in [((1920, 1080), 8, 2), ((1280, 800), 0, 0), ((300, 200), 13, 3), ((40, 30), 5, 4), ((1, 1), 9, 9), ((7680, 20), 1, 1)] {
        for seed in 0..40 {
            let mut rng = Lcg(seed * 7919 + 1);
            let mut layout = Layout::new(area, Style { gap, border, ..Style::default() });
            let mut live = Vec::new();
            let mut next = 1;
            let mut trail = Vec::new();
            for _ in 0..250 {
                trail.push(random_step(&mut layout, &mut live, &mut next, &mut rng));
                let recent = &trail[trail.len().saturating_sub(4)..];
                check(&layout, &live, &format!("area {area:?} seed {seed} step {} after {recent:?}", trail.len()));
            }
            for id in live.clone() {
                layout.remove(id);
                live.retain(|other| *other != id);
                check(&layout, &live, &format!("area {area:?} seed {seed} closing {id}"));
            }
            assert_eq!(layout.focus(), None);
        }
    }
}

fn plain(id: WindowId) -> NewWindow {
    NewWindow { id, parent: None, limits: Limits::default(), size: (100, 80), floating: false, fullscreen: false, maximized: false }
}

fn with_windows(count: WindowId, style: Style) -> Layout {
    let mut layout = Layout::new((1000, 600), style);
    for id in 1..=count {
        layout.insert(plain(id));
    }
    layout
}

fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect { x, y, width, height }
}

fn outers(layout: &Layout) -> Vec<(WindowId, Rect)> {
    layout.visible().iter().map(|placement| (placement.window, placement.outer())).collect()
}

#[test]
fn master_stack_fills_the_output_around_its_gaps() {
    let layout = with_windows(3, Style { gap: 10, border: 2, master_percent: 50, ..Style::default() });
    assert_eq!(outers(&layout), [
        (3, rect(10, 10, 485, 580)),
        (2, rect(505, 10, 485, 285)),
        (1, rect(505, 305, 485, 285)),
    ]);
    assert_eq!(layout.placement(3).unwrap().content, rect(12, 12, 481, 576));
    assert_eq!(outers(&with_windows(1, Style { gap: 10, ..Style::default() })), [(1, rect(10, 10, 980, 580))]);
}

#[test]
fn tiles_that_cannot_fit_fall_back_to_showing_the_focused_one() {
    let mut layout = with_windows(60, Style { gap: 4, border: 2, ..Style::default() });
    assert_eq!(outers(&layout), [(60, rect(0, 0, 1000, 600))]);
    layout.focus_window(17);
    assert_eq!(outers(&layout), [(17, rect(0, 0, 1000, 600))]);
}

#[test]
fn all_tag_families_keep_their_order_and_follow_their_parent() {
    let mut layout = with_windows(2, Style { tags: Some(5), ..Style::default() });
    layout.move_to_workspace(2, 4);
    layout.show_workspace(ALL);
    layout.insert(plain(3));
    layout.insert(NewWindow { parent: Some(3), ..plain(4) });
    assert_eq!(layout.workspace(ALL).windows, [4, 3, 2, 1]);
    assert_eq!(layout.placements().len(), 4);
    layout.resize_master(5);
    for index in 0..5 {
        layout.show_workspace(index);
        assert_eq!(layout.workspace(index).master_percent, 60);
        assert_eq!(layout.focus(), Some(4));
        assert_eq!(layout.placements().len(), 4);
    }
    layout.move_to_workspace(4, 1);
    assert_eq!(layout.focus(), Some(2));
    assert_eq!(layout.workspace(1).windows, [4, 3]);
    assert_eq!(layout.workspace(4).windows, [2]);
    layout.show_workspace(4);
    layout.previous();
    assert_eq!(layout.visible_workspace(), 3);
    layout.previous();
    assert_eq!(layout.visible_workspace(), 4);
    assert!(layout.focus_window(1));
    assert_eq!(layout.visible_workspace(), 0);
    layout.show_workspace(ALL);
    assert!(layout.focus_window(2));
    assert_eq!(layout.visible_workspace(), ALL);
    layout.previous();
    assert_eq!(layout.visible_workspace(), 0);
}

#[test]
fn each_workspace_keeps_its_own_arrangement_and_master_area() {
    let mut layout = with_windows(2, Style::default());
    layout.resize_master(10);
    layout.show_workspace(3);
    layout.set_arrangement(Arrangement::Monocle);
    layout.change_master_count(2);
    assert_eq!((layout.workspace(3).arrangement, layout.workspace(3).master_percent, layout.workspace(3).master_count), (Arrangement::Monocle, 55, 3));
    assert_eq!((layout.workspace(0).arrangement, layout.workspace(0).master_percent, layout.workspace(0).master_count), (Arrangement::Tile, 65, 1));
    assert_eq!(layout.focus(), None);
    layout.show_workspace(0);
    assert_eq!(layout.focus(), Some(2));
}

#[test]
fn swapping_moves_the_focused_tile_and_keeps_its_focus() {
    let mut layout = with_windows(3, Style::default());
    layout.focus_window(1);
    layout.swap(Swap::Master);
    assert_eq!(layout.workspace(0).windows, [1, 2, 3]);
    layout.swap(Swap::Step(Step::Previous));
    assert_eq!(layout.workspace(0).windows, [3, 2, 1]);
    assert_eq!(layout.focus(), Some(1));
}

#[test]
fn closing_the_focused_window_returns_to_the_one_focused_before_it() {
    let mut layout = with_windows(3, Style::default());
    layout.focus_window(1);
    layout.focus_window(3);
    layout.remove(3);
    assert_eq!(layout.focus(), Some(1));
}

#[test]
fn dialogs_float_centered_over_their_parent_and_follow_it_between_workspaces() {
    let mut layout = with_windows(2, Style { master_percent: 50, ..Style::default() });
    layout.insert(NewWindow { parent: Some(1), ..plain(9) });
    assert_eq!(layout.placement(9).unwrap().content, rect(700, 260, 100, 80));
    layout.focus_window(2);
    assert_eq!(layout.visible().last().unwrap().window, 9);
    layout.move_to_workspace(9, 4);
    assert_eq!((layout.workspace_of(1), layout.workspace_of(9), layout.workspace_of(2)), (Some(4), Some(4), Some(0)));
    assert!(!layout.set_parent(1, Some(9)), "a window cannot become its own ancestor");
    layout.remove(1);
    assert_eq!(layout.parent_of(9), None);
}

#[test]
fn a_dialog_wider_than_its_parent_is_inside_the_output() {
    let mut layout = with_windows(2, Style { master_percent: 50, border: 2, ..Style::default() });
    layout.reserve(Reserved { top: 30, bottom: 0 });
    let mut opened = |parent, size| {
        layout.insert(NewWindow { parent: Some(parent), size, ..plain(9) });
        let content = layout.placement(9).unwrap().content;
        layout.remove(9);
        content
    };
    assert_eq!(opened(2, (700, 200)), rect(2, 215, 700, 200), "over the left tile, with its border");
    assert_eq!(opened(1, (700, 200)), rect(298, 215, 700, 200), "over the right tile");
    assert_eq!(opened(1, (5000, 5000)), rect(2, 32, 996, 566));
}

#[test]
fn a_dialog_that_grows_stays_inside_unless_the_user_moved_it_over_an_edge() {
    let mut layout = with_windows(1, Style::default());
    layout.insert(NewWindow { parent: Some(1), ..plain(9) });
    layout.move_float(9, 800, 500);
    layout.adopt_size(9, (300, 200));
    assert_eq!(layout.placement(9).unwrap().content, rect(700, 400, 300, 200));
    layout.adopt_size(9, (1200, 100));
    assert_eq!(layout.placement(9).unwrap().content, rect(0, 400, 1200, 100), "its left edge can always be seen");
    layout.adopt_size(9, (300, 200));
    layout.move_float(9, 900, 400);
    layout.adopt_size(9, (320, 200));
    assert_eq!(layout.placement(9).unwrap().content, rect(900, 400, 320, 200));
}

#[test]
fn the_floating_window_focused_last_is_on_top_with_its_dialogs() {
    let mut layout = with_windows(1, Style::default());
    for (id, parent) in [(2, None), (3, None), (4, Some(2)), (5, Some(3))] {
        layout.insert(NewWindow { parent, floating: true, ..plain(id) });
    }
    let order = |layout: &Layout| layout.visible().iter().map(|placement| placement.window).collect::<Vec<_>>();
    for (focused, expected) in [(2, [1, 3, 5, 2, 4]), (3, [1, 2, 4, 3, 5]), (4, [1, 3, 5, 2, 4]), (1, [1, 3, 5, 2, 4])] {
        layout.focus_window(focused);
        assert_eq!(order(&layout), expected, "window {focused} has the focus");
    }
}

#[test]
fn fullscreen_hides_everything_but_its_dialogs_until_another_window_is_focused() {
    let mut layout = with_windows(3, Style { gap: 6, border: 2, ..Style::default() });
    layout.set_fullscreen(2, true);
    layout.insert(NewWindow { parent: Some(2), ..plain(8) });
    assert_eq!(layout.visible().iter().map(|placement| placement.window).collect::<Vec<_>>(), [2, 8]);
    assert_eq!(layout.placement(2).unwrap().outer(), rect(0, 0, 1000, 600));
    layout.focus_step(Step::Next);
    assert_eq!(layout.focus(), Some(2), "stepping stays among the windows that are shown");
    layout.focus_window(1);
    assert!(!layout.is_fullscreen(2));
    assert_eq!(layout.visible().len(), 4);
}

#[test]
fn resizing_from_the_left_and_top_holds_the_right_and_bottom_edges() {
    let mut layout = with_windows(1, Style::default());
    layout.float_at(1, rect(200, 150, 300, 200));
    layout.hold_opposite_edges(1, Edges { left: true, top: true, ..Edges::default() });
    layout.resize_float(1, (350, 180));
    assert_eq!(layout.placement(1).unwrap().content, rect(150, 170, 350, 180));
    assert_eq!(layout.float_shown(1, (345, 170)), rect(155, 180, 345, 170), "a client that rounds its size keeps the held corner");
    layout.adopt_size(1, (345, 170));
    assert_eq!(layout.placement(1).unwrap().content, rect(155, 180, 345, 170));
}

#[test]
fn client_limits_bound_floating_sizes() {
    let mut layout = with_windows(1, Style::default());
    layout.float_at(1, rect(10, 10, 300, 200));
    layout.set_limits(1, Limits { min: (120, 90), max: (400, 0) });
    layout.resize_float(1, (5, 5));
    assert_eq!(layout.placement(1).unwrap().content, rect(10, 10, 120, 90));
    layout.resize_float(1, (900, 550));
    assert_eq!(layout.placement(1).unwrap().content, rect(10, 10, 400, 550));
    assert!(!Limits { min: (10, 10), max: (5, 0) }.valid());
}

#[test]
fn reserved_rows_are_left_free_by_all_but_fullscreen_windows() {
    let mut layout = with_windows(2, Style { gap: 10, master_percent: 50, ..Style::default() });
    layout.reserve(Reserved { top: 40, bottom: 0 });
    assert_eq!(outers(&layout), [(2, rect(10, 50, 485, 540)), (1, rect(505, 50, 485, 540))]);
    layout.reserve(Reserved { top: 0, bottom: 40 });
    assert_eq!(outers(&layout), [(2, rect(10, 10, 485, 540)), (1, rect(505, 10, 485, 540))]);
    layout.set_arrangement(Arrangement::Monocle);
    assert_eq!(outers(&layout), [(2, rect(0, 0, 1000, 560))]);

    layout.reserve(Reserved { top: 40, bottom: 0 });
    layout.insert(NewWindow { floating: true, maximized: true, ..plain(7) });
    assert_eq!(layout.placement(7).unwrap().content, rect(0, 40, 1000, 560));
    layout.set_maximized(7, false);
    assert_eq!(layout.placement(7).unwrap().content, rect(450, 280, 100, 80));
    layout.set_fullscreen(7, true);
    assert_eq!(layout.placement(7).unwrap().content, rect(0, 0, 1000, 600));
}

#[test]
fn a_tile_that_fills_the_output_floats_smaller_so_that_the_next_tile_shows() {
    for style in [Style::default(), Style { gap: 8, border: 2, ..Style::default() }, Style { arrangement: Arrangement::Monocle, ..Style::default() }] {
        let mut layout = with_windows(1, style);
        layout.reserve(Reserved { top: 40, bottom: 0 });
        layout.toggle_floating(1);
        let floating = rect(125, 110, 750, 420);
        assert_eq!(layout.placement(1).unwrap().content, floating);
        layout.insert(plain(2));
        assert_eq!(layout.focus(), Some(2));
        assert!(!layout.hides_tiles(floating) && layout.hides_tiles(layout.placement(2).unwrap().content));
        layout.remove(2);
        for _ in 0..4 {
            layout.toggle_floating(1);
        }
        assert_eq!(layout.placement(1).unwrap().content, floating, "it does not get smaller each time");
        layout.move_to_workspace(1, 3);
        assert_eq!(layout.placement(1).unwrap().content, floating);
    }
}

#[test]
fn a_tile_beside_others_floats_where_it_is_unless_it_leaves_them_next_to_nothing() {
    let mut layout = with_windows(2, Style::default());
    layout.toggle_floating(2);
    assert_eq!(layout.placement(2).unwrap().content, rect(0, 0, 550, 600));
    layout.toggle_floating(2);
    layout.toggle_floating(1);
    assert_eq!(layout.placement(1).unwrap().content, rect(550, 0, 450, 600));

    let mut layout = with_windows(2, Style::default());
    layout.resize_master(40);
    layout.toggle_floating(2);
    assert_eq!(layout.placement(2).unwrap().content, rect(125, 75, 750, 450));
}

#[test]
fn a_full_tile_that_floats_keeps_its_clients_limits() {
    let floats_at = |limits| {
        let mut layout = with_windows(1, Style::default());
        layout.set_limits(1, limits);
        layout.toggle_floating(1);
        layout.placement(1).unwrap().content
    };
    assert_eq!(floats_at(Limits { min: (0, 0), max: (400, 0) }), rect(300, 75, 400, 450));
    assert_eq!(floats_at(Limits { min: (800, 500), max: (0, 0) }), rect(100, 50, 800, 500));
    assert_eq!(floats_at(Limits { min: (1200, 700), max: (0, 0) }), rect(0, 0, 1200, 700), "one that cannot be smaller floats all the same");
}

#[test]
fn a_full_tile_shrinks_around_the_point_it_is_held_by() {
    for (held, expected) in [((1, 1), (1, 1)), ((999, 599), (250, 150)), ((500, 300), (125, 75)), ((800, 20), (200, 5))] {
        let mut layout = with_windows(1, Style::default());
        let tile = layout.placement(1).unwrap().content;
        layout.float_from(1, tile, held);
        assert_eq!(layout.placement(1).unwrap().content, rect(expected.0, expected.1, 750, 450), "held at {held:?}");
    }
    let mut layout = with_windows(2, Style::default());
    let tile = layout.placement(2).unwrap().content;
    layout.float_from(2, tile, (100, 100));
    assert_eq!(layout.placement(2).unwrap().content, tile);
}

#[test]
fn a_maximized_or_fullscreen_tile_that_floats_does_not_cover_the_others() {
    let mut layout = with_windows(1, Style::default());
    layout.set_maximized(1, true);
    layout.toggle_floating(1);
    let placed = layout.placement(1).unwrap();
    assert_eq!((placed.kind, placed.content), (Kind::Floating, rect(125, 75, 750, 450)));
    layout.set_fullscreen(1, true);
    layout.set_fullscreen(1, false);
    assert_eq!(layout.placement(1).unwrap().content, rect(125, 75, 750, 450));

    let mut layout = with_windows(1, Style::default());
    layout.set_fullscreen(1, true);
    layout.toggle_floating(1);
    layout.set_fullscreen(1, false);
    assert!(!layout.hides_tiles(layout.placement(1).unwrap().content));
}

#[test]
#[cfg(feature = "physical")]
fn a_floating_window_is_made_smaller_on_an_output_that_it_would_cover() {
    let mut layout = with_windows(1, Style::default());
    layout.toggle_floating(1);
    layout.insert(NewWindow { parent: Some(1), size: (740, 440), ..plain(2) });
    layout.resize((900, 600));
    assert_eq!(layout.placement(1).unwrap().content, rect(125, 75, 750, 450), "it leaves enough of this one");
    layout.resize((760, 460));
    assert_eq!(layout.placement(1).unwrap().content, rect(95, 57, 570, 345));
    assert_eq!((layout.placement(2).unwrap().content.width, layout.placement(2).unwrap().content.height), (740, 440), "a dialog keeps its size");
    layout.resize((1000, 600));
    assert_eq!(layout.placement(1).unwrap().content, rect(95, 57, 570, 345));
}
