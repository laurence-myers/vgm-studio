//! Hearing one patch on its own: a tiny synthesised VGM that keys it once.
//!
//! The audition is an ordinary YMF262 file -- a header, a dozen writes, a wait,
//! a key-off and a tail -- so it plays through whatever plays any other VGM,
//! with the cores and the mix the user has chosen. No second audio path exists
//! to drift from the first.
//!
//! It is always a YMF262, whatever chip the patch came from: an OPL3 plays
//! every OPL2 patch as the OPL2 does, and nothing else can play a four-operator
//! one.

use super::extract::Pitch;
use super::patch::{OplPatch, PatchKind};
use super::slots::{
    FEEDBACK_CONNECTION, FOUR_OP_ENABLE, FREQUENCY_LOW, KEY_ON, KEY_ON_BIT, OPERATOR_REGISTERS,
    OPL3_ENABLE, RHYTHM_BIT,
};
use crate::error::Result;
use crate::regdata::PERCUSSION_REGISTER;
use crate::song::OplType;
use crate::util::VGM_SAMPLE_RATE;
use crate::vgm::VgmFile;
use crate::vgm::data::{append_wait, command};
use crate::vgm::header::offset;
use crate::vgm::io::{put_chip_clocks, synthesise_header};

/// Both stereo outputs on, for a `0xC0` write. A YMF262 in OPL3 mode sounds
/// nothing on a channel with neither bit set.
pub(super) const PAN_BOTH: u8 = 0x30;

/// How to play the patch being auditioned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Audition {
    /// The pitch to key. A zero frequency number plays [`Audition::A440`]
    /// instead -- a drum patch read from a song that never set one is silent
    /// otherwise.
    pub pitch: Pitch,
    /// The tremolo (`0x80`) and vibrato (`0x40`) depth bits of `0xBD`, which
    /// are the chip's, not the patch's, but change how its LFOs sound.
    pub depth: u8,
    /// How long the key is held.
    pub hold_ms: u32,
    /// How long to keep playing after the key-off, for the release to ring out.
    pub release_ms: u32,
}

impl Audition {
    /// Concert A: frequency number 577 in block 4.
    pub const A440: Pitch = Pitch {
        fnum: 0x241,
        block: 4,
    };
}

impl Default for Audition {
    fn default() -> Self {
        Self {
            pitch: Self::A440,
            depth: 0,
            hold_ms: 600,
            release_ms: 900,
        }
    }
}

fn samples(ms: u32) -> u64 {
    u64::from(ms) * u64::from(VGM_SAMPLE_RATE) / 1000
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// A YMF262 VGM named `name` that keys `patch` once, as `audition` says.
///
/// # Errors
/// If the assembled file does not read back -- which would be a bug here, not
/// bad input.
pub fn audition_vgm(name: &str, patch: &OplPatch, audition: Audition) -> Result<VgmFile> {
    let patch = patch.canonical();
    let pitch = if audition.pitch.fnum == 0 {
        Audition::A440
    } else {
        audition.pitch
    };
    let depth = audition.depth & 0xC0;
    // A melodic voice plays on the first channel (and its pair); a drum on the
    // channel rhythm mode gives it.
    let channel = match patch.kind {
        PatchKind::Drum(drum) => drum.channel(),
        PatchKind::TwoOp | PatchKind::FourOp => 0,
    };

    let mut stream = Vec::new();
    let low = |stream: &mut Vec<u8>, reg: u8, value: u8| {
        stream.extend_from_slice(&[command::YMF262_PORT_0, reg, value]);
    };
    // OPL3 mode first: it is what unlocks the eight waveforms and the pairs.
    stream.extend_from_slice(&[command::YMF262_PORT_1, OPL3_ENABLE, 0x01]);
    let pairs = u8::from(patch.kind == PatchKind::FourOp);
    stream.extend_from_slice(&[command::YMF262_PORT_1, FOUR_OP_ENABLE, pairs]);
    low(&mut stream, PERCUSSION_REGISTER, depth);

    let (slots, count) = patch.kind.slots(channel);
    for (op, &slot) in slots[..count].iter().enumerate() {
        for (group, base) in OPERATOR_REGISTERS.iter().enumerate() {
            low(&mut stream, base + slot, patch.ops[op].byte(group));
        }
    }
    for (which, feedback) in patch.kind.feedback_channels(channel).iter().enumerate() {
        if let Some(feedback) = feedback {
            low(
                &mut stream,
                FEEDBACK_CONNECTION + feedback,
                patch.fb_conn[which] | PAN_BOTH,
            );
        }
    }

    let pitch_high = (pitch.block & 0x07) << 2 | ((pitch.fnum >> 8) & 0x03) as u8;
    match patch.kind {
        PatchKind::Drum(drum) => {
            // The drums take their pitch from channels 7-9 between them (the
            // noise generator reads two of them at once), so all three get it;
            // their own key bits stay off.
            for rhythm_channel in 6..9 {
                low(
                    &mut stream,
                    FREQUENCY_LOW + rhythm_channel,
                    pitch.fnum as u8,
                );
                low(&mut stream, KEY_ON + rhythm_channel, pitch_high);
                if rhythm_channel != channel || patch.kind.feedback_channels(channel)[0].is_none() {
                    low(&mut stream, FEEDBACK_CONNECTION + rhythm_channel, PAN_BOTH);
                }
            }
            low(&mut stream, PERCUSSION_REGISTER, depth | RHYTHM_BIT);
            low(
                &mut stream,
                PERCUSSION_REGISTER,
                depth | RHYTHM_BIT | drum.key_bit(),
            );
            append_wait(&mut stream, samples(audition.hold_ms));
            low(&mut stream, PERCUSSION_REGISTER, depth | RHYTHM_BIT);
        }
        PatchKind::TwoOp | PatchKind::FourOp => {
            low(&mut stream, FREQUENCY_LOW + channel, pitch.fnum as u8);
            low(&mut stream, KEY_ON + channel, pitch_high | KEY_ON_BIT);
            append_wait(&mut stream, samples(audition.hold_ms));
            low(&mut stream, KEY_ON + channel, pitch_high);
        }
    }
    append_wait(&mut stream, samples(audition.release_ms));

    let total = samples(audition.hold_ms) + samples(audition.release_ms);
    ymf262_vgm(name, &stream, total)
}

/// A YMF262 VGM named `name` whose commands are `stream` (with no end marker)
/// and which lasts `total_samples`.
///
/// # Errors
/// If the assembled file does not read back -- a bug in the caller's stream.
pub(super) fn ymf262_vgm(name: &str, stream: &[u8], total_samples: u64) -> Result<VgmFile> {
    let mut bytes = synthesise_header();
    put_chip_clocks(&mut bytes, OplType::Opl3)?;
    put_u32(
        &mut bytes,
        offset::TOTAL_SAMPLES,
        u32::try_from(total_samples).unwrap_or(u32::MAX),
    );
    bytes.extend_from_slice(stream);
    bytes.push(command::END);
    let eof = (bytes.len() - offset::EOF) as u32;
    put_u32(&mut bytes, offset::EOF, eof);
    crate::vgm::file::read(name, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opl_patch::slots::DrumKind;
    use crate::opl_patch::{ExtractOptions, Operator, extract_vgm};

    fn piano() -> OplPatch {
        let mut patch = OplPatch::blank(PatchKind::TwoOp);
        patch.ops[0] = Operator::from_bytes([0x21, 0x1A, 0xF2, 0x53, 0x05]);
        patch.ops[1] = Operator::from_bytes([0x01, 0x04, 0xF3, 0x74, 0x00]);
        patch.fb_conn = [0x08, 0];
        patch
    }

    /// The audition is a real song: extracting it gives back the patch it was
    /// built from, played once at the pitch asked for.
    fn round_trip(patch: OplPatch) {
        let audition = Audition {
            pitch: Pitch {
                fnum: 0x198,
                block: 3,
            },
            ..Audition::default()
        };
        let file = audition_vgm("audition.vgm", &patch, audition).unwrap();
        assert!(file.is_opl());
        let set = extract_vgm(&file, ExtractOptions::default()).unwrap();
        assert_eq!(set.patches.len(), 1, "{:?}", patch.kind);
        assert_eq!(set.notes.len(), 1);
        assert_eq!(set.patches[0].patch, patch.canonical());
        assert_eq!(set.notes[0].pitch, audition.pitch);
        assert!(!set.patches[0].assumed_defaults);
        assert!(!set.patches[0].masked_waveform);
        // The single-operator drums read no 0xC0 register to report a pan from.
        if patch.kind.feedback_channels(0)[0].is_some() {
            assert_eq!(set.patches[0].pan, PAN_BOTH);
        }
        // Held for 600 ms, then released.
        assert_eq!(set.notes[0].end_samples, Some(26_460));
        assert_eq!(
            file.stream().unwrap().total_samples(),
            u64::from(file.total_samples())
        );
        assert_eq!(file.total_ms(), 1500);
    }

    #[test]
    fn a_two_operator_patch_auditions_as_itself() {
        round_trip(piano());
    }

    #[test]
    fn a_four_operator_patch_auditions_as_itself() {
        let mut patch = OplPatch::blank(PatchKind::FourOp);
        patch.ops = [
            Operator::from_bytes([0x21, 0x1A, 0xF2, 0x53, 0x05]),
            Operator::from_bytes([0x01, 0x10, 0xF3, 0x74, 0x00]),
            Operator::from_bytes([0x02, 0x08, 0xD4, 0x25, 0x06]),
            Operator::from_bytes([0x01, 0x00, 0xD5, 0x36, 0x01]),
        ];
        patch.fb_conn = [0x06, 0x01];
        round_trip(patch);
    }

    #[test]
    fn every_drum_auditions_as_itself() {
        for drum in DrumKind::ALL {
            let mut patch = piano();
            patch.kind = PatchKind::Drum(drum);
            round_trip(patch.canonical());
        }
    }

    #[test]
    fn a_patch_with_no_pitch_plays_concert_a() {
        let audition = Audition {
            pitch: Pitch::default(),
            ..Audition::default()
        };
        let file = audition_vgm("audition.vgm", &piano(), audition).unwrap();
        let set = extract_vgm(&file, ExtractOptions::default()).unwrap();
        assert_eq!(set.notes[0].pitch, Audition::A440);
    }

    #[test]
    fn the_lfo_depths_ride_along() {
        let audition = Audition {
            depth: 0xC0,
            ..Audition::default()
        };
        let file = audition_vgm("audition.vgm", &piano(), audition).unwrap();
        let set = extract_vgm(&file, ExtractOptions::default()).unwrap();
        assert_eq!(set.patches[0].depth, 0xC0);
    }
}
