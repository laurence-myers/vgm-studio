//! Rotary knobs: a domed keycap whose value reads as a 270-degree amber arc. A
//! per-channel pan knob, a bipolar stereo-spread knob that drives all the pans at
//! once, a per-chip trim knob for the chip mixer, and a stepped value knob for
//! the Instruments dialog's patch fields ([`show_value`]).
//!
//! Painted in the pad chrome's language, so the knob follows the selected pad
//! surface (theme default, or a Light/Dark/Grey/Tint override) exactly as the
//! channel digits under it do: a domed cap in the [`pad_caps`] colours, sunk into
//! a dark channel, lit from the upper-left. The value is a full-radius arc in the
//! hardware latch amber, filling from an anchor toward the position (hard left at
//! 7:30, hard right at 4:30). A slim line on the cap marks the exact position,
//! lining up with the arc's tip. There is no centre hub. They report themselves as
//! sliders to accessibility and egui_kittest, so the GUI tests can find and drag
//! them. Pans are bytes: `0x00` hard left, `0x80` centre, `0xFF` hard right, and
//! fill from 12 o'clock so the knob rests unlit at centre. Spread is `-1.0..=1.0`:
//! `0.0` mono, the extremes a wide image (its sign mirrors the sides). The trim is
//! a `0..=100`% level filling from the 0% end (7:30) upward, so it rests *fully
//! lit* at its 100% default -- the opposite resting state, on purpose.

use core::cmp::Ordering;

use egui::epaint::Mesh;
use egui::{Color32, Pos2, Response, Sense, Shape, Stroke, Ui, vec2};

use crate::theme::paint::{darken, lerp_color, lighten};
use crate::theme::{Palette, deck_stops, pad_caps};

/// The knob's square side, in points. Shared with the channel grid so each digit
/// toggle sits in a cell of exactly this width, centred under its knob.
pub(crate) const SIZE: f32 = 20.0;
/// The centred pan value.
const CENTER: u8 = 0x80;
/// Half-width of the snap-to-centre band, in pan units: a few degrees of turn to
/// escape the detent.
const SNAP_BAND: u8 = 8;
/// The dot's angular sweep from hard left to hard right (270 degrees).
const SWEEP: f32 = 1.5 * std::f32::consts::PI;

/// Half-width of the snap-to-mono band, in spread units.
const SPREAD_SNAP: f32 = 0.06;

/// The full trim, and the value it rests at: 100%, the reference balance
/// untouched. Mirrors [`vgms_synth::ChipTrims`]'s full; the widget keeps its own
/// so it stays a plain `0..=100` control.
const TRIM_FULL: u8 = 100;
/// Half-width of the snap-to-full band, in trim percent: nudging the trim near
/// the top settles it at exactly 100%.
const TRIM_SNAP: u8 = 3;
/// The angle of the trim arc's 0% end: 7:30, the same corner hard-left pan
/// reaches. The lit arc fills from here to the value, so 100% is a full ring.
const TRIM_MIN_ANGLE: f32 = -SWEEP / 2.0;

/// How much Shift slows a gesture, for fine adjustment. Shift also lifts the
/// snap detents, so a fine turn can settle anywhere.
const FINE_FACTOR: f32 = 5.0;
/// Fraction of the full range one point of scroll moves: a ~50-point wheel notch
/// steps 10% of the range.
const SCROLL_FRACTION_PER_POINT: f32 = 0.1 / 50.0;
/// Fraction of the full range one point of drag moves: ~128 points of travel
/// spans `min..=max`, the linear throw a DAW or VST knob gives.
const DRAG_FRACTION_PER_POINT: f32 = 1.0 / 128.0;

/// Which drag axis a knob answers, the way hardware and plugin knobs read: a pan
/// image maps to a left-right drag, a level to an up-down one.
#[derive(Clone, Copy)]
enum Axis {
    /// A horizontal drag turns the knob; rightward raises.
    Horizontal,
    /// A vertical drag turns the knob; upward raises.
    Vertical,
}

/// Applies this frame's knob gestures to the continuous raw value the widget
/// keeps in per-widget memory, returning the new raw while an input moved it.
///
/// - **Drag**: a straight drag along `axis` turns the knob -- rightward (or, for
///   a vertical knob, upward) raises, the opposite lowers -- scaled so ~128
///   points of travel span `min..=max`, the way a DAW or VST knob does.
/// - **Wheel**: hovering and scrolling steps the value (up raises).
/// - **Shift** slows either gesture by [`FINE_FACTOR`].
///
/// The raw accumulates un-snapped, so a caller's detent can hold the *output*
/// without the gesture sticking there.
fn gesture(
    ui: &mut Ui,
    response: &Response,
    current: f32,
    min: f32,
    max: f32,
    axis: Axis,
) -> Option<f32> {
    let range = max - min;
    if response.drag_started() {
        ui.data_mut(|d| d.insert_temp(response.id, current));
    }
    let fine = ui.input(|i| i.modifiers.shift);
    let mut moved = None;
    if response.dragged() {
        let delta = response.drag_delta();
        // Rightward raises a horizontal knob; upward (negative y) a vertical one.
        let mut travel = match axis {
            Axis::Horizontal => delta.x,
            Axis::Vertical => -delta.y,
        };
        if fine {
            travel /= FINE_FACTOR;
        }
        let raw = ui.data_mut(|d| {
            let seed = d.get_temp::<f32>(response.id).unwrap_or(current);
            let raw = (seed + travel * DRAG_FRACTION_PER_POINT * range).clamp(min, max);
            d.insert_temp(response.id, raw);
            raw
        });
        moved = Some(raw);
    }
    if response.drag_stopped() {
        ui.data_mut(|d| d.remove::<f32>(response.id));
    }
    if moved.is_none() && response.hovered() {
        let scroll = wheel_travel(ui.input(|i| i.smooth_scroll_delta));
        if scroll != 0.0 {
            let mut step = scroll * SCROLL_FRACTION_PER_POINT * range;
            if fine {
                step /= FINE_FACTOR;
            }
            moved = Some((current + step).clamp(min, max));
        }
    }
    moved
}

/// How far the wheel turned a knob this frame, in points: up raises.
///
/// Not simply the vertical delta. egui turns the wheel sideways while Shift is
/// held -- Shift+scroll is how a page is scrolled horizontally -- so a fine
/// adjustment arrives on the other axis, and reading `y` alone made Shift+scroll
/// do nothing at all.
fn wheel_travel(delta: egui::Vec2) -> f32 {
    if delta.y == 0.0 { delta.x } else { delta.y }
}

/// Takes the wheel from whatever else would scroll under a hovered widget, and
/// returns how many whole steps it has turned since the widget last got one.
///
/// The travel is kept per widget (under `id`) until it adds up to a step of
/// `points_per_step`, so a slow scroll still arrives. It is kept with the rate
/// it was gathered at: a caller's `points_per_step` changes with Shift, and
/// what is left over at one rate is the same part of a step at the other, not
/// the same number of points. Taken rather than read: the stepped knobs sit in
/// a dialog that scrolls, and a knob that turned while its page slid away
/// under the pointer would be worse than either.
pub(crate) fn take_wheel_steps(ui: &mut Ui, id: egui::Id, points_per_step: f32) -> i16 {
    let scroll = wheel_travel(ui.input_mut(|i| core::mem::take(&mut i.smooth_scroll_delta)));
    if scroll == 0.0 {
        return 0;
    }
    let wheel = id.with("wheel");
    let (owed, rate) = ui
        .data_mut(|d| d.get_temp::<(f32, f32)>(wheel))
        .unwrap_or((0.0, points_per_step));
    // Points while the rate holds, so a notch that is a whole number of steps
    // stays one; only a change of rate is worked through the step.
    let owed = if rate == points_per_step {
        owed
    } else {
        owed / rate * points_per_step
    };
    let total = owed + scroll;
    let whole = (total / points_per_step).trunc();
    ui.data_mut(|d| {
        d.insert_temp(wheel, (total - whole * points_per_step, points_per_step));
    });
    whole as i16
}

/// Whether Shift is held: fine-adjust mode, which also lifts the snap detents so
/// a precise value near one can actually be set.
fn fine_mode(ui: &Ui) -> bool {
    ui.input(|i| i.modifiers.shift)
}

/// The trim marker's angle in radians, clockwise from 12 o'clock: `0` -> -135 deg
/// (7:30), `50` -> 0 (12:00), `100` -> +135 deg (4:30). Unlike the pan knob it
/// rests at the +135-degree extreme (100%), not at centre.
fn trim_angle(percent: u8) -> f32 {
    SWEEP * (f32::from(percent.min(TRIM_FULL)) / f32::from(TRIM_FULL) - 0.5)
}

/// Snaps a pan within [`SNAP_BAND`] of centre to exactly centre.
fn snap_to_center(value: u8) -> u8 {
    if value.abs_diff(CENTER) <= SNAP_BAND {
        CENTER
    } else {
        value
    }
}

/// Snaps a trim within [`TRIM_SNAP`] of full to exactly 100%.
fn snap_to_full(value: u8) -> u8 {
    if value >= TRIM_FULL - TRIM_SNAP {
        TRIM_FULL
    } else {
        value
    }
}

/// The dot's angle in radians, clockwise from straight up (12 o'clock):
/// `0x00` -> -135 deg (7:30), `0x80` -> 0 (12:00), `0xFF` -> +135 deg (4:30).
///
/// Anchored on `0x80` (the semantic centre that recentre and the snap detent
/// target), so the dot points exactly up there; the two sides scale
/// independently (128 steps left, 127 right), like [`crate::strings::pan_knob_readout`].
fn dot_angle(value: u8) -> f32 {
    let half = SWEEP / 2.0;
    match value.cmp(&CENTER) {
        Ordering::Equal => 0.0,
        Ordering::Less => -half * f32::from(CENTER - value) / f32::from(CENTER),
        Ordering::Greater => half * f32::from(value - CENTER) / f32::from(255 - CENTER),
    }
}

/// Draws a pan knob for `value` (`0x00` left .. `0x80` centre .. `0xFF` right).
///
/// When `enabled`, dragging left or right turns it -- right pans right, left
/// pans left, ~128 points for the full range -- and the wheel steps it while
/// hovered. Shift makes either gesture fine; without Shift a snap-to-centre
/// detent holds. Double-click or right-click recentres. When disabled it is
/// inert and dimmed, showing the pan the policy implies. `label` names it for
/// accessibility and the headless tests. Returns the [`Response`];
/// `response.changed()` is true on the frames the pan moved.
pub(crate) fn show(
    ui: &mut Ui,
    palette: &Palette,
    value: &mut u8,
    enabled: bool,
    label: &str,
) -> Response {
    let sense = if enabled {
        Sense::click_and_drag()
    } else {
        Sense::hover()
    };
    let (rect, mut response) = ui.allocate_exact_size(vec2(SIZE, SIZE), sense);

    if enabled {
        // The gesture tracks a continuous raw value in per-widget memory so the
        // centre detent can hold the *output* at centre without the drag sticking
        // there: the raw keeps moving and the output escapes once it leaves the
        // band. Shift lifts the detent, so a fine drag can settle just off centre.
        if let Some(raw) = gesture(
            ui,
            &response,
            f32::from(*value),
            0.0,
            255.0,
            Axis::Horizontal,
        ) {
            let stepped = raw.round() as u8;
            let snapped = if fine_mode(ui) {
                stepped
            } else {
                snap_to_center(stepped)
            };
            if snapped != *value {
                *value = snapped;
                response.mark_changed();
            }
        }
        if (response.double_clicked() || response.secondary_clicked()) && *value != CENTER {
            *value = CENTER;
            response.mark_changed();
        }
    }

    response.widget_info(|| egui::WidgetInfo::slider(enabled, f64::from(*value), label));

    if ui.is_rect_visible(rect) {
        paint(ui, rect, palette, *value, enabled);
    }
    response.on_hover_text(crate::strings::pan_knob_readout(*value))
}

/// Draws the bipolar stereo-spread knob for `spread` (`-1.0` .. `0.0` mono ..
/// `+1.0`). Dragging right widens one way, left the other, and the wheel steps
/// it while hovered; Shift makes either gesture fine and lifts the snap-to-mono
/// detent. Double-click or right-click returns to mono. `label` names it for
/// accessibility and the headless tests. Always live -- a drag engages Custom
/// panning in the caller. Returns the [`Response`]; `response.changed()` is true
/// on the frames the spread moved.
pub(crate) fn show_spread(
    ui: &mut Ui,
    palette: &Palette,
    spread: &mut f32,
    label: &str,
) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(SIZE, SIZE), Sense::click_and_drag());

    // A continuous raw value in per-widget memory, so the snap-to-mono detent can
    // hold the output at 0 without the drag sticking there (as the pan knob does).
    if let Some(raw) = gesture(ui, &response, *spread, -1.0, 1.0, Axis::Horizontal) {
        let snapped = if !fine_mode(ui) && raw.abs() <= SPREAD_SNAP {
            0.0
        } else {
            raw
        };
        if snapped != *spread {
            *spread = snapped;
            response.mark_changed();
        }
    }
    if (response.double_clicked() || response.secondary_clicked()) && *spread != 0.0 {
        *spread = 0.0;
        response.mark_changed();
    }

    response.widget_info(|| egui::WidgetInfo::slider(true, f64::from(*spread), label));

    if ui.is_rect_visible(rect) {
        // Reuse the pan dial: 0 points straight up, the extremes reach the same
        // 135-degree corners as hard left / hard right, filling from 12 o'clock.
        paint_dial(ui, rect, palette, *spread * (SWEEP / 2.0), 0.0, true);
    }
    response.on_hover_text(crate::strings::pan_knob_spread_readout(*spread))
}

/// Draws the per-chip trim knob for `value` (`0` silent .. `100` the reference
/// balance). Always live; the lit arc fills from the 0% end (7:30) up to the
/// value, so the whole ring is lit at the 100% default and pulling a chip down
/// visibly shortens it. Dragging up raises it, down lowers it, and the wheel
/// steps it while hovered; Shift makes either gesture fine and lifts the
/// snap-to-full detent. Double-click or right-click resets to 100%. `label`
/// names it for accessibility and the headless tests. Returns the [`Response`];
/// `response.changed()` is true on the frames the trim moved.
pub(crate) fn show_trim(ui: &mut Ui, palette: &Palette, value: &mut u8, label: &str) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(SIZE, SIZE), Sense::click_and_drag());

    // A continuous raw value in per-widget memory, so the drag accumulates
    // smoothly across frames as the pan knob's does. The detent holds the output
    // at the 100% reference; Shift lifts it for a trim just under full.
    if let Some(raw) = gesture(
        ui,
        &response,
        f32::from(*value),
        0.0,
        f32::from(TRIM_FULL),
        Axis::Vertical,
    ) {
        let stepped = raw.round() as u8;
        let snapped = if fine_mode(ui) {
            stepped
        } else {
            snap_to_full(stepped)
        };
        if snapped != *value {
            *value = snapped;
            response.mark_changed();
        }
    }
    if (response.double_clicked() || response.secondary_clicked()) && *value != TRIM_FULL {
        *value = TRIM_FULL;
        response.mark_changed();
    }

    response.widget_info(|| egui::WidgetInfo::slider(true, f64::from(*value), label));

    if ui.is_rect_visible(rect) {
        // Fill from the 0% end, not 12 o'clock: a full ring at 100%, empty at 0%.
        paint_dial(ui, rect, palette, trim_angle(*value), TRIM_MIN_ANGLE, true);
    }
    response.on_hover_text(crate::strings::pan_knob_trim_readout(*value))
}

/// The footprint of a captioned [`show_value`] knob: a caption, the dial, and
/// its readout stacked. Wide enough for a five-letter caption in the 8px font,
/// so four of them make a row an operator panel can sit an envelope over.
pub(crate) const VALUE_CELL: egui::Vec2 = vec2(42.0, 62.0);
/// The footprint of an uncaptioned [`show_value`] knob: the dial with its
/// readout beside it, a table row tall.
pub(crate) const VALUE_INLINE: egui::Vec2 = vec2(58.0, 24.0);
/// The dial's side inside a [`VALUE_CELL`].
const VALUE_DIAL: f32 = 26.0;
/// The readout window under (or beside) a value knob's dial.
const READOUT: egui::Vec2 = vec2(32.0, 16.0);
/// The row height captions and readouts are set in: the DOS font's.
const TEXT_ROW: f32 = 16.0;
/// The fewest points of drag one step of a value knob takes. Only a knob with
/// more steps than the continuous knobs' throw has points reaches it -- a
/// macro's level, which runs either side of zero -- and it is what keeps a
/// single step from being less than a hand can hold still for.
const STEP_DRAG_POINTS: f32 = 2.0;
/// The most points of drag one step takes, so a knob with two or four steps
/// does not need the whole throw for each: a four-way knob's quarter-turn.
const STEP_DRAG_POINTS_MAX: f32 = 22.0;
/// Points of wheel travel per step: half a mouse notch, so a notch is two
/// steps and a trackpad's glide still lands on single values.
const STEP_WHEEL_POINTS: f32 = 25.0;

/// One [`show_value`] knob: what it is called, what it ranges over, and what a
/// reset returns it to.
pub(crate) struct ValueKnob<'a> {
    /// Printed over the dial. `None` draws the compact form -- the dial with
    /// its readout beside it -- for a knob that is a cell of a table whose
    /// column already says what it is.
    pub caption: Option<&'a str>,
    /// The accessible name, which the headless tests find the knob by; unique
    /// where the caption ("A") is not.
    pub label: &'a str,
    pub range: core::ops::RangeInclusive<i16>,
    /// What a double-click or right-click returns the knob to.
    pub default: i16,
    /// How the readout prints a value: plainly, or signed for a distance.
    pub format: fn(i16) -> String,
    /// Inks the readout in the meter's red: something about this value wants
    /// noticing, and the caller's hover text says what. The readout rather
    /// than the caption, because its window is dark on every case and the
    /// plate the caption sits on is not.
    pub flagged: bool,
}

/// Applies this frame's gestures to a knob that moves in whole steps, returning
/// the new value while an input moved it.
///
/// The continuous knobs' [`gesture`] scales by the range, which is right for a
/// pan and wrong for a two-bit field: a wheel notch there is a third of a
/// step, and rounds to nothing. Here a step is the unit. Dragging up raises,
/// by [`drag_points_per_step`], and the wheel counts steps from an accumulator
/// kept per widget ([`take_wheel_steps`]). Shift slows both.
fn stepped_gesture(
    ui: &mut Ui,
    response: &Response,
    current: i16,
    min: i16,
    max: i16,
) -> Option<i16> {
    let (low, high) = (f32::from(min), f32::from(max));
    let slow = if fine_mode(ui) { FINE_FACTOR } else { 1.0 };
    if response.drag_started() {
        ui.data_mut(|d| d.insert_temp(response.id, f32::from(current)));
    }
    let mut moved = None;
    if response.dragged() {
        let points_per_step = drag_points_per_step(max - min) * slow;
        let travel = -response.drag_delta().y;
        let raw = ui.data_mut(|d| {
            let seed = d.get_temp::<f32>(response.id).unwrap_or(f32::from(current));
            let raw = (seed + travel / points_per_step).clamp(low, high);
            d.insert_temp(response.id, raw);
            raw
        });
        moved = Some(raw.round() as i16);
    }
    if response.drag_stopped() {
        ui.data_mut(|d| d.remove::<f32>(response.id));
    }
    if moved.is_none() && response.hovered() {
        let steps = take_wheel_steps(ui, response.id, STEP_WHEEL_POINTS * slow);
        if steps != 0 {
            moved = Some(current.saturating_add(steps).clamp(min, max));
        }
    }
    moved
}

/// How many points of drag one step of a knob with `steps` steps takes: the
/// whole range in the throw the continuous knobs have
/// ([`DRAG_FRACTION_PER_POINT`]), kept between [`STEP_DRAG_POINTS`] and
/// [`STEP_DRAG_POINTS_MAX`].
fn drag_points_per_step(steps: i16) -> f32 {
    let steps = f32::from(steps.max(1));
    (1.0 / (DRAG_FRACTION_PER_POINT * steps)).clamp(STEP_DRAG_POINTS, STEP_DRAG_POINTS_MAX)
}

/// The dial angle of `value` in `min..=max`, radians clockwise from 12 o'clock:
/// the bottom of the range at 7:30, the top at 4:30.
fn value_angle(value: i16, min: i16, max: i16) -> f32 {
    let span = f32::from(max - min).max(1.0);
    SWEEP * (f32::from(value.clamp(min, max) - min) / span - 0.5)
}

/// Draws a knob for a whole-numbered `value` in `knob.range` -- one field of an
/// OPL patch, one step of a macro.
///
/// Dragging up raises it and down lowers it, the wheel steps it while hovered,
/// and Shift makes either fine. Double-click or right-click returns it to
/// `knob.default`. The lit arc fills from the bottom of the range up to the
/// value; a range that runs either side of zero fills from zero instead, the
/// way the pan knob fills from centre. The whole cell is the handle, caption
/// and readout included, so the target is as big as the control looks.
/// Returns the [`Response`]; `response.changed()` is true on the frames the
/// value moved.
pub(crate) fn show_value(
    ui: &mut Ui,
    palette: &Palette,
    value: &mut i16,
    knob: &ValueKnob<'_>,
) -> Response {
    let (min, max) = (*knob.range.start(), *knob.range.end());
    let size = if knob.caption.is_some() {
        VALUE_CELL
    } else {
        VALUE_INLINE
    };
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let enabled = ui.is_enabled();

    if enabled {
        if let Some(stepped) = stepped_gesture(ui, &response, *value, min, max)
            && stepped != *value
        {
            *value = stepped;
            response.mark_changed();
        }
        let reset = knob.default.clamp(min, max);
        if (response.double_clicked() || response.secondary_clicked()) && *value != reset {
            *value = reset;
            response.mark_changed();
        }
    }

    response.widget_info(|| egui::WidgetInfo::slider(enabled, f64::from(*value), knob.label));

    if ui.is_rect_visible(rect) {
        let font = egui::TextStyle::Body.resolve(ui.style());
        // The dial and the readout window, by form: stacked under a caption, or
        // side by side.
        let (dial, readout) = match knob.caption {
            Some(caption) => {
                ui.painter().text(
                    egui::pos2(rect.center().x, rect.top()),
                    egui::Align2::CENTER_TOP,
                    caption,
                    font.clone(),
                    palette.label,
                );
                let dial = egui::Rect::from_center_size(
                    egui::pos2(rect.center().x, rect.top() + TEXT_ROW + VALUE_DIAL / 2.0),
                    egui::Vec2::splat(VALUE_DIAL),
                );
                let readout = egui::Rect::from_center_size(
                    egui::pos2(rect.center().x, dial.bottom() + 2.0 + READOUT.y / 2.0),
                    READOUT,
                );
                (dial, readout)
            }
            None => {
                let dial = egui::Rect::from_center_size(
                    egui::pos2(rect.left() + SIZE / 2.0, rect.center().y),
                    egui::Vec2::splat(SIZE),
                );
                let readout = egui::Rect::from_center_size(
                    egui::pos2(rect.right() - READOUT.x / 2.0, rect.center().y),
                    READOUT,
                );
                (dial, readout)
            }
        };
        // A range either side of zero rests unlit at zero; any other fills from
        // its low end.
        let from = if min < 0 && max > 0 {
            value_angle(0, min, max)
        } else {
            -SWEEP / 2.0
        };
        paint_dial(
            ui,
            dial,
            palette,
            value_angle(*value, min, max),
            from,
            enabled,
        );
        let painter = ui.painter();
        painter.rect_filled(readout, egui::CornerRadius::same(2), palette.data_bg);
        painter.text(
            readout.center(),
            egui::Align2::CENTER_CENTER,
            (knob.format)(*value),
            font,
            if knob.flagged {
                palette.meter_high
            } else {
                palette.data_text
            },
        );
    }
    response
}

/// A circular arc as a stroked polyline (the value arc, the cap glint and rim).
/// Angles are in degrees, clockwise from 3 o'clock in egui's y-down space.
fn arc(center: Pos2, radius: f32, from_deg: f32, to_deg: f32, stroke: Stroke) -> Shape {
    const SEGMENTS: usize = 20;
    let points = (0..=SEGMENTS)
        .map(|i| {
            let t = (from_deg + (to_deg - from_deg) * (i as f32 / SEGMENTS as f32)).to_radians();
            center + vec2(t.cos() * radius, t.sin() * radius)
        })
        .collect();
    Shape::line(points, stroke)
}

/// A radially-shaded filled disc: `inner` at the centre fading to `outer` at the
/// rim, as a triangle fan. Fakes the domed keycap's sheen (epaint has no radial
/// gradient primitive), the way the pad caps read as slightly domed.
fn disc(center: Pos2, radius: f32, inner: Color32, outer: Color32) -> Shape {
    const SEGMENTS: usize = 32;
    let mut mesh = Mesh::default();
    let hub = mesh.vertices.len() as u32;
    mesh.colored_vertex(center, inner);
    for i in 0..=SEGMENTS {
        let t = (i as f32 / SEGMENTS as f32) * std::f32::consts::TAU;
        mesh.colored_vertex(center + vec2(t.cos() * radius, t.sin() * radius), outer);
    }
    for i in 0..SEGMENTS as u32 {
        mesh.add_triangle(hub, hub + 1 + i, hub + 2 + i);
    }
    Shape::mesh(mesh)
}

/// Paints the domed cap and its value arc for a pan `value`.
fn paint(ui: &Ui, rect: egui::Rect, palette: &Palette, value: u8, enabled: bool) {
    // Pan fills from 12 o'clock (`from_theta == 0`), so it rests unlit at centre.
    paint_dial(ui, rect, palette, dot_angle(value), 0.0, enabled);
}

/// Paints the knob with its value arc filling from `from_theta` to `theta`, both
/// radians clockwise from straight up. When `theta == from_theta` the arc is
/// unlit. The pan and spread knobs anchor at `0.0` (12 o'clock, unlit at rest);
/// the trim anchors at [`TRIM_MIN_ANGLE`] (7:30), so it rests fully lit at 100%.
fn paint_dial(
    ui: &Ui,
    rect: egui::Rect,
    palette: &Palette,
    theta: f32,
    from_theta: f32,
    enabled: bool,
) {
    let painter = ui.painter();
    let c = rect.center();
    // Scale every measure off the drawn size, so the recipe holds at any DPI.
    let s = rect.width().min(rect.height()) / SIZE;
    let r = rect.width().min(rect.height()) / 2.0 - s;
    let r_track = r - 1.7 * s;
    let track_w = 3.0 * s;
    let r_cap = r - 3.6 * s;

    // Cap colours follow the selected pad surface, as the digit pads do. Disabled
    // sinks the cap toward the deck it sits on and shows the position in a muted
    // ink rather than lighting the amber.
    let caps = pad_caps(palette);
    let (cap_top, cap_bottom, border, arc_ink, pointer_ink) = if enabled {
        (
            caps.top,
            caps.bottom,
            caps.border,
            palette.latch_bottom,
            caps.ink,
        )
    } else {
        let (deck_top, deck_bottom) = deck_stops(palette);
        let deck_mid = lerp_color(deck_top, deck_bottom, 0.5);
        let cap_mid = lerp_color(caps.top, caps.bottom, 0.5);
        let dim = lerp_color(cap_mid, deck_mid, 0.45);
        (
            lighten(dim, 0.06),
            darken(dim, 0.06),
            lerp_color(caps.border, deck_mid, 0.45),
            palette.muted,
            lerp_color(caps.ink, dim, 0.5),
        )
    };

    // The dark channel the cap sinks into: a translucent recess over the deck,
    // framed by the cap keyline.
    painter.circle_filled(c, r, Color32::from_black_alpha(0x60));
    painter.circle_stroke(c, r, Stroke::new(s, border));

    // The value: a full-radius arc from the anchor to the position, round-capped.
    // Nothing paints when the position is at the anchor, so the pan/spread knobs
    // rest unlit at centre and the trim rests empty at 0%.
    let from = from_theta.to_degrees() - 90.0;
    if (theta - from_theta).abs() > 0.01 {
        let to = theta.to_degrees() - 90.0;
        painter.add(arc(c, r_track, from, to, Stroke::new(track_w, arc_ink)));
        let cap_r = track_w / 2.0;
        let start = c + vec2(
            from.to_radians().cos() * r_track,
            from.to_radians().sin() * r_track,
        );
        painter.circle_filled(start, cap_r, arc_ink);
        let end = c + vec2(
            to.to_radians().cos() * r_track,
            to.to_radians().sin() * r_track,
        );
        painter.circle_filled(end, cap_r, arc_ink);
    }

    // The domed cap: a radial disc lit from the upper-left (glint) and shaded on
    // the lower-right (rim), in the pad language.
    painter.add(disc(
        c,
        r_cap,
        lighten(cap_top, 0.30),
        darken(cap_bottom, 0.18),
    ));
    painter.circle_stroke(c, r_cap, Stroke::new(0.8 * s, darken(cap_bottom, 0.40)));
    painter.add(arc(
        c,
        r_cap - 1.1 * s,
        -155.0,
        -45.0,
        Stroke::new(s, Color32::from_white_alpha(115)),
    ));
    painter.add(arc(
        c,
        r_cap,
        -10.0,
        100.0,
        Stroke::new(s, Color32::from_black_alpha(64)),
    ));

    // A slim position marker on the cap, pointing at the value so it lines up with
    // the arc's tip (straight up, marking centre, when the arc is unlit). Drawn
    // last, on top of the dome.
    let dir = vec2(theta.sin(), -theta.cos());
    let tip = c + dir * (r_cap - 0.6 * s);
    painter.line_segment(
        [c + dir * (1.2 * s), tip],
        Stroke::new(1.6 * s, pointer_ink),
    );
    painter.circle_filled(tip, 0.9 * s, pointer_ink);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_to_center_holds_the_detent() {
        assert_eq!(snap_to_center(CENTER), CENTER);
        assert_eq!(snap_to_center(CENTER + SNAP_BAND), CENTER, "inclusive edge");
        assert_eq!(snap_to_center(CENTER - SNAP_BAND), CENTER);
        assert_eq!(
            snap_to_center(CENTER + SNAP_BAND + 1),
            CENTER + SNAP_BAND + 1
        );
        assert_eq!(snap_to_center(0), 0);
        assert_eq!(snap_to_center(255), 255);
    }

    #[test]
    fn dot_angle_sweeps_270_degrees_about_the_top() {
        assert!(dot_angle(0x80).abs() < 1e-6, "centre points straight up");
        let left = dot_angle(0x00);
        let right = dot_angle(0xFF);
        assert!(left < 0.0 && right > 0.0, "left is CCW of top, right is CW");
        assert!(
            (right - left - SWEEP).abs() < 1e-3,
            "endpoints span the sweep"
        );
        assert!(
            (left + SWEEP / 2.0).abs() < 1e-2,
            "hard left is half the sweep CCW"
        );
    }

    #[test]
    fn readout_labels_the_pan_position() {
        use crate::strings::pan_knob_readout;
        assert_eq!(pan_knob_readout(0x80), "C");
        assert_eq!(pan_knob_readout(0x00), "L100");
        assert_eq!(pan_knob_readout(0xFF), "R100");
        assert_eq!(pan_knob_readout(0x40), "L50");
        assert_eq!(pan_knob_readout(0xC0), "R50");
    }

    #[test]
    fn spread_readout_labels_the_width() {
        use crate::strings::pan_knob_spread_readout;
        assert_eq!(pan_knob_spread_readout(0.0), "Mono");
        assert_eq!(pan_knob_spread_readout(1.0), "+100%");
        assert_eq!(pan_knob_spread_readout(-1.0), "-100%");
        assert_eq!(pan_knob_spread_readout(0.5), "+50%");
        assert_eq!(pan_knob_spread_readout(-0.25), "-25%");
    }

    #[test]
    fn trim_snaps_to_full_near_the_top() {
        assert_eq!(snap_to_full(100), 100);
        assert_eq!(snap_to_full(TRIM_FULL - TRIM_SNAP), 100, "inclusive edge");
        assert_eq!(
            snap_to_full(TRIM_FULL - TRIM_SNAP - 1),
            TRIM_FULL - TRIM_SNAP - 1
        );
        assert_eq!(snap_to_full(0), 0);
    }

    #[test]
    fn trim_angle_rests_at_the_full_extreme() {
        // 0% at 7:30 (-135deg), 50% straight up, 100% at 4:30 (+135deg) -- the
        // opposite resting state from the pan knob's unlit centre.
        assert!(
            (trim_angle(0) + SWEEP / 2.0).abs() < 1e-6,
            "0% is half the sweep CCW"
        );
        assert!(trim_angle(50).abs() < 1e-2, "50% points straight up");
        assert!(
            (trim_angle(100) - SWEEP / 2.0).abs() < 1e-6,
            "100% is half the sweep CW"
        );
    }

    #[test]
    fn trim_readout_is_a_plain_percentage() {
        use crate::strings::pan_knob_trim_readout;
        assert_eq!(pan_knob_trim_readout(0), "0%");
        assert_eq!(pan_knob_trim_readout(71), "71%");
        assert_eq!(pan_knob_trim_readout(100), "100%");
    }

    #[test]
    fn a_value_knob_sweeps_its_range_from_corner_to_corner() {
        // Whatever the range, its low end is 7:30 and its high end 4:30.
        for (min, max) in [(0, 1), (0, 15), (0, 63), (-63, 63)] {
            assert!((value_angle(min, min, max) + SWEEP / 2.0).abs() < 1e-6);
            assert!((value_angle(max, min, max) - SWEEP / 2.0).abs() < 1e-6);
        }
        // A range either side of zero has zero straight up, where it rests unlit.
        assert!(value_angle(0, -63, 63).abs() < 1e-6);
        // Out-of-range values stop at the ends rather than winding past them.
        assert!((value_angle(99, 0, 15) - SWEEP / 2.0).abs() < 1e-6);
    }

    /// However many steps a knob has, its whole range is within reach of one
    /// drag: no further than twice the throw the continuous knobs have.
    #[test]
    fn a_value_knobs_whole_range_is_one_drag() {
        let throw = 1.0 / DRAG_FRACTION_PER_POINT;
        for steps in [1, 3, 7, 15, 63, 126] {
            let sweep = drag_points_per_step(steps) * f32::from(steps);
            assert!(sweep <= 2.0 * throw, "{steps} steps take {sweep} points");
        }
        // A level's 63 steps are the throw itself, not three of it.
        assert!((drag_points_per_step(63) * 63.0 - throw).abs() < 1.0);
        // And a switch with two positions does not need the whole throw to flip.
        assert!(drag_points_per_step(1) <= STEP_DRAG_POINTS_MAX);
    }

    /// A lone value knob over `range`, low in a tall window so there is room
    /// to drag it up through its whole range.
    fn value_harness(
        range: core::ops::RangeInclusive<i16>,
        start: i16,
    ) -> egui_kittest::Harness<'static, i16> {
        use vgms_core::config::ThemeChoice;
        let palette = crate::theme::palette(ThemeChoice::Navy);
        let mut harness = egui_kittest::Harness::builder()
            .with_size(vec2(200.0, 600.0))
            .build_ui_state(
                move |ui, value: &mut i16| {
                    ui.add_space(450.0);
                    let knob = ValueKnob {
                        caption: Some("Level"),
                        label: "Level",
                        range: range.clone(),
                        default: 0,
                        format: |value| value.to_string(),
                        flagged: false,
                    };
                    show_value(ui, palette, value, &knob);
                },
                start,
            );
        harness.run();
        harness
    }

    /// The middle of the knob in a [`value_harness`].
    fn knob_center(harness: &egui_kittest::Harness<'static, i16>) -> Pos2 {
        use egui_kittest::kittest::Queryable as _;
        harness.get_by_label("Level").rect().center()
    }

    #[test]
    fn dragging_a_level_knob_the_knobs_throw_spans_its_range() {
        let mut harness = value_harness(0..=63, 0);
        let center = knob_center(&harness);
        harness.drag_at(center);
        harness.run();
        // A little over the 128-point throw, in strides a frame would see.
        for stride in 1..=7 {
            harness.hover_at(center - vec2(0.0, 20.0 * stride as f32));
            harness.run();
        }
        harness.drop_at(center - vec2(0.0, 140.0));
        harness.run();
        assert_eq!(*harness.state(), 63);
    }

    /// Holds Shift down, or lets it go, for every frame that follows -- as a
    /// held key is. `Harness::event_modifiers` will not do: it lets go again
    /// on the frame after its event, before the wheel's smoothing has
    /// delivered more than the first part of the turn.
    fn hold_shift(harness: &mut egui_kittest::Harness<'static, i16>, held: bool) {
        harness.input_mut().modifiers = if held {
            egui::Modifiers::SHIFT
        } else {
            egui::Modifiers::NONE
        };
    }

    /// Turns the wheel `points` over the knob, under whatever is being held.
    /// (Under Shift, egui delivers it as a sideways scroll.)
    fn wheel(harness: &mut egui_kittest::Harness<'static, i16>, points: f32) {
        let modifiers = harness.input().modifiers;
        harness.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, points),
            phase: egui::TouchPhase::Move,
            modifiers,
        });
        // The wheel is smoothed over a few frames.
        harness.run_steps(8);
    }

    #[test]
    fn the_wheel_steps_a_value_knob_with_or_without_shift() {
        let mut harness = value_harness(0..=63, 10);
        let center = knob_center(&harness);
        harness.hover_at(center);
        harness.run();

        // A notch up is two steps.
        wheel(&mut harness, 2.0 * STEP_WHEEL_POINTS);
        assert_eq!(*harness.state(), 12);

        // Under Shift a step takes `FINE_FACTOR` times the travel: eleven
        // steps' worth is two steps, and a fifth of one left over.
        hold_shift(&mut harness, true);
        wheel(&mut harness, 11.0 * STEP_WHEEL_POINTS);
        assert_eq!(*harness.state(), 14);
        wheel(&mut harness, -11.0 * STEP_WHEEL_POINTS);
        assert_eq!(*harness.state(), 12);
    }

    /// What is left over of a turn is part of a step, and the same part of
    /// one whichever rate comes next. Kept as points it was not: just under a
    /// fine step is nearly five coarse ones, so the first plain notch after a
    /// Shift+scroll jumped -- upwards, if the fine turn was up, whichever way
    /// the notch went.
    #[test]
    fn travel_left_over_under_shift_is_not_coarse_steps_owed() {
        let mut harness = value_harness(0..=63, 30);
        let center = knob_center(&harness);
        harness.hover_at(center);
        harness.run();

        // Three notches of a 40-point wheel, up: just short of a fine step.
        hold_shift(&mut harness, true);
        wheel(&mut harness, 120.0);
        assert_eq!(*harness.state(), 30);

        // Shift let go, a notch down. It is spent against the travel owed
        // upwards; what it must not do is turn the knob up.
        hold_shift(&mut harness, false);
        wheel(&mut harness, -40.0);
        assert_eq!(*harness.state(), 30);
        // And the next goes down, by a notch's two steps less what was owed.
        wheel(&mut harness, -40.0);
        assert_eq!(*harness.state(), 28);
    }
}
