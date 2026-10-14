//! Changing an instrument in place: re-emitting a song so that every note of a
//! patch plays an edited version of it.
//!
//! A song does not hold its instruments anywhere they could be swapped. It
//! holds the register writes that load them, interleaved with everything else,
//! and written by a driver that knew which registers it could leave alone. So
//! [`apply`] walks the stream once more, carrying **two shadows** -- the
//! register state the original reaches, and the state the rewritten stream
//! has reached -- and makes them differ in exactly the edited fields of exactly
//! the edited patches' notes. Two mechanisms, in this order of authority:
//!
//! 1. **Every write is rewritten where it is.** A write to an operator or
//!    feedback register belongs to the note sounding on that voice, or, between
//!    notes, to the next note to be keyed there. If that note's patch is
//!    edited, each field in the write is moved by the edit ([`transform`]);
//!    otherwise the write passes verbatim. Most drivers load a patch before
//!    every key-on, and for those this is the whole job: the output is the
//!    input with some data bytes changed. One kind of write is left alone
//!    whoever it would belong to: one made between notes and overwritten before
//!    the next begins. No note ever plays it -- a register dump at the top of a
//!    capture is made of them -- so it is not the instrument's to move.
//! 2. **Every key-on is checked.** Just before each note starts, the rewritten
//!    shadow is compared against what that note should find -- the original's
//!    state moved by the note's own edit, or unmoved if its patch is not
//!    edited -- and any register that disagrees is written. This is what makes
//!    the result right *whatever* the first mechanism attributed: a driver that
//!    loads the envelope once and switches instruments by level and waveform
//!    alone would otherwise leave an edited attack on every later instrument on
//!    that channel. It also covers registers the song never wrote at all.
//!
//! # What an edit means for a value that is not the patch's
//!
//! A field is a quantity or a choice ([`PatchField::is_numeric`]). A quantity
//! moves by the amount the patch moved, clamped to its range, so a fade or a
//! software envelope keeps its shape and a velocity keeps its distance from
//! the next. A choice is replaced only where it was the patch's own value; a
//! vibrato the song switches on mid-note is still switched on.
//!
//! # What this cannot promise
//!
//! The OPL cores pace their writes, so an *added* write is not perfectly free:
//! it lands a write-period earlier than its neighbour would have. Nothing is
//! added unless a register genuinely needs correcting, and an edit that changes
//! nothing returns the song byte for byte.
//!
//! A loop is a second way into the stream, with whatever state the end of the
//! song left. Where the rewrite made the end of the song and the loop point
//! disagree on a register the original had agreeing, the difference is written
//! at the loop point -- a no-op on the way in, a correction on the way round.
//!
//! # Waveform select
//!
//! A YM3812 plays a sine on every operator, whatever its waveform registers
//! hold, until waveform select is switched on -- and some songs never switch
//! it on, and leave anything in those registers. An edit that asks for another
//! waveform has to switch it on, and from then on this chip hears what the
//! original did not. The rule that follows from it is one rule: *an operator
//! plays the waveform the original played there, moved by the edit of the
//! note it belongs to*. The registers are cleared before the switch; a
//! waveform write is re-emitted as what this chip will make of it, whether a
//! note owns it or not; and at a loop point the registers go back to what
//! they were the first time through, because the clears before the switch
//! are bytes worked out then.
//!
//! One case is left: a song that switches waveform select on *itself*, later
//! than the rewrite had to. The original then starts playing what its
//! registers had held all along, on notes already sounding; the rewrite's
//! were cleared. Every note keyed after that is checked like any other, so
//! the difference lasts to the end of the notes held across the song's own
//! switch, and no longer.

use std::collections::{HashMap, HashSet};

use super::extract::{NoteInstance, PatchId, PatchSet, extract_vgm};
use super::macros::{self, MacroStep};
use super::patch::{OpField, OplPatch, PatchField};
use super::slots::{
    CHANNEL_COUNT, ChannelId, FEEDBACK_CONNECTION, OPERATOR_REGISTERS, OPL3_ENABLE,
    WAVEFORM_SELECT_ENABLE, slot_owner,
};
use crate::error::{Error, Result};
use crate::song::{Bank, Instruction, OplType};
use crate::vgm::data::{push_opl_write, push_reencoded};
use crate::vgm::projection::OplProjection;
use crate::vgm::stream::END_OF_DATA;
use crate::vgm::{VgmFile, VgmStream};

/// The mask of a `0xC0` byte's feedback bits.
const FEEDBACK_MASK: u8 = 0x0E;
/// The mask of a `0xC0` byte's connection bit.
const CONNECTION_MASK: u8 = 0x01;
/// The YM3812's waveform-select enable register.
const WAVEFORM_ENABLE_REGISTER: u8 = 0x01;
/// How far past a key-on to look for the end of its burst. Real bursts are a
/// few dozen writes; the bound only stops a stream with no waits at all from
/// costing a scan per note.
const BURST_SCAN_LIMIT: usize = 512;

/// What a rewrite did, for the status line and the caller's own judgement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RewriteReport {
    /// Notes that play an edited patch, or carry an edited macro.
    pub notes: usize,
    /// Writes whose value was changed where they stood.
    pub rewritten: usize,
    /// Writes added: corrections before a key-on, and at the loop point.
    pub injected: usize,
    /// Values an edit pushed past the end of a field's range, and stopped
    /// there -- a fade that ran into silence, say.
    pub clamped: usize,
    /// Whether an edit asked for a waveform the chip, in the mode the song
    /// leaves it in, does not have. It was written masked to what there is.
    pub waveform_unavailable: bool,
}

/// One edit to apply: the patch as extracted, and what it should become.
type Edit = (OplPatch, OplPatch);

/// Where a field's new value is when its old one was `value`, under an edit
/// that took the patch's own value from `from` to `to`.
///
/// Returns the new value and whether it had to be clamped.
#[must_use]
pub fn transform(field: PatchField, value: u8, from: u8, to: u8) -> (u8, bool) {
    if field.is_numeric() {
        let moved = i16::from(value) + i16::from(to) - i16::from(from);
        let bounded = moved.clamp(0, i16::from(field.max()));
        (bounded as u8, bounded != moved)
    } else if value == from {
        (to, false)
    } else {
        (value, false)
    }
}

/// Rewrites `file` so that each patch named in `edits` plays as its replacement.
///
/// `set` must be what [`extract_vgm`] reads from this very file: the rewrite
/// places its work by the note positions in it, so a stale set is refused. An
/// edit that changes nothing is dropped, and a rewrite with none left returns
/// the file byte for byte.
///
/// # Errors
/// If the file is not an OPL song, `set` was not read from it, an edit names a
/// patch the set does not have, or a replacement is a different kind of voice
/// from the patch it replaces.
pub fn apply(
    file: &VgmFile,
    set: &PatchSet,
    edits: &[(PatchId, OplPatch)],
) -> Result<(VgmFile, RewriteReport)> {
    apply_with_macros(file, set, edits, &[])
}

/// One change to a patch's macro ([`macros::analyse`]): the step at index
/// `step` of `patch`'s macro takes `value` instead -- a distance from the
/// note's own level for a level step, a value for anything else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacroEdit {
    pub patch: PatchId,
    pub step: usize,
    pub value: i16,
}

/// [`apply`], and the macros edited too.
///
/// A macro step is edited where it is made: on every note that carries the
/// macro, the write that made the step has that one field replaced. The patch's
/// own edit, if it has one, is then applied to the result, so "level four
/// quieter" and "the third step two deeper" add up. The step's timing and the
/// number of steps are not editable; nor is anything a note does that is not
/// the macro.
///
/// # Errors
/// As [`apply`], or if a macro edit names a patch with no macro or a step the
/// macro does not have.
pub fn apply_with_macros(
    file: &VgmFile,
    set: &PatchSet,
    edits: &[(PatchId, OplPatch)],
    macro_edits: &[MacroEdit],
) -> Result<(VgmFile, RewriteReport)> {
    let (Some(opl), Some(stream)) = (file.opl(), file.stream()) else {
        return Err(Error::file(
            "Instruments can only be edited in an OPL2 or OPL3 song.".to_owned(),
        ));
    };
    if extract_vgm(file, set.options).as_ref() != Some(set) {
        return Err(Error::file(
            "The song changed since its instruments were read; read them again.".to_owned(),
        ));
    }
    let mut by_patch: Vec<Option<Edit>> = vec![None; set.patches.len()];
    for &(id, replacement) in edits {
        let Some(entry) = set.patches.get(id) else {
            return Err(Error::file(format!("There is no instrument {}.", id + 1)));
        };
        if replacement.kind != entry.patch.kind {
            return Err(Error::file(format!(
                "{} is a {} voice and cannot become a {} one.",
                entry.name,
                entry.patch.kind.name(),
                replacement.kind.name()
            )));
        }
        let replacement = replacement.canonical();
        by_patch[id] = (replacement != entry.patch).then_some((entry.patch, replacement));
    }
    // Each edited macro step, as the value to write at the row that makes it.
    let mut step_values: HashMap<(usize, PatchField), u8> = HashMap::new();
    let mut step_clamps = 0;
    // The notes a macro edit reaches whose patch is not itself edited: they
    // are notes the rewrite changes all the same.
    let mut macro_notes: HashSet<usize> = HashSet::new();
    if !macro_edits.is_empty() {
        let motion = macros::analyse(set);
        for edit in macro_edits {
            let step = motion
                .patches
                .get(edit.patch)
                .and_then(|moves| moves.patch_macro.as_ref())
                .and_then(|found| found.steps.get(edit.step))
                .ok_or_else(|| {
                    Error::file(format!(
                        "Instrument {} has no macro step {}.",
                        edit.patch + 1,
                        edit.step + 1
                    ))
                })?;
            if step.value == edit.value {
                continue;
            }
            let edited = MacroStep {
                value: edit.value,
                ..*step
            };
            for at in macros::carriers_of(set, &motion, edit.patch) {
                let note = &set.notes[at];
                // Where a note wrote the field twice in one tick, the last
                // write is the one that stood.
                let made_by = note.automation.iter().rev().find(|event| {
                    event.field == step.field
                        && macros::tick_of(u64::from(event.offset_samples), motion.tick_samples)
                            == step.tick
                });
                let Some(event) = made_by else { continue };
                let value = edited.value_for(note.op_levels);
                // A level step is placed from the note's own level, and a quiet
                // note may not have the room the edit asks for.
                let base = match step.field {
                    PatchField::Op { op, .. } if edited.is_relative() => {
                        i16::from(note.op_levels[usize::from(op)])
                    }
                    _ => 0,
                };
                step_clamps += usize::from(base + edit.value != i16::from(value));
                step_values.insert((event.index, step.field), value);
                if by_patch[note.patch].is_none() {
                    macro_notes.insert(at);
                }
            }
        }
    }
    // Nothing to do is done by doing nothing: the file comes back as it was,
    // header and all, rather than through a rebuild that would repatch a header
    // field the stream disagrees with.
    if by_patch.iter().all(Option::is_none) && step_values.is_empty() {
        return Ok((file.clone(), RewriteReport::default()));
    }

    let mut rewriter = Rewriter::new(&opl, stream, set, by_patch, step_values);
    rewriter.report.clamped += step_clamps;
    rewriter.report.notes += macro_notes.len();
    let orig_loop = file.loop_index();
    let orig_loop_end = file.loop_end_index();
    let mut loop_at = None;
    let mut loop_end_at = None;
    let mut at_loop: Option<(Shadow, Shadow)> = None;
    let mut next_note = 0;
    for index in 0..stream.len() {
        if orig_loop == Some(index) {
            loop_at = Some(rewriter.out.len());
            at_loop = Some((rewriter.original.clone(), rewriter.rewritten.clone()));
            rewriter.mark_loop_point();
        }
        if orig_loop_end == Some(index) {
            loop_end_at = Some(rewriter.out.len());
        }
        while set.notes.get(next_note).is_some_and(|n| n.index == index) {
            rewriter.correct_before(next_note);
            next_note += 1;
        }
        let raw = stream.raw_command(index).unwrap_or(&[]);
        match opl.instruction(index) {
            Some(Instruction::Register {
                reg,
                value,
                bank: Some(bank),
            }) => rewriter.write(index, raw, bank, reg, value),
            _ => rewriter.out.extend_from_slice(raw),
        }
    }

    // The loop seam: see the module note.
    if let (Some(at), Some((original, rewritten))) = (loop_at, &at_loop) {
        let seam = rewriter.loop_seam(original, rewritten);
        if !seam.is_empty() {
            rewriter.report.injected += seam.len() / 3;
            if let Some(end) = loop_end_at.as_mut()
                && *end >= at
            {
                *end += seam.len();
            }
            rewriter.out.splice(at..at, seam);
        }
    }

    let mut out = rewriter.out;
    let tail = out.len();
    // The end marker and whatever the file keeps after it (padding, usually)
    // ride through as they are: an edit has no business with them, and editing
    // back should return the stream to the byte.
    match &stream.raw()[stream.commands().len()..] {
        after @ [END_OF_DATA, ..] => out.extend_from_slice(after),
        _ => out.push(END_OF_DATA),
    }
    // A loop point or short end at the very end of the stream has no row of its
    // own to be found at; it lands on the new tail.
    if orig_loop.is_some() && loop_at.is_none() {
        loop_at = Some(tail);
    }
    if orig_loop_end.is_some() && loop_end_at.is_none() {
        loop_end_at = Some(tail);
    }
    Ok((
        file.with_filtered_body(out, loop_at, loop_end_at),
        rewriter.report,
    ))
}

/// One note's hold on a register: from the row that starts it up to (not
/// including) the row that ends it.
#[derive(Debug, Clone, Copy)]
struct Interval {
    start: usize,
    end: usize,
    note: usize,
    /// Which of the note's operators the slot is, or which of its feedback
    /// bytes the channel's `0xC0` is.
    position: u8,
}

/// The note a write at `index` belongs to: the one holding the register then,
/// or failing that the next to take it.
fn owner(intervals: &[Interval], index: usize) -> Option<Interval> {
    let after = intervals.partition_point(|interval| interval.start <= index);
    if let Some(holding) = after.checked_sub(1).map(|at| intervals[at])
        && index < holding.end
    {
        return Some(holding);
    }
    intervals.get(after).copied()
}

/// A register file pair as one stream leaves it.
#[derive(Clone)]
struct Shadow {
    regs: [[u8; 256]; 2],
    opl3: bool,
    /// Per register file: whether a YM3812's waveform select has been on at
    /// any time since [`Self::watch`]. While it has not, nothing the chip's
    /// waveform registers held was played.
    listened: [bool; 2],
}

impl Shadow {
    fn new(opl_type: OplType) -> Self {
        Self {
            regs: [[0; 256]; 2],
            opl3: opl_type == OplType::Opl3,
            listened: [false; 2],
        }
    }

    /// Starts [`Self::listened`] afresh, from the state the chip is in now.
    fn watch(&mut self) {
        self.listened = [Bank::Low, Bank::High].map(|bank| self.waveform_enabled(bank));
    }

    fn raw(&self, bank: Bank, reg: u8) -> u8 {
        self.regs[usize::from(bank.index())][usize::from(reg)]
    }

    fn new_mode(&self) -> bool {
        self.opl3 && self.raw(Bank::High, OPL3_ENABLE) & 1 != 0
    }

    fn waveform_enabled(&self, bank: Bank) -> bool {
        self.raw(bank, WAVEFORM_ENABLE_REGISTER) & WAVEFORM_SELECT_ENABLE != 0
    }

    /// The largest waveform number the chip holds in its present mode.
    fn waveform_limit(&self) -> u8 {
        if self.new_mode() { 7 } else { 3 }
    }

    fn store(&mut self, bank: Bank, reg: u8, value: u8) {
        let mut value = value;
        // A YMF262 masks a waveform as it is written, by the mode in force
        // then; the extractor reads it the same way.
        if self.opl3 && (0xE0..=0xF5).contains(&reg) {
            value &= self.waveform_limit();
        }
        self.regs[usize::from(bank.index())][usize::from(reg)] = value;
        self.listened[usize::from(bank.index())] |= self.waveform_enabled(bank);
    }

    /// One operator field as the chip plays it.
    fn op_field(&self, bank: Bank, slot: u8, field: OpField) -> u8 {
        let byte = self.raw(bank, OPERATOR_REGISTERS[field.group()] + slot);
        if field == OpField::Waveform && !self.opl3 {
            // A YM3812 plays a sine until waveform select is enabled, whatever
            // the register holds.
            return if self.waveform_enabled(bank) {
                byte & 0x03
            } else {
                0
            };
        }
        (byte & field.mask()) >> field.mask().trailing_zeros()
    }
}

/// `byte` with the bits under `mask` set to `value`.
const fn with_field(byte: u8, mask: u8, value: u8) -> u8 {
    (byte & !mask) | ((value << mask.trailing_zeros()) & mask)
}

struct Rewriter<'a> {
    opl: &'a OplProjection<'a>,
    stream: &'a VgmStream,
    set: &'a PatchSet,
    opl_type: OplType,
    edits: Vec<Option<Edit>>,
    /// Which notes hold each operator slot, by `bank * 0x20 + slot`.
    slot_notes: Vec<Vec<Interval>>,
    /// Which notes read each channel's `0xC0`, by [`ChannelId::flat`].
    feedback_notes: Vec<Vec<Interval>>,
    /// Per row: the row of the next write to the same register, or `usize::MAX`.
    /// How a write made between notes is known to be dead -- written again
    /// before the note it would have belonged to.
    next_write: Vec<usize>,
    /// Edited macro steps: the value a field takes at the row that makes the
    /// step, in place of the one the stream has there.
    step_values: HashMap<(usize, PatchField), u8>,
    /// The state the original stream has reached.
    original: Shadow,
    /// The state the stream being written has reached.
    rewritten: Shadow,
    out: Vec<u8>,
    report: RewriteReport,
}

impl<'a> Rewriter<'a> {
    fn new(
        opl: &'a OplProjection<'a>,
        stream: &'a VgmStream,
        set: &'a PatchSet,
        edits: Vec<Option<Edit>>,
        step_values: HashMap<(usize, PatchField), u8>,
    ) -> Self {
        let mut slot_notes = vec![Vec::new(); 2 * 0x20];
        let mut feedback_notes = vec![Vec::new(); CHANNEL_COUNT];
        let mut notes = 0;
        for (at, note) in set.notes.iter().enumerate() {
            notes += usize::from(edits[note.patch].is_some());
            let interval = |position: usize| Interval {
                start: note.index,
                end: note.end_index.unwrap_or(usize::MAX),
                note: at,
                position: position as u8,
            };
            let bank = usize::from(note.channel.bank.index());
            let (slots, count) = note.kind.slots(note.channel.index);
            for (op, &slot) in slots[..count].iter().enumerate() {
                slot_notes[bank * 0x20 + usize::from(slot)].push(interval(op));
            }
            for (which, channel) in note
                .kind
                .feedback_channels(note.channel.index)
                .iter()
                .enumerate()
            {
                if let Some(channel) = channel {
                    let flat = ChannelId::new(note.channel.bank, *channel).flat();
                    feedback_notes[flat].push(interval(which));
                }
            }
        }
        let mut next_write = vec![usize::MAX; stream.len()];
        let mut later = [[usize::MAX; 256]; 2];
        for index in (0..stream.len()).rev() {
            if let Some(Instruction::Register {
                reg,
                bank: Some(bank),
                ..
            }) = opl.instruction(index)
            {
                let seen = &mut later[usize::from(bank.index())][usize::from(reg)];
                next_write[index] = core::mem::replace(seen, index);
            }
        }
        let opl_type = opl.opl_type();
        Self {
            opl,
            stream,
            set,
            opl_type,
            edits,
            slot_notes,
            feedback_notes,
            next_write,
            step_values,
            original: Shadow::new(opl_type),
            rewritten: Shadow::new(opl_type),
            out: Vec::with_capacity(stream.raw().len()),
            report: RewriteReport {
                notes,
                ..RewriteReport::default()
            },
        }
    }

    /// A field's value under `note`'s edit, given what the original has there.
    /// Unmoved when the note's patch is not edited.
    ///
    /// `in_stream` says the value is one the song itself writes, so a clamp is
    /// worth counting; the key-on check asks about the same values again and
    /// must not count them twice.
    fn target(
        &mut self,
        note: &NoteInstance,
        field: PatchField,
        original: u8,
        in_stream: bool,
    ) -> u8 {
        let Some((from, to)) = &self.edits[note.patch] else {
            return original;
        };
        let (value, clamped) = transform(field, original, from.get(field), to.get(field));
        self.report.clamped += usize::from(clamped && in_stream);
        let is_waveform = matches!(
            field,
            PatchField::Op {
                field: OpField::Waveform,
                ..
            }
        );
        if is_waveform && value > self.rewritten.waveform_limit() {
            self.report.waveform_unavailable = true;
            return value & self.rewritten.waveform_limit();
        }
        value
    }

    /// Re-emits one register write, moved by the edit of the note it belongs to.
    fn write(&mut self, index: usize, raw: &[u8], bank: Bank, reg: u8, value: u8) {
        self.original.store(bank, reg, value);
        let mut new = value;
        match reg {
            0x20..=0x35 | 0x40..=0x55 | 0x60..=0x75 | 0x80..=0x95 | 0xE0..=0xF5 => {
                let slot = reg & 0x1F;
                let intervals =
                    &self.slot_notes[usize::from(bank.index()) * 0x20 + usize::from(slot)];
                if slot_owner(slot).is_some()
                    && let Some(held) = owner(intervals, index)
                    && self.next_write[index] >= held.start
                {
                    let note = &self.set.notes[held.note];
                    let group = OPERATOR_REGISTERS
                        .iter()
                        .position(|&base| base == reg & 0xE0)
                        .expect("the match arm admits only the five operator groups");
                    for field in OpField::ALL {
                        if field.group() != group {
                            continue;
                        }
                        let original = self.original.op_field(bank, slot, field);
                        let patch_field = PatchField::Op {
                            op: held.position,
                            field,
                        };
                        // An edited macro step replaces what the song wrote
                        // here; the patch's own edit then applies to that.
                        let written = self
                            .step_values
                            .get(&(index, patch_field))
                            .copied()
                            .unwrap_or(original);
                        let target = self.target(note, patch_field, written, true);
                        if field == OpField::Waveform && !self.rewritten.opl3 {
                            // A YM3812's waveform register means what it holds
                            // only with waveform select on -- which the chip
                            // being written may have and the original not, or
                            // may need and not have. So the question is not
                            // whether the value changed but what this chip
                            // will make of the byte about to be written.
                            if target != 0 && !self.rewritten.waveform_enabled(bank) {
                                self.enable_waveforms(bank);
                            }
                            let plays = if self.rewritten.waveform_enabled(bank) {
                                new & 0x03
                            } else {
                                0
                            };
                            if plays != target {
                                new = with_field(new, field.mask(), target);
                            }
                        } else if target != original {
                            new = with_field(new, field.mask(), target);
                        }
                    }
                } else if reg >= 0xE0 && slot_owner(slot).is_some() && !self.rewritten.opl3 {
                    // No note's: written after the operator's last, or between
                    // two and overwritten before the second. An edit leaves
                    // such a write alone -- but a YM3812 the rewrite has
                    // switched waveform select on for would not. The original
                    // chip, not listening, goes on playing a sine on whatever
                    // is still ringing there; this one would play the byte.
                    let plays = self.original.op_field(bank, slot, OpField::Waveform);
                    let would = if self.rewritten.waveform_enabled(bank) {
                        new & 0x03
                    } else {
                        0
                    };
                    if would != plays {
                        new = with_field(new, OpField::Waveform.mask(), plays);
                    }
                }
            }
            0xC0..=0xC8 => {
                let channel = ChannelId::new(bank, reg - FEEDBACK_CONNECTION);
                if let Some(held) = owner(&self.feedback_notes[channel.flat()], index)
                    && self.next_write[index] >= held.start
                {
                    let note = &self.set.notes[held.note];
                    for (field, mask) in feedback_fields(held.position) {
                        let original = (value & mask) >> mask.trailing_zeros();
                        let written = self
                            .step_values
                            .get(&(index, field))
                            .copied()
                            .unwrap_or(original);
                        let target = self.target(note, field, written, true);
                        if target != original {
                            new = with_field(new, mask, target);
                        }
                    }
                }
            }
            _ => {}
        }
        if new == value {
            self.out.extend_from_slice(raw);
        } else {
            push_reencoded(&mut self.out, raw, u16::from(new));
            self.report.rewritten += 1;
        }
        self.rewritten.store(bank, reg, new);
    }

    /// Adds a write the original does not have.
    fn inject(&mut self, bank: Bank, reg: u8, value: u8) {
        if push_opl_write(&mut self.out, self.opl_type, bank, reg, value) {
            self.rewritten.store(bank, reg, value);
            self.report.injected += 1;
        }
    }

    /// Switches waveform select on, on a YM3812 that is about to be asked for
    /// something other than a sine.
    ///
    /// Until it is on the chip plays sines whatever its waveform registers
    /// hold, and a song that never switched it on may have left anything in
    /// them. So they are cleared first -- every one that holds a waveform, on
    /// every operator of the chip -- and only then is the enable written.
    /// Nothing changes its sound at the switch; each register takes a waveform
    /// again when a note that wants one writes it, or is checked at its key-on.
    fn enable_waveforms(&mut self, bank: Bank) {
        for slot in (0..0x16u8).filter(|&slot| slot_owner(slot).is_some()) {
            let reg = OPERATOR_REGISTERS[OpField::Waveform.group()] + slot;
            let held = self.rewritten.raw(bank, reg);
            if held & 0x03 != 0 {
                self.inject(bank, reg, with_field(held, OpField::Waveform.mask(), 0));
            }
        }
        let enable = self.rewritten.raw(bank, WAVEFORM_ENABLE_REGISTER) | WAVEFORM_SELECT_ENABLE;
        self.inject(bank, WAVEFORM_ENABLE_REGISTER, enable);
    }

    /// The registers of `note`'s bank that its own key-on burst writes. Those
    /// need no correcting before the key-on: they are about to be written, and
    /// rewritten where they stand.
    fn burst_registers(&self, note: &NoteInstance) -> HashSet<u8> {
        let end = note
            .end_index
            .unwrap_or(usize::MAX)
            .min(note.index.saturating_add(BURST_SCAN_LIMIT))
            .min(self.stream.len());
        let mut registers = HashSet::new();
        for index in note.index..end {
            if self.stream.wait_samples(index) > 0 {
                break;
            }
            if let Some(Instruction::Register {
                reg,
                bank: Some(bank),
                ..
            }) = self.opl.instruction(index)
                && bank == note.channel.bank
            {
                registers.insert(reg);
            }
        }
        registers
    }

    /// Makes the rewritten stream's registers what the note about to start
    /// should find, writing whichever disagree.
    fn correct_before(&mut self, at: usize) {
        let note = &self.set.notes[at];
        let bank = note.channel.bank;
        let burst = self.burst_registers(note);
        let (slots, count) = note.kind.slots(note.channel.index);

        // What each field should be. Worked out before anything is written,
        // because enabling waveform select changes what the registers mean.
        let mut wanted: Vec<(u8, OpField, u8)> = Vec::new();
        for (op, &slot) in slots[..count].iter().enumerate() {
            for field in OpField::ALL {
                if burst.contains(&(OPERATOR_REGISTERS[field.group()] + slot)) {
                    continue;
                }
                let original = self.original.op_field(bank, slot, field);
                let target = self.target(
                    note,
                    PatchField::Op {
                        op: op as u8,
                        field,
                    },
                    original,
                    false,
                );
                wanted.push((slot, field, target));
            }
        }
        // A YM3812 that is to play anything but a sine needs waveform select on.
        let needs_waveforms = wanted
            .iter()
            .any(|&(_, field, target)| field == OpField::Waveform && target != 0);
        if needs_waveforms && !self.rewritten.opl3 && !self.rewritten.waveform_enabled(bank) {
            self.enable_waveforms(bank);
        }

        // One write per register that has a field out of place.
        let mut registers: Vec<(u8, u8)> = Vec::new();
        for (slot, field, target) in wanted {
            if self.rewritten.op_field(bank, slot, field) == target {
                continue;
            }
            let reg = OPERATOR_REGISTERS[field.group()] + slot;
            let position = match registers.iter().position(|&(r, _)| r == reg) {
                Some(position) => position,
                None => {
                    registers.push((reg, self.rewritten.raw(bank, reg)));
                    registers.len() - 1
                }
            };
            registers[position].1 = with_field(registers[position].1, field.mask(), target);
        }
        for (which, channel) in note
            .kind
            .feedback_channels(note.channel.index)
            .iter()
            .enumerate()
        {
            let Some(channel) = channel else { continue };
            let reg = FEEDBACK_CONNECTION + channel;
            if burst.contains(&reg) {
                continue;
            }
            let was = self.rewritten.raw(bank, reg);
            let mut byte = was;
            for (field, mask) in feedback_fields(which as u8) {
                let original = (self.original.raw(bank, reg) & mask) >> mask.trailing_zeros();
                let target = self.target(note, field, original, false);
                byte = with_field(byte, mask, target);
            }
            if byte != was {
                registers.push((reg, byte));
            }
        }
        for (reg, value) in registers {
            self.inject(bank, reg, value);
        }
    }

    /// Notes the loop point: both shadows start watching for waveform select
    /// from here ([`Shadow::listened`]).
    fn mark_loop_point(&mut self) {
        self.original.watch();
        self.rewritten.watch();
    }

    /// The writes that put back, at the loop point, every instrument register
    /// the rewrite left different at the end of the song where the original
    /// had it the same. As raw command bytes.
    ///
    /// "The same" is a question about what the original *played*. For most
    /// registers that is what they held. Not for a YM3812's waveforms while
    /// waveform select is off: a driver may leave anything there, and the chip
    /// plays a sine regardless. So where the original was deaf to them from
    /// the loop point to the end, it played the same whatever they held at
    /// either. If the rewrite has had this chip listening in that time, its
    /// waveform registers go back to what they were the first time through.
    /// Left as the end of the song has them, the second pass would start from
    /// registers that the corrections written on the first were not worked
    /// out for. (If this chip was deaf throughout as well, the registers are
    /// nothing to either, and nothing is written.)
    fn loop_seam(&self, original_at_loop: &Shadow, rewritten_at_loop: &Shadow) -> Vec<u8> {
        let mut seam = Vec::new();
        for bank in [Bank::Low, Bank::High] {
            let differs =
                |reg: u8| self.rewritten.raw(bank, reg) != rewritten_at_loop.raw(bank, reg);
            let consistent =
                |reg: u8| self.original.raw(bank, reg) == original_at_loop.raw(bank, reg);
            // A YM3812's waveform select, put back like any other register.
            let enable = WAVEFORM_ENABLE_REGISTER;
            let restored =
                (!self.rewritten.opl3 && consistent(enable) && differs(enable)).then(|| {
                    let mut write = Vec::new();
                    let wanted = rewritten_at_loop.raw(bank, enable);
                    push_opl_write(&mut write, self.opl_type, bank, enable, wanted);
                    write
                });
            // Whether this chip listens for waveforms at the loop point as it
            // did the first time: so, unless the original leaves waveform
            // select changed at the end and the rewrite with it.
            let listening = rewritten_at_loop.waveform_enabled(bank);
            let listens_as_before =
                restored.is_some() || self.rewritten.waveform_enabled(bank) == listening;
            let file = usize::from(bank.index());
            let unheard = !self.rewritten.opl3
                && !self.original.listened[file]
                && self.rewritten.listened[file]
                && listens_as_before;
            // Switched off ahead of the waveforms it stops the chip hearing,
            // and on behind the ones it starts it hearing: either way they
            // are put back while nothing is listening.
            if !listening {
                seam.extend(restored.iter().flatten());
            }
            let waveforms = OPERATOR_REGISTERS[OpField::Waveform.group()];
            let mut registers: Vec<u8> = Vec::new();
            for base in OPERATOR_REGISTERS {
                registers.extend(
                    (0..0x16)
                        .filter(|&s| slot_owner(s).is_some())
                        .map(|s| base + s),
                );
            }
            registers.extend((0..9).map(|channel| FEEDBACK_CONNECTION + channel));
            for reg in registers {
                let same = consistent(reg) || (unheard && reg & 0xE0 == waveforms);
                if same && differs(reg) {
                    let wanted = rewritten_at_loop.raw(bank, reg);
                    push_opl_write(&mut seam, self.opl_type, bank, reg, wanted);
                }
            }
            if listening {
                seam.extend(restored.iter().flatten());
            }
        }
        seam
    }
}

/// The fields a channel's `0xC0` holds for a voice, by which of the voice's
/// feedback bytes it is: the second channel of a four-operator pair contributes
/// its connection bit alone.
fn feedback_fields(which: u8) -> Vec<(PatchField, u8)> {
    if which == 0 {
        vec![
            (PatchField::Feedback, FEEDBACK_MASK),
            (PatchField::Connection(0), CONNECTION_MASK),
        ]
    } else {
        vec![(PatchField::Connection(1), CONNECTION_MASK)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opl_patch::patch::PatchKind;
    use crate::opl_patch::slots::DrumKind;
    use crate::opl_patch::test_song::{
        BASS_CAR, BASS_MOD, PIANO_CAR, PIANO_MOD, Song, TICK, bytes, enveloped_note, extract, op,
    };

    /// `patch` with one field set.
    fn edited(patch: OplPatch, field: PatchField, value: u8) -> OplPatch {
        let mut patch = patch;
        patch.set(field, value);
        patch
    }

    /// What must survive any rewrite: the same notes, at the same times, on the
    /// same channels, at the same pitches.
    fn note_shape(set: &PatchSet) -> Vec<(u64, Option<u64>, ChannelId, PatchKind, u16, u8)> {
        set.notes
            .iter()
            .map(|note| {
                (
                    note.start_samples,
                    note.end_samples,
                    note.channel,
                    note.kind,
                    note.pitch.fnum,
                    note.pitch.block,
                )
            })
            .collect()
    }

    fn real_fixture() -> VgmFile {
        let bytes = include_bytes!("../../../../tests/lsl3_score_up.vgm");
        crate::vgm::file::read("lsl3_score_up.vgm", bytes).unwrap()
    }

    /// The writes `file` makes to a YM3812's registers, in order.
    fn low_writes(file: &VgmFile) -> Vec<(u8, u8)> {
        let opl = file.opl().unwrap();
        (0..opl.len())
            .filter_map(|index| match opl.instruction(index) {
                Some(Instruction::Register {
                    reg,
                    value,
                    bank: Some(Bank::Low),
                }) => Some((reg, value)),
                _ => None,
            })
            .collect()
    }

    /// The waveform each operator of a YM3812 is heard with across each of the
    /// song's waits, in order: what its register holds while waveform select is
    /// on, and a sine while it is not.
    ///
    /// A model of the chip kept apart from the rewrite's own, to check it by --
    /// and one that sees what reading the instruments back cannot: an operator
    /// between its notes, and a note already sounding when the chip changes
    /// under it. A rewrite adds writes but never a wait, so the waits of a song
    /// and of its rewrite line up one for one.
    fn heard_waveforms(file: &VgmFile) -> Vec<[u8; 0x16]> {
        let opl = file.opl().unwrap();
        let stream = file.stream().unwrap();
        let mut regs = [0u8; 256];
        let mut heard = Vec::new();
        for index in 0..stream.len() {
            if let Some(Instruction::Register {
                reg,
                value,
                bank: Some(Bank::Low),
            }) = opl.instruction(index)
            {
                regs[usize::from(reg)] = value;
            }
            if stream.wait_samples(index) > 0 {
                let listening = regs[0x01] & WAVEFORM_SELECT_ENABLE != 0;
                heard.push(core::array::from_fn(|slot| {
                    if listening {
                        regs[0xE0 + slot] & 0x03
                    } else {
                        0
                    }
                }));
            }
        }
        heard
    }

    /// Asserts that `rewritten` is heard with the waveforms `original` is, at
    /// every wait, on every operator but `edited` -- the slots of the
    /// instrument whose waveform the edit changed.
    fn assert_other_waveforms_unchanged(original: &VgmFile, rewritten: &VgmFile, edited: &[usize]) {
        let (was, now) = (heard_waveforms(original), heard_waveforms(rewritten));
        assert_eq!(was.len(), now.len(), "a rewrite adds no wait");
        for (wait, (was, now)) in was.iter().zip(&now).enumerate() {
            for slot in (0..0x16).filter(|slot| !edited.contains(slot)) {
                assert_eq!(
                    now[slot], was[slot],
                    "operator slot {slot:#04X} across wait {wait}"
                );
            }
        }
    }

    #[test]
    fn a_quantity_moves_by_what_the_patch_moved_and_a_choice_is_swapped() {
        let level = op(1, OpField::Level);
        // The patch went from 4 to 10: a fade at 7 is now at 13.
        assert_eq!(transform(level, 7, 4, 10), (13, false));
        assert_eq!(transform(level, 4, 4, 10), (10, false));
        // ...and runs into the end of the range rather than wrapping.
        assert_eq!(transform(level, 60, 4, 10), (63, true));
        assert_eq!(transform(level, 2, 10, 4), (0, true));

        let waveform = op(0, OpField::Waveform);
        // The patch's own waveform is replaced; one the song set itself is kept.
        assert_eq!(transform(waveform, 1, 1, 3), (3, false));
        assert_eq!(transform(waveform, 2, 1, 3), (2, false));
    }

    #[test]
    fn applying_nothing_returns_the_song_byte_for_byte() {
        let file = real_fixture();
        let set = extract(&file);
        let (unchanged, report) = apply(&file, &set, &[]).unwrap();
        assert_eq!(bytes(&unchanged), bytes(&file));
        assert_eq!(report, RewriteReport::default());

        // So does an edit that changes nothing.
        let same: Vec<(PatchId, OplPatch)> = set
            .patches
            .iter()
            .enumerate()
            .map(|(id, entry)| (id, entry.patch))
            .collect();
        let (unchanged, report) = apply(&file, &set, &same).unwrap();
        assert_eq!(bytes(&unchanged), bytes(&file));
        assert_eq!(report, RewriteReport::default());
    }

    #[test]
    fn an_edit_reaches_every_note_of_its_patch_and_nothing_else() {
        let file = real_fixture();
        let set = extract(&file);
        let attack = op(1, OpField::Attack);
        for id in 0..set.patches.len() {
            let before = set.patches[id].patch;
            // An attack rate no instrument in the song has, so the edited patch
            // cannot fold into another.
            let after = edited(before, attack, 6);
            assert_ne!(before, after);
            let (rewritten, report) = apply(&file, &set, &[(id, after)]).unwrap();
            assert_eq!(report.notes, set.patches[id].note_count, "patch {id}");
            assert_eq!(report.clamped, 0);

            let reread = extract(&rewritten);
            assert_eq!(note_shape(&reread), note_shape(&set), "patch {id}");
            assert_eq!(reread.patches.len(), set.patches.len(), "patch {id}");
            for (other, entry) in reread.patches.iter().enumerate() {
                let expected = if other == id {
                    after
                } else {
                    set.patches[other].patch
                };
                assert_eq!(entry.patch, expected, "patch {other} after editing {id}");
                assert_eq!(entry.note_count, set.patches[other].note_count);
                assert_eq!(entry.level_range, set.patches[other].level_range);
            }
            // The timeline is untouched: no wait was moved.
            assert_eq!(
                rewritten.stream().unwrap().total_samples(),
                file.stream().unwrap().total_samples()
            );

            // Editing it back gives the original song -- byte for byte where
            // the forward edit added nothing.
            let (restored, back) = apply(&rewritten, &reread, &[(id, before)]).unwrap();
            assert_eq!(extract(&restored).patches[id].patch, before);
            if report.injected == 0 && back.injected == 0 {
                assert_eq!(bytes(&restored), bytes(&file), "patch {id}");
            }
        }
    }

    /// A YM3812 plays a sine whatever its waveform registers hold until
    /// waveform select is switched on, and some songs never switch it on. An
    /// edit that asks for another waveform has to switch it on -- also when
    /// the driver writes the waveform register inside the key-on burst, after
    /// the key, where the check before the key-on does not look.
    #[test]
    fn a_waveform_edit_switches_waveform_select_on_wherever_the_register_is_written() {
        let mut song = Song::new(OplType::Opl2);
        // Loaded without its waveform registers: this driver writes those with
        // the key and nowhere else. (A load that wrote them would be the first
        // note's own, and would have the switch thrown there, before the key --
        // by the very path this test is not about.)
        for (reg, value) in [
            (0x20, 0x21),
            (0x40, 0x1A),
            (0x60, 0xF2),
            (0x80, 0x53),
            (0x23, 0x01),
            (0x43, 0x04),
            (0x63, 0xF3),
            (0x83, 0x74),
            (0xC0, 0x08),
        ] {
            song.low(reg, value);
        }
        for _ in 0..2 {
            // The key first, then the waveform registers, in one burst.
            song.key_on(0)
                .low(0xE0, 0x00)
                .low(0xE3, 0x00)
                .wait(1000)
                .key_off(0)
                .wait(100);
        }
        let file = song.file();
        let set = extract(&file);
        assert_eq!(set.patches.len(), 1);

        let after = edited(set.patches[0].patch, op(1, OpField::Waveform), 2);
        let (rewritten, report) = apply(&file, &set, &[(0, after)]).unwrap();
        assert!(!report.waveform_unavailable);
        let reread = extract(&rewritten);
        assert_eq!(note_shape(&reread), note_shape(&set));
        assert_eq!(
            reread.patches[0].patch, after,
            "the edit is what the chip plays"
        );
        assert!(!reread.patches[0].masked_waveform);

        // And it was switched on inside the burst: after the first key, ahead
        // of the waveform that needs it.
        let writes = low_writes(&rewritten);
        let at = |write: (u8, u8)| writes.iter().position(|&made| made == write);
        let (key, enable, waveform) = (
            at((0xB0, 0x31)).expect("the key-on"),
            at((0x01, 0x20)).expect("waveform select switched on"),
            at((0xE3, 0x02)).expect("the edited waveform"),
        );
        assert!(key < enable && enable < waveform, "{writes:02X?}");
    }

    /// The switch must not be heard on a note that is already sounding. A
    /// song that never had waveform select on may hold anything in its
    /// waveform registers, and a note held across the switch would take up
    /// whatever its operators' registers hold the moment it is thrown. So
    /// they are cleared first. Reading the instruments back cannot see this:
    /// the held note was keyed, and read, before the switch.
    #[test]
    fn switching_waveform_select_on_is_not_heard_on_a_note_held_across_it() {
        let mut song = Song::new(OplType::Opl2);
        song.load(1, BASS_MOD, BASS_CAR, 0x06);
        // The bass's driver leaves a waveform in its modulator's register, for
        // a chip that is not listening.
        song.low(0xE1, 0x03).key_on(1).wait(500);
        // The piano is loaded and played with the bass still held under it.
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08).note(0, 1000);
        song.key_off(1).wait(100);
        let file = song.file();
        let set = extract(&file);
        assert_eq!(set.patches.len(), 2);
        let (bass, piano) = (set.patches[0].patch, set.patches[1].patch);
        assert_eq!(bass.get(op(0, OpField::Waveform)), 0, "ignored, so a sine");

        let after = edited(piano, op(1, OpField::Waveform), 2);
        let (rewritten, _) = apply(&file, &set, &[(1, after)]).unwrap();
        let reread = extract(&rewritten);
        assert_eq!(note_shape(&reread), note_shape(&set));
        assert_eq!(reread.patches[1].patch, after);

        // When the switch is thrown the bass's register already holds a sine.
        let writes = low_writes(&rewritten);
        let enable = writes
            .iter()
            .position(|&write| write == (0x01, 0x20))
            .expect("waveform select switched on");
        let held = writes[..enable]
            .iter()
            .rev()
            .find(|&&(reg, _)| reg == 0xE1)
            .map(|&(_, value)| value);
        assert_eq!(held, Some(0x00), "{writes:02X?}");
        // So nothing but the piano's carrier changes its sound, anywhere.
        assert_other_waveforms_unchanged(&file, &rewritten, &[0x03]);
    }

    /// Switching waveform select on for one instrument must not change another.
    /// A song that never had it on may hold anything in its waveform registers
    /// -- the chip was ignoring them -- and those values come alive with it.
    #[test]
    fn switching_waveform_select_on_leaves_the_other_instruments_sines() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08)
            .load(1, BASS_MOD, BASS_CAR, 0x06);
        // The bass's driver writes a waveform with every note, into a chip
        // that is not listening; its modulator's register holds one already.
        song.low(0xE1, 0x03);
        for _ in 0..2 {
            song.note(0, 1000);
            song.key_on(1)
                .low(0xE4, 0x02)
                .wait(1000)
                .key_off(1)
                .wait(100);
        }
        let file = song.file();
        let set = extract(&file);
        assert_eq!(set.patches.len(), 2);
        let (piano, bass) = (set.patches[0].patch, set.patches[1].patch);
        let waveform = op(1, OpField::Waveform);
        assert_eq!(bass.get(waveform), 0, "ignored, so a sine");
        assert_eq!(bass.get(op(0, OpField::Waveform)), 0);

        let after = edited(piano, waveform, 2);
        let (rewritten, _) = apply(&file, &set, &[(0, after)]).unwrap();
        let reread = extract(&rewritten);
        assert_eq!(note_shape(&reread), note_shape(&set));
        assert_eq!(reread.patches.len(), 2);
        assert_eq!(reread.patches[0].patch, after);
        assert_eq!(
            reread.patches[1].patch, bass,
            "the bass still plays sines on both operators"
        );
    }

    /// Once the rewrite has switched waveform select on, the chip hears every
    /// waveform written to it -- also the ones no note owns, which an edit
    /// leaves alone: a write after an operator's last note, and one between two
    /// notes that is overwritten before the second. The original chip, not
    /// listening, went on playing a sine on whatever was still ringing there.
    #[test]
    fn a_waveform_no_note_owns_is_not_heard_once_the_chip_is_listening() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08)
            .load(1, BASS_MOD, BASS_CAR, 0x06);
        song.note(0, 1000).note(1, 1000);
        // Between the bass's two notes, over its release: written, left to
        // stand a while, and written again before the next key.
        song.low(0xE4, 0x03).wait(100).low(0xE4, 0x00);
        song.note(1, 1000);
        // And after its last.
        song.low(0xE1, 0x02).wait(500);
        let file = song.file();
        let set = extract(&file);
        assert_eq!(set.patches.len(), 2);
        let (piano, bass) = (set.patches[0].patch, set.patches[1].patch);

        let after = edited(piano, op(1, OpField::Waveform), 2);
        let (rewritten, _) = apply(&file, &set, &[(0, after)]).unwrap();
        let reread = extract(&rewritten);
        assert_eq!(note_shape(&reread), note_shape(&set));
        assert_eq!(reread.patches[0].patch, after);
        assert_eq!(reread.patches[1].patch, bass);
        assert_other_waveforms_unchanged(&file, &rewritten, &[0x03]);
    }

    /// Loads an instrument as a driver that writes no register it can leave
    /// alone does: everything but the waveforms.
    fn load_without_waveforms(song: &mut Song, channel: u8, modulator: [u8; 5], carrier: [u8; 5]) {
        let [m, c] = ChannelId::new(Bank::Low, channel).slots();
        for (group, base) in OPERATOR_REGISTERS.iter().enumerate().take(4) {
            song.low(base + m, modulator[group]);
            song.low(base + c, carrier[group]);
        }
        song.low(0xC0 + channel, 0x08);
    }

    /// `file` with its loop played out: every row, then every row from the
    /// loop point on a second time. What the second pass is heard to play, as
    /// a song that can be read from one end to the other.
    fn unrolled(file: &VgmFile) -> VgmFile {
        let stream = file.stream().unwrap();
        let from = file.loop_index().expect("a song that loops");
        let mut song = Song::new(OplType::Opl2);
        for index in (0..stream.len()).chain(from..stream.len()) {
            song.row(
                stream.raw_command(index).unwrap(),
                stream.wait_samples(index),
            );
        }
        song.file()
    }

    /// A loop comes round to whatever the end of the song left, and the
    /// rewrite's corrections are bytes worked out on the first pass. Where the
    /// original chip was deaf to its waveform registers -- waveform select off
    /// from the loop point to the end -- what it left in one was never
    /// played, so the original holding something else there at the end is no
    /// reason to leave the *rewritten* register changed: with waveform select
    /// on, this chip plays it.
    ///
    /// The driver here writes a waveform only for the piano's carrier, and a
    /// different one (to a chip that ignores it) each time. Channel 1's bass
    /// note is keyed without one; on the second pass it found the piano's
    /// edited waveform still in its carrier's register.
    #[test]
    fn a_loop_plays_the_second_time_what_it_played_the_first() {
        // Waveform select is switched on where the edited instrument first
        // writes a waveform: inside the loop, or ahead of it.
        for switched_on_before_the_loop in [false, true] {
            let mut song = Song::new(OplType::Opl2);
            load_without_waveforms(&mut song, 0, BASS_MOD, BASS_CAR);
            load_without_waveforms(&mut song, 1, BASS_MOD, BASS_CAR);
            if switched_on_before_the_loop {
                song.load(2, PIANO_MOD, PIANO_CAR, 0x08).note(2, 500);
            }
            let loop_row = song.rows;
            // The piano on channel 2...
            load_without_waveforms(&mut song, 1, PIANO_MOD, PIANO_CAR);
            song.low(0xE4, 0x00).note(1, 500);
            // ...the bass on channel 1, as it was left...
            song.note(0, 500);
            // ...and the piano there too, then both back to the bass.
            load_without_waveforms(&mut song, 0, PIANO_MOD, PIANO_CAR);
            song.low(0xE3, 0x01).note(0, 500);
            load_without_waveforms(&mut song, 0, BASS_MOD, BASS_CAR);
            load_without_waveforms(&mut song, 1, BASS_MOD, BASS_CAR);
            song.wait(50);
            let mut file = song.file();
            file.set_loop_rows(Some(loop_row), None);

            let set = extract(&file);
            assert_eq!(set.patches.len(), 2, "the piano and the bass");
            let (piano, bass) = (set.patches[0].patch, set.patches[1].patch);
            let once = extract(&unrolled(&file));
            let played: Vec<PatchId> = once.notes.iter().map(|note| note.patch).collect();
            assert_eq!(once.patches.len(), 2);

            let after = edited(piano, op(1, OpField::Waveform), 2);
            let (rewritten, _) = apply(&file, &set, &[(0, after)]).unwrap();
            assert!(rewritten.loop_index().is_some(), "still loops");
            let twice = extract(&unrolled(&rewritten));
            let replayed: Vec<PatchId> = twice.notes.iter().map(|note| note.patch).collect();
            assert_eq!(
                twice.patches.len(),
                2,
                "switched on before the loop: {switched_on_before_the_loop}"
            );
            assert_eq!(replayed, played);
            assert_eq!(twice.patches[0].patch, after);
            assert_eq!(twice.patches[1].patch, bass);
        }
    }

    /// Where neither chip listens, the waveform registers are nothing to
    /// either. An edit that never has waveform select switched on adds no
    /// write for them at the loop point, whatever the driver leaves in them.
    #[test]
    fn a_loop_on_a_chip_that_never_listens_has_no_waveform_put_back() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        let loop_row = song.rows;
        song.note(0, 500);
        // Something else in a waveform register each time round, unheard.
        song.low(0xE3, 0x01).wait(50);
        let mut file = song.file();
        file.set_loop_rows(Some(loop_row), None);
        let set = extract(&file);

        let before = set.patches[0].patch;
        let after = edited(before, op(1, OpField::Attack), 8);
        let (rewritten, report) = apply(&file, &set, &[(0, after)]).unwrap();
        assert_eq!(report.rewritten, 1, "the one attack write");
        assert_eq!(report.injected, 0);
        // So editing back is the song as it was.
        let reread = extract(&rewritten);
        let (restored, _) = apply(&rewritten, &reread, &[(0, before)]).unwrap();
        assert_eq!(bytes(&restored), bytes(&file));
    }

    /// The trap the key-on check exists for: a driver that loads the envelope
    /// registers once and then switches instruments by level alone.
    #[test]
    fn a_register_two_instruments_share_is_corrected_at_each_key_on() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08).note(0, 1000);
        // The "other instrument": only the modulator's level differs.
        song.low(0x40, 0x30).note(0, 1000);
        song.low(0x40, 0x1A).note(0, 1000);
        song.low(0x40, 0x30).note(0, 1000);
        let file = song.file();
        let set = extract(&file);
        assert_eq!(set.patches.len(), 2);
        let (piano, other) = (set.patches[0].patch, set.patches[1].patch);

        let attack = op(1, OpField::Attack);
        let after = edited(piano, attack, 8);
        let (rewritten, report) = apply(&file, &set, &[(0, after)]).unwrap();
        // The one 0x63 write is moved where it stands; the other instrument's
        // two notes each put the original back, and the piano's return puts
        // the edit back again.
        assert_eq!(report.rewritten, 1);
        assert_eq!(report.injected, 3);

        let reread = extract(&rewritten);
        assert_eq!(note_shape(&reread), note_shape(&set));
        assert_eq!(reread.patches[0].patch, after);
        assert_eq!(
            reread.patches[1].patch, other,
            "the other instrument is untouched"
        );
        let played: Vec<PatchId> = reread.notes.iter().map(|note| note.patch).collect();
        assert_eq!(played, [0, 1, 0, 1]);
    }

    /// A capture that opens with a dump of every register, then loads the
    /// instrument properly: the dump's values are never played, so an edit does
    /// not move them -- and editing back therefore restores the song exactly,
    /// even where moving them would have run off the end of a field's range.
    #[test]
    fn a_write_overwritten_before_its_note_is_not_the_instruments_to_move() {
        let mut song = Song::new(OplType::Opl2);
        // The dump: full attack on the carrier.
        song.low(0x63, 0xF0).low(0x43, 0x3F);
        song.load(0, PIANO_MOD, [0x01, 0x04, 0x43, 0x74, 0x00], 0x08)
            .note(0, 1000);
        let file = song.file();
        let set = extract(&file);
        let attack = op(1, OpField::Attack);
        let level = op(1, OpField::Level);
        let mut after = set.patches[0].patch;
        after.set(attack, 5);
        after.set(level, 6);
        let (rewritten, forward) = apply(&file, &set, &[(0, after)]).unwrap();
        assert_eq!(
            forward.rewritten, 2,
            "the two loads, not the two dump writes"
        );
        assert_eq!(forward.clamped, 0);
        let stream = rewritten.stream().unwrap();
        assert_eq!(stream.raw_command(0), Some(&[0x5A, 0x63, 0xF0][..]));
        assert_eq!(stream.raw_command(1), Some(&[0x5A, 0x43, 0x3F][..]));

        let reread = extract(&rewritten);
        assert_eq!(reread.patches[0].patch, after);
        let (restored, back) = apply(&rewritten, &reread, &[(0, set.patches[0].patch)]).unwrap();
        assert_eq!(back.clamped, 0);
        assert_eq!(bytes(&restored), bytes(&file));
    }

    #[test]
    fn a_fade_keeps_its_shape_under_a_level_change() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08).key_on(0).wait(500);
        for level in 5..=8 {
            song.low(0x43, level).wait(100);
        }
        song.key_off(0).wait(100);
        let file = song.file();
        let set = extract(&file);
        assert_eq!(set.notes[0].level_range, (4, 8));

        // Six steps quieter.
        let level = op(1, OpField::Level);
        let after = edited(set.patches[0].patch, level, 10);
        let (rewritten, report) = apply(&file, &set, &[(0, after)]).unwrap();
        assert_eq!(report.injected, 0);
        assert_eq!(report.rewritten, 5, "the load and the four fade steps");
        let reread = extract(&rewritten);
        assert_eq!(reread.notes[0].level, 10);
        assert_eq!(reread.notes[0].level_range, (10, 14));
        assert_eq!(reread.notes[0].automation.len(), 4);

        // Fifty-eight steps quieter runs the fade into silence.
        let after = edited(set.patches[0].patch, level, 62);
        let (rewritten, report) = apply(&file, &set, &[(0, after)]).unwrap();
        // The first fade step lands exactly on the last value; the other three
        // would pass it.
        assert_eq!(report.clamped, 3);
        assert_eq!(extract(&rewritten).notes[0].level_range, (62, 63));
    }

    #[test]
    fn a_register_the_song_never_wrote_is_written_for_the_edit() {
        // No waveform writes, and waveform select never enabled.
        let mut song = Song::new(OplType::Opl2);
        for (reg, value) in [
            (0x20, 0x21),
            (0x40, 0x1A),
            (0x60, 0xF2),
            (0x80, 0x53),
            (0x23, 0x01),
            (0x43, 0x04),
            (0x63, 0xF3),
            (0x83, 0x74),
            (0xC0, 0x08),
        ] {
            song.low(reg, value);
        }
        song.note(0, 1000).note(0, 1000);
        let file = song.file();
        let set = extract(&file);
        assert!(set.patches[0].assumed_defaults);

        let waveform = op(1, OpField::Waveform);
        let after = edited(set.patches[0].patch, waveform, 2);
        let (rewritten, report) = apply(&file, &set, &[(0, after)]).unwrap();
        // Waveform select is switched on and the carrier's waveform written,
        // once: the second note finds both already as it wants them.
        assert_eq!(report.injected, 2);
        assert_eq!(report.rewritten, 0);
        let reread = extract(&rewritten);
        assert_eq!(reread.patches.len(), 1);
        assert_eq!(reread.patches[0].patch, after);
        assert!(!reread.patches[0].masked_waveform);
        assert_eq!(note_shape(&reread), note_shape(&set));
    }

    #[test]
    fn what_the_song_does_mid_note_is_still_done() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08)
            .key_on(0)
            .wait(1000)
            // Vibrato on, part-way through.
            .low(0x23, PIANO_CAR[0] | 0x40)
            .wait(1000)
            .key_off(0)
            .wait(100);
        let file = song.file();
        let set = extract(&file);
        let vibrato = op(1, OpField::Vibrato);
        assert!(set.patches[0].mutated_fields.contains(vibrato));

        // Change the multiplier, which shares the vibrato's register.
        let multiplier = op(1, OpField::Multiplier);
        let after = edited(set.patches[0].patch, multiplier, 3);
        let (rewritten, _) = apply(&file, &set, &[(0, after)]).unwrap();
        let reread = extract(&rewritten);
        assert_eq!(reread.patches[0].patch, after);
        let events = &reread.notes[0].automation;
        assert_eq!(events.len(), 1, "the toggle, and not a multiplier change");
        assert_eq!(events[0].field, vibrato);
        assert_eq!(events[0].value, 1);
    }

    #[test]
    fn a_loop_comes_back_to_the_registers_it_started_with() {
        // The loop body plays the piano then the other instrument, which
        // shares its carrier envelope; the loop point is the piano's key-on.
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08).low(0xA0, 0x98);
        let loop_row = song.rows;
        song.low(0xB0, 0x31).wait(1000).key_off(0).wait(100);
        song.low(0x40, 0x30).note(0, 1000);
        // Back to the piano's level for the next pass.
        song.low(0x40, 0x1A).wait(50);
        let mut file = song.file();
        file.set_loop_rows(Some(loop_row), None);
        assert_eq!(file.loop_index(), Some(loop_row));
        let loop_samples = file.loop_samples();
        let set = extract(&file);
        assert_eq!(set.patches.len(), 2);

        let attack = op(1, OpField::Attack);
        let after = edited(set.patches[0].patch, attack, 8);
        let (rewritten, report) = apply(&file, &set, &[(0, after)]).unwrap();
        // The other instrument's key-on restores the shared register, so the
        // song ends with it as the original had it -- and the loop point puts
        // the edit back, where on the first pass that write changes nothing.
        assert_eq!(report.injected, 2);
        let stream = rewritten.stream().unwrap();
        let at = rewritten.loop_index().expect("still loops");
        assert_eq!(stream.raw_command(at), Some(&[0x5A, 0x63, 0x83][..]));
        assert_eq!(stream.raw_command(at + 1), Some(&[0x5A, 0xB0, 0x31][..]));
        assert_eq!(rewritten.loop_samples(), loop_samples);
        assert_eq!(rewritten.total_samples(), file.total_samples());

        let reread = extract(&rewritten);
        assert_eq!(note_shape(&reread), note_shape(&set));
        assert_eq!(reread.patches[0].patch, after);
        assert_eq!(reread.patches[1].patch, set.patches[1].patch);
    }

    #[test]
    fn a_four_operator_voice_and_a_drum_are_edited_like_any_other() {
        let mut song = Song::new(OplType::Opl3);
        song.write_to(Bank::High, 0x05, 0x01)
            .write_to(Bank::High, 0x04, 0x01);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x30)
            .load(3, BASS_MOD, BASS_CAR, 0x30)
            // Channel 8's operators: the hi-hat and the snare.
            .load(7, PIANO_MOD, BASS_CAR, 0x30)
            .low(0xBD, 0x20);
        song.note(0, 1000);
        song.low(0xBD, 0x28).wait(500).low(0xBD, 0x20).wait(100);
        let file = song.file();
        let set = extract(&file);
        let kinds: Vec<PatchKind> = set.patches.iter().map(|entry| entry.patch.kind).collect();
        assert_eq!(kinds, [PatchKind::FourOp, PatchKind::Drum(DrumKind::Snare)]);

        // The pair's fourth operator, its second connection bit, and the snare.
        let mut pad = set.patches[0].patch;
        pad.set(op(3, OpField::Waveform), 5);
        pad.set(PatchField::Connection(1), 1);
        pad.set(PatchField::Feedback, 6);
        let snare = edited(set.patches[1].patch, op(0, OpField::Decay), 9);
        let (rewritten, report) = apply(&file, &set, &[(0, pad), (1, snare)]).unwrap();
        assert_eq!(
            report.injected, 0,
            "every register was loaded, so moved in place"
        );
        assert!(!report.waveform_unavailable);

        let reread = extract(&rewritten);
        assert_eq!(note_shape(&reread), note_shape(&set));
        assert_eq!(reread.patches[0].patch, pad);
        assert_eq!(reread.patches[1].patch, snare);
        // The stereo bits rode through untouched.
        assert_eq!(reread.patches[0].pan, 0x30);
    }

    #[test]
    fn a_waveform_the_chips_mode_lacks_is_written_masked_and_reported() {
        // A YM3812 has four waveforms.
        let mut song = Song::new(OplType::Opl2);
        song.low(0x01, 0x20)
            .load(0, PIANO_MOD, PIANO_CAR, 0x08)
            .note(0, 1000);
        let file = song.file();
        let set = extract(&file);
        let waveform = op(1, OpField::Waveform);
        let after = edited(set.patches[0].patch, waveform, 6);
        let (rewritten, report) = apply(&file, &set, &[(0, after)]).unwrap();
        assert!(report.waveform_unavailable);
        assert_eq!(extract(&rewritten).patches[0].patch.get(waveform), 2);
    }

    #[test]
    fn a_dro_is_edited_through_its_projection() {
        use crate::song::{DroDataV1, DroSong};
        // A dual-OPL2 v1 capture: the second chip is reached by a bank switch.
        let mut data = vec![0x03];
        for (reg, value) in [
            (0x20u8, 0x21u8),
            (0x40, 0x1A),
            (0x60, 0xF2),
            (0x80, 0x53),
            (0x23, 0x01),
            (0x43, 0x04),
            (0x63, 0xF3),
            (0x83, 0x74),
            (0xC0, 0x08),
            (0xA0, 0x98),
            (0xB0, 0x31),
        ] {
            data.extend_from_slice(&[reg, value]);
        }
        data.extend_from_slice(&[0x00, 0x63, 0xB0, 0x11, 0x00, 0x63]);
        let song = DroSong::dro_v1(
            "dual.dro".to_owned(),
            DroDataV1::new(data).unwrap(),
            200,
            OplType::DualOpl2,
        );
        let file = crate::convert::dro_to_vgm(&song).unwrap();
        let set = extract(&file);
        assert_eq!(set.notes.len(), 1);
        assert_eq!(set.notes[0].channel, ChannelId::new(Bank::High, 0));

        let release = op(1, OpField::Release);
        let after = edited(set.patches[0].patch, release, 9);
        let (rewritten, report) = apply(&file, &set, &[(0, after)]).unwrap();
        assert_eq!(report.rewritten, 1);
        assert_eq!(report.injected, 0);
        let reread = extract(&rewritten);
        assert_eq!(reread.patches[0].patch, after);
        assert_eq!(note_shape(&reread), note_shape(&set));
        // The projection primed waveform select for the capture; it is still
        // the first thing in the stream.
        assert_eq!(
            rewritten.stream().unwrap().raw_command(0),
            file.stream().unwrap().raw_command(0)
        );
    }

    /// Four notes of one instrument at three velocities, each stepping its
    /// carrier's level down by two on each of its first three ticks.
    fn enveloped_song() -> Song {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        for level in [0, 8, 20, 0] {
            enveloped_note(&mut song, level, 2, 6);
        }
        song
    }

    fn macro_of(set: &PatchSet, patch: PatchId) -> Vec<i16> {
        macros::analyse(set).patches[patch]
            .patch_macro
            .as_ref()
            .map(|found| found.steps.iter().map(|step| step.value).collect())
            .unwrap_or_default()
    }

    #[test]
    fn an_edited_macro_step_is_rewritten_on_every_note_that_carries_it() {
        let file = enveloped_song().file();
        let set = extract(&file);
        assert_eq!(macro_of(&set, 0), [2, 4, 6]);

        // The third step: ten quieter than the note, not six.
        let deeper = MacroEdit {
            patch: 0,
            step: 2,
            value: 10,
        };
        let (rewritten, report) = apply_with_macros(&file, &set, &[], &[deeper]).unwrap();
        assert_eq!(report.rewritten, 4, "one write on each of the four notes");
        assert_eq!(report.notes, 4);
        assert_eq!(report.injected, 0);
        assert_eq!(report.clamped, 0);

        let reread = extract(&rewritten);
        assert_eq!(note_shape(&reread), note_shape(&set));
        assert_eq!(reread.patches[0].patch, set.patches[0].patch);
        assert_eq!(macro_of(&reread, 0), [2, 4, 10]);
        // At each note's own velocity.
        let last_levels: Vec<u8> = reread
            .notes
            .iter()
            .map(|note| note.automation.last().unwrap().value)
            .collect();
        assert_eq!(last_levels, [10, 18, 30, 10]);

        // Editing it back is the song as it was.
        let shallower = MacroEdit { value: 6, ..deeper };
        let (restored, _) = apply_with_macros(&rewritten, &reread, &[], &[shallower]).unwrap();
        assert_eq!(bytes(&restored), bytes(&file));

        // And an edit that changes nothing is not an edit.
        let same = MacroEdit { value: 6, ..deeper };
        let (untouched, report) = apply_with_macros(&file, &set, &[], &[same]).unwrap();
        assert_eq!(report, RewriteReport::default());
        assert_eq!(bytes(&untouched), bytes(&file));
    }

    #[test]
    fn a_note_that_does_not_carry_the_macro_is_left_alone() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        for _ in 0..9 {
            enveloped_note(&mut song, 0, 2, 6);
        }
        // The tenth goes its own way.
        enveloped_note(&mut song, 0, 5, 6);
        let file = song.file();
        let set = extract(&file);
        let edit = MacroEdit {
            patch: 0,
            step: 0,
            value: 3,
        };
        let (rewritten, report) = apply_with_macros(&file, &set, &[], &[edit]).unwrap();
        assert_eq!(report.rewritten, 9);
        let reread = extract(&rewritten);
        assert_eq!(macro_of(&reread, 0), [3, 4, 6]);
        assert_eq!(reread.notes[9].automation, set.notes[9].automation);
    }

    /// The patch is made five quieter and its macro's last step deeper, at
    /// once: the step is placed from the note's level, then moved with it.
    #[test]
    fn a_macro_edit_and_a_patch_edit_add_up() {
        let file = enveloped_song().file();
        let set = extract(&file);
        let level = op(1, OpField::Level);
        let quieter = edited(set.patches[0].patch, level, 5);
        let deeper = MacroEdit {
            patch: 0,
            step: 2,
            value: 10,
        };
        let (rewritten, _) = apply_with_macros(&file, &set, &[(0, quieter)], &[deeper]).unwrap();
        let reread = extract(&rewritten);
        assert_eq!(reread.patches[0].patch, quieter);
        let levels: Vec<u8> = reread.notes.iter().map(|note| note.level).collect();
        assert_eq!(levels, [5, 13, 25, 5]);
        // Still the same shape against each note's own (now quieter) level.
        assert_eq!(macro_of(&reread, 0), [2, 4, 10]);
    }

    #[test]
    fn a_macro_step_that_is_not_a_level_takes_the_value_given() {
        let mut carrier = PIANO_CAR;
        carrier[4] = 0x01;
        let mut song = Song::new(OplType::Opl2);
        song.low(0x01, 0x20).load(0, PIANO_MOD, carrier, 0x08);
        for _ in 0..3 {
            song.low(0xE3, 0x01)
                .key_on(0)
                .wait(TICK)
                .low(0xE3, 0x03)
                .wait(TICK * 6)
                .key_off(0)
                .wait(TICK);
        }
        let file = song.file();
        let set = extract(&file);
        assert_eq!(macro_of(&set, 0), [3]);
        let edit = MacroEdit {
            patch: 0,
            step: 0,
            value: 2,
        };
        let (rewritten, report) = apply_with_macros(&file, &set, &[], &[edit]).unwrap();
        assert_eq!(report.rewritten, 3);
        let reread = extract(&rewritten);
        assert_eq!(macro_of(&reread, 0), [2]);
        // The instrument itself still starts on the waveform it did.
        assert_eq!(reread.patches[0].patch, set.patches[0].patch);
    }

    #[test]
    fn a_macro_step_a_quiet_note_has_no_room_for_is_held_at_the_end() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        for level in [0, 0, 50] {
            enveloped_note(&mut song, level, 2, 6);
        }
        let file = song.file();
        let set = extract(&file);
        let edit = MacroEdit {
            patch: 0,
            step: 2,
            value: 20,
        };
        let (rewritten, report) = apply_with_macros(&file, &set, &[], &[edit]).unwrap();
        assert_eq!(report.clamped, 1, "50 + 20 is past the quietest level");
        let reread = extract(&rewritten);
        assert_eq!(reread.notes[2].automation.last().unwrap().value, 63);
        assert_eq!(reread.notes[0].automation.last().unwrap().value, 20);
    }

    #[test]
    fn a_macro_edit_for_a_step_that_does_not_exist_is_refused() {
        let file = enveloped_song().file();
        let set = extract(&file);
        let beyond = MacroEdit {
            patch: 0,
            step: 3,
            value: 1,
        };
        assert!(apply_with_macros(&file, &set, &[], &[beyond]).is_err());

        // Nor does an instrument with no macro have steps to edit.
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08).note(0, 1000);
        let file = song.file();
        let set = extract(&file);
        let none = MacroEdit {
            patch: 0,
            step: 0,
            value: 1,
        };
        assert!(apply_with_macros(&file, &set, &[], &[none]).is_err());
    }

    #[test]
    fn a_set_read_from_another_song_is_refused() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08).note(0, 1000);
        let file = song.file();
        let set = extract(&file);
        song.load(0, BASS_MOD, BASS_CAR, 0x08).note(0, 1000);
        let longer = song.file();
        let error = apply(&longer, &set, &[]).unwrap_err();
        assert!(error.to_string().contains("changed since"), "{error}");
    }

    #[test]
    fn an_edit_that_changes_the_kind_of_voice_is_refused() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08).note(0, 1000);
        let file = song.file();
        let set = extract(&file);
        let mut drum = set.patches[0].patch;
        drum.kind = PatchKind::Drum(DrumKind::Snare);
        assert!(apply(&file, &set, &[(0, drum)]).is_err());
        assert!(apply(&file, &set, &[(7, set.patches[0].patch)]).is_err());
    }
}
