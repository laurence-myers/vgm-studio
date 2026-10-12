//! A Furnace instrument file (`.fui`): the one export that carries a macro.
//!
//! No VST bank format has anywhere to put "and two ticks in, flip the
//! waveform". A tracker's instrument does: Furnace keeps a macro per parameter,
//! per operator, and runs them every tick. Its OPL driver also holds an
//! operator exactly as the chip does, so the registers go across as they are.
//!
//! The layout is Furnace's own writer, `DivInstrument::putInsData2` and its
//! `writeFeature*` helpers in `src/engine/instrument.cpp`, with the field
//! meanings from `papers/newIns.md` and `src/engine/platform/opl.cpp`
//! (tildearrow/furnace, read 2026-10-12).
//!
//! # The file
//!
//! `"FINS"`, a little-endian format version, the instrument type, a zero byte,
//! then *features*: a two-character code, a little-endian `u16` length, and
//! that many bytes. Written here, in Furnace's order:
//!
//! - `NA` -- the name, NUL-terminated.
//! - `FM` -- a flags byte (operators enabled in the high nibble, operator count
//!   in the low), three base bytes (algorithm and feedback; LFO sensitivities,
//!   unused on OPL; a four-operator flag), then eight bytes per operator.
//! - `MA` -- macros of the whole voice: algorithm and feedback.
//! - `O1`-`O4` -- macros of each operator.
//!
//! A macro block is a `u16` header length (always 8), then per macro an 8-byte
//! header -- code, length, loop, release, mode, flags, delay, speed -- and one
//! byte per step, ending with a `0xFF` code.
//!
//! # What does not come across exactly
//!
//! - **Time.** A Furnace macro advances once per engine tick, 60 Hz unless the
//!   song says otherwise. The source song's tick is whatever its driver ran at,
//!   so steps are resampled onto 60 Hz, and a macro is cut at 255 ticks.
//! - **Level.** A macro's level step is a distance from the note's own level;
//!   Furnace's is an absolute level that it then scales by volume. The step is
//!   written from the patch's own level, which is the loudest note's.
//! - **Rhythm drums.** A single-operator drum is written as a two-operator
//!   instrument with the drum in the position its slot has on the chip
//!   (hi-hat and tom as operator 1, snare and cymbal as operator 2). That
//!   matches the chip, but how Furnace's drum channels read it is not verified.
//!
//! The format is written at version 219, the last before a block byte was
//! added to `FM` (224): every Furnace that reads this format reads it the same
//! way.

use std::collections::BTreeMap;

use super::macros::PatchMacro;
use super::patch::{OpField, OplPatch, PatchField, PatchKind};
use super::slots::DrumKind;

/// `"FINS"`.
pub const MAGIC: &[u8; 4] = b"FINS";
/// The format version written.
pub const VERSION: u16 = 219;
/// Furnace's instrument type for an OPL voice.
pub const TYPE_OPL: u8 = 14;
/// The engine tick a Furnace macro advances on, in samples at 44100 Hz: 60 Hz.
pub const MACRO_TICK_SAMPLES: u32 = 735;
/// The longest macro the format's one-byte length holds.
const LONGEST_MACRO: usize = 255;
/// A macro's "no loop" and "no release" position.
const NO_POSITION: u8 = 255;

/// The voice-macro codes of an `MA` block.
const MACRO_ALGORITHM: u8 = 8;
const MACRO_FEEDBACK: u8 = 9;

/// The code an operator field's macro has in an `O1`-`O4` block.
const fn operator_macro_code(field: OpField) -> u8 {
    match field {
        OpField::Tremolo => 0,
        OpField::Attack => 1,
        OpField::Decay => 2,
        OpField::Multiplier => 3,
        OpField::Release => 4,
        OpField::SustainLevel => 5,
        OpField::Level => 6,
        OpField::KeyScaleLevel => 15,
        OpField::Sustain => 16,
        OpField::Vibrato => 17,
        OpField::Waveform => 18,
        OpField::Ksr => 19,
    }
}

/// Where each of a patch's operators goes among Furnace's, and how many there
/// are in the file.
///
/// A four-operator voice is stored as chip operators 1, 3, 2, 4. A
/// single-operator drum takes the position its slot has on the chip.
fn operator_layout(kind: PatchKind) -> ([Option<usize>; 4], usize) {
    match kind {
        PatchKind::TwoOp | PatchKind::Drum(DrumKind::BassDrum) => {
            ([Some(0), Some(1), None, None], 2)
        }
        PatchKind::FourOp => ([Some(0), Some(2), Some(1), Some(3)], 4),
        PatchKind::Drum(drum) if drum.is_modulator_slot() => ([Some(0), None, None, None], 2),
        PatchKind::Drum(_) => ([None, Some(0), None, None], 2),
    }
}

/// Appends one feature block.
fn feature(out: &mut Vec<u8>, code: &[u8; 2], data: &[u8]) {
    out.extend_from_slice(code);
    out.extend_from_slice(&(data.len() as u16).to_le_bytes());
    out.extend_from_slice(data);
}

/// Appends one macro: its header and a byte per step. An empty one is skipped,
/// as Furnace skips it.
fn push_macro(block: &mut Vec<u8>, code: u8, values: &[u8]) {
    if values.is_empty() {
        return;
    }
    let values = &values[..values.len().min(LONGEST_MACRO)];
    block.extend_from_slice(&[
        code,
        values.len() as u8,
        NO_POSITION, // loop
        NO_POSITION, // release
        0,           // mode
        0,           // closed in the editor, a plain sequence, one unsigned byte a step
        0,           // delay
        1,           // speed: a step every tick
    ]);
    block.extend_from_slice(values);
}

/// A macro block's fixed start: the length of each macro's header.
fn macro_block() -> Vec<u8> {
    8u16.to_le_bytes().to_vec()
}

/// One field's macro, a value per 60 Hz tick from the key-on to its last step:
/// the patch's own value, then each step in turn, held between.
fn resample(start: u8, steps: &[(u32, u8)], tick_samples: u32) -> Vec<u8> {
    let to_frames = |tick: u32| {
        let samples = u64::from(tick) * u64::from(tick_samples);
        let frame = u64::from(MACRO_TICK_SAMPLES);
        ((samples + frame / 2) / frame) as usize
    };
    let Some(&(last, _)) = steps.last() else {
        return Vec::new();
    };
    let length = (to_frames(last) + 1).min(LONGEST_MACRO);
    let mut values = vec![start; length];
    for &(tick, value) in steps {
        let from = to_frames(tick);
        for slot in values.iter_mut().skip(from) {
            *slot = value;
        }
    }
    values
}

/// Writes a `.fui` file for `patch`, named `name`.
///
/// `motion` is the patch's macro and the tick, in samples, its steps are
/// counted in ([`MotionSet::tick_samples`](super::macros::MotionSet)); `None`
/// writes the instrument alone.
#[must_use]
pub fn write_fui(name: &str, patch: &OplPatch, motion: Option<(&PatchMacro, u32)>) -> Vec<u8> {
    let patch = patch.canonical();
    let (layout, count) = operator_layout(patch.kind);
    let four_op = patch.kind == PatchKind::FourOp;
    // One algorithm number from the connection bits: the first channel's, plus
    // twice the second's for a four-operator voice.
    let algorithm = |first: u8, second: u8| first | (second << 1);

    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.push(TYPE_OPL);
    out.push(0);

    let mut name_data = name.as_bytes().to_vec();
    name_data.retain(|&byte| byte != 0);
    name_data.push(0);
    feature(&mut out, b"NA", &name_data);

    let mut fm = vec![
        // Every operator enabled; two or four of them.
        0xF0 | count as u8,
        (algorithm(patch.connection(0), patch.connection(1)) << 4) | patch.feedback(),
        // The LFO sensitivities are other chips'.
        0,
        if four_op { 0x20 } else { 0 },
    ];
    for position in layout.iter().take(count) {
        let op = position.map(|at| patch.ops[at]).unwrap_or_default();
        fm.extend_from_slice(&[
            (op.get(OpField::Ksr) << 7) | op.get(OpField::Multiplier),
            (op.get(OpField::Sustain) << 7) | op.get(OpField::Level),
            (op.get(OpField::Vibrato) << 5) | op.get(OpField::Attack),
            (op.get(OpField::Tremolo) << 7)
                | (op.get(OpField::KeyScaleLevel) << 5)
                | op.get(OpField::Decay),
            // KVS 2: Furnace's default, "volume moves the operators that are
            // heard" -- which is how the song treats level too.
            2 << 5,
            (op.get(OpField::SustainLevel) << 4) | op.get(OpField::Release),
            0,
            op.get(OpField::Waveform),
        ]);
    }
    feature(&mut out, b"FM", &fm);

    let Some((found, tick_samples)) = motion else {
        return out;
    };
    // Each field's steps, as the absolute values Furnace wants.
    let mut by_field: BTreeMap<PatchField, Vec<(u32, u8)>> = BTreeMap::new();
    for step in &found.steps {
        let own = match step.field {
            PatchField::Op { op, .. } => patch.ops[usize::from(op)].level(),
            _ => 0,
        };
        by_field
            .entry(step.field)
            .or_default()
            .push((step.tick, step.value_for([own; 4])));
    }
    let steps_of = |field: PatchField| by_field.get(&field).map_or(&[][..], Vec::as_slice);

    // The voice's own macros: feedback, and the connection bits as one
    // algorithm number.
    let mut voice = macro_block();
    let first = resample(
        patch.connection(0),
        steps_of(PatchField::Connection(0)),
        tick_samples,
    );
    let second = resample(
        patch.connection(1),
        steps_of(PatchField::Connection(1)),
        tick_samples,
    );
    let algorithms: Vec<u8> = (0..first.len().max(second.len()))
        .map(|at| {
            // Whichever bit's macro is shorter holds its last value.
            let bit =
                |values: &[u8], own: u8| values.get(at).or(values.last()).copied().unwrap_or(own);
            algorithm(
                bit(&first, patch.connection(0)),
                bit(&second, patch.connection(1)),
            )
        })
        .collect();
    push_macro(&mut voice, MACRO_ALGORITHM, &algorithms);
    push_macro(
        &mut voice,
        MACRO_FEEDBACK,
        &resample(
            patch.feedback(),
            steps_of(PatchField::Feedback),
            tick_samples,
        ),
    );
    if voice.len() > 2 {
        voice.push(0xFF);
        feature(&mut out, b"MA", &voice);
    }

    for (position, slot) in layout.iter().take(count).enumerate() {
        let Some(at) = *slot else { continue };
        let mut block = macro_block();
        // In the order Furnace writes them, which is by macro code.
        let mut fields = OpField::ALL;
        fields.sort_by_key(|&field| operator_macro_code(field));
        for field in fields {
            let patch_field = PatchField::Op {
                op: at as u8,
                field,
            };
            push_macro(
                &mut block,
                operator_macro_code(field),
                &resample(patch.get(patch_field), steps_of(patch_field), tick_samples),
            );
        }
        if block.len() > 2 {
            block.push(0xFF);
            feature(&mut out, &[b'O', b'1' + position as u8], &block);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opl_patch::macros::{self, MacroStep};
    use crate::opl_patch::patch::Operator;
    use crate::opl_patch::test_song::{PIANO_CAR, PIANO_MOD, Song, enveloped_note, op};
    use crate::song::OplType;

    fn two_op() -> OplPatch {
        let mut patch = OplPatch::blank(PatchKind::TwoOp);
        // AM, sustaining, KSR, multiplier 1; KSL 2, level 0x1A; AR 15 DR 2; SL 5
        // RR 3; waveform 1.
        patch.ops[0] = Operator::from_bytes([0xB1, 0x9A, 0xF2, 0x53, 0x01]);
        // Vibrato, multiplier 2; level 4; AR 15 DR 3; SL 7 RR 4; waveform 2.
        patch.ops[1] = Operator::from_bytes([0x42, 0x04, 0xF3, 0x74, 0x02]);
        // Feedback 5, additive.
        patch.fb_conn = [0x0B, 0];
        patch
    }

    /// A file assembled by hand from Furnace's writer, not by the code under
    /// test.
    #[test]
    fn a_two_operator_instrument_is_the_bytes_furnace_writes() {
        let mut golden = Vec::new();
        golden.extend_from_slice(b"FINS");
        golden.extend_from_slice(&[219, 0]); // version, little-endian
        golden.extend_from_slice(&[14, 0]); // OPL, reserved
        golden.extend_from_slice(b"NA");
        golden.extend_from_slice(&[5, 0]);
        golden.extend_from_slice(b"Lead\0");
        golden.extend_from_slice(b"FM");
        golden.extend_from_slice(&[20, 0]);
        golden.extend_from_slice(&[
            0xF2, // four enable bits, two operators
            0x15, // algorithm 1 (additive), feedback 5
            0x00, 0x00, // no LFO sensitivities; not four-operator
            // Operator 1, the modulator:
            0x81, // KSR, multiplier 1
            0x9A, // sustaining, level 0x1A
            0x0F, // attack 15
            0xC2, // tremolo, KSL 2, decay 2
            0x40, // KVS 2
            0x53, // sustain level 5, release 3
            0x00, 0x01, // waveform 1
            // Operator 2, the carrier:
            0x02, // multiplier 2
            0x04, // level 4
            0x2F, // vibrato, attack 15
            0x03, // decay 3
            0x40, // KVS 2
            0x74, // sustain level 7, release 4
            0x00, 0x02, // waveform 2
        ]);
        assert_eq!(write_fui("Lead", &two_op(), None), golden);
    }

    #[test]
    fn a_four_operator_voice_is_stored_as_operators_1_3_2_4() {
        let mut patch = OplPatch::blank(PatchKind::FourOp);
        for (index, op) in patch.ops.iter_mut().enumerate() {
            // Tell them apart by multiplier: 1, 2, 3, 4.
            *op = Operator::from_bytes([index as u8 + 1, 0, 0, 0, 0]);
        }
        // Feedback 3; the first channel serial, the second additive.
        patch.fb_conn = [0x06, 0x01];
        let bytes = write_fui("", &patch, None);
        // Header (8), an empty name (NA, 1 byte), then FM.
        let fm = &bytes[8 + 5..];
        assert_eq!(&fm[..2], b"FM");
        assert_eq!(u16::from_le_bytes([fm[2], fm[3]]), 4 + 4 * 8);
        let data = &fm[4..];
        assert_eq!(data[0], 0xF4, "four operators");
        assert_eq!(data[1], 0x23, "algorithm 2 (bits 0,1), feedback 3");
        assert_eq!(data[3], 0x20, "the four-operator flag");
        let multipliers: Vec<u8> = (0..4).map(|at| data[4 + at * 8] & 0x0F).collect();
        assert_eq!(multipliers, [1, 3, 2, 4]);
    }

    #[test]
    fn a_single_operator_drum_sits_where_its_slot_is() {
        let operator = Operator::from_bytes([0x05, 0x00, 0xF7, 0xB5, 0x00]);
        for (drum, position) in [
            (DrumKind::HiHat, 0),
            (DrumKind::Tom, 0),
            (DrumKind::Snare, 1),
            (DrumKind::Cymbal, 1),
        ] {
            let mut patch = OplPatch::blank(PatchKind::Drum(drum));
            patch.ops[0] = operator;
            let bytes = write_fui("", &patch, None);
            let data = &bytes[8 + 5 + 4..];
            assert_eq!(data[0], 0xF2, "{drum:?}");
            let multipliers = [data[4] & 0x0F, data[12] & 0x0F];
            let mut expected = [0, 0];
            expected[position] = 5;
            assert_eq!(multipliers, expected, "{drum:?}");
        }
    }

    /// The whole macro block for a level envelope, by hand.
    #[test]
    fn a_macro_goes_in_its_operators_block_as_absolute_values() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        for level in [4, 10, 4] {
            enveloped_note(&mut song, level, 2, 6);
        }
        let set = song.extract();
        let motion = macros::analyse(&set);
        let found = motion.patches[0].patch_macro.as_ref().unwrap();
        // The patch is the loudest note's: carrier level 4.
        assert_eq!(set.patches[0].patch.ops[1].level(), 4);

        let bytes = write_fui(
            "Env",
            &set.patches[0].patch,
            Some((found, motion.tick_samples)),
        );
        let plain = write_fui("Env", &set.patches[0].patch, None);
        assert_eq!(&bytes[..plain.len()], &plain[..], "the instrument first");
        let block = &bytes[plain.len()..];
        assert_eq!(
            block,
            [
                b'O', b'2', // the carrier is Furnace's operator 2
                15, 0, // block length
                8, 0, // macro header length
                6, // TL
                4, // four ticks long
                255, 255, // no loop, no release
                0, 0, 0, 1, // mode, flags, delay, speed
                4, 6, 8, 10, // the level at ticks 0-3: the patch's, then each step
                0xFF,
            ]
        );
    }

    #[test]
    fn steps_are_resampled_onto_furnaces_sixty_hertz() {
        // A 30 Hz driver: its tick is two of Furnace's.
        assert_eq!(resample(1, &[(1, 5), (2, 9)], 1470), [1, 1, 5, 5, 9]);
        // A 120 Hz driver: two of its ticks to one of Furnace's, rounding to
        // the nearest; a step that lands on the same tick as a later one loses.
        assert_eq!(resample(0, &[(1, 3), (2, 7), (4, 9)], 368), [0, 7, 9]);
        // Nothing to step: no macro.
        assert_eq!(resample(3, &[], 735), [0u8; 0]);
        // A step far beyond what the format's length byte holds is cut off.
        assert_eq!(resample(0, &[(1000, 1)], 735).len(), 255);
    }

    #[test]
    fn voice_macros_go_in_ma_and_connection_bits_become_one_algorithm() {
        let patch = two_op();
        let found = PatchMacro {
            steps: vec![
                MacroStep {
                    tick: 1,
                    field: PatchField::Feedback,
                    value: 2,
                },
                MacroStep {
                    tick: 2,
                    field: PatchField::Connection(0),
                    value: 0,
                },
                MacroStep {
                    tick: 1,
                    field: op(0, OpField::Waveform),
                    value: 3,
                },
            ],
            carriers: 2,
        };
        let bytes = write_fui("", &patch, Some((&found, 735)));
        let plain = write_fui("", &patch, None);
        let rest = &bytes[plain.len()..];
        assert_eq!(&rest[..2], b"MA");
        let length = usize::from(u16::from_le_bytes([rest[2], rest[3]]));
        assert_eq!(
            &rest[4..4 + length],
            [
                8, 0, //
                8, 3, 255, 255, 0, 0, 0, 1, // algorithm, three ticks
                1, 1, 0, // additive, additive, then serial
                9, 2, 255, 255, 0, 0, 0, 1, // feedback, two ticks
                5, 2, //
                0xFF,
            ]
        );
        // Then the modulator's waveform, in operator 1's block.
        let rest = &rest[4 + length..];
        assert_eq!(&rest[..2], b"O1");
        assert_eq!(&rest[4..], [8, 0, 18, 2, 255, 255, 0, 0, 0, 1, 1, 3, 0xFF]);
    }

    #[test]
    fn an_instrument_with_no_macro_has_no_macro_blocks() {
        let found = PatchMacro {
            steps: Vec::new(),
            carriers: 0,
        };
        assert_eq!(
            write_fui("x", &two_op(), Some((&found, 735))),
            write_fui("x", &two_op(), None)
        );
    }
}
