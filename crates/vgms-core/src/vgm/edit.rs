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
//! [`VgmFile::splice`]: crate::vgm::VgmFile::splice

use crate::error::{Error, Result};
use crate::vgm::stream::{END_OF_DATA, command_size};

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
