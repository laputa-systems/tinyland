use crate::canvas::{Canvas, Color, Font};
use crate::menu::{Menu, ROWS};

pub const WIDTH: i32 = 520;
pub const HEIGHT: i32 = FIELD + ROWS as i32 * ROW + MARGIN;

const FIELD: i32 = 48;
pub const ROW: i32 = 34;
const MARGIN: i32 = 8;
const INDENT: i32 = 18;
const TEXT_SIZE: f32 = 17.0;

pub const BACKGROUND: Color = [0x20, 0x1c, 0x1a];
pub const TEXT: Color = [0xe9, 0xde, 0xd8];
pub const DIM: Color = [0x9a, 0x88, 0x7a];
pub const ACCENT: Color = [0xc1, 0xa1, 0x81];
pub const SELECTED: Color = [0x52, 0x42, 0x3b];

pub fn draw(menu: &Menu, font: &Font) -> Canvas {
    let mut canvas = Canvas::new(WIDTH, HEIGHT);
    canvas.fill((0, 0, WIDTH, HEIGHT), BACKGROUND);
    let line = |y: i32| (INDENT, y, WIDTH - INDENT);
    let caret = if menu.query.is_empty() {
        canvas.text(font, TEXT_SIZE, line(FIELD / 2), "Type to search", DIM);
        INDENT - 3
    } else {
        canvas.text(font, TEXT_SIZE, line(FIELD / 2), &menu.query, TEXT) + 1
    };
    canvas.fill((caret, FIELD / 2 - 11, 2, 22), ACCENT);
    canvas.fill((0, FIELD - 5, WIDTH, 1), SELECTED);
    let mut empty = true;
    for (index, (name, selected)) in menu.rows().enumerate() {
        let top = FIELD + index as i32 * ROW;
        if selected {
            canvas.fill((MARGIN, top, WIDTH - 2 * MARGIN, ROW), SELECTED);
        }
        canvas.text(font, TEXT_SIZE, line(top + ROW / 2), name, TEXT);
        empty = false;
    }
    if empty {
        canvas.text(font, TEXT_SIZE, line(FIELD + ROW / 2), "Nothing found", DIM);
    }
    if let Some(notice) = &menu.notice {
        let top = HEIGHT - MARGIN - ROW;
        canvas.fill((0, top, WIDTH, HEIGHT - top), BACKGROUND);
        canvas.text(font, TEXT_SIZE, line(top + ROW / 2), notice, ACCENT);
    }
    canvas
}

/// The row of the list at a place in the window.
pub fn row_at(x: f64, y: f64) -> Option<usize> {
    let (x, y) = (x.floor() as i32, y.floor() as i32 - FIELD);
    let inside = (MARGIN..WIDTH - MARGIN).contains(&x) && (0..ROWS as i32 * ROW).contains(&y);
    inside.then_some((y / ROW) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entries::Entry;

    #[test]
    fn the_row_under_the_pointer_is_the_one_drawn_there() {
        let font = crate::canvas::tests::font();
        let mut menu = Menu::new(["one", "two", "three"].map(|name| Entry { name: name.into(), command: Vec::new() }).to_vec());
        for row in 0..3 {
            assert!(menu.point(row));
            let canvas = draw(&menu, &font);
            for y in 0..HEIGHT {
                let at = ((y * WIDTH + MARGIN) * 4) as usize;
                let highlighted = canvas.pixels[at..at + 3] == SELECTED && y != FIELD - 5;
                assert_eq!(highlighted, row_at(f64::from(MARGIN), f64::from(y)) == Some(row), "row {row} at {y}");
            }
        }
        assert_eq!((row_at(-1.0, 60.0), row_at(f64::from(WIDTH), 60.0), row_at(20.0, 10.0), row_at(20.0, f64::from(HEIGHT))), (None, None, None, None));
    }
}
