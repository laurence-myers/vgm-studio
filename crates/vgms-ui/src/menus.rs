//! The menu bar and keyboard shortcuts.

use egui::{Key, KeyboardShortcut, Modifiers};
use vgms_core::SongFileType;
use vgms_core::vgm::InsertSide;

use crate::action::{
    Action, EditAction, FileAction, LoopAction, PackAction, SettingsAction, UiAction,
};
use crate::theme::Palette;

pub const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
pub const SAVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);
pub const SAVE_AS: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::S);
pub const UNDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Z);
pub const REDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Y);
/// The conventional second redo binding. Must be consumed *before* [`UNDO`]:
/// egui's shortcut matching ignores a surplus Shift, so Ctrl+Shift+Z would
/// otherwise register as Undo.
pub const REDO_ALT: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Z);
pub const GOTO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::G);
pub const FIND_REGISTER: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::F);
pub const DRO_INFO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::I);
/// E for "edit instruments": I is the DRO header's, and Ctrl+Shift+I is every
/// browser's developer tools.
pub const INSTRUMENTS: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::E);
pub const HELP: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::H);

// The unmodified editor keys. They are consumed as plain `key_pressed` checks
// rather than shortcuts (Shift is meaningful on the arrows, and the handler
// bails out early when Command or Alt is held), so what these consts give is a
// name for the binding -- one the Help dialog and its guard can both read.
pub const PLAY_STOP: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::Space);
pub const DELETE_SELECTION: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::Delete);
/// The second delete binding, for keyboards where Del is a stretch.
pub const DELETE_SELECTION_ALT: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::NONE, Key::Backspace);
pub const SELECTION_UP: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::ArrowUp);
pub const SELECTION_DOWN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::ArrowDown);
pub const PREVIOUS_DELAY: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::ArrowLeft);
pub const NEXT_DELAY: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::ArrowRight);
pub const SET_LOOP_START: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::NONE, Key::OpenBracket);
pub const SET_LOOP_END: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::NONE, Key::CloseBracket);
pub const EDIT_INSTRUCTION: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::Enter);
pub const INSERT_ABOVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::Insert);
/// Alt, not Shift: egui-winit turns Shift+Insert into a Paste on Windows and
/// never reports the key.
pub const INSERT_BELOW: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::Insert);
pub const CUT_OFFS: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::K);

// Pack mode's own keys.
pub const MOVE_TRACK_UP: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::ArrowUp);
pub const MOVE_TRACK_DOWN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::ArrowDown);

/// Every key binding the app makes, in one list.
///
/// This is what the Help dialog's guard reads: a binding added above and left
/// out of the dialog's tables fails a test rather than quietly going
/// undocumented. The channel-toggle digits are the one omission -- they are a
/// range of nine keys (and nine more with Shift) rather than a binding, and the
/// dialog lists them as such.
pub const ALL_SHORTCUTS: &[KeyboardShortcut] = &[
    OPEN,
    SAVE,
    SAVE_AS,
    UNDO,
    REDO,
    REDO_ALT,
    GOTO,
    FIND_REGISTER,
    DRO_INFO,
    INSTRUMENTS,
    HELP,
    PLAY_STOP,
    DELETE_SELECTION,
    DELETE_SELECTION_ALT,
    SELECTION_UP,
    SELECTION_DOWN,
    PREVIOUS_DELAY,
    NEXT_DELAY,
    SET_LOOP_START,
    SET_LOOP_END,
    EDIT_INSTRUCTION,
    INSERT_ABOVE,
    INSERT_BELOW,
    CUT_OFFS,
    MOVE_TRACK_UP,
    MOVE_TRACK_DOWN,
];

/// A shortcut written the way the menus and the Help dialog show it
/// (`Ctrl+Shift+S`, `Space`, `Alt+Up`, `[`).
///
/// [`egui::Context::format_shortcut`] would nearly do, but it needs a context
/// (the Help dialog's guard runs without one) and it picks either words or
/// symbols for *everything*. This takes the symbol only where it is ASCII, so
/// the bracket keys read as `[` and `]` while the arrows stay "Up" and "Down"
/// -- egui's arrow glyphs are not in the bundled VGA font and would draw as
/// tofu boxes.
#[must_use]
pub fn shortcut_text(shortcut: &KeyboardShortcut) -> String {
    let names = egui::ModifierNames::NAMES;
    let symbol = shortcut.logical_key.symbol_or_name();
    let key = if symbol.is_ascii() {
        symbol
    } else {
        shortcut.logical_key.name()
    };
    let modifiers = names.format(&shortcut.modifiers, cfg!(target_os = "macos"));
    if modifiers.is_empty() {
        key.to_owned()
    } else {
        format!("{modifiers}{}{key}", names.concat)
    }
}

/// What the menu bar needs to know about the app to draw itself.
#[derive(Debug, Clone, Default)]
pub struct MenuState {
    pub can_undo: bool,
    pub can_redo: bool,
    /// The command the next Undo would revert, for the item label.
    pub undo_description: Option<String>,
    pub redo_description: Option<String>,
    /// Whether the Pack tab is showing. File and Edit follow it: each offers the
    /// commands for the screen you are on, rather than a long list of items
    /// greyed out because the other tab owns them.
    pub on_pack_tab: bool,
    /// Whether any pack track has a measured peak. The levelling commands have
    /// nothing to level from until one does.
    pub pack_has_peaks: bool,
    /// The row the loop-marker items act on -- the same one `[` and `]` use.
    pub focused_row: Option<usize>,
    /// Whether the markers actually mark something out, rather than covering the
    /// whole song. The crop and cut items need a region to act on, and this is
    /// the very predicate the editor declines them by.
    pub has_marked_region: bool,
    /// The loaded song's format, if any. Items that only make sense for one
    /// format are hidden for the other rather than shown greyed: a VGM has no
    /// DRO header to inspect and a DRO has nowhere to put a tag, so offering
    /// them at all is just noise to read past.
    pub song_type: Option<SongFileType>,
    /// Whether the loaded song is a DRO **v2** specifically -- the only thing
    /// there is to convert down to v1.
    pub is_dro_v2: bool,
    /// Whether Edit Instruction has a row to act on: one selected row of a
    /// VGM, a wait or a write this app can spell.
    pub can_edit_row: bool,
    /// Whether a row can be added: a VGM with an OPL2 or OPL3 of its own.
    pub can_insert_row: bool,
    /// Whether the loaded song is an OPL one -- a DRO, or a VGM whose chips are
    /// an OPL set. The Instruments item reads operator registers, which only
    /// those have.
    pub is_opl: bool,
    /// Whether rendering the loaded document to a WAV would produce anything:
    /// an OPL stream, or a VGM with at least one chip there is a core for. True
    /// with nothing loaded, so an empty editor's File menu looks as it always
    /// has.
    pub can_render: bool,
    /// Whether the channel split applies: an OPL stream splits per OPL channel,
    /// and any renderable VGM splits per chip channel to WAV -- so this is the
    /// renderable question, shown with nothing loaded like the rest of the menu.
    pub can_split_channels: bool,
}

/// Draws the bar, pushing whatever the user picked onto `actions`.
///
/// File and Edit serve both screens: they open with the commands that work
/// anywhere (the two openers; Undo/Redo, which the app points at whichever
/// history the tab owns), then the group belonging to the tab on show. The
/// commands for the *other* tab are left out rather than greyed -- a Pack-mode
/// Edit menu of nine dead song-editing items said nothing but "not here", and
/// a command one tab-click away is not lost.
pub fn bar(ui: &mut egui::Ui, palette: &Palette, state: &MenuState, actions: &mut Vec<Action>) {
    // Which screen's commands to draw. The song-bound items act on the editor's
    // song, which the Pack tab hides; the pack items need a pack, which only the
    // Pack tab can be showing.
    let editor = !state.on_pack_tab;
    // Format-specific items are shown only for the format they apply to: a VGM
    // has no DRO header to inspect, a DRO has nowhere to store a tag, and only a
    // DRO can be converted to another format.
    let is_dro = state.song_type == Some(SongFileType::Dro);
    let is_vgm = state.song_type == Some(SongFileType::Vgm);
    egui::MenuBar::new().ui(ui, |ui| {
        ui.menu_button("File", |ui| {
            widen(ui);
            // Both openers, on both screens: opening the other kind of project is
            // how you get to the other tab in the first place.
            if item(ui, "Open Song...", Some(&OPEN)) {
                actions.push(Action::File(FileAction::Open));
            }
            if item(ui, "Open Pack Folder...", None) {
                actions.push(Action::Pack(PackAction::OpenFolder));
            }
            // A pack that lives in a .zip: the same project, edited in memory.
            // Offered beside the folder opener rather than hidden behind "Open
            // DroSong", which is where a .zip would otherwise have to be found.
            if item(ui, "Open Pack Zip...", None) {
                actions.push(Action::Pack(PackAction::OpenZip));
            }
            crate::theme::separator(ui, palette);
            if editor {
                if item(ui, "Save", Some(&SAVE)) {
                    actions.push(Action::File(FileAction::Save));
                }
                if item(ui, "Save As...", Some(&SAVE_AS)) {
                    actions.push(Action::File(FileAction::SaveAs));
                }
                crate::theme::separator(ui, palette);
                if state.can_render && item(ui, "Render to WAV...", None) {
                    actions.push(Action::File(FileAction::OpenRenderWav));
                }
                if state.can_split_channels && item(ui, "Split Channels...", None) {
                    actions.push(Action::File(FileAction::OpenSplit));
                }
                // Split one capture into its per-song files, for any chips: where
                // a capture falls silent is not an OPL question.
                if item(ui, "Split Songs...", None) {
                    actions.push(Action::File(FileAction::OpenSplitSongs));
                }
                // Convert to another format, in an expanding submenu. DRO only: a
                // VGM has no format this app can convert it to, and which
                // conversions a DRO offers depends on its version.
                if is_dro {
                    ui.menu_button("Convert", |ui| {
                        if item(ui, "Convert to VGM", None) {
                            actions.push(Action::Edit(EditAction::ConvertToVgm));
                        }
                        // Only a v2 has anywhere to go: v1 is already the older
                        // format.
                        if state.is_dro_v2 && item(ui, "Convert to DRO v1", None) {
                            actions.push(Action::Edit(EditAction::ConvertToDro1));
                        }
                    });
                }
                crate::theme::separator(ui, palette);
                if item(ui, "Close Song", None) {
                    actions.push(Action::File(FileAction::Close));
                }
            } else {
                // The pack's own outputs, in the order they are produced.
                if item(ui, "Save Package Files", None) {
                    actions.push(Action::Pack(PackAction::SaveDocs));
                }
                if item(ui, "Export Zip...", None) {
                    actions.push(Action::Pack(PackAction::ExportZip));
                }
                crate::theme::separator(ui, palette);
                if item(ui, "Close Pack", None) {
                    actions.push(Action::Pack(PackAction::Close));
                }
            }
            crate::theme::separator(ui, palette);
            if item(ui, "Settings...", None) {
                actions.push(Action::Settings(SettingsAction::Open));
            }
            crate::theme::separator(ui, palette);
            if item(ui, "Exit", None) {
                actions.push(Action::File(FileAction::Exit));
            }
        });

        ui.menu_button("Edit", |ui| {
            widen(ui);
            let undo_label = match &state.undo_description {
                Some(description) => format!("Undo {description}"),
                None => "Undo".to_owned(),
            };
            let redo_label = match &state.redo_description {
                Some(description) => format!("Redo {description}"),
                None => "Redo".to_owned(),
            };
            // Undo/Redo work on both tabs: the app fills can_undo/can_redo from
            // the editor's song history or the pack file-edit history to match.
            if enabled_item(ui, state.can_undo, &undo_label, Some(&UNDO)) {
                actions.push(Action::Edit(EditAction::Undo));
            }
            if enabled_item(ui, state.can_redo, &redo_label, Some(&REDO)) {
                actions.push(Action::Edit(EditAction::Redo));
            }
            // On the Pack tab the rest of this menu edits a song that is not on
            // screen. What belongs there instead are the batch operations the
            // Tracks section carries, in the two groups its silkscreen names.
            if !editor {
                crate::theme::separator(ui, palette);
                ui.menu_button("Levels", |ui| {
                    widen(ui);
                    if item(ui, "Scan Volumes", None) {
                        actions.push(Action::Pack(PackAction::ScanVolumes));
                    }
                    // Two items rather than one plus a mode: which levelling ran
                    // is the whole question, and a menu cannot show a latch.
                    // Both need peaks to level *from*, so both wait for the scan.
                    let scanned = state.pack_has_peaks;
                    if enabled_item(ui, scanned, "Apply Album Level", None) {
                        actions.push(Action::Pack(PackAction::ApplySuggestedModifiers {
                            album: true,
                        }));
                    }
                    if enabled_item(ui, scanned, "Apply Track Levels", None) {
                        actions.push(Action::Pack(PackAction::ApplySuggestedModifiers {
                            album: false,
                        }));
                    }
                });
                // "Track Tags", not "Tags": the pack's section strip has a Tags
                // tab holding the *package* metadata, and one label must not
                // name two different things on the same screen.
                ui.menu_button("Track Tags", |ui| {
                    widen(ui);
                    if item(ui, "Bulk Tag...", None) {
                        actions.push(Action::Pack(PackAction::OpenBulkTag));
                    }
                    if item(ui, "Fix Dates", None) {
                        actions.push(Action::Pack(PackAction::ConvertDatesToHyphens));
                    }
                    if item(ui, "Fix File Names", None) {
                        actions.push(Action::Pack(PackAction::RenameFromTags));
                    }
                });
                return;
            }
            crate::theme::separator(ui, palette);
            // Navigation and search, which find a row rather than change one.
            ui.menu_button("Find", |ui| {
                widen(ui);
                if item(ui, "Goto...", Some(&GOTO)) {
                    actions.push(Action::Edit(EditAction::OpenGoto));
                }
                if item(ui, "Find Register...", Some(&FIND_REGISTER)) {
                    actions.push(Action::Edit(EditAction::OpenFindRegister));
                }
                // Marking and looping work on a DRO too, so Find Loop is offered
                // for both formats; only the dialog's Apply button is VGM-gated.
                if item(ui, "Find Loop...", None) {
                    actions.push(Action::Loop(LoopAction::OpenSearch));
                }
            });
            // Everything about the loop region in one place: the two markers, the
            // clear, and the one thing that writes them into the file. The
            // gestures ([ and ], and modifier-clicks on the waveform) are the
            // fast path; this submenu is how they are discovered.
            ui.menu_button("Loop", |ui| {
                widen(ui);
                if ui
                    .add(
                        egui::Button::new("Set Loop Start")
                            .shortcut_text(shortcut_text(&SET_LOOP_START)),
                    )
                    .clicked()
                    && let Some(row) = state.focused_row
                {
                    actions.push(Action::Loop(LoopAction::SetStart(row)));
                }
                if ui
                    .add(
                        egui::Button::new("Set Loop End")
                            .shortcut_text(shortcut_text(&SET_LOOP_END)),
                    )
                    .clicked()
                    && let Some(row) = state.focused_row
                {
                    actions.push(Action::Loop(LoopAction::SetEnd(row + 1)));
                }
                if item(ui, "Clear Loop Markers", None) {
                    actions.push(Action::Loop(LoopAction::ClearMarkers));
                }
                // Marking and looping work on a DRO too -- auditioning a region
                // is useful whatever the format -- but only a VGM has anywhere
                // to store the result.
                if is_vgm && item(ui, "Apply Loop to Metadata", None) {
                    actions.push(Action::Loop(LoopAction::ApplyToMetadata));
                }
            });
            crate::theme::separator(ui, palette);
            if is_dro && enabled_item(ui, editor, "DRO Info...", Some(&DRO_INFO)) {
                actions.push(Action::Edit(EditAction::OpenDroInfo));
            }
            if is_vgm && enabled_item(ui, editor, "Edit Tag", None) {
                actions.push(Action::Edit(EditAction::OpenEditTag));
            }
            if is_vgm && enabled_item(ui, editor, "Edit VGM Metadata", None) {
                actions.push(Action::Edit(EditAction::OpenVgmMetadata));
            }
            if is_vgm && enabled_item(ui, editor, "Optimize VGM", None) {
                actions.push(Action::Edit(EditAction::OptimizeVgm));
            }
            // Either OPL document, DRO or VGM: the instruments are read off the
            // register writes, which both are made of.
            if state.is_opl && enabled_item(ui, editor, "Instruments...", Some(&INSTRUMENTS)) {
                actions.push(Action::Edit(EditAction::OpenInstruments {
                    merge_modulator_level: false,
                }));
            }
            crate::theme::separator(ui, palette);
            // The three ways to take instructions out of the song, together: two
            // act on the marked region (and need one marked), one on the
            // selected rows. They edit the stream rather than the metadata, so
            // unlike Apply Loop they work on a DRO as well -- cropping a DRO down
            // to its good part is the reason this app exists.
            // Offered whenever a VGM is open, because a header only
            // disagrees with its stream by accident, and the user cannot
            // know theirs does until they look.
            if is_vgm && enabled_item(ui, editor, "Fix Header…", None) {
                actions.push(Action::Edit(EditAction::AuditHeader));
            }
            let marked = editor && state.has_marked_region;
            if enabled_item(ui, marked, "Crop to Marked Region", None) {
                actions.push(Action::Loop(LoopAction::CropToMarkers));
            }
            if enabled_item(ui, marked, "Delete Marked Region", None) {
                actions.push(Action::Loop(LoopAction::DeleteMarkedRegion));
            }
            // Changing a row, beside taking rows out. A VGM's alone: a DRO
            // spells its registers in ways a single edit cannot keep.
            if is_vgm
                && enabled_item(
                    ui,
                    editor && state.can_edit_row,
                    "Edit Instruction...",
                    Some(&EDIT_INSTRUCTION),
                )
            {
                actions.push(Action::Edit(EditAction::OpenEditInstruction));
            }
            let can_insert = editor && state.can_insert_row;
            for (label, shortcut, side) in [
                (
                    "Insert Instruction Above...",
                    &INSERT_ABOVE,
                    InsertSide::Above,
                ),
                (
                    "Insert Instruction Below...",
                    &INSERT_BELOW,
                    InsertSide::Below,
                ),
            ] {
                if is_vgm && enabled_item(ui, can_insert, label, Some(shortcut)) {
                    actions.push(Action::Edit(EditAction::OpenInsertInstruction { side }));
                }
            }
            if is_vgm && enabled_item(ui, can_insert, "Insert Note Cut-offs", Some(&CUT_OFFS)) {
                actions.push(Action::Edit(EditAction::InsertCutOffs));
            }
            // The Del key is handled as a plain key, not a shortcut; the hint
            // matches the label "&Delete Instruction(s)\tDEL".
            if ui
                .add_enabled(
                    editor,
                    egui::Button::new("Delete Instruction(s)")
                        .shortcut_text(shortcut_text(&DELETE_SELECTION)),
                )
                .clicked()
            {
                actions.push(Action::Edit(EditAction::DeleteSelection));
            }
        });

        ui.menu_button("Help", |ui| {
            widen(ui);
            if item(ui, "Help...", Some(&HELP)) {
                actions.push(Action::Ui(UiAction::Help));
            }
            if item(ui, "About...", None) {
                actions.push(Action::Ui(UiAction::About));
            }
        });
    });
}

/// Claims a width the longest item in the menu fits on one line.
///
/// A menu sizes itself to the widest item drawn *so far*, and the first two are
/// Undo and Redo -- so "Delete Instruction(s) Del" wrapped to three lines in a
/// box shaped by "Undo Ctrl+Z". A menu that grows as it is read is worse than
/// one that starts wide, and at a 16px DOS font the longest label here is around
/// 34 characters including its shortcut.
fn widen(ui: &mut egui::Ui) {
    ui.set_min_width(300.0);
}

fn item(ui: &mut egui::Ui, label: &str, shortcut: Option<&KeyboardShortcut>) -> bool {
    enabled_item(ui, true, label, shortcut)
}

fn enabled_item(
    ui: &mut egui::Ui,
    enabled: bool,
    label: &str,
    shortcut: Option<&KeyboardShortcut>,
) -> bool {
    let mut button = egui::Button::new(label);
    if let Some(shortcut) = shortcut {
        // The app's own formatter, not the context's: the menu hint and the Help
        // dialog's key column must read the same.
        button = button.shortcut_text(shortcut_text(shortcut));
    }
    ui.add_enabled(enabled, button).clicked()
}
