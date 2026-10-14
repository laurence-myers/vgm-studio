//! Runs the OPL instrument extractor over every OPL file in the corpus.
//!
//! Two things are being watched. That no real file panics the walker -- rips do
//! things no hand-built stream thinks of -- and that the patch counts stay
//! sane: the failure this design exists to avoid is the "82 instruments from
//! one song" explosion that comes of treating volume as timbre, and the printed
//! distribution is where that would show.
//!
//! ```text
//! VGMSTUDIO_VGMRIPS_CORPUS=F:/GameMusic/VGM/VGMRips_all_of_them_2025-10-17 \
//!     cargo test -p vgms-app --release --test instrument_corpus -- --ignored --nocapture
//! ```

use vgms_app::corpus::{self, ChipIndex};
use vgms_core::opl_patch::macros::{self, LfoKind};
use vgms_core::opl_patch::rewrite;
use vgms_core::opl_patch::{ExtractOptions, OpField, PatchField, PatchSet, extract_vgm};
use vgms_core::vgm::ChipKind;

/// What a rewrite must leave alone: the same notes, at the same times, on the
/// same channels, at the same pitches.
fn note_shape(set: &PatchSet) -> Vec<(u64, Option<u64>, usize, u16, u8)> {
    set.notes
        .iter()
        .map(|note| {
            (
                note.start_samples,
                note.end_samples,
                note.channel.flat(),
                note.pitch.fnum,
                note.pitch.block,
            )
        })
        .collect()
}

/// Where `restored` first departs from `original`, row by row, with the edited
/// stream's row between them: what a failed round trip needs said about it.
fn first_difference(
    original: &vgms_core::VgmFile,
    edited: &vgms_core::VgmFile,
    restored: &vgms_core::VgmFile,
) -> String {
    let (a, b, c) = (
        original.stream().unwrap(),
        edited.stream().unwrap(),
        restored.stream().unwrap(),
    );
    let Some(row) = (0..a.len().max(c.len())).find(|&row| a.raw_command(row) != c.raw_command(row))
    else {
        return "the rows agree; only the stream's tail differs".to_owned();
    };
    let mut text = format!("first difference at row {row}:\n");
    for at in row.saturating_sub(3)..(row + 4).min(a.len()) {
        text.push_str(&format!(
            "  {at:>7}  original {:02X?}  edited {:02X?}  restored {:02X?}\n",
            a.raw_command(at).unwrap_or(&[]),
            b.raw_command(at).unwrap_or(&[]),
            c.raw_command(at).unwrap_or(&[]),
        ));
    }
    text
}

/// Edits the first step of the first macro in `file` and edits it back,
/// checking the notes survive and -- where nothing was clamped and the macro
/// is still the same macro afterwards -- that the stream returns exactly.
/// Returns whether the song had a macro to try it on.
fn macro_round_trip(file: &vgms_core::VgmFile, set: &PatchSet, path: &std::path::Path) -> bool {
    let motion = macros::analyse(set);
    let Some((patch, found)) = motion
        .patches
        .iter()
        .enumerate()
        .find_map(|(patch, moves)| Some((patch, moves.patch_macro.as_ref()?)))
    else {
        return false;
    };
    let was = found.steps[0].value;
    // One step either way that stays inside the field.
    let value = if found.steps[0].is_relative() || was == 0 {
        was + 1
    } else {
        was - 1
    };
    let edit = rewrite::MacroEdit {
        patch,
        step: 0,
        value,
    };
    let (edited, forward) = rewrite::apply_with_macros(file, set, &[], &[edit])
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    // Something changes -- unless the step was already at the end of the
    // field's range on every note (a fade to silence cannot go one quieter),
    // which the rewrite reports as clamped.
    assert!(
        forward.rewritten > 0 || forward.clamped > 0,
        "{}: {forward:?}",
        path.display()
    );
    let reread = extract_vgm(&edited, set.options).expect("still an OPL song");
    assert_eq!(note_shape(&reread), note_shape(set), "{}", path.display());

    // Only where the edit left the same patches with the same macro shape is
    // there a step to edit back.
    let after = macros::analyse(&reread);
    let same_shape = reread.patches.len() == set.patches.len()
        && after.patches[patch]
            .patch_macro
            .as_ref()
            .is_some_and(|now| {
                now.steps.len() == found.steps.len()
                    && now.carriers == found.carriers
                    && now.steps[0].tick == found.steps[0].tick
                    && now.steps[0].field == found.steps[0].field
                    && now.steps[0].value == value
            });
    if same_shape {
        let back = rewrite::MacroEdit {
            patch,
            step: 0,
            value: was,
        };
        let (restored, undone) = rewrite::apply_with_macros(&edited, &reread, &[], &[back])
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        if forward.clamped == 0 && undone.clamped == 0 && forward.injected == 0 {
            assert!(
                restored.stream().unwrap().raw() == file.stream().unwrap().raw(),
                "{}: editing a macro step back did not restore the stream ({forward:?}, {undone:?})\n{}",
                path.display(),
                first_difference(file, &edited, &restored)
            );
        }
    }
    true
}

/// Edits the first instrument of `file` and edits it back, checking that the
/// notes survive both and that the song returns. Returns whether the rewrite
/// had to add writes (a driver that shares registers between instruments).
fn edit_round_trip(file: &vgms_core::VgmFile, set: &PatchSet, path: &std::path::Path) -> bool {
    let before = set.patches[0].patch;
    // The voice's last operator is always a carrier; nudge its attack.
    let field = PatchField::Op {
        op: (before.kind.operator_count() - 1) as u8,
        field: OpField::Attack,
    };
    let mut after = before;
    after.set(
        field,
        if before.get(field) == 15 {
            14
        } else {
            before.get(field) + 1
        },
    );

    let (edited, forward) = rewrite::apply(file, set, &[(0, after)])
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let reread = extract_vgm(&edited, set.options).expect("still an OPL song");
    assert_eq!(note_shape(&reread), note_shape(set), "{}", path.display());
    assert_eq!(
        edited.stream().unwrap().total_samples(),
        file.stream().unwrap().total_samples(),
        "{}",
        path.display()
    );

    // Find the edited patch in the reread set: it need not be the first any
    // more if the edit made it the same as another.
    let first = reread.notes[set.patches[0].first_note].patch;
    assert_eq!(reread.patches[first].patch.get(field), after.get(field));
    let mut restore = reread.patches[first].patch;
    restore.set(field, before.get(field));
    let (restored, back) = rewrite::apply(&edited, &reread, &[(first, restore)])
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let added = forward.injected > 0 || back.injected > 0;
    // Where nothing was added or clamped, and the edit did not fold two
    // instruments into one, editing back is the original stream exactly.
    // (`assert!`, not `assert_eq!`: a failure must not print two whole songs.)
    let clamped = forward.clamped > 0 || back.clamped > 0;
    if !added && !clamped && reread.patches.len() == set.patches.len() {
        assert!(
            restored.stream().unwrap().raw() == file.stream().unwrap().raw(),
            "{}: editing back did not restore the stream ({forward:?}, {back:?})\n{}",
            path.display(),
            first_difference(file, &edited, &restored)
        );
    }
    added
}

#[test]
#[ignore = "needs VGMSTUDIO_VGMRIPS_CORPUS; run explicitly"]
fn every_opl_file_in_the_corpus_extracts() {
    let Some(root) = corpus::corpus_root() else {
        eprintln!(
            "{} not set (or not a directory); skipping",
            corpus::CORPUS_ENV
        );
        return;
    };
    let index = ChipIndex::open_or_build(&root, &corpus::cache_path(&root));

    for chip in [ChipKind::Ym3812, ChipKind::Ymf262] {
        let mut files = 0usize;
        let mut not_opl = 0usize;
        let mut notes = 0usize;
        let mut counts: Vec<(usize, usize, std::path::PathBuf)> = Vec::new();
        let mut merged_total = 0usize;
        let mut with_families = 0usize;
        let mut with_mutations = 0usize;
        let (mut with_macros, mut macros, mut with_vibrato, mut with_tremolo) = (0, 0, 0, 0);
        let mut edited = 0usize;
        let mut edits_that_added = 0usize;
        let (mut macro_tries, mut macros_edited) = (0usize, 0usize);
        for relative in index.files(chip) {
            let path = root.join(relative);
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let name = relative
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let Ok(file) = vgms_core::vgm::file::read(&name, &bytes) else {
                continue;
            };
            // A rip that also writes another chip is not an OPL document.
            let Some(set) = extract_vgm(&file, ExtractOptions::default()) else {
                not_opl += 1;
                continue;
            };
            files += 1;
            notes += set.notes.len();
            counts.push((set.patches.len(), set.notes.len(), relative.clone()));
            with_families += usize::from(!set.families.is_empty());
            with_mutations += usize::from(
                set.patches
                    .iter()
                    .any(|entry| !entry.mutated_fields.is_empty()),
            );

            // Every note belongs to a patch, and every patch to its notes.
            let counted: usize = set.patches.iter().map(|entry| entry.note_count).sum();
            assert_eq!(counted, set.notes.len(), "{}", path.display());

            // What the instruments do after the key-on. A macro's carriers are
            // notes of its own patch, and never more than it has.
            let motion = macros::analyse(&set);
            let found = motion
                .patches
                .iter()
                .filter(|moves| moves.patch_macro.is_some())
                .count();
            macros += found;
            with_macros += usize::from(found > 0);
            let has = |kind: LfoKind| {
                motion
                    .patches
                    .iter()
                    .any(|moves| moves.lfos.iter().any(|lfo| lfo.kind == kind))
            };
            with_vibrato += usize::from(has(LfoKind::Vibrato));
            with_tremolo += usize::from(has(LfoKind::Tremolo));
            for (entry, moves) in set.patches.iter().zip(&motion.patches) {
                if let Some(found) = &moves.patch_macro {
                    assert!(found.carriers <= entry.note_count, "{}", path.display());
                    assert!(!found.steps.is_empty(), "{}", path.display());
                }
            }

            let merged = extract_vgm(
                &file,
                ExtractOptions {
                    merge_modulator_level: true,
                },
            )
            .expect("the same file is still OPL");
            assert!(
                merged.patches.len() <= set.patches.len(),
                "{}",
                path.display()
            );
            merged_total += merged.patches.len();

            // An edit that changes nothing changes nothing.
            let (same, report) = rewrite::apply(&file, &set, &[])
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            assert_eq!(report, rewrite::RewriteReport::default());
            assert!(same == file, "{}", path.display());

            // A real edit and its undoing, on a strided sample.
            if files.is_multiple_of(5) && !set.is_empty() {
                edited += 1;
                edits_that_added += usize::from(edit_round_trip(&file, &set, &path));
            }
            // And a macro step, wherever there is one.
            if found > 0 && macro_tries.is_multiple_of(3) {
                macros_edited += usize::from(macro_round_trip(&file, &set, &path));
            }
            macro_tries += usize::from(found > 0);
        }
        if files == 0 {
            println!("{:<8} no OPL-only corpus files", chip.name());
            continue;
        }
        counts.sort();
        let total: usize = counts.iter().map(|(patches, _, _)| patches).sum();
        let median = counts[counts.len() / 2].0;
        println!(
            "{:<8} {files} files ({not_opl} multi-chip skipped), {notes} notes, {total} patches",
            chip.name(),
        );
        println!(
            "         per file: median {median}, mean {:.1}, max {}; {merged_total} with modulator level merged",
            total as f64 / files as f64,
            counts[counts.len() - 1].0,
        );
        println!(
            "         {with_families} files with a modulator-level family, {with_mutations} with a mid-note mutation"
        );
        println!(
            "         {with_macros} files with a macro ({macros} macros), {with_vibrato} with a software vibrato, {with_tremolo} with a software tremolo"
        );
        println!(
            "         {edited} files edited and restored; {edits_that_added} needed writes added (instruments sharing registers)"
        );
        println!("         {macros_edited} files had a macro step edited and restored");
        println!("         the ten with the most patches:");
        for (patches, notes, path) in counts.iter().rev().take(10) {
            println!(
                "           {patches:>4} patches / {notes:>6} notes  {}",
                path.display()
            );
        }
    }
}
