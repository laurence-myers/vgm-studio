//! The envelope display: an operator's attack, decay, sustain and release drawn
//! as the shape they make, the way a synth's front panel shows it.
//!
//! The picture is a sketch of the chip's envelope generator, not a plot of it.
//! Each rate is a knob from 0 to 15 whose times double with every step down, so
//! a true time axis would show either the fast rates or the slow ones and never
//! both. Here each segment's width is linear in its rate -- a logarithmic time
//! axis per segment -- which is what makes one step of a knob one visible step
//! of the shape. What is kept exact is what the shape *means*:
//!
//! - a rate of 0 never moves: no attack is silence, no decay holds the peak, no
//!   release rings on;
//! - the decay runs only as far as the sustain level, and the deeper that is the
//!   longer it takes to get there;
//! - an operator that does not sustain keeps falling at its release rate while
//!   the key is still down, which is the chip's percussive envelope;
//! - the level scales the whole shape, so a quiet modulator looks quiet.
//!
//! The key is released at the same place in every display, marked by a dotted
//! line, so the operators of one voice read against each other.

use egui::epaint::Mesh;
use egui::{Color32, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2, pos2};

use crate::theme::bevel::{self, Bevel};
use crate::theme::{Palette, paint::lerp_color};

/// The highest value an envelope rate, or the sustain level, takes.
const RATE_MAX: f32 = 15.0;
/// The highest total level, which is the quietest.
const LEVEL_MAX: f32 = 63.0;
/// The widest the attack is drawn, as a fraction of the display.
const ATTACK_SPAN: f32 = 0.25;
/// The widest the decay is drawn: a full-depth fall at the slowest rate.
const DECAY_SPAN: f32 = 0.25;
/// Where the key is released. Past the widest attack and decay together, so
/// there is always a held stretch between them and the release.
const KEY_OFF: f32 = 0.62;
/// The widest the release is drawn: a fall from full height at the slowest rate.
const RELEASE_SPAN: f32 = 0.36;
/// How tall the quietest operator is still drawn. A level of 63 is all but
/// silent, but a flat line would hide the shape the other four knobs make.
const FLOOR_GAIN: f32 = 0.08;

/// The operator fields the envelope is drawn from, as the chip holds them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Envelope {
    /// `0..=15`; 15 is instant, 0 never rises.
    pub attack: u8,
    /// `0..=15`; 0 never falls.
    pub decay: u8,
    /// `0..=15`, an attenuation: 0 holds at the peak, 15 falls to silence.
    pub sustain_level: u8,
    /// `0..=15`; 0 never fades.
    pub release: u8,
    /// Whether the envelope holds at the sustain level while the key is down.
    pub sustained: bool,
    /// Total level, `0..=63`, an attenuation: 0 is loudest.
    pub level: u8,
}

/// The envelope as a polyline in the unit square: `x` rightwards in time, `y`
/// upwards in loudness. Always starts at the origin and ends at `x = 1`.
fn outline(envelope: Envelope) -> Vec<[f32; 2]> {
    let rate = |value: u8| f32::from(value.min(15));
    let gain =
        FLOOR_GAIN + (1.0 - FLOOR_GAIN) * (1.0 - f32::from(envelope.level.min(63)) / LEVEL_MAX);
    // No attack is no sound at all: the envelope never leaves the floor.
    if envelope.attack == 0 {
        return vec![[0.0, 0.0], [1.0, 0.0]];
    }
    let mut points = vec![[0.0, 0.0]];
    let attack_end = ATTACK_SPAN * (RATE_MAX - rate(envelope.attack)) / RATE_MAX;
    points.push([attack_end, 1.0]);

    // The decay falls as far as the sustain level, at a slope its rate sets --
    // so a deeper level is a longer fall, and no rate is no fall.
    let depth = rate(envelope.sustain_level) / RATE_MAX;
    let (mut x, mut y) = (attack_end, 1.0);
    if envelope.decay > 0 && depth > 0.0 {
        x += DECAY_SPAN * depth * (RATE_MAX - rate(envelope.decay)) / RATE_MAX;
        y = 1.0 - depth;
        points.push([x, y]);
    }

    // What the release rate takes to fall the display's whole height.
    let fall = RELEASE_SPAN * (RATE_MAX - rate(envelope.release)) / RATE_MAX;
    let fading = envelope.release > 0;
    // Held: flat while it sustains, still falling at the release rate when it
    // does not -- but only once the decay has brought it to the sustain level.
    let reached = envelope.decay > 0 || depth == 0.0;
    if !envelope.sustained && reached && fading && y > 0.0 {
        let silent_at = x + fall * y;
        if silent_at <= KEY_OFF {
            // It died away under the held key; the release has nothing left.
            points.push([silent_at, 0.0]);
            points.push([1.0, 0.0]);
            return scaled(points, gain);
        }
        y -= (KEY_OFF - x) / fall;
    }
    points.push([KEY_OFF, y]);

    if fading {
        let silent_at = KEY_OFF + fall * y;
        points.push([silent_at.min(1.0), 0.0]);
        if silent_at < 1.0 {
            points.push([1.0, 0.0]);
        }
    } else {
        points.push([1.0, y]);
    }
    scaled(points, gain)
}

/// `points` with their heights scaled by `gain`.
fn scaled(mut points: Vec<[f32; 2]>, gain: f32) -> Vec<[f32; 2]> {
    for point in &mut points {
        point[1] *= gain;
    }
    points
}

/// Draws `envelope` in a display well of `size`. `label` names it for
/// accessibility and the headless tests. Shows only: the knobs under it are
/// what change it.
pub(crate) fn show(
    ui: &mut Ui,
    palette: &Palette,
    envelope: Envelope,
    size: Vec2,
    label: &str,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Image, true, label));
    if ui.is_rect_visible(rect) {
        paint(ui, rect, palette, envelope);
    }
    response
}

fn paint(ui: &Ui, rect: Rect, palette: &Palette, envelope: Envelope) {
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::ZERO, palette.wf_bg);
    // Inset so the line never draws over the well's own bevel.
    let plot = rect.shrink2(Vec2::new(4.0, 5.0));
    let place = |[x, y]: [f32; 2]| -> Pos2 {
        pos2(
            plot.left() + x * plot.width(),
            plot.bottom() - y * plot.height(),
        )
    };
    let points: Vec<Pos2> = outline(envelope).into_iter().map(place).collect();

    // The body under the curve: one quad per segment, down to the floor.
    let fill = lerp_color(palette.wf_bg, palette.wf_wave, 0.28);
    let mut mesh = Mesh::default();
    for pair in points.windows(2) {
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(pair[0], fill);
        mesh.colored_vertex(pair[1], fill);
        mesh.colored_vertex(pos2(pair[1].x, plot.bottom()), fill);
        mesh.colored_vertex(pos2(pair[0].x, plot.bottom()), fill);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
    painter.add(Shape::mesh(mesh));

    // Where the key is let go: a dotted line, so it reads as a marker and not
    // as part of the shape.
    let key_off = plot.left() + KEY_OFF * plot.width();
    let dot = Stroke::new(1.0, Color32::from_white_alpha(70));
    let mut y = plot.top();
    while y < plot.bottom() {
        painter.vline(key_off.round() + 0.5, y..=(y + 2.0).min(plot.bottom()), dot);
        y += 5.0;
    }

    painter.add(Shape::line(points, Stroke::new(1.5, palette.wf_wave)));
    bevel::paint_bevel(painter, rect, palette, Bevel::Sunken);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(attack: u8, decay: u8, sustain_level: u8, release: u8) -> Envelope {
        Envelope {
            attack,
            decay,
            sustain_level,
            release,
            sustained: true,
            level: 0,
        }
    }

    /// The height of the outline at `x`, by interpolating between its points.
    fn height_at(points: &[[f32; 2]], x: f32) -> f32 {
        for pair in points.windows(2) {
            let ([x0, y0], [x1, y1]) = (pair[0], pair[1]);
            if x >= x0 && x <= x1 {
                if (x1 - x0).abs() < f32::EPSILON {
                    return y1;
                }
                return y0 + (y1 - y0) * (x - x0) / (x1 - x0);
            }
        }
        panic!("{x} is outside the outline {points:?}")
    }

    #[test]
    fn every_outline_spans_the_display_in_order() {
        for attack in 0..=15 {
            for decay in [0, 1, 8, 15] {
                for sustain_level in [0, 1, 8, 15] {
                    for release in [0, 1, 8, 15] {
                        for sustained in [false, true] {
                            let points = outline(Envelope {
                                sustained,
                                ..envelope(attack, decay, sustain_level, release)
                            });
                            assert_eq!(points[0], [0.0, 0.0]);
                            assert!((points[points.len() - 1][0] - 1.0).abs() < 1e-6);
                            for pair in points.windows(2) {
                                assert!(pair[0][0] <= pair[1][0], "{points:?} runs backwards");
                            }
                            for [_, y] in &points {
                                assert!(
                                    (-1e-6..=1.0 + 1e-6).contains(y),
                                    "{points:?} leaves the well"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_fastest_attack_is_a_wall_and_none_is_silence() {
        let instant = outline(envelope(15, 4, 4, 4));
        assert!(instant[1][0].abs() < 1e-6 && (instant[1][1] - 1.0).abs() < 1e-6);
        let slowest = outline(envelope(1, 4, 4, 4));
        assert!(slowest[1][0] > 0.2, "the slowest attack is the widest");
        assert_eq!(outline(envelope(0, 4, 4, 4)), [[0.0, 0.0], [1.0, 0.0]]);
    }

    #[test]
    fn the_decay_stops_at_the_sustain_level() {
        let points = outline(envelope(15, 8, 5, 8));
        assert!((height_at(&points, KEY_OFF) - (1.0 - 5.0 / 15.0)).abs() < 1e-6);
        // No sustain attenuation: there is nothing to decay to.
        let flat = outline(envelope(15, 8, 0, 8));
        assert!((height_at(&flat, KEY_OFF) - 1.0).abs() < 1e-6);
        // No decay rate: it never gets there, however deep the level.
        let held = outline(envelope(15, 0, 15, 8));
        assert!((height_at(&held, KEY_OFF) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_deeper_sustain_level_takes_longer_to_reach() {
        let shallow = outline(envelope(15, 4, 2, 8));
        let deep = outline(envelope(15, 4, 12, 8));
        assert!(deep[2][0] > shallow[2][0]);
    }

    #[test]
    fn an_operator_that_does_not_sustain_keeps_falling_under_the_key() {
        let held = outline(envelope(15, 8, 4, 6));
        let percussive = outline(Envelope {
            sustained: false,
            ..envelope(15, 8, 4, 6)
        });
        assert!(height_at(&percussive, KEY_OFF) < height_at(&held, KEY_OFF));
        // A fast enough release is gone before the key comes up.
        let gone = outline(Envelope {
            sustained: false,
            ..envelope(15, 15, 4, 14)
        });
        assert!(height_at(&gone, KEY_OFF).abs() < 1e-6);
        // And with no release rate it cannot fall at all.
        let stuck = outline(Envelope {
            sustained: false,
            ..envelope(15, 8, 4, 0)
        });
        assert!((height_at(&stuck, 1.0) - height_at(&held, KEY_OFF)).abs() < 1e-6);
    }

    #[test]
    fn the_release_runs_from_the_key_off_and_none_rings_on() {
        let points = outline(envelope(15, 8, 4, 8));
        assert!(height_at(&points, 1.0).abs() < 1e-6);
        let slow = outline(envelope(15, 8, 4, 1));
        let fast = outline(envelope(15, 8, 4, 14));
        let mid = KEY_OFF + 0.1;
        assert!(height_at(&slow, mid) > height_at(&fast, mid));
        let ringing = outline(envelope(15, 8, 4, 0));
        assert!((height_at(&ringing, 1.0) - height_at(&ringing, KEY_OFF)).abs() < 1e-6);
    }

    #[test]
    fn the_level_scales_the_shape_without_flattening_it() {
        let loud = outline(envelope(15, 8, 4, 8));
        let quiet = outline(Envelope {
            level: 63,
            ..envelope(15, 8, 4, 8)
        });
        assert!((loud[1][1] - 1.0).abs() < 1e-6);
        assert!((quiet[1][1] - FLOOR_GAIN).abs() < 1e-6);
        assert_eq!(loud.len(), quiet.len());
    }
}
