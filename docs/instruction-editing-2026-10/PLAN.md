# Instruction editing: edit, add, and note cut-offs

Status: **built** (2026-10-14, branch `instruction-editing-2026-10`,
`1bc13b6..`), with the owner's answers to the questions at the end applied:
no DRO, no hard cut, waits editable now, the keys as proposed. What building
it changed is under [Outcome](#outcome); the decisions below are the plan as
written. Follows the OPL instruments work (`docs/opl-instruments-2026-10/`),
merged to `main` at `865bcae`.

## What it is for

The instruction table can delete rows, crop, optimise and rewrite whole
instruments, but it cannot change one row or add one. Three features close
that gap:

1. **Edit an instruction**: change one row's register, value or chip port.
2. **Add an instruction**: insert a register write for a chip the file already
   declares.
3. **Insert note cut-offs**: at one point in the song, key off every voice
   that is sounding there.

Only OPL2 (YM3812) and OPL3 (YMF262) are covered at first. The design keeps the
chip-specific parts behind one seam (decision 2) so the other VGM chips can be
added later, one chip at a time, without touching the editor or the undo code.

## Decisions

1. **VGM documents only.** All three features work on `Editor::vgm`, and they
   are disabled for a DRO and for an `Opaque` (unwalkable) body. A DRO cannot
   take an added write cheaply: v2 spells registers through a codemap of at
   most 128 entries, and v1 has its own escaping (GAP-H5). The instruments
   rewrite turns a DRO into a VGM when it edits one. Doing that for a one-byte
   edit would surprise the user. A disabled item's hover text says "Convert to
   VGM first". *(Owner to confirm: see [Questions](#questions-for-the-owner).)*

2. **One chip seam: `vgms_core::vgm::edit`.** A new module holds everything
   chip-specific behind a small table keyed by `ChipKind`:
   - `editable_targets(header) -> Vec<ChipTarget>`: the chips, instances and
     ports the file declares *and* this module can encode. This list is
     what makes the rule "only a chip already in the file" true. For now:
     YM3812 (#1, and #2 when the header says dual) and YMF262 (ports 0 and 1;
     #2 when dual).
   - `encode_write(target, addr, data) -> Option<[u8; N]>`: the inverse of
     `stream::decode` for those chips (`0x5A`/`0xAA`, `0x5E`/`0x5F`/`0xAE`/`0xAF`).
     Its round-trip test is `decode(encode(x)) == x` for every target.
   - `address_range(target)` and `value_range(target)`: the limits the dialog
     checks input against (OPL: 8-bit register, 8-bit value).
   - `cut_offs(target, state) -> Vec<(addr, data)>`: decision 6.

   Adding a chip later means filling in its row and nothing else. A chip
   whose row is empty is simply not offered.

3. **Edits are byte splices, undone by deltas, never by copying the file.** One
   new undo command, `SpliceCommands`, covers all three features. It is a list
   of `(index, removed bytes, inserted bytes)` plus the header fields it moved
   (loop offset, loop samples, total samples), captured on `apply` and restored
   exactly on `revert`, as `DeleteCommands` already does. `ReplaceVgm` is
   not used: it copies the whole file per edit (20 MiB for a dense rip), and
   the existing comment on it rules that out for small edits.
   - `VgmFile::splice(edits)` is the one entry point that changes the stream.
     It slides the loop point and the deliberate short loop end, then calls
     the existing `repatch_header` and `refresh_opl`.
   - **Where the loop goes.** The loop point stays on the command it was on.
     A row inserted *at* the loop index therefore goes before it, outside the
     loop. `Insert` puts the new row above the selection; `Shift+Insert` puts
     it below. Both are offered so a write can go in either side of the loop
     point. The same rule applies to the short loop end.

4. **Editing a row changes it in place.** For the OPL rows, register, value
   and port are all fixed-length (3 bytes), so an edit swaps bytes and no
   offset moves. It still goes through `splice` (a one-row remove and insert),
   so there is only one code path. A row that is not a write to an editable
   target cannot be edited: a wait, a data block, or a write to another chip.
   - **Waits are not in the first cut.** Editing a wait changes the timeline,
     the loop length and possibly the encoding width (`0x7n` to `0x61 nnnn`).
     `splice` can do it, but the dialog, the waveform cache and the markers
     need more care. It is listed as a follow-up and is chip-agnostic, so it
     may be worth doing before more chips. *(Owner to confirm.)*

5. **Adding a row adds a write, never a wait, at first.** The new row is a
   register write to one of `editable_targets`. Inserted between two rows
   that have no wait between them, it does not move time. It **is** heard a
   little: the OPL cores pace their writes, so every write after it moves by
   one write period (see the rewrite module's note and
   `optimizer-write-pacing`). The dialog does not need to say so.

6. **A cut-off is a key-off for every voice sounding at that row, and nothing
   for voices that are silent.** The register state at the row comes from
   `ChipState::fold(stream, row)` (state before the row). For each OPL target:
   - Melodic channels: every `0xB0+ch` whose key-on bit (`0x20`) is set gets
     the same value with that bit clear. F-number and block are kept, so the
     release does not change pitch. On OPL3 that is 9 channels per port. A
     4-op pair keys on through its first channel, and that channel is
     covered by the same rule.
   - Rhythm mode: if `0xBD` has the rhythm bit (`0x20`) set and any drum bit
     (`0x1F`) set, one write of `0xBD` with the drum bits clear. The depth
     bits and the rhythm bit are kept.
   - Writes are emitted in channel order, port 0 before port 1, chip #1 before
     chip #2. A row where nothing sounds produces no writes and no undo entry.
     The status line reports it ("No voices sounding here").
   - **What a key-off does not do.** It starts each voice's release. A long
     release rings on, so it is a *note-off*, not silence. A hard cut is
     decision 7.
   - The state used is the state on the **first pass** through the row. A cut
     inside the loop body runs on every pass. On a later pass it keys off
     whatever is sounding then, which is what a key-off write does anyway.
   - Prior art: `opl_patch::live::LiveVoices::release_all` already builds
     these writes for the typing keyboard's own voices, and `slots` has the
     constants (`KEY_ON`, `KEY_ON_BIT`, `RHYTHM_BIT`). The cut-off reads the
     *song's* state instead of a voice table, so it shares the constants, not
     the code.

7. **A hard cut (fast release) is optional: stage 5.** "Cut" can mean instant
   silence. The fix is to set each sounding operator's release rate to 15
   (`0x80+slot`, low nibble) along with the key-off. The difficulty is putting
   the release rate back:
   - Before the **next key-on of that channel**, in playing order, re-write
     every `0x80` register the cut changed, with the value the original stream
     had **at that point**. Then the restore is a no-op on any pass where the
     cut did not run before it, and a correction on any pass where it did.
     This is the loop-point reasoning the rewrite module already uses.
   - If the channel never keys on again, nothing is restored. If the stream
     rewrites that `0x80` itself before the next key-on, nothing is restored
     either.
   - If the next key-on comes after the loop wraps, the restore goes before
     the first key-on of that channel in the loop body.

   It is a separate stage because it adds writes away from the chosen row.
   *(Owner to confirm whether it is wanted.)*

8. **Where the UI goes.**
   - **Edit Instruction** (`Enter`, or double-click a row) opens a small modal.
     It has a chip/port drop-down (the row's own, changeable among
     `editable_targets`), a hex register field and a hex value field. Below
     them is a live preview of the Description column the row would show,
     taken from the same `chip_docs` text as the table, so the effect of a
     value is visible before it is applied. OK applies one splice, and Cancel
     changes nothing. Only a single selected row can be edited.
   - **Insert Instruction** (`Insert` above the selection, `Shift+Insert`
     below; with no selection, before the end-of-data marker) opens the same
     modal with empty fields. The chip drop-down holds only the file's
     editable targets.
   - **Insert Note Cut-offs** (Edit menu, `Ctrl+K`): no dialog. It cuts at the
     first selected row (or before the end-of-data marker with no selection)
     and selects the rows it added.
   - All three appear in the Edit menu, greyed out with a reason where they do
     not apply. The bindings go into `menus::ALL_SHORTCUTS` and the Help
     dialog's tables in the same commit (the Help guard test fails otherwise).
   - UI text follows the owner's rule: one short sentence per line, and no
     text that repeats what a label already says.

9. **After an edit:** `bump_revision` (the audio snapshot, waveform and
   instruments cache key on it). The markers and selection slide by a new
   `after_insert` that mirrors `after_delete`. An in-place edit keeps the
   selection on the edited row. An insert selects the inserted rows. The fold
   map rebuilds on the length change, as it does now.

## Steps (one commit each, gates per `project-workflow`)

1. **`VgmFile::splice` + `SpliceCommands`** (core). It handles removals and
   insertions in one pass, and slides the loop and short loop end by
   decision 3's rule. Header repatch and `refresh_opl` stay in the existing
   functions. No UI yet.
2. **`vgm::edit` seam for YM3812/YMF262**: `editable_targets` and
   `encode_write`, with the decode round trip. Single, dual and OPL3 headers.
3. **Editor + UI: Edit Instruction.** `Editor::edit_row`, the modal, `Enter`,
   double-click, the menu item and Help rows, plus a snapshot.
4. **Editor + UI: Insert Instruction.** `Editor::insert_row(above|below)`,
   `Insert` and `Shift+Insert`, the same modal in new-row mode,
   `Markers/Selection::after_insert`.
5. **Insert Note Cut-offs (key-off).** `edit::cut_offs` for OPL,
   `Editor::insert_cut_offs`, the menu item and `Ctrl+K`.
6. *(Optional, decision 7)* **Hard cut**: release rate plus the restore before
   the next key-on.
7. **Docs**: the outcome section of this plan, the Help text and
   `DEVELOPMENT.md` if it lists editor features.

A CLI subcommand (`vgmstudio cutoff FILE --at <ms|row>`) could reuse step 5
with no new core code. It is left out unless asked for.

## Tests

- **Splice (core):**
  - An in-place edit changes exactly three bytes.
  - Insert then undo, and edit then undo, give the original file back byte
    for byte (header included).
  - Redo gives the edited file back exactly.
  - A row inserted at the loop index lands outside the loop. Loop samples and
    total samples are unchanged by a write.
  - A short loop end survives an insert before it, inside the loop, and after
    it.
  - `is_opl` stays true after an OPL write is inserted into an OPL file.
- **Seam:**
  - `decode(encode_write(t, a, d)) == Write { t, a, d }` for every editable
    target.
  - A YM3812 #2 target is offered only when the header declares dual. Port 1
    is offered only for YMF262.
  - A file with an SN76489 and a YM3812 offers only the YM3812.
- **Cut-offs:**
  - Three sounding channels give exactly three `0xB0+ch` writes, with the
    key bit clear and F-number/block kept.
  - Rhythm mode with two drums down gives one `0xBD` write.
  - OPL3 port-1 channels and dual-OPL2 chip #2 are covered.
  - Nothing sounding gives no writes and no undo entry.
  - Cross-check against the extractor: after a cut at row `r`, re-extraction
    finds no note with `index < r` whose `end_index` is `None` or `> r`.
    That is, every note sounding at `r` ends there.
  - **Rendered:** after the cut and the patch's release time, the frames
    after the cut are below a threshold, through `vgms_synth` on the
    test-song fixture. The hard cut (step 6) uses a short threshold window.
- **Hard cut:**
  - A song whose loop body re-keys the channel after the cut point gets the
    restore before that key-on. Rendering two passes of the loop matches the
    original on the second pass up to the cut.
  - Of the restore write and the stream's own `0x80` write, only one is
    emitted.
- **GUI (kittest):**
  - Enter opens the dialog on the selected row, and OK changes the row's
    cells.
  - Insert and Shift+Insert put the row on the right side of a selected loop
    start.
  - Ctrl+K adds rows and selects them, and undo removes them.
  - The items are disabled on a DRO, with their hover text.
  - The Help guard passes, and new snapshots exist for the modal (edit and new
    mode).
- **Corpus (ignored test):**
  - On a strided sample of OPL rips, a cut-off at the loop point and one at
    the end: the file reloads, walks, keeps its loop length, and undo restores
    it exactly.
  - Never `assert_eq!` two streams (print both on failure, as
    `instrument_corpus.rs` does).

## Follow-ups (not in this plan)

- **More chips.** Fill in `vgm::edit` rows chip by chip:
  - YM3526 and Y8950 are the same shape as OPL2 and almost free.
  - YM2413 has a key bit in `0x20+ch`. YM2612 keys off through `0x28`. SN76489
    and AY8910 have no key, so a cut-off sets volume to silent.
  - Chips with 16-bit addresses or data (`0xC0`-`0xC8`, `0xD6`) need
    `encode_write` to grow beyond three bytes, and PCM chips need a "stop
    channel" of their own.
  - Each chip's cut-off needs its own rendered test.
  - `vgms-synth/src/channel_gate.rs` already knows each chip's key or volume
    field, for muting. Read it for the facts. Do not depend on it from core:
    it filters playback, and it lives under that crate's clean-room rules.
- **Edit waits** (decision 4).
- **DRO documents** (decision 1): edit in place where the register is already
  in the v2 codemap. Insertion needs codemap growth or a convert.
- **Multi-row edit**: set one register's value on every selected row.
- **Field-level editing in the modal**: knobs and switches per bit field,
  driven by `chip_docs` field descriptions, instead of a hex value.

## Questions for the owner

1. DRO support: disable (planned) or convert to VGM on edit, as the
   instruments rewrite does? **Answer: no DRO support.**
2. Hard cut (step 6): wanted now, later, or not at all? **Answer: no.**
3. Wait editing: in this round, or after more chips? **Answer: this round.**
4. Key choice: `Enter` / `Insert` / `Shift+Insert` / `Ctrl+K`. All four are
   free today (checked in `menus.rs`). **Answer: fine** -- but see the
   Outcome: Shift+Insert could not be had.

## Outcome

Built as planned, steps 1-5 and 7 (step 6, the hard cut, was declined), one
commit each, plus one the owner asked for mid-build. What changed on the way:

- **Shift+Insert is Alt+Insert.** egui-winit turns Shift+Insert into a Paste
  event on Windows (`is_paste_command`) and never reports the key, so it
  would have done nothing on the owner's machine. Insert-below is Alt+Insert
  (`menus::INSERT_BELOW`, consumed with the modified shortcuts).
- **The loop rule is "joins the row beside it", not "outside".** Decision 3
  as written made it impossible to put a row at the very start of the loop.
  A row inserted exactly on a boundary now joins the row it was inserted next
  to (`vgm::edit::InsertSide`, `slide_boundary`): above the loop's first row,
  it is inside; below the row before it, outside. Same for the short loop end.
  - One limit is the format's: a short loop end is stored in *samples*, so it
    lands on the first row of its instant when re-read. Zero-time rows
    inserted right at such an end read back as outside it, whichever side
    they went in on. The editor's markers say what was asked until reload.
- **Waits are editable** (the owner's answer to question 3). A wait row's
  dialog takes samples, 0 to 65535, and shows the time; a wait is spelled in
  its shortest form (`0x70`-`0x7F`, `0x62`, `0x63`, else `0x61`). Inserting
  is still writes only.
- **DRO: hidden, not greyed.** The Edit menu hides format-specific items for
  the other format (its existing rule), so the three items do not appear for
  a DRO; the keys say "Instructions can be edited in a VGM only." instead.
  A VGM without an OPL2/OPL3 greys Insert and Cut-offs.
- **The seam's API** is `editable_targets`, `encode_write`, `encode_wait`,
  `write_limits` (in place of `address_range`/`value_range`), `is_editable`,
  `cut_offs(stream, header, row)` and, from the request below,
  `register_place` and `reaches_chip`. `StreamEdit` is a `Replace` of one row
  or an `Insert` of rows at one place, which is all three features need.
- **The register is described as it is typed** (owner's request, mid-build).
  The dialog names the register, the channel and operator it acts on, and its
  fields -- before a value is typed, with each field's value once one is --
  and a drop-down beside the register field lists every documented register
  of the chosen chip and port, by name and place. Addresses between operator
  slots are left out of it and, typed, are said to be ignored by the chip.
  The description is held at a fixed height so the dialog does not jump (it
  did, and moved its OK button from under a kittest click).
- **Tests**: as planned, with the rendered test in
  `crates/vgms-app/tests/cut_offs_audio.rs` (a fast-release tone cut after
  key-on is silent by 50 ms through the shipped cores) and the corpus test in
  `crates/vgms-app/tests/cut_offs_corpus.rs` (ignored; needs
  `VGMSTUDIO_VGMRIPS_CORPUS`).
- **Not verified by hand.** Nobody has used the dialog in the running app or
  listened to a cut-off; what is measured is the kittest GUI tests, the
  snapshots, and the two render/corpus tests above.

### Review round (adversarial review, owner said "verify and fix all")

14 findings, each reproduced by a failing test before its fix where it was
real, one commit each (`d93edc9..7293d62`):

- **Undo restored the whole header** (decision 3 said "header fields it
  moved"; the code snapshotted all of it), so undoing an edit took back a
  later, not-undoable metadata change. Now `VgmHeader::stream_fields`: the
  loop offset, loop length and total, stored values verbatim.
- **Undo/redo left the loop markers slid**; a region running to the end
  could end past the song after undoing an insert, and the loop never
  wrapped. The editor keeps the markers before and after each VGM history
  step (`vgm_markers`) and puts them back unless they were moved since; this
  fixes undoing a delete or crop too. The app re-arms the loop after undo.
- **A refused splice still became an undo step**, reported as done.
  `VgmFile::check_splice` is asked first now.
- **Edit could move a write to a chip the file lacks**; now only to its own
  chip or a declared one.
- **A splice re-derived the header's lengths from the stream**, so the
  corpus's two rips with a loop length a sample short had it "corrected" by
  inserting writes. A splice now moves the declared lengths by its own time
  and nothing else (Fix Header corrects headers). The corpus test is clean:
  800 rips, 700 cuts, 0 failures.
- A dual OPL2's second chip is channels 10-18 in the description, as in the
  mixer; a Ctrl+double-click no longer deselects the row it means to edit; an
  insert past the end says the row is gone; one shared hex-field reader; a
  dead accessor gone; the menu no longer builds a list per frame.
- **Not changed, with reasons:** a wait edited to 0 can leave a zero-length
  loop -- VGMPlay ignores one ("Ignored Zero-Sample-Loop!", in the binary)
  and our engine refuses to loop a region that renders nothing, and the
  delete path already does the same on purpose. An unwalkable VGM never
  loads as a document (`LoadFailure::Unwalkable`), so its status case cannot
  arise. chip_docs has no field-value decoding to reuse.

### Second review round (same day, "verify and fix all")

7 findings (`6afd501..9c7d59c`):

- **Undo still wrote stale loop fields** when a non-undoable change had moved
  them since. A VGM Metadata save that retargets the version grows the
  header and shifts the data later; undoing an earlier insert then restored
  a loop pointer between rows, and the loop was lost. Now the undo restores
  the fields verbatim only while the header still holds what the edit left
  (`StreamFields` on both sides); otherwise it slides the loop back and takes
  off the edit's own time (`move_header`). Delete's undo had the same flaw
  and gets the same treatment (`VgmFile::undelete`).
- **One header policy for every row edit:** delete now also moves the
  declared lengths by its own time instead of re-deriving them, as a splice
  does.
- Ctrl+K on a VGM with no OPL says the chip cannot be cut, not that nothing
  is sounding; Edit's chip refusal has its own wording; a held Enter no
  longer OKs the dialog it opened (egui marks a key still down as a repeat);
  Help says Insert with nothing selected goes at the end.
- **Measured, not changed:** `cut_offs` folds every chip's state, but its
  worst case over the 800-rip sample is 34-37 ms (release, 1.28M rows). The
  corpus run now prints it.

### Third review round (2026-10-15, "fix them all, then merge")

5 findings (`bd822c0..b530f95`):

- **Optimize, Crop, Delete Marked Region and Edit Instruments** undid by
  swapping the whole file back, so they too took back later metadata edits.
  `ReplaceVgm` now carries the current version (by retarget), loop counts,
  volume modifier and tag onto the file it swaps in when the file changed
  since its last swap (`VgmFile::carry_metadata_from`).
- Undoing a delete of the loop's own row, after a header change, put the
  loop one row late; Delete now records the loop's rows on both sides.
- A double-click is the edit gesture only on an editable row; elsewhere (any
  DRO row) it is two clicks, as before this work. The tests' double-click is
  now two clicks a frame apart, as a real one arrives.
- An OPL's port-0 register 0x04 is named for the timers alone in chip_docs
  (the picker had suggested an OPL2 has a four-operator mode).
- The header-changed undo paths are tested with a loop that stops short.
