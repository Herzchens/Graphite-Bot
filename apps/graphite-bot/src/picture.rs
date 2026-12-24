//! Text as a PNG picture, for the Typing Race prompt (Spec §93.14): a picture cannot be selected
//! and copied.
//!
//! The font has no ơ, ư or double marks, and its own marks are too faint for a game that is lost
//! by one wrong tone, so Vietnamese letters are put together here from a bare letter and marks
//! drawn below.

use noto_sans_mono_bitmap::{FontWeight, RasterHeight, get_raster, get_raster_width};
use unicode_normalization::UnicodeNormalization;

const HEIGHT: RasterHeight = RasterHeight::Size32;
const WEIGHT: FontWeight = FontWeight::Regular;
/// Room above a letter for its marks, and below it for a dot.
const HEAD: usize = 14;
const FOOT: usize = 6;
const LINE: usize = HEAD + 32 + FOOT;
const MARGIN: usize = 14;
const COLUMNS: usize = 36;
/// Colours of Discord's dark theme, which also read well in the light one.
const PAPER: u8 = 0x2B;
const INK: u8 = 0xF2;

/// How much ink each pixel of one letter holds, row by row.
type Ink = Vec<Vec<u8>>;

const GRAVE: [&str; 6] = [
    "####    ", " ####   ", "  ####  ", "   #### ", "    ####", "     ###",
];
const ACUTE: [&str; 6] = [
    "    ####", "   #### ", "  ####  ", " ####   ", "####    ", "###     ",
];
const CIRCUMFLEX: [&str; 6] = [
    "    ##    ",
    "   ####   ",
    "  ######  ",
    " ###  ### ",
    "###    ###",
    "##      ##",
];
const TILDE: [&str; 5] = [
    "  ####    ##",
    " ####### ###",
    "############",
    "### ####### ",
    "##    ####  ",
];
const BREVE: [&str; 5] = [
    "##      ##",
    "###    ###",
    " ###  ### ",
    "  ######  ",
    "   ####   ",
];
const HOOK: [&str; 8] = [
    " ##### ", "#######", "##   ##", "    ###", "   ### ", "  ###  ", "  ##   ", "  ##   ",
];
const HORN: [&str; 7] = [
    "  ###", "  ###", "   ##", "   ##", " ####", "#### ", "###  ",
];
const DOT: [&str; 4] = [" ## ", "####", "####", " ## "];

fn width() -> usize {
    get_raster_width(WEIGHT, HEIGHT)
}

fn plain(letter: char) -> Option<Ink> {
    let raster = get_raster(letter, WEIGHT, HEIGHT)?;
    let mut ink = vec![vec![0; width()]; LINE];
    for (row, pixels) in raster.rows().enumerate() {
        ink[HEAD + row].copy_from_slice(pixels);
    }
    Some(ink)
}

/// First and last inked row.
fn rows(ink: &Ink) -> Option<(usize, usize)> {
    let inked = |row: &Vec<u8>| row.iter().any(|value| *value > 60);
    Some((ink.iter().position(inked)?, ink.iter().rposition(inked)?))
}

fn drawn(shape: &[&str]) -> Ink {
    shape
        .iter()
        .map(|row| {
            row.bytes()
                .map(|cell| if cell == b'#' { 255 } else { 0 })
                .collect()
        })
        .collect()
}

fn stamp(ink: &mut Ink, mark: &Ink, top: usize, left: usize) {
    for (row, line) in mark.iter().enumerate() {
        for (column, value) in line.iter().enumerate() {
            if let Some(pixel) = ink
                .get_mut(top + row)
                .and_then(|line| line.get_mut(left + column))
            {
                *pixel = (*pixel).max(*value);
            }
        }
    }
}

/// One letter with its marks, or `None` when it cannot be shown faithfully.
fn letter(composed: char) -> Option<Ink> {
    let mut parts = std::iter::once(composed).nfd();
    let base = parts.next()?;
    let marks: Vec<char> = parts.collect();
    let above = marks
        .iter()
        .any(|mark| !matches!(mark, '\u{323}' | '\u{31B}'));
    let mut ink = plain(if above && base == 'i' { 'ı' } else { base })?;
    let (mut top, bottom) = match rows(&ink) {
        Some(rows) => rows,
        None if marks.is_empty() => return Some(ink),
        None => return None,
    };
    for mark in marks {
        let shape = match mark {
            '\u{300}' => drawn(&GRAVE),
            '\u{301}' => drawn(&ACUTE),
            '\u{302}' => drawn(&CIRCUMFLEX),
            '\u{303}' => drawn(&TILDE),
            '\u{306}' => drawn(&BREVE),
            '\u{309}' => drawn(&HOOK),
            '\u{31B}' => {
                // Hangs on the upper right corner and adds no height.
                let left = width() - HORN[0].len();
                stamp(&mut ink, &drawn(&HORN), top.checked_sub(4)?, left);
                continue;
            }
            '\u{323}' => {
                // Below the line, also under the tail of y.
                let dot = drawn(&DOT);
                stamp(&mut ink, &dot, bottom + 3, (width() - DOT[0].len()) / 2);
                continue;
            }
            _ => return None,
        };
        let left = (width() - shape[0].len()) / 2;
        top = top.checked_sub(shape.len() + 2)?;
        stamp(&mut ink, &shape, top, left);
    }
    Some(ink)
}

fn wrapped(text: &str) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split(' ') {
        let line = lines.last_mut().expect("there is always a line");
        if line.is_empty() {
            line.push_str(word);
        } else if line.chars().count() + 1 + word.chars().count() <= COLUMNS {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(word.to_owned());
        }
    }
    lines
}

/// `text` as a PNG, or `None` when it holds a letter that cannot be drawn.
pub(crate) fn png_of(text: &str) -> Option<Vec<u8>> {
    let lines = wrapped(&text.nfc().collect::<String>());
    let columns = lines.iter().map(|line| line.chars().count()).max()?;
    let wide = columns * width() + 2 * MARGIN;
    let high = lines.len() * LINE + 2 * MARGIN;
    let mut pixels = vec![PAPER; wide * high];
    for (row, line) in lines.iter().enumerate() {
        for (column, composed) in line.chars().enumerate() {
            let left = MARGIN + column * width();
            for (y, values) in letter(composed)?.iter().enumerate() {
                let start = (MARGIN + row * LINE + y) * wide + left;
                for (pixel, value) in pixels[start..].iter_mut().zip(values) {
                    let shade = u32::from(INK - PAPER) * u32::from(*value) / 255;
                    *pixel = PAPER + u8::try_from(shade).ok()?;
                }
            }
        }
    }
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(
        &mut file,
        u32::try_from(wide).ok()?,
        u32::try_from(high).ok()?,
    );
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&pixels).ok()?;
    writer.finish().ok()?;
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIETNAMESE: &str = "aàáảãạăằắẳẵặâầấẩẫậbcdđeèéẻẽẹêềếểễệghiìíỉĩịklmnoòóỏõọôồốổỗộơờớởỡợ\
                              pqrstuùúủũụưừứửữựvxyỳýỷỹỵ";

    #[test]
    fn every_vietnamese_letter_is_drawn_and_looks_like_no_other() {
        let all: Vec<char> = VIETNAMESE
            .chars()
            .chain(VIETNAMESE.to_uppercase().chars())
            .collect();
        for (n, one) in all.iter().enumerate() {
            let ink = letter(*one).unwrap_or_else(|| panic!("{one} is not drawn"));
            for other in &all[..n] {
                let far: usize = ink
                    .iter()
                    .flatten()
                    .zip(letter(*other).unwrap().iter().flatten())
                    .filter(|(a, b)| a.abs_diff(**b) > 120)
                    .count();
                assert!(far >= 8, "{one} and {other} differ in {far} pixels only");
            }
        }
    }

    #[test]
    fn every_word_a_prompt_can_hold_is_drawable() {
        for word in graphite_content::words::common_english_words()
            .iter()
            .chain(graphite_content::words::vietnamese_words())
        {
            for composed in word.nfc() {
                assert!(letter(composed).is_some(), "{composed:?} of {word:?}");
            }
        }
    }

    #[test]
    fn a_picture_is_a_png_and_unknown_letters_are_refused() {
        let file = png_of("người Việt đã thưởng thức những món ăn ngon ở quê nhà, rồi về").unwrap();
        assert!(file.starts_with(b"\x89PNG\r\n\x1a\n"));
        if let Ok(path) = std::env::var("GRAPHITE_PICTURE_SAMPLE") {
            let all = VIETNAMESE.chars().collect::<Vec<_>>();
            let mut text: Vec<String> = all.chunks(12).map(|part| part.iter().collect()).collect();
            text.push(VIETNAMESE.to_uppercase().chars().take(40).collect());
            text.push("người Việt đã thưởng thức những món ăn ngon ở quê nhà rồi về".to_owned());
            std::fs::write(path, png_of(&text.join(" ")).unwrap()).unwrap();
        }
        assert!(png_of("日本").is_none());
        assert!(png_of("z\u{324}").is_none());
    }
}
