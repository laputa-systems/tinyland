use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, MetadataProvider};
use zeno::{Command, Mask, PathBuilder};

/// A color in the byte order of `wl_shm`'s xrgb8888 format.
pub type Color = [u8; 3];

/// The font file named on the command line.
pub struct Font(Vec<u8>);

impl Font {
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let font = FontRef::from_index(&bytes, 0).map_err(|error| format!("{}: {error}", path.display()))?;
        if font.charmap().map('a').and_then(|glyph| font.outline_glyphs().get(glyph)).is_none() {
            return Err(format!("{}: has no outlines for Latin letters", path.display()));
        }
        Ok(Font(bytes))
    }
}

#[derive(Default)]
struct Outline(Vec<Command>);

impl OutlinePen for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to((x, -y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to((x, -y));
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.0.quad_to((cx, -cy), (x, -y));
    }

    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        self.0.curve_to((ax, -ay), (bx, -by), (x, -y));
    }

    fn close(&mut self) {
        self.0.close();
    }
}

/// The size of the box that stands for a character the font lacks.
fn box_size(size: f32) -> (i32, i32) {
    ((size * 0.5) as i32, (size * 0.7) as i32)
}

const BOX_SPACING: i32 = 3;

pub struct Canvas {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

impl Canvas {
    pub fn new(width: i32, height: i32) -> Self {
        Canvas { width, height, pixels: vec![0; (width * height * 4) as usize] }
    }

    /// The width of a line of text, as `text` draws it.
    pub fn width_of(font: &Font, size: f32, text: &str) -> i32 {
        let Ok(face) = FontRef::from_index(&font.0, 0) else { return 0 };
        let (charmap, advances) = (face.charmap(), face.glyph_metrics(Size::new(size), LocationRef::default()));
        let width = |character| match charmap.map(character) {
            Some(glyph) => advances.advance_width(glyph).unwrap_or(0.0),
            None => (box_size(size).0 + BOX_SPACING) as f32,
        };
        text.chars().map(width).sum::<f32>().ceil() as i32
    }

    fn blend(&mut self, x: i32, y: i32, color: Color, coverage: u8) {
        if !(0..self.width).contains(&x) || !(0..self.height).contains(&y) {
            return;
        }
        let at = ((y * self.width + x) * 4) as usize;
        for (pixel, color) in self.pixels[at..at + 3].iter_mut().zip(color) {
            let (below, above, coverage) = (u32::from(*pixel), u32::from(color), u32::from(coverage));
            *pixel = ((below * (255 - coverage) + above * coverage + 127) / 255) as u8;
        }
    }

    pub fn fill(&mut self, (x, y, width, height): (i32, i32, i32, i32), color: Color) {
        for row in y..y + height {
            for column in x..x + width {
                self.blend(column, row, color, 255);
            }
        }
    }

    /// Draws one line of text centered on a height, up to the limit on the right, and returns where it ends.
    /// Characters are placed one after another; one the font lacks becomes a box.
    pub fn text(&mut self, font: &Font, size: f32, (x, middle, limit): (i32, i32, i32), text: &str, color: Color) -> i32 {
        let Ok(face) = FontRef::from_index(&font.0, 0) else { return x };
        let (scale, location) = (Size::new(size), LocationRef::default());
        let (charmap, outlines) = (face.charmap(), face.outline_glyphs());
        let metrics = face.metrics(scale, location);
        let advances = face.glyph_metrics(scale, location);
        let baseline = middle + ((metrics.ascent + metrics.descent) / 2.0).round() as i32;
        let mut at = x as f32;
        for character in text.chars() {
            let Some(glyph) = charmap.map(character) else {
                let (width, height) = box_size(size);
                if at as i32 + width + 2 > limit {
                    break;
                }
                self.outline_box((at as i32 + 1, baseline - height, width, height), color);
                at += (width + BOX_SPACING) as f32;
                continue;
            };
            let advance = advances.advance_width(glyph).unwrap_or(0.0);
            if at + advance > limit as f32 {
                break;
            }
            let mut outline = Outline::default();
            let drawn = outlines.get(glyph).is_some_and(|glyph| glyph.draw(DrawSettings::unhinted(scale, location), &mut outline).is_ok());
            if drawn {
                let (coverage, place) = Mask::new(&outline.0[..]).offset((at.fract(), 0.0)).render();
                for (index, coverage) in coverage.into_iter().enumerate().filter(|(_, coverage)| *coverage > 0) {
                    let (column, row) = (index as u32 % place.width, index as u32 / place.width);
                    self.blend(at as i32 + place.left + column as i32, baseline + place.top + row as i32, color, coverage);
                }
            }
            at += advance;
        }
        at.ceil() as i32
    }

    fn outline_box(&mut self, (x, y, width, height): (i32, i32, i32, i32), color: Color) {
        self.fill((x, y, width, 1), color);
        self.fill((x, y + height - 1, width, 1), color);
        self.fill((x, y, 1, height), color);
        self.fill((x + width - 1, y, 1, height), color);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn font() -> Font {
        let path = std::env::var_os("TINYLAND_TEST_FONT").expect("TINYLAND_TEST_FONT names DejaVuSans.ttf");
        Font::load(path.as_ref()).unwrap()
    }

    fn drawn(text: &str, limit: i32) -> (Canvas, i32) {
        let mut canvas = Canvas::new(200, 40);
        let end = canvas.text(&font(), 16.0, (10, 20, limit), text, [255; 3]);
        (canvas, end)
    }

    fn ink(canvas: &Canvas) -> Vec<(i32, i32)> {
        let lit = canvas.pixels.chunks_exact(4).enumerate().filter(|(_, pixel)| pixel[0] > 0);
        lit.map(|(index, _)| (index as i32 % canvas.width, index as i32 / canvas.width)).collect()
    }

    #[test]
    fn letters_have_their_own_shapes_and_stand_on_one_line() {
        let shapes: Vec<Vec<u8>> = ["l", "o", "p", "\u{e9}"].iter().map(|text| drawn(text, 200).0.pixels).collect();
        for (index, shape) in shapes.iter().enumerate() {
            assert!(shape.iter().any(|byte| *byte > 0));
            assert!(shapes[..index].iter().all(|other| other != shape));
        }
        let lowest = |text: &str| ink(&drawn(text, 200).0).iter().map(|(_, y)| *y).max().unwrap();
        assert_eq!(lowest("l"), lowest("H"));
        assert!(lowest("p") > lowest("H"));
        let (canvas, end) = drawn("Terminal", 200);
        assert!(ink(&canvas).iter().all(|(x, y)| (9..=end).contains(x) && (8..32).contains(y)));
    }

    #[test]
    fn a_character_the_font_lacks_is_a_box() {
        let (canvas, _) = drawn("\u{4e2d}", 200);
        let ink = ink(&canvas);
        let (left, right) = (ink.iter().map(|at| at.0).min().unwrap(), ink.iter().map(|at| at.0).max().unwrap());
        let (top, bottom) = (ink.iter().map(|at| at.1).min().unwrap(), ink.iter().map(|at| at.1).max().unwrap());
        assert!(right - left >= 6 && bottom - top >= 9);
        for x in left..=right {
            for y in top..=bottom {
                assert_eq!(ink.contains(&(x, y)), x == left || x == right || y == top || y == bottom);
            }
        }
        assert_eq!(drawn("\u{4e2d}", 200).0.pixels, drawn("\u{10ffff}", 200).0.pixels);
    }

    #[test]
    fn text_ends_at_its_limit() {
        for text in ["a long name that does not fit", "\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}"] {
            let (canvas, end) = drawn(text, 60);
            assert!(end <= 60 && ink(&canvas).iter().all(|(x, _)| *x < 60), "{text}");
        }
    }

    #[test]
    fn a_file_that_is_no_font_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("font");
        assert!(Font::load(&path).is_err());
        std::fs::write(&path, b"not a font").unwrap();
        assert!(Font::load(&path).is_err());
    }

    #[test]
    fn text_is_as_wide_as_it_is_drawn() {
        for text in ["", "l", "Volume 45%", "a \u{4e2d}\u{e9}"] {
            assert_eq!(10 + Canvas::width_of(&font(), 16.0, text), drawn(text, 200).1, "{text}");
        }
    }
}
