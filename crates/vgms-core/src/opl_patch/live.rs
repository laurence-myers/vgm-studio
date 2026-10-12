//! Playing a patch by hand: the register writes that key a note *now*.
//!
//! A song is a log written before it is heard. A keyboard cannot work that way
//! -- how long a key is held is not known when it goes down -- so
//! [`LiveVoices`] turns "this key went down" and "this key came up" into the
//! register writes for them, to be made on a chip that is already running.
//! What it runs is [`keyboard_bed_vgm`], a song with no notes in it at all.
//!
//! This is also the one account of how a patch is put on the chip. The
//! audition ([`super::audition`]) is a single key struck and let go, with the
//! writes this module makes for it written down as a VGM.
//!
//! The chip is always a YMF262: it plays every OPL2 patch as an OPL2 does, and
//! nothing else can play a four-operator one.
//!
//! # Voices
//!
//! A two-operator patch plays on the low register file's nine channels, so
//! nine notes can sound at once; a four-operator one on the six pairs the chip
//! has, three to a file; a drum is one voice, because rhythm mode has one of
//! each. A note takes the channel that has been silent longest, so a release
//! rings out for as long as there is anywhere else to play, and when every
//! channel is held the oldest note gives its up.
//!
//! Each channel remembers the patch its operators were last loaded with. A
//! second note of the same instrument is then two writes -- pitch and key --
//! rather than a dozen, which matters to a core that paces its writes.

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

/// How long the bed is. Not how long a keyboard can be played: whoever plays
/// the bed loops it, end to start, for as long as the keyboard is in use (the
/// engine's loop leaves the chip alone, so held notes cross the seam). Long
/// only so that the seam comes round seldom.
const BED_SECONDS: u64 = 600;

/// The rate a YMF262 at the canonical clock steps its oscillators:
/// 14.318 MHz over 288.
const PHASE_RATE: f64 = 14_318_180.0 / 288.0;

/// The highest MIDI note.
pub const NOTE_MAX: u8 = 127;

/// One register write to the keyboard's YMF262.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegWrite {
    /// The register file: `0` low, `1` high.
    pub port: u8,
    pub reg: u8,
    pub value: u8,
}

const fn low(reg: u8, value: u8) -> RegWrite {
    RegWrite {
        port: 0,
        reg,
        value,
    }
}

/// A silent YMF262 VGM named `name`: OPL3 mode on, nothing keyed, and ten
/// minutes of nothing after it -- the song a keyboard's notes are written into.
///
/// Meant to be looped whole, every row of it, for as long as the keyboard is
/// played; played once it simply ends, and takes the held notes with it.
///
/// # Errors
/// If the assembled file does not read back -- which would be a bug here, not
/// bad input.
pub fn keyboard_bed_vgm(name: &str) -> Result<VgmFile> {
    let total = BED_SECONDS * u64::from(VGM_SAMPLE_RATE);
    let mut stream = vec![command::YMF262_PORT_1, OPL3_ENABLE, 0x01];
    append_wait(&mut stream, total);
    ymf262_vgm(name, &stream, total)
}

/// Both stereo outputs on, for a `0xC0` write. A YMF262 in OPL3 mode sounds
/// nothing on a channel with neither bit set.
pub(super) const PAN_BOTH: u8 = 0x30;

/// Appends `writes` to a YMF262 command stream, as the VGM commands that make
/// them: what was played by hand, written down.
pub(super) fn push_writes(stream: &mut Vec<u8>, writes: &[RegWrite]) {
    for write in writes {
        let opcode = if write.port == 0 {
            command::YMF262_PORT_0
        } else {
            command::YMF262_PORT_1
        };
        stream.extend_from_slice(&[opcode, write.reg, write.value]);
    }
}

/// A YMF262 VGM named `name` whose commands are `stream` (with no end marker)
/// and which lasts `total_samples`.
///
/// # Errors
/// If the assembled file does not read back -- a bug in the caller's stream.
pub(super) fn ymf262_vgm(name: &str, stream: &[u8], total_samples: u64) -> Result<VgmFile> {
    let put_u32 = |bytes: &mut [u8], at: usize, value: u32| {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    };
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

/// The pitch of MIDI note `note` (69 is concert A) as a YMF262 holds it: the
/// lowest block that can reach it, which is the one with the finest frequency
/// number.
///
/// Worked from the chip's real rate rather than the 50 kHz the classic AdLib
/// note tables assume, so it is in tune with other instruments, where those
/// tables run about nine cents flat.
#[must_use]
pub fn note_pitch(note: u8) -> Pitch {
    let hertz = 440.0 * 2f64.powf((f64::from(note.min(NOTE_MAX)) - 69.0) / 12.0);
    for block in 0..8u8 {
        let fnum = (hertz * f64::from(1u32 << (20 - block)) / PHASE_RATE).round();
        if fnum <= 1023.0 {
            return Pitch {
                fnum: fnum as u16,
                block,
            };
        }
    }
    // Past the top of the chip's range: as high as it goes.
    Pitch {
        fnum: 1023,
        block: 7,
    }
}

/// The high pitch byte of a `0xB0` register: the block and the frequency
/// number's top two bits, the key bit clear.
const fn pitch_high(pitch: Pitch) -> u8 {
    (pitch.block & 0x07) << 2 | ((pitch.fnum >> 8) & 0x03) as u8
}

/// How the chip is set up: what kind of voice it plays, and its LFO depths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    kind: PatchKind,
    /// The tremolo and vibrato depth bits of `0xBD`.
    depth: u8,
}

impl Layout {
    /// The `(port, channel)` of every voice the layout has: the first channel
    /// of each pair, for a four-operator one.
    fn channels(self) -> Vec<(u8, u8)> {
        match self.kind {
            PatchKind::TwoOp => (0..9).map(|channel| (0, channel)).collect(),
            PatchKind::FourOp => (0..2)
                .flat_map(|port| (0..3).map(move |channel| (port, channel)))
                .collect(),
            PatchKind::Drum(drum) => vec![(0, drum.channel())],
        }
    }

    /// The `0xBD` byte with no drum keyed.
    const fn rhythm_register(self) -> u8 {
        match self.kind {
            PatchKind::Drum(_) => self.depth | RHYTHM_BIT,
            PatchKind::TwoOp | PatchKind::FourOp => self.depth,
        }
    }
}

/// One channel (or pair) the keyboard can play a note on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Voice {
    port: u8,
    channel: u8,
    /// The note it is holding, and the pitch that was keyed for it.
    held: Option<(u8, Pitch)>,
    /// When it was last keyed or let go, in [`LiveVoices::clock`] ticks; zero
    /// for one never used.
    stamp: u64,
    /// The patch its operator registers hold.
    loaded: Option<OplPatch>,
}

/// The notes a keyboard is holding on a YMF262, and what the chip holds for
/// them. Every method returns the register writes that make it so, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveVoices {
    /// `None` until the first note sets the chip up.
    layout: Option<Layout>,
    voices: Vec<Voice>,
    /// Counts key-ons and key-offs, to tell which voice is oldest.
    clock: u64,
}

impl LiveVoices {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether any note is being held.
    #[must_use]
    pub fn is_holding(&self) -> bool {
        self.voices.iter().any(|voice| voice.held.is_some())
    }

    /// The notes being held, in no particular order.
    #[must_use]
    pub fn held_notes(&self) -> Vec<u8> {
        self.voices
            .iter()
            .filter_map(|voice| voice.held.map(|(note, _)| note))
            .collect()
    }

    /// Keys `note` with `patch`. `depth` is the chip's tremolo and vibrato
    /// depth bits (`0xBD` bits 7-6), which are not the patch's but change how
    /// its LFOs sound.
    ///
    /// A note already held is struck again on its own channel. A patch of
    /// another kind than the one being played -- or other depths -- sets the
    /// chip up afresh, which lets go of everything held.
    pub fn note_on(&mut self, patch: &OplPatch, note: u8, depth: u8) -> Vec<RegWrite> {
        let note = note.min(NOTE_MAX);
        self.key_on(patch, note, note_pitch(note), depth)
    }

    /// [`Self::note_on`] at a pitch of the caller's choosing: `key` is only
    /// the name the note is let go by ([`Self::note_off`]). For a note that is
    /// not one of a keyboard's -- an audition plays an instrument at the pitch
    /// its song does, which need not be a note of any scale.
    pub fn key_on(&mut self, patch: &OplPatch, key: u8, pitch: Pitch, depth: u8) -> Vec<RegWrite> {
        let patch = patch.canonical();
        let note = key;
        let layout = Layout {
            kind: patch.kind,
            depth: depth & 0xC0,
        };
        let mut writes = Vec::new();
        if self.layout != Some(layout) {
            writes.extend(self.release_all());
            writes.push(RegWrite {
                port: 1,
                reg: OPL3_ENABLE,
                value: 0x01,
            });
            // All six pairs or none: the keyboard plays one kind at a time.
            writes.push(RegWrite {
                port: 1,
                reg: FOUR_OP_ENABLE,
                value: if patch.kind == PatchKind::FourOp {
                    0x3F
                } else {
                    0x00
                },
            });
            writes.push(low(PERCUSSION_REGISTER, layout.rhythm_register()));
            self.layout = Some(layout);
            // The operator registers are laid out differently for each kind, so
            // nothing a channel held before is known to be what it holds now.
            self.voices = layout
                .channels()
                .into_iter()
                .map(|(port, channel)| Voice {
                    port,
                    channel,
                    held: None,
                    stamp: 0,
                    loaded: None,
                })
                .collect();
        }

        self.clock += 1;
        let clock = self.clock;
        let Some(voice) = self.allocate(note) else {
            return writes;
        };
        match layout.kind {
            PatchKind::Drum(drum) => {
                let idle = layout.rhythm_register();
                if voice.held.is_some() {
                    writes.push(low(PERCUSSION_REGISTER, idle));
                }
                if voice.loaded != Some(patch) {
                    load(&mut writes, voice, &patch);
                    // The drums that read no `0xC0` of their own still need
                    // their channels' outputs on.
                    for rhythm_channel in 6..9 {
                        if rhythm_channel != voice.channel
                            || patch.kind.feedback_channels(voice.channel)[0].is_none()
                        {
                            writes.push(low(FEEDBACK_CONNECTION + rhythm_channel, PAN_BOTH));
                        }
                    }
                }
                // The drums take their pitch from channels 7-9 between them
                // (the noise generator reads two at once), so all three get
                // it; their own key bits stay off.
                for rhythm_channel in 6..9 {
                    writes.push(low(FREQUENCY_LOW + rhythm_channel, pitch.fnum as u8));
                    writes.push(low(KEY_ON + rhythm_channel, pitch_high(pitch)));
                }
                writes.push(low(PERCUSSION_REGISTER, idle | drum.key_bit()));
            }
            PatchKind::TwoOp | PatchKind::FourOp => {
                let port = voice.port;
                if let Some((_, was)) = voice.held {
                    // Struck again, or taken from an older note: the key has
                    // to come up before it can go down.
                    writes.push(RegWrite {
                        port,
                        reg: KEY_ON + voice.channel,
                        value: pitch_high(was),
                    });
                }
                if voice.loaded != Some(patch) {
                    load(&mut writes, voice, &patch);
                }
                writes.push(RegWrite {
                    port,
                    reg: FREQUENCY_LOW + voice.channel,
                    value: pitch.fnum as u8,
                });
                writes.push(RegWrite {
                    port,
                    reg: KEY_ON + voice.channel,
                    value: pitch_high(pitch) | KEY_ON_BIT,
                });
            }
        }
        voice.held = Some((note, pitch));
        voice.stamp = clock;
        voice.loaded = Some(patch);
        writes
    }

    /// Lets go of `note`. Nothing, if it is not being held.
    pub fn note_off(&mut self, note: u8) -> Vec<RegWrite> {
        let Some(layout) = self.layout else {
            return Vec::new();
        };
        self.clock += 1;
        let clock = self.clock;
        let mut writes = Vec::new();
        for voice in &mut self.voices {
            if voice.held.is_some_and(|(held, _)| held == note) {
                writes.push(key_off(layout, voice));
                voice.held = None;
                voice.stamp = clock;
            }
        }
        writes
    }

    /// Lets go of every note.
    pub fn release_all(&mut self) -> Vec<RegWrite> {
        let Some(layout) = self.layout else {
            return Vec::new();
        };
        self.clock += 1;
        let clock = self.clock;
        let mut writes = Vec::new();
        for voice in &mut self.voices {
            if voice.held.is_some() {
                writes.push(key_off(layout, voice));
                voice.held = None;
                voice.stamp = clock;
            }
        }
        writes
    }

    /// Brings the notes being held up to date with `patch`: a knob turned
    /// under a held key is heard on it. Only the registers that differ are
    /// written. Nothing, for a patch of another kind than the one playing --
    /// its registers are not these voices' to take.
    pub fn retouch(&mut self, patch: &OplPatch) -> Vec<RegWrite> {
        let patch = patch.canonical();
        let mut writes = Vec::new();
        if self.layout.is_none_or(|layout| layout.kind != patch.kind) {
            return writes;
        }
        for voice in &mut self.voices {
            if voice.held.is_none() {
                continue;
            }
            let Some(was) = voice.loaded else {
                continue;
            };
            let all = patch_writes(voice, &patch);
            let before = patch_writes(voice, &was);
            writes.extend(
                all.into_iter()
                    .zip(before)
                    .filter(|(now, then)| now != then)
                    .map(|(now, _)| now),
            );
            voice.loaded = Some(patch);
        }
        writes
    }

    /// The voice to play `note` on: the one already holding it, else the one
    /// silent longest, else the one held longest.
    fn allocate(&mut self, note: u8) -> Option<&mut Voice> {
        let index = self
            .voices
            .iter()
            .position(|voice| voice.held.is_some_and(|(held, _)| held == note))
            .or_else(|| {
                self.voices
                    .iter()
                    .enumerate()
                    .filter(|(_, voice)| voice.held.is_none())
                    .min_by_key(|(_, voice)| voice.stamp)
                    .map(|(index, _)| index)
            })
            .or_else(|| {
                self.voices
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, voice)| voice.stamp)
                    .map(|(index, _)| index)
            })?;
        self.voices.get_mut(index)
    }
}

/// The write that lets go of `voice`'s note.
fn key_off(layout: Layout, voice: &Voice) -> RegWrite {
    match layout.kind {
        PatchKind::Drum(_) => low(PERCUSSION_REGISTER, layout.rhythm_register()),
        PatchKind::TwoOp | PatchKind::FourOp => RegWrite {
            port: voice.port,
            reg: KEY_ON + voice.channel,
            value: voice.held.map_or(0, |(_, pitch)| pitch_high(pitch)),
        },
    }
}

/// Every register write that puts `patch` on `voice`: its operators' five
/// bytes each, then the feedback and connection bytes with both outputs on.
/// Always the same registers in the same order for a given kind, so two
/// patches' writes can be compared pairwise.
fn patch_writes(voice: &Voice, patch: &OplPatch) -> Vec<RegWrite> {
    let mut writes = Vec::new();
    let (slots, count) = patch.kind.slots(voice.channel);
    for (op, &slot) in slots[..count].iter().enumerate() {
        for (group, base) in OPERATOR_REGISTERS.iter().enumerate() {
            writes.push(RegWrite {
                port: voice.port,
                reg: base + slot,
                value: patch.ops[op].byte(group),
            });
        }
    }
    for (which, feedback) in patch
        .kind
        .feedback_channels(voice.channel)
        .iter()
        .enumerate()
    {
        if let Some(feedback) = feedback {
            writes.push(RegWrite {
                port: voice.port,
                reg: FEEDBACK_CONNECTION + feedback,
                value: patch.fb_conn[which] | PAN_BOTH,
            });
        }
    }
    writes
}

/// Appends the writes that load `patch` onto `voice`.
fn load(writes: &mut Vec<RegWrite>, voice: &Voice, patch: &OplPatch) {
    writes.extend(patch_writes(voice, patch));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opl_patch::{DrumKind, ExtractOptions, Operator, PatchField, extract_vgm};

    fn piano() -> OplPatch {
        let mut patch = OplPatch::blank(PatchKind::TwoOp);
        patch.ops[0] = Operator::from_bytes([0x21, 0x1A, 0xF2, 0x53, 0x05]);
        patch.ops[1] = Operator::from_bytes([0x01, 0x04, 0xF3, 0x74, 0x00]);
        patch.fb_conn = [0x08, 0];
        patch
    }

    fn pad() -> OplPatch {
        let mut patch = OplPatch::blank(PatchKind::FourOp);
        patch.ops = [
            Operator::from_bytes([0x21, 0x1A, 0xF2, 0x53, 0x05]),
            Operator::from_bytes([0x01, 0x10, 0xF3, 0x74, 0x00]),
            Operator::from_bytes([0x02, 0x08, 0xD4, 0x25, 0x06]),
            Operator::from_bytes([0x01, 0x00, 0xD5, 0x36, 0x01]),
        ];
        patch.fb_conn = [0x06, 0x01];
        patch
    }

    /// What was played by hand, written down as a song: the bed's set-up,
    /// then each burst of writes with a tenth of a second after it.
    fn performance(bursts: &[Vec<RegWrite>]) -> VgmFile {
        let mut stream = vec![command::YMF262_PORT_1, OPL3_ENABLE, 0x01];
        for burst in bursts {
            push_writes(&mut stream, burst);
            append_wait(&mut stream, 4410);
        }
        ymf262_vgm("played.vgm", &stream, 4410 * bursts.len() as u64).unwrap()
    }

    #[test]
    fn the_bed_is_a_silent_opl3_song() {
        let file = keyboard_bed_vgm("keyboard.vgm").unwrap();
        assert!(file.is_opl());
        assert_eq!(file.total_ms(), 600_000);
        let set = extract_vgm(&file, ExtractOptions::default()).unwrap();
        assert!(set.is_empty(), "nothing is keyed in it");
    }

    #[test]
    fn concert_a_is_in_tune_and_octaves_double() {
        let a4 = note_pitch(69);
        assert_eq!(
            a4,
            Pitch {
                fnum: 580,
                block: 4
            }
        );
        // An octave is the next block, the frequency number unchanged.
        assert_eq!(
            note_pitch(81),
            Pitch {
                fnum: 580,
                block: 5
            }
        );
        assert_eq!(
            note_pitch(57),
            Pitch {
                fnum: 580,
                block: 3
            }
        );
        // Middle C, a major sixth below.
        let c4 = note_pitch(60);
        let hertz = f64::from(c4.fnum) * PHASE_RATE / f64::from(1u32 << (20 - c4.block));
        assert!((hertz - 261.63).abs() < 0.3, "{hertz}");
    }

    #[test]
    fn every_note_has_a_pitch_the_chip_can_hold() {
        let mut last = 0.0;
        for note in 0..=NOTE_MAX {
            let pitch = note_pitch(note);
            assert!(pitch.fnum <= 1023 && pitch.block <= 7, "note {note}");
            let hertz = f64::from(pitch.fnum) * PHASE_RATE / f64::from(1u32 << (20 - pitch.block));
            assert!(hertz >= last, "note {note} is lower than the one below it");
            last = hertz;
        }
    }

    /// The writes a keyboard makes are a real song: written down and read
    /// back, they are the patch that was played, at the pitches that were.
    fn round_trip(patch: OplPatch) {
        let mut voices = LiveVoices::new();
        let down = voices.note_on(&patch, 60, 0xC0);
        let up = voices.note_off(60);
        let again = voices.note_on(&patch, 67, 0xC0);
        let done = voices.note_off(67);
        let file = performance(&[down, up, again, done]);

        let set = extract_vgm(&file, ExtractOptions::default()).unwrap();
        assert_eq!(set.patches.len(), 1, "{:?}", patch.kind);
        assert_eq!(set.patches[0].patch, patch.canonical());
        assert_eq!(set.patches[0].depth, 0xC0);
        assert!(!set.patches[0].assumed_defaults);
        let pitches: Vec<Pitch> = set.notes.iter().map(|note| note.pitch).collect();
        assert_eq!(pitches, [note_pitch(60), note_pitch(67)]);
        // Each was let go a tenth of a second after it was struck.
        for note in &set.notes {
            assert_eq!(
                note.end_samples.map(|end| end - note.start_samples),
                Some(4410)
            );
        }
    }

    #[test]
    fn a_two_operator_patch_plays_as_itself() {
        round_trip(piano());
    }

    #[test]
    fn a_four_operator_patch_plays_as_itself() {
        round_trip(pad());
    }

    #[test]
    fn every_drum_plays_as_itself() {
        for drum in DrumKind::ALL {
            let mut patch = piano();
            patch.kind = PatchKind::Drum(drum);
            round_trip(patch.canonical());
        }
    }

    #[test]
    fn a_second_note_of_the_same_patch_is_only_its_pitch_and_key() {
        let mut voices = LiveVoices::new();
        let first = voices.note_on(&piano(), 60, 0);
        // The chip's set-up, the patch, the pitch and the key.
        assert_eq!(first.len(), 3 + 11 + 2);
        // A new channel has to be loaded too...
        assert_eq!(voices.note_on(&piano(), 64, 0).len(), 11 + 2);
        // ...but one that already holds the patch does not.
        voices.note_off(60);
        let again = voices.note_on(&piano(), 60, 0);
        // It takes a channel never used, which is silent longest.
        assert_eq!(again.len(), 11 + 2);
        for note in [60, 64] {
            voices.note_off(note);
        }
        // With all nine loaded, any note is two writes.
        for note in 70..79 {
            voices.note_on(&piano(), note, 0);
        }
        voices.release_all();
        assert_eq!(voices.note_on(&piano(), 60, 0).len(), 2);
    }

    #[test]
    fn notes_take_the_channel_silent_longest_so_releases_ring_out() {
        let mut voices = LiveVoices::new();
        let channel_of = |writes: &[RegWrite]| {
            writes
                .iter()
                .rev()
                .find(|write| (KEY_ON..KEY_ON + 9).contains(&write.reg))
                .map(|write| write.reg - KEY_ON)
                .unwrap()
        };
        let first = channel_of(&voices.note_on(&piano(), 60, 0));
        voices.note_off(60);
        // The channel just let go is the last one to be reused.
        let mut used = vec![first];
        for note in 61..69 {
            let channel = channel_of(&voices.note_on(&piano(), note, 0));
            assert!(!used.contains(&channel), "note {note} cut off a release");
            used.push(channel);
            voices.note_off(note);
        }
        assert_eq!(channel_of(&voices.note_on(&piano(), 69, 0)), first);
    }

    #[test]
    fn a_tenth_note_takes_the_oldest_ones_channel() {
        let mut voices = LiveVoices::new();
        for note in 60..69 {
            voices.note_on(&piano(), note, 0);
        }
        assert_eq!(voices.held_notes().len(), 9);
        let stolen = voices.note_on(&piano(), 72, 0);
        // The oldest note's key comes up, then the new one goes down.
        assert_eq!(stolen.len(), 3);
        assert_eq!(stolen[0].value & KEY_ON_BIT, 0);
        assert_eq!(stolen[0].reg, stolen[2].reg);
        assert_ne!(stolen[2].value & KEY_ON_BIT, 0);
        let mut held = voices.held_notes();
        held.sort_unstable();
        assert_eq!(held, [61, 62, 63, 64, 65, 66, 67, 68, 72]);
    }

    #[test]
    fn striking_a_held_note_again_lifts_its_key_first() {
        let mut voices = LiveVoices::new();
        voices.note_on(&piano(), 60, 0);
        let again = voices.note_on(&piano(), 60, 0);
        assert_eq!(again.len(), 3);
        assert_eq!(again[0].value & KEY_ON_BIT, 0);
        assert_ne!(again[2].value & KEY_ON_BIT, 0);
        assert_eq!(voices.held_notes(), [60]);
        // One key-off lets it go.
        assert_eq!(voices.note_off(60).len(), 1);
        assert!(voices.note_off(60).is_empty());
    }

    #[test]
    fn a_patch_of_another_kind_lets_go_and_sets_the_chip_up_again() {
        let mut voices = LiveVoices::new();
        voices.note_on(&piano(), 60, 0);
        let changed = voices.note_on(&pad(), 64, 0);
        // The held note's key-off comes before anything is rearranged.
        assert_eq!(changed[0].reg, KEY_ON);
        assert_eq!(changed[0].value & KEY_ON_BIT, 0);
        assert!(changed.contains(&RegWrite {
            port: 1,
            reg: FOUR_OP_ENABLE,
            value: 0x3F
        }));
        assert_eq!(voices.held_notes(), [64]);
        // And back: the pairs are split again.
        let back = voices.note_on(&piano(), 60, 0);
        assert!(back.contains(&RegWrite {
            port: 1,
            reg: FOUR_OP_ENABLE,
            value: 0x00
        }));
    }

    #[test]
    fn four_operator_notes_use_both_register_files() {
        let mut voices = LiveVoices::new();
        let mut ports = Vec::new();
        for note in 60..66 {
            let writes = voices.note_on(&pad(), note, 0);
            ports.push(writes.last().unwrap().port);
        }
        assert_eq!(ports, [0, 0, 0, 1, 1, 1]);
        assert_eq!(voices.held_notes().len(), 6);
    }

    #[test]
    fn a_knob_turned_under_a_held_note_writes_only_what_changed() {
        let mut voices = LiveVoices::new();
        for note in 60..69 {
            voices.note_on(&piano(), note, 0);
        }
        // The fifth channel is let go; the other eight stay held.
        voices.note_off(64);
        assert!(voices.retouch(&piano()).is_empty(), "nothing changed");

        let mut brighter = piano();
        brighter.set(PatchField::Feedback, 7);
        let writes = voices.retouch(&brighter);
        // One register on each channel still held, and not on the one let go.
        let value = brighter.fb_conn[0] | PAN_BOTH;
        let expected: Vec<RegWrite> = [0, 1, 2, 3, 5, 6, 7, 8]
            .map(|channel| low(FEEDBACK_CONNECTION + channel, value))
            .to_vec();
        assert_eq!(writes, expected);
        assert!(voices.retouch(&brighter).is_empty(), "and only once");
        // The channel that was let go still holds the old patch, and knows
        // it: the next note there loads the new one whole.
        assert_eq!(voices.note_on(&brighter, 80, 0).len(), 11 + 2);
        // A patch of another kind is not these voices' to take.
        assert!(voices.retouch(&pad()).is_empty());
    }

    #[test]
    fn letting_go_of_everything_lifts_each_held_key_once() {
        let mut voices = LiveVoices::new();
        assert!(voices.release_all().is_empty());
        for note in [60, 64, 67] {
            voices.note_on(&piano(), note, 0);
        }
        let writes = voices.release_all();
        assert_eq!(writes.len(), 3);
        assert!(writes.iter().all(|write| write.value & KEY_ON_BIT == 0));
        assert!(voices.held_notes().is_empty());
        assert!(voices.release_all().is_empty());
    }
}
