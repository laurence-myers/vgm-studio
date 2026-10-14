//! Edit Instruction, Insert Instruction and Insert Note Cut-offs: the keys,
//! the gestures, the dialog, and what they do to the song.

use egui::accesskit::Role;

use super::*;
use crate::test_song::{instruments_vgm, instruments_vgm_bytes};

/// The instruments fixture open, with row 0 (`YMF262 p1 0x05 <- 0x01`)
/// selected and the dialog opened on it by Enter.
fn editing_row_0() -> Harness<'static, VgmStudioApp> {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    harness.state_mut().editor.selection.select_only(0);
    harness.key_press(Key::Enter);
    harness.run();
    assert!(
        harness.state().dialogs.instruction.is_some(),
        "Enter opens it"
    );
    harness
}

/// Replaces the text of the `nth` field in the dialog with `text`.
fn retype(harness: &mut Harness<'static, VgmStudioApp>, nth: usize, text: &str) {
    harness
        .get_all_by_role(Role::MultilineTextInput)
        .nth(nth)
        .unwrap()
        .focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    harness
        .get_all_by_role(Role::MultilineTextInput)
        .nth(nth)
        .unwrap()
        .type_text(text);
    harness.run();
}

#[test]
fn enter_edits_the_selected_row_and_ctrl_z_puts_it_back() {
    let mut harness = editing_row_0();
    retype(&mut harness, 1, "0");
    harness.get_by_label("OK").click();
    harness.run();

    assert!(
        harness.state().dialogs.instruction.is_none(),
        "OK closes it"
    );
    let row = |harness: &Harness<'static, VgmStudioApp>| {
        harness
            .state()
            .editor
            .vgm()
            .unwrap()
            .stream()
            .unwrap()
            .raw_command(0)
            .unwrap()
            .to_vec()
    };
    assert_eq!(row(&harness), [0x5F, 0x05, 0x00]);
    assert_eq!(
        harness.state().status,
        crate::strings::APP_STATUS_ROW_EDITED
    );

    harness.key_press_modifiers(Modifiers::COMMAND, Key::Z);
    harness.run();
    assert_eq!(
        harness.state().editor.save_bytes().unwrap(),
        instruments_vgm_bytes()
    );
}

/// Two clicks of the primary button at `pos`, a frame apart, with
/// `modifiers` held: as a real double-click arrives -- each click its own
/// click to the widget, and the second, within egui's double-click delay,
/// also a double-click.
fn double_click(
    harness: &mut Harness<'static, VgmStudioApp>,
    pos: egui::Pos2,
    modifiers: Modifiers,
) {
    harness.input_mut().modifiers = modifiers;
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(pos));
    for _ in 0..2 {
        for pressed in [true, false] {
            harness.input_mut().events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers,
            });
        }
        harness.step();
    }
    harness.input_mut().modifiers = Modifiers::NONE;
    harness.run();
}

/// Double-clicking a row opens it -- with Ctrl held too, which toggles the
/// row on and off again on the way and so must not leave it unselected.
#[test]
fn double_clicking_a_row_edits_it_whatever_the_modifiers() {
    for modifiers in [Modifiers::NONE, Modifiers::COMMAND] {
        let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
        harness.state_mut().editor.selection.select_only(2);
        harness.run();
        let row = harness.get_by_label("0x0001").rect().center();
        double_click(&mut harness, row, modifiers);
        assert!(
            harness.state().dialogs.instruction.is_some(),
            "{modifiers:?}: {}",
            harness.state().status
        );
        assert_eq!(
            harness.state().editor.selection.iter().collect::<Vec<_>>(),
            [1],
            "{modifiers:?}"
        );
    }
}

/// Enter held down repeats: the repeats that follow the press that opened
/// the dialog must not OK it before anything is typed.
#[test]
fn a_held_enter_does_not_ok_the_dialog_it_opened() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    harness.state_mut().editor.selection.select_only(0);
    // Down, and held: egui marks each later press of a key still down as a
    // repeat, as the OS's auto-repeat arrives.
    let enter = |pressed| egui::Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    harness.input_mut().events.push(enter(true));
    harness.run();
    assert!(
        harness.state().dialogs.instruction.is_some(),
        "Enter opens it"
    );
    harness.input_mut().events.push(enter(true));
    harness.run();
    assert!(
        harness.state().dialogs.instruction.is_some(),
        "{}",
        harness.state().status
    );
    harness.input_mut().events.push(enter(false));
    harness.run();
}

/// Where a row cannot be edited -- any row of a DRO -- a double-click is the
/// two clicks it always was: a Ctrl+double-click toggles the row out and back
/// in, and the range around it stays.
#[test]
fn a_double_click_where_nothing_can_be_edited_is_two_clicks() {
    let (mut harness, _handles) = harness_with_song(&tone_song());
    harness.state_mut().editor.selection.select_range(1, 3);
    harness.run();
    let row = harness.get_by_label("0x0002").rect().center();
    double_click(&mut harness, row, Modifiers::COMMAND);
    assert!(harness.state().dialogs.instruction.is_none());
    assert_eq!(
        harness.state().editor.selection.iter().collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_ne!(
        harness.state().status,
        crate::strings::APP_STATUS_ROWS_VGM_ONLY
    );
}

#[test]
fn enter_in_a_field_is_ok() {
    let mut harness = editing_row_0();
    retype(&mut harness, 0, "4");
    harness.key_press(Key::Enter);
    harness.run();
    assert!(harness.state().dialogs.instruction.is_none());
    assert_eq!(
        harness
            .state()
            .editor
            .vgm()
            .unwrap()
            .stream()
            .unwrap()
            .raw_command(0),
        Some(&[0x5F, 0x04, 0x01][..])
    );
}

#[test]
fn a_value_out_of_range_keeps_the_dialog_open() {
    let mut harness = editing_row_0();
    retype(&mut harness, 1, "1FF");
    harness.get_by_label(crate::strings::INSTRUCTION_BAD_VALUE);
    harness.get_by_label("OK").click();
    harness.run();
    assert!(harness.state().dialogs.instruction.is_some());
    assert!(!harness.state().editor.can_undo(), "nothing was applied");
}

#[test]
fn a_wait_row_is_edited_in_samples() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    let file = harness.state().editor.vgm().unwrap();
    let wait = (0..file.len())
        .find(|&index| file.stream().unwrap().get(index) == Some(vgms_core::VgmCommand::Wait(8820)))
        .unwrap();
    harness.state_mut().editor.selection.select_only(wait);
    harness.key_press(Key::Enter);
    harness.run();
    retype(&mut harness, 0, "441");
    harness.get_by_label("10.00 ms");
    harness.get_by_label("OK").click();
    harness.run();
    assert_eq!(
        harness
            .state()
            .editor
            .vgm()
            .unwrap()
            .stream()
            .unwrap()
            .get(wait),
        Some(vgms_core::VgmCommand::Wait(441))
    );
}

#[test]
fn a_dro_offers_no_row_editing() {
    let (mut harness, _handles) = harness_with_song(&tone_song());
    harness.state_mut().editor.selection.select_only(0);
    harness.key_press(Key::Enter);
    harness.run();
    assert!(harness.state().dialogs.instruction.is_none());
    assert_eq!(
        harness.state().status,
        crate::strings::APP_STATUS_ROWS_VGM_ONLY
    );
    harness.get_by_label("Edit").click();
    harness.run();
    assert!(
        harness
            .query_by_label_contains("Edit Instruction")
            .is_none(),
        "the item is a VGM's alone"
    );
}

#[test]
fn the_menu_item_waits_for_one_editable_row() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    harness.get_by_label("Edit").click();
    harness.run();
    assert!(
        harness
            .get_by_label_contains("Edit Instruction")
            .accesskit_node()
            .is_disabled(),
        "nothing selected"
    );
    harness.key_press(Key::Escape);
    harness.run();

    harness.state_mut().editor.selection.select_only(0);
    harness.get_by_label("Edit").click();
    harness.run();
    harness.get_by_label_contains("Edit Instruction").click();
    harness.run();
    assert!(harness.state().dialogs.instruction.is_some());
}

// -- Insert Instruction -------------------------------------------------------

/// The raw bytes of row `index`.
fn row_bytes(harness: &Harness<'static, VgmStudioApp>, index: usize) -> Vec<u8> {
    harness
        .state()
        .editor
        .vgm()
        .unwrap()
        .stream()
        .unwrap()
        .raw_command(index)
        .unwrap()
        .to_vec()
}

/// Types a register and a value into an open Insert Instruction, and OKs it.
fn fill_in(harness: &mut Harness<'static, VgmStudioApp>, register: &str, value: &str) {
    assert!(harness.state().dialogs.instruction.is_some());
    retype(harness, 0, register);
    retype(harness, 1, value);
    harness.get_by_label("OK").click();
    harness.run();
}

#[test]
fn insert_adds_a_write_above_the_selection() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    let len = harness.state().editor.len();
    let old_row_3 = row_bytes(&harness, 3);
    harness.state_mut().editor.selection.select_only(3);
    harness.key_press(Key::Insert);
    harness.run();
    fill_in(&mut harness, "bd", "0");

    assert_eq!(harness.state().editor.len(), len + 1,);
    assert_eq!(row_bytes(&harness, 3), [0x5E, 0xBD, 0x00]);
    assert_eq!(row_bytes(&harness, 4), old_row_3);
    assert_eq!(harness.state().editor.selection.first(), Some(3));
    assert_eq!(
        harness.state().status,
        crate::strings::APP_STATUS_ROW_INSERTED
    );

    harness.key_press_modifiers(Modifiers::COMMAND, Key::Z);
    harness.run();
    assert_eq!(
        harness.state().editor.save_bytes().unwrap(),
        instruments_vgm_bytes()
    );
}

#[test]
fn alt_insert_adds_one_below_it() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    harness.state_mut().editor.selection.select_only(3);
    harness.key_press_modifiers(Modifiers::ALT, Key::Insert);
    harness.run();
    fill_in(&mut harness, "BD", "20");
    assert_eq!(row_bytes(&harness, 4), [0x5E, 0xBD, 0x20]);
    assert_eq!(harness.state().editor.selection.first(), Some(4));
}

/// Undo re-arms the loop with the markers it put back: a region running to
/// the end must not be left armed past it.
#[test]
fn undoing_an_insert_re_arms_the_loop_inside_the_song() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    let len = harness.state().editor.len();
    act(&mut harness, Action::Loop(LoopAction::TogglePlayback));
    harness.state_mut().editor.selection.clear();
    harness.key_press(Key::Insert);
    harness.run();
    fill_in(&mut harness, "B0", "0");
    let armed = |handles: &Handles| handles.audio.borrow().loops.last().copied().flatten();
    assert_eq!(armed(&handles).map(|config| config.end), Some(len + 1));

    harness.key_press_modifiers(Modifiers::COMMAND, Key::Z);
    harness.run();
    assert_eq!(armed(&handles).map(|config| config.end), Some(len));

    harness.key_press_modifiers(Modifiers::COMMAND, Key::Y);
    harness.run();
    assert_eq!(armed(&handles).map(|config| config.end), Some(len + 1));
}

#[test]
fn with_nothing_selected_a_row_goes_at_the_end() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    let len = harness.state().editor.len();
    harness.state_mut().editor.selection.clear();
    harness.key_press(Key::Insert);
    harness.run();
    fill_in(&mut harness, "B0", "0");
    assert_eq!(row_bytes(&harness, len), [0x5E, 0xB0, 0x00]);
}

#[test]
fn the_second_port_of_an_opl3_can_be_chosen() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    harness.state_mut().editor.selection.select_only(0);
    harness.key_press(Key::Insert);
    harness.run();
    // The dialog's drop-down, not the status bar's sample rate.
    harness
        .get_by(|node| node.role() == Role::ComboBox && node.value().as_deref() == Some("YMF262"))
        .click();
    harness.run();
    harness.get_by_label("YMF262 p1").click();
    harness.run();
    fill_in(&mut harness, "4", "0");
    assert_eq!(row_bytes(&harness, 0), [0x5F, 0x04, 0x00]);
}

/// The register can be picked by what it does rather than typed by number.
#[test]
fn a_register_can_be_picked_by_name() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    harness.state_mut().editor.selection.select_only(0);
    harness.key_press(Key::Insert);
    harness.run();
    harness
        .get_by(|node| node.role() == Role::ComboBox && node.value().as_deref() == Some(""))
        .click();
    harness.run();
    // Near the top of the list, so on screen without scrolling it.
    harness
        .get_by_label("20  Tremolo / Vibrato / Sustain / KSR / Frequency Multiplication Factor, channel 1, modulator")
        .click();
    harness.run();
    retype(&mut harness, 1, "1");
    harness.get_by_label("OK").click();
    harness.run();
    assert_eq!(row_bytes(&harness, 0), [0x5E, 0x20, 0x01]);
}

#[test]
fn a_vgm_without_an_opl_has_nothing_to_insert() {
    let (mut harness, _handles) = build(Some(other_chip_vgm_file()), false, false);
    harness.key_press(Key::Insert);
    harness.run();
    assert!(harness.state().dialogs.instruction.is_none());
    assert_eq!(
        harness.state().status,
        crate::strings::APP_STATUS_NO_WRITABLE_CHIP
    );
}

#[test]
fn a_dro_has_nothing_to_insert() {
    let (mut harness, _handles) = harness_with_song(&tone_song());
    harness.key_press(Key::Insert);
    harness.run();
    assert!(harness.state().dialogs.instruction.is_none());
    assert_eq!(
        harness.state().status,
        crate::strings::APP_STATUS_ROWS_VGM_ONLY
    );
}

// -- Insert Note Cut-offs -------------------------------------------------------

#[test]
fn ctrl_k_keys_off_what_is_sounding_and_ctrl_z_takes_it_back() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    let len = harness.state().editor.len();
    let stream_row = |bytes: &[u8]| {
        let stream = harness.state().editor.vgm().unwrap().stream().unwrap();
        (0..stream.len())
            .find(|&index| stream.raw_command(index) == Some(bytes))
            .unwrap()
    };
    // Just after the snare goes down, under the held pad.
    let at = stream_row(&[0x5E, 0xBD, 0x28]) + 1;
    harness.state_mut().editor.selection.select_only(at);
    harness.key_press_modifiers(Modifiers::COMMAND, Key::K);
    harness.run();

    assert_eq!(harness.state().editor.len(), len + 2);
    assert_eq!(row_bytes(&harness, at), [0x5E, 0xB0, 0x0D]);
    assert_eq!(row_bytes(&harness, at + 1), [0x5E, 0xBD, 0x20]);
    assert_eq!(
        harness.state().status,
        crate::strings::app_status_cut_offs(2)
    );

    harness.key_press_modifiers(Modifiers::COMMAND, Key::Z);
    harness.run();
    assert_eq!(
        harness.state().editor.save_bytes().unwrap(),
        instruments_vgm_bytes()
    );
}

/// A file with no chip cut-offs can be made for says that -- not that nothing
/// is sounding, which it cannot know.
#[test]
fn ctrl_k_without_an_opl_says_the_chip_cannot_be_cut() {
    let (mut harness, _handles) = build(Some(other_chip_vgm_file()), false, false);
    harness.key_press_modifiers(Modifiers::COMMAND, Key::K);
    harness.run();
    assert_eq!(
        harness.state().status,
        crate::strings::APP_STATUS_NO_CUT_OFF_CHIP
    );
    assert!(!harness.state().editor.can_undo());
}

#[test]
fn nothing_sounding_is_said_and_not_edited() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    harness.state_mut().editor.selection.select_only(0);
    harness.get_by_label("Edit").click();
    harness.run();
    harness
        .get_by_label_contains("Insert Note Cut-offs")
        .click();
    harness.run();
    assert_eq!(
        harness.state().status,
        crate::strings::APP_STATUS_NOTHING_SOUNDING
    );
    assert!(!harness.state().editor.can_undo());
}
