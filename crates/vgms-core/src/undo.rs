//! Undo/redo.
//!
//! A command here is a pure description of an edit, and the target is handed to
//! it by the controller.

use core::fmt;

use crate::song::{DroSong, InsertEntry, OplType, StreamSnapshot};
use crate::vgm::VgmFile;

/// A reversible edit.
///
/// `apply` and `revert` must be exact inverses: applying, reverting and applying
/// again must leave `target` exactly as a single `apply` would.
pub trait UndoableCommand<T> {
    /// What the Undo/Redo menu items say, e.g. `"Delete Instruction(s)"`.
    fn description(&self) -> &str;
    fn apply(&mut self, target: &mut T);
    fn revert(&mut self, target: &mut T);
}

/// The undo stack.
///
/// Counting *applied* commands avoids a `-1` sentinel: `applied` is both the
/// number of commands in effect and the index of the next command to redo.
pub struct UndoController<T> {
    buffer: Vec<Box<dyn UndoableCommand<T>>>,
    applied: usize,
}

impl<T> UndoController<T> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            buffer: Vec::new(),
            applied: 0,
        }
    }

    /// Drops the whole history, e.g. when a new file is loaded.
    pub fn reset(&mut self) {
        self.buffer.clear();
        self.applied = 0;
    }

    /// The number of commands in the buffer, applied or not.
    #[must_use]
    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    /// The number of commands currently in effect.
    #[must_use]
    pub fn applied(&self) -> usize {
        self.applied
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.applied > 0
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.applied < self.buffer.len()
    }

    /// What the next [`Self::undo`] would undo, for the menu item's label.
    #[must_use]
    pub fn undo_description(&self) -> Option<&str> {
        self.buffer
            .get(self.applied.checked_sub(1)?)
            .map(|command| command.description())
    }

    /// What the next [`Self::redo`] would redo.
    #[must_use]
    pub fn redo_description(&self) -> Option<&str> {
        self.buffer
            .get(self.applied)
            .map(|command| command.description())
    }

    /// Applies `command` and pushes it onto the stack, discarding any redo tail.
    pub fn execute(&mut self, mut command: Box<dyn UndoableCommand<T>>, target: &mut T) {
        command.apply(target);
        // Anything we had undone is now unreachable.
        self.buffer.truncate(self.applied);
        self.buffer.push(command);
        self.applied += 1;
    }

    /// Reverts the most recently applied command, if any.
    ///
    /// Returns its description, or `None` when there is nothing to undo, in which
    /// case the call is silently ignored.
    pub fn undo(&mut self, target: &mut T) -> Option<&str> {
        if !self.can_undo() {
            return None;
        }
        self.applied -= 1;
        let command = &mut self.buffer[self.applied];
        command.revert(target);
        Some(command.description())
    }

    /// Re-applies the most recently undone command, if any.
    pub fn redo(&mut self, target: &mut T) -> Option<&str> {
        if !self.can_redo() {
            return None;
        }
        let command = &mut self.buffer[self.applied];
        command.apply(target);
        self.applied += 1;
        Some(command.description())
    }
}

impl<T> Default for UndoController<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> fmt::Debug for UndoController<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UndoController")
            .field("applied", &self.applied)
            .field(
                "buffer",
                &self
                    .buffer
                    .iter()
                    .map(|command| command.description())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// Deletes a set of instructions, remembering their bytes so undo can restore them.
///
/// Indices are sorted and de-duplicated on construction.
#[derive(Debug, Default)]
pub struct DeleteInstructions {
    indices: Vec<usize>,
    /// The removed instructions, ascending by index. Captured on `apply`.
    deleted: Vec<InsertEntry>,
    /// The song's header length before the delete, restored verbatim on revert.
    previous_ms_length: u32,
}

impl DeleteInstructions {
    #[must_use]
    pub fn new(indices: impl IntoIterator<Item = usize>) -> Self {
        let mut indices: Vec<usize> = indices.into_iter().collect();
        indices.sort_unstable();
        indices.dedup();
        Self {
            indices,
            deleted: Vec::new(),
            previous_ms_length: 0,
        }
    }

    /// The instruction indices this command removes, ascending.
    #[must_use]
    pub fn indices(&self) -> &[usize] {
        &self.indices
    }
}

impl UndoableCommand<DroSong> for DeleteInstructions {
    fn description(&self) -> &str {
        "Delete Instruction(s)"
    }

    fn apply(&mut self, song: &mut DroSong) {
        self.indices.retain(|&index| index < song.len());
        self.previous_ms_length = song.ms_length;

        let mut removed_ms = 0u32;
        let mut deleted = Vec::with_capacity(self.indices.len());
        for &index in &self.indices {
            let instruction = song
                .instruction(index)
                .expect("index was just bounds-checked");
            removed_ms = removed_ms.saturating_add(instruction.delay_ms());
            let bytes = song
                .data()
                .raw_instruction(index)
                .expect("index was just bounds-checked");
            deleted.push((index, bytes.to_vec().into_boxed_slice()));
        }
        self.deleted = deleted;

        song.delete_instructions(&self.indices);

        // A DRO's `ms_length` is a header field, adjusted by what we removed.
        song.ms_length = self.previous_ms_length.saturating_sub(removed_ms);
    }

    fn revert(&mut self, song: &mut DroSong) {
        song.insert_instructions(&self.deleted);
        // Restore the header verbatim rather than adding the delay back: exact,
        // and it survives a `saturating_sub` that clamped at zero.
        song.ms_length = self.previous_ms_length;
    }
}

/// Deletes commands from a VGM the editor cannot decode, remembering their
/// bytes -- and the header fields they moved -- so undo can restore both.
///
/// The sibling of [`DeleteInstructions`], for the other document kind. It is a
/// separate type rather than a generalisation because the two targets keep
/// their derived state in different places: a [`DroSong`] holds its loop as
/// instruction indices and re-derives its length, while a [`VgmFile`] keeps
/// both in the header bytes it will be written from.
#[derive(Debug, Default)]
pub struct DeleteCommands {
    indices: Vec<usize>,
    /// The removed commands, ascending by index. Captured on `apply`.
    deleted: Vec<InsertEntry>,
    /// The header's stream fields before and after the delete. Restored
    /// verbatim on revert while the header still holds the second -- exact,
    /// where sliding the loop index back would not be (a loop point that was
    /// itself deleted cannot be recovered by arithmetic). See
    /// [`VgmFile::undelete`].
    fields: Option<(
        crate::vgm::header::StreamFields,
        crate::vgm::header::StreamFields,
    )>,
    /// The loop's rows before and after the delete, for the revert that
    /// cannot restore the fields verbatim.
    rows: (crate::vgm::file::LoopRows, crate::vgm::file::LoopRows),
}

impl DeleteCommands {
    #[must_use]
    pub fn new(indices: impl IntoIterator<Item = usize>) -> Self {
        let mut indices: Vec<usize> = indices.into_iter().collect();
        indices.sort_unstable();
        indices.dedup();
        Self {
            indices,
            ..Self::default()
        }
    }

    /// The command indices this removes, ascending.
    #[must_use]
    pub fn indices(&self) -> &[usize] {
        &self.indices
    }
}

impl UndoableCommand<VgmFile> for DeleteCommands {
    fn description(&self) -> &str {
        "Delete Command(s)"
    }

    fn apply(&mut self, file: &mut VgmFile) {
        self.indices.retain(|&index| index < file.len());
        let before = file.header.stream_fields();
        let rows_before = file.loop_rows();

        self.deleted = match file.stream() {
            Some(stream) => self
                .indices
                .iter()
                .map(|&index| {
                    let bytes = stream
                        .raw_command(index)
                        .expect("index was just bounds-checked");
                    (index, bytes.to_vec().into_boxed_slice())
                })
                .collect(),
            None => Vec::new(),
        };

        file.delete_commands(&self.indices);
        self.fields = Some((before, file.header.stream_fields()));
        self.rows = (rows_before, file.loop_rows());
    }

    fn revert(&mut self, file: &mut VgmFile) {
        if let Some(fields) = self.fields.take() {
            file.undelete(&self.deleted, fields, self.rows);
        }
    }
}

/// Changes one row of a VGM or adds rows to it -- Edit Instruction, Insert
/// Instruction, Insert Note Cut-offs -- remembering what it replaced and the
/// header fields it moved, so undo restores both exactly.
///
/// A delta, like [`DeleteCommands`], not a copy of the file like
/// [`ReplaceVgm`]: an edit of one row must not cost a copy of the song. It
/// touches only the header fields it moved, and puts them back verbatim only
/// while they still hold what it left: an undo takes back no metadata change
/// made since (see [`VgmFile::unsplice`]).
#[derive(Debug)]
pub struct SpliceCommands {
    description: &'static str,
    edit: crate::vgm::StreamEdit,
    /// What the splice took out, and the header's stream fields before and
    /// after it. Captured on `apply`; `None` while not applied, or when the
    /// splice was refused.
    before: Option<Spliced>,
}

/// What [`SpliceCommands`] needs to undo itself.
#[derive(Debug)]
struct Spliced {
    removed: Option<Box<[u8]>>,
    before: crate::vgm::header::StreamFields,
    after: crate::vgm::header::StreamFields,
}

impl SpliceCommands {
    #[must_use]
    pub fn new(description: &'static str, edit: crate::vgm::StreamEdit) -> Self {
        Self {
            description,
            edit,
            before: None,
        }
    }
}

impl UndoableCommand<VgmFile> for SpliceCommands {
    fn description(&self) -> &str {
        self.description
    }

    fn apply(&mut self, file: &mut VgmFile) {
        let before = file.header.stream_fields();
        self.before = match file.splice(&self.edit) {
            Ok(removed) => Some(Spliced {
                removed,
                before,
                after: file.header.stream_fields(),
            }),
            Err(error) => {
                log::error!("{}: {error}", self.description);
                None
            }
        };
    }

    fn revert(&mut self, file: &mut VgmFile) {
        if let Some(spliced) = self.before.take() {
            file.unsplice(
                &self.edit,
                spliced.removed.as_deref(),
                spliced.before,
                spliced.after,
            );
        }
    }
}

/// Any edit that rebuilds a VGM's stream wholesale: a crop, a region delete,
/// later an optimise.
///
/// Where [`DeleteCommands`] holds per-row byte deltas, this holds one
/// before-and-after pair. That is the right shape here and the wrong shape
/// there: a rebuild moves nearly every byte and repatches the header, so
/// describing it as deltas would cost more than the file, while deleting a
/// hundred rows really is a hundred small deltas and must not become a hundred
/// copies of the song.
///
/// The metadata dialog's edits are not undoable, so a swap must not carry
/// one away: when the file's header or tag has changed since this command
/// last swapped it in, the file swapped in takes on its metadata first
/// ([`VgmFile::carry_metadata_from`]).
pub struct ReplaceVgm {
    description: &'static str,
    /// The file before the edit, captured on `apply`.
    before: Option<VgmFile>,
    /// The file after it, so redo does not have to recompute the edit.
    after: Option<VgmFile>,
    /// The header and tag of the file as this command last swapped it in.
    installed: Option<(crate::vgm::VgmHeader, Option<crate::Gd3Tag>)>,
}

impl ReplaceVgm {
    /// Captures `edited` as the result to install; `apply` records what it
    /// replaced.
    #[must_use]
    pub fn new(description: &'static str, edited: VgmFile) -> Self {
        Self {
            description,
            before: None,
            after: Some(edited),
            installed: None,
        }
    }

    /// Swaps `incoming` in for `file`, carrying over any metadata change made
    /// since the last swap, and returns what it replaced.
    fn swap_in(&mut self, file: &mut VgmFile, mut incoming: VgmFile) -> VgmFile {
        if self
            .installed
            .as_ref()
            .is_some_and(|(header, tag)| *header != file.header || *tag != file.tag)
        {
            incoming.carry_metadata_from(file);
        }
        self.installed = Some((incoming.header.clone(), incoming.tag.clone()));
        core::mem::replace(file, incoming)
    }
}

impl fmt::Debug for ReplaceVgm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplaceVgm")
            .field("description", &self.description)
            .finish_non_exhaustive()
    }
}

impl UndoableCommand<VgmFile> for ReplaceVgm {
    fn description(&self) -> &str {
        self.description
    }

    fn apply(&mut self, file: &mut VgmFile) {
        let Some(after) = self.after.take() else {
            return;
        };
        self.before = Some(self.swap_in(file, after));
    }

    fn revert(&mut self, file: &mut VgmFile) {
        let Some(before) = self.before.take() else {
            return;
        };
        self.after = Some(self.swap_in(file, before));
    }
}

/// Edits the header fields the DRO Info dialog exposes: the OPL type and the
/// declared length.
///
/// The header is captured on `apply` so `revert` can restore `ms_length`
/// exactly. Only meaningful for DRO songs: a VGM's `ms_length` is derived
/// from its sample delays and would be overwritten by the next edit's rebuild.
#[derive(Debug)]
pub struct UpdateHeader {
    new_opl_type: OplType,
    new_ms_length: u32,
    /// The header before `apply`, restored verbatim on `revert`.
    previous: Option<(OplType, u32)>,
}

impl UpdateHeader {
    #[must_use]
    pub fn new(opl_type: OplType, ms_length: u32) -> Self {
        Self {
            new_opl_type: opl_type,
            new_ms_length: ms_length,
            previous: None,
        }
    }
}

impl UndoableCommand<DroSong> for UpdateHeader {
    fn description(&self) -> &str {
        // The description string, so the status bar says
        // "Undone: DRO Header Changes".
        "DRO Header Changes"
    }

    fn apply(&mut self, song: &mut DroSong) {
        self.previous = Some((song.opl_type, song.ms_length));
        song.opl_type = self.new_opl_type;
        song.ms_length = self.new_ms_length;
    }

    fn revert(&mut self, song: &mut DroSong) {
        let (opl_type, ms_length) = self
            .previous
            .expect("the controller only reverts a command it has applied");
        song.opl_type = opl_type;
        song.ms_length = ms_length;
    }
}

/// Swaps in a rebuilt instruction stream, snapshotting the whole of the old one
/// so undo restores it exactly.
///
/// The crop edits ([`crop_to_region`](crate::crop::crop_to_region),
/// [`delete_region`](crate::crop::delete_region)) rebuild a stream wholesale and
/// use this: they splice a state patch in among the survivors. Unlike
/// [`DeleteInstructions`], none of those is a set of removals, and snapshotting
/// both streams is a plainer inverse than an insert and a delete that would have
/// to undo in the right order.
///
/// Streams are small, so the two clones are cheap.
#[derive(Debug)]
pub struct ReplaceStream {
    /// What the Undo menu item says. The edits share this command, so each names
    /// itself rather than the mechanism.
    description: &'static str,
    /// The rebuilt stream and everything derived from it.
    after: StreamSnapshot,
    /// The original, captured on `apply`.
    before: Option<StreamSnapshot>,
}

impl ReplaceStream {
    /// Builds the command from whatever the edit produced -- a
    /// [`CropOutcome`](crate::CropOutcome), which converts into a
    /// [`StreamSnapshot`]. `description` is what Undo and Redo call it, e.g.
    /// `"Crop to Marked Region"`.
    #[must_use]
    pub fn new(description: &'static str, after: impl Into<StreamSnapshot>) -> Self {
        Self {
            description,
            after: after.into(),
            before: None,
        }
    }
}

impl UndoableCommand<DroSong> for ReplaceStream {
    fn description(&self) -> &str {
        self.description
    }

    fn apply(&mut self, song: &mut DroSong) {
        self.before = Some(song.capture_stream());
        song.replace_data(self.after.clone());
    }

    fn revert(&mut self, song: &mut DroSong) {
        song.replace_data(
            self.before
                .clone()
                .expect("the controller only reverts a command it has applied"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::song::fixtures::{SONG_LENGTH, dro_song_v1, dro_song_v2};

    /// The test command: it only records that it ran.
    #[derive(Debug, Default)]
    struct Log {
        events: Vec<&'static str>,
    }

    struct Noop;

    impl UndoableCommand<Log> for Noop {
        fn description(&self) -> &str {
            "A test command"
        }
        fn apply(&mut self, log: &mut Log) {
            log.events.push("Do an action");
        }
        fn revert(&mut self, log: &mut Log) {
            log.events.push("Action undone");
        }
    }

    #[test]
    fn undo_and_redo_state_machine() {
        let mut undo = UndoController::new();
        let mut log = Log::default();
        let act = |undo: &mut UndoController<Log>, log: &mut Log| {
            undo.execute(Box::new(Noop), log);
        };

        assert_eq!(undo.len(), 0);
        assert_eq!(undo.applied(), 0);
        assert!(!undo.can_undo());
        assert!(!undo.can_redo());

        act(&mut undo, &mut log);
        assert_eq!(undo.len(), 1);
        assert_eq!(undo.applied(), 1);
        assert!(undo.can_undo());
        assert!(!undo.can_redo());

        act(&mut undo, &mut log);
        assert_eq!(undo.len(), 2);
        assert_eq!(undo.applied(), 2);
        assert!(undo.can_undo());
        assert!(!undo.can_redo());

        undo.undo(&mut log);
        assert_eq!(undo.len(), 2);
        assert_eq!(undo.applied(), 1);
        assert!(undo.can_undo());
        assert!(undo.can_redo());

        // A new command after an undo truncates the redo tail: the buffer stays
        // at 2 entries rather than growing to 3.
        act(&mut undo, &mut log);
        assert_eq!(undo.len(), 2);
        assert_eq!(undo.applied(), 2);
        assert!(undo.can_undo());
        assert!(!undo.can_redo());

        act(&mut undo, &mut log);
        assert_eq!(undo.len(), 3);
        assert_eq!(undo.applied(), 3);
        assert!(undo.can_undo());
        assert!(!undo.can_redo());

        undo.undo(&mut log);
        assert_eq!(undo.len(), 3);
        assert_eq!(undo.applied(), 2);
        assert!(undo.can_undo());
        assert!(undo.can_redo());

        undo.undo(&mut log);
        assert_eq!(undo.len(), 3);
        assert_eq!(undo.applied(), 1);
        assert!(undo.can_undo());
        assert!(undo.can_redo());

        undo.redo(&mut log);
        assert_eq!(undo.len(), 3);
        assert_eq!(undo.applied(), 2);
        assert!(undo.can_undo());
        assert!(undo.can_redo());
    }

    #[test]
    fn undo_and_redo_are_silent_when_there_is_nothing_to_do() {
        let mut undo: UndoController<Log> = UndoController::new();
        let mut log = Log::default();
        assert_eq!(undo.undo(&mut log), None);
        assert_eq!(undo.redo(&mut log), None);
        assert!(log.events.is_empty());
    }

    #[test]
    fn descriptions_are_reported() {
        let mut undo = UndoController::new();
        let mut log = Log::default();
        assert_eq!(undo.undo_description(), None);
        assert_eq!(undo.redo_description(), None);

        undo.execute(Box::new(Noop), &mut log);
        assert_eq!(undo.undo_description(), Some("A test command"));
        assert_eq!(undo.redo_description(), None);
        assert_eq!(undo.undo(&mut log), Some("A test command"));
        assert_eq!(undo.undo_description(), None);
        assert_eq!(undo.redo_description(), Some("A test command"));
        assert_eq!(undo.redo(&mut log), Some("A test command"));

        assert_eq!(
            log.events,
            ["Do an action", "Action undone", "Do an action"]
        );
    }

    #[test]
    fn reset_clears_the_history() {
        let mut undo = UndoController::new();
        let mut log = Log::default();
        undo.execute(Box::new(Noop), &mut log);
        undo.reset();
        assert!(undo.is_empty());
        assert_eq!(undo.applied(), 0);
        assert!(!undo.can_undo());
        assert!(!undo.can_redo());
    }

    // -- DeleteInstructions ------------------------------------------------

    #[test]
    fn delete_apply_and_revert() {
        let mut undo = UndoController::new();
        let mut song = dro_song_v2();

        let expected_1: &[u8] = &[0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07];
        let expected_2: &[u8] = &[
            0x00, 0x01, // deleted instruction 1 (0x02, 0x03)
            0x04, 0x05, // deleted instructions 3 and 4 (0x06..0x09)
            0xFE, 0xB0, // deleted instruction 6 (0xFF, 0xC0)
            0x00, 0x01,
        ];
        let expected_3: &[u8] = &[
            0x00, 0x01, // deleted instruction 1 (0x04, 0x05)
            0xFE, 0xB0, 0x00, 0x01, 0x02, 0x03,
        ];
        let head = |song: &DroSong| song.data().raw()[..8].to_vec();

        assert_eq!(song.len(), 14);
        assert_eq!(head(&song), expected_1);

        // [1, 6, 3, 4] is deliberately out of order.
        undo.execute(Box::new(DeleteInstructions::new([1, 6, 3, 4])), &mut song);
        assert_eq!(song.len(), 14 - 4);
        assert_eq!(head(&song), expected_2);

        undo.execute(Box::new(DeleteInstructions::new([1])), &mut song);
        assert_eq!(song.len(), 14 - 5);
        assert_eq!(head(&song), expected_3);

        undo.undo(&mut song);
        assert_eq!(head(&song), expected_2);
        undo.redo(&mut song);
        assert_eq!(head(&song), expected_3);
        undo.undo(&mut song);
        assert_eq!(head(&song), expected_2);
        undo.undo(&mut song);
        assert_eq!(head(&song), expected_1);
        undo.redo(&mut song);
        assert_eq!(head(&song), expected_2);
        undo.redo(&mut song);
        assert_eq!(head(&song), expected_3);
        undo.undo(&mut song);
        assert_eq!(head(&song), expected_2);
    }

    #[test]
    fn delete_sorts_and_dedups_indices() {
        let command = DeleteInstructions::new([6, 1, 4, 3, 1]);
        assert_eq!(command.indices(), [1, 3, 4, 6]);
    }

    #[test]
    fn deleting_delays_updates_ms_length_and_the_prefix() {
        let mut undo = UndoController::new();
        let mut song = dro_song_v2();
        assert_eq!(song.total_delay_ms(), SONG_LENGTH);

        // Instruction 6 is the first long delay (49408 ms).
        undo.execute(Box::new(DeleteInstructions::new([6])), &mut song);
        assert_eq!(song.ms_length, SONG_LENGTH - 49_408);
        assert_eq!(song.total_delay_ms(), SONG_LENGTH - 49_408);
        assert_eq!(song.len(), 13);

        undo.undo(&mut song);
        assert_eq!(song.ms_length, SONG_LENGTH);
        assert_eq!(song.total_delay_ms(), SONG_LENGTH);
        assert_eq!(song.len(), 14);
    }

    #[test]
    fn undo_restores_the_song_exactly() {
        for original in [dro_song_v1(), dro_song_v2()] {
            for selection in [vec![0], vec![1, 6, 3, 4], vec![0, 1, 2]] {
                let selection: Vec<usize> = selection
                    .into_iter()
                    .filter(|&i| i < original.len())
                    .collect();
                let mut song = original.clone();
                let mut undo = UndoController::new();
                undo.execute(
                    Box::new(DeleteInstructions::new(selection.clone())),
                    &mut song,
                );
                undo.undo(&mut song);
                assert_eq!(song, original, "selection {selection:?}");
            }
        }
    }

    #[test]
    fn deleting_everything_then_undoing_restores_the_song() {
        let original = dro_song_v2();
        let mut song = original.clone();
        let mut undo = UndoController::new();
        undo.execute(
            Box::new(DeleteInstructions::new(0..original.len())),
            &mut song,
        );
        assert!(song.is_empty());
        assert_eq!(song.ms_length, 0);
        assert_eq!(song.total_delay_ms(), 0);

        undo.undo(&mut song);
        assert_eq!(song, original);
    }

    #[test]
    fn out_of_range_indices_are_ignored() {
        let original = dro_song_v2();
        let mut song = original.clone();
        let mut undo = UndoController::new();
        undo.execute(Box::new(DeleteInstructions::new([99, 5, 1000])), &mut song);
        assert_eq!(song.len(), 13);
        undo.undo(&mut song);
        assert_eq!(song, original);
    }

    // -- UpdateHeader --------------------------------------------------------

    #[test]
    fn update_header_applies_and_reverts_exactly() {
        let original = dro_song_v2();
        assert_eq!(original.opl_type, OplType::Opl3);

        let mut song = original.clone();
        let mut undo = UndoController::new();
        undo.execute(
            Box::new(UpdateHeader::new(OplType::Opl2, 12_345)),
            &mut song,
        );
        assert_eq!(song.opl_type, OplType::Opl2);
        assert_eq!(song.ms_length, 12_345);
        // The instruction stream is untouched: only the header changed.
        assert_eq!(song.data(), original.data());
        assert_eq!(song.total_delay_ms(), original.total_delay_ms());

        assert_eq!(undo.undo(&mut song), Some("DRO Header Changes"));
        assert_eq!(song, original);

        undo.redo(&mut song);
        assert_eq!(song.opl_type, OplType::Opl2);
        assert_eq!(song.ms_length, 12_345);
    }

    #[test]
    fn update_header_interleaves_with_deletes() {
        let original = dro_song_v2();
        let mut song = original.clone();
        let mut undo = UndoController::new();

        undo.execute(
            Box::new(UpdateHeader::new(OplType::DualOpl2, 777)),
            &mut song,
        );
        undo.execute(Box::new(DeleteInstructions::new([0])), &mut song);
        assert_eq!(undo.undo_description(), Some("Delete Instruction(s)"));

        undo.undo(&mut song);
        assert_eq!(undo.undo_description(), Some("DRO Header Changes"));
        assert_eq!(song.ms_length, 777);

        undo.undo(&mut song);
        assert_eq!(song, original);
    }

    #[test]
    fn a_command_after_an_undo_discards_the_redo_tail() {
        let original = dro_song_v2();
        let mut song = original.clone();
        let mut undo = UndoController::new();

        undo.execute(Box::new(DeleteInstructions::new([0])), &mut song);
        undo.execute(Box::new(DeleteInstructions::new([0])), &mut song);
        undo.undo(&mut song);
        undo.undo(&mut song);
        assert_eq!(song, original);

        undo.execute(Box::new(DeleteInstructions::new([5])), &mut song);
        assert_eq!(undo.len(), 1);
        assert!(!undo.can_redo());
        undo.undo(&mut song);
        assert_eq!(song, original);
    }

    // -- ReplaceStream, driven by the crop edits ----------------------------

    /// Both DRO formats, so the snapshot is exercised against a stored header
    /// length and a v2's codemap.
    fn every_format() -> Vec<DroSong> {
        vec![dro_song_v1(), dro_song_v2()]
    }

    #[test]
    fn replace_stream_applies_and_reverts_every_format_exactly() {
        for original in every_format() {
            let len = original.len();
            // Crop away the first instruction: short enough to be a real edit on
            // every fixture, and it forces a state prelude on most.
            let outcome = crate::crop::crop_to_region(&original, 1, len)
                .expect("a crop that drops the first instruction");
            let cropped_len = outcome.len();

            let mut song = original.clone();
            let mut undo = UndoController::new();
            undo.execute(
                Box::new(ReplaceStream::new("Crop to Marked Region", outcome)),
                &mut song,
            );
            assert_eq!(song.len(), cropped_len, "{}", original.name);
            assert_eq!(undo.undo_description(), Some("Crop to Marked Region"));

            undo.undo(&mut song);
            assert_eq!(
                song, original,
                "undo must restore {} exactly",
                original.name
            );
            undo.redo(&mut song);
            assert_eq!(song.len(), cropped_len);
            undo.undo(&mut song);
            assert_eq!(song, original, "and again after a redo");
        }
    }

    #[test]
    fn replace_stream_restores_a_dros_header_length() {
        // A DRO's `ms_length` is a stored header field, not derived, so it is
        // part of what the snapshot has to carry.
        let original = dro_song_v2();
        let before = original.ms_length;
        let outcome = crate::crop::delete_region(&original, 0, 8).expect("a real cut");

        let mut song = original.clone();
        let mut undo = UndoController::new();
        undo.execute(
            Box::new(ReplaceStream::new("Delete Marked Region", outcome)),
            &mut song,
        );
        assert!(song.ms_length < before, "the cut shortened the song");

        undo.undo(&mut song);
        assert_eq!(song.ms_length, before);
        assert_eq!(song, original);
    }

    #[test]
    fn replace_stream_interleaves_with_the_other_commands() {
        let original = dro_song_v2();
        let mut song = original.clone();
        let mut undo = UndoController::new();

        undo.execute(Box::new(DeleteInstructions::new([0])), &mut song);
        let outcome = crate::crop::crop_to_region(&song, 1, song.len()).expect("a real crop");
        undo.execute(
            Box::new(ReplaceStream::new("Crop to Marked Region", outcome)),
            &mut song,
        );
        undo.execute(Box::new(UpdateHeader::new(OplType::Opl2, 42)), &mut song);

        assert_eq!(undo.undo_description(), Some("DRO Header Changes"));
        undo.undo(&mut song);
        assert_eq!(undo.undo_description(), Some("Crop to Marked Region"));
        undo.undo(&mut song);
        assert_eq!(undo.undo_description(), Some("Delete Instruction(s)"));
        undo.undo(&mut song);
        assert_eq!(song, original, "the whole stack unwinds to the original");
    }
}
