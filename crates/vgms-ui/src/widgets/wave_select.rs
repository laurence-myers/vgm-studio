//! The waveform selector: an operator's waveform drawn as one period of what it
//! plays, in a cell the size of a knob's so it sits in a row of them.
//!
//! A waveform is a choice, not a quantity, so it gets a picture rather than a
//! dial: nobody remembers that 5 is the rectified sine at double speed, and
//! everybody recognises its shape. Click steps to the next, right-click to the
//! one before, and the wheel does either.

use egui::{Pos2, Rect, Response, Sense, Shape, Stroke, Ui, pos2};

use super::pan_knob::VALUE_CELL;
use crate::theme::Palette;
use crate::theme::bevel::{self, Bevel};

/// The display window's size, inside a [`VALUE_CELL`].
const WINDOW: egui::Vec2 = egui::vec2(36.0, 26.0);
/// The text rows above and below the window: the DOS font's height.
const TEXT_ROW: f32 = 16.0;
/// How many points one period is drawn with.
const RESOLUTION: usize = 48;
/// Points of wheel travel per waveform: one mouse notch.
const WHEEL_POINTS: f32 = 50.0;

/// What the chip's waveform `index` plays at `phase` (`0..1`, one period), as
/// `-1..=1`. The eight shapes of a YMF262; a YM3812 has the first four.
fn sample(index: u8, phase: f32) -> f32 {
    use core::f32::consts::TAU;
    let sine = (phase * TAU).sin();
    let first_half = phase < 0.5;
    match index & 0x07 {
        0 => sine,
        // The negative half cut off.
        1 => sine.max(0.0),
        // Rectified.
        2 => sine.abs(),
        // Rectified, and only the rising quarter of each half.
        3 => {
            if phase.rem_euclid(0.5) < 0.25 {
                sine.abs()
            } else {
                0.0
            }
        }
        // A whole sine in the first half of the period, silence in the second.
        4 => {
            if first_half {
                (phase * 2.0 * TAU).sin()
            } else {
                0.0
            }
        }
        5 => {
            if first_half {
                (phase * 2.0 * TAU).sin().abs()
            } else {
                0.0
            }
        }
        6 => {
            if first_half {
                1.0
            } else {
                -1.0
            }
        }
        // The "derived square": an exponential falling from the top, then one
        // rising from the bottom -- a sawtooth with a sag in it.
        _ => {
            if first_half {
                (-12.0 * phase).exp()
            } else {
                -(-12.0 * (1.0 - phase)).exp()
            }
        }
    }
}

/// One period of waveform `index`, laid across `rect`.
fn polyline(index: u8, rect: Rect) -> Vec<Pos2> {
    (0..=RESOLUTION)
        .map(|step| {
            // Stop a hair short of the period's end, so the square's last point
            // is still its low half rather than the next period's high one.
            let phase = (step as f32 / RESOLUTION as f32).min(0.999);
            pos2(
                rect.left() + rect.width() * step as f32 / RESOLUTION as f32,
                rect.center().y - sample(index, phase) * rect.height() / 2.0,
            )
        })
        .collect()
}

/// Draws the selector for `value`, one of `0..=max`. `caption` is printed over
/// it and `label` names it for accessibility and the headless tests; `flagged`
/// draws the wave in the meter's red, as a flagged knob's readout is. Returns
/// the [`Response`];
/// `response.changed()` is true on the frame the waveform changed.
pub(crate) fn show(
    ui: &mut Ui,
    palette: &Palette,
    value: &mut u8,
    max: u8,
    caption: &str,
    label: &str,
    flagged: bool,
) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(VALUE_CELL, Sense::click());
    let count = i16::from(max) + 1;
    let mut step = 0i16;
    if response.clicked() {
        step = 1;
    } else if response.secondary_clicked() {
        step = -1;
    } else if response.hovered() {
        // Taken, as the knobs take it: the dialog under this scrolls.
        let scroll = ui.input_mut(|i| core::mem::take(&mut i.smooth_scroll_delta.y));
        if scroll != 0.0 {
            let wheel = response.id.with("wheel");
            let total = ui.data_mut(|d| d.get_temp::<f32>(wheel).unwrap_or(0.0)) + scroll;
            let whole = (total / WHEEL_POINTS).trunc();
            ui.data_mut(|d| d.insert_temp(wheel, total - whole * WHEEL_POINTS));
            step = whole as i16;
        }
    }
    if step != 0 {
        *value = (i16::from((*value).min(max)) + step).rem_euclid(count) as u8;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::slider(ui.is_enabled(), f64::from(*value), label));

    if ui.is_rect_visible(rect) {
        let font = egui::TextStyle::Body.resolve(ui.style());
        let painter = ui.painter();
        painter.text(
            pos2(rect.center().x, rect.top()),
            egui::Align2::CENTER_TOP,
            caption,
            font.clone(),
            palette.label,
        );
        let window = Rect::from_center_size(
            pos2(rect.center().x, rect.top() + TEXT_ROW + WINDOW.y / 2.0),
            WINDOW,
        );
        painter.rect_filled(window, egui::CornerRadius::ZERO, palette.wf_bg);
        let ink = if flagged {
            palette.meter_high
        } else {
            palette.wf_wave
        };
        painter.add(Shape::line(
            polyline(*value, window.shrink2(egui::vec2(4.0, 5.0))),
            Stroke::new(1.5, ink),
        ));
        bevel::paint_bevel(painter, window, palette, Bevel::Sunken);
        painter.text(
            pos2(rect.center().x, window.bottom() + 2.0 + TEXT_ROW / 2.0),
            egui::Align2::CENTER_CENTER,
            value.to_string(),
            font,
            palette.label,
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_waveform_stays_in_range() {
        for index in 0..8 {
            for step in 0..200 {
                let value = sample(index, step as f32 / 200.0);
                assert!((-1.0..=1.0).contains(&value), "waveform {index} at {step}");
            }
        }
    }

    #[test]
    fn the_shapes_are_the_chips() {
        // The plain sine swings both ways; the half and the rectified do not.
        assert!(sample(0, 0.75) < -0.99);
        assert!(sample(1, 0.75).abs() < 1e-6);
        assert!(sample(2, 0.75) > 0.99);
        // The pulse sine is silent in the falling quarter of each half.
        assert!(sample(3, 0.125) > 0.5);
        assert!(sample(3, 0.375).abs() < 1e-6);
        assert!(sample(3, 0.625) > 0.5);
        // The alternating pair play a whole period in the first half only.
        assert!(sample(4, 0.375) < -0.99);
        assert!(sample(5, 0.375) > 0.99);
        assert!(sample(4, 0.75).abs() < 1e-6 && sample(5, 0.75).abs() < 1e-6);
        // The square is flat either side; its derived cousin sags.
        assert!((sample(6, 0.25) - 1.0).abs() < 1e-6 && (sample(6, 0.75) + 1.0).abs() < 1e-6);
        assert!(sample(7, 0.0) > 0.99 && sample(7, 0.25) < 0.1);
        assert!(sample(7, 0.999) < -0.98 && sample(7, 0.75) > -0.1);
    }

    #[test]
    fn a_period_is_drawn_edge_to_edge() {
        let rect = Rect::from_min_size(pos2(10.0, 20.0), egui::vec2(30.0, 16.0));
        for index in 0..8 {
            let points = polyline(index, rect);
            assert!((points[0].x - rect.left()).abs() < 1e-4);
            assert!((points[points.len() - 1].x - rect.right()).abs() < 1e-4);
            for point in &points {
                assert!(point.y >= rect.top() - 1e-4 && point.y <= rect.bottom() + 1e-4);
            }
        }
    }
}
