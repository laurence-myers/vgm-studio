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

use std::collections::HashSet;

use super::extract::{NoteInstance, PatchId, PatchSet, extract_vgm};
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
    /// Notes that play an edited patch.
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
    // Nothing to do is done by doing nothing: the file comes back as it was,
    // header and all, rather than through a rebuild that would repatch a header
    // field the stream disagrees with.
    if by_patch.iter().all(Option::is_none) {
        return Ok((file.clone(), RewriteReport::default()));
    }

    let mut rewriter = Rewriter::new(&opl, stream, set, by_patch);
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
}

impl Shadow {
    fn new(opl_type: OplType) -> Self {
        Self {
            regs: [[0; 256]; 2],
            opl3: opl_type == OplType::Opl3,
        }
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
                        let target = self.target(
                            note,
                            PatchField::Op {
                                op: held.position,
                                field,
                            },
                            original,
                            true,
                        );
                        if target != original {
                            new = with_field(new, field.mask(), target);
                        }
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
                        let target = self.target(note, field, original, true);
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
            let enable =
                self.rewritten.raw(bank, WAVEFORM_ENABLE_REGISTER) | WAVEFORM_SELECT_ENABLE;
            self.inject(bank, WAVEFORM_ENABLE_REGISTER, enable);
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

    /// The writes that put back, at the loop point, every instrument register
    /// the rewrite left different at the end of the song where the original
    /// had it the same. As raw command bytes.
    fn loop_seam(&self, original_at_loop: &Shadow, rewritten_at_loop: &Shadow) -> Vec<u8> {
        let mut seam = Vec::new();
        for bank in [Bank::Low, Bank::High] {
            let mut registers: Vec<u8> = Vec::new();
            if !self.rewritten.opl3 {
                registers.push(WAVEFORM_ENABLE_REGISTER);
            }
            for base in OPERATOR_REGISTERS {
                registers.extend(
                    (0..0x16)
                        .filter(|&s| slot_owner(s).is_some())
                        .map(|s| base + s),
                );
            }
            registers.extend((0..9).map(|channel| FEEDBACK_CONNECTION + channel));
            for reg in registers {
                let consistent = self.original.raw(bank, reg) == original_at_loop.raw(bank, reg);
                let wanted = rewritten_at_loop.raw(bank, reg);
                if consistent && self.rewritten.raw(bank, reg) != wanted {
                    push_opl_write(&mut seam, self.opl_type, bank, reg, wanted);
                }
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
    use crate::opl_patch::extract::ExtractOptions;
    use crate::opl_patch::patch::PatchKind;
    use crate::opl_patch::slots::DrumKind;
    use crate::vgm::data::opl_write_opcode;
    use crate::vgm::header::offset;
    use crate::vgm::io::{put_chip_clocks, synthesise_header};

    /// A hand-built OPL VGM stream.
    struct Song {
        opl_type: OplType,
        stream: Vec<u8>,
        samples: u32,
        rows: usize,
    }

    impl Song {
        fn new(opl_type: OplType) -> Self {
            Self {
                opl_type,
                stream: Vec::new(),
                samples: 0,
                rows: 0,
            }
        }

        fn write_to(&mut self, bank: Bank, reg: u8, value: u8) -> &mut Self {
            let opcode = opl_write_opcode(self.opl_type, bank).unwrap();
            self.stream.extend_from_slice(&[opcode, reg, value]);
            self.rows += 1;
            self
        }

        fn low(&mut self, reg: u8, value: u8) -> &mut Self {
            self.write_to(Bank::Low, reg, value)
        }

        fn wait(&mut self, samples: u16) -> &mut Self {
            self.stream.push(0x61);
            self.stream.extend_from_slice(&samples.to_le_bytes());
            self.samples += u32::from(samples);
            self.rows += 1;
            self
        }

        fn load(&mut self, channel: u8, modulator: [u8; 5], carrier: [u8; 5], fb: u8) -> &mut Self {
            let [m, c] = ChannelId::new(Bank::Low, channel).slots();
            for (group, base) in OPERATOR_REGISTERS.iter().enumerate() {
                self.low(base + m, modulator[group]);
                self.low(base + c, carrier[group]);
            }
            self.low(0xC0 + channel, fb)
        }

        fn key_on(&mut self, channel: u8) -> &mut Self {
            self.low(0xA0 + channel, 0x98).low(0xB0 + channel, 0x31)
        }

        fn key_off(&mut self, channel: u8) -> &mut Self {
            self.low(0xB0 + channel, 0x11)
        }

        /// A note of a patch that is already loaded.
        fn note(&mut self, channel: u8, samples: u16) -> &mut Self {
            self.key_on(channel)
                .wait(samples)
                .key_off(channel)
                .wait(100)
        }

        fn file(&self) -> VgmFile {
            let mut bytes = synthesise_header();
            put_chip_clocks(&mut bytes, self.opl_type).unwrap();
            bytes[offset::TOTAL_SAMPLES..offset::TOTAL_SAMPLES + 4]
                .copy_from_slice(&self.samples.to_le_bytes());
            bytes.extend_from_slice(&self.stream);
            bytes.push(END_OF_DATA);
            let eof = (bytes.len() - offset::EOF) as u32;
            bytes[offset::EOF..offset::EOF + 4].copy_from_slice(&eof.to_le_bytes());
            crate::vgm::file::read("song.vgm", &bytes).unwrap()
        }
    }

    const PIANO_MOD: [u8; 5] = [0x21, 0x1A, 0xF2, 0x53, 0x00];
    const PIANO_CAR: [u8; 5] = [0x01, 0x04, 0xF3, 0x74, 0x00];
    const BASS_MOD: [u8; 5] = [0x02, 0x10, 0xC4, 0x25, 0x00];
    const BASS_CAR: [u8; 5] = [0x01, 0x00, 0xD5, 0x36, 0x00];

    fn extract(file: &VgmFile) -> PatchSet {
        extract_vgm(file, ExtractOptions::default()).unwrap()
    }

    fn bytes(file: &VgmFile) -> Vec<u8> {
        crate::vgm::file::write(file).unwrap()
    }

    fn op(op: u8, field: OpField) -> PatchField {
        PatchField::Op { op, field }
    }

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
