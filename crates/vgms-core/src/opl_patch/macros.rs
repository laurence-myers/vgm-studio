//! What an instrument does *after* its key-on: macros, and software LFOs.
//!
//! The extractor records every field a song changes under a held key
//! ([`NoteInstance::automation`]). Most of that is performance -- a fade on one
//! note, a vibrato switched on for another. But a change that every note of an
//! instrument makes at the same moment is not performance; the driver is doing
//! it *because of the instrument*. A level stepped down over the first few
//! ticks is a software envelope; a waveform flipped after the attack is a
//! timbre the chip has no single setting for. A tracker would call that a
//! **macro**, and store it with the instrument. [`analyse`] finds them.
//!
//! # What counts as a macro
//!
//! Notes are compared tick by tick ([`PatchSet::tick_samples`]). A step --
//! *this field takes this value at this tick* -- belongs to a patch's macro
//! when at least nine in ten of the notes still sounding at that tick make it,
//! and at least two do: one note cannot tell a habit from a gesture. A note
//! *carries* the macro when it makes exactly the macro's steps for as long as
//! it lasts and nothing else, so a short note is a prefix of the macro, not a
//! vote against it. A step stays in the macro only while at least two notes
//! that carry the whole of it make that step -- otherwise it would be carried
//! only by notes too short to show it. And a patch has a macro at all only when
//! nine in ten of its notes carry it.
//!
//! A level step is stored as its distance from the note's own level, since the
//! level itself moves with velocity ([`MacroStep::is_relative`]).
//!
//! # Software LFOs
//!
//! The chip has a tremolo and a vibrato, but they are one global depth and one
//! speed, so drivers roll their own by rewriting the pitch or the level every
//! tick. That is found here as plain periodicity -- the same values coming
//! round again, for at least two whole periods -- and reported per patch. It is
//! never edited: the rewrite re-emits pitch and volume exactly as they were.

use std::collections::BTreeMap;

use super::extract::{NoteInstance, PatchId, PatchSet};
use super::patch::{OpField, PatchField};

/// The longest stretch of a note searched for an LFO, in ticks. A vibrato that
/// has not repeated in this long is not going to.
const LFO_WINDOW: usize = 2048;
/// The longest LFO period looked for, in ticks.
const LFO_LONGEST_PERIOD: usize = 128;

/// One step of a macro: a field taking a value some ticks into the note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MacroStep {
    /// Ticks after the key-on.
    pub tick: u32,
    pub field: PatchField,
    /// The value the field takes -- or, for a level ([`Self::is_relative`]),
    /// how far it moves from the note's own.
    pub value: i16,
}

impl MacroStep {
    /// Whether [`Self::value`] is a distance from the note's own value rather
    /// than a value. True of levels, which move with velocity; a step "four
    /// quieter" is the same step at any velocity, a step "to 12" is not.
    #[must_use]
    pub const fn is_relative(&self) -> bool {
        is_level(self.field)
    }

    /// The field value this step writes on a note whose operators were at
    /// `op_levels` when it was keyed, clamped to the field's range.
    #[must_use]
    pub fn value_for(&self, op_levels: [u8; 4]) -> u8 {
        let base = match self.field {
            PatchField::Op { op, .. } if self.is_relative() => {
                i16::from(op_levels[usize::from(op)])
            }
            _ => 0,
        };
        (base + self.value).clamp(0, i16::from(self.field.max())) as u8
    }
}

const fn is_level(field: PatchField) -> bool {
    matches!(
        field,
        PatchField::Op {
            field: OpField::Level,
            ..
        }
    )
}

/// What every note of a patch does after its key-on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchMacro {
    /// In tick order.
    pub steps: Vec<MacroStep>,
    /// How many of the patch's notes carry it.
    pub carriers: usize,
}

/// Which way a software LFO wobbles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LfoKind {
    /// The pitch, by rewriting the frequency number.
    Vibrato,
    /// The volume, by rewriting a carrier's level.
    Tremolo,
}

impl LfoKind {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Vibrato => "vibrato",
            Self::Tremolo => "tremolo",
        }
    }
}

/// A software LFO found on a patch's notes, summarised across them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoftLfo {
    pub kind: LfoKind,
    /// How many of the patch's notes have it.
    pub notes: usize,
    /// The typical swing from lowest to highest: frequency-number units for a
    /// vibrato, level steps (0.75 dB each) for a tremolo.
    pub depth: u16,
    /// The typical period, in ticks.
    pub period_ticks: u32,
}

/// Everything found about how one patch moves.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PatchMotion {
    pub patch_macro: Option<PatchMacro>,
    /// Notes with changes of their own: automation the macro does not account
    /// for. Performance, not instrument.
    pub loose_notes: usize,
    pub lfos: Vec<SoftLfo>,
}

impl PatchMotion {
    /// Whether there is anything to say about the patch.
    #[must_use]
    pub fn is_still(&self) -> bool {
        self.patch_macro.is_none() && self.loose_notes == 0 && self.lfos.is_empty()
    }
}

/// The macros and LFOs of a whole song.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MotionSet {
    /// The tick everything here is counted in, in samples.
    pub tick_samples: u32,
    /// Indexed as [`PatchSet::patches`].
    pub patches: Vec<PatchMotion>,
    /// Indexed as [`PatchSet::notes`]: whether the note carries its patch's
    /// macro. False throughout for a patch with none.
    pub carries: Vec<bool>,
}

impl MotionSet {
    /// A tick count as milliseconds.
    #[must_use]
    pub fn ticks_to_ms(&self, ticks: u32) -> u32 {
        let samples = u64::from(ticks) * u64::from(self.tick_samples);
        crate::util::smp64_to_ms(samples, crate::util::VGM_SAMPLE_RATE)
    }
}

/// The tick an offset into a note falls on: the nearest, since a capture's
/// timing wanders a little either side of the driver's.
#[must_use]
pub fn tick_of(offset_samples: u64, tick: u32) -> u32 {
    let tick = u64::from(tick.max(1));
    u32::try_from((offset_samples + tick / 2) / tick).unwrap_or(u32::MAX)
}

/// How long a note lasts, in ticks; forever if the stream ends first.
fn length_in_ticks(note: &NoteInstance, tick: u32) -> u32 {
    note.end_samples
        .map_or(u32::MAX, |end| tick_of(end - note.start_samples, tick))
}

/// A note's automation as macro steps: placed on ticks, levels made relative,
/// and one value per field per tick (the last written wins, as on the chip).
#[must_use]
pub fn timeline(note: &NoteInstance, tick_samples: u32) -> Vec<MacroStep> {
    let mut steps: BTreeMap<(u32, PatchField), i16> = BTreeMap::new();
    for event in &note.automation {
        let base = match event.field {
            PatchField::Op { op, .. } if is_level(event.field) => {
                i16::from(note.op_levels[usize::from(op)])
            }
            _ => 0,
        };
        steps.insert(
            (
                tick_of(u64::from(event.offset_samples), tick_samples),
                event.field,
            ),
            i16::from(event.value) - base,
        );
    }
    steps
        .into_iter()
        .map(|((tick, field), value)| MacroStep { tick, field, value })
        .collect()
}

/// Whether `note_steps`, from a note `length` ticks long, is `steps` for as
/// long as the note lasts and nothing more.
fn carries(note_steps: &[MacroStep], length: u32, steps: &[MacroStep]) -> bool {
    // A step that falls on the very tick the note ends may or may not have
    // been made before the key-off; either way the note is not dissenting.
    let mut owed = steps.iter().filter(|step| step.tick < length);
    owed.all(|step| note_steps.contains(step)) && note_steps.iter().all(|step| steps.contains(step))
}

/// The steps most of a patch's notes agree on. `notes` pairs each note's
/// timeline with its length in ticks.
fn consensus(notes: &[(Vec<MacroStep>, u32)]) -> Vec<MacroStep> {
    let mut votes: BTreeMap<(u32, PatchField), BTreeMap<i16, usize>> = BTreeMap::new();
    for (steps, _) in notes {
        for step in steps {
            *votes
                .entry((step.tick, step.field))
                .or_default()
                .entry(step.value)
                .or_default() += 1;
        }
    }
    votes
        .into_iter()
        .filter_map(|((tick, field), values)| {
            let sounding = notes.iter().filter(|&&(_, length)| length > tick).count();
            let (&value, &count) = values.iter().max_by_key(|&(_, &count)| count)?;
            (count >= 2 && count * 10 >= sounding * 9).then_some(MacroStep { tick, field, value })
        })
        .collect()
}

/// The shortest period over which `series` repeats for at least two whole
/// periods without being constant, and the swing within that stretch.
fn periodicity(series: &[i32]) -> Option<(usize, u16)> {
    let longest = (series.len() / 2).min(LFO_LONGEST_PERIOD);
    for period in 2..=longest {
        // Runs of ticks each equal to the one a period later. A run of `n`
        // matches spans `n` plus one period, so two whole periods need a run at
        // least one period long. The longest such run that actually moves is
        // the LFO -- a long held note before a vibrato is also a run, of
        // nothing.
        let mut best: Option<(usize, u16)> = None;
        let mut run_start = 0;
        for at in 0..=series.len() - period {
            if at < series.len() - period && series[at] == series[at + period] {
                continue;
            }
            let run = at - run_start;
            if run >= period && best.is_none_or(|(longest_run, _)| run > longest_run) {
                let (low, high) = series[run_start..at + period]
                    .iter()
                    .fold((i32::MAX, i32::MIN), |(low, high), &v| {
                        (low.min(v), high.max(v))
                    });
                if high > low {
                    best = Some((run, u16::try_from(high - low).unwrap_or(u16::MAX)));
                }
            }
            run_start = at + 1;
        }
        if let Some((_, depth)) = best {
            return Some((period, depth));
        }
    }
    None
}

/// A value that changes at given ticks, sampled once per tick from the key-on
/// to wherever the note (or the search window) ends.
fn per_tick(start: i32, changes: &[(u32, i32)], length: u32) -> Vec<i32> {
    let last = changes.last().map_or(0, |&(tick, _)| tick as usize + 1);
    let ticks = (length as usize).min(LFO_WINDOW).max(last.min(LFO_WINDOW));
    let mut series = Vec::with_capacity(ticks);
    let mut value = start;
    let mut next = 0;
    for tick in 0..ticks {
        while next < changes.len() && changes[next].0 as usize <= tick {
            value = changes[next].1;
            next += 1;
        }
        series.push(value);
    }
    series
}

/// The software LFOs of one note: `(period, depth)` for vibrato and tremolo.
fn note_lfos(
    note: &NoteInstance,
    tick_samples: u32,
    carrier: Option<u8>,
) -> [Option<(usize, u16)>; 2] {
    let length = length_in_ticks(note, tick_samples);
    // Two whole periods of the shortest LFO take four changes of direction; a
    // note with fewer events has nothing to find.
    let vibrato = (note.pitch_events.len() >= 3)
        .then(|| {
            let linear = |pitch: super::extract::Pitch| {
                i32::from(pitch.block) * 0x400 + i32::from(pitch.fnum)
            };
            let changes: Vec<(u32, i32)> = note
                .pitch_events
                .iter()
                .map(|event| {
                    (
                        tick_of(u64::from(event.offset_samples), tick_samples),
                        linear(event.pitch),
                    )
                })
                .collect();
            periodicity(&per_tick(linear(note.pitch), &changes, length))
        })
        .flatten();
    let tremolo = carrier.and_then(|op| {
        let field = PatchField::Op {
            op,
            field: OpField::Level,
        };
        let changes: Vec<(u32, i32)> = note
            .automation
            .iter()
            .filter(|event| event.field == field)
            .map(|event| {
                (
                    tick_of(u64::from(event.offset_samples), tick_samples),
                    i32::from(event.value),
                )
            })
            .collect();
        (changes.len() >= 3)
            .then(|| {
                let start = i32::from(note.op_levels[usize::from(op)]);
                periodicity(&per_tick(start, &changes, length))
            })
            .flatten()
    });
    [vibrato, tremolo]
}

fn median<T: Copy + Ord>(values: &mut [T]) -> Option<T> {
    values.sort_unstable();
    values.get(values.len() / 2).copied()
}

/// Finds the macros and software LFOs of every patch in `set`.
#[must_use]
pub fn analyse(set: &PatchSet) -> MotionSet {
    let tick = set.tick_samples.max(1);
    let mut by_patch: Vec<Vec<usize>> = vec![Vec::new(); set.patches.len()];
    for (at, note) in set.notes.iter().enumerate() {
        by_patch[note.patch].push(at);
    }

    let mut carries_macro = vec![false; set.notes.len()];
    let mut patches = Vec::with_capacity(set.patches.len());
    for (id, members) in by_patch.iter().enumerate() {
        let timelines: Vec<(Vec<MacroStep>, u32)> = members
            .iter()
            .map(|&at| {
                let note = &set.notes[at];
                (timeline(note, tick), length_in_ticks(note, tick))
            })
            .collect();

        // The consensus is taken step by step, so it can agree on steps that no
        // one note makes *together*: two long notes that match at one tick and
        // part ways at the next leave a step neither of them carries, and the
        // only "carriers" are notes too short to reach it. A step is in the
        // macro only if notes that carry the whole macro make it -- and taking
        // one out changes who carries, so this settles by repetition.
        let mut steps = consensus(&timelines);
        let carrying = loop {
            let carrying: Vec<bool> = timelines
                .iter()
                .map(|(note_steps, length)| {
                    !steps.is_empty() && carries(note_steps, *length, &steps)
                })
                .collect();
            let before = steps.len();
            steps.retain(|step| {
                let made = timelines
                    .iter()
                    .zip(&carrying)
                    .filter(|&((note_steps, _), &carries)| carries && note_steps.contains(step))
                    .count();
                made >= 2
            });
            if steps.len() == before {
                break carrying;
            }
        };
        let carriers = carrying.iter().filter(|&&carries| carries).count();
        let patch_macro = (carriers > 0 && carriers * 10 >= members.len() * 9)
            .then_some(PatchMacro { steps, carriers });
        if patch_macro.is_some() {
            for (&at, &carries) in members.iter().zip(&carrying) {
                carries_macro[at] = carries;
            }
        }
        let loose_notes = timelines
            .iter()
            .zip(&carrying)
            .filter(|&((note_steps, _), &carries)| {
                !note_steps.is_empty() && !(patch_macro.is_some() && carries)
            })
            .count();

        // The first carrier is the one a tremolo is looked for on: where
        // several carriers are rewritten together they move together.
        let patch = set.patches[id].patch;
        let carrier = patch
            .carriers()
            .iter()
            .take(patch.kind.operator_count())
            .position(|&is_carrier| is_carrier)
            .map(|op| op as u8);
        let mut found: [(Vec<u32>, Vec<u16>); 2] = Default::default();
        for &at in members {
            let lfos = note_lfos(&set.notes[at], tick, carrier);
            for (which, lfo) in lfos.into_iter().enumerate() {
                if let Some((period, depth)) = lfo {
                    found[which].0.push(period as u32);
                    found[which].1.push(depth);
                }
            }
        }
        let lfos = [LfoKind::Vibrato, LfoKind::Tremolo]
            .into_iter()
            .zip(found.iter_mut())
            .filter_map(|(kind, (periods, depths))| {
                Some(SoftLfo {
                    kind,
                    notes: periods.len(),
                    period_ticks: median(periods)?,
                    depth: median(depths)?,
                })
            })
            .collect();

        patches.push(PatchMotion {
            patch_macro,
            loose_notes,
            lfos,
        });
    }
    MotionSet {
        tick_samples: tick,
        patches,
        carries: carries_macro,
    }
}

/// The notes of `patch` that carry its macro, as indices into
/// [`PatchSet::notes`].
pub fn carriers_of<'a>(
    set: &'a PatchSet,
    motion: &'a MotionSet,
    patch: PatchId,
) -> impl Iterator<Item = usize> + 'a {
    set.notes
        .iter()
        .enumerate()
        .filter(move |&(at, note)| note.patch == patch && motion.carries[at])
        .map(|(at, _)| at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opl_patch::test_song::{PIANO_CAR, PIANO_MOD, Song, TICK, enveloped_note, op};
    use crate::song::OplType;

    fn level_step(tick: u32, value: i16) -> MacroStep {
        MacroStep {
            tick,
            field: op(1, OpField::Level),
            value,
        }
    }

    #[test]
    fn a_change_every_note_makes_is_a_macro() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        // The same envelope at three velocities.
        for level in [0, 8, 20, 0] {
            enveloped_note(&mut song, level, 2, 6);
        }
        let set = song.extract();
        assert_eq!(set.patches.len(), 1, "one instrument at several velocities");
        assert_eq!(set.tick_samples, u32::from(TICK));

        let motion = analyse(&set);
        let found = motion.patches[0].patch_macro.as_ref().expect("a macro");
        // Relative to each note's own level, so one macro covers them all.
        assert_eq!(
            found.steps,
            [level_step(1, 2), level_step(2, 4), level_step(3, 6)]
        );
        assert_eq!(found.carriers, 4);
        assert_eq!(motion.patches[0].loose_notes, 0);
        assert_eq!(motion.carries, [true; 4]);
        assert!(
            motion.patches[0].lfos.is_empty(),
            "an envelope is not an LFO"
        );
        assert_eq!(motion.ticks_to_ms(3), 50);
    }

    /// A note too short to reach the end of the envelope made the part of it
    /// that it lasted for. That is carrying the macro, not disagreeing with it.
    #[test]
    fn a_short_note_carries_a_prefix_of_the_macro() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        for _ in 0..3 {
            enveloped_note(&mut song, 0, 2, 6);
        }
        // One tick and a bit: only the first step is made.
        song.low(0x43, 0)
            .key_on(0)
            .wait(TICK)
            .low(0x43, 2)
            .wait(TICK / 2)
            .key_off(0)
            .wait(TICK * 4);
        // And one that ends before any step.
        song.low(0x43, 0)
            .key_on(0)
            .wait(TICK / 2)
            .key_off(0)
            .wait(TICK);
        let set = song.extract();
        let motion = analyse(&set);
        let found = motion.patches[0].patch_macro.as_ref().expect("a macro");
        assert_eq!(found.steps.len(), 3);
        assert_eq!(found.carriers, 5);
        assert_eq!(motion.patches[0].loose_notes, 0);
    }

    #[test]
    fn the_same_gesture_at_a_different_depth_each_time_is_performance() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        for depth in 1..=4 {
            enveloped_note(&mut song, 0, depth, 6);
        }
        let set = song.extract();
        let motion = analyse(&set);
        assert_eq!(motion.patches[0].patch_macro, None);
        assert_eq!(motion.patches[0].loose_notes, 4);
        assert_eq!(motion.carries, [false; 4]);
    }

    /// Two long notes agree on a step and then part ways; every other note is
    /// too short to reach it. Step by step that is a consensus, but no note
    /// makes those steps *as a macro* -- and a macro carried only by notes that
    /// never get as far as its first step is no macro.
    #[test]
    fn a_step_only_short_notes_would_carry_is_not_a_macro() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        for _ in 0..20 {
            song.low(0x43, 0).key_on(0).wait(TICK).key_off(0).wait(TICK);
        }
        for own in [9, 14] {
            song.low(0x43, 0).key_on(0).wait(TICK * 5);
            // The same step on both...
            song.low(0x43, 4).wait(TICK);
            // ...then one of their own.
            song.low(0x43, own).wait(TICK * 3);
            song.key_off(0).wait(TICK);
        }
        let set = song.extract();
        assert_eq!(set.patches.len(), 1);
        let motion = analyse(&set);
        assert_eq!(motion.patches[0].patch_macro, None);
        assert_eq!(motion.patches[0].loose_notes, 2);
        assert!(motion.carries.iter().all(|&carries| !carries));
    }

    #[test]
    fn what_one_note_does_is_not_a_macro() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        enveloped_note(&mut song, 0, 2, 6);
        let set = song.extract();
        let motion = analyse(&set);
        assert_eq!(motion.patches[0].patch_macro, None);
        assert_eq!(motion.patches[0].loose_notes, 1);
    }

    /// Nine notes with the envelope and one with a fade of its own: still a
    /// macro, with one loose note.
    #[test]
    fn one_dissenter_in_ten_does_not_unmake_a_macro() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        for _ in 0..9 {
            enveloped_note(&mut song, 0, 2, 6);
        }
        enveloped_note(&mut song, 0, 5, 6);
        let set = song.extract();
        let motion = analyse(&set);
        let found = motion.patches[0].patch_macro.as_ref().expect("a macro");
        assert_eq!(found.carriers, 9);
        assert_eq!(motion.patches[0].loose_notes, 1);
        assert_eq!(motion.carries.iter().filter(|&&c| c).count(), 9);
        assert!(!motion.carries[9]);
        assert_eq!(carriers_of(&set, &motion, 0).count(), 9);
    }

    /// A waveform flipped after the attack, on every note: a macro of an
    /// absolute value on a field that is not a level.
    #[test]
    fn a_field_that_is_not_a_level_keeps_its_value() {
        let mut carrier = PIANO_CAR;
        carrier[4] = 0x01;
        let mut song = Song::new(OplType::Opl2);
        song.low(0x01, 0x20).load(0, PIANO_MOD, carrier, 0x08);
        for _ in 0..3 {
            song.low(0xE3, 0x01)
                .key_on(0)
                .wait(TICK)
                // The driver runs every tick, whether or not it has news: this
                // rewrites the pitch it already has.
                .low(0xA0, 0x98)
                .wait(TICK)
                .low(0xE3, 0x03)
                .wait(TICK * 6)
                .key_off(0)
                .wait(TICK * 2);
        }
        let set = song.extract();
        let motion = analyse(&set);
        let found = motion.patches[0].patch_macro.as_ref().expect("a macro");
        let step = found.steps[0];
        assert_eq!(found.steps.len(), 1);
        assert_eq!(step.tick, 2);
        assert_eq!(step.field, op(1, OpField::Waveform));
        assert_eq!(step.value, 3);
        assert!(!step.is_relative());
        assert_eq!(step.value_for([0, 40, 0, 0]), 3);
        // A level step, by contrast, is placed from the note's own level, and
        // stops at the end of the range.
        assert_eq!(level_step(1, 4).value_for([0, 40, 0, 0]), 44);
        assert_eq!(level_step(1, 30).value_for([0, 40, 0, 0]), 63);
        assert_eq!(level_step(1, -50).value_for([0, 40, 0, 0]), 0);
    }

    /// A capture times a 70 Hz driver in whole milliseconds, so its ticks are
    /// 617 and 661 samples by turns. The steps still land on the same ticks.
    #[test]
    fn jittered_ticks_still_line_the_notes_up() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        let mut odd = false;
        let mut tick = |song: &mut Song| {
            odd = !odd;
            song.wait(if odd { 617 } else { 661 });
        };
        for note in 0..4 {
            song.low(0x43, 0).key_on(0);
            for step in 1..=3u8 {
                tick(&mut song);
                song.low(0x43, step * 2);
            }
            // A different number of ticks each time, so the notes start on
            // different phases of the jitter.
            for _ in 0..5 + note {
                tick(&mut song);
            }
            song.key_off(0);
            tick(&mut song);
        }
        let set = song.extract();
        // Between the two: eight of the short ticks and seven of the long were
        // each followed by a write.
        assert_eq!(set.tick_samples, 638);
        let motion = analyse(&set);
        let found = motion.patches[0].patch_macro.as_ref().expect("a macro");
        assert_eq!(
            found.steps,
            [level_step(1, 2), level_step(2, 4), level_step(3, 6)]
        );
        assert_eq!(found.carriers, 4);
    }

    #[test]
    fn a_frequency_number_swinging_each_tick_is_a_vibrato() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08);
        for _ in 0..2 {
            song.key_on(0).wait(TICK * 4);
            // After a delay: up two, back, down two, back -- a four-tick cycle.
            for cycle in 0..6 {
                let _ = cycle;
                for fnum in [0x9A, 0x98, 0x96, 0x98] {
                    song.low(0xA0, fnum).wait(TICK);
                }
            }
            song.key_off(0).wait(TICK * 4);
        }
        let set = song.extract();
        let motion = analyse(&set);
        assert_eq!(
            motion.patches[0].lfos,
            [SoftLfo {
                kind: LfoKind::Vibrato,
                notes: 2,
                depth: 4,
                period_ticks: 4,
            }]
        );
        // Pitch is not a field of the patch: no macro, nothing loose.
        assert_eq!(motion.patches[0].patch_macro, None);
        assert_eq!(motion.patches[0].loose_notes, 0);
        assert_eq!(motion.ticks_to_ms(4), 67);
    }

    #[test]
    fn a_slide_is_not_a_vibrato() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08).key_on(0);
        for step in 1..=24u8 {
            song.wait(TICK).low(0xA0, 0x98 + step);
        }
        song.wait(TICK).key_off(0).wait(TICK);
        let set = song.extract();
        assert_eq!(set.notes[0].pitch_events.len(), 24);
        assert!(analyse(&set).patches[0].lfos.is_empty());
    }

    #[test]
    fn a_level_swinging_each_tick_is_a_tremolo() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08).key_on(0);
        for _ in 0..8 {
            for level in [6, 8, 6, 4] {
                song.wait(TICK).low(0x43, level);
            }
        }
        song.wait(TICK).key_off(0).wait(TICK);
        let set = song.extract();
        let motion = analyse(&set);
        assert_eq!(
            motion.patches[0].lfos,
            [SoftLfo {
                kind: LfoKind::Tremolo,
                notes: 1,
                depth: 4,
                period_ticks: 4,
            }]
        );
    }

    #[test]
    fn periodicity_wants_two_whole_periods_of_something_that_moves() {
        assert_eq!(periodicity(&[5; 40]), None, "constant");
        assert_eq!(periodicity(&[1, 2, 3, 4, 5, 6, 7, 8]), None, "a ramp");
        assert_eq!(periodicity(&[0, 0, 0, 9, 9, 9, 9, 9]), None, "one step");
        // A long hold before the wobble does not hide it.
        let mut held_then_wobbling = vec![3; 40];
        held_then_wobbling.extend([5, 3, 1, 3].repeat(4));
        assert_eq!(periodicity(&held_then_wobbling), Some((4, 4)));
        // Exactly two periods of three.
        assert_eq!(periodicity(&[1, 2, 3, 1, 2, 3]), Some((3, 2)));
        // One and a half is not enough.
        assert_eq!(periodicity(&[1, 2, 3, 1, 2]), None);
        // It may start late and stop early.
        assert_eq!(
            periodicity(&[7, 7, 7, 1, 4, 1, 4, 1, 4, 9, 9]),
            Some((2, 3))
        );
    }

    #[test]
    fn a_song_with_nothing_moving_has_nothing_to_report() {
        let mut song = Song::new(OplType::Opl2);
        song.load(0, PIANO_MOD, PIANO_CAR, 0x08)
            .note(0, 1000)
            .note(0, 1000);
        let motion = analyse(&song.extract());
        assert!(motion.patches[0].is_still());
        assert_eq!(motion.carries, [false, false]);
    }
}
