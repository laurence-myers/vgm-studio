//! What version a file actually needs, and what it claims.
//!
//! A VGM's version field is a promise about which header fields and which
//! commands a player must understand. Rippers and converters are generous with
//! it: a file that uses nothing past 1.51 is routinely stamped 1.71, which costs
//! a hundred and sixty bytes of zero-padded header and shuts out players that
//! stop at the version they know.
//!
//! [`minimum_version`] works out what a file genuinely requires -- the highest
//! of its floor, its chips, its commands and its header fields -- so a converter
//! can stamp the truth and an editor can offer to bring an over-claimed file
//! down. Coming *down* is the operation that needs care, and
//! [`can_downgrade_to`] is what refuses when a field or a command would be lost.
//!
//! Written from the spec's own version notes, chip by chip and opcode by opcode.
//!
//! **Not part of [`audit`](crate::vgm::audit), deliberately.** That module's
//! contract is that a non-empty result is worth interrupting the user for, and
//! it holds because a header disagreeing with its own stream is rare. An
//! over-claimed version is not rare -- it is the norm -- so reporting it there
//! would make Edit > Fix Header open a box for almost every file it was shown.
//! This is the computation; its consumer is the deliberate "normalise headers"
//! operation, where the user has asked.

use crate::error::{Error, Result};
use crate::vgm::ChipKind;
use crate::vgm::file::VgmFile;
use crate::vgm::header::{VgmHeader, format_version, offset};
use crate::vgm::stream::{VgmCommand, VgmStream};

/// The floor this app writes: every file it emits carries a data-offset field,
/// which arrived in 1.50.
pub const FLOOR: u32 = 0x0000_0150;

/// The version a file's own contents genuinely require, ignoring the writer's
/// floor: the highest of the chips it clocks, the commands it uses and the
/// header fields it fills in.
///
/// This is the honest answer the [`audit`](crate::vgm::audit) needs. A genuine
/// pre-1.50 file needs less than [`FLOOR`], and folding the floor in here would
/// make the audit report every such file as underclaiming its version -- a
/// false finding, since the file is perfectly valid at the version it declares.
#[must_use]
pub fn content_version(header: &VgmHeader, stream: Option<&VgmStream>) -> u32 {
    let mut version = chips_version(header).max(fields_version(header));
    if let Some(stream) = stream {
        version = version.max(commands_version(stream));
    }
    version
}

/// The version a file's own contents require, never below the writer's floor.
///
/// [`content_version`] raised to [`FLOOR`]: the floor this writer never goes
/// below, because every file it emits carries a data-offset field. This is the
/// answer the converter stamps and the downgrade check uses.
#[must_use]
pub fn minimum_version(header: &VgmHeader, stream: Option<&VgmStream>) -> u32 {
    content_version(header, stream).max(FLOOR)
}

/// The version the file's clocked chips need: each chip's own introduction.
fn chips_version(header: &VgmHeader) -> u32 {
    header
        .chips()
        .iter()
        .map(|chip| {
            // The T6W28 is an SN76489 variant, and the flag that says so is a
            // 1.51 addition even though the chip itself is older.
            if chip.variant && chip.kind == ChipKind::Sn76489 {
                chip.kind.since_version().max(0x0000_0151)
            } else {
                chip.kind.since_version()
            }
        })
        .max()
        .unwrap_or(0)
}

/// The version the header's non-zero fields need.
///
/// The volume modifier is taken at 1.50, not the 1.60 the spec lists it under,
/// because that is where players start reading it: VGMPlay and libvgm honour
/// `0x7C` in any 1.50+ header long enough to hold it (see
/// [`VgmHeader::has_volume_modifier_slot`]), and this app writes it in place
/// there. Holding it at 1.60 would have the audit flag every such file the
/// moment it was levelled.
fn fields_version(header: &VgmHeader) -> u32 {
    let mut version = 0;
    if header.volume_modifier() != 0 {
        version = version.max(FLOOR);
    }
    if header.loop_modifier() != 0 {
        version = version.max(0x0000_0151);
    }
    if header.loop_base() != 0 {
        version = version.max(0x0000_0160);
    }
    if header.extra().is_some() {
        version = version.max(0x0000_0170);
    }
    version
}

/// The version the stream's commands need.
fn commands_version(stream: &VgmStream) -> u32 {
    let mut version = 0;
    for index in 0..stream.len() {
        let Some(command) = stream.get(index) else {
            continue;
        };
        version = version.max(match command {
            // A data block is 1.50; a *compressed* one, and the table it decodes
            // against, are 1.60.
            VgmCommand::DataBlock { kind, .. } => {
                if (0x40..=0x7F).contains(&kind) {
                    0x0000_0160
                } else {
                    0x0000_0150
                }
            }
            // PCM RAM writes and the whole DAC stream engine arrived together.
            VgmCommand::PcmRamWrite { .. } | VgmCommand::DacStream { .. } => 0x0000_0160,
            // `0x64` appeared only in the v1.70 spec (withdrawn by v1.71).
            VgmCommand::OverrideWait { .. } => 0x0000_0170,
            // The opcodes whose own version is later than anything above.
            VgmCommand::Raw { opcode } => raw_opcode_version(opcode),
            _ => 0,
        });
    }
    version
}

/// The version a reserved-range opcode needs, for the few the spec has since
/// assigned.
const fn raw_opcode_version(opcode: u8) -> u32 {
    match opcode {
        // `0x31`: the AY8910 stereo mask.
        0x31 => 0x0000_0171,
        // `0x40`: the Mikey write, the newest opcode the spec defines.
        0x40 => 0x0000_0172,
        _ => 0,
    }
}

/// Whether `header` (and its `stream`) can be restamped as `version` without
/// losing anything.
///
/// A downgrade is only safe when the file needs nothing above the target. This
/// is the same question [`minimum_version`] answers, asked the other way round,
/// and it is separate because *why* a downgrade is refused is worth being able
/// to say.
#[must_use]
pub fn can_downgrade_to(header: &VgmHeader, stream: Option<&VgmStream>, version: u32) -> bool {
    minimum_version(header, stream) <= version
}

/// What stops a file being written as `version`, in the order the spec
/// introduced them. Empty when it can.
#[must_use]
pub fn blockers(header: &VgmHeader, stream: Option<&VgmStream>, version: u32) -> Vec<String> {
    let mut blockers = Vec::new();
    for chip in header.chips() {
        if chip.kind.since_version() > version {
            blockers.push(format!(
                "{} needs {}",
                chip.kind.name(),
                format_version(chip.kind.since_version())
            ));
        }
    }
    if fields_version(header) > version {
        blockers.push(format!(
            "a header field needs {}",
            format_version(fields_version(header))
        ));
    }
    if let Some(stream) = stream
        && commands_version(stream) > version
    {
        blockers.push(format!(
            "a command needs {}",
            format_version(commands_version(stream))
        ));
    }
    blockers
}

/// The newest version [`upgrade`] will stamp: the one the volume modifier
/// arrived in. Later versions grow the header past `0x80` and give its new
/// fields meanings an upgrade would have to reason about one by one.
pub const UPGRADE_CEILING: u32 = 0x0000_0160;

/// The header size every version from 1.51 up to [`UPGRADE_CEILING`] defines:
/// fields run to the loop modifier at `0x7F`.
const UPGRADED_HEADER_SIZE: usize = 0x80;

/// Rewrites `file` as version `to`, so a field that version introduced -- the
/// volume modifier, above all -- has a slot players will honour. `Ok(None)` when
/// the file already declares `to` or later.
///
/// Raising a version is not just restamping it, because three things an old
/// file means implicitly would otherwise change meaning:
///
/// - **Header size.** A header shorter than `0x80` grows to it, zero-filled, and
///   the loop pointer moves with the data.
/// - **Data offset.** Before 1.50 the data always starts at `0x40` and the field
///   at `0x34` is not read; it is written out explicitly.
/// - **The shared FM clock.** A 1.00/1.01 file's one FM clock (`0x10`) can mean
///   a YM2612 or YM2151, which the reader works out from the stream; that
///   answer is written to the chip's own clock field.
///
/// Rather than trust that list to be complete, the result is re-read and
/// compared with the original -- same chips, chip settings, command stream,
/// length, loop and tag -- and an upgrade that would change any of them is
/// refused. That catches, for one, a stream using the `0x40`-`0x4E` reserved
/// commands, which grew from one operand to two at 1.60.
///
/// # Errors
/// If `to` is outside `1.50..=`[`UPGRADE_CEILING`], the file's command stream
/// does not parse, it cannot be serialised, or the upgrade would change how the
/// file plays.
pub fn upgrade(file: &VgmFile, to: u32) -> Result<Option<VgmFile>> {
    if !(FLOOR..=UPGRADE_CEILING).contains(&to) {
        return Err(Error::file(format!(
            "upgrades run from {} to {}, not to {}",
            format_version(FLOOR),
            format_version(UPGRADE_CEILING),
            format_version(to)
        )));
    }
    let from = file.header.version();
    if from >= to {
        return Ok(None);
    }
    let Some(stream) = file.stream() else {
        return Err(Error::file(
            "its command stream does not parse, so an upgrade cannot be checked".to_owned(),
        ));
    };

    // Work on the serialised bytes: the writer has already moved any embedded
    // GD3 tag out of the header, so everything past `data_start` is stream+tag.
    let mut bytes = crate::vgm::file::write(file)?;
    let written = crate::vgm::file::read(&file.name, &bytes)?;
    let data_start = written.header.data_start();
    let grow = UPGRADED_HEADER_SIZE.saturating_sub(data_start);
    bytes.splice(data_start..data_start, std::iter::repeat_n(0u8, grow));
    let new_start = data_start + grow;

    put_u32(&mut bytes, offset::VERSION, to);
    put_u32(
        &mut bytes,
        offset::DATA_OFFSET,
        (new_start - offset::DATA_OFFSET) as u32,
    );
    if let Some(loop_at) = written.header.loop_offset() {
        put_u32(
            &mut bytes,
            offset::LOOP_OFFSET,
            (loop_at + grow - offset::LOOP_OFFSET) as u32,
        );
    }
    if from < 0x0000_0110 {
        // The reader may have retargeted the shared FM clock; give it its own
        // field, which a 1.10+ reader takes at face value.
        let shared = u32_at(&bytes, SHARED_FM_CLOCK);
        if let Some(chip) = file
            .header
            .chips()
            .iter()
            .find(|chip| matches!(chip.kind, ChipKind::Ym2612 | ChipKind::Ym2151))
            && u32_at(&bytes, chip.kind.clock_offset()) == 0
            && shared != 0
        {
            put_u32(&mut bytes, chip.kind.clock_offset(), shared);
            put_u32(&mut bytes, SHARED_FM_CLOCK, 0);
        }
    }
    let eof = bytes.len();
    put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);
    if let Some(tag_at) = written.header.gd3_offset() {
        put_u32(
            &mut bytes,
            offset::GD3,
            (tag_at + grow - offset::GD3) as u32,
        );
    }

    let upgraded = crate::vgm::file::read(&file.name, &bytes)?;
    let changed = upgrade_changes(file, stream, &upgraded, grow);
    if !changed.is_empty() {
        return Err(Error::file(format!(
            "upgrading to {} would change its {}",
            format_version(to),
            changed.join(", ")
        )));
    }
    Ok(Some(upgraded))
}

/// `file` given a volume-modifier slot players will read, by [`upgrade`] to
/// [`UPGRADE_CEILING`]. `Ok(None)` when it already has one
/// ([`VgmHeader::has_volume_modifier_slot`]) -- including a v1.50 or v1.51 file
/// whose header runs to `0x80`, which players honour as it is.
///
/// # Errors
/// If [`upgrade`] refuses, or the file already declares 1.60 or later with a
/// header that stops short of `0x7C`, which no upgrade reaches.
pub fn upgrade_for_volume_modifier(file: &VgmFile) -> Result<Option<VgmFile>> {
    if file.header.has_volume_modifier_slot() {
        return Ok(None);
    }
    match upgrade(file, UPGRADE_CEILING)? {
        Some(upgraded) => Ok(Some(upgraded)),
        None => Err(Error::file(format!(
            "its v{} header ends at {:#X}, before the volume modifier, and only an \
             older file can be upgraded to make room",
            file.header.version_string(),
            file.header.data_start()
        ))),
    }
}

/// The YM2413's clock, which 1.00/1.01 shared with the YM2612 and YM2151.
const SHARED_FM_CLOCK: usize = 0x10;

/// What differs, in playback terms, between `original` and its `upgraded`
/// rewrite, whose data sits `grow` bytes later. Empty when nothing does.
fn upgrade_changes(
    original: &VgmFile,
    stream: &VgmStream,
    upgraded: &VgmFile,
    grow: usize,
) -> Vec<&'static str> {
    let mut changed = Vec::new();
    if upgraded.header.chips() != original.header.chips() {
        changed.push("chips");
    }
    if upgraded.header.settings() != original.header.settings() {
        changed.push("chip settings");
    }
    let same_stream = upgraded.stream().is_some_and(|new| {
        new.raw() == stream.raw()
            && new.len() == stream.len()
            && new.total_samples() == stream.total_samples()
    });
    if !same_stream {
        changed.push("command stream");
    }
    if upgraded.header.total_samples() != original.header.total_samples() {
        changed.push("length");
    }
    let original_loop = original.header.loop_offset().map(|at| at + grow);
    if upgraded.header.loop_offset() != original_loop
        || upgraded.header.loop_samples() != original.header.loop_samples()
    {
        changed.push("loop");
    }
    if upgraded.tag != original.tag {
        changed.push("tag");
    }
    changed
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    bytes.get(at..at + 4).map_or(0, |slice| {
        u32::from_le_bytes(slice.try_into().expect("four bytes"))
    })
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A header declaring `chips`, at `version`, with `stream` as its body.
    fn vgm(version: u32, chips: &[(ChipKind, u32)], stream: &[u8]) -> VgmFile {
        fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(b"Vgm ");
        put_u32(&mut bytes, 0x08, version);
        put_u32(&mut bytes, 0x34, 0x100 - 0x34);
        for (kind, clock) in chips {
            put_u32(&mut bytes, kind.clock_offset(), *clock);
        }
        bytes.extend_from_slice(stream);
        let eof = bytes.len();
        put_u32(&mut bytes, 0x04, (eof - 4) as u32);
        crate::vgm::file::read("test.vgm", &bytes).expect("a walkable VGM")
    }

    fn minimum_of(file: &VgmFile) -> u32 {
        minimum_version(&file.header, file.stream())
    }

    #[test]
    fn an_ordinary_opl_file_needs_far_less_than_it_claims() {
        // A YM3812's clock field sits at 0x50, and the header only grew that far
        // at 1.51 -- so the chip that predates the format still pins the version
        // there, and nothing in this file needs more.
        let file = vgm(
            0x171,
            &[(ChipKind::Ym3812, 3_579_545)],
            &[0x5A, 0x20, 0x01, 0x66],
        );
        assert_eq!(
            minimum_of(&file),
            0x0000_0151,
            "a 1.71 stamp on a 1.51 file"
        );
    }

    #[test]
    fn an_empty_header_needs_only_the_floor() {
        // Nothing clocked, nothing written: the data-offset field is the only
        // thing this writer insists on.
        let file = vgm(0x171, &[], &[0x66]);
        assert_eq!(minimum_of(&file), FLOOR);
    }

    #[test]
    fn content_version_ignores_the_writer_floor() {
        // A YM2612-only stream with nothing past 1.50 in it: its genuine content
        // need is below the floor the writer adds, so the audit sees the truth.
        let file = vgm(0x171, &[(ChipKind::Ym2612, 7_670_454)], &[0x66]);
        assert!(
            content_version(&file.header, file.stream()) < FLOOR,
            "content alone needs less than the writer's floor"
        );
        assert_eq!(
            minimum_version(&file.header, file.stream()),
            FLOOR,
            "but the writer still never goes below the floor"
        );
    }

    #[test]
    fn a_chip_carries_its_own_introduction() {
        // The C352 is a 1.71 chip whatever else the file does.
        let file = vgm(0x171, &[(ChipKind::C352, 24_192_000)], &[0x66]);
        assert_eq!(minimum_of(&file), 0x0000_0171);
        assert_eq!(ChipKind::C352.since_version(), 0x0000_0171);
    }

    #[test]
    fn the_dac_stream_commands_need_1_60() {
        // `0x90 ss tt pp cc`: the stream setup.
        let file = vgm(
            0x171,
            &[(ChipKind::Ym2612, 7_670_454)],
            &[0x90, 0x00, 0x02, 0x00, 0x2A, 0x66],
        );
        assert_eq!(minimum_of(&file), 0x0000_0160);
    }

    #[test]
    fn an_uncompressed_data_block_is_1_50_and_a_compressed_one_is_1_60() {
        let mut plain = vec![0x67, 0x66, 0x00];
        plain.extend_from_slice(&2u32.to_le_bytes());
        plain.extend_from_slice(&[1, 2, 0x66]);
        let file = vgm(0x171, &[(ChipKind::Ym2612, 7_670_454)], &plain);
        assert_eq!(minimum_of(&file), FLOOR);

        let mut packed = vec![0x67, 0x66, 0x40];
        packed.extend_from_slice(&2u32.to_le_bytes());
        packed.extend_from_slice(&[1, 2, 0x66]);
        let file = vgm(0x171, &[(ChipKind::Ym2612, 7_670_454)], &packed);
        assert_eq!(minimum_of(&file), 0x0000_0160);
    }

    #[test]
    fn a_volume_modifier_needs_1_50_and_a_loop_modifier_1_51() {
        let mut file = vgm(0x171, &[(ChipKind::Ym3812, 3_579_545)], &[0x66]);
        assert_eq!(minimum_of(&file), 0x0000_0151, "the chip's own field");

        file.header.set_loop_counts(0, 3);
        assert_eq!(
            minimum_of(&file),
            0x0000_0151,
            "a loop modifier needs no more"
        );

        // Players read the volume modifier from 1.50 on, so it raises nothing
        // past the chip's own 1.51 -- and only a loop base needs 1.60.
        file.header.set_volume_modifier(0x20);
        assert_eq!(minimum_of(&file), 0x0000_0151, "a volume modifier neither");

        file.header.set_loop_counts(1, 3);
        assert_eq!(minimum_of(&file), 0x0000_0160, "but a loop base does");
    }

    #[test]
    fn a_downgrade_is_refused_with_a_reason() {
        let file = vgm(0x171, &[(ChipKind::C352, 24_192_000)], &[0x66]);
        assert!(!can_downgrade_to(&file.header, file.stream(), 0x0000_0151));
        let why = blockers(&file.header, file.stream(), 0x0000_0151);
        assert_eq!(why.len(), 1);
        assert!(why[0].contains("C352"), "{why:?}");
        assert!(why[0].contains("1.71"), "{why:?}");

        // And allowed where nothing would be lost.
        assert!(can_downgrade_to(&file.header, file.stream(), 0x0000_0171));
        assert!(blockers(&file.header, file.stream(), 0x0000_0171).is_empty());
    }

    #[test]
    fn a_command_blocks_a_downgrade_too() {
        let file = vgm(
            0x171,
            &[(ChipKind::Ym2612, 7_670_454)],
            &[0x90, 0x00, 0x02, 0x00, 0x2A, 0x66],
        );
        let why = blockers(&file.header, file.stream(), FLOOR);
        assert_eq!(why.len(), 1);
        assert!(why[0].contains("command"), "{why:?}");
        assert!(why[0].contains("1.60"), "{why:?}");
    }

    /// A file of `version` whose header is `header_len` bytes (`0x40` before
    /// 1.50, where the data offset is implied), clocking `chips`, with `stream`
    /// as its body and a loop at the stream's start.
    fn old_vgm(version: u32, header_len: usize, chips: &[(usize, u32)], stream: &[u8]) -> VgmFile {
        let mut bytes = vec![0u8; header_len];
        bytes[..4].copy_from_slice(b"Vgm ");
        put_u32(&mut bytes, 0x08, version);
        if version >= FLOOR {
            put_u32(&mut bytes, 0x34, (header_len - 0x34) as u32);
        }
        for &(at, clock) in chips {
            put_u32(&mut bytes, at, clock);
        }
        put_u32(&mut bytes, 0x1C, (header_len - 0x1C) as u32); // loop at the data
        bytes.extend_from_slice(stream);
        let eof = bytes.len();
        put_u32(&mut bytes, 0x04, (eof - 4) as u32);
        let mut file = crate::vgm::file::read("old.vgm", &bytes).expect("a walkable VGM");
        let samples = file.stream().expect("a stream").total_samples() as u32;
        file.header.set_total_samples(samples);
        file.header.set_loop(file.header.loop_offset(), samples);
        file
    }

    /// Two SN76489 writes and a one-frame wait, then the end marker.
    const SN_STREAM: [u8; 6] = [0x50, 0x9F, 0x62, 0x50, 0xBF, 0x66];

    #[test]
    fn a_long_1_51_header_is_only_restamped() {
        let file = old_vgm(0x151, 0x80, &[(0x0C, 3_579_545)], &SN_STREAM);
        let upgraded = upgrade(&file, UPGRADE_CEILING)
            .unwrap()
            .expect("it was old");
        assert_eq!(upgraded.header.version(), 0x160);
        assert_eq!(upgraded.header.data_start(), 0x80, "no growth needed");
        assert_eq!(upgraded.header.loop_offset(), file.header.loop_offset());
        assert_eq!(upgraded.body.raw(), file.body.raw());
    }

    #[test]
    fn a_long_1_51_header_already_has_a_modifier_slot() {
        // Players read 0x7C wherever the header reaches it, whatever the version.
        let file = old_vgm(0x151, 0x80, &[(0x0C, 3_579_545)], &SN_STREAM);
        assert!(file.header.has_volume_modifier_slot());
        assert!(upgrade_for_volume_modifier(&file).unwrap().is_none());
    }

    #[test]
    fn a_header_without_a_modifier_slot_is_upgraded_to_one() {
        for (version, header_len) in [(0x110, 0x40), (0x150, 0x40), (0x151, 0x7C)] {
            let file = old_vgm(version, header_len, &[(0x0C, 3_579_545)], &SN_STREAM);
            assert!(!file.header.has_volume_modifier_slot(), "{version:#X}");
            let mut upgraded = upgrade_for_volume_modifier(&file)
                .unwrap()
                .expect("it had no slot");
            assert_eq!(upgraded.header.version(), UPGRADE_CEILING);
            assert!(upgraded.header.set_volume_modifier(0x20), "{version:#X}");
        }
    }

    #[test]
    fn a_short_1_60_header_cannot_be_given_a_modifier_slot() {
        let file = old_vgm(0x160, 0x40, &[(0x0C, 3_579_545)], &SN_STREAM);
        let error = upgrade_for_volume_modifier(&file).unwrap_err();
        assert!(error.to_string().contains("0x40"), "{error}");
    }

    #[test]
    fn a_short_1_10_header_grows_and_its_pointers_follow() {
        let mut file = old_vgm(0x110, 0x40, &[(0x0C, 3_579_545)], &SN_STREAM);
        file.tag = Some(crate::vgm::Gd3Tag {
            track_name_en: "Title".to_owned(),
            ..Default::default()
        });
        assert_eq!(file.header.loop_offset(), Some(0x40));

        let upgraded = upgrade(&file, UPGRADE_CEILING)
            .unwrap()
            .expect("it was old");

        assert_eq!(upgraded.header.version(), 0x160);
        assert_eq!(upgraded.header.data_start(), 0x80);
        assert_eq!(upgraded.header.loop_offset(), Some(0x80), "the loop moved");
        assert_eq!(upgraded.header.loop_samples(), file.header.loop_samples());
        assert_eq!(upgraded.tag, file.tag);
        assert_eq!(upgraded.body.raw(), file.body.raw());
        // And now the modifier has a slot, which survives a round trip.
        let mut levelled = upgraded;
        assert!(levelled.header.set_volume_modifier(0x20));
        let bytes = crate::vgm::file::write(&levelled).unwrap();
        let reread = crate::vgm::file::read("x.vgm", &bytes).unwrap();
        assert_eq!(reread.header.volume_modifier(), 0x20);
    }

    #[test]
    fn a_1_01_shared_fm_clock_moves_to_the_chip_it_meant() {
        // A YM2612 write, with the clock in the 1.01 shared field at 0x10.
        let file = old_vgm(
            0x101,
            0x40,
            &[(0x10, 7_670_454)],
            &[0x52, 0x28, 0xF0, 0x62, 0x66],
        );
        assert!(
            file.header.has_chip(ChipKind::Ym2612),
            "the reader retargets"
        );

        let upgraded = upgrade(&file, UPGRADE_CEILING)
            .unwrap()
            .expect("it was old");

        assert!(upgraded.header.has_chip(ChipKind::Ym2612));
        assert!(!upgraded.header.has_chip(ChipKind::Ym2413));
        let raw = upgraded.header.raw();
        assert_eq!(u32_at(raw, 0x2C), 7_670_454, "the YM2612's own field");
        assert_eq!(u32_at(raw, 0x10), 0, "and the shared one cleared");
    }

    #[test]
    fn a_1_01_ym2413_keeps_its_clock() {
        let file = old_vgm(
            0x101,
            0x40,
            &[(0x10, 3_579_545)],
            &[0x51, 0x30, 0x10, 0x62, 0x66],
        );
        let upgraded = upgrade(&file, UPGRADE_CEILING)
            .unwrap()
            .expect("it was old");
        assert_eq!(upgraded.header.chips(), file.header.chips());
        assert_eq!(u32_at(upgraded.header.raw(), 0x10), 3_579_545);
    }

    #[test]
    fn a_reserved_command_that_changes_width_refuses_the_upgrade() {
        // `0x41 xx` is two bytes before 1.60 and three from it on, so the
        // restamped stream would desynchronise.
        let file = old_vgm(
            0x151,
            0x80,
            &[(0x0C, 3_579_545)],
            &[0x41, 0x00, 0x50, 0x9F, 0x62, 0x66],
        );
        let error = upgrade(&file, UPGRADE_CEILING).unwrap_err();
        assert!(error.to_string().contains("command stream"), "got {error}");
    }

    #[test]
    fn a_current_file_needs_no_upgrade_and_targets_are_bounded() {
        let file = vgm(0x171, &[(ChipKind::Ym3812, 3_579_545)], &[0x66]);
        assert!(upgrade(&file, UPGRADE_CEILING).unwrap().is_none());
        assert!(upgrade(&file, 0x171).is_err(), "past the ceiling");
        assert!(upgrade(&file, 0x110).is_err(), "below the floor");
    }
}
