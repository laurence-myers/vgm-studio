//! `vgmstudio instruments`: list the patches an OPL song plays, and export them.
//!
//! The command-line face of the editor's Instruments dialog. A VGM or DRO holds
//! only register writes; this reads them back into instruments
//! ([`vgms_core::opl_patch`]) and prints one row each, with the register bytes
//! themselves so two rows can be compared by eye, and under the table what the
//! instruments do after their key-on: macros and software LFOs. `--export`
//! writes them out in libADLMIDI's formats -- one `.wopl` bank for the song, or
//! one `.opli` file per instrument -- or as Furnace `.fui` files, which are the
//! ones that carry a macro.

use std::fmt::Write as _;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use vgms_core::opl_patch::fui;
use vgms_core::opl_patch::macros::{self, LfoKind};
use vgms_core::opl_patch::wopl::{self, WoplInstrument};
use vgms_core::opl_patch::{ExtractOptions, PatchEntry, PatchSet, extract_vgm};

use crate::{LoadedSong, read_any_song_from_path};

/// What `--export` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    /// One `.wopl` bank holding every instrument.
    Wopl,
    /// One `.opli` file per instrument.
    Opli,
    /// One Furnace `.fui` file per instrument, with its macro if it has one.
    Fui,
}

#[derive(Debug, clap::Args)]
pub struct Args {
    /// The DRO, VGM or VGZ file to read. OPL2 and OPL3 songs only.
    pub input: PathBuf,
    /// Print the instrument table. The default when nothing is exported; give
    /// it with `--export` to have both.
    #[arg(long)]
    pub list: bool,
    /// Write the instruments into this folder, creating it if need be.
    #[arg(long, value_name = "DIR")]
    pub export: Option<PathBuf>,
    /// The format `--export` writes: one bank for the song, or a file per
    /// instrument.
    #[arg(long, value_enum, default_value_t = Format::Wopl, requires = "export")]
    pub format: Format,
    /// Treat the modulator's level as volume, not timbre. Some drivers scale it
    /// with velocity, which otherwise makes every velocity its own instrument.
    #[arg(long)]
    pub merge_modulator_level: bool,
}

/// Lists and/or exports the instruments of `args.input`.
///
/// # Errors
/// If the song cannot be read, is not an OPL song, or an export cannot be
/// written.
pub fn run(args: &Args) -> Result<()> {
    let file = match read_any_song_from_path(&args.input)? {
        LoadedSong::Vgm(file) => *file,
        // Through the projection that plays it, so what is listed is what is
        // heard (a v1 capture's waveform-select enable comes from there).
        LoadedSong::Dro(song) => vgms_core::convert::opl_song_to_vgm_file(&song)
            .context("projecting the DRO to read its instruments")?,
    };
    let options = ExtractOptions {
        merge_modulator_level: args.merge_modulator_level,
    };
    let Some(set) = extract_vgm(&file, options) else {
        bail!(
            "{} is not an OPL2 or OPL3 song ({}); instruments are read from those only",
            args.input.display(),
            file.chip_list()
        );
    };

    if args.list || args.export.is_none() {
        print!("{}", table(&set));
    }
    if let Some(dir) = &args.export {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let stem = args
            .input
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("instruments");
        for (name, bytes) in exports(&set, stem, args.format) {
            let path = dir.join(&name);
            std::fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))?;
            println!("wrote {}", path.display());
        }
    }
    Ok(())
}

/// The files `--export` writes, as `(file name, bytes)`.
fn exports(set: &PatchSet, stem: &str, format: Format) -> Vec<(String, Vec<u8>)> {
    match format {
        Format::Wopl => vec![(
            format!("{stem}.wopl"),
            wopl::write_wopl(&wopl::bank_from_set(set, &[], &[])),
        )],
        Format::Opli => set
            .patches
            .iter()
            .map(|entry| {
                let instrument = WoplInstrument::from_patch(&entry.name, &entry.patch);
                (
                    format!("{stem} - {}.opli", entry.name),
                    wopl::write_opli(&instrument),
                )
            })
            .collect(),
        Format::Fui => {
            let motion = macros::analyse(set);
            set.patches
                .iter()
                .zip(&motion.patches)
                .map(|(entry, moves)| {
                    let found = moves
                        .patch_macro
                        .as_ref()
                        .map(|found| (found, motion.tick_samples));
                    (
                        format!("{stem} - {}.fui", entry.name),
                        fui::write_fui(&entry.name, &entry.patch, found),
                    )
                })
                .collect()
        }
    }
}

/// The channels a `channels_seen` mask names, numbered from 1.
fn channels(mask: u32) -> String {
    (0..18)
        .filter(|bit| mask & (1 << bit) != 0)
        .map(|bit| (bit + 1).to_string())
        .collect::<Vec<_>>()
        .join(",")
}

/// One instrument's registers: each operator's five bytes in register order
/// (`0x20 0x40 0x60 0x80 0xE0`), then the feedback/connection bytes.
fn registers(entry: &PatchEntry) -> String {
    let patch = &entry.patch;
    let mut text = String::new();
    for op in 0..patch.kind.operator_count() {
        let [a, b, c, d, e] = patch.ops[op].bytes();
        let _ = write!(text, "{a:02X} {b:02X} {c:02X} {d:02X} {e:02X} | ");
    }
    match patch.kind.feedback_channels(0) {
        [Some(_), Some(_)] => {
            let _ = write!(text, "fb {:02X} {:02X}", patch.fb_conn[0], patch.fb_conn[1]);
        }
        [Some(_), None] => {
            let _ = write!(text, "fb {:02X}", patch.fb_conn[0]);
        }
        // A single-operator drum reads no feedback register.
        _ => text.truncate(text.len() - 3),
    }
    text
}

/// What the extractor flagged about an instrument, as short words.
fn flags(entry: &PatchEntry) -> String {
    let mut flags = Vec::new();
    if !entry.mutated_fields.is_empty() {
        flags.push(format!("mutated x{}", entry.mutated_notes));
    }
    if entry.masked_waveform {
        flags.push("waveform masked".to_owned());
    }
    if entry.assumed_defaults {
        flags.push("unwritten registers".to_owned());
    }
    flags.join(", ")
}

/// The whole listing: a summary line, the extractor's warnings, then one row per
/// instrument.
fn table(set: &PatchSet) -> String {
    let mut text = String::new();
    let _ = writeln!(
        text,
        "{} instrument(s) in {} note(s), {}",
        set.patches.len(),
        set.notes.len(),
        set.opl_type.name()
    );
    for warning in &set.warnings {
        let _ = writeln!(text, "note: {warning}");
    }
    if !set.families.is_empty() {
        let grouped: usize = set.families.iter().map(Vec::len).sum();
        let _ = writeln!(
            text,
            "note: {grouped} of these fall into {} group(s) that differ only in modulator level; \
             --merge-modulator-level folds them.",
            set.families.len()
        );
    }
    if set.patches.is_empty() {
        return text;
    }
    let _ = writeln!(
        text,
        "{:>3}  {:<9} {:<9} {:>8} {:>6} {:>7}  {:<12} registers",
        "#", "name", "kind", "first", "notes", "level", "channels"
    );
    for (id, entry) in set.patches.iter().enumerate() {
        let ms = set.first_seen_ms(id);
        let first = format!("{}:{:02}.{}", ms / 60_000, ms / 1000 % 60, ms / 100 % 10);
        let level = if entry.level_range.0 == entry.level_range.1 {
            entry.level_range.0.to_string()
        } else {
            format!("{}-{}", entry.level_range.0, entry.level_range.1)
        };
        let _ = write!(
            text,
            "{:>3}  {:<9} {:<9} {:>8} {:>6} {:>7}  {:<12} {}",
            id + 1,
            entry.name,
            entry.patch.kind.name(),
            first,
            entry.note_count,
            level,
            channels(entry.channels_seen),
            registers(entry),
        );
        let flags = flags(entry);
        if !flags.is_empty() {
            let _ = write!(text, "  [{flags}]");
        }
        text.push('\n');
    }
    text.push_str(&motion_lines(set));
    text
}

/// What the instruments do after their key-on, a line each: the macro every
/// note makes, software vibrato and tremolo, and how many notes carry changes
/// of their own. Nothing at all for a song whose instruments hold still.
fn motion_lines(set: &PatchSet) -> String {
    let motion = macros::analyse(set);
    let mut text = String::new();
    for (entry, moves) in set.patches.iter().zip(&motion.patches) {
        if moves.is_still() {
            continue;
        }
        if text.is_empty() {
            let _ = writeln!(
                text,
                "after the key-on (one tick is {:.1} ms):",
                f64::from(motion.tick_samples) / 44.1
            );
        }
        if let Some(found) = &moves.patch_macro {
            let steps: Vec<String> = found
                .steps
                .iter()
                .map(|step| {
                    let value = if step.is_relative() {
                        format!("{:+}", step.value)
                    } else {
                        step.value.to_string()
                    };
                    format!(
                        "t{} {} {value}",
                        step.tick,
                        step.field.label(entry.patch.kind)
                    )
                })
                .collect();
            let _ = writeln!(
                text,
                "  {}  macro on {} of {} notes: {}",
                entry.name,
                found.carriers,
                entry.note_count,
                steps.join(", ")
            );
        }
        for lfo in &moves.lfos {
            let unit = match lfo.kind {
                LfoKind::Vibrato => "frequency-number units",
                LfoKind::Tremolo => "level steps",
            };
            let _ = writeln!(
                text,
                "  {}  software {} on {} note(s): {} {unit} deep, every {} ticks ({} ms)",
                entry.name,
                lfo.kind.name(),
                lfo.notes,
                lfo.depth,
                lfo.period_ticks,
                motion.ticks_to_ms(lfo.period_ticks)
            );
        }
        if moves.loose_notes > 0 {
            let _ = writeln!(
                text,
                "  {}  {} note(s) carry changes of their own",
                entry.name, moves.loose_notes
            );
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPL_VGM: &[u8] = include_bytes!("../../../../tests/lsl3_score_up.vgm");

    fn fixture_set() -> PatchSet {
        let file = vgms_core::vgm::file::read("lsl3_score_up.vgm", OPL_VGM).unwrap();
        extract_vgm(&file, ExtractOptions::default()).unwrap()
    }

    #[test]
    fn the_table_has_a_row_for_every_instrument() {
        let set = fixture_set();
        let text = table(&set);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].contains("instrument(s)"), "{text}");
        assert!(lines[0].contains("OPL2"), "{text}");
        let rows = lines.iter().filter(|line| line.contains("Ins ")).count();
        assert_eq!(rows, set.patches.len(), "{text}");
        // A two-operator row carries both operators' bytes and the feedback.
        let first = lines.iter().find(|line| line.contains("Ins 001")).unwrap();
        assert_eq!(first.matches(" | ").count(), 2, "{first}");
        assert!(first.contains("fb "), "{first}");
        // Nothing in this jingle moves after its key-on, so nothing is said.
        assert!(!text.contains("after the key-on"), "{text}");
    }

    #[test]
    fn a_macro_is_listed_under_the_table() {
        // Three notes of one instrument, each dropping its carrier's level by
        // four a tick after the key-on.
        let mut stream = vec![
            0x5A, 0x20, 0x21, 0x5A, 0x40, 0x1A, 0x5A, 0x60, 0xF2, 0x5A, 0x80, 0x53, //
            0x5A, 0x23, 0x01, 0x5A, 0x63, 0xF3, 0x5A, 0x83, 0x74, 0x5A, 0xC0, 0x08,
        ];
        for _ in 0..3 {
            stream.extend_from_slice(&[
                0x5A, 0x43, 0x02, 0x5A, 0xA0, 0x98, 0x5A, 0xB0, 0x31, // level, key on
                0x62, // one 60 Hz tick
                0x5A, 0x43, 0x06, // four quieter
                0x62, 0x62, 0x62, //
                0x5A, 0xB0, 0x11, 0x62, // key off
            ]);
        }
        let mut bytes = vgms_core::vgm::io::synthesise_header();
        bytes[0x50..0x54].copy_from_slice(&3_579_545u32.to_le_bytes());
        bytes.extend_from_slice(&stream);
        bytes.push(0x66);
        let eof = (bytes.len() - 4) as u32;
        bytes[4..8].copy_from_slice(&eof.to_le_bytes());
        let file = vgms_core::vgm::file::read("macro.vgm", &bytes).unwrap();
        let set = extract_vgm(&file, ExtractOptions::default()).unwrap();

        let text = table(&set);
        // Exported for Furnace, the macro goes with the instrument: operator
        // 2's block, after the instrument itself.
        let files = exports(&set, "macro", Format::Fui);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, "macro - Ins 001.fui");
        assert!(files[0].1.starts_with(b"FINS"));
        assert!(files[0].1.windows(2).any(|pair| pair == b"O2"));

        assert!(text.contains("one tick is 16.7 ms"), "{text}");
        assert!(
            text.contains("Ins 001  macro on 3 of 3 notes: t1 Level (operator 2) +4"),
            "{text}"
        );
    }

    #[test]
    fn a_bank_export_is_one_file_and_an_opli_export_one_per_instrument() {
        let set = fixture_set();
        let bank = exports(&set, "song", Format::Wopl);
        assert_eq!(bank.len(), 1);
        assert_eq!(bank[0].0, "song.wopl");
        let read = wopl::read_wopl(&bank[0].1).unwrap();
        assert_eq!(
            read.melodic[0].instruments[0].patch(),
            Some(set.patches[0].patch)
        );

        let files = exports(&set, "song", Format::Opli);
        assert_eq!(files.len(), set.patches.len());
        assert_eq!(files[0].0, "song - Ins 001.opli");
        for ((_, bytes), entry) in files.iter().zip(&set.patches) {
            assert_eq!(
                wopl::read_opli(bytes).unwrap().patch(),
                Some(entry.patch.canonical())
            );
        }
    }

    #[test]
    fn channel_lists_are_numbered_from_one() {
        assert_eq!(channels(0b101), "1,3");
        assert_eq!(channels(1 << 17), "18");
    }
}
