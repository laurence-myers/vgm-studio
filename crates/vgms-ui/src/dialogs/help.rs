//! Help: what the app is for, and every key and gesture it listens to.
//!
//! The shortcuts are grouped by *where* they work, because that is the question
//! being asked -- "what can I press here" -- and because several keys mean
//! different things on the two tabs (Ctrl+S saves a song in the editor and the
//! package files in pack mode). Anything the app listens for is listed; a
//! shortcut that is not in this file is not implemented.

use egui::KeyboardShortcut;

use crate::action::Action;
use crate::menus::{self, shortcut_text};
use crate::theme::Palette;

/// What a row's key column says.
///
/// `Bound` names the app's own binding constants, so the text shown is
/// generated from the binding itself: rebind a key and this dialog follows it,
/// and [`menus::ALL_SHORTCUTS`] is checked against these entries so a new
/// binding cannot go undocumented. `Text` is for the gestures and key *ranges*
/// that are not single bindings -- a mouse click, the nine channel digits.
enum Keys {
    /// One binding, or several shown as alternatives (`Del / Backspace`).
    Bound(&'static [KeyboardShortcut]),
    Text(&'static str),
}

impl Keys {
    /// The key column's text: the bindings formatted and joined, or the literal.
    fn text(&self) -> String {
        match self {
            Self::Bound(shortcuts) => shortcuts
                .iter()
                .map(shortcut_text)
                .collect::<Vec<_>>()
                .join(" / "),
            Self::Text(text) => (*text).to_owned(),
        }
    }
}

/// One table in the dialog: a heading, an optional line of context, and its
/// key/meaning rows.
struct Section {
    title: &'static str,
    note: Option<&'static str>,
    rows: &'static [(Keys, &'static str)],
}

const SECTIONS: &[Section] = &[
    Section {
        title: "Anywhere",
        note: None,
        rows: &[
            (
                Keys::Bound(&[menus::OPEN]),
                "Open a song (.dro, .vgm, .vgz)",
            ),
            (
                Keys::Bound(&[menus::UNDO]),
                "Undo -- the song in the editor, the file edits in pack mode",
            ),
            (Keys::Bound(&[menus::REDO]), "Redo"),
            (Keys::Bound(&[menus::REDO_ALT]), "Redo"),
            (Keys::Bound(&[menus::HELP]), "This dialog"),
            (Keys::Text("Esc"), "Close the open dialog"),
        ],
    },
    Section {
        title: "Editor: playback",
        note: None,
        rows: &[
            (Keys::Bound(&[menus::PLAY_STOP]), "Play / stop"),
            (
                Keys::Text("1 - 9"),
                "Mute or unmute channels 1 to 9 of the selected chip",
            ),
            (
                Keys::Text("Shift+1 - 9"),
                "Mute or unmute channels 10 to 18",
            ),
            (
                Keys::Text("Right-click a channel"),
                "Solo it; right-click again to restore the rest",
            ),
            (
                Keys::Text("Click a chip's lamp"),
                "Mute or unmute the whole chip",
            ),
            (
                Keys::Text("Right-click a chip's lamp"),
                "Solo the chip and unmute it; right-click again to restore the rest",
            ),
            (
                Keys::Text("Drag a pan knob left / right"),
                "Pan it: right pans right, left pans left",
            ),
            (
                Keys::Text("Drag a trim knob up / down"),
                "Set its level: up raises, down lowers",
            ),
            (Keys::Text("Scroll over a knob"), "Step its value"),
            (
                Keys::Text("Shift+drag / Shift+scroll"),
                "Fine adjustment (also lifts the snap detents)",
            ),
            (
                Keys::Text("Right-click / double-click a chip's knob"),
                "Reset that chip's level to 100%",
            ),
        ],
    },
    Section {
        title: "Media keys",
        note: Some(
            "The OS media-transport keys, handled even while the window is not focused \
             (Windows, and the web build's browser tab).",
        ),
        rows: &[
            (
                Keys::Text("Play / Pause"),
                "Play, pause, or toggle playback",
            ),
            (Keys::Text("Stop"), "Stop playback"),
        ],
    },
    Section {
        title: "Editor: moving about",
        note: Some("The selected row is where playback starts."),
        rows: &[
            (
                Keys::Bound(&[menus::SELECTION_UP, menus::SELECTION_DOWN]),
                "Move the selection one instruction",
            ),
            (Keys::Text("Shift+Up / Down"), "Extend the selection"),
            (
                Keys::Bound(&[menus::PREVIOUS_DELAY, menus::NEXT_DELAY]),
                "Jump to the previous / next delay",
            ),
            (
                Keys::Bound(&[menus::GOTO]),
                "Go to an instruction by position",
            ),
            (
                Keys::Bound(&[menus::FIND_REGISTER]),
                "Find a register write",
            ),
            (
                Keys::Bound(&[menus::DRO_INFO]),
                "DRO header info (DRO only)",
            ),
        ],
    },
    Section {
        title: "Editor: editing",
        note: Some("Every edit here is undoable."),
        rows: &[
            (
                Keys::Bound(&[menus::DELETE_SELECTION, menus::DELETE_SELECTION_ALT]),
                "Delete the selected instructions",
            ),
            (
                Keys::Bound(&[menus::EDIT_INSTRUCTION]),
                "Edit the selected row: a wait, or an OPL2/OPL3 write (VGM only)",
            ),
            (
                Keys::Bound(&[menus::INSERT_ABOVE]),
                "Insert an OPL2/OPL3 write above the selection, or at the end with nothing selected (VGM only)",
            ),
            (
                Keys::Bound(&[menus::INSERT_BELOW]),
                "Insert one below the selection, or at the end",
            ),
            (
                Keys::Bound(&[menus::CUT_OFFS]),
                "Key off every voice sounding at the selected row (OPL2/OPL3 VGM only)",
            ),
            (
                Keys::Bound(&[menus::SET_LOOP_START]),
                "Set the loop start at the selected row",
            ),
            (
                Keys::Bound(&[menus::SET_LOOP_END]),
                "Set the loop end just past the selected row",
            ),
            (
                Keys::Bound(&[menus::INSTRUMENTS]),
                "The instruments an OPL song plays (OPL2 and OPL3 only)",
            ),
            (Keys::Bound(&[menus::SAVE]), "Save"),
            (Keys::Bound(&[menus::SAVE_AS]), "Save as..."),
        ],
    },
    Section {
        title: "Editor: the mouse",
        note: Some("The waveform is the strip above the instruction table."),
        rows: &[
            (
                Keys::Text("Click the waveform"),
                "Start playback there, and scroll the table to it",
            ),
            (Keys::Text("Shift+click"), "Set the loop start"),
            (Keys::Text("Shift+right-click"), "Set the loop end"),
            (Keys::Text("Click a row"), "Select it"),
            (
                Keys::Text("Ctrl+click a row"),
                "Add it to (or take it out of) the selection",
            ),
            (
                Keys::Text("Shift+click a row"),
                "Extend the selection to it",
            ),
            (Keys::Text("Double-click a row"), "Edit it"),
        ],
    },
    Section {
        title: "Instruments dialog",
        note: Some("Nothing here reaches the song until Apply to Song."),
        rows: &[
            (
                Keys::Text("Drag a knob up / down"),
                "Set its value: up raises, down lowers",
            ),
            (Keys::Text("Scroll over a knob"), "Step its value"),
            (Keys::Text("Shift+drag / Shift+scroll"), "Fine adjustment"),
            (
                Keys::Text("Right-click / double-click a knob"),
                "Return it to what the song plays",
            ),
            (
                Keys::Text("Click the algorithm or a waveform"),
                "Step to the next; right-click steps back",
            ),
            (
                Keys::Text("Z X C V B N M , . /"),
                "With Typing keyboard on: play C D E F G A B, and on up",
            ),
            (Keys::Text("S D G H J L ;"), "The sharps between them"),
            (
                Keys::Text("Q W E R T Y U I O P"),
                "The same notes an octave higher",
            ),
            (Keys::Text("2 3 5 6 7 9 0"), "The sharps between those"),
            (
                Keys::Text("Hold a piano key"),
                "Play it; slide along the strip to run along the notes",
            ),
        ],
    },
    Section {
        title: "Pack mode",
        note: Some("The tab appears once a pack folder is open."),
        rows: &[
            (
                Keys::Bound(&[menus::SAVE]),
                "Save the package .txt and .m3u",
            ),
            (
                Keys::Bound(&[menus::UNDO, menus::REDO]),
                "Undo / redo the folder's file edits",
            ),
            (Keys::Text("Click a track"), "Focus it for the keys below"),
            (
                Keys::Bound(&[menus::MOVE_TRACK_UP, menus::MOVE_TRACK_DOWN]),
                "Move the focused track up or down the order",
            ),
            (Keys::Text("Drag the grip"), "Reorder a track by hand"),
            (Keys::Text("Double-click a track"), "Open it in the editor"),
            (
                Keys::Text("Track menu \u{22EF} > Optimize"),
                "Optimize one track and write it back only if it renders the same",
            ),
            (
                Keys::Text("Optimize All"),
                "Optimize every track that way, one after another",
            ),
        ],
    },
];

const ONLINE: &str = "https://github.com/laurence-myers/vgm-studio";

/// The dialog holds nothing: what it shows is the same table every time.
#[derive(Debug)]
pub struct HelpDialog;

impl HelpDialog {
    /// Draws the modal. Returns `false` once closed.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        palette: &Palette,
        _actions: &mut Vec<Action>,
    ) -> bool {
        let footer = super::Footer::close_only(palette);
        // Wider than the app's other dialogs: this one is a reference table read
        // across, not a form filled in down.
        let open = super::dialog_modal_sized(
            ctx,
            "help-modal",
            "Help",
            palette,
            super::WIDE_MODAL_WIDTH,
            |ui| {
                ui.colored_label(palette.muted, crate::strings::HELP_ADVICE);
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(palette.muted, crate::strings::HELP_FULL_INSTRUCTIONS);
                    ui.hyperlink(ONLINE);
                });

                // Grid spacing between the key and meaning columns.
                const COL_GAP: f32 = 16.0;
                let avail = ui.available_width();
                let mono = egui::TextStyle::Monospace.resolve(ui.style());
                for section in SECTIONS {
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new(section.title)
                            .color(palette.data_label)
                            .strong(),
                    );
                    if let Some(note) = section.note {
                        ui.colored_label(palette.muted, note);
                    }
                    ui.add_space(2.0);
                    // The key column takes its widest entry (capped so a narrow
                    // window still leaves the meaning room); the meaning column
                    // wraps in what is left. Bounding every column keeps the
                    // table inside the modal, so it never scrolls sideways.
                    let key_w = section
                        .rows
                        .iter()
                        .map(|(keys, _)| {
                            ui.fonts_mut(|fonts| {
                                fonts
                                    .layout_no_wrap(
                                        keys.text(),
                                        mono.clone(),
                                        egui::Color32::PLACEHOLDER,
                                    )
                                    .size()
                                    .x
                            })
                        })
                        .fold(0.0_f32, f32::max)
                        .min(avail * 0.45);
                    let meaning_w = (avail - key_w - COL_GAP).max(80.0);
                    egui::Grid::new(section.title)
                        .num_columns(2)
                        .striped(true)
                        .spacing([COL_GAP, 3.0])
                        .min_col_width(key_w.min(150.0))
                        .max_col_width(meaning_w)
                        .show(ui, |ui| {
                            for (keys, meaning) in section.rows {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(keys.text())
                                            .monospace()
                                            .color(palette.data_text),
                                    )
                                    .wrap(),
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(*meaning).color(palette.label),
                                    )
                                    .wrap(),
                                );
                                ui.end_row();
                            }
                        });
                }
            },
            |ui| footer.show(ui),
        );
        open && !footer.closed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_says_a_key_and_what_it_does() {
        for section in SECTIONS {
            assert!(!section.rows.is_empty(), "{} has no rows", section.title);
            for (keys, meaning) in section.rows {
                assert!(
                    !keys.text().trim().is_empty(),
                    "{} has a blank key",
                    section.title
                );
                assert!(
                    !meaning.trim().is_empty(),
                    "{} in {} says nothing",
                    keys.text(),
                    section.title
                );
            }
        }
    }

    #[test]
    fn every_binding_the_app_makes_is_documented() {
        // Derived from the bindings themselves: a shortcut added to
        // `ALL_SHORTCUTS` and left out of the tables above fails here rather
        // than going quietly undocumented.
        let documented: Vec<KeyboardShortcut> = SECTIONS
            .iter()
            .flat_map(|section| section.rows)
            .filter_map(|(keys, _)| match keys {
                Keys::Bound(shortcuts) => Some(shortcuts.iter().copied()),
                Keys::Text(_) => None,
            })
            .flatten()
            .collect();
        for shortcut in menus::ALL_SHORTCUTS {
            assert!(
                documented.contains(shortcut),
                "{} is bound but the Help dialog does not list it",
                shortcut_text(shortcut)
            );
        }
    }

    #[test]
    fn the_key_column_is_written_from_the_binding() {
        // Not a literal that happens to match: rebinding a key has to move the
        // text in the dialog with it.
        assert_eq!(Keys::Bound(&[menus::SAVE_AS]).text(), "Ctrl+Shift+S");
        assert_eq!(
            Keys::Bound(&[menus::MOVE_TRACK_UP, menus::MOVE_TRACK_DOWN]).text(),
            "Alt+Up / Alt+Down"
        );
        assert_eq!(Keys::Bound(&[menus::PLAY_STOP]).text(), "Space");
    }
}
