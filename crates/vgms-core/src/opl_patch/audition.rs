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
//!
//! The writes themselves are [`LiveVoices`]': the audition is one key of the
//! Instruments keyboard, struck and let go, written down with the time
//! between. There is one account of how a patch is put on the chip, so the
//! Audition button and a key cannot come to play an instrument differently.

use super::extract::Pitch;
use super::live::{LiveVoices, push_writes, ymf262_vgm};
use super::patch::OplPatch;
use crate::error::Result;
use crate::util::VGM_SAMPLE_RATE;
use crate::vgm::VgmFile;
use crate::vgm::data::append_wait;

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

/// The one key an audition strikes. Any name would do: nothing else is held.
const KEY: u8 = 0;

/// A YMF262 VGM named `name` that keys `patch` once, as `audition` says.
///
/// # Errors
/// If the assembled file does not read back -- which would be a bug here, not
/// bad input.
pub fn audition_vgm(name: &str, patch: &OplPatch, audition: Audition) -> Result<VgmFile> {
    let pitch = if audition.pitch.fnum == 0 {
        Audition::A440
    } else {
        audition.pitch
    };
    let (hold, release) = (samples(audition.hold_ms), samples(audition.release_ms));
    // A keyboard with nothing held: its first key sets the chip up -- OPL3
    // mode, which is what unlocks the eight waveforms and the pairs -- loads
    // the patch on its first voice and keys it.
    let mut voices = LiveVoices::new();
    let mut stream = Vec::new();
    push_writes(
        &mut stream,
        &voices.key_on(patch, KEY, pitch, audition.depth),
    );
    append_wait(&mut stream, hold);
    push_writes(&mut stream, &voices.note_off(KEY));
    append_wait(&mut stream, release);
    ymf262_vgm(name, &stream, hold + release)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opl_patch::live::PAN_BOTH;
    use crate::opl_patch::slots::DrumKind;
    use crate::opl_patch::{ExtractOptions, Operator, PatchKind, extract_vgm};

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
