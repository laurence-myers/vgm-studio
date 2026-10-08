//! `vgmstudio replaygain`: level a folder of VGMs as one album.
//!
//! The command-line twin of the pack view's Scan Volumes + Apply Suggested
//! Modifiers with album levelling on. Every `.vgm`/`.vgz` directly inside the
//! folder (not its subfolders) is rendered once to measure its peak -- the same
//! [`vgms_synth::measure_vgm_peak`] the pack scan uses, at the configured sample
//! rate and resampling -- and the loudest becomes the album peak. Each file's
//! header Volume Modifier is then set to the one factor that brings that album
//! peak to full scale ([`vgms_core::suggest_volume_modifier`] in album mode), so
//! the tracks keep their relative levels, as VGMRips packs expect.
//!
//! The measurement ignores the modifier already in a header (a render never
//! applies it), so running the command twice changes nothing the second time.
//!
//! A track with no chip this app can render is reported and left alone: it
//! cannot be measured, so it neither sets the album peak nor gets a modifier.
//!
//! The modifier is a v1.60 field, and players ignore it in an older file even
//! when its header has the bytes. `--old-versions` decides what happens to one:
//! `upgrade` (the default) restamps it as v1.60 through
//! [`vgms_core::vgm::version::upgrade`], which refuses -- and the file is
//! reported and left alone -- if the upgrade would change how it plays; `skip`
//! leaves it as it is. An old file is measured either way, so it still sets the
//! album peak when it is the loudest.
//!
//! The batch continues past a failing file; it only errors out if every file
//! failed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, bail};
use vgms_core::VgmFile;
use vgms_core::vgm::version::{UPGRADE_CEILING, upgrade};
use vgms_synth::Peak;
use vgms_synth::resample::ResampleMode;

use crate::cli::volume::{read_vgm, save_with_modifier};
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
    /// What to do with a file older than VGM v1.60, whose players ignore the
    /// volume modifier: `upgrade` restamps it as v1.60 (growing a short header,
    /// and only when the file plays exactly as before), `skip` leaves it as it
    /// is. Either way it still counts toward the album peak.
    #[arg(long, value_enum, default_value_t = OldVersions::Upgrade)]
    pub old_versions: OldVersions,
}

/// The `--old-versions` policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OldVersions {
    /// Upgrade the file to v1.60 so the modifier takes effect.
    Upgrade,
    /// Leave the file untouched.
    Skip,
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
    let resampling = ResampleMode::from_slug(&config.audio.resampling).unwrap_or_default();
    run_with(args, config.audio.frequency, resampling)
}

/// [`run`] at an explicit sample rate and resampling, so tests do not depend on
/// whatever `vgmstudio.ini` sits beside them.
fn run_with(args: &Args, sample_rate: u32, resampling: ResampleMode) -> Result<()> {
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

    println!(
        "Measuring {} track{} at {sample_rate} Hz...",
        tracks.len(),
        plural(tracks.len())
    );
    let peaks = measure_all(&tracks, sample_rate, resampling);
    let album_peak = peaks
        .iter()
        .map(|peak| peak.max_level)
        .max()
        .unwrap_or_default();
    if album_peak <= SILENCE_FLOOR {
        bail!("every track measured silent; there is no level to match");
    }
    // Album mode: one factor, from the loudest peak, for every track.
    let modifier = vgms_core::suggest_volume_modifier(album_peak, Some(album_peak));

    let mut changed = 0usize;
    let mut upgraded = 0usize;
    let mut skipped = 0usize;
    for (track, peak) in tracks.into_iter().zip(&peaks) {
        let current = track.file.header.volume_modifier();
        let version = track.file.header.version();
        let is_old = version < UPGRADE_CEILING;
        let clipped = if peak.clipped { " (clipped)" } else { "" };
        let level = format!(
            "{}: peak {:.1} dBFS{clipped}",
            track.name,
            vgms_core::peak_dbfs(peak.max_level)
        );
        // Unity needs no slot, so an old file already at it is done too; any
        // other modifier only counts once the version makes players read it.
        if current == modifier && (modifier == 0 || !is_old) {
            println!("{level}, modifier {current:#04X} unchanged");
            continue;
        }
        let mut file = Arc::unwrap_or_clone(track.file);
        let mut note = String::new();
        if is_old {
            let version = vgms_core::vgm::header::format_version(version);
            match args.old_versions {
                OldVersions::Skip => {
                    println!("{level}, v{version} predates the volume modifier; skipped");
                    skipped += 1;
                    continue;
                }
                OldVersions::Upgrade => match upgrade(&file, UPGRADE_CEILING) {
                    Ok(Some(newer)) => {
                        file = newer;
                        note = format!(", upgraded from v{version}");
                        upgraded += 1;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        eprintln!(
                            "{level}: v{version} cannot be upgraded: {error}; left unchanged"
                        );
                        failures += 1;
                        continue;
                    }
                },
            }
        }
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
        summary.push_str(&format!(", {upgraded} upgraded to v1.60"));
    }
    if skipped > 0 {
        summary.push_str(&format!(", {skipped} pre-v1.60 skipped"));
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
fn measure_all(tracks: &[Track], sample_rate: u32, resampling: ResampleMode) -> Vec<Peak> {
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
                            resampling,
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
        let mut bytes = synthesise_header();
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
        }
    }

    fn version_of(path: &Path) -> u32 {
        let bytes = std::fs::read(path).unwrap();
        vgms_core::vgm::file::read("x.vgm", &bytes)
            .unwrap()
            .header
            .version()
    }

    /// `note_vgm` restamped as v1.60, so it needs no upgrade.
    fn current_note_vgm(carrier_level: u8) -> Vec<u8> {
        let mut bytes = note_vgm(carrier_level);
        bytes[0x08..0x0C].copy_from_slice(&0x160u32.to_le_bytes());
        bytes
    }

    #[test]
    fn an_old_file_is_upgraded_by_default() {
        let folder = temp_folder("upgrade");
        let old = folder.join("old.vgm");
        let current = folder.join("current.vgm");
        // The synthesised header is v1.51: old enough that players would
        // ignore the modifier.
        std::fs::write(&old, note_vgm(0x08)).unwrap();
        std::fs::write(&current, current_note_vgm(0x08)).unwrap();
        assert_eq!(version_of(&old), 0x151);

        run_with(&args(&folder, false), RATE, ResampleMode::default()).unwrap();

        assert_eq!(version_of(&old), 0x160, "upgraded to carry the modifier");
        assert_eq!(modifier_of(&old), modifier_of(&current));
        assert_ne!(modifier_of(&old), 0x00);
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn skipping_old_files_leaves_them_but_they_still_set_the_album_peak() {
        let folder = temp_folder("skip");
        let old_loud = folder.join("old loud.vgm");
        let current_quiet = folder.join("current quiet.vgm");
        let original = note_vgm(0x08);
        std::fs::write(&old_loud, &original).unwrap();
        std::fs::write(&current_quiet, current_note_vgm(0x20)).unwrap();

        let skip = Args {
            old_versions: OldVersions::Skip,
            ..args(&folder, false)
        };
        run_with(&skip, RATE, ResampleMode::default()).unwrap();

        assert_eq!(std::fs::read(&old_loud).unwrap(), original, "skipped");
        // The quiet track got the album modifier the (skipped) loud one implies.
        let loud_peak = vgms_synth::measure_vgm_peak(
            Arc::new(read_vgm(&old_loud, "test").unwrap().1),
            RATE,
            ResampleMode::default(),
        );
        assert_eq!(
            modifier_of(&current_quiet),
            vgms_core::suggest_volume_modifier(loud_peak.max_level, Some(loud_peak.max_level))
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

        run_with(&args(&folder, false), RATE, ResampleMode::default()).unwrap();

        let loud_peak = vgms_synth::measure_vgm_peak(
            Arc::new(read_vgm(&loud, "test").unwrap().1),
            RATE,
            ResampleMode::default(),
        );
        let expected =
            vgms_core::suggest_volume_modifier(loud_peak.max_level, Some(loud_peak.max_level));
        assert_ne!(expected, 0x00, "one OPL2 voice is well under full scale");
        // Both share the loud track's modifier, so their relative level holds --
        // the quiet one is not normalised to its own (higher) suggestion.
        assert_eq!(modifier_of(&loud), expected);
        assert_eq!(modifier_of(&quiet), expected);
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn levelling_twice_changes_nothing_the_second_time() {
        let folder = temp_folder("idempotent");
        let track = folder.join("track.vgz");
        std::fs::write(&track, note_vgm(0x08)).unwrap();

        run_with(&args(&folder, false), RATE, ResampleMode::default()).unwrap();
        let first = std::fs::read(&track).unwrap();
        // The VGZ was re-gzipped on the way out.
        assert_eq!(&first[..2], &[0x1F, 0x8B]);
        run_with(&args(&folder, false), RATE, ResampleMode::default()).unwrap();
        assert_eq!(std::fs::read(&track).unwrap(), first);
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn a_dry_run_writes_nothing() {
        let folder = temp_folder("dry");
        let track = folder.join("track.vgm");
        let original = note_vgm(0x08);
        std::fs::write(&track, &original).unwrap();

        run_with(&args(&folder, true), RATE, ResampleMode::default()).unwrap();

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

        run_with(&args(&folder, false), RATE, ResampleMode::default()).unwrap();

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
        let error = run_with(&args(&folder, false), RATE, ResampleMode::default()).unwrap_err();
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
        let error = run_with(&args(&folder, false), RATE, ResampleMode::default()).unwrap_err();
        assert!(error.to_string().contains("silent"), "got {error}");
        std::fs::remove_dir_all(&folder).ok();
    }
}
