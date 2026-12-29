use crate::positioner::Rect;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) type WindowId = u64;

pub(crate) const WORKSPACES: usize = 9;
pub(crate) const MIN_MASTER_PERCENT: i32 = 5;
pub(crate) const MAX_MASTER_PERCENT: i32 = 95;
pub(crate) const MAX_MASTER_COUNT: i32 = 16;
/// One client can belong to a single tag or to the entire set.
pub(crate) const ALL: usize = usize::MAX;
const MIN_TILE_CONTENT: i32 = 16;
pub(crate) const MAX_FLOAT_SIDE: i32 = 16384;
const REACHABLE: i32 = 32;
/// How much of the free area, in percent of each side, a window has to take to hide the tiles below it.
const HIDES_PERCENT: i32 = 90;
/// What a tile that would hide the others is left with when it starts to float.
const FLOAT_PERCENT: i32 = 75;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Arrangement {
    Tile,
    Monocle,
    Floating,
}

impl Arrangement {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Tile => "tile",
            Self::Monocle => "monocle",
            Self::Floating => "floating",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        [Self::Tile, Self::Monocle, Self::Floating].into_iter().find(|arrangement| arrangement.name() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Next,
    Previous,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Swap {
    Step(Step),
    Master,
}

/// Client size bounds; a zero side of `max` is unbounded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Limits {
    pub min: (i32, i32),
    pub max: (i32, i32),
}

impl Limits {
    pub(crate) fn clamp(self, size: (i32, i32)) -> (i32, i32) {
        let side = |value: i32, min: i32, max: i32| {
            let value = if max > 0 { value.min(max) } else { value };
            value.max(min).max(1)
        };
        (side(size.0, self.min.0, self.max.0), side(size.1, self.min.1, self.max.1))
    }

    pub(crate) fn fixed(self) -> bool {
        self.max.0 > 0 && self.max.1 > 0 && self.min == self.max
    }

    pub(crate) fn valid(self) -> bool {
        (self.max.0 == 0 || self.min.0 <= self.max.0) && (self.max.1 == 0 || self.min.1 <= self.max.1)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Edges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Tiled,
    Floating,
    Maximized,
    Fullscreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Placement {
    pub window: WindowId,
    pub kind: Kind,
    pub content: Rect,
    pub border: i32,
}

impl Placement {
    pub(crate) fn outer(&self) -> Rect {
        grow(self.content, self.border)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct NewWindow {
    pub id: WindowId,
    pub parent: Option<WindowId>,
    pub limits: Limits,
    pub size: (i32, i32),
    pub floating: bool,
    pub fullscreen: bool,
    pub maximized: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Style {
    pub tags: Option<usize>,
    pub gap: i32,
    pub border: i32,
    pub arrangement: Arrangement,
    pub master_percent: i32,
    pub master_count: i32,
}

impl Default for Style {
    fn default() -> Self {
        Style { tags: None, gap: 0, border: 0, arrangement: Arrangement::Tile, master_percent: 55, master_count: 1 }
    }
}

#[derive(Clone, Debug)]
struct Window {
    workspace: usize,
    parent: Option<WindowId>,
    limits: Limits,
    floating: bool,
    fullscreen: bool,
    maximized: bool,
    float: Option<Rect>,
    /// Whether the right and bottom edges stay put when the floating size changes.
    anchor: (bool, bool),
}

#[derive(Clone, Debug)]
struct Workspace {
    alternate: Arrangement,
    arrangement: Arrangement,
    master_percent: i32,
    master_count: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceView {
    pub arrangement: Arrangement,
    pub master_percent: i32,
    pub master_count: i32,
    pub windows: Vec<WindowId>,
    pub focused: Option<WindowId>,
}

/// Rows along the top and the bottom of the output that windows leave free.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reserved {
    pub top: i32,
    pub bottom: i32,
}

#[derive(Clone, Debug)]
pub(crate) struct Layout {
    area: (i32, i32),
    reserved: Reserved,
    gap: i32,
    border: i32,
    visible: usize,
    previous: usize,
    tags: Option<usize>,
    order: Vec<WindowId>,
    history: Vec<WindowId>,
    workspaces: Vec<Workspace>,
    windows: BTreeMap<WindowId, Window>,
}

fn grow(rect: Rect, by: i32) -> Rect {
    Rect { x: rect.x - by, y: rect.y - by, width: rect.width + 2 * by, height: rect.height + 2 * by }
}

fn shrink(outer: Rect, border: i32) -> (Rect, i32) {
    let border = border.min((outer.width.min(outer.height) - 1) / 2).max(0);
    (grow(outer, -border), border)
}

fn split(start: i32, length: i32, count: i32, gap: i32) -> Vec<(i32, i32)> {
    let available = length - gap * (count - 1);
    let mut at = start;
    (0..count)
        .map(|index| {
            let size = available / count + i32::from(index < available % count);
            let slot = (at, size);
            at += size + gap;
            slot
        })
        .collect()
}

/// Master-stack tiles, or `None` when some tile would be smaller than `minimum`.
fn master_stack(area: (i32, i32), gap: i32, minimum: i32, percent: i32, masters: i32, count: i32) -> Option<Vec<Rect>> {
    let (width, height) = (area.0 - 2 * gap, area.1 - 2 * gap);
    let masters = masters.clamp(0, count);
    let stacked = count - masters;
    let columns = if stacked == 0 || masters == 0 {
        vec![(gap, width, count)]
    } else {
        let usable = width - gap;
        if usable < 2 * minimum {
            return None;
        }
        let master = (i64::from(usable) * i64::from(percent) / 100) as i32;
        let master = master.clamp(minimum, usable - minimum);
        vec![(gap, master, masters), (gap + master + gap, usable - master, stacked)]
    };
    let mut tiles = Vec::new();
    for (x, width, rows) in columns {
        if width < minimum || (height - gap * (rows - 1)) / rows < minimum {
            return None;
        }
        tiles.extend(split(gap, height, rows, gap).into_iter().map(|(y, height)| Rect { x, y, width, height }));
    }
    Some(tiles)
}

fn refit(rect: Rect, size: (i32, i32), anchor: (bool, bool)) -> Rect {
    Rect {
        x: if anchor.0 { rect.x + rect.width - size.0 } else { rect.x },
        y: if anchor.1 { rect.y + rect.height - size.1 } else { rect.y },
        width: size.0,
        height: size.1,
    }
}

/// Moves a window to where there is room for it. One that is too large keeps its left and upper edge.
fn inside(rect: Rect, room: Rect) -> Rect {
    let side = |at: i32, size: i32, start: i32, length: i32| at.min(start + length - size).max(start);
    Rect { x: side(rect.x, rect.width, room.x, room.width), y: side(rect.y, rect.height, room.y, room.height), ..rect }
}

impl Layout {
    pub(crate) fn new(area: (u32, u32), style: Style) -> Self {
        let workspace = Workspace {
            arrangement: style.arrangement,
            master_percent: style.master_percent,
            master_count: style.master_count,
            alternate: if style.arrangement == Arrangement::Tile { Arrangement::Floating } else { Arrangement::Tile },
        };
        Layout {
            area: (area.0 as i32, area.1 as i32),
            reserved: Reserved::default(),
            gap: style.gap,
            border: style.border,
            visible: 0,
            previous: 0,
            order: Vec::new(),
            history: Vec::new(),
            tags: style.tags,
            workspaces: vec![workspace; if style.tags.is_some() { 1 } else { WORKSPACES }],
            windows: BTreeMap::new(),
        }
    }

    /// Gives the windows another output. Those that float are moved into it, and made smaller if they would cover it.
    #[cfg(feature = "physical")]
    pub(crate) fn resize(&mut self, area: (u32, u32)) {
        self.area = (area.0 as i32, area.1 as i32);
        let room = self.room();
        for id in self.ids() {
            let window = &self.windows[&id];
            let Some(rect) = window.float.map(|rect| inside(rect, room)) else { continue };
            let covers = window.floating && window.parent.is_none() && self.hides_tiles(rect);
            let rect = if covers { self.uncovering(id, rect, None) } else { rect };
            self.edit(id, |window| window.float = Some(rect));
        }
    }

    pub(crate) fn reserve(&mut self, reserved: Reserved) {
        self.reserved = reserved;
    }

    pub(crate) fn visible_workspace(&self) -> usize {
        self.visible
    }

    pub(crate) fn count(&self) -> usize {
        self.tags.unwrap_or(WORKSPACES)
    }

    pub(crate) fn accepts(&self, index: usize) -> bool {
        index < self.count() || (index == ALL && self.tags.is_some())
    }

    fn settings(&self, index: usize) -> usize {
        if self.tags.is_some() { 0 } else { index }
    }

    fn on(&self, id: WindowId, index: usize) -> bool {
        let home = self.windows[&id].workspace;
        home == index || home == ALL || index == ALL
    }

    fn members(&self, index: usize) -> impl Iterator<Item = WindowId> + '_ {
        self.order.iter().copied().filter(move |id| self.on(*id, index))
    }

    fn focused_on(&self, index: usize) -> Option<WindowId> {
        self.history.iter().rev().copied().find(|id| self.on(*id, index))
    }

    pub(crate) fn workspace(&self, index: usize) -> WorkspaceView {
        let workspace = &self.workspaces[self.settings(index)];
        WorkspaceView {
            arrangement: workspace.arrangement,
            master_percent: workspace.master_percent,
            master_count: workspace.master_count,
            windows: self.members(index).collect(),
            focused: self.focused_on(index),
        }
    }

    pub(crate) fn ids(&self) -> Vec<WindowId> {
        self.windows.keys().copied().collect()
    }

    pub(crate) fn focus(&self) -> Option<WindowId> {
        self.focused_on(self.visible)
    }

    pub(crate) fn workspace_of(&self, id: WindowId) -> Option<usize> {
        self.windows.get(&id).map(|window| window.workspace)
    }

    pub(crate) fn parent_of(&self, id: WindowId) -> Option<WindowId> {
        self.windows.get(&id)?.parent
    }

    fn floats(&self, id: WindowId) -> bool {
        let window = &self.windows[&id];
        window.floating || window.parent.is_some() || self.workspaces[self.settings(window.workspace)].arrangement == Arrangement::Floating
    }

    fn descends(&self, id: WindowId, ancestor: WindowId) -> bool {
        let mut cursor = Some(id);
        while let Some(at) = cursor {
            if at == ancestor {
                return true;
            }
            cursor = self.windows[&at].parent;
        }
        false
    }

    fn root(&self, id: WindowId) -> (WindowId, usize) {
        let mut root = id;
        let mut depth = 0;
        while let Some(parent) = self.windows[&root].parent {
            root = parent;
            depth += 1;
        }
        (root, depth)
    }

    fn fullscreen_in(&self, workspace: usize) -> Option<WindowId> {
        self.members(workspace).find(|id| self.windows[id].fullscreen)
    }

    /// A fullscreen window keeps its workspace only while it or one of its dialogs has the focus.
    fn settle(&mut self, workspace: usize) {
        let focus = self.focused_on(workspace);
        let mut kept = None;
        let mut cursor = focus;
        while let Some(id) = cursor {
            if kept.is_none() && self.windows[&id].fullscreen {
                kept = Some(id);
            }
            cursor = self.windows[&id].parent;
        }
        for (&id, window) in &mut self.windows {
            if Some(id) != kept && (workspace == ALL || window.workspace == ALL || window.workspace == workspace) {
                window.fullscreen = false;
            }
        }
    }

    fn raise(&mut self, id: WindowId) {
        let workspace = self.windows[&id].workspace;
        let history = &mut self.history;
        history.retain(|other| *other != id);
        history.push(id);
        self.settle(if self.on(id, self.visible) { self.visible } else { workspace });
    }

    fn centered(&self, size: (i32, i32), over: Rect) -> Rect {
        let rect = Rect {
            x: over.x + (over.width - size.0) / 2,
            y: over.y + (over.height - size.1) / 2,
            width: size.0,
            height: size.1,
        };
        inside(rect, self.room())
    }

    /// Where a floating window can be with its border and hide nothing of itself.
    fn room(&self) -> Rect {
        let free = self.free();
        let (width, height) = (free.width - 2 * self.border, free.height - 2 * self.border);
        if width < 1 || height < 1 { free } else { Rect { x: free.x + self.border, y: free.y + self.border, width, height } }
    }

    fn output(&self) -> Rect {
        Rect { x: 0, y: 0, width: self.area.0, height: self.area.1 }
    }

    /// The part of the output that is not reserved.
    fn free(&self) -> Rect {
        let height = (self.area.1 - self.reserved.top - self.reserved.bottom).max(1);
        Rect { x: 0, y: self.reserved.top.min(self.area.1 - height), width: self.area.0, height }
    }

    fn reachable(&self, rect: Rect) -> Rect {
        let free = self.free();
        let side = |at: i32, size: i32, start: i32, length: i32| {
            let keep = REACHABLE.min(size).min(length);
            at.clamp(start + keep - size, start + length - keep)
        };
        Rect { x: side(rect.x, rect.width, free.x, free.width), y: side(rect.y, rect.height, free.y, free.height), ..rect }
    }

    fn float_size(&self, id: WindowId, size: (i32, i32)) -> (i32, i32) {
        let size = self.windows[&id].limits.clamp(size);
        (size.0.min(MAX_FLOAT_SIDE), size.1.min(MAX_FLOAT_SIDE))
    }

    /// Whether a floating window there leaves next to nothing of the tiles to see.
    fn hides_tiles(&self, content: Rect) -> bool {
        let (outer, free) = (grow(content, self.border), self.free());
        let most = |at: i32, size: i32, start: i32, length: i32| {
            let covered = (at + size).min(start + length) - at.max(start);
            i64::from(covered) * 100 >= i64::from(length) * i64::from(HIDES_PERCENT)
        };
        most(outer.x, outer.width, free.x, free.width) && most(outer.y, outer.height, free.y, free.height)
    }

    /// A smaller place for a window that hides the tiles: around the point the user holds it by, or else in the middle.
    fn uncovering(&self, id: WindowId, from: Rect, held: Option<(i32, i32)>) -> Rect {
        let free = self.free();
        let part = |side: i32| (i64::from(side) * i64::from(FLOAT_PERCENT) / 100) as i32;
        let size = self.float_size(id, (part(free.width), part(free.height)));
        let Some((x, y)) = held else { return self.centered(size, free) };
        let side = |held: i32, at: i32, before: i32, now: i32| {
            held - (i64::from(held - at) * i64::from(now) / i64::from(before.max(1))) as i32
        };
        Rect { x: side(x, from.x, from.width, size.0), y: side(y, from.y, from.height, size.1), width: size.0, height: size.1 }
    }

    fn float_rect(&self, id: WindowId) -> Rect {
        self.windows[&id].float.unwrap_or_else(|| {
            let free = self.free();
            let size = self.float_size(id, (free.width / 2, free.height / 2));
            self.centered(size, free)
        })
    }

    /// Opens a window on its parent's workspace, or on the visible one, and focuses it there.
    pub(crate) fn insert(&mut self, new: NewWindow) {
        let parent = new.parent.filter(|parent| self.windows.contains_key(parent));
        let workspace = parent.map_or(self.visible, |parent| self.windows[&parent].workspace);
        let over = parent.and_then(|parent| self.placement(parent)).map_or(self.free(), |placement| placement.content);
        let id = new.id;
        self.windows.insert(id, Window {
            workspace,
            parent,
            limits: new.limits,
            floating: new.floating || parent.is_some() || new.limits.fixed(),
            fullscreen: new.fullscreen,
            maximized: new.maximized,
            float: None,
            anchor: (false, false),
        });
        self.order.insert(0, id);
        if self.floats(id) {
            let room = self.room();
            let size = self.float_size(id, (new.size.0.min(room.width), new.size.1.min(room.height)));
            let rect = self.centered(size, over);
            self.edit(id, |window| window.float = Some(rect));
        }
        self.raise(id);
    }

    fn edit(&mut self, id: WindowId, change: impl FnOnce(&mut Window)) {
        if let Some(window) = self.windows.get_mut(&id) {
            change(window);
        }
    }

    pub(crate) fn remove(&mut self, id: WindowId) {
        let Some(window) = self.windows.remove(&id) else { return };
        for other in self.windows.values_mut().filter(|other| other.parent == Some(id)) {
            other.parent = window.parent;
        }
        self.order.retain(|other| *other != id);
        self.history.retain(|other| *other != id);
        self.settle(window.workspace);
    }

    /// Returns false, changing nothing, when the parent is the window itself or one of its descendants.
    pub(crate) fn set_parent(&mut self, id: WindowId, parent: Option<WindowId>) -> bool {
        if !self.windows.contains_key(&id) {
            return true;
        }
        let parent = parent.filter(|parent| self.windows.contains_key(parent));
        if parent.is_some_and(|parent| self.descends(parent, id)) {
            return false;
        }
        if parent.is_some() && !self.floats(id) {
            self.set_floating(id, true);
        }
        self.edit(id, |window| {
            window.parent = parent;
            window.floating |= parent.is_some();
        });
        if let Some(workspace) = parent.map(|parent| self.windows[&parent].workspace) {
            self.transfer(id, workspace);
        }
        self.settle(self.windows[&id].workspace);
        true
    }

    pub(crate) fn set_limits(&mut self, id: WindowId, limits: Limits) {
        self.edit(id, |window| window.limits = limits);
    }

    /// Focuses a window, showing its workspace. Returns false when there is no such window.
    pub(crate) fn focus_window(&mut self, id: WindowId) -> bool {
        let Some(workspace) = self.workspace_of(id) else { return false };
        if !self.on(id, self.visible) {
            self.show_workspace(workspace);
        }
        self.raise(id);
        true
    }

    pub(crate) fn focus_step(&mut self, step: Step) {
        let Some(focus) = self.focus() else { return };
        let fullscreen = self.fullscreen_in(self.visible);
        let cycle: Vec<WindowId> = self.members(self.visible)
            .filter(|id| fullscreen.is_none_or(|fullscreen| self.descends(*id, fullscreen)))
            .collect();
        if let Some(target) = neighbour(&cycle, focus, step) {
            self.raise(target);
        }
    }

    fn tiled(&self, workspace: usize) -> Vec<WindowId> {
        self.members(workspace).filter(|id| !self.floats(*id)).collect()
    }

    pub(crate) fn swap(&mut self, swap: Swap) {
        let Some(focus) = self.focus() else { return };
        let tiled = self.tiled(self.visible);
        let target = match swap {
            Swap::Step(step) => neighbour(&tiled, focus, step),
            Swap::Master if tiled.first() == Some(&focus) => neighbour(&tiled, focus, Step::Next),
            Swap::Master if tiled.contains(&focus) => tiled.first().copied(),
            Swap::Master => None,
        };
        let Some(target) = target else { return };
        let order = &mut self.order;
        let at = |id: WindowId| order.iter().position(|other| *other == id);
        if let (Some(a), Some(b)) = (at(focus), at(target)) {
            order.swap(a, b);
        }
    }

    pub(crate) fn resize_master(&mut self, percent: i32) {
        let index = self.settings(self.visible);
        let workspace = &mut self.workspaces[index];
        workspace.master_percent = workspace.master_percent.saturating_add(percent).clamp(MIN_MASTER_PERCENT, MAX_MASTER_PERCENT);
    }

    pub(crate) fn change_master_count(&mut self, change: i32) {
        let index = self.settings(self.visible);
        let workspace = &mut self.workspaces[index];
        workspace.master_count = workspace.master_count.saturating_add(change).clamp(0, MAX_MASTER_COUNT);
    }

    pub(crate) fn set_arrangement(&mut self, arrangement: Arrangement) {
        if arrangement == Arrangement::Floating {
            let placed: Vec<Placement> = self.arrange(self.visible);
            for id in self.tiled(self.visible) {
                let rect = placed.iter().find(|placement| placement.window == id && placement.kind == Kind::Tiled).map(|placement| placement.content);
                self.edit(id, |window| window.float = window.float.or(rect));
            }
        }
        let index = self.settings(self.visible);
        let workspace = &mut self.workspaces[index];
        if arrangement != workspace.arrangement {
            workspace.alternate = workspace.arrangement;
            workspace.arrangement = arrangement;
        }
    }

    pub(crate) fn toggle_layout(&mut self) {
        self.set_arrangement(self.workspaces[self.settings(self.visible)].alternate);
    }

    pub(crate) fn relative(&self, step: Step) -> usize {
        let first = if self.visible == ALL { 0 } else { self.visible };
        let delta = if step == Step::Next { 1 } else { self.count() - 1 };
        (first + delta) % self.count()
    }

    pub(crate) fn previous(&mut self) {
        self.show_workspace(self.previous);
    }

    pub(crate) fn show_workspace(&mut self, index: usize) {
        if index != self.visible && self.accepts(index) {
            self.previous = self.visible;
            self.visible = index;
            if let Some(id) = self.focus() {
                self.raise(id);
            }
        }
    }

    /// Moves a window to a workspace together with its parent and dialogs, without showing that workspace.
    pub(crate) fn move_to_workspace(&mut self, id: WindowId, index: usize) {
        if !self.accepts(index) || !self.windows.contains_key(&id) {
            return;
        }
        let (root, _) = self.root(id);
        self.transfer(root, index);
    }

    fn transfer(&mut self, root: WindowId, index: usize) {
        let from = self.windows[&root].workspace;
        if from == index {
            return;
        }
        let family: BTreeSet<WindowId> = self.windows.keys().copied().filter(|id| self.descends(*id, root)).collect();
        let take = |list: &mut Vec<WindowId>| -> Vec<WindowId> {
            let (moved, kept) = list.drain(..).partition(|id| family.contains(id));
            *list = kept;
            moved
        };
        if self.tags.is_none() {
            let order = take(&mut self.order);
            let history = take(&mut self.history);
            self.order.splice(0..0, order);
            self.history.extend(history);
        }
        for id in &family {
            self.edit(*id, |window| window.workspace = index);
        }
        self.settle(from);
        self.settle(index);
        if self.visible == ALL { self.settle(ALL); }
    }

    pub(crate) fn set_fullscreen(&mut self, id: WindowId, fullscreen: bool) {
        if !self.windows.contains_key(&id) {
            return;
        }
        self.edit(id, |window| window.fullscreen = fullscreen);
        if fullscreen {
            self.raise(id);
        }
    }

    pub(crate) fn set_maximized(&mut self, id: WindowId, maximized: bool) {
        self.edit(id, |window| window.maximized = maximized);
    }

    pub(crate) fn is_fullscreen(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|window| window.fullscreen)
    }

    pub(crate) fn is_floating(&self, id: WindowId) -> bool {
        self.windows.contains_key(&id) && self.floats(id)
    }

    /// Tiles a floating window, or floats a tiled one where it last floated or else where it is now, but smaller if it
    /// would hide the other tiles there. Dialogs always float.
    pub(crate) fn toggle_floating(&mut self, id: WindowId) {
        let Some(window) = self.windows.get(&id).filter(|window| window.parent.is_none()) else { return };
        let (floating, tile) = (!window.floating, !self.floats(id));
        self.set_floating(id, floating);
        if tile {
            let rect = self.float_rect(id);
            let rect = if self.hides_tiles(rect) { self.uncovering(id, rect, None) } else { rect };
            self.float_at(id, rect);
        }
    }

    fn set_floating(&mut self, id: WindowId, floating: bool) {
        let Some(window) = self.windows.get(&id) else { return };
        let rect = window.float.or_else(|| {
            self.arrange(if self.on(id, self.visible) { self.visible } else { window.workspace }).iter().find(|placement| placement.window == id && placement.kind == Kind::Tiled).map(|placement| placement.content)
        });
        self.edit(id, |window| {
            window.floating = floating;
            if floating {
                window.float = rect;
            }
        });
    }

    /// Floats a tile that the user takes hold of at a point to move it, there or smaller around that point.
    pub(crate) fn float_from(&mut self, id: WindowId, tile: Rect, held: (i32, i32)) {
        let rect = if self.hides_tiles(tile) { self.uncovering(id, tile, Some(held)) } else { tile };
        self.float_at(id, rect);
    }

    /// Floats a window in a place of its own, no longer maximized.
    pub(crate) fn float_at(&mut self, id: WindowId, rect: Rect) {
        self.edit(id, |window| {
            window.floating = true;
            window.maximized = false;
            window.float = Some(rect);
        });
    }

    pub(crate) fn move_float(&mut self, id: WindowId, x: i32, y: i32) {
        if !self.windows.contains_key(&id) {
            return;
        }
        let rect = self.reachable(Rect { x, y, ..self.float_rect(id) });
        self.edit(id, |window| {
            window.float = Some(rect);
            window.anchor = (false, false);
        });
    }

    /// Starts a resize that holds the edges opposite to the dragged ones.
    pub(crate) fn hold_opposite_edges(&mut self, id: WindowId, dragged: Edges) {
        self.edit(id, |window| window.anchor = (dragged.left, dragged.top));
    }

    pub(crate) fn resize_float(&mut self, id: WindowId, size: (i32, i32)) {
        if !self.windows.contains_key(&id) {
            return;
        }
        let size = self.float_size(id, size);
        let rect = refit(self.float_rect(id), size, self.windows[&id].anchor);
        self.edit(id, |window| window.float = Some(rect));
    }

    /// Where a floating window is shown while its client still has contents of another size.
    pub(crate) fn float_shown(&self, id: WindowId, size: (i32, i32)) -> Rect {
        self.reachable(refit(self.float_rect(id), size, self.windows[&id].anchor))
    }

    /// Takes the size a floating client chose for itself. A window that the user did not move over an edge stays inside.
    pub(crate) fn adopt_size(&mut self, id: WindowId, size: (i32, i32)) {
        if self.windows.contains_key(&id) {
            let (before, mut rect) = (self.float_rect(id), self.float_shown(id, size));
            if inside(before, self.room()) == before {
                rect = inside(rect, self.room());
            }
            self.edit(id, |window| window.float = Some(rect));
        }
    }

    /// Configure each client once, giving the current view precedence over a hidden tag.
    pub(crate) fn placements(&self) -> Vec<Placement> {
        let mut placements = self.arrange(self.visible);
        if self.visible != ALL {
            for index in (0..self.count()).filter(|index| *index != self.visible) {
                placements.extend(self.arrange(index).into_iter().filter(|p| !self.on(p.window, self.visible)));
            }
        }
        placements
    }

    pub(crate) fn placement(&self, id: WindowId) -> Option<Placement> {
        let home = self.workspace_of(id)?;
        self.arrange(if self.on(id, self.visible) { self.visible } else { home }).into_iter().find(|placement| placement.window == id)
    }

    /// Every window of a workspace where it is, or would be if nothing covered it, in layout order.
    pub(crate) fn arrange(&self, workspace: usize) -> Vec<Placement> {
        let tiled = self.tiled(workspace);
        let view = &self.workspaces[self.settings(workspace)];
        let minimum = MIN_TILE_CONTENT + 2 * self.border;
        let free = self.free();
        let tiles = match view.arrangement {
            Arrangement::Tile if !tiled.is_empty() => [self.gap, 0].into_iter().find_map(|gap| {
                master_stack((free.width, free.height), gap, minimum, view.master_percent, view.master_count, tiled.len() as i32)
            }),
            _ => None,
        };
        self.members(workspace)
            .map(|id| {
                let window = &self.windows[&id];
                let (kind, content, border) = if window.fullscreen {
                    (Kind::Fullscreen, self.output(), 0)
                } else if self.floats(id) && window.maximized {
                    (Kind::Maximized, free, 0)
                } else if self.floats(id) {
                    (Kind::Floating, self.float_rect(id), self.border)
                } else {
                    let slot = tiled.iter().position(|other| *other == id).unwrap_or(0);
                    let outer = tiles.as_ref().map_or(free, |tiles| Rect { y: free.y + tiles[slot].y, ..tiles[slot] });
                    let (content, border) = shrink(outer, self.border);
                    (Kind::Tiled, content, border)
                };
                Placement { window: id, kind, content, border }
            })
            .collect()
    }

    /// The windows shown on the visible workspace, bottom to top.
    pub(crate) fn visible(&self) -> Vec<Placement> {
        self.shown_on(self.visible)
    }

    /// The windows a workspace shows when it is on the output, bottom to top.
    pub(crate) fn shown_on(&self, index: usize) -> Vec<Placement> {
        let placed = self.arrange(index);
        let ranks: BTreeMap<WindowId, usize> = self.history.iter().enumerate().map(|(rank, id)| (*id, rank)).collect();
        let recency = |id: WindowId| ranks.get(&id).copied().unwrap_or(0);
        let fullscreen = self.fullscreen_in(index);
        let mut shown: Vec<Placement> = placed
            .iter()
            .copied()
            .filter(|placement| placement.kind == Kind::Tiled && fullscreen.is_none())
            .collect();
        let overlapping = shown.len() > 1 && shown[0].content == shown[1].content;
        if overlapping {
            shown.sort_by_key(|placement| recency(placement.window));
            shown.drain(..shown.len() - 1);
        }
        let mut above: Vec<Placement> = placed
            .iter()
            .copied()
            .filter(|placement| placement.kind != Kind::Tiled && fullscreen.is_none_or(|fullscreen| self.descends(placement.window, fullscreen)))
            .collect();
        let mut families: BTreeMap<WindowId, usize> = BTreeMap::new();
        for id in self.members(index) {
            let family = families.entry(self.root(id).0).or_default();
            *family = recency(id).max(*family);
        }
        above.sort_by_cached_key(|placement| {
            let (root, depth) = self.root(placement.window);
            (families[&root], depth, recency(placement.window))
        });
        shown.extend(above);
        shown
    }
}

fn neighbour(cycle: &[WindowId], from: WindowId, step: Step) -> Option<WindowId> {
    let at = cycle.iter().position(|id| *id == from)?;
    let next = match step {
        Step::Next => (at + 1) % cycle.len(),
        Step::Previous => (at + cycle.len() - 1) % cycle.len(),
    };
    (next != at).then(|| cycle[next])
}

#[cfg(test)]
mod tests;
