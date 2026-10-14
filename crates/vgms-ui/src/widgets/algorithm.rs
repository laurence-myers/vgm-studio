//! The algorithm diagram: how a voice's operators are wired to each other and
//! to the output, drawn as the boxes-and-lines every FM synth prints on its lid.
//!
//! The chip holds the wiring as one connection bit per channel, so a
//! two-operator voice has two algorithms and a four-operator pair has four. The
//! bits mean nothing to look at -- "connection 1 on, connection 2 off" -- and
//! the picture means everything, so the picture is the control: a click steps
//! to the next algorithm, a right-click to the one before.
//!
//! Each row is a chain, read left to right, every operator modulating the one
//! after it; the last of a chain reaches the output rail if it is heard. An
//! operator that is heard is lit. Operator 1's feedback is a loop over its box,
//! drawn only while it has any.

use egui::{Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};
use vgms_core::opl_patch::{OplPatch, PatchField, PatchKind};

use crate::theme::Palette;
use crate::theme::bevel::{self, Bevel};

/// The diagram's footprint: room for a four-deep chain across and three chains
/// down, which is the most a four-operator voice makes of either.
pub(crate) const SIZE: Vec2 = vec2(128.0, 68.0);
/// An operator box's side.
const BOX: f32 = 16.0;
/// The run of line between two boxes of a chain.
const LINK: f32 = 10.0;
/// The distance from one chain's row to the next.
const ROW: f32 = 20.0;
/// The room right of the output rail, for the arrow that leaves it.
const RAIL_INSET: f32 = 16.0;

/// How many algorithms a voice of `kind` has: one per setting of its connection
/// bits, and none for the drums that read no connection register.
pub(crate) fn count(kind: PatchKind) -> u8 {
    match kind.feedback_channels(0) {
        [Some(_), Some(_)] => 4,
        [Some(_), None] => 2,
        _ => 0,
    }
}

/// Which algorithm `patch` is set to: its connection bits as a number, the
/// first channel's in bit 0 -- the numbering Furnace and the bank formats use.
pub(crate) fn index(patch: &OplPatch) -> u8 {
    patch.connection(0) | patch.connection(1) << 1
}

/// Sets `patch` to algorithm `index`.
fn set(patch: &mut OplPatch, index: u8) {
    patch.set(PatchField::Connection(0), index & 1);
    if count(patch.kind) == 4 {
        patch.set(PatchField::Connection(1), index >> 1);
    }
}

/// The chains `patch`'s operators form, each a run of operator indices in which
/// every one modulates the next. The chip's own table for a four-operator
/// voice; see [`OplPatch::carriers`].
fn chains(patch: &OplPatch) -> &'static [&'static [usize]] {
    match (count(patch.kind), index(patch)) {
        (4, 0) => &[&[0, 1, 2, 3]],
        (4, 1) => &[&[0], &[1, 2, 3]],
        (4, 2) => &[&[0, 1], &[2, 3]],
        (4, _) => &[&[0], &[1, 2], &[3]],
        (2, 0) => &[&[0, 1]],
        (2, _) => &[&[0], &[1]],
        _ => &[&[0]],
    }
}

/// Draws the diagram for `patch` and steps its algorithm on a click. `flagged`
/// rings the display in the meter's red, for a wiring the song itself changes.
/// Reports as a slider named `label`, so the headless tests can read which
/// algorithm is set. Returns the [`Response`]; `response.changed()` is true on
/// the frame the algorithm changed.
pub(crate) fn show(
    ui: &mut Ui,
    palette: &Palette,
    patch: &mut OplPatch,
    label: &str,
    flagged: bool,
) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(SIZE, Sense::click());
    let algorithms = count(patch.kind);
    if algorithms > 0 {
        let step = if response.clicked() {
            1
        } else if response.secondary_clicked() {
            algorithms - 1
        } else {
            0
        };
        if step != 0 {
            set(patch, (index(patch) + step) % algorithms);
            response.mark_changed();
        }
    }
    let current = index(patch);
    response.widget_info(|| egui::WidgetInfo::slider(ui.is_enabled(), f64::from(current), label));
    if ui.is_rect_visible(rect) {
        paint(ui, rect, palette, patch, flagged);
    }
    response
}

fn paint(ui: &Ui, rect: Rect, palette: &Palette, patch: &OplPatch, flagged: bool) {
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::ZERO, palette.wf_bg);

    let chains = chains(patch);
    let heard = patch.carriers();
    let wire = Stroke::new(1.0, palette.data_label);
    let lit = Stroke::new(1.0, palette.data_text);
    let font = egui::TextStyle::Body.resolve(ui.style());

    // The whole figure -- the longest chain, the rail and the way out -- is
    // centred, so a two-operator voice does not huddle against the right edge.
    let longest = chains.iter().map(|chain| chain.len()).max().unwrap_or(1) as f32;
    let figure = longest * (BOX + LINK) + RAIL_INSET;
    let rail = (rect.center().x + figure / 2.0 - RAIL_INSET).round();
    let exit = rail + RAIL_INSET - 4.0;
    let first_row = rect.center().y - ROW * (chains.len() as f32 - 1.0) / 2.0;
    // The rows whose chain reaches the rail, to know how tall to draw it.
    let mut rail_rows: Vec<f32> = Vec::new();
    for (row, chain) in chains.iter().enumerate() {
        let y = (first_row + ROW * row as f32).round() + 0.5;
        // Chains end at the rail, so the last operators of every chain line up
        // under each other -- they are what the rail collects.
        let mut right = rail - LINK;
        for (place, &op) in chain.iter().rev().enumerate() {
            let cell = Rect::from_min_size(pos2(right - BOX, y - BOX / 2.0), Vec2::splat(BOX));
            let last = place == 0;
            let sounds = last && heard[op];
            if last {
                if sounds {
                    painter.hline(cell.right()..=rail, y, lit);
                    rail_rows.push(y);
                }
            } else {
                painter.hline(cell.right()..=cell.right() + LINK, y, wire);
            }
            let (fill, ink, edge) = if sounds {
                (palette.data_stripe, palette.data_text, lit)
            } else {
                (palette.wf_bg, palette.data_label, wire)
            };
            painter.rect_filled(cell, egui::CornerRadius::ZERO, fill);
            painter.rect_stroke(cell, egui::CornerRadius::ZERO, edge, StrokeKind::Inside);
            painter.text(
                cell.center(),
                egui::Align2::CENTER_CENTER,
                (op + 1).to_string(),
                font.clone(),
                ink,
            );
            // Operator 1 feeds itself: a loop out of its top and back in.
            if op == 0 && patch.feedback() > 0 {
                let top = cell.top() - 3.0;
                let loop_points: Vec<Pos2> = vec![
                    pos2(cell.right() - 3.5, cell.top()),
                    pos2(cell.right() - 3.5, top + 0.5),
                    pos2(cell.left() + 3.5, top + 0.5),
                    pos2(cell.left() + 3.5, cell.top()),
                ];
                painter.add(egui::Shape::line(loop_points, wire));
            }
            right = cell.left() - LINK;
        }
    }

    // The rail gathers the chains that are heard, and leaves by the right.
    if let (Some(&top), Some(&bottom)) = (rail_rows.first(), rail_rows.last()) {
        painter.vline(rail + 0.5, top..=bottom, lit);
        let out = ((top + bottom) / 2.0).round() + 0.5;
        let tip = exit;
        painter.hline(rail..=tip, out, lit);
        painter.add(egui::Shape::convex_polygon(
            vec![
                pos2(tip, out),
                pos2(tip - 4.0, out - 3.0),
                pos2(tip - 4.0, out + 3.0),
            ],
            palette.data_text,
            Stroke::NONE,
        ));
    }

    bevel::paint_bevel(painter, rect, palette, Bevel::Sunken);
    if flagged {
        painter.rect_stroke(
            rect.shrink(1.0),
            egui::CornerRadius::ZERO,
            Stroke::new(1.0, palette.meter_high),
            StrokeKind::Inside,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vgms_core::opl_patch::DrumKind;

    #[test]
    fn a_voice_has_one_algorithm_per_setting_of_its_connection_bits() {
        assert_eq!(count(PatchKind::TwoOp), 2);
        assert_eq!(count(PatchKind::FourOp), 4);
        assert_eq!(count(PatchKind::Drum(DrumKind::BassDrum)), 2);
        assert_eq!(count(PatchKind::Drum(DrumKind::Snare)), 0);
    }

    #[test]
    fn stepping_visits_every_algorithm_and_comes_back() {
        for kind in [PatchKind::TwoOp, PatchKind::FourOp] {
            let mut patch = OplPatch::blank(kind);
            let mut seen = Vec::new();
            for _ in 0..count(kind) {
                seen.push(index(&patch));
                let next = (index(&patch) + 1) % count(kind);
                set(&mut patch, next);
            }
            assert_eq!(seen, (0..count(kind)).collect::<Vec<_>>());
            assert_eq!(index(&patch), 0, "{kind:?} wraps");
        }
    }

    /// The diagram and the patch must agree about who is heard: the last
    /// operator of every chain is a carrier, and nobody else is.
    #[test]
    fn the_chains_end_on_exactly_the_carriers() {
        for kind in [PatchKind::TwoOp, PatchKind::FourOp] {
            for algorithm in 0..count(kind) {
                let mut patch = OplPatch::blank(kind);
                set(&mut patch, algorithm);
                let mut ends = [false; 4];
                let mut drawn = 0;
                for chain in chains(&patch) {
                    ends[chain[chain.len() - 1]] = true;
                    drawn += chain.len();
                }
                assert_eq!(ends, patch.carriers(), "{kind:?} algorithm {algorithm}");
                assert_eq!(drawn, kind.operator_count(), "every operator is drawn once");
            }
        }
    }

    /// Rhythm mode routes only the bass drum's carrier out; with the connection
    /// bit set its modulator is a chain of its own that reaches nothing.
    #[test]
    fn a_bass_drums_modulator_is_drawn_but_never_heard() {
        let mut patch = OplPatch::blank(PatchKind::Drum(DrumKind::BassDrum));
        set(&mut patch, 1);
        assert_eq!(chains(&patch).len(), 2);
        assert_eq!(patch.carriers(), [false, true, false, false]);
    }
}
