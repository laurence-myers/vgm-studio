//! How far a file's measured peak moves between linear and sinc resampling --
//! the measurement behind the peak-measurement setting's default.
//!
//! A peak scan renders the song, and the resampler shapes the waveform it
//! finds the peak of, so the two modes disagree. This prices the disagreement
//! over a per-chip sample of the corpus: the gap itself, and how often a sinc
//! render would clip under the modifier each linear method suggests.
//!
//! The run that set `vgms_synth::HEADROOM_DB` to 2 dB (2026-10-11, six files
//! per chip, 48 kHz, 208 unclipped files): sinc peaked a median 0.19 dB above
//! linear, 0.99 dB at the 90th percentile and 1.97 dB at worst, and *below* it
//! in 32 files (by up to 1.01 dB). Under the modifier a plain linear
//! measurement suggests, a sinc render went over full scale in 124 files, by
//! up to 1.84 dB; with 2 dB of headroom, in none (the worst stopped 0.05 dB
//! short, so the margin covers that sample and no more). The SAA1099, YM2151, WonderSwan and X1-010 sat at the wide
//! end (medians of 0.8 to 1.1 dB); the YMF262, C352, ES5503, K054539 and
//! OKIM6295 stayed within 0.1 dB.
//!
//!   $env:VGMSTUDIO_VGMRIPS_CORPUS = 'F:/GameMusic/VGM/VGMRips_all_of_them_2025-10-17'
//!   cargo test -p vgms-app --release --test peak_resample_diff -- --ignored --nocapture
//!
//! `VGMSTUDIO_PEAK_SAMPLE` sets the files per chip (default 6, which took 25
//! minutes on eight cores: every file is rendered twice, in full), and
//! `VGMSTUDIO_PEAK_TABLE` names a file to write the per-file table to.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use vgms_app::corpus::{self, ChipIndex};
use vgms_core::config::AudioConfig;
use vgms_core::vgm::ChipKind;
use vgms_synth::resample::ResampleMode;
use vgms_synth::{HEADROOM_DB, Peak, PeakResampling};

/// One file, measured both ways.
struct Row {
    /// The chip whose sample this file was drawn for.
    sampled_for: ChipKind,
    /// Every chip the file names, `+`-joined.
    chips: String,
    path: PathBuf,
    linear: Peak,
    sinc: Peak,
}

impl Row {
    /// Whether both peaks are real numbers to compare: not silent, and neither
    /// pinned at full scale (where the true peak is unknown).
    fn comparable(&self) -> bool {
        self.linear.max_level > 0
            && self.sinc.max_level > 0
            && !self.linear.clipped
            && !self.sinc.clipped
    }

    /// Sinc's peak over linear's, in dB.
    fn gap_db(&self) -> f64 {
        db(f64::from(self.sinc.max_level) / f64::from(self.linear.max_level))
    }

    /// How far over full scale the sinc render lands under the modifier a
    /// linear measurement with `headroom_db` suggests (negative: room left).
    fn over_db(&self, headroom_db: f32) -> f64 {
        let measured = Peak {
            headroom_db,
            ..self.linear
        };
        let modifier = vgms_core::suggest_volume_modifier(measured.gain_level(), None);
        let boosted =
            f64::from(self.sinc.max_level) * f64::from(vgms_core::volume_modifier_factor(modifier));
        db(boosted / f64::from(Peak::FULL_SCALE))
    }
}

fn db(ratio: f64) -> f64 {
    20.0 * ratio.log10()
}

/// The value `fraction` of the way through `sorted`.
fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    let at = ((sorted.len() as f64 * fraction) as usize).min(sorted.len() - 1);
    sorted[at]
}

fn sorted(mut values: Vec<f64>) -> Vec<f64> {
    values.sort_by(f64::total_cmp);
    values
}

#[test]
#[ignore = "measurement, needs VGMSTUDIO_VGMRIPS_CORPUS; run explicitly"]
fn how_far_the_peak_moves_between_linear_and_sinc() {
    let Some(root) = corpus::corpus_root() else {
        eprintln!(
            "{} not set (or not a directory); skipping the peak comparison",
            corpus::CORPUS_ENV
        );
        return;
    };
    let per_chip: usize = std::env::var("VGMSTUDIO_PEAK_SAMPLE")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(6);
    let rate = AudioConfig::default().frequency;
    vgms_app::install_cores();
    let index = ChipIndex::open_or_build(&root, &corpus::cache_path(&root));

    // A stride across each chip's files, so one pack cannot stand for a chip.
    // A file naming several chips is measured once, for the first that drew it.
    let mut seen = BTreeSet::new();
    let mut jobs: Vec<(ChipKind, PathBuf)> = Vec::new();
    for (chip, _) in index.by_frequency() {
        if !vgms_synth::playability(&[chip]).can_play() {
            continue;
        }
        for path in index.sample(chip, per_chip) {
            if seen.insert(path.clone()) {
                jobs.push((chip, path));
            }
        }
    }
    println!("measuring {} files at {rate} Hz, twice each", jobs.len());

    // Each measurement is a full render and builds its own engine, so they
    // share out across the machine's cores.
    let next = AtomicUsize::new(0);
    let rows = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some((chip, path)) = jobs.get(at) else {
                        break;
                    };
                    let Ok(raw) = std::fs::read(path) else {
                        continue;
                    };
                    let Ok(file) = vgms_core::vgm::file::read("x.vgm", &raw) else {
                        continue;
                    };
                    let chips = file
                        .header
                        .chips()
                        .iter()
                        .map(|chip| format!("{:?}", chip.kind))
                        .collect::<Vec<_>>()
                        .join("+");
                    let file = Arc::new(file);
                    let measure = |choice: PeakResampling| {
                        vgms_synth::measure_vgm_peak(
                            Arc::clone(&file),
                            rate,
                            choice.method(ResampleMode::default()),
                        )
                    };
                    let row = Row {
                        sampled_for: *chip,
                        chips,
                        path: path.clone(),
                        linear: measure(PeakResampling::Linear),
                        sinc: measure(PeakResampling::Sinc),
                    };
                    rows.lock().unwrap().push(row);
                }
            });
        }
    });
    let mut rows = rows.into_inner().unwrap();
    rows.sort_by(|a, b| a.path.cmp(&b.path));
    assert!(!rows.is_empty(), "no corpus file could be measured");

    if let Some(table) = std::env::var_os("VGMSTUDIO_PEAK_TABLE") {
        let mut tsv = String::from(
            "sampled_for\tchips\tlinear\tsinc\tclipped\tsinc_minus_linear_db\tover_db\tover_db_with_headroom\tpath\n",
        );
        for row in &rows {
            tsv.push_str(&format!(
                "{:?}\t{}\t{}\t{}\t{}\t{:.3}\t{:.3}\t{:.3}\t{}\n",
                row.sampled_for,
                row.chips,
                row.linear.max_level,
                row.sinc.max_level,
                row.linear.clipped || row.sinc.clipped,
                row.gap_db(),
                row.over_db(0.0),
                row.over_db(HEADROOM_DB),
                row.path.strip_prefix(&root).unwrap_or(&row.path).display(),
            ));
        }
        std::fs::write(&table, tsv).expect("writing the per-file table");
        println!("per-file table: {}", PathBuf::from(table).display());
    }

    let comparable: Vec<&Row> = rows.iter().filter(|row| row.comparable()).collect();
    println!(
        "{} measured, {} comparable (the rest silent, or at full scale in either mode)",
        rows.len(),
        comparable.len()
    );
    if comparable.is_empty() {
        return;
    }

    let gaps = sorted(comparable.iter().map(|row| row.gap_db()).collect());
    println!(
        "sinc - linear, dB: min {:.2}, median {:.2}, p90 {:.2}, p95 {:.2}, max {:.2}",
        gaps[0],
        percentile(&gaps, 0.5),
        percentile(&gaps, 0.9),
        percentile(&gaps, 0.95),
        gaps[gaps.len() - 1]
    );
    println!(
        "sinc lower than linear in {} files",
        gaps.iter().filter(|gap| **gap < -0.005).count()
    );
    for (label, headroom_db) in [("linear", 0.0), ("linear + headroom", HEADROOM_DB)] {
        let over = sorted(
            comparable
                .iter()
                .map(|row| row.over_db(headroom_db))
                .collect(),
        );
        println!(
            "{label}: a sinc render goes over full scale in {} of {} files, worst {:+.2} dB",
            over.iter().filter(|over| **over > 0.0).count(),
            over.len(),
            over[over.len() - 1]
        );
    }

    let mut by_chip: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for row in &comparable {
        by_chip
            .entry(format!("{:?}", row.sampled_for))
            .or_default()
            .push(row.gap_db());
    }
    let mut chips: Vec<(String, Vec<f64>)> = by_chip
        .into_iter()
        .map(|(chip, gaps)| (chip, sorted(gaps)))
        .collect();
    chips.sort_by(|a, b| percentile(&b.1, 0.5).total_cmp(&percentile(&a.1, 0.5)));
    println!("per chip, sinc - linear dB (files, median, min, max):");
    for (chip, gaps) in chips {
        println!(
            "  {chip:<12} {:>2}  {:>6.2} {:>6.2} {:>6.2}",
            gaps.len(),
            percentile(&gaps, 0.5),
            gaps[0],
            gaps[gaps.len() - 1]
        );
    }
}
