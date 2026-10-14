//! Note cut-offs over real OPL rips: one at the loop point and one at the end
//! of a strided sample of every YM3812 and YMF262 file in the corpus.
//!
//! Each must leave a file that writes, reads back and walks, with its loop
//! point on the same row and its timing unchanged; re-extracted, no note
//! sounding at the cut may ring past it; and undoing it must give the file
//! back byte for byte.
//!
//! ```text
//! VGMSTUDIO_VGMRIPS_CORPUS=F:/GameMusic/VGM \
//!     cargo test -p vgms-app --release --test cut_offs_corpus -- --ignored --nocapture
//! ```

use vgms_app::corpus::{self, ChipIndex};
use vgms_core::opl_patch::{ExtractOptions, extract_vgm};
use vgms_core::undo::{SpliceCommands, UndoableCommand};
use vgms_core::vgm::edit::cut_offs;
use vgms_core::vgm::{ChipKind, InsertSide, StreamEdit, VgmFile};

/// Files sampled per chip.
const SAMPLE: usize = 400;
/// Semicolon-separated paths to check instead of the sample.
const FILES_ENV: &str = "VGMSTUDIO_CUT_OFFS_FILES";

/// The loop's length as the stream has it: from the loop point to the
/// deliberately short end, or to the end of the song.
fn loop_span(file: &VgmFile) -> Option<u64> {
    let stream = file.stream()?;
    let start = file.loop_index()?;
    let end = file
        .loop_end_index()
        .map_or(0, |end| stream.samples_from(end));
    Some(stream.samples_from(start) - end)
}

/// Cuts `file` at row `at` and checks the result. `None` when nothing was
/// sounding there; otherwise what went wrong, if anything.
fn check_cut(file: &VgmFile, at: usize) -> Option<Result<(), String>> {
    let stream = file.stream()?;
    let rows = cut_offs(stream, &file.header, at);
    if rows.is_empty() {
        return None;
    }
    let count = rows.len();
    let side = if at < stream.len() {
        InsertSide::Above
    } else {
        InsertSide::Below
    };
    let original = vgms_core::vgm::file::write(file).unwrap();
    let mut edited = file.clone();
    let mut command = SpliceCommands::new(
        "Insert Note Cut-offs",
        StreamEdit::Insert { at, rows, side },
    );
    command.apply(&mut edited);

    let mut check = || -> Result<(), String> {
        let bytes = vgms_core::vgm::file::write(&edited).map_err(|e| e.to_string())?;
        let reread = vgms_core::vgm::file::read(&file.name, &bytes).map_err(|e| e.to_string())?;
        let walked = reread.stream().ok_or("the edited file does not walk")?;
        if walked.len() != stream.len() + count {
            return Err(format!(
                "{} rows, not {}",
                walked.len(),
                stream.len() + count
            ));
        }
        if walked.total_samples() != stream.total_samples() {
            return Err("the song's length moved".to_owned());
        }
        if reread.loop_index() != file.loop_index() {
            return Err(format!(
                "the loop moved from {:?} to {:?}",
                file.loop_index(),
                reread.loop_index()
            ));
        }
        if reread.header.loop_samples() != file.header.loop_samples() && file.loop_index().is_some()
        {
            return Err(format!(
                "the loop's length moved: the header said {:?}, its stream {:?}, now {:?}",
                file.header.loop_samples(),
                loop_span(file),
                reread.header.loop_samples()
            ));
        }
        if let Some(set) = extract_vgm(&reread, ExtractOptions::default())
            && let Some(note) = set
                .notes
                .iter()
                .find(|note| note.index < at && note.end_index.is_none_or(|end| end >= at + count))
        {
            return Err(format!(
                "a note keyed at row {} rings past the cut ({:?})",
                note.index, note.end_index
            ));
        }
        command.revert(&mut edited);
        if vgms_core::vgm::file::write(&edited).unwrap() != original {
            return Err("undo did not restore the file".to_owned());
        }
        Ok(())
    };
    Some(check())
}

#[test]
#[ignore = "needs VGMSTUDIO_VGMRIPS_CORPUS; run explicitly"]
fn a_cut_off_at_the_loop_and_the_end_of_real_rips() {
    let Some(root) = corpus::corpus_root() else {
        eprintln!(
            "{} not set (or not a directory); skipping",
            corpus::CORPUS_ENV
        );
        return;
    };
    let mut failures = Vec::new();

    // Named files instead of the sample, to look again at what failed.
    let named: Vec<std::path::PathBuf> = std::env::var(FILES_ENV)
        .map(|list| list.split(';').map(std::path::PathBuf::from).collect())
        .unwrap_or_default();
    let batches: Vec<(&str, Vec<std::path::PathBuf>)> = if named.is_empty() {
        let index = ChipIndex::open_or_build(&root, &corpus::cache_path(&root));
        [ChipKind::Ym3812, ChipKind::Ymf262]
            .into_iter()
            .map(|chip| {
                let paths = index
                    .sample(chip, SAMPLE)
                    .into_iter()
                    .map(|relative| root.join(relative))
                    .collect();
                (chip.name(), paths)
            })
            .collect()
    } else {
        vec![(FILES_ENV, named)]
    };

    // The longest cut_offs took, and where: it runs on the UI thread.
    let mut slowest = (std::time::Duration::ZERO, String::new(), 0usize);
    for (label, paths) in batches {
        let (mut files, mut cuts, mut writes, mut silent) = (0usize, 0usize, 0usize, 0usize);
        for path in paths {
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let Ok(file) = vgms_core::vgm::file::read(&name, &bytes) else {
                continue;
            };
            let Some(stream) = file.stream() else {
                continue;
            };
            files += 1;
            for at in file.loop_index().into_iter().chain([stream.len()]) {
                let started = std::time::Instant::now();
                let made = cut_offs(stream, &file.header, at).len();
                let took = started.elapsed();
                if took > slowest.0 {
                    slowest = (took, path.display().to_string(), stream.len());
                }
                match check_cut(&file, at) {
                    None => silent += 1,
                    Some(outcome) => {
                        cuts += 1;
                        writes += made;
                        if let Err(why) = outcome {
                            failures.push(format!("{} at row {at}: {why}", path.display()));
                        }
                    }
                }
            }
        }
        println!(
            "{label}: {files} files, {cuts} cuts ({writes} key-off writes), {silent} places nothing sounded"
        );
    }

    println!(
        "slowest cut_offs: {:.1} ms on {} ({} rows)",
        slowest.0.as_secs_f64() * 1000.0,
        slowest.1,
        slowest.2
    );
    for failure in failures.iter().take(20) {
        println!("FAILED {failure}");
    }
    assert!(failures.is_empty(), "{} cut-offs failed", failures.len());
}
