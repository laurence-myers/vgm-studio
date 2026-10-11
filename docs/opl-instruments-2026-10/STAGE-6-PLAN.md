# OPL instruments, stage 6: macros and software LFOs

Status: **in progress** (2026-10-12). Stages 1-4 shipped on branch
`opl-instruments-2026-10` (`0c3055f..32c4318`); stage 5 (DX7) was cut by the
owner. This is the detail the original plan left as a sketch.

## What it is for

Stage 1 already records, per note, every field a song changes after the key-on
burst (`NoteInstance::automation`). Today that is only *reported* -- a "!" in
the table. But a change that every note of an instrument makes at the same
moment is not performance, it is part of the instrument: a software envelope
stepping the level, a waveform flipped after the attack, a modulator "wah".
Trackers call that a **macro**. Stage 6 finds them, lets them be edited, and
exports them to the one instrument format that can hold them.

It also names the two things a driver does to *every* note regardless of
instrument -- software vibrato and tremolo -- so they stop reading as noise.

## Decisions

1. **A macro is a consensus, with prefixes.** Per patch, a step `(tick, field,
   value)` is in the macro when at least 90 % of the notes *still sounding at
   that tick* make it (and at least two do -- one note cannot tell an
   instrument's habit from a performance). A note *carries* the macro when it
   makes exactly the macro's steps up to its own length and nothing else: a
   short note is a prefix, not a dissenter. A patch has a macro only when 90 %
   of its notes carry it. Everything else stays what it is now: per-note
   automation, listed, not editable.
2. **Level steps are relative.** A carrier's (or, with modulator level merged,
   any operator's) level step is stored as its distance from *that note's own*
   level, since the absolute value moves with velocity. Every other field is
   absolute. This needs each note's per-operator level at the snapshot, which
   the extractor now keeps (`NoteInstance::op_levels`).
3. **The tick is estimated, not assumed.** Macro steps are placed on the
   song's driver tick. A VGM logged at a frame rate has exact waits, but a
   DOSBox capture has millisecond delays that alternate (14 ms, 15 ms, ...), so
   "the dominant delay, to one sample" (the original wording) does not survive
   real files. The extractor histograms the gaps between write bursts, takes
   the *smallest popular* gap (at least 10 % as common as the commonest, and at
   least 2 ms), and averages the gaps near it. Offsets are rounded to that.
4. **Pitch is recorded, never rewritten.** F-number/block changes under a held
   key go on the note as `pitch_events` (melodic voices only). They feed
   vibrato detection and nothing else; the rewrite re-emits pitch verbatim, as
   it always has.
5. **A software LFO is exact periodicity.** On a note's pitch series
   (vibrato) and its first carrier's level series (tremolo), sampled per tick:
   the smallest period `p >= 2` for which the series repeats over at least two
   full periods and is not constant. Reported per patch as how many notes have
   it, and the typical depth and period. Display only.
6. **Macro editing changes values, not shape.** The dialog edits each step's
   value. Adding, removing or retiming steps would mean inserting writes at
   instants the stream has no row for (splitting waits); that is not attempted.
   The rewrite applies an edited step by replacing that field in the very write
   that made the step, on every note that carries the macro -- before the
   patch's own edit is applied to it, so the two compose.
7. **Export is Furnace's `.fui`.** No VST bank format carries macros; Furnace's
   instrument format does (per-operator macro blocks), and Furnace's OPL driver
   uses the same register bit layout. Layout source: `papers/newIns.md` and
   `src/engine/instrument.cpp` / `platform/opl.cpp` in tildearrow/furnace, read
   2026-10-12. The JSON-sidecar fallback is dropped: it would load nowhere.
   - Written as format version 219 (so no `Block` byte, which arrived in 224),
     instrument type 14 (OPL), features `NA`, `FM`, and where there is a macro
     `MA` (algorithm, feedback) and `O1`-`O4`.
   - Furnace runs macros at the song's tick rate, 60 Hz by default. Steps are
     resampled to 60 Hz, as absolute values (level = the patch's level plus the
     step's distance), at most 255 ticks.
   - Four-operator order in the file is chip operators 1, 3, 2, 4; the
     algorithm number is the first channel's connection bit plus twice the
     second's.
   - **Not verified in Furnace itself**, like the WOPL export. Single-operator
     rhythm drums are written as two-operator instruments with the drum in the
     slot position it has on the chip; that part is a guess.

## Steps (one commit each)

1. **Extractor**: `op_levels`, `pitch_events`, `PatchSet::tick_samples`. Same
   burst rules as field automation (a burst ending in the key-off is the next
   note's; a legato change takes its burst with it).
2. **`opl_patch/macros.rs`**: `analyse(&PatchSet) -> MotionSet` -- per patch
   the macro, the loose-note count and the LFO summaries; per note whether it
   carries. `vgmstudio instruments` prints them.
3. **Rewrite**: `rewrite::apply_with_macros(file, set, patch_edits,
   macro_edits)`; `apply` stays as the no-macro form.
4. **Dialog**: a Motion section under the operator grid -- the macro's steps
   with editable values, the LFO lines, the loose-note count. Apply sends
   macro edits with patch edits. New fixture and snapshot.
5. **`.fui` export**: `opl_patch/fui.rs`; a format choice beside the dialog's
   Export; `--format fui` on the CLI.

## Tests

- A level-stepping envelope on every note of a patch: one macro, no loose
  notes; short notes carry a prefix.
- The same envelope with a different depth per note: no macro, all loose.
- A step made by one note only is not a macro.
- F-number +-2 alternating each tick: vibrato, right period and depth; a
  one-way slide is not one.
- Editing step 3 rewrites exactly that write on every carrying note, the notes
  and every other patch survive, and editing back restores the stream.
- Stage 4's invariants unchanged (its tests, and the corpus round trip, still
  pass).
- `.fui`: a hand-assembled golden for a two-operator patch; operator order for
  four; a macro's block resampled to 60 Hz.
