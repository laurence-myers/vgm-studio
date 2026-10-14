//! The libADLMIDI bank formats: an OPLI instrument file and a WOPL bank file.
//!
//! These are what ADLplug, discoDSP OPL and OPL3 Bank Editor load, and the only
//! common format that carries everything an extracted patch can be: four
//! operators, and which rhythm-mode drum a voice is. An instrument record holds
//! the chip's own register bytes, so writing one is a copy, not an encoding.
//!
//! The layout below is libADLMIDI's reader (`src/wopl/wopl_file.c`) rather than
//! the published specification, which lags it: the reader is at version 3 and
//! is what every one of those programs links.
//!
//! # A bank file (`.wopl`)
//!
//! | offset | size | field |
//! |---|---|---|
//! | 0 | 11 | `"WOPL3-BANK\0"` |
//! | 11 | 2 | version, little-endian |
//! | 13 | 2 | melodic bank count, **big**-endian |
//! | 15 | 2 | percussion bank count, big-endian |
//! | 17 | 1 | chip flags: bit 0 deep tremolo, bit 1 deep vibrato |
//! | 18 | 1 | volume model |
//! | 19 | 34 each | (v2+) per bank, melodic then percussion: name\[32\], MIDI LSB, MSB |
//! | ... | 128 x 62 or 66 | per bank, 128 instrument records (66 bytes from v3) |
//!
//! # An instrument file (`.opli`)
//!
//! `"WOPL3-INST\0"`, the version, one byte that is `1` for a percussion
//! instrument, then one 62-byte record -- 62 at every version: the two delay
//! fields version 3 added belong to bank files only.
//!
//! # An instrument record
//!
//! | offset | size | field |
//! |---|---|---|
//! | 0 | 32 | name, NUL-padded |
//! | 32 | 2+2 | note offset of each voice, signed big-endian |
//! | 36 | 1 | velocity offset, signed |
//! | 37 | 1 | second-voice detune, signed |
//! | 38 | 1 | the key a percussion instrument plays at |
//! | 39 | 1 | flags: bit 0 four-operator, bit 1 pseudo-four-operator, bit 2 blank, bits 3-5 rhythm drum, bit 6 fixed note |
//! | 40 | 1+1 | feedback/connection of each voice's `0xC0` |
//! | 42 | 4 x 5 | operators: **carrier 1, modulator 1, carrier 2, modulator 2**, each `0x20 0x40 0x60 0x80 0xE0` |
//! | 62 | 2+2 | (v3 banks) how long the note sounds keyed, and after release, in ms, big-endian |
//!
//! Carrier before modulator is the order that trips people up, and the one the
//! tests here pin.

use super::extract::{PatchEntry, PatchSet, Pitch};
use super::patch::{OpField, Operator, OplPatch, PatchKind};
use super::slots::DrumKind;
use crate::error::{Error, Result};

/// `"WOPL3-BANK\0"`.
pub const BANK_MAGIC: &[u8; 11] = b"WOPL3-BANK\0";
/// `"WOPL3-INST\0"`.
pub const INSTRUMENT_MAGIC: &[u8; 11] = b"WOPL3-INST\0";
/// The version written, and the newest read.
pub const VERSION: u16 = 3;
/// Instruments in a bank: one per MIDI program, or per percussion key.
pub const BANK_SIZE: usize = 128;

const NAME_LEN: usize = 32;
/// An instrument record without the version 3 delay fields.
const RECORD_LEN: usize = 62;
/// A bank's instrument record from version 3: the delays appended.
const RECORD_LEN_V3: usize = 66;
const BANK_HEADER_LEN: usize = 19;
const BANK_META_LEN: usize = 34;

/// The voice is a four-operator one.
pub const FLAG_FOUR_OP: u8 = 0x01;
/// The record is two two-operator voices played together, not one
/// four-operator voice.
pub const FLAG_PSEUDO_FOUR_OP: u8 = 0x02;
/// The slot holds no instrument.
pub const FLAG_BLANK: u8 = 0x04;
/// Which rhythm-mode drum the instrument is, `1..=5`, shifted into place.
pub const FLAG_RHYTHM_MASK: u8 = 0x38;
const RHYTHM_SHIFT: u8 = 3;

/// The bank header's deep-tremolo chip flag.
pub const CHIP_DEEP_TREMOLO: u8 = 0x01;
/// The bank header's deep-vibrato chip flag.
pub const CHIP_DEEP_VIBRATO: u8 = 0x02;

/// A record's operator positions. Carrier first, in both voices.
const CARRIER_1: usize = 0;
const MODULATOR_1: usize = 1;
const CARRIER_2: usize = 2;
const MODULATOR_2: usize = 3;

/// The rhythm-drum number a record's flags carry for `drum`.
const fn rhythm_code(drum: DrumKind) -> u8 {
    match drum {
        DrumKind::BassDrum => 1,
        DrumKind::Snare => 2,
        DrumKind::Tom => 3,
        DrumKind::Cymbal => 4,
        DrumKind::HiHat => 5,
    }
}

const fn drum_of(code: u8) -> Option<DrumKind> {
    Some(match code {
        1 => DrumKind::BassDrum,
        2 => DrumKind::Snare,
        3 => DrumKind::Tom,
        4 => DrumKind::Cymbal,
        5 => DrumKind::HiHat,
        _ => return None,
    })
}

/// One instrument record, field for field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WoplInstrument {
    /// At most 32 bytes are written.
    pub name: String,
    pub note_offset: [i16; 2],
    pub velocity_offset: i8,
    pub second_voice_detune: i8,
    /// For a percussion instrument, the MIDI key its one pitch is.
    pub percussion_key: u8,
    pub flags: u8,
    /// The `0xC0` feedback/connection byte of each voice.
    pub fb_conn: [u8; 2],
    /// Carrier 1, modulator 1, carrier 2, modulator 2.
    pub operators: [Operator; 4],
    /// How long the note keeps sounding while held, in milliseconds. Bank files
    /// only; libADLMIDI uses it to choose which voice to steal.
    pub delay_on_ms: u16,
    /// How long it rings on after release.
    pub delay_off_ms: u16,
}

impl WoplInstrument {
    /// An empty slot.
    #[must_use]
    pub fn blank() -> Self {
        Self {
            name: String::new(),
            note_offset: [0; 2],
            velocity_offset: 0,
            second_voice_detune: 0,
            percussion_key: 0,
            flags: FLAG_BLANK,
            fb_conn: [0; 2],
            operators: [Operator::default(); 4],
            delay_on_ms: 0,
            delay_off_ms: 0,
        }
    }

    /// The record for `patch`, named `name`.
    ///
    /// A single-operator drum goes in whichever of the first voice's two
    /// operator positions libADLMIDI writes to that drum's slot: the hi-hat and
    /// the tom are modulator slots on the chip, the snare and the cymbal carrier
    /// slots. The other position stays zero.
    #[must_use]
    pub fn from_patch(name: &str, patch: &OplPatch) -> Self {
        let patch = patch.canonical();
        let mut record = Self {
            name: name.to_owned(),
            flags: 0,
            ..Self::blank()
        };
        match patch.kind {
            PatchKind::TwoOp => {
                record.operators[MODULATOR_1] = patch.ops[0];
                record.operators[CARRIER_1] = patch.ops[1];
                record.fb_conn[0] = patch.fb_conn[0];
            }
            PatchKind::FourOp => {
                record.flags = FLAG_FOUR_OP;
                record.operators[MODULATOR_1] = patch.ops[0];
                record.operators[CARRIER_1] = patch.ops[1];
                record.operators[MODULATOR_2] = patch.ops[2];
                record.operators[CARRIER_2] = patch.ops[3];
                record.fb_conn = patch.fb_conn;
            }
            PatchKind::Drum(drum) => {
                record.flags = rhythm_code(drum) << RHYTHM_SHIFT;
                if drum == DrumKind::BassDrum {
                    record.operators[MODULATOR_1] = patch.ops[0];
                    record.operators[CARRIER_1] = patch.ops[1];
                    record.fb_conn[0] = patch.fb_conn[0];
                } else if drum.is_modulator_slot() {
                    record.operators[MODULATOR_1] = patch.ops[0];
                } else {
                    record.operators[CARRIER_1] = patch.ops[0];
                }
            }
        }
        let (on, off) = sounding_delays(&patch);
        record.delay_on_ms = on;
        record.delay_off_ms = off;
        record
    }

    /// The patch this record holds, or `None` for a blank slot.
    ///
    /// A pseudo-four-operator record -- two independent two-operator voices
    /// layered -- has no single-voice equivalent on the chip; its first voice is
    /// returned.
    #[must_use]
    pub fn patch(&self) -> Option<OplPatch> {
        if self.flags & FLAG_BLANK != 0 {
            return None;
        }
        let drum = drum_of((self.flags & FLAG_RHYTHM_MASK) >> RHYTHM_SHIFT);
        let four_op = self.flags & FLAG_FOUR_OP != 0 && self.flags & FLAG_PSEUDO_FOUR_OP == 0;
        let mut patch = OplPatch::blank(match (drum, four_op) {
            (Some(drum), _) => PatchKind::Drum(drum),
            (None, true) => PatchKind::FourOp,
            (None, false) => PatchKind::TwoOp,
        });
        match patch.kind {
            PatchKind::Drum(drum) if drum != DrumKind::BassDrum => {
                let position = if drum.is_modulator_slot() {
                    MODULATOR_1
                } else {
                    CARRIER_1
                };
                patch.ops[0] = self.operators[position];
            }
            _ => {
                patch.ops[0] = self.operators[MODULATOR_1];
                patch.ops[1] = self.operators[CARRIER_1];
                patch.ops[2] = self.operators[MODULATOR_2];
                patch.ops[3] = self.operators[CARRIER_2];
                patch.fb_conn = self.fb_conn;
            }
        }
        Some(patch.canonical())
    }

    /// Whether the record is a rhythm-mode drum.
    #[must_use]
    pub const fn is_rhythm(&self) -> bool {
        self.flags & FLAG_RHYTHM_MASK != 0
    }

    fn write(&self, out: &mut Vec<u8>, with_delays: bool) {
        let mut name = [0u8; NAME_LEN];
        let bytes = truncated(&self.name, NAME_LEN);
        name[..bytes.len()].copy_from_slice(bytes);
        out.extend_from_slice(&name);
        out.extend_from_slice(&self.note_offset[0].to_be_bytes());
        out.extend_from_slice(&self.note_offset[1].to_be_bytes());
        out.push(self.velocity_offset as u8);
        out.push(self.second_voice_detune as u8);
        out.push(self.percussion_key);
        out.push(self.flags);
        out.extend_from_slice(&self.fb_conn);
        for operator in &self.operators {
            out.extend_from_slice(&operator.bytes());
        }
        if with_delays {
            out.extend_from_slice(&self.delay_on_ms.to_be_bytes());
            out.extend_from_slice(&self.delay_off_ms.to_be_bytes());
        }
    }

    /// Reads one record from the front of `bytes`, which the caller has checked
    /// is long enough.
    fn read(bytes: &[u8], with_delays: bool) -> Self {
        let name_end = bytes[..NAME_LEN]
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(NAME_LEN);
        let be16 = |at: usize| [bytes[at], bytes[at + 1]];
        let mut operators = [Operator::default(); 4];
        for (index, operator) in operators.iter_mut().enumerate() {
            let at = 42 + index * 5;
            *operator = Operator::from_bytes([
                bytes[at],
                bytes[at + 1],
                bytes[at + 2],
                bytes[at + 3],
                bytes[at + 4],
            ]);
        }
        Self {
            name: String::from_utf8_lossy(&bytes[..name_end]).into_owned(),
            note_offset: [i16::from_be_bytes(be16(32)), i16::from_be_bytes(be16(34))],
            velocity_offset: bytes[36] as i8,
            second_voice_detune: bytes[37] as i8,
            percussion_key: bytes[38],
            flags: bytes[39],
            fb_conn: [bytes[40], bytes[41]],
            operators,
            delay_on_ms: if with_delays {
                u16::from_be_bytes(be16(62))
            } else {
                0
            },
            delay_off_ms: if with_delays {
                u16::from_be_bytes(be16(64))
            } else {
                0
            },
        }
    }
}

/// `text` cut to at most `limit` bytes, never through a character.
fn truncated(text: &str, limit: usize) -> &[u8] {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text.as_bytes()[..end]
}

/// Roughly how long a rate-`rate` decay or release takes to fall silent, in
/// milliseconds: the YM3812 datasheet's 39 seconds at rate 1, halving with each
/// step. Rate 0 never moves.
fn decay_ms(rate: u8) -> Option<f64> {
    (rate > 0).then(|| 39_280.0 / f64::from(1u32 << (rate - 1)))
}

/// An estimate of how long `patch` sounds while held and after release, for a
/// bank record's delay fields.
///
/// OPL3 Bank Editor *measures* these by rendering each instrument; this reads
/// them off the envelope rates of the quickest-dying carrier's opposite -- the
/// carrier that lasts longest. libADLMIDI only uses them to rank voices when it
/// has to steal one, so being within a factor of two is all that is asked.
fn sounding_delays(patch: &OplPatch) -> (u16, u16) {
    const LONGEST: f64 = 40_000.0;
    let carriers = patch.carriers();
    let mut on = 0.0f64;
    let mut off = 0.0f64;
    for op in (0..patch.kind.operator_count()).filter(|&op| carriers[op]) {
        let operator = patch.ops[op];
        let sustain = f64::from(operator.get(OpField::SustainLevel)) / 15.0;
        let release = decay_ms(operator.get(OpField::Release)).unwrap_or(LONGEST);
        let decay = decay_ms(operator.get(OpField::Decay)).unwrap_or(LONGEST);
        // A sustaining operator holds at its sustain level for as long as it is
        // keyed, unless that level is silence; a percussive one decays to it and
        // then carries on down at the release rate.
        let held = if operator.get(OpField::Sustain) == 1 && sustain < 1.0 {
            LONGEST
        } else {
            decay * sustain + release * (1.0 - sustain)
        };
        on = on.max(held);
        off = off.max(release);
    }
    let clamp = |ms: f64| ms.clamp(0.0, LONGEST).round() as u16;
    (clamp(on), clamp(off))
}

/// Writes a `.opli` file holding `instrument`.
#[must_use]
pub fn write_opli(instrument: &WoplInstrument) -> Vec<u8> {
    let mut out = Vec::with_capacity(INSTRUMENT_MAGIC.len() + 3 + RECORD_LEN);
    out.extend_from_slice(INSTRUMENT_MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.push(u8::from(instrument.is_rhythm()));
    instrument.write(&mut out, false);
    out
}

/// Checks a magic and reads the version that follows it.
fn read_version(bytes: &[u8], magic: &[u8; 11], what: &str) -> Result<u16> {
    if bytes.len() < magic.len() + 2 || &bytes[..magic.len()] != magic {
        return Err(Error::file(format!("Not {what} (the header is wrong).")));
    }
    let version = u16::from_le_bytes([bytes[11], bytes[12]]);
    if version == 0 || version > VERSION {
        return Err(Error::file(format!(
            "This is version {version} of the format; version {VERSION} is the newest this reads."
        )));
    }
    Ok(version)
}

/// Reads a `.opli` file.
///
/// # Errors
/// If the bytes are not an OPLI file, are of a newer version, or are cut short.
pub fn read_opli(bytes: &[u8]) -> Result<WoplInstrument> {
    read_version(bytes, INSTRUMENT_MAGIC, "an OPLI instrument file")?;
    // Magic, version, the percussion byte, then the record.
    let record = bytes
        .get(14..14 + RECORD_LEN)
        .ok_or_else(|| Error::file("The OPLI instrument file is cut short.".to_owned()))?;
    Ok(WoplInstrument::read(record, false))
}

/// One bank of 128 instruments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WoplBank {
    pub name: String,
    /// The MIDI bank-select pair that reaches this bank.
    pub midi_lsb: u8,
    pub midi_msb: u8,
    /// Always [`BANK_SIZE`] long.
    pub instruments: Vec<WoplInstrument>,
}

impl WoplBank {
    /// A bank of blank slots.
    #[must_use]
    pub fn blank(name: &str, midi_lsb: u8) -> Self {
        Self {
            name: name.to_owned(),
            midi_lsb,
            midi_msb: 0,
            instruments: vec![WoplInstrument::blank(); BANK_SIZE],
        }
    }
}

/// A whole `.wopl` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WoplFile {
    /// [`CHIP_DEEP_TREMOLO`] and [`CHIP_DEEP_VIBRATO`].
    pub chip_flags: u8,
    /// How MIDI volume maps to total level; `0` is libADLMIDI's generic model.
    pub volume_model: u8,
    pub melodic: Vec<WoplBank>,
    pub percussion: Vec<WoplBank>,
}

/// Writes a `.wopl` file, at [`VERSION`].
#[must_use]
pub fn write_wopl(file: &WoplFile) -> Vec<u8> {
    let banks = file.melodic.len() + file.percussion.len();
    let mut out =
        Vec::with_capacity(BANK_HEADER_LEN + banks * (BANK_META_LEN + BANK_SIZE * RECORD_LEN_V3));
    out.extend_from_slice(BANK_MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&(file.melodic.len() as u16).to_be_bytes());
    out.extend_from_slice(&(file.percussion.len() as u16).to_be_bytes());
    out.push(file.chip_flags);
    out.push(file.volume_model);
    for bank in file.melodic.iter().chain(&file.percussion) {
        let mut name = [0u8; NAME_LEN];
        let bytes = truncated(&bank.name, NAME_LEN);
        name[..bytes.len()].copy_from_slice(bytes);
        out.extend_from_slice(&name);
        out.push(bank.midi_lsb);
        out.push(bank.midi_msb);
    }
    for bank in file.melodic.iter().chain(&file.percussion) {
        for slot in 0..BANK_SIZE {
            match bank.instruments.get(slot) {
                Some(instrument) => instrument.write(&mut out, true),
                None => WoplInstrument::blank().write(&mut out, true),
            }
        }
    }
    out
}

/// Reads a `.wopl` file of any version up to [`VERSION`].
///
/// # Errors
/// If the bytes are not a WOPL file, are of a newer version, or are cut short.
pub fn read_wopl(bytes: &[u8]) -> Result<WoplFile> {
    let version = read_version(bytes, BANK_MAGIC, "a WOPL bank file")?;
    let cut_short = || Error::file("The WOPL bank file is cut short.".to_owned());
    let header = bytes.get(..BANK_HEADER_LEN).ok_or_else(cut_short)?;
    let melodic_count = usize::from(u16::from_be_bytes([header[13], header[14]]));
    let percussion_count = usize::from(u16::from_be_bytes([header[15], header[16]]));
    let bank_count = melodic_count + percussion_count;
    let record_len = if version >= 3 {
        RECORD_LEN_V3
    } else {
        RECORD_LEN
    };
    let meta_len = if version >= 2 { BANK_META_LEN } else { 0 };

    let mut at = BANK_HEADER_LEN;
    let mut banks = Vec::with_capacity(bank_count);
    for _ in 0..bank_count {
        let mut bank = WoplBank {
            name: String::new(),
            midi_lsb: 0,
            midi_msb: 0,
            instruments: Vec::with_capacity(BANK_SIZE),
        };
        if meta_len > 0 {
            let meta = bytes.get(at..at + meta_len).ok_or_else(cut_short)?;
            let end = meta[..NAME_LEN]
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(NAME_LEN);
            bank.name = String::from_utf8_lossy(&meta[..end]).into_owned();
            bank.midi_lsb = meta[32];
            bank.midi_msb = meta[33];
            at += meta_len;
        }
        banks.push(bank);
    }
    for bank in &mut banks {
        for _ in 0..BANK_SIZE {
            let record = bytes.get(at..at + record_len).ok_or_else(cut_short)?;
            bank.instruments
                .push(WoplInstrument::read(record, version >= 3));
            at += record_len;
        }
    }
    let percussion = banks.split_off(melodic_count);
    Ok(WoplFile {
        chip_flags: header[17],
        volume_model: header[18],
        melodic: banks,
        percussion,
    })
}

/// The General MIDI percussion keys a rhythm-mode drum is filed under, most
/// conventional first: a song's second snare goes on the electric snare's key,
/// and so on. A drum kind that runs out takes the next free key.
const fn gm_keys(drum: DrumKind) -> &'static [u8] {
    match drum {
        DrumKind::BassDrum => &[36, 35],
        DrumKind::Snare => &[38, 40, 37, 39],
        DrumKind::Tom => &[45, 47, 48, 50, 43, 41],
        DrumKind::Cymbal => &[49, 57, 51, 52, 55, 59, 53],
        DrumKind::HiHat => &[42, 46, 44],
    }
}

/// The MIDI key nearest `pitch` on a chip clocked for the standard 49716 Hz
/// sample rate, for a percussion record's key byte.
fn midi_key(pitch: Pitch) -> u8 {
    if pitch.fnum == 0 {
        return 60;
    }
    let hertz = f64::from(pitch.fnum) * 49_716.0 / f64::from(1u32 << (20 - u32::from(pitch.block)));
    let key = 69.0 + 12.0 * (hertz / 440.0).log2();
    key.round().clamp(0.0, 127.0) as u8
}

/// The bank file for a whole song's instruments.
///
/// `names` and `patches` are the per-instrument names and (possibly edited)
/// patches, indexed as [`PatchSet::patches`] is; where either runs short the
/// set's own is used. Melodic instruments fill the melodic bank in order of
/// first appearance, spilling into a second bank past 128. Rhythm-mode drums go
/// in the percussion bank at General MIDI keys. The chip's tremolo and vibrato
/// depth flags are set when most of the song's notes were played under them.
#[must_use]
pub fn bank_from_set(set: &PatchSet, names: &[String], patches: &[OplPatch]) -> WoplFile {
    let named = |id: usize, entry: &PatchEntry| {
        let name = names.get(id).map_or(entry.name.as_str(), String::as_str);
        let patch = patches.get(id).unwrap_or(&entry.patch);
        WoplInstrument::from_patch(name, patch)
    };

    let mut melodic: Vec<WoplBank> = Vec::new();
    let mut percussion = WoplBank::blank("Rhythm mode", 0);
    let mut melodic_count = 0usize;
    for (id, entry) in set.patches.iter().enumerate() {
        let mut record = named(id, entry);
        match entry.patch.kind {
            PatchKind::TwoOp | PatchKind::FourOp => {
                let bank = melodic_count / BANK_SIZE;
                if bank == melodic.len() {
                    melodic.push(WoplBank::blank("Song", bank as u8));
                }
                melodic[bank].instruments[melodic_count % BANK_SIZE] = record;
                melodic_count += 1;
            }
            PatchKind::Drum(drum) => {
                let is_free = |key: usize| percussion.instruments[key].flags & FLAG_BLANK != 0;
                let key = gm_keys(drum)
                    .iter()
                    .map(|&key| usize::from(key))
                    .find(|&key| is_free(key))
                    .or_else(|| (27..BANK_SIZE).find(|&key| is_free(key)));
                // More drums than the bank has keys: the rest are dropped, which
                // would take a song with a hundred distinct rhythm patches.
                let Some(key) = key else { continue };
                let pitch = set
                    .notes
                    .get(entry.reference)
                    .map(|note| note.pitch)
                    .unwrap_or_default();
                record.percussion_key = midi_key(pitch);
                percussion.instruments[key] = record;
            }
        }
    }
    // The reader wants at least one bank of each kind.
    if melodic.is_empty() {
        melodic.push(WoplBank::blank("Song", 0));
    }

    let notes: usize = set.patches.iter().map(|entry| entry.note_count).sum();
    let under = |bit: u8| -> usize {
        set.patches
            .iter()
            .filter(|entry| entry.depth & bit != 0)
            .map(|entry| entry.note_count)
            .sum()
    };
    let mut chip_flags = 0;
    if under(0x80) * 2 > notes {
        chip_flags |= CHIP_DEEP_TREMOLO;
    }
    if under(0x40) * 2 > notes {
        chip_flags |= CHIP_DEEP_VIBRATO;
    }
    WoplFile {
        chip_flags,
        volume_model: 0,
        melodic,
        percussion: vec![percussion],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opl_patch::{ExtractOptions, extract};
    use crate::song::{Bank, DelayKind, Instruction, OplType};

    const MODULATOR: [u8; 5] = [0x21, 0x1A, 0xF2, 0x53, 0x01];
    const CARRIER: [u8; 5] = [0x01, 0x04, 0xF3, 0x74, 0x02];

    fn two_op() -> OplPatch {
        let mut patch = OplPatch::blank(PatchKind::TwoOp);
        patch.ops[0] = Operator::from_bytes(MODULATOR);
        patch.ops[1] = Operator::from_bytes(CARRIER);
        patch.fb_conn = [0x0A, 0];
        patch
    }

    /// An OPLI file assembled by hand from the layout libADLMIDI reads, not by
    /// the writer under test: a two-operator instrument named "Lead".
    fn hand_built_opli() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"WOPL3-INST\0");
        bytes.extend_from_slice(&[0x03, 0x00]); // version 3, little-endian
        bytes.push(0); // melodic
        let mut name = [0u8; 32];
        name[..4].copy_from_slice(b"Lead");
        bytes.extend_from_slice(&name);
        bytes.extend_from_slice(&[0, 0, 0, 0]); // note offsets
        bytes.extend_from_slice(&[0, 0, 0]); // velocity offset, detune, key
        bytes.push(0x00); // flags: a plain two-operator voice
        bytes.extend_from_slice(&[0x0A, 0x00]); // feedback/connection
        bytes.extend_from_slice(&CARRIER); // operator position 0: carrier 1
        bytes.extend_from_slice(&MODULATOR); // operator position 1: modulator 1
        bytes.extend_from_slice(&[0; 10]); // the second voice, unused
        bytes
    }

    #[test]
    fn an_opli_file_is_the_layout_libadlmidi_reads() {
        let golden = hand_built_opli();
        assert_eq!(golden.len(), 76);
        let written = write_opli(&WoplInstrument::from_patch("Lead", &two_op()));
        assert_eq!(written, golden);

        let read = read_opli(&golden).unwrap();
        assert_eq!(read.name, "Lead");
        assert_eq!(read.patch(), Some(two_op()));
        // The carrier is the *first* operator block, the modulator the second.
        assert_eq!(read.operators[0], Operator::from_bytes(CARRIER));
        assert_eq!(read.operators[1], Operator::from_bytes(MODULATOR));
    }

    #[test]
    fn a_four_operator_record_holds_both_voices_carrier_first() {
        let mut patch = OplPatch::blank(PatchKind::FourOp);
        patch.ops = [
            Operator::from_bytes([1, 0x11, 0x21, 0x31, 1]),
            Operator::from_bytes([2, 0x12, 0x22, 0x32, 2]),
            Operator::from_bytes([3, 0x13, 0x23, 0x33, 3]),
            Operator::from_bytes([4, 0x14, 0x24, 0x34, 4]),
        ];
        patch.fb_conn = [0x07, 0x01];
        let record = WoplInstrument::from_patch("Pad", &patch);
        assert_eq!(record.flags, FLAG_FOUR_OP);
        assert_eq!(record.fb_conn, [0x07, 0x01]);
        // Chip operators 1-4 land as modulator 1, carrier 1, modulator 2,
        // carrier 2 -- which is record positions 1, 0, 3, 2.
        assert_eq!(record.operators[1], patch.ops[0]);
        assert_eq!(record.operators[0], patch.ops[1]);
        assert_eq!(record.operators[3], patch.ops[2]);
        assert_eq!(record.operators[2], patch.ops[3]);
        assert_eq!(record.patch(), Some(patch));

        let bytes = write_opli(&record);
        assert_eq!(bytes[13], 0, "a four-operator voice is not percussion");
        assert_eq!(bytes[14 + 39], FLAG_FOUR_OP);
        assert_eq!(read_opli(&bytes).unwrap(), {
            // An instrument file carries no delay fields.
            let mut expected = record;
            expected.delay_on_ms = 0;
            expected.delay_off_ms = 0;
            expected
        });
    }

    #[test]
    fn each_drum_lands_in_the_operator_position_its_slot_is() {
        let operator = Operator::from_bytes([0x01, 0x05, 0xF7, 0xB5, 0x00]);
        for (drum, code, position) in [
            (DrumKind::Snare, 2, CARRIER_1),
            (DrumKind::Tom, 3, MODULATOR_1),
            (DrumKind::Cymbal, 4, CARRIER_1),
            (DrumKind::HiHat, 5, MODULATOR_1),
        ] {
            let mut patch = OplPatch::blank(PatchKind::Drum(drum));
            patch.ops[0] = operator;
            let record = WoplInstrument::from_patch("Drum", &patch);
            assert_eq!(record.flags, code << 3, "{drum:?}");
            for (index, found) in record.operators.iter().enumerate() {
                let expected = if index == position {
                    operator
                } else {
                    Operator::default()
                };
                assert_eq!(*found, expected, "{drum:?} position {index}");
            }
            assert_eq!(record.patch(), Some(patch));
            assert_eq!(write_opli(&record)[13], 1, "{drum:?} is percussion");
        }

        // The bass drum is a whole two-operator voice.
        let mut bass = two_op();
        bass.kind = PatchKind::Drum(DrumKind::BassDrum);
        let record = WoplInstrument::from_patch("BD", &bass);
        assert_eq!(record.flags, 1 << 3);
        assert_eq!(record.operators[CARRIER_1], bass.ops[1]);
        assert_eq!(record.operators[MODULATOR_1], bass.ops[0]);
        assert_eq!(record.patch(), Some(bass));
    }

    #[test]
    fn a_long_name_is_cut_at_32_bytes_without_splitting_a_character() {
        let name = "A name far too long for a thirty-two byte field";
        let record = WoplInstrument::from_patch(name, &two_op());
        let read = read_opli(&write_opli(&record)).unwrap();
        assert_eq!(read.name, &name[..32]);

        // 31 ASCII bytes then a two-byte character: it does not fit, so it goes.
        let name = format!("{}é", "x".repeat(31));
        let record = WoplInstrument::from_patch(&name, &two_op());
        assert_eq!(
            read_opli(&write_opli(&record)).unwrap().name,
            "x".repeat(31)
        );
    }

    #[test]
    fn a_blank_slot_holds_no_patch() {
        assert_eq!(WoplInstrument::blank().patch(), None);
    }

    #[test]
    fn a_pseudo_four_operator_record_reads_as_its_first_voice() {
        let mut record = WoplInstrument::from_patch("Layer", &two_op());
        record.flags = FLAG_FOUR_OP | FLAG_PSEUDO_FOUR_OP;
        record.operators[CARRIER_2] = Operator::from_bytes([9; 5]);
        assert_eq!(record.patch(), Some(two_op()));
    }

    #[test]
    fn a_file_that_is_not_one_is_refused() {
        assert!(read_opli(b"not an instrument").is_err());
        assert!(read_wopl(b"WOPL3-INST\0\x03\x00").is_err());
        // A newer version than this reads.
        let mut newer = hand_built_opli();
        newer[11] = 4;
        assert!(read_opli(&newer).is_err());
        // Cut short.
        let golden = hand_built_opli();
        assert!(read_opli(&golden[..40]).is_err());
        let bank = write_wopl(&bank_from_set(&song_set(), &[], &[]));
        assert!(read_wopl(&bank[..bank.len() - 1]).is_err());
    }

    /// A lead, a bass, a snare and a hi-hat, as an extracted set.
    fn song_set() -> PatchSet {
        fn write(stream: &mut Vec<Option<Instruction>>, reg: u8, value: u8) {
            stream.push(Some(Instruction::Register {
                reg,
                value,
                bank: Some(Bank::Low),
            }));
        }
        fn wait(stream: &mut Vec<Option<Instruction>>) {
            stream.push(Some(Instruction::DelaySamples {
                kind: DelayKind::Long,
                samples: 4410,
            }));
        }
        let mut stream = Vec::new();
        // Deep vibrato, rhythm mode.
        write(&mut stream, 0xBD, 0x60);
        for (reg, value) in [0x20u8, 0x40, 0x60, 0x80, 0xE0].into_iter().zip(MODULATOR) {
            write(&mut stream, reg, value);
            write(&mut stream, reg + 1, value);
            // Channel 8's two operators: the hi-hat and the snare.
            write(&mut stream, reg + 0x11, value);
        }
        for (reg, value) in [0x20u8, 0x40, 0x60, 0x80, 0xE0].into_iter().zip(CARRIER) {
            write(&mut stream, reg + 3, value);
            // The bass differs from the lead in its carrier's multiplier.
            write(&mut stream, reg + 4, value | (u8::from(reg == 0x20) * 2));
            write(&mut stream, reg + 0x14, value);
        }
        write(&mut stream, 0xC0, 0x0A);
        write(&mut stream, 0xC1, 0x0A);
        // The lead, the bass, then both drums.
        for channel in 0..2u8 {
            write(&mut stream, 0xA0 + channel, 0x41);
            write(&mut stream, 0xB0 + channel, 0x32);
            wait(&mut stream);
            write(&mut stream, 0xB0 + channel, 0x12);
        }
        // The drums' channel is pitched (frequency number 0x241, block 4) but
        // never keyed: rhythm mode keys them from 0xBD.
        write(&mut stream, 0xA7, 0x41);
        write(&mut stream, 0xB7, 0x12);
        write(&mut stream, 0xBD, 0x60 | 0x08 | 0x01);
        wait(&mut stream);
        write(&mut stream, 0xBD, 0x60);
        wait(&mut stream);
        extract(stream, OplType::Opl2, ExtractOptions::default())
    }

    #[test]
    fn a_songs_bank_files_melodic_patches_in_order_and_drums_at_gm_keys() {
        let set = song_set();
        assert_eq!(set.patches.len(), 4);
        let names = vec!["Lead".to_owned(), "Bass".to_owned()];
        let file = bank_from_set(&set, &names, &[]);

        assert_eq!(file.melodic.len(), 1);
        assert_eq!(file.percussion.len(), 1);
        let melodic = &file.melodic[0].instruments;
        assert_eq!(melodic.len(), BANK_SIZE);
        assert_eq!(melodic[0].name, "Lead");
        assert_eq!(melodic[0].patch(), Some(set.patches[0].patch));
        assert_eq!(melodic[1].name, "Bass");
        assert_eq!(melodic[1].patch(), Some(set.patches[1].patch));
        assert!(melodic[2..].iter().all(|slot| slot.patch().is_none()));

        // The snare on the acoustic snare's key, the hat on the closed hat's;
        // names the caller did not supply fall back to the set's own.
        let drums = &file.percussion[0].instruments;
        assert_eq!(drums[38].patch(), Some(set.patches[2].patch));
        assert_eq!(drums[38].name, "Ins 003");
        assert_eq!(drums[42].patch(), Some(set.patches[3].patch));
        let filled = drums.iter().filter(|slot| slot.patch().is_some()).count();
        assert_eq!(filled, 2);
        // The drum plays at the pitch the song gave its channel: frequency
        // number 0x241 in block 4 is 438 Hz at the chip's standard 49716 Hz,
        // the A above middle C.
        assert_eq!(drums[38].percussion_key, 69);

        // Every note was played under deep vibrato and none under deep tremolo.
        assert_eq!(file.chip_flags, CHIP_DEEP_VIBRATO);
    }

    #[test]
    fn a_bank_file_round_trips_byte_for_byte() {
        let file = bank_from_set(&song_set(), &[], &[]);
        let bytes = write_wopl(&file);
        assert_eq!(&bytes[..11], BANK_MAGIC);
        assert_eq!(&bytes[11..13], &[3, 0], "the version is little-endian");
        assert_eq!(
            &bytes[13..17],
            &[0, 1, 0, 1],
            "the bank counts are big-endian"
        );
        // The header, two bank descriptions, two banks of 66-byte records.
        assert_eq!(bytes.len(), 19 + 2 * 34 + 2 * 128 * 66);

        let read = read_wopl(&bytes).unwrap();
        assert_eq!(read, file);
        assert_eq!(write_wopl(&read), bytes);
    }

    #[test]
    fn an_edited_patch_is_what_the_bank_holds() {
        let set = song_set();
        let mut edited: Vec<OplPatch> = set.patches.iter().map(|entry| entry.patch).collect();
        edited[0].ops[1].set(OpField::Waveform, 3);
        let file = bank_from_set(&set, &[], &edited);
        assert_eq!(file.melodic[0].instruments[0].patch(), Some(edited[0]));
    }

    /// A version 2 bank has no delay fields: 62-byte records.
    #[test]
    fn an_older_bank_with_shorter_records_still_reads() {
        let file = bank_from_set(&song_set(), &[], &[]);
        let v3 = write_wopl(&file);
        let mut v2 = v3[..BANK_HEADER_LEN + 2 * BANK_META_LEN].to_vec();
        v2[11] = 2;
        for record in v3[BANK_HEADER_LEN + 2 * BANK_META_LEN..].chunks(RECORD_LEN_V3) {
            v2.extend_from_slice(&record[..RECORD_LEN]);
        }
        let read = read_wopl(&v2).unwrap();
        assert_eq!(
            read.melodic[0].instruments[0].patch(),
            file.melodic[0].instruments[0].patch()
        );
        assert_eq!(read.melodic[0].instruments[0].delay_on_ms, 0);
        assert_eq!(
            read.percussion[0].instruments[38].patch(),
            file.percussion[0].instruments[38].patch()
        );
    }

    #[test]
    fn more_than_a_bank_of_melodic_patches_spills_into_another() {
        let mut stream = Vec::new();
        for index in 0..130u32 {
            // 130 instruments: the modulator's level and multiplier tell them apart.
            for (reg, value) in [
                (0x20, (index % 16) as u8),
                (0x40, (index / 16) as u8),
                (0x23, 0x01),
                (0xB0, 0x31),
            ] {
                stream.push(Some(Instruction::Register {
                    reg,
                    value,
                    bank: Some(Bank::Low),
                }));
            }
            stream.push(Some(Instruction::DelaySamples {
                kind: DelayKind::Short,
                samples: 10,
            }));
            stream.push(Some(Instruction::Register {
                reg: 0xB0,
                value: 0x11,
                bank: Some(Bank::Low),
            }));
            stream.push(Some(Instruction::DelaySamples {
                kind: DelayKind::Short,
                samples: 10,
            }));
        }
        let set = extract(stream, OplType::Opl2, ExtractOptions::default());
        assert_eq!(set.patches.len(), 130);
        let file = bank_from_set(&set, &[], &[]);
        assert_eq!(file.melodic.len(), 2);
        assert_eq!(file.melodic[1].midi_lsb, 1);
        assert_eq!(
            file.melodic[1].instruments[1].patch(),
            Some(set.patches[129].patch)
        );
        assert_eq!(read_wopl(&write_wopl(&file)).unwrap(), file);
    }

    #[test]
    fn a_sustaining_patch_sounds_for_as_long_as_it_is_held() {
        // The carrier sustains (0x20 bit 5) above silence.
        let mut patch = two_op();
        patch.ops[1].set(OpField::Sustain, 1);
        let (on, off) = sounding_delays(&patch);
        assert_eq!(on, 40_000);
        // Release rate 4: 39280 / 8 ms.
        assert_eq!(off, 4910);

        // Percussive: it dies away by itself, sooner than the cap.
        patch.ops[1].set(OpField::Sustain, 0);
        let (on, _) = sounding_delays(&patch);
        assert!(on > 0 && on < 40_000, "{on}");
    }
}
