//! `vgmstudio replaygain`: level a folder of VGMs as one album.
//!
//! The command-line twin of the pack view's Scan Volumes + Apply Suggested
//! Modifiers with album levelling on. Every `.vgm`/`.vgz` directly inside the
//! folder (not its subfolders) is rendered once to measure its peak -- the same
//! [`vgms_synth::measure_vgm_peak`] the pack scan uses, at the configured sample
//! rate -- and the loudest becomes the album peak. Each file's header Volume
//! Modifier is then set to the one factor that brings that album peak to full
//! scale ([`vgms_core::suggest_volume_modifier`] in album mode), so the tracks
//! keep their relative levels, as VGMRips packs expect.
//!
//! How the measuring render resamples is `--peak-resampling`, which defaults to
//! the `peak_resampling` setting the GUI shares: `linear-headroom` unless
//! changed, which measures with linear resampling and then stops the factor
//! 2 dB short of full scale, since a sinc render of the same file can peak that
//! much higher.
//!
//! The measurement ignores the modifier already in a header (a render never
//! applies it), so running the command twice changes nothing the second time.
//!
//! A track with no chip this app can render is reported and left alone: it
//! cannot be measured, so it neither sets the album peak nor gets a modifier.
//!
//! Players read the modifier wherever the header reaches 0x7C, so a v1.50 or
//! v1.51 file with a full header takes it as it is. One whose header stops
//! short -- every pre-1.50 file, and a later one whose data starts early -- is
//! what `--old-versions` is for, as in `vgmstudio volume`: `upgrade` (the
//! default) makes room through
//! [`vgms_core::vgm::version::upgrade_for_volume_modifier`] -- restamping a
//! pre-1.50 file as v1.60, and only growing the header of a later one -- which
//! refuses --
//! and the file is reported and left alone -- if the upgrade would change how it
//! plays; `skip` leaves it as it is. Such a file is measured either way, so it
//! still sets the album peak when it is the loudest.
//!
//! The batch continues past a failing file; it only errors out if every file
//! failed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, bail};
use vgms_core::VgmFile;
use vgms_synth::resample::ResampleMode;
use vgms_synth::{Peak, PeakMethod, PeakResampling};

use crate::cli::volume::{OldVersions, Prepared, prepare, read_vgm, save_with_modifier};
use crate::load_config;

/// The extensions a VGM can carry; matched case-insensitively.
const VGM_EXTENSIONS: [&str; 2] = ["vgm", "vgz"];

/// The loudest peak still taken for silence: `8` counts, about -72 dBFS. A
/// render of nothing is rarely exactly zero -- a chip's standing DC offset and
/// the resampler leave a count or two -- and levelling that would set the
/// 64x maximum on a folder with no music in it.
const SILENCE_FLOOR: i16 = 8;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// The folder whose VGM and VGZ files to level. Only files directly inside
    /// it are touched, not those in subfolders. Files are overwritten in place.
    pub folder: PathBuf,
    /// Measure and report the modifiers, but write nothing.
    #[arg(short = 'n', long)]
    pub dry_run: bool,
    /// What to do with a file whose header is too short for players to read
    /// the modifier (every file before VGM v1.50, and a later one whose data
    /// starts before 0x7D): `upgrade` grows the header to hold it, restamping
    /// a pre-1.50 file as v1.60 (and only when the file plays exactly as
    /// before), `skip` leaves it as it is. Either way it still counts toward the
    /// album peak.
    #[arg(long, value_enum, default_value_t = OldVersions::Upgrade)]
    pub old_versions: OldVersions,
    /// How each track is rendered to measure its peak: `linear`,
    /// `linear-headroom` (linear, then 2 dB held back from the factor, since a
    /// sinc render can peak that much higher), `sinc`, or `playback` (the
    /// configured playback resampling). Defaults to the `peak_resampling`
    /// setting, which is `linear-headroom` unless changed.
    #[arg(long, value_enum)]
    pub peak_resampling: Option<PeakResamplingArg>,
}

/// `--peak-resampling`: [`PeakResampling`] as a command-line value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum PeakResamplingArg {
    /// Linear resampling.
    Linear,
    /// Linear resampling, with 2 dB of headroom kept.
    LinearHeadroom,
    /// Sinc resampling.
    Sinc,
    /// The configured playback resampling.
    Playback,
}

impl From<PeakResamplingArg> for PeakResampling {
    fn from(arg: PeakResamplingArg) -> Self {
        match arg {
            PeakResamplingArg::Linear => Self::Linear,
            PeakResamplingArg::LinearHeadroom => Self::LinearHeadroom,
            PeakResamplingArg::Sinc => Self::Sinc,
            PeakResamplingArg::Playback => Self::Playback,
        }
    }
}

/// One readable VGM in the folder, ready to measure.
struct Track {
    path: PathBuf,
    name: String,
    file: Arc<VgmFile>,
}

/// Levels the folder.
///
/// # Errors
/// If the folder cannot be listed, holds no VGM files, nothing in it could be
/// measured (no core for any track, or all silent), or every file failed.
pub fn run(args: &Args) -> Result<()> {
    let config = load_config();
    let playback = ResampleMode::from_slug(&config.audio.resampling).unwrap_or_default();
    // The flag wins; without it, the setting the GUI shares.
    let choice = args.peak_resampling.map_or_else(
        || PeakResampling::from_slug(&config.audio.peak_resampling).unwrap_or_default(),
        PeakResampling::from,
    );
    run_with(args, config.audio.frequency, choice.method(playback))
}

/// [`run`] at an explicit sample rate and method, so tests do not depend on
/// whatever `vgmstudio.ini` sits beside them.
fn run_with(args: &Args, sample_rate: u32, method: PeakMethod) -> Result<()> {
    let paths = list_vgms(&args.folder)?;
    if paths.is_empty() {
        bail!("no .vgm or .vgz files in {}", args.folder.display());
    }

    let mut failures = 0usize;
    let mut tracks = Vec::new();
    for path in &paths {
        match read_vgm(path, "replaygain") {
            Ok((name, file)) => {
                let chips: Vec<_> = file.header.chips().iter().map(|chip| chip.kind).collect();
                // Measuring means rendering, so only tracks with a chip this app
                // can render are measured -- the pack scan's rule too.
                if !vgms_synth::playability(&chips).can_play() {
                    eprintln!(
                        "{name}: no chip in this file has a core, so it cannot be measured; left unchanged"
                    );
                    failures += 1;
                    continue;
                }
                tracks.push(Track {
                    path: path.clone(),
                    name,
                    file: Arc::new(file),
                });
            }
            Err(error) => {
                eprintln!("{}: {error:#}", path.display());
                failures += 1;
            }
        }
    }
    if tracks.is_empty() {
        bail!("no track in {} could be measured", args.folder.display());
    }

    let headroom = if method.headroom_db > 0.0 {
        format!(", keeping {} dB headroom", method.headroom_db)
    } else {
        String::new()
    };
    println!(
        "Measuring {} track{} at {sample_rate} Hz with {} resampling{headroom}...",
        tracks.len(),
        plural(tracks.len()),
        method.resampling.slug()
    );
    let peaks = measure_all(&tracks, sample_rate, method);
    let loudest = peaks
        .iter()
        .max_by_key(|peak| peak.max_level)
        .expect("there is at least one track");
    let album_peak = loudest.max_level;
    if album_peak <= SILENCE_FLOOR {
        bail!("every track measured silent; there is no level to match");
    }
    // Album mode: one factor, from the loudest peak (and the headroom its
    // measurement asked for), for every track.
    let gain_level = loudest.gain_level();
    let modifier = vgms_core::suggest_volume_modifier(gain_level, Some(gain_level));

    let mut changed = 0usize;
    let mut upgraded = 0usize;
    let mut skipped = 0usize;
    for (track, peak) in tracks.into_iter().zip(&peaks) {
        let current = track.file.header.volume_modifier();
        let clipped = if peak.clipped { " (clipped)" } else { "" };
        let level = format!(
            "{}: peak {:.1} dBFS{clipped}",
            track.name,
            vgms_core::peak_dbfs(peak.max_level)
        );
        // A header with no slot reads back as unity, which is what it plays
        // at, so an old file already at unity is done too.
        if current == modifier {
            println!("{level}, modifier {current:#04X} unchanged");
            continue;
        }
        let (file, note) = match prepare(
            Arc::unwrap_or_clone(track.file),
            modifier,
            args.old_versions,
        ) {
            Ok(Prepared::Ready(file)) => (file, String::new()),
            Ok(Prepared::Upgraded(file, note)) => {
                upgraded += 1;
                (file, format!(", {note}"))
            }
            Ok(Prepared::Skipped(version)) => {
                println!("{level}, v{version} header has no room for the modifier; skipped");
                skipped += 1;
                continue;
            }
            Err(error) => {
                eprintln!("{level}: {error:#}");
                failures += 1;
                continue;
            }
        };
        if !args.dry_run
            && let Err(error) = save_with_modifier(file, &track.name, modifier, &track.path)
        {
            eprintln!("{level}: {error:#}");
            failures += 1;
            continue;
        }
        println!("{level}, modifier {current:#04X} -> {modifier:#04X}{note}");
        changed += 1;
    }

    let factor = vgms_core::volume_modifier_factor(modifier);
    let verb = if args.dry_run { "would set" } else { "set" };
    let mut summary = format!(
        "Album peak {:.1} dBFS: {verb} volume modifier {modifier:#04X} ({factor:.2}x) on {changed} file{}",
        vgms_core::peak_dbfs(album_peak),
        plural(changed)
    );
    if upgraded > 0 {
        summary.push_str(&format!(", {upgraded} upgraded to hold it"));
    }
    if skipped > 0 {
        summary.push_str(&format!(", {skipped} with no room for it skipped"));
    }
    println!("{summary}");
    if failures > 0 && failures == paths.len() {
        bail!("no files could be levelled");
    }
    Ok(())
}

/// The VGM and VGZ files directly inside `folder`, sorted by lower-cased name
/// (the pack view's order).
fn list_vgms(folder: &Path) -> Result<Vec<PathBuf>> {
    let entries =
        std::fs::read_dir(folder).with_context(|| format!("listing {}", folder.display()))?;
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| {
                        VGM_EXTENSIONS
                            .iter()
                            .any(|want| extension.eq_ignore_ascii_case(want))
                    })
        })
        .collect();
    paths.sort_by_key(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
    });
    Ok(paths)
}

/// Measures every track's peak, in `tracks` order. Each measurement is a full
/// render, so they share out across the machine's cores; every render builds
/// its own engine, so they are independent.
fn measure_all(tracks: &[Track], sample_rate: u32, method: PeakMethod) -> Vec<Peak> {
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(tracks.len());
    let next = AtomicUsize::new(0);
    let mut peaks: Vec<Option<Peak>> = vec![None; tracks.len()];
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut measured = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(track) = tracks.get(index) else {
                            break;
                        };
                        let peak = vgms_synth::measure_vgm_peak(
                            Arc::clone(&track.file),
                            sample_rate,
                            method,
                        );
                        measured.push((index, peak));
                    }
                    measured
                })
            })
            .collect();
        for handle in handles {
            for (index, peak) in handle.join().expect("a peak measurement panicked") {
                peaks[index] = Some(peak);
            }
        }
    });
    peaks
        .into_iter()
        .map(|peak| peak.expect("every track is measured by some worker"))
        .collect()
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vgms_core::vgm::io::synthesise_header;

    const RATE: u32 = 44_100;
    /// The default method: linear, with its headroom.
    const METHOD: PeakMethod = PeakResampling::LinearHeadroom.method(ResampleMode::Sinc);

    /// A fresh, empty folder unique to this test.
    fn temp_folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!(
            "vgmstudio-replaygain-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A wholly-OPL2 VGM holding one sustained note for a second, its carrier
    /// at total level `carrier_level` (`0x00` loudest; each step is -0.75 dB).
    fn note_vgm(carrier_level: u8) -> Vec<u8> {
        note_vgm_with_header(carrier_level, synthesise_header().len())
    }

    /// [`note_vgm`] with its v1.51 header cut to `header_len` bytes.
    fn note_vgm_with_header(carrier_level: u8, header_len: usize) -> Vec<u8> {
        let mut bytes = synthesise_header();
        bytes.truncate(header_len);
        bytes[0x34..0x38].copy_from_slice(&((header_len - 0x34) as u32).to_le_bytes());
        bytes[0x50..0x54].copy_from_slice(&3_579_545u32.to_le_bytes()); // YM3812 clock
        bytes[0x18..0x1C].copy_from_slice(&44_100u32.to_le_bytes()); // total samples
        for (register, value) in [
            (0x20, 0x01), // modulator: multiple 1
            (0x40, 0x3F), // modulator: silent, so the carrier is a pure tone
            (0x60, 0xF0), // modulator: fast attack
            (0x80, 0x07),
            (0x23, 0x01), // carrier: multiple 1
            (0x43, carrier_level),
            (0x63, 0xF0), // carrier: fast attack, sustain held
            (0x83, 0x07),
            (0xA0, 0x98), // F-number low
            (0xB0, 0x31), // key on, block 4
        ] {
            bytes.extend_from_slice(&[0x5A, register, value]);
        }
        bytes.extend_from_slice(&[0x61, 0x44, 0xAC, 0x66]); // wait 44100, end
        let eof = (bytes.len() - 0x04) as u32;
        bytes[0x04..0x08].copy_from_slice(&eof.to_le_bytes());
        let file = vgms_core::vgm::file::read("x.vgm", &bytes).unwrap();
        vgms_core::vgm::file::write(&file).unwrap()
    }

    fn modifier_of(path: &Path) -> u8 {
        let bytes = std::fs::read(path).unwrap();
        vgms_core::vgm::file::read("x.vgm", &bytes)
            .unwrap()
            .header
            .volume_modifier()
    }

    fn args(folder: &Path, dry_run: bool) -> Args {
        Args {
            folder: folder.to_path_buf(),
            dry_run,
            old_versions: OldVersions::Upgrade,
            peak_resampling: None,
        }
    }

    fn version_of(path: &Path) -> u32 {
        let bytes = std::fs::read(path).unwrap();
        vgms_core::vgm::file::read("x.vgm", &bytes)
            .unwrap()
            .header
            .version()
    }

    /// [`note_vgm`] with its data starting at 0x60, so its header stops before
    /// the 0x7C slot players read the modifier from. (A pre-1.50 file is the
    /// other such case, but every chip with a core in these tests -- the OPL
    /// family -- has its clock past the 0x40 such a file ends at.)
    fn short_note_vgm(carrier_level: u8) -> Vec<u8> {
        let bytes = note_vgm_with_header(carrier_level, 0x60);
        let file = vgms_core::vgm::file::read("x.vgm", &bytes).unwrap();
        assert!(!file.header.has_volume_modifier_slot());
        bytes
    }

    fn peak_of(path: &Path) -> i16 {
        vgms_synth::measure_vgm_peak(Arc::new(read_vgm(path, "test").unwrap().1), RATE, METHOD)
            .max_level
    }

    #[test]
    fn a_header_without_a_slot_is_upgraded_by_default() {
        let folder = temp_folder("upgrade");
        let old = folder.join("old.vgm");
        let current = folder.join("current.vgm");
        std::fs::write(&old, short_note_vgm(0x08)).unwrap();
        std::fs::write(&current, note_vgm(0x08)).unwrap();

        run_with(&args(&folder, false), RATE, METHOD).unwrap();

        // A v1.51 header only grows to carry the modifier; its version holds.
        assert_eq!(version_of(&old), 0x151);
        assert_eq!(
            vgms_core::vgm::file::read("x.vgm", &std::fs::read(&old).unwrap())
                .unwrap()
                .header
                .data_start(),
            0x80
        );
        assert_eq!(modifier_of(&old), modifier_of(&current));
        assert_ne!(modifier_of(&old), 0x00);
        // The synthesised header is v1.51 and runs to 0x80, which players read
        // the modifier from as it is: no restamp.
        assert_eq!(version_of(&current), 0x151);
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn skipping_old_files_leaves_them_but_they_still_set_the_album_peak() {
        let folder = temp_folder("skip");
        let old_loud = folder.join("old loud.vgm");
        let current_quiet = folder.join("current quiet.vgm");
        let original = short_note_vgm(0x08);
        std::fs::write(&old_loud, &original).unwrap();
        std::fs::write(&current_quiet, note_vgm(0x30)).unwrap();
        assert!(
            peak_of(&old_loud) > peak_of(&current_quiet),
            "the fixture's old track must be the loud one"
        );

        let skip = Args {
            old_versions: OldVersions::Skip,
            ..args(&folder, false)
        };
        run_with(&skip, RATE, METHOD).unwrap();

        assert_eq!(std::fs::read(&old_loud).unwrap(), original, "skipped");
        // The quiet track got the album modifier the (skipped) loud one implies.
        let loud_peak = vgms_synth::measure_vgm_peak(
            Arc::new(read_vgm(&old_loud, "test").unwrap().1),
            RATE,
            METHOD,
        );
        assert_eq!(
            modifier_of(&current_quiet),
            vgms_core::suggest_volume_modifier(
                loud_peak.gain_level(),
                Some(loud_peak.gain_level())
            )
        );
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn every_track_gets_the_album_modifier_from_the_loudest_peak() {
        let folder = temp_folder("album");
        let loud = folder.join("01 loud.vgm");
        let quiet = folder.join("02 quiet.vgm");
        std::fs::write(&loud, note_vgm(0x08)).unwrap();
        std::fs::write(&quiet, note_vgm(0x20)).unwrap();

        run_with(&args(&folder, false), RATE, METHOD).unwrap();

        let loud_peak = vgms_synth::measure_vgm_peak(
            Arc::new(read_vgm(&loud, "test").unwrap().1),
            RATE,
            METHOD,
        );
        let expected = vgms_core::suggest_volume_modifier(
            loud_peak.gain_level(),
            Some(loud_peak.gain_level()),
        );
        assert_ne!(expected, 0x00, "one OPL2 voice is well under full scale");
        // Both share the loud track's modifier, so their relative level holds --
        // the quiet one is not normalised to its own (higher) suggestion.
        assert_eq!(modifier_of(&loud), expected);
        assert_eq!(modifier_of(&quiet), expected);
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn the_headroom_choice_stops_the_factor_two_db_short() {
        let folder = temp_folder("headroom");
        let track = folder.join("track.vgm");
        std::fs::write(&track, note_vgm(0x08)).unwrap();

        let plain = PeakResampling::Linear.method(ResampleMode::Sinc);
        run_with(&args(&folder, false), RATE, plain).unwrap();
        let full = vgms_core::volume_modifier_factor(modifier_of(&track));
        run_with(&args(&folder, false), RATE, METHOD).unwrap();
        let kept = vgms_core::volume_modifier_factor(modifier_of(&track));

        // Both floor onto a ladder of 0.19 dB steps, so the gap is 2 dB to
        // within one step.
        let gap_db = 20.0 * (full / kept).log10();
        assert!((1.8..=2.2).contains(&gap_db), "the gap was {gap_db} dB");
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn levelling_twice_changes_nothing_the_second_time() {
        let folder = temp_folder("idempotent");
        let track = folder.join("track.vgz");
        std::fs::write(&track, note_vgm(0x08)).unwrap();

        run_with(&args(&folder, false), RATE, METHOD).unwrap();
        let first = std::fs::read(&track).unwrap();
        // The VGZ was re-gzipped on the way out.
        assert_eq!(&first[..2], &[0x1F, 0x8B]);
        run_with(&args(&folder, false), RATE, METHOD).unwrap();
        assert_eq!(std::fs::read(&track).unwrap(), first);
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn a_dry_run_writes_nothing() {
        let folder = temp_folder("dry");
        let track = folder.join("track.vgm");
        let original = note_vgm(0x08);
        std::fs::write(&track, &original).unwrap();

        run_with(&args(&folder, true), RATE, METHOD).unwrap();

        assert_eq!(std::fs::read(&track).unwrap(), original);
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn subfolders_and_other_files_are_left_alone() {
        let folder = temp_folder("scope");
        let nested = folder.join("bonus");
        std::fs::create_dir_all(&nested).unwrap();
        let inside = folder.join("track.VGM");
        let below = nested.join("deeper.vgm");
        let readme = folder.join("readme.txt");
        std::fs::write(&inside, note_vgm(0x08)).unwrap();
        // The nested track is far quieter: were it measured it would not set the
        // album peak, but it would still be rewritten.
        std::fs::write(&below, note_vgm(0x30)).unwrap();
        std::fs::write(&readme, b"not a song").unwrap();

        run_with(&args(&folder, false), RATE, METHOD).unwrap();

        assert_ne!(
            modifier_of(&inside),
            0x00,
            "the upper-case extension counts"
        );
        assert_eq!(modifier_of(&below), 0x00, "subfolders are not entered");
        assert_eq!(std::fs::read(&readme).unwrap(), b"not a song");
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn a_folder_without_vgms_is_refused() {
        let folder = temp_folder("empty");
        std::fs::write(folder.join("notes.txt"), b"x").unwrap();
        let error = run_with(&args(&folder, false), RATE, METHOD).unwrap_err();
        assert!(error.to_string().contains("no .vgm"), "got {error}");
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn an_all_silent_folder_is_refused() {
        let folder = temp_folder("silent");
        // The note is set up but never keyed on (0xB0's key-on bit clear), so
        // nothing sounds -- even total level 0x3F would still leak a faint tone.
        let mut hush = note_vgm(0x08);
        let key_on = hush
            .windows(3)
            .position(|write| write == [0x5A, 0xB0, 0x31])
            .expect("the key-on write");
        hush[key_on + 2] = 0x11;
        std::fs::write(folder.join("hush.vgm"), hush).unwrap();
        let error = run_with(&args(&folder, false), RATE, METHOD).unwrap_err();
        assert!(error.to_string().contains("silent"), "got {error}");
        std::fs::remove_dir_all(&folder).ok();
    }
}
