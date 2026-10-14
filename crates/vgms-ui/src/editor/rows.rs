//! Changing one row: Edit > Edit Instruction.
//!
//! VGM documents only. A DRO spells its registers through a codemap (v2) or
//! its own escapes (v1), and the owner ruled it out. What a row may hold, and
//! which chips may be written, is `vgms_core::vgm::edit`'s to say; this is the
//! editor's side of it: which row, the undo stack, and the selection.

use vgms_core::undo::SpliceCommands;
use vgms_core::vgm::edit::{self, StreamEdit};
use vgms_core::vgm::{ChipTarget, VgmCommand};

use super::Editor;

/// What one row holds, as Edit Instruction shows and sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowValue {
    /// A register write.
    Write {
        target: ChipTarget,
        addr: u16,
        data: u16,
    },
    /// A wait, in samples.
    Wait(u32),
}

impl RowValue {
    /// What a row holding `command` shows, or `None` for a row that cannot be
    /// edited.
    #[must_use]
    pub fn of(command: VgmCommand) -> Option<Self> {
        if !edit::is_editable(command) {
            return None;
        }
        match command {
            VgmCommand::Write { target, addr, data } => Some(Self::Write { target, addr, data }),
            VgmCommand::Wait(samples) => Some(Self::Wait(samples)),
            _ => None,
        }
    }

    /// The command that holds this, or `None` when it cannot be spelled.
    fn encode(self) -> Option<Box<[u8]>> {
        match self {
            Self::Write { target, addr, data } => edit::encode_write(target, addr, data),
            Self::Wait(samples) => edit::encode_wait(samples),
        }
    }
}

impl Editor {
    /// The row Edit Instruction acts on and what it holds: the one selected
    /// row, when it is a wait or a write this app can spell.
    ///
    /// # Errors
    /// Why there is nothing to edit, worded for the status line.
    pub fn editable_row(&self) -> Result<(usize, RowValue), &'static str> {
        let stream = self
            .vgm
            .as_ref()
            .and_then(vgms_core::VgmFile::stream)
            .ok_or(crate::strings::APP_STATUS_ROWS_VGM_ONLY)?;
        let (Some(index), Some(last)) = (self.selection.first(), self.selection.last()) else {
            return Err(crate::strings::APP_STATUS_EDIT_ONE_ROW);
        };
        if index != last {
            return Err(crate::strings::APP_STATUS_EDIT_ONE_ROW);
        }
        stream
            .get(index)
            .and_then(RowValue::of)
            .map(|value| (index, value))
            .ok_or(crate::strings::APP_STATUS_ROW_NOT_EDITABLE)
    }

    /// The chips, instances and ports a row of the loaded VGM may be written
    /// to. Empty for anything but a VGM whose stream walked.
    #[must_use]
    pub fn row_targets(&self) -> Vec<ChipTarget> {
        self.vgm
            .as_ref()
            .filter(|file| file.stream().is_some())
            .map_or_else(Vec::new, |file| edit::editable_targets(&file.header))
    }

    /// Sets row `index` to `value`, undoably ("Edit Instruction"). Returns
    /// whether anything changed: a value the row already holds is no edit.
    ///
    /// # Errors
    /// If no VGM is loaded, `index` is not an editable row, `value` is not the
    /// same kind of row, or it cannot be spelled.
    pub fn edit_row(&mut self, index: usize, value: RowValue) -> Result<bool, String> {
        let file = self
            .vgm
            .as_mut()
            .ok_or(crate::strings::APP_STATUS_ROWS_VGM_ONLY)?;
        let current = file
            .stream()
            .and_then(|stream| stream.get(index))
            .and_then(RowValue::of)
            .ok_or(crate::strings::APP_STATUS_ROW_NOT_EDITABLE)?;
        if current == value {
            return Ok(false);
        }
        if matches!(current, RowValue::Wait(_)) != matches!(value, RowValue::Wait(_)) {
            return Err(crate::strings::APP_STATUS_ROW_NOT_EDITABLE.to_owned());
        }
        let bytes = value
            .encode()
            .ok_or(crate::strings::APP_STATUS_ROW_VALUE_OUT_OF_RANGE)?;
        self.vgm_undo.execute(
            Box::new(SpliceCommands::new(
                "Edit Instruction",
                StreamEdit::Replace { index, bytes },
            )),
            file,
        );
        self.selection.select_only(index);
        self.bump_revision();
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use vgms_core::vgm::ChipKind;

    use super::*;
    use crate::platform::PickedFile;

    fn loaded(file: &vgms_core::VgmFile) -> Editor {
        let mut editor = Editor::new();
        editor
            .load(PickedFile {
                name: file.name.clone(),
                path: Some(PathBuf::from(format!("C:/songs/{}", file.name))),
                bytes: vgms_core::vgm::file::write(file).unwrap(),
            })
            .unwrap();
        editor
    }

    fn ymf262(port: u8) -> ChipTarget {
        ChipTarget {
            kind: ChipKind::Ymf262,
            instance: 0,
            port,
        }
    }

    #[test]
    fn the_one_selected_write_or_wait_is_editable() {
        let mut editor = loaded(&crate::test_song::instruments_vgm());
        assert_eq!(
            editor.editable_row(),
            Err(crate::strings::APP_STATUS_EDIT_ONE_ROW),
            "nothing selected"
        );
        editor.selection.select_only(0);
        assert_eq!(
            editor.editable_row(),
            Ok((
                0,
                RowValue::Write {
                    target: ymf262(1),
                    addr: 0x05,
                    data: 0x01
                }
            ))
        );
        let wait = (0..editor.len())
            .find(|&index| {
                matches!(
                    editor.vgm().unwrap().stream().unwrap().get(index),
                    Some(VgmCommand::Wait(_))
                )
            })
            .unwrap();
        editor.selection.select_only(wait);
        assert_eq!(editor.editable_row(), Ok((wait, RowValue::Wait(8820))));

        editor.selection.select_range(0, 1);
        assert_eq!(
            editor.editable_row(),
            Err(crate::strings::APP_STATUS_EDIT_ONE_ROW)
        );
    }

    #[test]
    fn a_dro_has_no_editable_rows() {
        let mut editor = Editor::new();
        let song = crate::test_song::tone_song();
        editor
            .load(PickedFile {
                name: song.name.clone(),
                path: None,
                bytes: vgms_core::io::write_song(&song).unwrap(),
            })
            .unwrap();
        editor.selection.select_only(0);
        assert_eq!(
            editor.editable_row(),
            Err(crate::strings::APP_STATUS_ROWS_VGM_ONLY)
        );
        assert!(editor.row_targets().is_empty());
        assert!(editor.edit_row(0, RowValue::Wait(1)).is_err());
    }

    #[test]
    fn an_edit_changes_the_row_and_undoes_exactly() {
        let original = crate::test_song::instruments_vgm_bytes();
        let mut editor = loaded(&crate::test_song::instruments_vgm());
        let revision = editor.revision();
        let edited = RowValue::Write {
            target: ymf262(1),
            addr: 0x05,
            data: 0x00,
        };

        assert_eq!(editor.edit_row(0, edited), Ok(true));
        assert!(editor.revision() > revision);
        assert_eq!(
            editor.vgm().unwrap().stream().unwrap().raw_command(0),
            Some(&[0x5F, 0x05, 0x00][..])
        );
        assert_eq!(editor.undo_description(), Some("Edit Instruction"));
        assert_eq!(editor.selection.first(), Some(0));

        editor.undo();
        assert_eq!(editor.save_bytes().unwrap(), original);
        editor.redo();
        assert_eq!(
            editor.vgm().unwrap().stream().unwrap().raw_command(0),
            Some(&[0x5F, 0x05, 0x00][..])
        );
    }

    #[test]
    fn an_unchanged_value_is_no_edit() {
        let mut editor = loaded(&crate::test_song::instruments_vgm());
        let same = RowValue::Write {
            target: ymf262(1),
            addr: 0x05,
            data: 0x01,
        };
        assert_eq!(editor.edit_row(0, same), Ok(false));
        assert!(!editor.can_undo());
    }

    #[test]
    fn a_wait_stays_a_wait_and_retimes_the_song() {
        let mut editor = loaded(&crate::test_song::instruments_vgm());
        let file = editor.vgm().unwrap();
        // The fixture's header leaves its length at zero; the stream knows.
        let before = u32::try_from(file.stream().unwrap().total_samples()).unwrap();
        let wait = (0..file.len())
            .find(|&index| file.stream().unwrap().get(index) == Some(VgmCommand::Wait(8820)))
            .unwrap();

        assert!(
            editor
                .edit_row(
                    wait,
                    RowValue::Write {
                        target: ymf262(0),
                        addr: 0x20,
                        data: 0
                    }
                )
                .is_err(),
            "a wait cannot become a write"
        );
        assert!(editor.edit_row(wait, RowValue::Wait(70_000)).is_err());

        assert_eq!(editor.edit_row(wait, RowValue::Wait(10)), Ok(true));
        let file = editor.vgm().unwrap();
        assert_eq!(file.header.total_samples(), before - 8810);
        assert_eq!(file.stream().unwrap().raw_command(wait), Some(&[0x79][..]));
    }
}
