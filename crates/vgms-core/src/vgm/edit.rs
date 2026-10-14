//! Changing one row of a VGM, or adding rows: the splices behind Edit
//! Instruction, Insert Instruction and Insert Note Cut-offs.
//!
//! An edit is described here and carried out by [`VgmFile::splice`], which is
//! the one place that also brings the header back into step.
//!
//! # Where a loop boundary goes
//!
//! A loop point, and a deliberately short loop end, sit *between* two rows. A
//! row inserted anywhere else is plainly on one side of them. A row inserted
//! exactly on one joins the row it was inserted next to: above the first row
//! of the loop, it is in the loop; below the last row before it, it is not.
//! [`InsertSide`] says which, and [`slide_boundary`] is the rule.
//!
//! # Which chips can be written
//!
//! Everything chip-specific is in the `match`es below: which of a file's
//! chips (and their instances and ports) a row may be written to, and how a
//! write to each is spelled. Only the YM3812 and the YMF262 are filled in. A
//! chip with no arm is not offered, so adding one is a matter of adding its
//! arms. A wait has no chip and is always editable.
//!
//! # Note cut-offs
//!
//! [`cut_offs`] keys off every voice sounding at a row: the writes that clear
//! each set key-on bit, and nothing for a voice already silent. A key-off
//! starts each voice's release, as the instrument has it; a long release
//! rings on. It reads the state the stream has reached the first time it
//! gets to the row; inside a loop it runs on every pass, and keys off what is
//! sounding then.
//!
//! [`VgmFile::splice`]: crate::vgm::VgmFile::splice

use crate::chip_state::{Cell, ChipState};
use crate::error::{Error, Result};
use crate::opl_patch::slots::{
    ChannelId, FEEDBACK_CONNECTION, FREQUENCY_LOW, KEY_ON, KEY_ON_BIT, OPERATOR_REGISTERS,
    RHYTHM_BIT, slot_owner,
};
use crate::song::Bank;
use crate::vgm::data::command;
use crate::vgm::header::{ChipKind, VgmHeader};
use crate::vgm::stream::{ChipTarget, END_OF_DATA, VgmCommand, VgmStream, command_size};

/// The OPL's rhythm register, whose low five bits key the drums.
const RHYTHM: u16 = 0xBD;
/// The drum key bits of [`RHYTHM`]: bass drum, snare, tom, cymbal, hi-hat.
const DRUM_KEYS: u16 = 0x1F;
/// The melodic channels on each OPL register file.
const OPL_CHANNELS: u16 = 9;

/// The longest wait one row can hold, in samples.
pub const MAX_WAIT: u32 = u16::MAX as u32;

/// The opcode-table distance from a chip's first instance to its second, for
/// the `0x5X` family (`0x5A` -> `0xAA`).
const SECOND_INSTANCE: u8 = 0x50;

/// The ports a chip's writes can be made to, or none for a chip this module
/// cannot spell a write for.
const fn ports(kind: ChipKind) -> &'static [u8] {
    match kind {
        ChipKind::Ym3812 => &[0],
        ChipKind::Ymf262 => &[0, 1],
        _ => &[],
    }
}

/// The opcode of a write to `target`'s first instance.
const fn first_instance_opcode(target: ChipTarget) -> Option<u8> {
    match (target.kind, target.port) {
        (ChipKind::Ym3812, 0) => Some(command::YM3812),
        (ChipKind::Ymf262, 0) => Some(command::YMF262_PORT_0),
        (ChipKind::Ymf262, 1) => Some(command::YMF262_PORT_1),
        _ => None,
    }
}

/// Every chip, instance and port the file declares that a row may be written
/// to: the first instance before the second, ports in order, chips in header
/// order.
#[must_use]
pub fn editable_targets(header: &VgmHeader) -> Vec<ChipTarget> {
    let mut targets = Vec::new();
    for chip in header.chips() {
        let instances: &[u8] = if chip.dual { &[0, 1] } else { &[0] };
        for &instance in instances {
            for &port in ports(chip.kind) {
                targets.push(ChipTarget {
                    kind: chip.kind,
                    instance,
                    port,
                });
            }
        }
    }
    targets
}

/// Whether the file declares any chip a row may be written to --
/// [`editable_targets`] not empty, without building the list (the menu asks
/// every frame).
#[must_use]
pub fn has_editable_target(header: &VgmHeader) -> bool {
    header
        .chips()
        .iter()
        .any(|chip| !ports(chip.kind).is_empty())
}

/// The register and value limits of a write to `target`, inclusive: the
/// largest address and the largest value.
#[must_use]
pub const fn write_limits(target: ChipTarget) -> Option<(u16, u16)> {
    match first_instance_opcode(target) {
        Some(_) => Some((0xFF, 0xFF)),
        None => None,
    }
}

/// The command that writes `data` to register `addr` of `target`, or `None`
/// for a target this module cannot spell, or values out of its range.
#[must_use]
pub fn encode_write(target: ChipTarget, addr: u16, data: u16) -> Option<Box<[u8]>> {
    let opcode = first_instance_opcode(target)?;
    let (max_addr, max_data) = write_limits(target)?;
    if addr > max_addr || data > max_data {
        return None;
    }
    let opcode = match target.instance {
        0 => opcode,
        1 => opcode + SECOND_INSTANCE,
        _ => return None,
    };
    Some(Box::new([opcode, addr as u8, data as u8]))
}

/// The command that waits `samples`, in its shortest form, or `None` past
/// [`MAX_WAIT`].
#[must_use]
pub fn encode_wait(samples: u32) -> Option<Box<[u8]>> {
    Some(match samples {
        1..=16 => Box::new([command::SHORT_WAIT_BASE + (samples - 1) as u8]),
        command::SAMPLES_60TH => Box::new([command::WAIT_60TH]),
        command::SAMPLES_50TH => Box::new([command::WAIT_50TH]),
        _ => {
            let samples = u16::try_from(samples).ok()?;
            let [low, high] = samples.to_le_bytes();
            Box::new([command::WAIT, low, high])
        }
    })
}

/// Where register `addr` of `target` acts, for a reader: `"channel 4"`,
/// `"channel 2, carrier"`, or `None` for a register that belongs to the whole
/// chip (or a chip this module does not map).
#[must_use]
pub fn register_place(target: ChipTarget, addr: u16) -> Option<String> {
    match target.kind {
        // A dual OPL2's second chip is the high bank, as the bank column and
        // the mixer number it (channels 10 to 18); an OPL3's is port 1.
        ChipKind::Ym3812 => opl_register_place(target.instance, addr),
        ChipKind::Ymf262 => opl_register_place(target.port, addr),
        _ => None,
    }
}

/// Whether a write to register `addr` of `target` reaches anything. False
/// for the OPL's operator-group addresses that are no operator's (`0x26`,
/// `0x27`, `0x2E`, ...): the chip ignores them. True for any chip this module
/// does not map.
#[must_use]
pub fn reaches_chip(target: ChipTarget, addr: u16) -> bool {
    match target.kind {
        ChipKind::Ym3812 | ChipKind::Ymf262 => {
            operator_offset(addr).is_none_or(|offset| slot_owner(offset).is_some())
        }
        _ => true,
    }
}

/// `addr`'s offset into the OPL operator group it falls in, if any. Each
/// group spans 0x20 addresses (0xE0's runs to the top).
fn operator_offset(addr: u16) -> Option<u8> {
    let addr = u8::try_from(addr).ok()?;
    OPERATOR_REGISTERS
        .iter()
        .find_map(|&base| addr.checked_sub(base).filter(|&offset| offset < 0x20))
}

/// An OPL's: the operator groups name a channel and its operator, the
/// channel groups a channel. The high register file (`bank` 1) holds
/// channels 10 to 18.
fn opl_register_place(bank: u8, addr: u16) -> Option<String> {
    let addr = u8::try_from(addr).ok()?;
    let bank = Bank::from_bit(bank);
    let channel = |index: u8| ChannelId::new(bank, index).number();
    if let Some(offset) = operator_offset(u16::from(addr)) {
        let (index, operator) = slot_owner(offset)?;
        let operator = if operator == 0 {
            "modulator"
        } else {
            "carrier"
        };
        return Some(format!("channel {}, {operator}", channel(index)));
    }
    [FREQUENCY_LOW, KEY_ON, FEEDBACK_CONNECTION]
        .into_iter()
        .find(|&base| (base..base + OPL_CHANNELS as u8).contains(&addr))
        .map(|base| format!("channel {}", channel(addr - base)))
}

/// Whether a row holding `command` can be edited: a wait, or a write to a
/// target [`encode_write`] can spell.
#[must_use]
pub fn is_editable(command: VgmCommand) -> bool {
    match command {
        VgmCommand::Wait(_) => true,
        VgmCommand::Write { target, .. } => first_instance_opcode(target).is_some(),
        _ => false,
    }
}

/// The rows that key off every voice sounding just before row `row`: one
/// write per sounding voice, chips in header order, the first instance before
/// the second, ports in order. Empty when nothing sounds there, or the file
/// has no chip this module can key off.
#[must_use]
pub fn cut_offs(stream: &VgmStream, header: &VgmHeader, row: usize) -> Vec<Box<[u8]>> {
    let state = ChipState::fold(stream, row);
    editable_targets(header)
        .into_iter()
        .flat_map(|target| {
            key_offs(target, &state)
                .into_iter()
                .filter_map(move |(addr, data)| encode_write(target, addr, data))
        })
        .collect()
}

/// The `(register, value)` writes that key off what `target` is sounding.
fn key_offs(target: ChipTarget, state: &ChipState) -> Vec<(u16, u16)> {
    match target.kind {
        ChipKind::Ym3812 | ChipKind::Ymf262 => opl_key_offs(target, state),
        _ => Vec::new(),
    }
}

/// An OPL's: each channel's `0xB0` with its key-on bit clear (block and
/// F-number kept, so the release keeps its pitch), and the drums' keys in
/// `0xBD` (the depth bits and rhythm mode kept). A 4-op pair keys on through
/// its first channel, which this covers like any other. The rhythm register
/// is on the first register file only.
fn opl_key_offs(target: ChipTarget, state: &ChipState) -> Vec<(u16, u16)> {
    let value = |addr| {
        state.value(Cell {
            chip: target.kind,
            instance: target.instance,
            port: target.port,
            addr,
        })
    };
    let key_on = u16::from(KEY_ON_BIT);
    let mut writes: Vec<(u16, u16)> = (0..OPL_CHANNELS)
        .map(|channel| u16::from(KEY_ON) + channel)
        .filter_map(|addr| {
            value(addr)
                .filter(|data| data & key_on != 0)
                .map(|data| (addr, data & !key_on))
        })
        .collect();
    if target.port == 0
        && let Some(data) = value(RHYTHM)
        && data & u16::from(RHYTHM_BIT) != 0
        && data & DRUM_KEYS != 0
    {
        writes.push((RHYTHM, data & !DRUM_KEYS));
    }
    writes
}

/// Which row new rows were inserted next to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertSide {
    /// Above row `at`: they join that row's side of a boundary at `at`.
    Above,
    /// Below row `at - 1`: they join that row's side.
    Below,
}

/// One change to a stream's rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEdit {
    /// Row `index` becomes `bytes`, one command.
    Replace { index: usize, bytes: Box<[u8]> },
    /// `rows`, one command each, go in so that the first becomes row `at`.
    /// `at` may be the stream's length: they go before the end marker.
    Insert {
        at: usize,
        rows: Vec<Box<[u8]>>,
        side: InsertSide,
    },
}

/// Where a boundary at `boundary` (between rows `boundary - 1` and
/// `boundary`) moves to when `count` rows go in at `at`, inserted on `side`.
#[must_use]
pub fn slide_boundary(boundary: usize, at: usize, count: usize, side: InsertSide) -> usize {
    if at < boundary || (at == boundary && side == InsertSide::Below) {
        boundary + count
    } else {
        boundary
    }
}

/// Checks that `bytes` is exactly one command a stream of `version` can hold.
///
/// # Errors
/// If `bytes` is empty, is the end marker, or is not one command long.
pub(crate) fn check_command(bytes: &[u8], version: u32) -> Result<()> {
    if bytes.first() == Some(&END_OF_DATA) {
        return Err(Error::file("the end-of-data marker is not a row"));
    }
    match command_size(bytes, version) {
        Ok(size) if size == bytes.len() => Ok(()),
        _ => Err(Error::file("not exactly one VGM command")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_boundary_moves_only_for_rows_on_its_near_side() {
        // Rows inserted before the boundary push it down.
        assert_eq!(slide_boundary(5, 2, 3, InsertSide::Above), 8);
        assert_eq!(slide_boundary(5, 2, 3, InsertSide::Below), 8);
        // Rows inserted after it leave it alone.
        assert_eq!(slide_boundary(5, 6, 3, InsertSide::Above), 5);
        assert_eq!(slide_boundary(5, 6, 3, InsertSide::Below), 5);
        // On it: above row 5 is the far side, below row 4 the near one.
        assert_eq!(slide_boundary(5, 5, 3, InsertSide::Above), 5);
        assert_eq!(slide_boundary(5, 5, 3, InsertSide::Below), 8);
    }

    /// The header of a file declaring `chips`, each `(kind, dual)`.
    fn header(chips: &[(ChipKind, bool)]) -> VgmHeader {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        bytes[0x08..0x0C].copy_from_slice(&0x161u32.to_le_bytes());
        bytes[0x34..0x38].copy_from_slice(&(0x100u32 - 0x34).to_le_bytes());
        for &(kind, dual) in chips {
            let clock = 3_579_545u32 | if dual { 0x4000_0000 } else { 0 };
            let at = kind.clock_offset();
            bytes[at..at + 4].copy_from_slice(&clock.to_le_bytes());
        }
        bytes.push(END_OF_DATA);
        crate::vgm::file::read("h.vgm", &bytes).unwrap().header
    }

    fn target(kind: ChipKind, instance: u8, port: u8) -> ChipTarget {
        ChipTarget {
            kind,
            instance,
            port,
        }
    }

    #[test]
    fn only_the_files_own_opl_chips_are_offered() {
        assert_eq!(
            editable_targets(&header(&[(ChipKind::Ym3812, false)])),
            [target(ChipKind::Ym3812, 0, 0)]
        );
        assert_eq!(
            editable_targets(&header(&[(ChipKind::Ym3812, true)])),
            [
                target(ChipKind::Ym3812, 0, 0),
                target(ChipKind::Ym3812, 1, 0)
            ]
        );
        assert_eq!(
            editable_targets(&header(&[(ChipKind::Ymf262, false)])),
            [
                target(ChipKind::Ymf262, 0, 0),
                target(ChipKind::Ymf262, 0, 1)
            ]
        );
        // A chip this module cannot spell a write for is left out.
        assert_eq!(
            editable_targets(&header(&[
                (ChipKind::Sn76489, false),
                (ChipKind::Ym3812, false)
            ])),
            [target(ChipKind::Ym3812, 0, 0)]
        );
        assert!(editable_targets(&header(&[(ChipKind::Ym2612, false)])).is_empty());

        // The cheap question agrees with the list.
        for chips in [
            &[(ChipKind::Ym3812, false)][..],
            &[(ChipKind::Sn76489, false), (ChipKind::Ymf262, true)],
            &[(ChipKind::Ym2612, false)],
            &[],
        ] {
            let header = header(chips);
            assert_eq!(
                has_editable_target(&header),
                !editable_targets(&header).is_empty(),
                "{chips:?}"
            );
        }
    }

    /// Every write this module spells decodes back to the same write.
    #[test]
    fn a_spelled_write_decodes_to_itself() {
        let targets = editable_targets(&header(&[
            (ChipKind::Ym3812, true),
            (ChipKind::Ymf262, true),
        ]));
        assert_eq!(targets.len(), 6);
        for target in targets {
            for (addr, data) in [(0x00, 0x00), (0xB3, 0x2A), (0xFF, 0xFF)] {
                let bytes = encode_write(target, addr, data).unwrap();
                assert_eq!(
                    crate::vgm::stream::decode(&bytes),
                    VgmCommand::Write { target, addr, data },
                    "{}",
                    target.label()
                );
                assert!(check_command(&bytes, 0x161).is_ok());
                assert!(is_editable(crate::vgm::stream::decode(&bytes)));
            }
            assert!(encode_write(target, 0x100, 0).is_none());
            assert!(encode_write(target, 0, 0x100).is_none());
        }
        assert!(encode_write(target(ChipKind::Ym2612, 0, 0), 0x28, 0).is_none());
        assert!(encode_write(target(ChipKind::Ymf262, 0, 2), 0x28, 0).is_none());
    }

    #[test]
    fn a_wait_is_spelled_in_its_shortest_form() {
        for samples in [0, 1, 16, 17, 735, 882, 1000, MAX_WAIT] {
            let bytes = encode_wait(samples).unwrap();
            assert_eq!(
                crate::vgm::stream::decode(&bytes),
                VgmCommand::Wait(samples)
            );
            assert!(check_command(&bytes, 0x161).is_ok());
        }
        assert_eq!(&*encode_wait(1).unwrap(), [0x70]);
        assert_eq!(&*encode_wait(16).unwrap(), [0x7F]);
        assert_eq!(&*encode_wait(735).unwrap(), [0x62]);
        assert_eq!(&*encode_wait(0).unwrap(), [0x61, 0, 0]);
        assert!(encode_wait(MAX_WAIT + 1).is_none());
    }

    #[test]
    fn an_opl_register_names_its_channel_and_operator() {
        let opl2 = target(ChipKind::Ym3812, 0, 0);
        let opl3_high = target(ChipKind::Ymf262, 0, 1);
        let place = |target, addr| register_place(target, addr);
        assert_eq!(place(opl2, 0x20).as_deref(), Some("channel 1, modulator"));
        assert_eq!(place(opl2, 0x43).as_deref(), Some("channel 1, carrier"));
        assert_eq!(place(opl2, 0x95).as_deref(), Some("channel 9, carrier"));
        assert_eq!(place(opl2, 0xA8).as_deref(), Some("channel 9"));
        assert_eq!(place(opl2, 0xB3).as_deref(), Some("channel 4"));
        assert_eq!(place(opl2, 0xC0).as_deref(), Some("channel 1"));
        assert_eq!(place(opl3_high, 0xB0).as_deref(), Some("channel 10"));
        assert_eq!(
            place(opl3_high, 0xE8).as_deref(),
            Some("channel 13, modulator")
        );
        // The chip-wide registers, and the gaps between operator slots.
        assert_eq!(place(opl2, 0xBD), None);
        assert_eq!(place(opl2, 0x01), None);
        assert_eq!(place(opl2, 0x26), None);
        assert_eq!(place(target(ChipKind::Ym2612, 0, 0), 0x30), None);

        // A dual OPL2's second chip is the high bank: channels 10 to 18, as
        // the mixer and the bank column number them.
        let second_opl2 = target(ChipKind::Ym3812, 1, 0);
        assert_eq!(place(second_opl2, 0xB3).as_deref(), Some("channel 13"));
        assert_eq!(
            place(second_opl2, 0x43).as_deref(),
            Some("channel 10, carrier")
        );

        assert!(!reaches_chip(opl2, 0x26), "between operator slots");
        assert!(!reaches_chip(opl2, 0xFF));
        assert!(reaches_chip(opl2, 0x35));
        assert!(reaches_chip(opl2, 0xBD));
        assert!(reaches_chip(target(ChipKind::Ym2612, 0, 0), 0x26));
    }

    #[test]
    fn waits_and_spellable_writes_are_editable() {
        assert!(is_editable(VgmCommand::Wait(735)));
        assert!(!is_editable(VgmCommand::DacWrite { wait: 3 }));
        assert!(!is_editable(VgmCommand::Write {
            target: target(ChipKind::Ym2612, 0, 0),
            addr: 0x28,
            data: 0,
        }));
        assert!(!is_editable(VgmCommand::SeekPcm(0)));
    }

    // -- cut-offs ---------------------------------------------------------------

    /// A file declaring `chips` with `stream` (no end marker) for its body.
    fn file(chips: &[(ChipKind, bool)], stream: &[u8]) -> crate::vgm::VgmFile {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        bytes[0x08..0x0C].copy_from_slice(&0x161u32.to_le_bytes());
        bytes[0x34..0x38].copy_from_slice(&(0x100u32 - 0x34).to_le_bytes());
        for &(kind, dual) in chips {
            let clock = 3_579_545u32 | if dual { 0x4000_0000 } else { 0 };
            let at = kind.clock_offset();
            bytes[at..at + 4].copy_from_slice(&clock.to_le_bytes());
        }
        bytes.extend_from_slice(stream);
        bytes.push(END_OF_DATA);
        crate::vgm::file::read("c.vgm", &bytes).unwrap()
    }

    fn cut_at(file: &crate::vgm::VgmFile, row: usize) -> Vec<Vec<u8>> {
        cut_offs(file.stream().unwrap(), &file.header, row)
            .into_iter()
            .map(Vec::from)
            .collect()
    }

    #[test]
    fn each_sounding_channel_is_keyed_off_with_its_pitch_kept() {
        let file = file(
            &[(ChipKind::Ym3812, false)],
            &[
                0x5A, 0xB0, 0x31, // channel 0 on, block 4
                0x5A, 0xB3, 0x2A, // channel 3 on
                0x5A, 0xB5, 0x2E, // channel 5 on
                0x5A, 0xB5, 0x0E, // ... and off again
                0x5A, 0xB8, 0x12, // channel 8 written, never on
                0x61, 0x10, 0x00, // row 5: a wait
            ],
        );
        assert_eq!(
            cut_at(&file, 5),
            [[0x5A, 0xB0, 0x11], [0x5A, 0xB3, 0x0A]],
            "the two still sounding, nothing else"
        );
        assert_eq!(
            cut_at(&file, 1),
            [[0x5A, 0xB0, 0x11]],
            "only what row 0 did"
        );
        assert!(
            cut_at(&file, 0).is_empty(),
            "nothing sounds before the first row"
        );
    }

    #[test]
    fn the_drums_are_keyed_off_in_one_write() {
        let drums = file(
            &[(ChipKind::Ym3812, false)],
            &[
                0x5A, 0xBD, 0xE0, // depths, rhythm mode
                0x5A, 0xBD, 0xF8, // bass drum and snare down
                0x61, 0x10, 0x00,
            ],
        );
        assert_eq!(cut_at(&drums, 2), [[0x5A, 0xBD, 0xE0]]);
        assert!(cut_at(&drums, 1).is_empty(), "no drum is down yet");

        // Without rhythm mode the low bits key nothing.
        let melodic = file(&[(ChipKind::Ym3812, false)], &[0x5A, 0xBD, 0x18]);
        assert!(cut_at(&melodic, 1).is_empty());
    }

    #[test]
    fn every_port_and_instance_is_covered() {
        let opl3 = file(
            &[(ChipKind::Ymf262, false)],
            &[
                0x5E, 0xB2, 0x20, // port 0, channel 2
                0x5F, 0xB2, 0x24, // port 1, channel 2 (channel 11)
                0x5F, 0xBD, 0x3F, // port 1's 0xBD is not the rhythm register
            ],
        );
        assert_eq!(cut_at(&opl3, 3), [[0x5E, 0xB2, 0x00], [0x5F, 0xB2, 0x04]]);

        let dual = file(
            &[(ChipKind::Ym3812, true)],
            &[0x5A, 0xB1, 0x20, 0xAA, 0xB1, 0x21],
        );
        assert_eq!(cut_at(&dual, 2), [[0x5A, 0xB1, 0x00], [0xAA, 0xB1, 0x01]]);
    }

    #[test]
    fn a_chip_with_no_key_offs_gives_none() {
        let mega_drive = file(&[(ChipKind::Ym2612, false)], &[0x52, 0x28, 0xF0]);
        assert!(cut_at(&mega_drive, 1).is_empty());
    }

    #[test]
    fn a_command_must_be_whole_and_alone() {
        assert!(check_command(&[0x5A, 0xB0, 0x20], 0x151).is_ok());
        assert!(check_command(&[0x61, 0x10, 0x00], 0x151).is_ok());
        assert!(check_command(&[0x71], 0x151).is_ok());
        assert!(check_command(&[], 0x151).is_err());
        assert!(check_command(&[0x5A, 0xB0], 0x151).is_err());
        assert!(check_command(&[0x5A, 0xB0, 0x20, 0x71], 0x151).is_err());
        assert!(check_command(&[END_OF_DATA], 0x151).is_err());
    }
}
