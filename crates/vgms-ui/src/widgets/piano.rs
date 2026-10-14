//! The piano strip: the notes the typing keyboard plays, each key printed with
//! the letter that plays it.
//!
//! The layout is the one trackers and FL Studio share. The bottom letter row is
//! an octave of white keys from C -- `Z X C V B N M` -- with the sharps on the
//! row above it, where a piano has them: `S D` over the gaps after C and D, `G
//! H J` after F, G and A. The top letter row is the same again an octave up --
//! `Q W E R T Y U`, sharps on the number row -- and both rows run on past B for
//! as far as the keyboard goes. So the strip is two octaves and a third, C to
//! E: twenty-nine keys.
//!
//! It is also played directly: a key sounds while the pointer is held on it,
//! and dragging across the strip runs along the notes.

use egui::{Color32, Key, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use crate::theme::Palette;
use crate::theme::paint::lerp_color;

/// How many keys the strip has: C up to the E two octaves and a third above.
pub(crate) const KEYS: u8 = 29;
/// A white key's footprint.
const WHITE: Vec2 = vec2(26.0, 58.0);
/// A black key's, hung from the top over the join between two white ones.
const BLACK: Vec2 = vec2(16.0, 36.0);
/// How many white keys the strip has.
const WHITE_KEYS: f32 = 17.0;

/// The letters of the keys, lowest note first: the bottom rows' twelve, then
/// the top rows' seventeen. Where both rows reach a note the top row's letter
/// is printed -- it is the one the row is known by.
const LETTERS: [&str; KEYS as usize] = [
    "Z", "S", "X", "D", "C", "V", "G", "B", "H", "N", "J", "M", "Q", "2", "W", "3", "E", "R", "5",
    "T", "6", "Y", "7", "U", "I", "9", "O", "0", "P",
];

/// Which key of the strip a keyboard key plays, counted in semitones from the
/// strip's first C, or `None` for a key that plays nothing.
pub(crate) fn key_semitone(key: Key) -> Option<u8> {
    Some(match key {
        // The bottom letter row and the sharps over it...
        Key::Z => 0,
        Key::S => 1,
        Key::X => 2,
        Key::D => 3,
        Key::C => 4,
        Key::V => 5,
        Key::G => 6,
        Key::B => 7,
        Key::H => 8,
        Key::N => 9,
        Key::J => 10,
        Key::M => 11,
        // ...running on into the next octave, where they meet the top row.
        Key::Comma => 12,
        Key::L => 13,
        Key::Period => 14,
        Key::Semicolon => 15,
        Key::Slash => 16,
        // The top letter row and the number row over it.
        Key::Q => 12,
        Key::Num2 => 13,
        Key::W => 14,
        Key::Num3 => 15,
        Key::E => 16,
        Key::R => 17,
        Key::Num5 => 18,
        Key::T => 19,
        Key::Num6 => 20,
        Key::Y => 21,
        Key::Num7 => 22,
        Key::U => 23,
        Key::I => 24,
        Key::Num9 => 25,
        Key::O => 26,
        Key::Num0 => 27,
        Key::P => 28,
        _ => return None,
    })
}

/// Whether `semitone` is one of the five black keys of its octave.
const fn is_black(semitone: u8) -> bool {
    matches!(semitone % 12, 1 | 3 | 6 | 8 | 10)
}

/// How many white keys lie below `semitone`.
fn whites_below(semitone: u8) -> f32 {
    f32::from((0..semitone).filter(|&below| !is_black(below)).count() as u8)
}

/// Where key `semitone` is drawn in a strip whose top-left corner is `origin`.
fn key_rect(origin: Pos2, semitone: u8) -> Rect {
    let x = origin.x + whites_below(semitone) * WHITE.x;
    if is_black(semitone) {
        // Centred on the join between the white keys either side of it.
        Rect::from_min_size(pos2(x - BLACK.x / 2.0, origin.y), BLACK)
    } else {
        Rect::from_min_size(pos2(x, origin.y), WHITE)
    }
}

/// The key under `pos`: the black ones first, since they lie over the white.
fn key_at(origin: Pos2, pos: Pos2) -> Option<u8> {
    let hit = |semitone: &u8| key_rect(origin, *semitone).contains(pos);
    (0..KEYS)
        .filter(|&semitone| is_black(semitone))
        .find(hit)
        .or_else(|| (0..KEYS).filter(|&semitone| !is_black(semitone)).find(hit))
}

/// The middle of key `semitone`'s face in a strip occupying `rect` -- where a
/// test presses to play it.
#[cfg(test)]
pub(crate) fn key_center(rect: Rect, semitone: u8) -> Pos2 {
    let key = key_rect(rect.min, semitone);
    // Low on a white key, clear of the black keys hanging over its top.
    pos2(key.center().x, key.bottom() - 10.0)
}

/// The strip's footprint.
pub(crate) fn size() -> Vec2 {
    vec2(WHITE_KEYS * WHITE.x, WHITE.y)
}

/// Draws the strip, with the keys in `lit` (semitones from its first C) lit.
/// Returns the [`Response`] and the key the pointer is being held on, if any.
/// `label` names the strip for accessibility and the headless tests.
pub(crate) fn show(
    ui: &mut Ui,
    palette: &Palette,
    lit: &[u8],
    label: &str,
) -> (Response, Option<u8>) {
    let (rect, response) = ui.allocate_exact_size(size(), Sense::click_and_drag());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Other, ui.is_enabled(), label));
    // Held on, not clicked: a note sounds for as long as the button is down,
    // and sliding along the strip runs along the notes.
    let pressed = (response.is_pointer_button_down_on()
        && ui.input(|input| input.pointer.primary_down()))
    .then(|| response.interact_pointer_pos())
    .flatten()
    .and_then(|pos| key_at(rect.min, pos));

    if ui.is_rect_visible(rect) {
        paint(ui, rect, palette, lit, pressed);
    }
    (response, pressed)
}

fn paint(ui: &Ui, rect: Rect, palette: &Palette, lit: &[u8], pressed: Option<u8>) {
    // Ivory and ebony whatever the case: a piano's keys are the one thing here
    // that a theme has no business recolouring.
    const IVORY: Color32 = Color32::from_rgb(0xEC, 0xEA, 0xE2);
    const EBONY: Color32 = Color32::from_rgb(0x1A, 0x1C, 0x1C);
    let edge = Stroke::new(1.0, Color32::from_rgb(0x0A, 0x0C, 0x0C));
    let font = egui::TextStyle::Body.resolve(ui.style());
    let painter = ui.painter();
    let down = |semitone: u8| lit.contains(&semitone) || pressed == Some(semitone);

    // White keys first, then the black ones over them.
    for black in [false, true] {
        for semitone in (0..KEYS).filter(|&semitone| is_black(semitone) == black) {
            let key = key_rect(rect.min, semitone);
            let (face, ink) = match (black, down(semitone)) {
                (_, true) => (
                    lerp_color(palette.latch_top, palette.latch_bottom, 0.5),
                    palette.latch_ink,
                ),
                (false, false) => (IVORY, Color32::from_rgb(0x50, 0x52, 0x52)),
                (true, false) => (EBONY, Color32::from_rgb(0xB8, 0xBC, 0xBC)),
            };
            painter.rect_filled(key, egui::CornerRadius::ZERO, face);
            painter.rect_stroke(key, egui::CornerRadius::ZERO, edge, StrokeKind::Inside);
            painter.text(
                pos2(key.center().x, key.bottom() - 2.0),
                egui::Align2::CENTER_BOTTOM,
                LETTERS[usize::from(semitone)],
                font.clone(),
                ink,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_letter_rows_are_white_keys_and_the_rows_over_them_the_sharps() {
        // QWERTYU is C D E F G A B...
        let top: Vec<u8> = [Key::Q, Key::W, Key::E, Key::R, Key::T, Key::Y, Key::U]
            .iter()
            .map(|&key| key_semitone(key).unwrap())
            .collect();
        assert_eq!(top, [12, 14, 16, 17, 19, 21, 23]);
        // ...and ZXCVBNM the same, an octave down.
        let bottom: Vec<u8> = [Key::Z, Key::X, Key::C, Key::V, Key::B, Key::N, Key::M]
            .iter()
            .map(|&key| key_semitone(key).unwrap())
            .collect();
        assert_eq!(bottom, [0, 2, 4, 5, 7, 9, 11]);
        for semitone in top.iter().chain(&bottom) {
            assert!(!is_black(*semitone));
        }
        // The number row and the home row are the sharps between them.
        for key in [
            Key::Num2,
            Key::Num3,
            Key::Num5,
            Key::Num6,
            Key::Num7,
            Key::Num9,
            Key::Num0,
            Key::S,
            Key::D,
            Key::G,
            Key::H,
            Key::J,
            Key::L,
            Key::Semicolon,
        ] {
            assert!(is_black(key_semitone(key).unwrap()), "{key:?}");
        }
        // There is no black key between E and F, or B and C: no sharp there.
        for key in [Key::Num1, Key::Num4, Key::Num8, Key::A, Key::F, Key::K] {
            assert_eq!(key_semitone(key), None, "{key:?}");
        }
    }

    #[test]
    fn the_bottom_row_runs_on_into_the_top_rows_octave() {
        assert_eq!(key_semitone(Key::Comma), key_semitone(Key::Q));
        assert_eq!(key_semitone(Key::Period), key_semitone(Key::W));
        assert_eq!(key_semitone(Key::Slash), key_semitone(Key::E));
        assert_eq!(key_semitone(Key::L), key_semitone(Key::Num2));
    }

    #[test]
    fn every_key_of_the_strip_is_reachable_and_lettered() {
        let mut reached = [false; KEYS as usize];
        for key in Key::ALL {
            if let Some(semitone) = key_semitone(*key) {
                assert!(semitone < KEYS);
                reached[usize::from(semitone)] = true;
            }
        }
        assert!(reached.iter().all(|&key| key), "{reached:?}");
        assert_eq!(LETTERS.len(), usize::from(KEYS));
        // The strip's last key is a white one, so its width is whole keys.
        assert!(!is_black(KEYS - 1));
        assert!((whites_below(KEYS - 1) + 1.0 - WHITE_KEYS).abs() < f32::EPSILON);
    }

    #[test]
    fn a_press_finds_the_key_under_it_black_over_white() {
        let origin = pos2(100.0, 50.0);
        let rect = Rect::from_min_size(origin, size());
        for semitone in 0..KEYS {
            assert_eq!(
                key_at(origin, key_center(rect, semitone)),
                Some(semitone),
                "key {semitone}"
            );
        }
        // High on the join between C and D is C sharp; low on it is one of them.
        let join = origin.x + WHITE.x;
        assert_eq!(key_at(origin, pos2(join, origin.y + 5.0)), Some(1));
        assert_eq!(key_at(origin, pos2(join - 1.0, origin.y + 50.0)), Some(0));
        assert_eq!(key_at(origin, pos2(join + 1.0, origin.y + 50.0)), Some(2));
        // Off the strip is no key.
        assert_eq!(key_at(origin, pos2(origin.x - 1.0, origin.y + 5.0)), None);
        assert_eq!(key_at(origin, rect.max + vec2(1.0, 0.0)), None);
    }
}
