//! Changing one row, and adding rows: Edit > Edit Instruction, Insert
//! Instruction and Insert Note Cut-offs.
//!
//! VGM documents only. A DRO spells its registers through a codemap (v2) or
//! its own escapes (v1), and the owner ruled it out. What a row may hold, and
//! which chips may be written, is `vgms_core::vgm::edit`'s to say; this is the
//! editor's side of it: which row, the undo stack, and the selection.

use vgms_core::undo::SpliceCommands;
use vgms_core::vgm::edit::{self, StreamEdit};
use vgms_core::vgm::{ChipTarget, InsertSide, VgmCommand};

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
        match command {
            VgmCommand::Write { target, addr, data } if edit::is_editable(command) => {
                Some(Self::Write { target, addr, data })
            }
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

    /// Whether row `index` is one Edit Instruction can change: a wait, or a
    /// write this app can spell, in a VGM.
    #[must_use]
    pub fn is_editable_row(&self, index: usize) -> bool {
        self.vgm
            .as_ref()
            .and_then(vgms_core::VgmFile::stream)
            .and_then(|stream| stream.get(index))
            .and_then(RowValue::of)
            .is_some()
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

    /// Whether [`Self::row_targets`] would offer anything, without building
    /// it: the menu asks every frame.
    #[must_use]
    pub fn can_insert_rows(&self) -> bool {
        self.vgm
            .as_ref()
            .filter(|file| file.stream().is_some())
            .is_some_and(|file| edit::has_editable_target(&file.header))
    }

    /// Sets row `index` to `value`, undoably ("Edit Instruction"). Returns
    /// whether anything changed: a value the row already holds is no edit.
    ///
    /// # Errors
    /// If no VGM is loaded, `index` is not an editable row, `value` is not the
    /// same kind of row, moves a write to a chip the file does not declare, or
    /// cannot be spelled.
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
        match (current, value) {
            (RowValue::Wait(_), RowValue::Wait(_)) => {}
            // A write keeps its own chip or moves to one the file declares:
            // Insert's rule, which an edit must not be a way round.
            (RowValue::Write { target: own, .. }, RowValue::Write { target, .. }) => {
                if target != own && !edit::editable_targets(&file.header).contains(&target) {
                    return Err(crate::strings::APP_STATUS_EDIT_CHIP_NOT_IN_FILE.to_owned());
                }
            }
            _ => return Err(crate::strings::APP_STATUS_ROW_NOT_EDITABLE.to_owned()),
        }
        let bytes = value
            .encode()
            .ok_or(crate::strings::APP_STATUS_ROW_VALUE_OUT_OF_RANGE)?;
        self.execute_splice("Edit Instruction", StreamEdit::Replace { index, bytes })?;
        // No row moved, but the history steps must line up.
        self.record_vgm_markers(self.markers);
        self.selection.select_only(index);
        self.bump_revision();
        Ok(true)
    }

    /// Where Insert Instruction puts a row asked for on `side` of the
    /// selection: above its first row, or below its last. With nothing
    /// selected, the end of the song, whichever side was asked for.
    #[must_use]
    pub fn insert_position(&self, side: InsertSide) -> (usize, InsertSide) {
        match (side, self.selection.first(), self.selection.last()) {
            (InsertSide::Above, Some(first), _) => (first, InsertSide::Above),
            (InsertSide::Below, _, Some(last)) => (last + 1, InsertSide::Below),
            _ => (self.len(), InsertSide::Below),
        }
    }

    /// Inserts a write of `value` at `at`, joining the row on `side` of it
    /// (see `vgms_core::vgm::edit`), undoably ("Insert Instruction"), and
    /// selects it.
    ///
    /// # Errors
    /// If no VGM is loaded, `at` is past the end, `value` is a wait, or its
    /// chip is not one the file declares.
    pub fn insert_row(
        &mut self,
        at: usize,
        side: InsertSide,
        value: RowValue,
    ) -> Result<(), String> {
        let RowValue::Write { target, .. } = value else {
            return Err(crate::strings::APP_STATUS_INSERT_WRITES_ONLY.to_owned());
        };
        if !self.row_targets().contains(&target) {
            return Err(crate::strings::APP_STATUS_NO_WRITABLE_CHIP.to_owned());
        }
        let file = self
            .vgm
            .as_mut()
            .ok_or(crate::strings::APP_STATUS_ROWS_VGM_ONLY)?;
        if at > file.len() {
            return Err(crate::strings::APP_STATUS_ROW_GONE.to_owned());
        }
        let bytes = value
            .encode()
            .ok_or(crate::strings::APP_STATUS_ROW_VALUE_OUT_OF_RANGE)?;
        self.execute_splice(
            "Insert Instruction",
            StreamEdit::Insert {
                at,
                rows: vec![bytes],
                side,
            },
        )?;
        let before = self.markers;
        self.markers.after_insert(at, 1, side);
        self.record_vgm_markers(before);
        self.selection.select_only(at);
        self.bump_revision();
        Ok(())
    }

    /// Keys off every voice sounding at the first selected row (or at the end
    /// of the song with nothing selected), undoably ("Insert Note Cut-offs"),
    /// and selects the rows it added. Returns how many it added: none, and no
    /// edit, when nothing is sounding there.
    ///
    /// # Errors
    /// If no VGM is loaded, or it has no chip cut-offs can be made for.
    pub fn insert_cut_offs(&mut self) -> Result<usize, String> {
        let (at, side) = self.insert_position(InsertSide::Above);
        let file = self
            .vgm
            .as_ref()
            .ok_or(crate::strings::APP_STATUS_ROWS_VGM_ONLY)?;
        let Some(stream) = file.stream() else {
            return Err(crate::strings::APP_STATUS_ROWS_VGM_ONLY.to_owned());
        };
        // No chip to key off is not the same as nothing sounding.
        if !edit::has_editable_target(&file.header) {
            return Err(crate::strings::APP_STATUS_NO_CUT_OFF_CHIP.to_owned());
        }
        let rows = edit::cut_offs(stream, &file.header, at);
        let count = rows.len();
        if count == 0 {
            return Ok(0);
        }
        self.execute_splice(
            "Insert Note Cut-offs",
            StreamEdit::Insert { at, rows, side },
        )?;
        let before = self.markers;
        self.markers.after_insert(at, count, side);
        self.record_vgm_markers(before);
        self.selection.select_range(at, at + count - 1);
        self.bump_revision();
        Ok(count)
    }

    /// Makes `edit` one step of the VGM's history -- or, when the file would
    /// refuse it, nothing at all. An undo step cannot report failure, so the
    /// file is asked first.
    fn execute_splice(
        &mut self,
        description: &'static str,
        edit: StreamEdit,
    ) -> Result<(), String> {
        let file = self
            .vgm
            .as_mut()
            .ok_or(crate::strings::APP_STATUS_ROWS_VGM_ONLY)?;
        file.check_splice(&edit)
            .map_err(|error| error.to_string())?;
        self.vgm_undo
            .execute(Box::new(SpliceCommands::new(description, edit)), file);
        Ok(())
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
        let before = file.stream().unwrap().total_samples();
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
        assert_eq!(file.stream().unwrap().total_samples(), before - 8810);
        assert_eq!(
            file.header.total_samples(),
            0,
            "the header's own claim, moved by the edit (and held at zero), not corrected"
        );
        assert_eq!(file.stream().unwrap().raw_command(wait), Some(&[0x79][..]));
    }

    #[test]
    fn a_row_goes_above_the_first_selected_or_below_the_last() {
        let mut editor = loaded(&crate::test_song::instruments_vgm());
        let len = editor.len();
        assert_eq!(
            editor.insert_position(InsertSide::Above),
            (len, InsertSide::Below),
            "nothing selected: the end"
        );
        editor.selection.select_range(3, 5);
        assert_eq!(
            editor.insert_position(InsertSide::Above),
            (3, InsertSide::Above)
        );
        assert_eq!(
            editor.insert_position(InsertSide::Below),
            (6, InsertSide::Below)
        );
    }

    #[test]
    fn an_inserted_write_is_selected_and_undoes_exactly() {
        let original = crate::test_song::instruments_vgm_bytes();
        let mut editor = loaded(&crate::test_song::instruments_vgm());
        let len = editor.len();
        let write = RowValue::Write {
            target: ymf262(0),
            addr: 0xB0,
            data: 0x00,
        };
        editor.insert_row(2, InsertSide::Above, write).unwrap();
        assert_eq!(editor.len(), len + 1);
        assert_eq!(editor.selection.first(), Some(2));
        assert_eq!(
            editor.vgm().unwrap().stream().unwrap().raw_command(2),
            Some(&[0x5E, 0xB0, 0x00][..])
        );
        assert_eq!(editor.undo_description(), Some("Insert Instruction"));
        editor.undo();
        assert_eq!(editor.save_bytes().unwrap(), original);
    }

    #[test]
    fn only_a_write_to_the_files_own_chip_is_inserted() {
        let mut editor = loaded(&crate::test_song::instruments_vgm());
        assert!(
            editor
                .insert_row(0, InsertSide::Above, RowValue::Wait(1))
                .is_err()
        );
        let opl2 = RowValue::Write {
            target: ChipTarget {
                kind: ChipKind::Ym3812,
                instance: 0,
                port: 0,
            },
            addr: 0xB0,
            data: 0,
        };
        assert!(editor.insert_row(0, InsertSide::Above, opl2).is_err());
        assert!(!editor.can_undo());
    }

    fn opl2_write(addr: u16) -> RowValue {
        RowValue::Write {
            target: ChipTarget {
                kind: ChipKind::Ym3812,
                instance: 0,
                port: 0,
            },
            addr,
            data: 0,
        }
    }

    fn marked(editor: &Editor) -> (usize, usize) {
        (editor.markers.start(), editor.markers.end())
    }

    /// Undo puts the markers back where the edit found them, and redo where
    /// it left them -- a region running to the end must not be left past it.
    #[test]
    fn undo_and_redo_move_the_loop_markers_back() {
        let mut file = crate::test_song::looping_vgm();
        file.set_loop_rows(Some(3), None);
        let mut editor = loaded(&file);
        let len = editor.len();
        assert_eq!(marked(&editor), (3, len));

        // At the end, with nothing selected: the region grows to take it.
        editor
            .insert_row(len, InsertSide::Below, opl2_write(0xBD))
            .unwrap();
        assert_eq!(marked(&editor), (3, len + 1));
        editor.undo();
        assert_eq!(marked(&editor), (3, len), "not past the end of the song");
        editor.redo();
        assert_eq!(marked(&editor), (3, len + 1));
        editor.undo();

        // Before the region: it slides down, and back up.
        editor
            .insert_row(0, InsertSide::Above, opl2_write(0xBD))
            .unwrap();
        assert_eq!(marked(&editor), (4, len + 1));
        editor.undo();
        assert_eq!(marked(&editor), (3, len));
    }

    /// Markers the user moved after the edit are theirs: undo only keeps them
    /// inside the song.
    #[test]
    fn undo_keeps_markers_moved_since() {
        let mut editor = loaded(&crate::test_song::looping_vgm());
        let len = editor.len();
        editor
            .insert_row(len, InsertSide::Below, opl2_write(0xBD))
            .unwrap();
        editor.markers.set_start(2, len + 1);
        editor.markers.set_end(len + 1, len + 1);
        editor.undo();
        assert_eq!(marked(&editor), (2, len));
    }

    /// The loop markers move with the rows, by the file's own rule.
    #[test]
    fn an_insert_moves_the_loop_markers() {
        let mut file = crate::test_song::looping_vgm();
        // Row 5 follows a wait: a loop end the file can tell from row 4 (a
        // short end is stored in samples, so it lands on the first row of its
        // instant).
        file.set_loop_rows(Some(3), Some(5));
        let mut editor = loaded(&file);
        assert_eq!((editor.markers.start(), editor.markers.end()), (3, 5));
        let write = RowValue::Write {
            target: ChipTarget {
                kind: ChipKind::Ym3812,
                instance: 0,
                port: 0,
            },
            addr: 0xBD,
            data: 0,
        };
        let stored = |editor: &Editor| {
            let file = editor.vgm().unwrap();
            (file.loop_index(), file.loop_end_index())
        };
        editor.insert_row(3, InsertSide::Above, write).unwrap();
        assert_eq!((editor.markers.start(), editor.markers.end()), (3, 6));
        assert_eq!(stored(&editor), (Some(3), Some(6)));
        editor.insert_row(3, InsertSide::Below, write).unwrap();
        assert_eq!((editor.markers.start(), editor.markers.end()), (4, 7));
        assert_eq!(stored(&editor), (Some(4), Some(7)));
    }

    // -- cut-offs ---------------------------------------------------------------

    /// The row just after `bytes` first appears in the instruments fixture.
    fn row_after(editor: &Editor, bytes: &[u8]) -> usize {
        let stream = editor.vgm().unwrap().stream().unwrap();
        (0..stream.len())
            .find(|&index| stream.raw_command(index) == Some(bytes))
            .unwrap()
            + 1
    }

    #[test]
    fn a_cut_keys_off_the_pad_and_the_snare_together() {
        let original = crate::test_song::instruments_vgm_bytes();
        let mut editor = loaded(&crate::test_song::instruments_vgm());
        // The snare is down, and the pad (channel 0) has been held since
        // before it.
        let at = row_after(&editor, &[0x5E, 0xBD, 0x28]);
        editor.selection.select_only(at);

        assert_eq!(editor.insert_cut_offs(), Ok(2));
        let stream = editor.vgm().unwrap().stream().unwrap();
        assert_eq!(stream.raw_command(at), Some(&[0x5E, 0xB0, 0x0D][..]));
        assert_eq!(stream.raw_command(at + 1), Some(&[0x5E, 0xBD, 0x20][..]));
        assert_eq!(
            editor.selection.iter().collect::<Vec<_>>(),
            [at, at + 1],
            "the added rows are selected"
        );
        assert_eq!(editor.undo_description(), Some("Insert Note Cut-offs"));
        editor.undo();
        assert_eq!(editor.save_bytes().unwrap(), original);
    }

    /// Read back as notes, every note sounding at the cut ends there.
    #[test]
    fn after_a_cut_no_note_rings_past_it() {
        use vgms_core::opl_patch::{ExtractOptions, extract_vgm};

        let mut editor = loaded(&crate::test_song::instruments_vgm());
        let at = row_after(&editor, &[0x5E, 0xB1, 0x31]);
        let before = extract_vgm(editor.vgm().unwrap(), ExtractOptions::default()).unwrap();
        assert!(
            before
                .notes
                .iter()
                .any(|note| note.index < at && note.end_index.is_none_or(|end| end > at)),
            "something is sounding at the cut to begin with"
        );

        editor.selection.select_only(at);
        let count = editor.insert_cut_offs().unwrap();
        assert!(count > 0);
        let after = extract_vgm(editor.vgm().unwrap(), ExtractOptions::default()).unwrap();
        for note in after.notes.iter().filter(|note| note.index < at) {
            assert!(
                note.end_index.is_some_and(|end| end < at + count),
                "a note from row {} rings past the cut at {at}",
                note.index
            );
        }
    }

    #[test]
    fn nothing_sounding_is_no_edit() {
        let mut editor = loaded(&crate::test_song::instruments_vgm());
        editor.selection.select_only(0);
        assert_eq!(editor.insert_cut_offs(), Ok(0));
        assert!(!editor.can_undo());
    }

    /// A place past the end is said to be gone, not blamed on the kind of row.
    #[test]
    fn an_insert_past_the_end_says_so() {
        let mut editor = loaded(&crate::test_song::instruments_vgm());
        let len = editor.len();
        assert_eq!(
            editor.insert_row(
                len + 1,
                InsertSide::Above,
                RowValue::Write {
                    target: ymf262(0),
                    addr: 0xB0,
                    data: 0
                }
            ),
            Err(crate::strings::APP_STATUS_ROW_GONE.to_owned())
        );
    }

    /// A write can be moved only to a chip the file declares (or kept on its
    /// own): an edit is not a way round Insert's rule.
    #[test]
    fn an_edit_cannot_move_a_write_to_a_chip_the_file_lacks() {
        let mut editor = loaded(&crate::test_song::instruments_vgm());
        let opl2 = RowValue::Write {
            target: ChipTarget {
                kind: ChipKind::Ym3812,
                instance: 0,
                port: 0,
            },
            addr: 0x05,
            data: 0x01,
        };
        assert_eq!(
            editor.edit_row(0, opl2),
            Err(crate::strings::APP_STATUS_EDIT_CHIP_NOT_IN_FILE.to_owned())
        );
        assert!(!editor.can_undo());
        assert_eq!(
            editor.vgm().unwrap().stream().unwrap().raw_command(0),
            Some(&[0x5F, 0x05, 0x01][..])
        );
    }

    /// An edit the file refuses is an error, not an empty step in the history
    /// reported as done.
    #[test]
    fn a_refused_splice_is_an_error_and_no_undo_step() {
        // The looping fixture ends with a note held, so a cut at its end has
        // something to key off -- were the row not past the end.
        let mut editor = loaded(&crate::test_song::looping_vgm());
        let len = editor.len();
        let markers = (editor.markers.start(), editor.markers.end());
        editor.selection.select_only(len + 3);
        assert!(editor.insert_cut_offs().is_err());
        assert!(!editor.can_undo());
        assert_eq!((editor.markers.start(), editor.markers.end()), markers);
        assert_eq!(editor.len(), len);
    }
}
