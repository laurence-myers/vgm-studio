//! Edit Instruction: the key, the dialog, and what it does to the song.
//! (kittest cannot double-click, so the table's double-click is not driven
//! here; it emits the same action Enter does.)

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
