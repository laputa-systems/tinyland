use super::{catalog, preview, Browser, Edit, Kind, Mode};
use crate::canvas::{Canvas, Font};
use crate::view::{ACCENT, BACKGROUND, DIM, SELECTED, TEXT};

const TOP: i32 = 44;
const BOTTOM: i32 = 32;
const MARGIN: i32 = 12;

pub(super) struct Layout {
    pub columns: usize,
    pub rows: usize,
    width: i32,
    height: i32,
}

impl Layout {
    pub fn new((width, height): (i32, i32), grid: bool) -> Self {
        let wide = (width - MARGIN * 2).max(1);
        let tall = (height - TOP - BOTTOM).max(1);
        let (columns, rows) = if grid {
            ((wide / 156).clamp(1, 16), (tall / 120).clamp(1, 8))
        } else {
            (1, (tall / 30).max(1))
        };
        Self { columns: columns as usize, rows: rows as usize, width: wide / columns, height: tall / rows }
    }

    pub fn hit(&self, x: f64, y: f64) -> Option<usize> {
        if x < f64::from(MARGIN) || y < f64::from(TOP) { return None; }
        let col = ((x as i32 - MARGIN) / self.width) as usize;
        let row = ((y as i32 - TOP) / self.height) as usize;
        (col < self.columns && row < self.rows).then_some(row * self.columns + col)
    }

    fn first(&self, first: usize, selected: usize) -> usize {
        let row = selected / self.columns;
        (first / self.columns).clamp((row + 1).saturating_sub(self.rows), row) * self.columns
    }
}

impl Browser {
    pub(crate) fn draw(&mut self, font: &Font, size: (i32, i32)) -> Canvas {
        let (w, h) = size;
        let mut canvas = Canvas::new(w, h);
        for pixel in canvas.pixels.chunks_exact_mut(4) {
            pixel[..3].copy_from_slice(&BACKGROUND);
        }
        let line = |y| (MARGIN + 6, y, w - MARGIN);
        let folder = &mut self.folder;
        if let (Some(transform), Some(entry)) = (&self.preview, folder.current()) {
            match self.pictures.get(&entry.path, true) {
                Some(Ok(image)) => preview::paint(&mut canvas, image, (0, 0, w, h - BOTTOM), transform),
                Some(Err(error)) => { canvas.text(font, 15., line(h / 2), error, TEXT); }
                None => { canvas.text(font, 15., line(h / 2), "Loading…", DIM); }
            }
            canvas.text(font, 14., line(h - 16), &catalog::label(entry.path.as_os_str()), TEXT);
            return canvas;
        }

        let title = match self.mode {
            Mode::Browse if self.edit.is_some() => match self.edit.as_ref().unwrap() {
                Edit::Rename(_, name) => format!("Rename to   {name}_"),
                Edit::Working { .. } => "Copying…   Esc cancels".into(),
                Edit::Copy(_) => "Copy   v to paste   Esc cancels".into(),
                Edit::Cut(_) => "Move   v to paste   Esc cancels".into(),
            },
            Mode::Save => format!("Save   {}_", self.name),
            Mode::Directory => "Select folder".into(),
            Mode::Pick => "Open".into(),
            Mode::Multiple => format!("Open   {} marked", self.marks.len()),
            _ if !self.tabs.is_empty() => format!("{} tabs", self.tabs.len() + 1),
            _ => "view".into(),
        };
        let end = canvas.text(font, 16., line(TOP / 2), &title, ACCENT);
        canvas.text(font, 16., (end + 20, TOP / 2, w - MARGIN), &catalog::label(folder.directory.path.as_os_str()), TEXT);

        self.layout = Layout::new(size, self.grid);
        let layout = &self.layout;
        folder.first = layout.first(folder.first, folder.selected);
        let count = layout.rows * layout.columns;
        let visible = &folder.entries[folder.first..(folder.first + count).min(folder.entries.len())];
        if visible.is_empty() { canvas.text(font, 15., line(h / 2), "Empty directory", DIM); }
        for (i, entry) in visible.iter().enumerate() {
            let x = MARGIN + (i % layout.columns) as i32 * layout.width;
            let y = TOP + (i / layout.columns) as i32 * layout.height;
            let (width, height) = (layout.width, layout.height);
            let selected = i + folder.first == folder.selected;
            if selected { canvas.fill((x, y, width, height), SELECTED); }
            if self.marks.contains(&entry.path) { canvas.fill((x, y, 3, height), ACCENT); }
            let kind = match entry.kind {
                Kind::Directory => "DIR",
                Kind::Image => "IMG",
                Kind::Media => "PLAY",
                Kind::Other => "FILE",
            };
            let color = if entry.kind == Kind::Directory { ACCENT } else { DIM };
            let label = catalog::label(entry.path.file_name().expect("directory entry"));
            let limit = x + width - 8;
            if self.grid {
                let area = (x + 8, y + 6, width - 16, height - 35);
                match entry.kind {
                    _ if entry.kind == Kind::Image || self.pictures.can_preview(entry) => match self.pictures.get(&entry.path, false) {
                        Some(Ok(image)) => preview::paint(&mut canvas, image, area, &Default::default()),
                        Some(Err(_)) => { canvas.text(font, 13., (x + 10, y + height / 2, limit), "Unavailable", DIM); }
                        None => {}
                    }
                    Kind::Directory => {
                        let mid = x + width / 2;
                        let top = y + height / 2 - 27;
                        canvas.fill((mid - 25, top, 19, 5), ACCENT);
                        canvas.fill((mid - 25, top + 5, 50, 29), ACCENT);
                    }
                    _ => { canvas.text(font, 14., (x + width / 2 - 18, y + height / 2 - 10, limit), kind, color); }
                }
                canvas.text(font, 14., (x + 8, y + height - 16, limit), &label, TEXT);
            } else {
                let mid = y + height / 2;
                canvas.text(font, 12., (x + 10, mid, limit), kind, color);
                canvas.text(font, 15., (x + 66, mid, limit), &label, TEXT);
            }
        }
        let hint = match self.mode {
            Mode::Directory => "Space  choose current folder",
            Mode::Multiple => "Space  mark     Enter  accept",
            Mode::Pick => "Enter  open     Esc  cancel",
            Mode::Save => "Type a new name     Enter  accept",
            _ => "Enter open   Space preview   m drives   n rename   c copy   x cut   v paste   u undo",
        };
        let status = if self.notice.is_empty() {
            format!("{} / {}     {hint}", usize::from(!folder.entries.is_empty()) + folder.selected, folder.entries.len())
        } else { self.notice.clone() };
        canvas.text(font, 13., line(h - 16), &status, if self.notice.is_empty() { DIM } else { TEXT });
        canvas
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_survives_resize_and_only_visible_cells_are_hit() {
        for size in [(1, 1), (800, 560), (3840, 2160), (4096, 4096)] {
            let grid = Layout::new(size, true);
            assert!(grid.columns * grid.rows <= 128);
            let first = grid.first(0, 99_999);
            assert!(first <= 99_999 && first + grid.columns * grid.rows > 99_999);
            assert_eq!(grid.hit(0., 3.), None);
            assert_eq!(grid.hit(12., 44.), Some(0));
            assert_eq!(grid.hit(12., f64::from(TOP + grid.height * grid.rows as i32)), None);
        }
    }
}
