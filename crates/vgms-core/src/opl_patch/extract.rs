//! Finding the instruments in an OPL register log.
//!
//! [`extract`] walks a stream once, keeping a shadow of every register, and
//! opens a *note instance* at each key-on **edge** -- never at a level: a pitch
//! bend rewrites `0xB0` with the key bit set on every tick, and that is one
//! note. Each instance is snapshotted, the snapshot's [`PatchIdentity`] is
//! looked up, and the notes that share one become a [`PatchEntry`].
//!
//! # Edge, burst, snapshot
//!
//! The snapshot is not taken at the edge. Drivers load an instrument and key it
//! in one zero-time burst of writes, and some key on *first*; reading the
//! registers at the edge would give those the previous note's patch. So an
//! instance stays *pending* until the clock next advances (or its own key goes
//! off again, whichever comes first), and whatever was written in between
//! belongs to the snapshot. Hardware does start the attack on the pre-burst
//! values, for the microseconds the burst takes; that is accepted.
//!
//! # What changes mid-note
//!
//! Once an instance is past its burst, a write that changes one of its fields
//! is *automation*: a software envelope, a vibrato toggle, a fade. It is
//! recorded on the note as an [`AutomationEvent`] rather than making a new
//! patch. Two exceptions, both because no time passed: a burst that ends in the
//! note's own key-off (those writes are the next note's patch arriving), and a
//! burst that rewrites every operator of the voice -- a *legato* patch change,
//! which ends the instance and opens another without a key edge.
//!
//! # Voices
//!
//! A voice is whatever a key bit sounds: a channel's two operators, a
//! four-operator pair's four (while `0x105` and its `0x104` bit are set), or one
//! of rhythm mode's five drums. Which operators a write lands on is therefore a
//! question of the chip's mode at that moment, and every instance carries its
//! own [`PatchKind`].

use std::collections::HashMap;

use super::patch::{FieldSet, OpField, Operator, OplPatch, PatchField, PatchIdentity, PatchKind};
use super::slots::{
    CHANNEL_COUNT, ChannelId, DrumKind, FEEDBACK_CONNECTION, FOUR_OP_ENABLE, FREQUENCY_LOW, KEY_ON,
    KEY_ON_BIT, OPERATOR_REGISTERS, OPL3_ENABLE, RHYTHM_BIT, WAVEFORM_SELECT_ENABLE, slot_owner,
};
use crate::regdata::PERCUSSION_REGISTER;
use crate::song::{Bank, Instruction, OplType};
use crate::util::VGM_SAMPLE_RATE;
use crate::vgm::VgmFile;

/// An index into [`PatchSet::patches`].
pub type PatchId = usize;

/// Choices about what counts as the same instrument.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ExtractOptions {
    /// Treat the modulator's total level as volume too, not timbre.
    ///
    /// Some drivers (AIL/Miles' "scale modulator" modes among them) attenuate
    /// the modulator with velocity as well as the carrier, which makes every
    /// velocity a different patch. [`PatchSet::families`] reports where that
    /// seems to have happened; this folds them.
    pub merge_modulator_level: bool,
}

/// A note's pitch as the chip holds it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Pitch {
    /// The ten-bit frequency number.
    pub fnum: u16,
    /// The octave, `0..=7`.
    pub block: u8,
}

/// One field of a sounding note changing after its key-on burst.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutomationEvent {
    /// The instruction that made the change.
    pub index: usize,
    /// How long after the note began, in samples at 44100 Hz.
    pub offset_samples: u32,
    pub field: PatchField,
    /// The field's new value.
    pub value: u8,
}

/// A sounding note's pitch changing without a new key-on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PitchEvent {
    /// The instruction that completed the change.
    pub index: usize,
    /// How long after the note began, in samples at 44100 Hz.
    pub offset_samples: u32,
    pub pitch: Pitch,
}

/// One keyed note: where it is in the stream, and which patch it plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteInstance {
    pub patch: PatchId,
    /// The channel that was keyed: the first of a four-operator pair, or the
    /// channel a drum's operators belong to.
    pub channel: ChannelId,
    pub kind: PatchKind,
    /// The instruction that started the note: its key-on write, or the first
    /// write of a legato patch change.
    pub index: usize,
    pub start_samples: u64,
    /// The instruction that ended it -- a key-off, or whatever took its
    /// operators away. `None` for a note still sounding when the stream ends.
    pub end_index: Option<usize>,
    pub end_samples: Option<u64>,
    /// The pitch at the snapshot. A drum reports its own channel's.
    pub pitch: Pitch,
    /// The velocity at the snapshot: the loudest carrier's total level, so `0`
    /// is full volume.
    pub level: u8,
    /// The quietest and loudest the note got, counting its level automation.
    pub level_range: (u8, u8),
    /// Whether the note began as a patch change under a held key rather than a
    /// key-on.
    pub legato: bool,
    /// Each operator's total level at the snapshot, in [`OplPatch::ops`] order.
    /// A patch keeps only the loudest note's; a level that changes mid-note is
    /// measured against the note's own.
    pub op_levels: [u8; 4],
    pub automation: Vec<AutomationEvent>,
    /// The pitches a melodic note moved to while held: bends, slides, software
    /// vibrato. Recorded, and never rewritten. Empty for a drum.
    pub pitch_events: Vec<PitchEvent>,
}

impl NoteInstance {
    /// A note that has just been keyed and not yet snapshotted.
    fn starting(
        kind: PatchKind,
        channel: ChannelId,
        index: usize,
        start_samples: u64,
        legato: bool,
    ) -> Self {
        Self {
            patch: usize::MAX,
            channel,
            kind,
            index,
            start_samples,
            end_index: None,
            end_samples: None,
            pitch: Pitch::default(),
            level: 0,
            level_range: (0, 0),
            legato,
            op_levels: [0; 4],
            automation: Vec::new(),
            pitch_events: Vec::new(),
        }
    }

    /// The pitch the note was at once its `pitch_events` up to `count` had
    /// happened.
    fn pitch_after(&self, count: usize) -> Pitch {
        count
            .checked_sub(1)
            .and_then(|last| self.pitch_events.get(last))
            .map_or(self.pitch, |event| event.pitch)
    }
}

/// One instrument, and what was learned about how the song uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchEntry {
    /// The patch as its loudest note played it -- one real snapshot, so an
    /// export sounds the way the instrument does in the song.
    pub patch: OplPatch,
    /// `Ins 001`, numbered in order of first appearance.
    pub name: String,
    /// The note [`Self::patch`] was read from, as an index into
    /// [`PatchSet::notes`].
    pub reference: usize,
    /// The first note to play the patch.
    pub first_note: usize,
    pub first_seen_samples: u64,
    /// Bit `n` is set when a note played on channel [`ChannelId::flat`] `n`.
    pub channels_seen: u32,
    pub note_count: usize,
    /// The loudest and quietest levels it was played at (`0` is full volume).
    pub level_range: (u8, u8),
    /// The fields some note changed after its key-on burst. Carrier levels are
    /// not counted -- that is volume, and every fade would light it up.
    pub mutated_fields: FieldSet,
    /// How many notes carry such a change.
    pub mutated_notes: usize,
    /// Whether some register the patch reads was never written, and so counts
    /// as the chip's power-on zero.
    pub assumed_defaults: bool,
    /// Whether the chip's mode masked a waveform the song asked for: a
    /// YMF262 outside OPL3 mode keeps two bits of it, a YM3812 with waveform
    /// select disabled plays a sine whatever was written.
    pub masked_waveform: bool,
    /// The highest waveform every note of the patch could be given: 7 if the
    /// chip was a YMF262 in OPL3 mode at each of them, else 3. It is the mode
    /// that decides and not the chip -- a YMF262 that was never put in OPL3
    /// mode keeps two bits of a waveform, as a YM3812 does -- so this is what
    /// an edit to the patch's waveform has to keep within to be played as
    /// asked. Also the mask the chip puts on one it is asked for.
    pub waveform_max: u8,
    /// The stereo bits of the reference note's `0xC0` (`0x10` left, `0x20`
    /// right). Recorded, but not part of the patch.
    pub pan: u8,
    /// The tremolo (`0x80`) and vibrato (`0x40`) depth bits of `0xBD` when the
    /// reference note was keyed. Global to the chip, not part of the patch.
    pub depth: u8,
}

/// Something about the stream worth telling the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractWarning {
    /// The second channel of a four-operator pair had its own key bit set.
    /// The chip ignores it while the pair is enabled.
    PairChannelKeyed { count: usize },
    /// A melodic key-on was written to channel 7, 8 or 9 in rhythm mode.
    RhythmChannelKeyed { count: usize },
    /// Notes were keyed on a YMF262's second register file while OPL3 mode was
    /// off. Real hardware does not sound them.
    CompatModeHighBank { count: usize },
}

impl core::fmt::Display for ExtractWarning {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Self::PairChannelKeyed { count } => write!(
                f,
                "{count} key-on(s) on the second channel of a four-operator pair were ignored, as the chip ignores them."
            ),
            Self::RhythmChannelKeyed { count } => write!(
                f,
                "{count} melodic key-on(s) on a rhythm-mode channel were not read as notes."
            ),
            Self::CompatModeHighBank { count } => write!(
                f,
                "{count} note(s) play on the second register set while OPL3 mode is off; real hardware keeps them silent."
            ),
        }
    }
}

/// Every instrument a stream plays, and every note that plays one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchSet {
    pub opl_type: OplType,
    pub options: ExtractOptions,
    /// In order of first appearance.
    pub patches: Vec<PatchEntry>,
    /// In stream order.
    pub notes: Vec<NoteInstance>,
    /// The song's driver tick, in samples at 44100 Hz: how often its player
    /// ran, estimated from the waits between bursts of writes. What a note's
    /// automation offsets are rounded to when notes are compared. A stream with
    /// no waits to judge by reports a 60 Hz frame (735).
    pub tick_samples: u32,
    pub warnings: Vec<ExtractWarning>,
    /// Groups of patches that differ only in a modulator's level -- likely one
    /// instrument whose driver scales the modulator with velocity. Empty when
    /// [`ExtractOptions::merge_modulator_level`] already folded them.
    pub families: Vec<Vec<PatchId>>,
}

impl PatchSet {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.patches.is_empty()
    }

    /// The notes that play `patch`, in stream order.
    pub fn notes_of(&self, patch: PatchId) -> impl Iterator<Item = &NoteInstance> {
        self.notes.iter().filter(move |note| note.patch == patch)
    }

    /// When `patch` is first heard, in milliseconds.
    #[must_use]
    pub fn first_seen_ms(&self, patch: PatchId) -> u32 {
        self.patches.get(patch).map_or(0, |entry| {
            crate::util::smp64_to_ms(entry.first_seen_samples, VGM_SAMPLE_RATE)
        })
    }
}

/// Extracts the instruments of an OPL VGM, or `None` if the file is not one.
///
/// A DRO is extracted through its VGM projection
/// ([`dro_to_vgm`](crate::convert::dro_to_vgm)), which is also what plays it:
/// the projection supplies the waveform-select enable a v1 capture leaves out
/// and hoists an OPL3 capture's mode enable, so the instruments found are the
/// ones heard.
#[must_use]
pub fn extract_vgm(file: &VgmFile, options: ExtractOptions) -> Option<PatchSet> {
    let opl = file.opl()?;
    Some(extract(
        (0..opl.len()).map(|index| opl.instruction(index)),
        opl.opl_type(),
        options,
    ))
}

/// Extracts the instruments of an OPL instruction stream.
///
/// `instructions` yields one item per row, `None` for a row that is not an OPL
/// instruction, so the indices recorded on each [`NoteInstance`] are the
/// stream's own row numbers. Time is counted in samples at 44100 Hz; a DRO's
/// millisecond delays are converted.
pub fn extract<I>(instructions: I, opl_type: OplType, options: ExtractOptions) -> PatchSet
where
    I: IntoIterator<Item = Option<Instruction>>,
{
    let mut walker = Walker::new(opl_type, options);
    for (index, instruction) in instructions.into_iter().enumerate() {
        match instruction {
            None => {}
            Some(Instruction::BankSwitch(bank)) => walker.selected_bank = bank,
            Some(Instruction::Register { reg, value, bank }) => {
                let bank = bank.unwrap_or(walker.selected_bank);
                walker.write(index, bank, reg, value);
            }
            Some(Instruction::DelayMs { ms, .. }) => {
                walker.advance(u64::from(ms) * u64::from(VGM_SAMPLE_RATE) / 1000);
            }
            Some(Instruction::DelaySamples { samples, .. }) => {
                walker.advance(u64::from(samples));
            }
        }
    }
    walker.finish()
}

/// The register groups a burst must rewrite on every operator of a voice to
/// count as a legato patch change: `0x20`, `0x60` and `0x80`, as bits indexed by
/// [`OpField::group`]. A driver loading a new instrument always writes those;
/// one nudging a single parameter does not.
const LEGATO_GROUPS: u8 = 0b0_1101;

/// A note that is sounding, and what has been written to it since the clock
/// last moved.
#[derive(Debug, Clone, Copy)]
struct Active {
    /// Index into [`Walker::notes`].
    note: usize,
    kind: PatchKind,
    channel: ChannelId,
    slots: [u8; 4],
    slot_count: usize,
    /// Still inside its key-on burst: not yet snapshotted.
    pending: bool,
    /// The first write of the current burst that landed on this voice.
    burst_first: Option<usize>,
    /// Per operator, which register groups the burst has written.
    burst_groups: [u8; 4],
    /// Whether the burst changed anything but a carrier's level.
    burst_changed: bool,
    /// The note's automation length when the burst began.
    burst_events_from: usize,
    /// The note's pitch-event count when the burst began.
    burst_pitch_from: usize,
}

impl Active {
    fn operator_of(&self, bank: Bank, slot: u8) -> Option<usize> {
        if self.channel.bank != bank {
            return None;
        }
        self.slots[..self.slot_count]
            .iter()
            .position(|&s| s == slot)
    }

    fn feedback_of(&self, channel: ChannelId) -> Option<usize> {
        if self.channel.bank != channel.bank {
            return None;
        }
        self.kind
            .feedback_channels(self.channel.index)
            .iter()
            .position(|&c| c == Some(channel.index))
    }

    fn is_melodic(&self) -> bool {
        matches!(self.kind, PatchKind::TwoOp | PatchKind::FourOp)
    }

    fn is_legato_change(&self) -> bool {
        self.burst_changed
            && self.burst_groups[..self.slot_count]
                .iter()
                .all(|groups| groups & LEGATO_GROUPS == LEGATO_GROUPS)
    }

    fn end_burst(&mut self, events: usize, pitches: usize) {
        self.burst_first = None;
        self.burst_groups = [0; 4];
        self.burst_changed = false;
        self.burst_events_from = events;
        self.burst_pitch_from = pitches;
    }
}

/// The tick a stream with no usable gaps is given: a 60 Hz frame.
const DEFAULT_TICK: u32 = 735;
/// Gaps shorter than this (2 ms) are not driver ticks: a capture's own
/// sub-tick jitter, or a logger splitting one burst.
const SHORTEST_TICK: u64 = 88;

/// The song's driver tick, in samples, from how long it waits between bursts
/// of writes.
///
/// Not simply the commonest wait. A VGM logged at a frame rate has exact
/// waits, but a DOSBox capture times a 70 Hz driver in whole milliseconds and
/// so alternates 14 and 15; and a slow tune writes on every other tick, making
/// *two* ticks the commonest wait. So gaps are grouped with a one-eighth
/// tolerance either way, the tick is the *shortest* group at least a tenth as
/// popular as the most popular, and its length is that group's mean.
fn estimate_tick(gaps: &HashMap<u64, u32>) -> u32 {
    let mut sorted: Vec<(u64, u64)> = gaps
        .iter()
        .filter(|&(&gap, _)| gap >= SHORTEST_TICK)
        .map(|(&gap, &count)| (gap, u64::from(count)))
        .collect();
    sorted.sort_unstable();
    // How many gaps fall near `gap`, and their total length.
    let near = |gap: u64| {
        sorted
            .iter()
            .filter(|&&(other, _)| other * 8 >= gap * 7 && other * 8 <= gap * 9)
            .fold((0u64, 0u64), |(count, total), &(other, n)| {
                (count + n, total + other * n)
            })
    };
    let Some(most) = sorted.iter().map(|&(gap, _)| near(gap).0).max() else {
        return DEFAULT_TICK;
    };
    sorted
        .iter()
        .map(|&(gap, _)| near(gap))
        .find(|&(count, _)| count * 10 >= most)
        .map_or(DEFAULT_TICK, |(count, total)| {
            u32::try_from((total + count / 2) / count).unwrap_or(DEFAULT_TICK)
        })
}

/// A voice read off the register shadow.
struct Snapshot {
    patch: OplPatch,
    assumed_defaults: bool,
    masked_waveform: bool,
    /// The highest waveform the chip holds in the mode the note found it in.
    waveform_max: u8,
    pan: u8,
    depth: u8,
    pitch: Pitch,
}

/// A patch while the walk is still finding its notes.
struct Draft {
    patch: OplPatch,
    /// The note the patch was read from, as an index into the walk's own
    /// (unsorted) note list.
    reference: usize,
    best_level: u8,
    pan: u8,
    depth: u8,
    assumed_defaults: bool,
    masked_waveform: bool,
    /// The least of its notes' [`Snapshot::waveform_max`].
    waveform_max: u8,
}

struct Walker {
    opl_type: OplType,
    options: ExtractOptions,
    /// DRO v1's bank-switch state.
    selected_bank: Bank,
    now: u64,
    regs: [[u8; 256]; 2],
    written: [[bool; 256]; 2],
    /// Per operator slot: whether the last waveform write had bits a YMF262
    /// outside OPL3 mode dropped.
    waveform_masked: [[bool; 0x20]; 2],
    /// The key bit last written to each channel's `0xB0` register.
    key: [bool; CHANNEL_COUNT],
    active: Vec<Active>,
    notes: Vec<NoteInstance>,
    drafts: Vec<Draft>,
    by_identity: HashMap<PatchIdentity, usize>,
    pair_keyed: usize,
    rhythm_keyed: usize,
    compat_high_notes: usize,
    /// Samples waited since the last write.
    idle: u64,
    /// How often each wait between two bursts of writes occurred, by length.
    gaps: HashMap<u64, u32>,
}

impl Walker {
    fn new(opl_type: OplType, options: ExtractOptions) -> Self {
        Self {
            opl_type,
            options,
            selected_bank: Bank::Low,
            now: 0,
            regs: [[0; 256]; 2],
            written: [[false; 256]; 2],
            waveform_masked: [[false; 0x20]; 2],
            key: [false; CHANNEL_COUNT],
            active: Vec::new(),
            notes: Vec::new(),
            drafts: Vec::new(),
            by_identity: HashMap::new(),
            pair_keyed: 0,
            rhythm_keyed: 0,
            compat_high_notes: 0,
            idle: 0,
            gaps: HashMap::new(),
        }
    }

    fn is_opl3(&self) -> bool {
        self.opl_type == OplType::Opl3
    }

    fn reg(&self, bank: Bank, reg: u8) -> u8 {
        self.regs[usize::from(bank.index())][usize::from(reg)]
    }

    /// Whether the YMF262 is in OPL3 mode (`0x105` bit 0).
    fn new_mode(&self) -> bool {
        self.is_opl3() && self.reg(Bank::High, OPL3_ENABLE) & 1 != 0
    }

    /// The four-operator pairs in force: `0x104`'s six bits, or nothing outside
    /// OPL3 mode.
    fn four_op_mask(&self) -> u8 {
        if self.new_mode() {
            self.reg(Bank::High, FOUR_OP_ENABLE) & 0x3F
        } else {
            0
        }
    }

    fn is_four_op(&self, channel: ChannelId) -> bool {
        channel
            .four_op_bit()
            .is_some_and(|bit| self.four_op_mask() >> bit & 1 != 0)
    }

    /// The register file whose `0xBD` governs `bank`'s channels: a dual OPL2
    /// has one per chip, a YMF262 has one (port 1's is not connected).
    fn rhythm_bank(&self, bank: Bank) -> Bank {
        if self.is_opl3() { Bank::Low } else { bank }
    }

    fn rhythm_mode(&self, bank: Bank) -> bool {
        // A YMF262's rhythm section is channels 7-9 of its first file only.
        if self.is_opl3() && bank == Bank::High {
            return false;
        }
        self.reg(self.rhythm_bank(bank), PERCUSSION_REGISTER) & RHYTHM_BIT != 0
    }

    fn store(&mut self, bank: Bank, reg: u8, value: u8) {
        let file = usize::from(bank.index());
        self.regs[file][usize::from(reg)] = value;
        self.written[file][usize::from(reg)] = true;
    }

    fn write(&mut self, index: usize, bank: Bank, reg: u8, value: u8) {
        // A single OPL2 has no second file; a write steered there has no chip
        // to land on.
        if self.opl_type == OplType::Opl2 && bank == Bank::High {
            return;
        }
        // A wait that ends in a write is a gap between two bursts.
        if self.idle > 0 {
            *self.gaps.entry(self.idle).or_default() += 1;
            self.idle = 0;
        }
        let previous = self.reg(bank, reg);
        match reg {
            0x20..=0x35 | 0x40..=0x55 | 0x60..=0x75 | 0x80..=0x95 | 0xE0..=0xF5 => {
                let slot = reg & 0x1F;
                // The four addresses in each group that are not operator slots
                // are hardware no-ops.
                if slot_owner(slot).is_none() {
                    return;
                }
                let base = reg & 0xE0;
                let group = OPERATOR_REGISTERS
                    .iter()
                    .position(|&b| b == base)
                    .expect("the match arm admits only the five operator groups");
                let mut value = value;
                if base == 0xE0 {
                    value &= OpField::Waveform.mask();
                    if self.is_opl3() {
                        // The YMF262 masks a waveform as it is written, by the
                        // mode in force then -- not by the mode at key-on.
                        let kept = if self.new_mode() { value } else { value & 0x03 };
                        self.waveform_masked[usize::from(bank.index())][usize::from(slot)] =
                            kept != value;
                        value = kept;
                    }
                }
                self.store(bank, reg, value);
                self.operator_written(index, bank, group, slot, previous, value);
            }
            0xA0..=0xA8 => {
                self.store(bank, reg, value);
                self.pitch_written(index, ChannelId::new(bank, reg - FREQUENCY_LOW));
            }
            0xB0..=0xB8 => {
                let channel = ChannelId::new(bank, reg - KEY_ON);
                self.store(bank, reg, value);
                self.key_written(index, channel, value);
                // After the key edge: a key-on has just made the note pending,
                // and a key-off has ended it, so only a held note sees this.
                self.pitch_written(index, channel);
            }
            PERCUSSION_REGISTER => {
                // Port 1's 0xBD is not connected on a YMF262.
                if self.is_opl3() && bank == Bank::High {
                    return;
                }
                self.store(bank, reg, value);
                self.rhythm_written(index, bank, previous, value);
            }
            0xC0..=0xC8 => {
                self.store(bank, reg, value);
                let channel = ChannelId::new(bank, reg - FEEDBACK_CONNECTION);
                self.feedback_written(index, channel, previous, value);
            }
            FOUR_OP_ENABLE | OPL3_ENABLE if self.is_opl3() && bank == Bank::High => {
                let before = self.four_op_mask();
                self.store(bank, reg, value);
                let after = self.four_op_mask();
                self.four_op_changed(index, before, after);
            }
            _ => self.store(bank, reg, value),
        }
    }

    /// The carriers of the voice on `channel` as the registers stand now.
    fn carriers(&self, kind: PatchKind, channel: ChannelId) -> [bool; 4] {
        let mut patch = OplPatch::blank(kind);
        for (which, feedback) in kind.feedback_channels(channel.index).iter().enumerate() {
            if let Some(feedback) = feedback {
                patch.fb_conn[which] = self.reg(channel.bank, FEEDBACK_CONNECTION + feedback);
            }
        }
        patch.carriers()
    }

    fn operator_written(
        &mut self,
        index: usize,
        bank: Bank,
        group: usize,
        slot: u8,
        previous: u8,
        value: u8,
    ) {
        let Some((at, op)) = self
            .active
            .iter()
            .enumerate()
            .find_map(|(at, active)| Some((at, active.operator_of(bank, slot)?)))
        else {
            return;
        };
        let active = self.active[at];
        if active.pending {
            return;
        }
        let carrier = self.carriers(active.kind, active.channel)[op];
        let offset_samples = self.offset_into(active.note);
        let mut changed = false;
        for field in OpField::ALL {
            if field.group() != group || previous & field.mask() == value & field.mask() {
                continue;
            }
            self.notes[active.note].automation.push(AutomationEvent {
                index,
                offset_samples,
                field: PatchField::Op {
                    op: op as u8,
                    field,
                },
                value: (value & field.mask()) >> field.mask().trailing_zeros(),
            });
            changed |= !(carrier && field == OpField::Level);
        }
        let active = &mut self.active[at];
        active.burst_first.get_or_insert(index);
        active.burst_groups[op] |= 1 << group;
        active.burst_changed |= changed;
    }

    fn feedback_written(&mut self, index: usize, channel: ChannelId, previous: u8, value: u8) {
        let Some((at, which)) = self
            .active
            .iter()
            .enumerate()
            .find_map(|(at, active)| Some((at, active.feedback_of(channel)?)))
        else {
            return;
        };
        let active = self.active[at];
        if active.pending {
            return;
        }
        let offset_samples = self.offset_into(active.note);
        let mut changed = false;
        // The second channel of a four-operator pair contributes its
        // connection bit only.
        let fields: &[(PatchField, u8)] = if which == 0 {
            &[
                (PatchField::Feedback, 0x0E),
                (PatchField::Connection(0), 0x01),
            ]
        } else {
            &[(PatchField::Connection(1), 0x01)]
        };
        for &(field, mask) in fields {
            if previous & mask == value & mask {
                continue;
            }
            self.notes[active.note].automation.push(AutomationEvent {
                index,
                offset_samples,
                field,
                value: (value & mask) >> mask.trailing_zeros(),
            });
            changed = true;
        }
        let active = &mut self.active[at];
        active.burst_first.get_or_insert(index);
        active.burst_changed |= changed;
    }

    fn offset_into(&self, note: usize) -> u32 {
        u32::try_from(self.now - self.notes[note].start_samples).unwrap_or(u32::MAX)
    }

    /// The pitch `channel`'s two frequency registers hold between them.
    fn pitch_of(&self, channel: ChannelId) -> Pitch {
        let high = self.reg(channel.bank, KEY_ON + channel.index);
        Pitch {
            fnum: u16::from(self.reg(channel.bank, FREQUENCY_LOW + channel.index))
                | u16::from(high & 0x03) << 8,
            block: (high >> 2) & 0x07,
        }
    }

    /// A frequency register of `channel` was written: if a melodic note is
    /// held there and its pitch moved, that is a bend, a slide or a vibrato.
    fn pitch_written(&mut self, index: usize, channel: ChannelId) {
        let Some(active) = self
            .active
            .iter()
            .find(|active| active.is_melodic() && active.channel == channel && !active.pending)
            .copied()
        else {
            return;
        };
        let pitch = self.pitch_of(channel);
        let offset_samples = self.offset_into(active.note);
        let note = &mut self.notes[active.note];
        if note.pitch_after(note.pitch_events.len()) != pitch {
            note.pitch_events.push(PitchEvent {
                index,
                offset_samples,
                pitch,
            });
        }
    }

    fn key_written(&mut self, index: usize, channel: ChannelId, value: u8) {
        let flat = channel.flat();
        let was = self.key[flat];
        let now = value & KEY_ON_BIT != 0;
        self.key[flat] = now;
        if was == now {
            return;
        }
        if channel.index >= 6 && self.rhythm_mode(channel.bank) {
            // The channel's operators are drums now, keyed from 0xBD.
            self.rhythm_keyed += usize::from(now);
            return;
        }
        if channel.four_op_first().is_some() && self.is_four_op(channel) {
            // The chip takes the pair's key from its first channel alone.
            self.pair_keyed += usize::from(now);
            return;
        }
        if now {
            let kind = if channel.four_op_second().is_some() && self.is_four_op(channel) {
                PatchKind::FourOp
            } else {
                PatchKind::TwoOp
            };
            self.open(kind, channel, index, false);
        } else {
            self.close_melodic(channel, index);
        }
    }

    fn rhythm_written(&mut self, index: usize, bank: Bank, previous: u8, value: u8) {
        let was_rhythm = previous & RHYTHM_BIT != 0;
        let is_rhythm = value & RHYTHM_BIT != 0;
        if is_rhythm && !was_rhythm {
            // The three channels stop being melodic voices.
            for channel in 6..9 {
                self.close_melodic(ChannelId::new(bank, channel), index);
            }
        }
        for drum in DrumKind::ALL {
            let was = was_rhythm && previous & drum.key_bit() != 0;
            let is = is_rhythm && value & drum.key_bit() != 0;
            let channel = ChannelId::new(bank, drum.channel());
            match (was, is) {
                (false, true) => self.open(PatchKind::Drum(drum), channel, index, false),
                (true, false) => {
                    let found = self.active.iter().position(|active| {
                        active.kind == PatchKind::Drum(drum) && active.channel == channel
                    });
                    if let Some(at) = found {
                        self.close(at, index);
                    }
                }
                _ => {}
            }
        }
        if was_rhythm && !is_rhythm {
            // The three channels are melodic voices again. The chip keeps a
            // channel's own key bit apart from the drum keys all through
            // rhythm mode, so one written while its operators were drums is
            // live now: a note that starts without a key edge, as one does
            // when a four-operator pair splits.
            for channel in 6..9 {
                let channel = ChannelId::new(bank, channel);
                if self.key[channel.flat()] {
                    self.open(PatchKind::TwoOp, channel, index, false);
                }
            }
        }
    }

    /// A pair forming or splitting re-routes operators under whatever is keyed,
    /// which is a new voice starting without a key edge.
    fn four_op_changed(&mut self, index: usize, before: u8, after: u8) {
        for bit in 0..6u8 {
            let was = before >> bit & 1 != 0;
            let is = after >> bit & 1 != 0;
            if was == is {
                continue;
            }
            let first = ChannelId::new(Bank::from_bit(bit / 3), bit % 3);
            let second = ChannelId::new(first.bank, first.index + 3);
            if is {
                if self.key[first.flat()] {
                    // Takes over both channels' operators, ending what they
                    // were playing.
                    self.open(PatchKind::FourOp, first, index, false);
                } else {
                    self.close_melodic(second, index);
                }
            } else {
                self.close_melodic(first, index);
                // The second channel's key bit was latent while paired; it is
                // live again now.
                for channel in [first, second] {
                    if self.key[channel.flat()] {
                        self.open(PatchKind::TwoOp, channel, index, false);
                    }
                }
            }
        }
    }

    fn open(&mut self, kind: PatchKind, channel: ChannelId, index: usize, legato: bool) {
        let (slots, slot_count) = kind.slots(channel.index);
        // Whatever was sounding on these operators stops being that note.
        let mut at = 0;
        while at < self.active.len() {
            let other = &self.active[at];
            let shared = slots[..slot_count]
                .iter()
                .any(|&slot| other.operator_of(channel.bank, slot).is_some());
            if shared {
                self.close(at, index);
            } else {
                at += 1;
            }
        }
        if self.is_opl3() && channel.bank == Bank::High && !self.new_mode() {
            self.compat_high_notes += 1;
        }
        let note = self.notes.len();
        self.notes.push(NoteInstance::starting(
            kind, channel, index, self.now, legato,
        ));
        self.active.push(Active {
            note,
            kind,
            channel,
            slots,
            slot_count,
            pending: true,
            burst_first: None,
            burst_groups: [0; 4],
            burst_changed: false,
            burst_events_from: 0,
            burst_pitch_from: 0,
        });
    }

    fn close_melodic(&mut self, channel: ChannelId, index: usize) {
        let found = self
            .active
            .iter()
            .position(|active| active.is_melodic() && active.channel == channel);
        if let Some(at) = found {
            self.close(at, index);
        }
    }

    fn close(&mut self, at: usize, index: usize) {
        let active = self.active.swap_remove(at);
        if active.pending {
            // Keyed and released inside one burst: the registers as they stand
            // are all the note ever was.
            self.take_snapshot(&active);
        } else {
            // No time passed between these writes and the release, so they
            // changed nothing that was heard -- they are the next note arriving.
            let note = &mut self.notes[active.note];
            note.automation.truncate(active.burst_events_from);
            note.pitch_events.truncate(active.burst_pitch_from);
        }
        let note = &mut self.notes[active.note];
        note.end_index = Some(index);
        note.end_samples = Some(self.now);
    }

    /// The clock is about to move: every burst in progress is over.
    fn settle(&mut self) {
        for at in 0..self.active.len() {
            let active = self.active[at];
            if active.pending {
                self.take_snapshot(&active);
                self.active[at].pending = false;
            } else if active.is_legato_change() {
                self.split_legato(at);
            } else {
                if self.notes[active.note].automation.len() > active.burst_events_from {
                    let level = self.snapshot(active.kind, active.channel).patch.level();
                    let range = &mut self.notes[active.note].level_range;
                    *range = (range.0.min(level), range.1.max(level));
                }
                // A pitch is two registers, so one change can be two writes;
                // only where the burst left it was ever heard.
                let pitches = &mut self.notes[active.note].pitch_events;
                if pitches.len() > active.burst_pitch_from + 1 {
                    let last = pitches.len() - 1;
                    pitches.drain(active.burst_pitch_from..last);
                }
            }
            let note = &self.notes[self.active[at].note];
            let (events, pitches) = (note.automation.len(), note.pitch_events.len());
            self.active[at].end_burst(events, pitches);
        }
    }

    /// Ends the note at `at` where its burst began and starts another on the
    /// same voice, playing whatever the burst left in the registers.
    fn split_legato(&mut self, at: usize) {
        let active = self.active[at];
        let first = active
            .burst_first
            .expect("a burst that changed something has a first write");
        let old = &mut self.notes[active.note];
        old.automation.truncate(active.burst_events_from);
        old.pitch_events.truncate(active.burst_pitch_from);
        old.end_index = Some(first);
        old.end_samples = Some(self.now);
        let note = self.notes.len();
        self.notes.push(NoteInstance::starting(
            active.kind,
            active.channel,
            first,
            self.now,
            true,
        ));
        self.active[at].note = note;
        let active = self.active[at];
        self.take_snapshot(&active);
    }

    fn advance(&mut self, samples: u64) {
        if samples == 0 {
            return;
        }
        self.settle();
        self.now += samples;
        self.idle += samples;
    }

    /// The waveform an operator actually plays, and whether that is less than
    /// was asked for.
    fn effective_waveform(&self, bank: Bank, slot: u8) -> (u8, bool) {
        let stored = self.reg(bank, 0xE0 + slot);
        if self.is_opl3() {
            let masked = self.waveform_masked[usize::from(bank.index())][usize::from(slot)];
            return (stored, masked);
        }
        // A YM3812 has four waveforms, and only with waveform select enabled.
        let enabled = self.reg(bank, 0x01) & WAVEFORM_SELECT_ENABLE != 0;
        let effective = if enabled { stored & 0x03 } else { 0 };
        (effective, effective != stored)
    }

    fn snapshot(&self, kind: PatchKind, channel: ChannelId) -> Snapshot {
        let bank = channel.bank;
        let file = usize::from(bank.index());
        let (slots, slot_count) = kind.slots(channel.index);
        let mut patch = OplPatch::blank(kind);
        let mut assumed_defaults = false;
        let mut masked_waveform = false;
        for (op, &slot) in slots[..slot_count].iter().enumerate() {
            let mut bytes = [0u8; 5];
            for (group, base) in OPERATOR_REGISTERS.iter().enumerate() {
                let reg = base + slot;
                bytes[group] = self.reg(bank, reg);
                assumed_defaults |= !self.written[file][usize::from(reg)];
            }
            let (waveform, masked) = self.effective_waveform(bank, slot);
            bytes[4] = waveform;
            masked_waveform |= masked;
            patch.ops[op] = Operator::from_bytes(bytes);
        }
        let mut pan = 0;
        for (which, feedback) in kind.feedback_channels(channel.index).iter().enumerate() {
            let Some(feedback) = feedback else { continue };
            let reg = FEEDBACK_CONNECTION + feedback;
            let value = self.reg(bank, reg);
            assumed_defaults |= !self.written[file][usize::from(reg)];
            patch.fb_conn[which] = value;
            if which == 0 {
                pan = value & 0x30;
            }
        }
        let pitch_channel = match kind {
            PatchKind::Drum(drum) => drum.channel(),
            _ => channel.index,
        };
        let high = self.reg(bank, KEY_ON + pitch_channel);
        let pitch = Pitch {
            fnum: u16::from(self.reg(bank, FREQUENCY_LOW + pitch_channel))
                | u16::from(high & 0x03) << 8,
            block: (high >> 2) & 0x07,
        };
        Snapshot {
            patch: patch.canonical(),
            assumed_defaults,
            masked_waveform,
            waveform_max: if self.new_mode() { 7 } else { 3 },
            pan,
            depth: self.reg(self.rhythm_bank(bank), PERCUSSION_REGISTER) & 0xC0,
            pitch,
        }
    }

    /// Reads `active`'s voice off the registers and files its note under the
    /// patch that reading is.
    fn take_snapshot(&mut self, active: &Active) {
        let snapshot = self.snapshot(active.kind, active.channel);
        let level = snapshot.patch.level();
        let identity = snapshot.patch.identity(self.options.merge_modulator_level);
        let id = *self.by_identity.entry(identity).or_insert_with(|| {
            self.drafts.push(Draft {
                patch: snapshot.patch,
                reference: active.note,
                best_level: level,
                pan: snapshot.pan,
                depth: snapshot.depth,
                assumed_defaults: false,
                masked_waveform: false,
                waveform_max: snapshot.waveform_max,
            });
            self.drafts.len() - 1
        });
        let draft = &mut self.drafts[id];
        draft.assumed_defaults |= snapshot.assumed_defaults;
        draft.masked_waveform |= snapshot.masked_waveform;
        draft.waveform_max = draft.waveform_max.min(snapshot.waveform_max);
        // The loudest note is the reference; the earliest of equals wins.
        if level < draft.best_level {
            draft.patch = snapshot.patch;
            draft.reference = active.note;
            draft.best_level = level;
            draft.pan = snapshot.pan;
            draft.depth = snapshot.depth;
        }
        let note = &mut self.notes[active.note];
        note.patch = id;
        note.pitch = snapshot.pitch;
        note.level = level;
        note.level_range = (level, level);
        note.op_levels = snapshot.patch.ops.map(Operator::level);
    }

    fn finish(mut self) -> PatchSet {
        // Whatever is still inside its burst at the end is snapshotted as it
        // stands; notes still sounding simply have no end.
        self.settle();

        // A legato change is filed after the notes keyed later in its burst;
        // put the notes back in stream order.
        let mut order: Vec<usize> = (0..self.notes.len()).collect();
        order.sort_by_key(|&note| (self.notes[note].index, note));
        let mut position = vec![0usize; order.len()];
        for (new, &old) in order.iter().enumerate() {
            position[old] = new;
        }
        let mut slots: Vec<Option<NoteInstance>> = self.notes.into_iter().map(Some).collect();
        let mut notes: Vec<NoteInstance> = order
            .iter()
            .map(|&old| slots[old].take().expect("each note is moved once"))
            .collect();

        // Number the patches in order of first appearance.
        let mut renumbered = vec![usize::MAX; self.drafts.len()];
        let mut first_notes = Vec::with_capacity(self.drafts.len());
        for (at, note) in notes.iter_mut().enumerate() {
            if renumbered[note.patch] == usize::MAX {
                renumbered[note.patch] = first_notes.len();
                first_notes.push(at);
            }
            note.patch = renumbered[note.patch];
        }
        let mut drafts: Vec<Option<Draft>> = self.drafts.into_iter().map(Some).collect();
        let mut by_new: Vec<Option<Draft>> = (0..first_notes.len()).map(|_| None).collect();
        for (old, new) in renumbered.into_iter().enumerate() {
            by_new[new] = drafts[old].take();
        }

        let mut patches: Vec<PatchEntry> = by_new
            .into_iter()
            .zip(&first_notes)
            .enumerate()
            .map(|(id, (draft, &first_note))| {
                let draft = draft.expect("every patch has the note that made it");
                PatchEntry {
                    patch: draft.patch,
                    name: format!("Ins {:03}", id + 1),
                    reference: position[draft.reference],
                    first_note,
                    first_seen_samples: notes[first_note].start_samples,
                    channels_seen: 0,
                    note_count: 0,
                    level_range: (u8::MAX, 0),
                    mutated_fields: FieldSet::new(),
                    mutated_notes: 0,
                    assumed_defaults: draft.assumed_defaults,
                    masked_waveform: draft.masked_waveform,
                    waveform_max: draft.waveform_max,
                    pan: draft.pan,
                    depth: draft.depth,
                }
            })
            .collect();

        for note in &notes {
            let entry = &mut patches[note.patch];
            entry.note_count += 1;
            entry.channels_seen |= 1 << note.channel.flat();
            entry.level_range = (
                entry.level_range.0.min(note.level_range.0),
                entry.level_range.1.max(note.level_range.1),
            );
            let carriers = entry.patch.carriers();
            let mut mutated = FieldSet::new();
            for event in &note.automation {
                let is_velocity = matches!(
                    event.field,
                    PatchField::Op { op, field: OpField::Level } if carriers[usize::from(op)]
                );
                if !is_velocity {
                    mutated.insert(event.field);
                }
            }
            if !mutated.is_empty() {
                entry.mutated_notes += 1;
                entry.mutated_fields.extend(mutated);
            }
        }

        let mut families = Vec::new();
        if !self.options.merge_modulator_level {
            let mut by_family: HashMap<PatchIdentity, Vec<PatchId>> = HashMap::new();
            for (id, entry) in patches.iter().enumerate() {
                by_family
                    .entry(entry.patch.identity(true))
                    .or_default()
                    .push(id);
            }
            families = by_family
                .into_values()
                .filter(|members| members.len() > 1)
                .collect();
            families.sort();
        }

        let mut warnings = Vec::new();
        if self.pair_keyed > 0 {
            warnings.push(ExtractWarning::PairChannelKeyed {
                count: self.pair_keyed,
            });
        }
        if self.rhythm_keyed > 0 {
            warnings.push(ExtractWarning::RhythmChannelKeyed {
                count: self.rhythm_keyed,
            });
        }
        if self.compat_high_notes > 0 {
            warnings.push(ExtractWarning::CompatModeHighBank {
                count: self.compat_high_notes,
            });
        }

        PatchSet {
            opl_type: self.opl_type,
            options: self.options,
            patches,
            notes,
            warnings,
            families,
            tick_samples: estimate_tick(&self.gaps),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::song::DelayKind;

    /// A hand-built instruction stream.
    #[derive(Default)]
    struct Song(Vec<Option<Instruction>>);

    impl Song {
        fn write_to(&mut self, bank: Bank, reg: u8, value: u8) -> &mut Self {
            self.0.push(Some(Instruction::Register {
                reg,
                value,
                bank: Some(bank),
            }));
            self
        }

        fn low(&mut self, reg: u8, value: u8) -> &mut Self {
            self.write_to(Bank::Low, reg, value)
        }

        fn high(&mut self, reg: u8, value: u8) -> &mut Self {
            self.write_to(Bank::High, reg, value)
        }

        fn wait(&mut self, samples: u32) -> &mut Self {
            self.0.push(Some(Instruction::DelaySamples {
                kind: DelayKind::Long,
                samples,
            }));
            self
        }

        /// Loads a two-operator patch onto `channel` of `bank`.
        fn load(
            &mut self,
            bank: Bank,
            channel: u8,
            modulator: [u8; 5],
            carrier: [u8; 5],
            fb_conn: u8,
        ) -> &mut Self {
            let [m, c] = ChannelId::new(bank, channel).slots();
            for (group, base) in OPERATOR_REGISTERS.iter().enumerate() {
                self.write_to(bank, base + m, modulator[group]);
                self.write_to(bank, base + c, carrier[group]);
            }
            self.write_to(bank, 0xC0 + channel, fb_conn)
        }

        fn key_on(&mut self, bank: Bank, channel: u8) -> &mut Self {
            self.write_to(bank, 0xA0 + channel, 0x98)
                .write_to(bank, 0xB0 + channel, 0x31)
        }

        fn key_off(&mut self, bank: Bank, channel: u8) -> &mut Self {
            self.write_to(bank, 0xB0 + channel, 0x11)
        }

        fn extract(&self, opl_type: OplType) -> PatchSet {
            extract(self.0.iter().copied(), opl_type, ExtractOptions::default())
        }
    }

    const PIANO_MOD: [u8; 5] = [0x21, 0x1A, 0xF2, 0x53, 0x00];
    const PIANO_CAR: [u8; 5] = [0x01, 0x00, 0xF3, 0x74, 0x00];
    const BASS_MOD: [u8; 5] = [0x02, 0x10, 0xC4, 0x25, 0x00];
    const BASS_CAR: [u8; 5] = [0x01, 0x00, 0xD5, 0x36, 0x00];

    fn carrier_level(base: [u8; 5], level: u8) -> [u8; 5] {
        let mut bytes = base;
        bytes[1] = (bytes[1] & 0xC0) | level;
        bytes
    }

    #[test]
    fn a_patch_that_visits_several_channels_is_one_patch() {
        let mut song = Song::default();
        for channel in [0, 4, 8] {
            song.load(Bank::Low, channel, PIANO_MOD, PIANO_CAR, 0x08)
                .key_on(Bank::Low, channel)
                .wait(1000)
                .key_off(Bank::Low, channel)
                .wait(100);
        }
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.patches.len(), 1);
        assert_eq!(set.notes.len(), 3);
        let entry = &set.patches[0];
        assert_eq!(entry.note_count, 3);
        assert_eq!(entry.channels_seen, 0b1_0001_0001);
        assert_eq!(entry.name, "Ins 001");
        assert_eq!(entry.patch.ops[0], Operator::from_bytes(PIANO_MOD));
    }

    #[test]
    fn two_instruments_alternating_on_one_channel_are_two_patches() {
        let mut song = Song::default();
        for _ in 0..3 {
            for (modulator, carrier) in [(PIANO_MOD, PIANO_CAR), (BASS_MOD, BASS_CAR)] {
                song.load(Bank::Low, 2, modulator, carrier, 0x08)
                    .key_on(Bank::Low, 2)
                    .wait(500)
                    .key_off(Bank::Low, 2)
                    .wait(50);
            }
        }
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.patches.len(), 2);
        assert_eq!(set.notes.len(), 6);
        let played: Vec<PatchId> = set.notes.iter().map(|note| note.patch).collect();
        assert_eq!(played, [0, 1, 0, 1, 0, 1]);
    }

    /// A driver that keys on first and loads the operators after, in the same
    /// zero-time burst, plays the same instrument as one that loads first.
    #[test]
    fn operators_loaded_after_the_key_on_are_still_the_notes_patch() {
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(Bank::Low, 0)
            .wait(500)
            .key_off(Bank::Low, 0)
            .wait(50);
        // Channel 1 still holds zeroes when its key goes on.
        song.key_on(Bank::Low, 1)
            .load(Bank::Low, 1, PIANO_MOD, PIANO_CAR, 0x08)
            .wait(500)
            .key_off(Bank::Low, 1)
            .wait(50);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.patches.len(), 1);
        assert_eq!(set.notes.len(), 2);
        assert!(set.notes.iter().all(|note| note.automation.is_empty()));
    }

    #[test]
    fn a_key_on_off_on_inside_one_burst_is_two_notes() {
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(Bank::Low, 0)
            .key_off(Bank::Low, 0)
            .load(Bank::Low, 0, BASS_MOD, BASS_CAR, 0x08)
            .key_on(Bank::Low, 0)
            .wait(500);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.notes.len(), 2);
        assert_eq!(set.patches.len(), 2);
        // The first note is the piano, not polluted by the bass that followed.
        assert_eq!(set.patches[0].patch.ops[1], Operator::from_bytes(PIANO_CAR));
        assert_eq!(set.patches[1].patch.ops[1], Operator::from_bytes(BASS_CAR));
        assert_eq!(set.notes[0].end_samples, Some(0));
        assert_eq!(set.notes[1].end_index, None);
    }

    #[test]
    fn channels_programmed_up_front_resolve_when_their_notes_come() {
        let mut song = Song::default();
        for channel in 0..9u8 {
            let mut carrier = PIANO_CAR;
            // Nine different instruments: the multiplier tells them apart.
            carrier[0] = channel;
            song.load(Bank::Low, channel, PIANO_MOD, carrier, 0x08);
        }
        song.wait(4410);
        for channel in 0..9 {
            song.key_on(Bank::Low, channel).wait(100);
        }
        // Then all nine at one instant.
        for channel in 0..9 {
            song.key_off(Bank::Low, channel);
        }
        song.wait(10);
        for channel in 0..9 {
            song.key_on(Bank::Low, channel);
        }
        song.wait(100);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.patches.len(), 9);
        assert_eq!(set.notes.len(), 18);
        for (channel, entry) in set.patches.iter().enumerate() {
            assert_eq!(entry.patch.ops[1].get(OpField::Multiplier), channel as u8);
            assert_eq!(entry.note_count, 2);
        }
    }

    #[test]
    fn velocity_and_fades_do_not_make_new_patches() {
        let mut song = Song::default();
        for level in [0x00, 0x10, 0x20] {
            song.load(
                Bank::Low,
                0,
                PIANO_MOD,
                carrier_level(PIANO_CAR, level),
                0x08,
            )
            .key_on(Bank::Low, 0)
            .wait(500);
            // A fade, written whole-byte as drivers do.
            for step in 1..=4 {
                song.low(0x43, level + step).wait(100);
            }
            song.key_off(Bank::Low, 0).wait(50);
        }
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.patches.len(), 1);
        let entry = &set.patches[0];
        assert_eq!(entry.note_count, 3);
        assert_eq!(entry.level_range, (0x00, 0x24));
        // Fading is volume, not a mutation of the instrument.
        assert!(entry.mutated_fields.is_empty());
        assert_eq!(entry.mutated_notes, 0);
        // The loudest note is the one the patch is read from.
        assert_eq!(entry.reference, 0);
        assert_eq!(entry.patch.ops[1].level(), 0);
        assert_eq!(set.notes[1].level, 0x10);
        assert_eq!(set.notes[1].level_range, (0x10, 0x14));
        assert_eq!(set.notes[1].automation.len(), 4);
    }

    #[test]
    fn a_family_that_differs_only_in_modulator_level_is_reported_and_mergeable() {
        let mut song = Song::default();
        for level in [0x1A, 0x12, 0x0A] {
            let mut modulator = PIANO_MOD;
            modulator[1] = level;
            song.load(Bank::Low, 0, modulator, PIANO_CAR, 0x08)
                .key_on(Bank::Low, 0)
                .wait(500)
                .key_off(Bank::Low, 0)
                .wait(50);
        }
        song.load(Bank::Low, 0, BASS_MOD, BASS_CAR, 0x08)
            .key_on(Bank::Low, 0)
            .wait(500);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.patches.len(), 4);
        assert_eq!(set.families, [vec![0, 1, 2]]);

        let merged = extract(
            song.0.iter().copied(),
            OplType::Opl2,
            ExtractOptions {
                merge_modulator_level: true,
            },
        );
        assert_eq!(merged.patches.len(), 2);
        assert!(merged.families.is_empty());
        assert_eq!(merged.patches[0].note_count, 3);
    }

    #[test]
    fn a_vibrato_toggle_mid_note_is_a_mutation_not_a_patch() {
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(Bank::Low, 0)
            .wait(2000)
            .low(0x23, PIANO_CAR[0] | 0x40)
            .wait(2000)
            .key_off(Bank::Low, 0)
            .wait(50);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.patches.len(), 1);
        assert_eq!(set.notes.len(), 1);
        let vibrato = PatchField::Op {
            op: 1,
            field: OpField::Vibrato,
        };
        assert_eq!(
            set.patches[0].mutated_fields.iter().collect::<Vec<_>>(),
            [vibrato]
        );
        assert_eq!(set.patches[0].mutated_notes, 1);
        let event = set.notes[0].automation[0];
        assert_eq!(event.field, vibrato);
        assert_eq!(event.value, 1);
        assert_eq!(event.offset_samples, 2000);
        // The patch itself is the state at key-on.
        assert_eq!(set.patches[0].patch.ops[1].get(OpField::Vibrato), 0);
    }

    /// The writes that arrive in the same instant as the key-off are the next
    /// note's patch, not a change to the one ending.
    #[test]
    fn a_patch_loaded_just_before_the_key_off_is_not_a_mutation() {
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(Bank::Low, 0)
            .wait(2000)
            .load(Bank::Low, 0, BASS_MOD, BASS_CAR, 0x08)
            .key_off(Bank::Low, 0)
            .key_on(Bank::Low, 0)
            .wait(2000);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.notes.len(), 2);
        assert_eq!(set.patches.len(), 2);
        assert!(set.notes[0].automation.is_empty());
        assert!(!set.notes[1].legato);
    }

    #[test]
    fn rewriting_every_operator_under_a_held_key_is_a_legato_change() {
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(Bank::Low, 0)
            .wait(2000);
        let swap_at = song.0.len();
        song.load(Bank::Low, 0, BASS_MOD, carrier_level(BASS_CAR, 9), 0x08)
            .wait(2000)
            .key_off(Bank::Low, 0)
            .wait(50);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.patches.len(), 2);
        assert_eq!(set.notes.len(), 2);
        let [first, second] = &set.notes[..] else {
            unreachable!()
        };
        assert!(first.automation.is_empty());
        assert_eq!(first.end_index, Some(swap_at));
        assert_eq!(first.end_samples, Some(2000));
        assert!(second.legato);
        assert_eq!(second.index, swap_at);
        assert_eq!(second.start_samples, 2000);
        assert_eq!(second.level, 9);
        assert_eq!(set.patches[1].patch.ops[0], Operator::from_bytes(BASS_MOD));
    }

    /// A driver that re-sends the whole patch every tick, unchanged, has not
    /// changed instruments.
    #[test]
    fn re_sending_the_same_patch_under_a_held_key_changes_nothing() {
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(Bank::Low, 0);
        for _ in 0..4 {
            song.wait(500)
                .load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08);
        }
        song.wait(500);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.notes.len(), 1);
        assert!(set.notes[0].automation.is_empty());
    }

    /// Enables OPL3 mode and pairs the low file's first two channels.
    fn four_op_song() -> Song {
        let mut song = Song::default();
        song.high(0x05, 0x01).high(0x04, 0x01);
        song
    }

    #[test]
    fn a_four_op_pair_is_one_note_even_with_its_second_channel_keyed() {
        let mut song = four_op_song();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x31)
            .load(Bank::Low, 3, BASS_MOD, BASS_CAR, 0x31)
            .key_on(Bank::Low, 0)
            .key_on(Bank::Low, 3)
            .wait(1000)
            .key_off(Bank::Low, 0)
            .key_off(Bank::Low, 3)
            .wait(50);
        let set = song.extract(OplType::Opl3);
        assert_eq!(set.notes.len(), 1);
        assert_eq!(set.notes[0].kind, PatchKind::FourOp);
        assert_eq!(set.notes[0].channel, ChannelId::new(Bank::Low, 0));
        let patch = set.patches[0].patch;
        assert_eq!(patch.kind, PatchKind::FourOp);
        assert_eq!(patch.ops[0], Operator::from_bytes(PIANO_MOD));
        assert_eq!(patch.ops[3], Operator::from_bytes(BASS_CAR));
        // The stereo bits are recorded beside the patch, not in it.
        assert_eq!(patch.fb_conn, [0x01, 0x01]);
        assert_eq!(set.patches[0].pan, 0x30);
        assert_eq!(
            set.warnings,
            [ExtractWarning::PairChannelKeyed { count: 1 }]
        );
    }

    #[test]
    fn un_pairing_under_a_keyed_second_channel_is_a_key_edge() {
        let mut song = four_op_song();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x30)
            .load(Bank::Low, 3, BASS_MOD, BASS_CAR, 0x30)
            .key_on(Bank::Low, 0)
            .key_on(Bank::Low, 3)
            .wait(1000);
        let split_at = song.0.len();
        song.high(0x04, 0x00).wait(1000);
        let set = song.extract(OplType::Opl3);
        // The four-operator note, then each channel on its own.
        assert_eq!(set.notes.len(), 3);
        assert_eq!(set.notes[0].kind, PatchKind::FourOp);
        assert_eq!(set.notes[0].end_index, Some(split_at));
        for note in &set.notes[1..] {
            assert_eq!(note.kind, PatchKind::TwoOp);
            assert_eq!(note.index, split_at);
            assert_eq!(note.start_samples, 1000);
        }
        assert_eq!(set.notes[1].channel.index, 0);
        assert_eq!(set.notes[2].channel.index, 3);
    }

    #[test]
    fn four_op_velocity_is_the_carriers_common_shift() {
        // Both connection bits set: operators 1, 3 and 4 are carriers.
        let mut set = None;
        for shift in [0u8, 12] {
            let mut song = four_op_song();
            song.load(
                Bank::Low,
                0,
                carrier_level(PIANO_MOD, 4 + shift),
                carrier_level(PIANO_CAR, 0x15),
                0x31,
            )
            .load(
                Bank::Low,
                3,
                carrier_level(BASS_MOD, shift),
                carrier_level(BASS_CAR, 7 + shift),
                0x31,
            )
            .key_on(Bank::Low, 0)
            .wait(1000);
            let this = song.extract(OplType::Opl3);
            assert_eq!(this.notes[0].level, shift);
            if let Some(previous) = set.replace(this.clone()) {
                let previous: PatchSet = previous;
                assert_eq!(
                    previous.patches[0].patch.identity(false),
                    this.patches[0].patch.identity(false)
                );
            }
        }
    }

    #[test]
    fn rhythm_drums_are_keyed_from_0xbd_and_are_their_own_patches() {
        let hat = [0x01, 0x05, 0xF7, 0xB5, 0x00];
        let snare = [0x02, 0x00, 0xF8, 0xA6, 0x00];
        let mut song = Song::default();
        song.load(Bank::Low, 6, BASS_MOD, BASS_CAR, 0x08)
            .load(Bank::Low, 7, hat, snare, 0x00)
            .low(0xBD, 0x20);
        // Hat and snare twice, with channel 8's 0xC0 changed in between: the
        // chip ignores it for these two, so each is still one patch.
        for fb_conn in [0x00, 0x0F] {
            song.low(0xC7, fb_conn)
                .low(0xBD, 0x20 | 0x01 | 0x08)
                .wait(500)
                .low(0xBD, 0x20)
                .wait(50);
        }
        // The bass drum twice, with its feedback changed: that is two patches.
        for fb_conn in [0x08, 0x0C] {
            song.low(0xC6, fb_conn)
                .low(0xBD, 0x20 | 0x10)
                .wait(500)
                .low(0xBD, 0x20)
                .wait(50);
        }
        let set = song.extract(OplType::Opl2);
        let kinds: Vec<PatchKind> = set.patches.iter().map(|entry| entry.patch.kind).collect();
        assert_eq!(
            kinds,
            [
                PatchKind::Drum(DrumKind::Snare),
                PatchKind::Drum(DrumKind::HiHat),
                PatchKind::Drum(DrumKind::BassDrum),
                PatchKind::Drum(DrumKind::BassDrum),
            ]
        );
        assert_eq!(set.notes.len(), 6);
        assert_eq!(set.patches[0].patch.ops[0], Operator::from_bytes(snare));
        assert_eq!(set.patches[1].patch.ops[0], Operator::from_bytes(hat));
        assert_eq!(set.patches[0].note_count, 2);
        assert_eq!(set.patches[2].patch.ops[1], Operator::from_bytes(BASS_CAR));
        assert_eq!(set.notes[0].channel, ChannelId::new(Bank::Low, 7));
    }

    /// Leaving rhythm mode hands channels 7-9 back to their melodic voices, and
    /// a key bit written while they were drums is live again -- the chip keeps
    /// it all along, apart from the drum keys in `0xBD`. So a voice keyed
    /// through rhythm mode starts sounding as a note when the mode goes off,
    /// with no key edge of its own; the same thing a four-operator pair
    /// splitting does.
    #[test]
    fn a_key_held_through_rhythm_mode_is_a_note_once_the_mode_is_left() {
        let mut song = Song::default();
        song.load(Bank::Low, 7, PIANO_MOD, PIANO_CAR, 0x08)
            .low(0xBD, 0x20)
            // Keyed while its operators are the hi-hat and the snare: not a note.
            .key_on(Bank::Low, 7)
            .wait(500)
            // Rhythm mode off, the key still down.
            .low(0xBD, 0x00)
            .wait(1000)
            .key_off(Bank::Low, 7)
            .wait(100);
        // Eleven writes of patch, the mode, two of key-on and a wait come first.
        let rhythm_off = 15;
        assert!(matches!(
            song.0[rhythm_off],
            Some(Instruction::Register {
                reg: 0xBD,
                value: 0x00,
                ..
            })
        ));

        let set = song.extract(OplType::Opl2);
        assert_eq!(set.notes.len(), 1, "{:?}", set.notes);
        let note = &set.notes[0];
        assert_eq!(note.kind, PatchKind::TwoOp);
        assert_eq!(note.channel, ChannelId::new(Bank::Low, 7));
        assert_eq!(note.index, rhythm_off, "it begins where the mode ends");
        assert_eq!(note.start_samples, 500);
        assert_eq!(note.end_samples, Some(1500));
        assert_eq!(set.patches[0].patch.ops[0], Operator::from_bytes(PIANO_MOD));
        // The key-on that went by while the channel was a drum is still said.
        assert_eq!(
            set.warnings,
            [ExtractWarning::RhythmChannelKeyed { count: 1 }]
        );

        // A channel not keyed when the mode goes off starts nothing.
        let mut quiet = Song::default();
        quiet
            .load(Bank::Low, 7, PIANO_MOD, PIANO_CAR, 0x08)
            .low(0xBD, 0x20)
            .wait(500)
            .low(0xBD, 0x00)
            .wait(500);
        assert!(quiet.extract(OplType::Opl2).notes.is_empty());
    }

    #[test]
    fn a_dual_opl2_keeps_a_rhythm_section_per_chip() {
        let snare = [0x02, 0x00, 0xF8, 0xA6, 0x00];
        let mut song = Song::default();
        // Chip 1 stays melodic; chip 2 is in rhythm mode.
        song.load(Bank::Low, 7, PIANO_MOD, PIANO_CAR, 0x08)
            .load(Bank::High, 7, PIANO_MOD, snare, 0x00)
            .high(0xBD, 0x20)
            .key_on(Bank::Low, 7)
            .high(0xBD, 0x20 | 0x08)
            .wait(500);
        let set = song.extract(OplType::DualOpl2);
        assert_eq!(set.notes.len(), 2);
        assert_eq!(set.notes[0].kind, PatchKind::TwoOp);
        assert_eq!(set.notes[0].channel, ChannelId::new(Bank::Low, 7));
        assert_eq!(set.notes[1].kind, PatchKind::Drum(DrumKind::Snare));
        assert_eq!(set.notes[1].channel, ChannelId::new(Bank::High, 7));
        assert!(set.warnings.is_empty());
    }

    #[test]
    fn a_waveform_is_what_the_chips_mode_lets_it_be() {
        let mut carrier = PIANO_CAR;
        carrier[4] = 0x05;

        // A YMF262 outside OPL3 mode keeps two bits.
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, carrier, 0x08)
            .key_on(Bank::Low, 0)
            .wait(500);
        let set = song.extract(OplType::Opl3);
        assert_eq!(set.patches[0].patch.ops[1].ws, 0x01);
        assert!(set.patches[0].masked_waveform);
        assert_eq!(set.patches[0].waveform_max, 3, "the mode's, not the chip's");

        // In OPL3 mode it keeps all three.
        let mut song = Song::default();
        song.high(0x05, 0x01)
            .load(Bank::Low, 0, PIANO_MOD, carrier, 0x08)
            .key_on(Bank::Low, 0)
            .wait(500);
        let set = song.extract(OplType::Opl3);
        assert_eq!(set.patches[0].patch.ops[1].ws, 0x05);
        assert!(!set.patches[0].masked_waveform);
        assert_eq!(set.patches[0].waveform_max, 7);

        // A YM3812 with waveform select disabled plays a sine.
        carrier[4] = 0x02;
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, carrier, 0x08)
            .key_on(Bank::Low, 0)
            .wait(500);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.patches[0].patch.ops[1].ws, 0x00);
        assert!(set.patches[0].masked_waveform);
        assert_eq!(set.patches[0].waveform_max, 3);

        // Enabled, it plays what was asked.
        let mut song = Song::default();
        song.low(0x01, 0x20)
            .load(Bank::Low, 0, PIANO_MOD, carrier, 0x08)
            .key_on(Bank::Low, 0)
            .wait(500);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.patches[0].patch.ops[1].ws, 0x02);
        assert!(!set.patches[0].masked_waveform);
        assert_eq!(set.patches[0].waveform_max, 3, "a YM3812 has four");
    }

    /// A patch can be given only the waveforms *every* note of it could play:
    /// one note keyed outside OPL3 mode holds the whole instrument to four.
    #[test]
    fn a_patch_keyed_in_both_modes_has_the_waveforms_of_the_lesser() {
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(Bank::Low, 0)
            .wait(500)
            .key_off(Bank::Low, 0)
            .wait(100)
            .high(0x05, 0x01)
            .key_on(Bank::Low, 0)
            .wait(500)
            .key_off(Bank::Low, 0)
            .wait(100);
        // A second instrument, keyed only once the chip is in OPL3 mode.
        song.load(Bank::Low, 1, BASS_MOD, BASS_CAR, 0x06)
            .key_on(Bank::Low, 1)
            .wait(500);
        let set = song.extract(OplType::Opl3);
        assert_eq!(set.patches.len(), 2);
        assert_eq!(set.patches[0].note_count, 2);
        assert_eq!(set.patches[0].waveform_max, 3);
        assert_eq!(set.patches[1].waveform_max, 7);
    }

    #[test]
    fn a_register_never_written_counts_as_zero_and_is_flagged() {
        let mut song = Song::default();
        // No waveform writes at all: the song relies on power-on sine.
        for (reg, value) in [
            (0x20, 0x21),
            (0x40, 0x1A),
            (0x60, 0xF2),
            (0x80, 0x53),
            (0x23, 0x01),
            (0x43, 0x00),
            (0x63, 0xF3),
            (0x83, 0x74),
            (0xC0, 0x08),
        ] {
            song.low(reg, value);
        }
        song.key_on(Bank::Low, 0).wait(500);
        let set = song.extract(OplType::Opl2);
        assert!(set.patches[0].assumed_defaults);
        assert_eq!(set.patches[0].patch.ops[1].ws, 0);

        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(Bank::Low, 0)
            .wait(500);
        assert!(!song.extract(OplType::Opl2).patches[0].assumed_defaults);
    }

    /// DRO v1 carries the bank on its own instruction, and its delays in
    /// milliseconds.
    #[test]
    fn dro_v1_bank_switches_steer_the_writes_that_follow() {
        let write = |reg, value| {
            Some(Instruction::Register {
                reg,
                value,
                bank: None,
            })
        };
        let mut stream = vec![Some(Instruction::BankSwitch(Bank::High))];
        let [m, c] = ChannelId::new(Bank::High, 2).slots();
        for (group, base) in OPERATOR_REGISTERS.iter().enumerate() {
            stream.push(write(base + m, PIANO_MOD[group]));
            stream.push(write(base + c, PIANO_CAR[group]));
        }
        stream.extend([
            write(0xC2, 0x08),
            write(0xA2, 0x98),
            write(0xB2, 0x31),
            Some(Instruction::DelayMs {
                kind: DelayKind::Short,
                ms: 100,
            }),
            Some(Instruction::BankSwitch(Bank::Low)),
            write(0xB2, 0x31),
            Some(Instruction::DelayMs {
                kind: DelayKind::Short,
                ms: 100,
            }),
        ]);
        let set = extract(stream, OplType::DualOpl2, ExtractOptions::default());
        assert_eq!(set.notes.len(), 2);
        assert_eq!(set.notes[0].channel, ChannelId::new(Bank::High, 2));
        assert_eq!(set.notes[1].channel, ChannelId::new(Bank::Low, 2));
        assert_eq!(set.notes[1].start_samples, 4410);
        assert_eq!(
            set.notes[0].pitch,
            Pitch {
                fnum: 0x198,
                block: 4
            }
        );
        // The low chip's channel was never loaded: a different (silent) patch.
        assert_eq!(set.patches.len(), 2);
    }

    #[test]
    fn a_single_opl2_has_no_second_register_file() {
        let mut song = Song::default();
        song.load(Bank::High, 0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(Bank::High, 0)
            .wait(500);
        assert!(song.extract(OplType::Opl2).is_empty());
    }

    #[test]
    fn a_pitch_bend_is_one_note() {
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(Bank::Low, 0);
        for bend in 0..8 {
            // Key bit set on every write, as a bending driver leaves it.
            song.wait(100).low(0xA0, 0x98 + bend).low(0xB0, 0x31);
        }
        song.key_off(Bank::Low, 0).wait(50);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.notes.len(), 1);
        assert_eq!(set.notes[0].end_samples, Some(800));
        // The first write repeats the key-on pitch and the last arrives with
        // the key-off, so six of the eight are bends that were heard.
        let bends = &set.notes[0].pitch_events;
        assert_eq!(bends.len(), 6);
        assert_eq!(bends[0].offset_samples, 200);
        assert_eq!(
            bends[0].pitch,
            Pitch {
                fnum: 0x199,
                block: 4
            }
        );
        assert_eq!(bends[5].pitch.fnum, 0x19E);
        // Bending is not a change to the instrument.
        assert!(set.notes[0].automation.is_empty());
        assert!(set.patches[0].mutated_fields.is_empty());
    }

    /// A pitch is two registers. A change that needs both is one event, at the
    /// pitch the pair of writes left -- not a stop at the half-written one.
    #[test]
    fn a_pitch_change_across_both_registers_is_one_event() {
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(Bank::Low, 0)
            .wait(500)
            // Up an octave and to another frequency number, key still held.
            .low(0xA0, 0x41)
            .low(0xB0, 0x36)
            .wait(500);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.notes.len(), 1);
        let events = &set.notes[0].pitch_events;
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].pitch,
            Pitch {
                fnum: 0x241,
                block: 5
            }
        );
        assert_eq!(events[0].offset_samples, 500);
    }

    #[test]
    fn a_drum_has_no_pitch_events() {
        let snare = [0x02, 0x00, 0xF8, 0xA6, 0x00];
        let mut song = Song::default();
        song.load(Bank::Low, 7, PIANO_MOD, snare, 0x00)
            .low(0xBD, 0x28)
            .wait(200)
            .low(0xA7, 0x55)
            .wait(200);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.notes.len(), 1);
        assert!(set.notes[0].pitch_events.is_empty());
    }

    #[test]
    fn each_note_keeps_its_own_operator_levels() {
        let mut song = Song::default();
        for level in [0x00, 0x10] {
            song.load(
                Bank::Low,
                0,
                PIANO_MOD,
                carrier_level(PIANO_CAR, level),
                0x08,
            )
            .key_on(Bank::Low, 0)
            .wait(500)
            .key_off(Bank::Low, 0)
            .wait(50);
        }
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.patches.len(), 1);
        assert_eq!(set.notes[0].op_levels, [0x1A, 0x00, 0, 0]);
        assert_eq!(set.notes[1].op_levels, [0x1A, 0x10, 0, 0]);
    }

    fn gaps(counts: &[(u64, u32)]) -> HashMap<u64, u32> {
        counts.iter().copied().collect()
    }

    #[test]
    fn the_tick_is_the_shortest_wait_the_song_keeps_making() {
        // A VGM logged at 60 Hz: exact.
        assert_eq!(estimate_tick(&gaps(&[(735, 900)])), 735);
        // A DOSBox capture of a 70 Hz driver, timed in whole milliseconds: 14
        // and 15 ms alternate. The tick is their mean, not either.
        assert_eq!(estimate_tick(&gaps(&[(617, 500), (661, 500)])), 639);
        // A slow tune that mostly writes every other tick still has a tick.
        assert_eq!(estimate_tick(&gaps(&[(735, 100), (1470, 600)])), 735);
        // One stray short wait is not a tick...
        assert_eq!(estimate_tick(&gaps(&[(200, 3), (735, 900)])), 735);
        // ...nor is a capture's sub-tick jitter, however common.
        assert_eq!(estimate_tick(&gaps(&[(44, 5000), (735, 900)])), 735);
        // Nothing to judge by: a 60 Hz frame.
        assert_eq!(estimate_tick(&gaps(&[])), 735);
    }

    #[test]
    fn a_songs_tick_is_read_from_its_waits() {
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08);
        for _ in 0..20 {
            song.key_on(Bank::Low, 0)
                .wait(882)
                .key_off(Bank::Low, 0)
                .wait(882);
        }
        assert_eq!(song.extract(OplType::Opl2).tick_samples, 882);
    }

    #[test]
    fn writes_to_the_gaps_between_operator_slots_are_ignored() {
        let mut song = Song::default();
        song.load(Bank::Low, 0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(Bank::Low, 0)
            .wait(500)
            // 0x26 and 0x4E are not operator slots.
            .low(0x26, 0xFF)
            .low(0x4E, 0xFF)
            .wait(500);
        let set = song.extract(OplType::Opl2);
        assert_eq!(set.notes.len(), 1);
        assert!(set.notes[0].automation.is_empty());
    }

    #[test]
    fn notes_on_the_second_file_outside_opl3_mode_are_flagged() {
        let mut song = Song::default();
        song.load(Bank::High, 0, PIANO_MOD, PIANO_CAR, 0x30)
            .key_on(Bank::High, 0)
            .wait(500);
        let set = song.extract(OplType::Opl3);
        assert_eq!(set.notes.len(), 1);
        assert_eq!(
            set.warnings,
            [ExtractWarning::CompatModeHighBank { count: 1 }]
        );
    }

    #[test]
    fn the_real_fixture_extracts_a_handful_of_instruments() {
        let bytes = include_bytes!("../../../../tests/lsl3_score_up.vgm");
        let file = crate::vgm::file::read("lsl3_score_up.vgm", bytes).unwrap();
        let set = extract_vgm(&file, ExtractOptions::default()).expect("an OPL2 rip");
        assert!(!set.is_empty());
        // The whole point of separating volume from identity: a short jingle
        // has a few instruments, not one per note.
        assert!(
            set.patches.len() <= 12,
            "{} patches from {} notes",
            set.patches.len(),
            set.notes.len()
        );
        assert!(set.notes.len() > set.patches.len());
        let counted: usize = set.patches.iter().map(|entry| entry.note_count).sum();
        assert_eq!(counted, set.notes.len());
        for (id, entry) in set.patches.iter().enumerate() {
            assert_eq!(set.notes[entry.first_note].patch, id);
            assert_eq!(set.notes[entry.reference].patch, id);
        }
        assert!(
            set.notes
                .windows(2)
                .all(|pair| pair[0].index <= pair[1].index)
        );
    }
}
