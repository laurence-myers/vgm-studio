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
use vgms_core::opl_patch::{ExtractOptions, extract_vgm};
use vgms_core::vgm::ChipKind;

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
        println!("         the ten with the most patches:");
        for (patches, notes, path) in counts.iter().rev().take(10) {
            println!(
                "           {patches:>4} patches / {notes:>6} notes  {}",
                path.display()
            );
        }
    }
}
