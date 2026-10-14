//! Changing one row of a VGM, or adding rows: the splices behind Edit
//! Instruction and Insert Instruction.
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
//! [`VgmFile::splice`]: crate::vgm::VgmFile::splice

use crate::error::{Error, Result};
use crate::vgm::data::command;
use crate::vgm::header::{ChipKind, VgmHeader};
use crate::vgm::stream::{ChipTarget, END_OF_DATA, VgmCommand, command_size};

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
