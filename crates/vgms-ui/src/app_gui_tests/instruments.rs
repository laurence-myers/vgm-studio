//! The Instruments dialog, driven through the whole app.

use super::*;
use crate::test_song::instruments_vgm;
use vgms_core::opl_patch::{OpField, PatchField, PatchKind};

fn open_instruments(harness: &mut Harness<'static, VgmStudioApp>) {
    act(
        harness,
        Action::Edit(EditAction::OpenInstruments {
            merge_modulator_level: false,
        }),
    );
    // A fixed dozen frames rather than `run`, which stops as soon as no repaint
    // is asked for: the table's auto-sized columns, the grid and the scrolled
    // body above the footer each settle from the frame before, so the footer --
    // where the buttons are -- keeps moving for eight or nine frames without
    // anything requesting one. A click is aimed at the rect the accessibility
    // tree last reported, and misses a button that has since moved.
    harness.run_steps(12);
}

/// Whether Edit > Instruments is on the menu for whatever is loaded.
fn offers_instruments(harness: &mut Harness<'static, VgmStudioApp>) -> bool {
    harness.get_by_label("Edit").click();
    harness.run();
    let offered = harness.query_by_label_contains("Instruments...").is_some();
    harness.key_press(Key::Escape);
    harness.run();
    offered
}

#[test]
fn instruments_is_offered_for_opl_songs_only() {
    let (mut dro, _handles) = harness_with_song(&tone_song());
    assert!(offers_instruments(&mut dro), "a DRO is an OPL song");

    let (mut vgm, _handles) = harness_with_vgm(&instruments_vgm());
    assert!(offers_instruments(&mut vgm), "so is an OPL VGM");

    let (mut other, _handles) = build(Some(other_chip_vgm_file()), false, false);
    assert!(
        !offers_instruments(&mut other),
        "a Neo Geo rip has no OPL operators to read"
    );

    let (mut empty, _handles) = empty_harness();
    assert!(!offers_instruments(&mut empty));
}

#[test]
fn opening_lists_what_the_song_plays() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);

    let dialog = harness.state().dialogs.instruments.as_ref().unwrap();
    assert_eq!(dialog.patch_count(), 3);
    assert_eq!(dialog.patch(1).unwrap().kind, PatchKind::FourOp);
    for name in ["Ins 001", "Ins 002", "Ins 003"] {
        assert!(
            harness.query_by_label_contains(name).is_some(),
            "{name} should be listed"
        );
    }
    assert!(harness.query_by_label_contains("3 instruments").is_some());
}

#[test]
fn a_dro_is_read_through_the_projection_that_plays_it() {
    let (mut harness, _handles) = harness_with_song(&tone_song());
    open_instruments(&mut harness);
    let dialog = harness.state().dialogs.instruments.as_ref().unwrap();
    assert_eq!(dialog.patch_count(), 1);
    assert_eq!(dialog.patch(0).unwrap().kind, PatchKind::TwoOp);
}

#[test]
fn the_shortcut_opens_the_dialog() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    harness.key_press_modifiers(Modifiers::COMMAND, Key::E);
    harness.run();
    assert!(harness.state().dialogs.instruments.is_some());
}

#[test]
fn a_song_that_is_not_opl_declines_with_a_status() {
    let (mut harness, _handles) = build(Some(other_chip_vgm_file()), false, false);
    open_instruments(&mut harness);
    assert!(harness.state().dialogs.instruments.is_none());
    assert_eq!(
        harness.state().status,
        crate::strings::APP_STATUS_INSTRUMENTS_OPL_ONLY
    );
}

#[test]
fn loading_another_song_closes_the_dialog() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    assert!(harness.state().dialogs.instruments.is_some());

    handles
        .files
        .borrow_mut()
        .picked
        .push_back(Ok(picked(&tone_song())));
    harness.run();
    assert!(
        harness.state().dialogs.instruments.is_none(),
        "the instruments listed belonged to the song that was replaced"
    );
}

/// The audition takes the audio output for one note, then gives it back: the
/// next Play reloads the song rather than replaying the note.
#[test]
fn auditioning_borrows_the_output_and_gives_it_back() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    // Audition an edited copy, to see that the edit is what is played.
    let waveform = PatchField::Op {
        op: 1,
        field: OpField::Waveform,
    };
    harness
        .state_mut()
        .dialogs
        .instruments
        .as_mut()
        .unwrap()
        .set_field(waveform, 3);

    harness.get_by_label("Audition").click();
    harness.run_steps(3); // playback requests repaints; `run` would spin.
    {
        let audio = handles.audio.borrow();
        assert_eq!(audio.load_count, 1);
        assert_eq!(audio.play_calls, 1);
        assert!(audio.playing);
        let Some(vgms_synth::AudioSource::Vgm(file)) = &audio.loaded else {
            panic!("the audition is a VGM, got {:?}", audio.loaded)
        };
        assert_eq!(file.name, "audition.vgm");
        let set = vgms_core::opl_patch::extract_vgm(
            file,
            vgms_core::opl_patch::ExtractOptions::default(),
        )
        .unwrap();
        assert_eq!(set.patches[0].patch.get(waveform), 3);
        // The song's mixer state does not leak into the audition, nor its loop.
        assert_eq!(audio.loops.last(), Some(&None));
    }
    assert!(harness.state().auditioning);
    assert_eq!(harness.state().audio_revision, None);

    // The note ends.
    {
        let mut audio = handles.audio.borrow_mut();
        audio.finished = true;
    }
    harness.run_steps(2);
    assert!(!harness.state().auditioning);
    assert!(!handles.audio.borrow().playing, "the output was paused");

    // Close the dialog and play: the song is loaded afresh.
    harness.state_mut().dialogs.instruments = None;
    handles.audio.borrow_mut().finished = false;
    harness.run();
    harness.get_by_label("Play").click();
    harness.run_steps(3);
    let audio = handles.audio.borrow();
    assert_eq!(audio.load_count, 2, "the song reloads over the audition");
    let Some(vgms_synth::AudioSource::Vgm(file)) = &audio.loaded else {
        panic!("the song is a VGM")
    };
    assert_eq!(file.name, "instruments.vgm");
}

#[test]
fn closing_the_dialog_stops_an_audition() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    harness.get_by_label("Audition").click();
    harness.run_steps(3);
    assert!(harness.state().auditioning);

    harness.state_mut().dialogs.instruments = None;
    harness.run_steps(2);
    assert!(!harness.state().auditioning);
    assert!(!handles.audio.borrow().playing);
}

/// Export hands the serialised instrument to the Save As dialog, and its
/// outcome reaches the status bar -- not the song's own save path.
#[test]
fn exporting_an_instrument_asks_where_and_reports_it() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);

    harness.get_by_label("Export...").click();
    harness.run();
    // The outcome is scripted only once the save has been asked for: the fake
    // hands a queued outcome to the very next poll, request or no request.
    handles
        .files
        .borrow_mut()
        .save_outcomes
        .push_back(SaveOutcome::Saved {
            name: "Ins 001.opli".to_owned(),
            path: Some(PathBuf::from("C:/patches/Ins 001.opli")),
        });
    harness.run();
    {
        let files = handles.files.borrow();
        let [
            SaveRequest::Dialog {
                suggested_name,
                bytes,
            },
        ] = &files.save_requests[..]
        else {
            panic!("expected one Save As, got {:?}", files.save_requests)
        };
        assert_eq!(suggested_name, "Ins 001.opli");
        let instrument = vgms_core::opl_patch::wopl::read_opli(bytes).unwrap();
        assert_eq!(instrument.patch().unwrap().kind, PatchKind::TwoOp);
    }
    assert_eq!(harness.state().status, "Exported C:/patches/Ins 001.opli.");
    assert!(
        harness.state().dialogs.instruments.is_some(),
        "exporting one instrument leaves the dialog up for the next"
    );
    assert!(
        !harness.state().editor.is_dirty(),
        "an export is not an edit to the song"
    );

    assert_eq!(
        harness.state().editor.path,
        Some(PathBuf::from("C:/songs/instruments.vgm")),
        "and must not become where the song saves to"
    );

    // The whole bank, and a dismissed picker this time.
    harness.get_by_label("Export All...").click();
    harness.run();
    handles
        .files
        .borrow_mut()
        .save_outcomes
        .push_back(SaveOutcome::Cancelled);
    harness.run();
    let files = handles.files.borrow();
    let SaveRequest::Dialog { suggested_name, .. } = &files.save_requests[1] else {
        panic!("expected a second Save As")
    };
    assert_eq!(suggested_name, "instruments.wopl");
    assert_eq!(harness.state().status, "Export cancelled.");
}

/// Edits the selected instrument's carrier attack through the open dialog.
fn edit_attack(harness: &mut Harness<'static, VgmStudioApp>, value: u8) -> PatchField {
    let attack = PatchField::Op {
        op: 1,
        field: OpField::Attack,
    };
    harness
        .state_mut()
        .dialogs
        .instruments
        .as_mut()
        .unwrap()
        .set_field(attack, value);
    harness.run_steps(3);
    attack
}

#[test]
fn applying_an_edit_rewrites_the_song_and_can_be_undone() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    let original = harness.state().editor.vgm().unwrap().clone();
    open_instruments(&mut harness);
    assert!(
        harness
            .state()
            .dialogs
            .instruments
            .as_ref()
            .unwrap()
            .edits()
            .is_empty(),
        "nothing to apply yet"
    );
    let attack = edit_attack(&mut harness, 6);

    harness.get_by_label("Apply to Song").click();
    harness.run_steps(12);
    let app = harness.state();
    assert_eq!(app.editor.undo_description(), Some("Edit Instruments"));
    assert!(app.editor.is_dirty());
    assert_eq!(
        app.status,
        "Edited 1 instrument across 2 note(s): 2 write(s) changed."
    );
    assert!(app.alerts.is_empty(), "nothing clamped, nothing to warn of");
    // The dialog is back up on the rewritten song: the edit is now what the
    // song plays, so there is nothing left to apply.
    let dialog = app.dialogs.instruments.as_ref().unwrap();
    assert_eq!(dialog.patch(0).unwrap().get(attack), 6);
    assert!(dialog.edits().is_empty());
    // The audio holds the old stream; the next Play must reload.
    assert_eq!(app.audio_revision, None);
    assert_eq!(handles.audio.borrow().load_count, 0);

    harness.state_mut().dialogs.instruments = None;
    act(&mut harness, Action::Edit(EditAction::Undo));
    harness.run();
    assert_eq!(harness.state().editor.vgm().unwrap(), &original);
}

/// The names typed into the dialog are for the export; an apply must not throw
/// them away with the dialog it rebuilds.
#[test]
fn an_apply_keeps_the_dialogs_names_and_selection() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    {
        let dialog = harness.state_mut().dialogs.instruments.as_mut().unwrap();
        dialog.select(2);
        dialog.set_field(
            PatchField::Op {
                op: 0,
                field: OpField::Decay,
            },
            3,
        );
    }
    harness.run_steps(3);
    harness.get_by_label("Export...").click();
    harness.run_steps(3);
    harness.get_by_label("Apply to Song").click();
    harness.run_steps(12);

    // Still on the snare, which exports under the same name as before.
    harness.get_by_label("Export...").click();
    harness.run_steps(3);
    let files = _handles.files.borrow();
    let names: Vec<&str> = files
        .save_requests
        .iter()
        .map(|request| match request {
            SaveRequest::Dialog { suggested_name, .. } => suggested_name.as_str(),
            SaveRequest::InPlace { .. } => "",
        })
        .collect();
    assert_eq!(names, ["Ins 003.opli", "Ins 003.opli"]);
}

#[test]
fn applying_to_a_dro_turns_it_into_a_vgm() {
    let (mut harness, _handles) = harness_with_song(&tone_song());
    open_instruments(&mut harness);
    assert!(
        harness
            .query_by_label_contains("turns this song into a VGM")
            .is_some(),
        "the dialog says what applying will do to a DRO"
    );
    let attack = edit_attack(&mut harness, 6);
    harness.get_by_label("Apply to Song").click();
    harness.run_steps(12);

    let app = harness.state();
    assert!(app.editor.dro_song().is_none());
    assert!(app.editor.vgm().is_some());
    assert!(app.editor.is_dirty());
    assert_eq!(app.editor.path, None, "there is no file for the VGM yet");
    let dialog = app.dialogs.instruments.as_ref().unwrap();
    assert_eq!(dialog.patch(0).unwrap().get(attack), 6);
    // It is a VGM now, and says nothing more about converting.
    assert!(
        harness
            .query_by_label_contains("turns this song into a VGM")
            .is_none()
    );
}

#[test]
fn applying_stops_an_audition_first() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    edit_attack(&mut harness, 6);
    harness.get_by_label("Audition").click();
    harness.run_steps(3);
    assert!(harness.state().auditioning);

    harness.get_by_label("Apply to Song").click();
    harness.run_steps(12);
    assert!(!harness.state().auditioning);
    assert!(!handles.audio.borrow().playing);
    assert_eq!(
        harness.state().editor.undo_description(),
        Some("Edit Instruments")
    );
}

#[test]
fn replacing_from_a_file_loads_it_into_the_selected_slot() {
    use vgms_core::opl_patch::wopl::{WoplInstrument, write_opli};

    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    let lead = *harness
        .state()
        .dialogs
        .instruments
        .as_ref()
        .unwrap()
        .patch(0)
        .unwrap();
    let mut brighter = lead;
    brighter.set(PatchField::Feedback, 7);

    harness.get_by_label("Replace...").click();
    harness.run_steps(3);
    assert_eq!(handles.files.borrow().pick_instrument_calls, 1);
    assert_eq!(
        handles.files.borrow().pick_open_calls,
        0,
        "an instrument is never picked as a song"
    );

    handles
        .files
        .borrow_mut()
        .picked_instruments
        .push_back(Ok(PickedFile {
            name: "Bright.opli".to_owned(),
            path: None,
            bytes: write_opli(&WoplInstrument::from_patch("Bright", &brighter)),
        }));
    harness.run_steps(3);
    let app = harness.state();
    let dialog = app.dialogs.instruments.as_ref().unwrap();
    assert_eq!(dialog.patch(0), Some(&brighter));
    assert_eq!(dialog.edits().len(), 1);
    assert_eq!(
        app.status,
        "Loaded Bright.opli over the selected instrument."
    );
    assert_eq!(
        app.editor.document_name(),
        Some("instruments.vgm"),
        "and the song is still the song"
    );

    // A file that is not an instrument, or is the wrong kind of voice, is
    // refused with its reason and changes nothing.
    let pad = *dialog.patch(1).unwrap();
    for bytes in [
        b"not an instrument".to_vec(),
        write_opli(&WoplInstrument::from_patch("Pad", &pad)),
    ] {
        handles
            .files
            .borrow_mut()
            .picked_instruments
            .push_back(Ok(PickedFile {
                name: "Other.opli".to_owned(),
                path: None,
                bytes,
            }));
        harness.run_steps(3);
        let app = harness.state_mut();
        let alert = app.alerts.pop_front().expect("a refusal is explained");
        assert!(alert.message.contains("Other.opli"), "{}", alert.message);
        assert_eq!(
            app.dialogs.instruments.as_ref().unwrap().patch(0),
            Some(&brighter)
        );
    }
}

/// Shows the selected instrument's Macro page.
fn open_macro_page(harness: &mut Harness<'static, VgmStudioApp>) {
    harness.get_by_label("Macro").click();
    // The page is a different height's worth of widgets; let it settle as the
    // dialog did on opening.
    harness.run_steps(12);
}

#[test]
fn the_macro_page_shows_the_macro_the_lfo_and_the_loose_notes() {
    let (mut harness, _handles) = harness_with_vgm(&crate::test_song::macro_vgm());
    open_instruments(&mut harness);
    // It opens on the operators: the macro is a tab away.
    assert!(harness.query_by_label_contains("Macro on").is_none());
    assert!(harness.query_by_label("Algorithm").is_some());

    open_macro_page(&mut harness);
    for text in [
        "Macro on 9 of 10 notes",
        "Software vibrato on 9 notes",
        "1 note has changes of its own",
    ] {
        assert!(
            harness.query_by_label_contains(text).is_some(),
            "{text:?} should be shown"
        );
    }
    assert!(
        harness.query_by_label("Algorithm").is_none(),
        "the pages take turns"
    );
}

#[test]
fn an_instrument_that_holds_still_has_no_macro_page_to_open() {
    let (mut harness, _handles) = harness_with_song(&tone_song());
    open_instruments(&mut harness);
    // The tab keeps its place, greyed; a click on it goes nowhere.
    harness.get_by_label("Macro").click();
    harness.run_steps(12);
    assert!(harness.query_by_label("Algorithm").is_some());
    assert!(harness.query_by_label_contains("Macro on").is_none());
}

/// The carrier's attack knob, by the name the accessibility tree gives it.
const CARRIER_ATTACK: &str = "Attack (operator 2)";

#[test]
fn turning_a_knob_edits_the_working_copy_and_a_right_click_puts_it_back() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    let attack = PatchField::Op {
        op: 1,
        field: OpField::Attack,
    };
    let dialog = |harness: &Harness<'static, VgmStudioApp>| {
        let dialog = harness.state().dialogs.instruments.as_ref().unwrap();
        (dialog.patch(0).unwrap().get(attack), dialog.edits().len())
    };
    let (was, edits) = dialog(&harness);
    assert_eq!(edits, 0);

    // Down lowers it; far enough down is the bottom of its range.
    let center = harness.get_by_label(CARRIER_ATTACK).rect().center();
    drag_knob(&mut harness, center, -400.0);
    assert_eq!(dialog(&harness), (0, 1));
    assert!(was > 0, "the fixture's carrier has an attack to lose");

    // A short pull up is a few steps, not the top.
    let center = harness.get_by_label(CARRIER_ATTACK).rect().center();
    drag_knob(&mut harness, center, 30.0);
    let (raised, _) = dialog(&harness);
    assert!(raised > 0 && raised < 15, "{raised}");

    harness.get_by_label(CARRIER_ATTACK).click_secondary();
    harness.run_steps(3);
    assert_eq!(
        dialog(&harness),
        (was, 0),
        "back to what the song plays, with nothing left to apply"
    );
}

#[test]
fn clicking_the_algorithm_rewires_the_voice() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    let connection = |harness: &Harness<'static, VgmStudioApp>| {
        let dialog = harness.state().dialogs.instruments.as_ref().unwrap();
        dialog.patch(0).unwrap().connection(0)
    };
    let was = connection(&harness);
    harness.get_by_label("Algorithm").click();
    harness.run_steps(3);
    assert_eq!(connection(&harness), was ^ 1);
    // Two operators have two algorithms: the next click is the first again.
    harness.get_by_label("Algorithm").click();
    harness.run_steps(3);
    assert_eq!(connection(&harness), was);
}

#[test]
fn clicking_a_waveform_steps_to_the_next() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    let waveform = PatchField::Op {
        op: 0,
        field: OpField::Waveform,
    };
    let value = |harness: &Harness<'static, VgmStudioApp>| {
        let dialog = harness.state().dialogs.instruments.as_ref().unwrap();
        dialog.patch(0).unwrap().get(waveform)
    };
    let was = value(&harness);
    harness.get_by_label("Waveform (operator 1)").click();
    harness.run_steps(3);
    // The fixture is a YMF262, which has all eight.
    assert_eq!(value(&harness), (was + 1) % 8);
    harness
        .get_by_label("Waveform (operator 1)")
        .click_secondary();
    harness.run_steps(3);
    assert_eq!(value(&harness), was);
}

/// A macro step's knob is the dialog's own edit path, not only the test hook.
#[test]
fn turning_a_macro_steps_knob_edits_the_step() {
    let (mut harness, _handles) = harness_with_vgm(&crate::test_song::macro_vgm());
    open_instruments(&mut harness);
    open_macro_page(&mut harness);
    let steps = |harness: &Harness<'static, VgmStudioApp>| {
        let dialog = harness.state().dialogs.instruments.as_ref().unwrap();
        dialog.macro_steps().to_vec()
    };
    assert_eq!(steps(&harness), [3, 6, 2]);

    // The first step is a level, which moves either way from the note's own.
    let center = harness
        .get_by_label("Tick 1 Level (operator 2)")
        .rect()
        .center();
    drag_knob(&mut harness, center, -400.0);
    assert_eq!(steps(&harness), [-63, 6, 2]);
    harness
        .get_by_label("Tick 1 Level (operator 2)")
        .click_secondary();
    harness.run_steps(3);
    assert_eq!(steps(&harness), [3, 6, 2]);
}

/// The page is how the dialog is set up, like the export format: an apply
/// rebuilds the dialog and must not turn it back to the first tab.
#[test]
fn an_apply_keeps_the_page_showing() {
    let (mut harness, _handles) = harness_with_vgm(&crate::test_song::macro_vgm());
    open_instruments(&mut harness);
    open_macro_page(&mut harness);
    harness
        .state_mut()
        .dialogs
        .instruments
        .as_mut()
        .unwrap()
        .set_macro_step(1, 9);
    harness.run_steps(3);
    harness.get_by_label("Apply to Song").click();
    harness.run_steps(12);
    assert!(
        harness
            .query_by_label_contains("Macro on 9 of 10 notes")
            .is_some(),
        "still on the Macro page"
    );
}

#[test]
fn applying_a_macro_edit_rewrites_the_step_on_every_note_that_makes_it() {
    let (mut harness, _handles) = harness_with_vgm(&crate::test_song::macro_vgm());
    let original = harness.state().editor.vgm().unwrap().clone();
    open_instruments(&mut harness);
    harness
        .state_mut()
        .dialogs
        .instruments
        .as_mut()
        .unwrap()
        .set_macro_step(1, 9);
    harness.run_steps(3);

    harness.get_by_label("Apply to Song").click();
    harness.run_steps(12);
    let app = harness.state();
    assert_eq!(
        app.status,
        "Edited 1 instrument across 9 note(s): 9 write(s) changed."
    );
    assert_eq!(app.editor.undo_description(), Some("Edit Instruments"));
    // Reopened on the rewritten song: the macro now *is* the edit.
    let dialog = app.dialogs.instruments.as_ref().unwrap();
    assert_eq!(dialog.macro_steps(), [3, 9, 2]);
    assert!(dialog.macro_edits().is_empty());

    harness.state_mut().dialogs.instruments = None;
    act(&mut harness, Action::Edit(EditAction::Undo));
    harness.run();
    assert_eq!(harness.state().editor.vgm().unwrap(), &original);
}

/// The list marks an instrument with unapplied changes, and a change to its
/// macro is one: Reset and Apply already count it.
#[test]
fn a_macro_edit_marks_its_instrument_in_the_list() {
    let (mut harness, _handles) = harness_with_vgm(&crate::test_song::macro_vgm());
    open_instruments(&mut harness);
    assert!(harness.query_by_label("Ins 001 *").is_none());
    harness
        .state_mut()
        .dialogs
        .instruments
        .as_mut()
        .unwrap()
        .set_macro_step(0, -4);
    harness.run_steps(3);
    assert!(harness.query_by_label("Ins 001 *").is_some());
}

#[test]
fn reset_puts_a_macro_back_too() {
    let (mut harness, _handles) = harness_with_vgm(&crate::test_song::macro_vgm());
    open_instruments(&mut harness);
    harness
        .state_mut()
        .dialogs
        .instruments
        .as_mut()
        .unwrap()
        .set_macro_step(0, -4);
    harness.run_steps(3);
    // The mixer behind the dialog has a Reset of its own; the dialog is drawn
    // after it, so its button is the last so named.
    harness
        .get_all_by_label("Reset")
        .last()
        .expect("the dialog's Reset")
        .click();
    harness.run_steps(3);
    let dialog = harness.state().dialogs.instruments.as_ref().unwrap();
    assert_eq!(dialog.macro_steps(), [3, 6, 2]);
    assert!(dialog.macro_edits().is_empty());
}

/// The instruments fixture in a window tall enough to show the whole dialog
/// with its piano strip: in the usual test window the strip is under the fold
/// of the dialog's scrolled body, where the pointer cannot reach it.
fn tall_harness() -> (Harness<'static, VgmStudioApp>, Handles) {
    build_sized(
        Some(picked_vgm(&instruments_vgm())),
        false,
        false,
        egui::vec2(1000.0, 900.0),
    )
}

/// Switches the dialog's typing keyboard on (or off).
fn toggle_keyboard(harness: &mut Harness<'static, VgmStudioApp>) {
    harness.get_by_label("Typing keyboard").click();
    // The piano strip comes and goes with it, and the footer moves.
    harness.run_steps(12);
}

/// The notes the dialog's keyboard is holding.
fn held_notes(harness: &Harness<'static, VgmStudioApp>) -> Vec<u8> {
    harness
        .state()
        .dialogs
        .instruments
        .as_ref()
        .unwrap()
        .held_notes()
}

/// The last write a keyboard made to a channel's key register, as
/// `(channel, value)`.
fn last_key_write(handles: &Handles) -> Option<(u16, u16)> {
    handles
        .audio
        .borrow()
        .live_writes
        .iter()
        .rev()
        .find(|write| write.target.port == 0 && (0xB0..0xB9).contains(&write.addr))
        .map(|write| (write.addr - 0xB0, write.data))
}

#[test]
fn the_typing_keyboard_keys_a_note_and_lets_it_go() {
    use vgms_core::opl_patch::live::note_pitch;

    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);

    // Off until asked for: a key is only a key.
    harness.key_press(Key::Q);
    harness.run_steps(3);
    assert_eq!(handles.audio.borrow().load_count, 0);
    assert!(harness.query_by_label("Piano").is_none());

    toggle_keyboard(&mut harness);
    assert!(harness.query_by_label("Piano").is_some());
    assert_eq!(
        handles.audio.borrow().load_count,
        0,
        "nothing is borrowed until a key goes down"
    );

    // Q is the C above middle C; the first key takes the output.
    harness.key_down(Key::Q);
    harness.run_steps(3);
    {
        let audio = handles.audio.borrow();
        assert_eq!(audio.load_count, 1);
        assert!(audio.playing);
        let Some(vgms_synth::AudioSource::Vgm(file)) = &audio.loaded else {
            panic!("the keyboard plays into a VGM, got {:?}", audio.loaded)
        };
        assert_eq!(file.name, "keyboard.vgm");
        assert!(
            audio
                .live_writes
                .iter()
                .all(|write| write.target.kind == vgms_core::ChipKind::Ymf262)
        );
        // Not the song's loop, but one of its own: the bed is played round and
        // round, so a session lasts as long as it is being played and not as
        // long as the bed happens to be.
        assert_eq!(
            audio.loops.last(),
            Some(&Some(vgms_synth::LoopConfig {
                start: 0,
                end: file.len(),
                count: LoopCount::Infinite,
                start_frames: 0,
            }))
        );
    }
    let pitch = note_pitch(72);
    let high = u16::from(pitch.block << 2) | (pitch.fnum >> 8);
    assert_eq!(last_key_write(&handles), Some((0, high | 0x20)));
    assert_eq!(held_notes(&harness), [72]);
    assert!(harness.state().auditioning);
    assert_eq!(harness.state().audio_revision, None);

    // Held, not repeated: more frames are not more notes.
    let writes = handles.audio.borrow().live_writes.len();
    harness.run_steps(5);
    assert_eq!(handles.audio.borrow().live_writes.len(), writes);

    harness.key_up(Key::Q);
    harness.run_steps(3);
    assert_eq!(last_key_write(&handles), Some((0, high)), "the key came up");
    assert!(held_notes(&harness).is_empty());

    // The session stays for the next key: no second load, and the note is
    // its pitch and its key, on a channel of its own.
    let before = handles.audio.borrow().live_writes.len();
    harness.key_down(Key::Z);
    harness.run_steps(3);
    assert_eq!(handles.audio.borrow().load_count, 1);
    assert_eq!(held_notes(&harness), [60]);
    let low = note_pitch(60);
    assert_eq!(
        last_key_write(&handles),
        Some((1, u16::from(low.block << 2) | (low.fnum >> 8) | 0x20))
    );
    assert!(handles.audio.borrow().live_writes.len() > before);
}

/// What the web e2e specs drive the keyboard through: the toggle switched by
/// the hook, and the held notes read off the snapshot.
#[test]
fn the_e2e_hook_switches_the_keyboard_on_and_reports_its_notes() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    // With no dialog up there is nothing to switch.
    harness.state_mut().e2e_set_typing_keyboard(true);
    open_instruments(&mut harness);
    harness.key_down(Key::Q);
    harness.run_steps(3);
    assert!(harness.state().e2e_snapshot().keyboard_notes.is_empty());
    harness.key_up(Key::Q);
    harness.run_steps(3);

    harness.state_mut().e2e_set_typing_keyboard(true);
    harness.run_steps(12);
    assert!(harness.query_by_label("Piano").is_some());
    harness.key_down(Key::Q);
    harness.key_down(Key::E);
    harness.run_steps(3);
    assert_eq!(harness.state().e2e_snapshot().keyboard_notes, [72, 76]);

    harness.state_mut().e2e_set_typing_keyboard(false);
    harness.run_steps(12);
    assert!(harness.state().e2e_snapshot().keyboard_notes.is_empty());
}

#[test]
fn the_keyboard_plays_chords_and_the_sharps() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);

    // C, E and G on the top row, then the C sharp over them.
    for key in [Key::Q, Key::E, Key::T] {
        harness.key_down(key);
    }
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [72, 76, 79]);
    harness.key_down(Key::Num2);
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [72, 73, 76, 79]);

    harness.key_up(Key::E);
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [72, 73, 79]);

    // The bottom row runs on into the top row's octave: comma is Q's note,
    // and it sounds until both are let go.
    harness.key_down(Key::Comma);
    harness.run_steps(3);
    harness.key_up(Key::Q);
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [72, 73, 79]);
    harness.key_up(Key::Comma);
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [73, 79]);
}

/// A name is typed with the same keys. While its field has the keyboard they
/// are letters, not notes.
#[test]
fn typing_a_name_does_not_play_it() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);

    harness
        .get_by_role(egui::accesskit::Role::MultilineTextInput)
        .focus();
    harness.run_steps(3);
    harness.key_down(Key::Q);
    harness.run_steps(3);
    harness.key_up(Key::Q);
    harness.run_steps(3);
    assert!(held_notes(&harness).is_empty());
    assert_eq!(handles.audio.borrow().load_count, 0);
}

#[test]
fn a_shortcut_is_not_a_note() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    harness.key_down_modifiers(Modifiers::COMMAND, Key::Z);
    harness.run_steps(3);
    // The modifier let go first, the key still down and repeating: still the
    // shortcut's key, not a new one.
    harness.key_down(Key::Z);
    harness.run_steps(3);
    harness.key_up(Key::Z);
    harness.run_steps(3);
    assert_eq!(handles.audio.borrow().load_count, 0);
    assert!(held_notes(&harness).is_empty());
}

/// The key in the semicolon's place, as the windowing layer reports it: under
/// the name of whatever it types just then, which Shift changes.
fn semicolon_key(typed: Key, pressed: bool) -> egui::Event {
    egui::Event::Key {
        key: typed,
        physical_key: Some(Key::Semicolon),
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

/// Shift going down under a held key changes what the key is *called* when it
/// comes up. It is still the same key, and its note must still be let go --
/// and must still play the next time.
#[test]
fn a_key_is_let_go_by_where_it_is_not_by_what_it_types() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);

    // `;` is the D sharp over the top row's octave. It goes down as `;`...
    harness.event(semicolon_key(Key::Semicolon, true));
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [75]);
    // ...and, Shift now held, comes up as `:`.
    harness.event(semicolon_key(Key::Colon, false));
    harness.run_steps(3);
    assert!(held_notes(&harness).is_empty(), "the note was let go");

    // The key is not left for dead: it plays again.
    harness.event(semicolon_key(Key::Semicolon, true));
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [75]);
    harness.event(semicolon_key(Key::Semicolon, false));
    harness.run_steps(3);
    assert!(held_notes(&harness).is_empty());
}

/// A key held long enough to repeat goes on being reported, and if Shift goes
/// down meanwhile its repeats arrive under the shifted name -- which egui
/// files as a second key held. Letting go of Shift and then of the key
/// releases the first name only. The second must not be left down: the next
/// Shift+`;` would be taken for one more repeat of it, and play nothing.
#[test]
fn a_held_key_renamed_by_its_own_repeats_leaves_no_name_behind() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);

    harness.event(semicolon_key(Key::Semicolon, true));
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [75]);
    // Shift goes down under it: the key repeats, as `:` now. Not a new note.
    harness.event(semicolon_key(Key::Colon, true));
    harness.event(semicolon_key(Key::Colon, true));
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [75]);
    // Shift is let go, then the key, which comes up as `;` again.
    harness.event(semicolon_key(Key::Semicolon, false));
    harness.run_steps(3);
    assert!(held_notes(&harness).is_empty());
    let down = harness.ctx.input(|input| input.keys_down.clone());
    assert!(
        !down.contains(&Key::Colon) && !down.contains(&Key::Semicolon),
        "{down:?}"
    );

    // So the key plays the next time, whichever name it goes down under.
    harness.event(semicolon_key(Key::Colon, true));
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [75]);
    harness.event(semicolon_key(Key::Colon, false));
    harness.run_steps(3);
    assert!(held_notes(&harness).is_empty());
}

#[test]
fn losing_the_window_lets_go_of_every_key() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    harness.key_down(Key::Q);
    harness.key_down(Key::E);
    harness.run_steps(3);
    assert_eq!(held_notes(&harness).len(), 2);

    // Alt-tab, or a file picker opening over the window: the releases go to
    // whatever took the keyboard.
    harness.event(egui::Event::WindowFocused(false));
    harness.run_steps(3);
    assert!(held_notes(&harness).is_empty());
    let (_, value) = last_key_write(&handles).expect("a key-off");
    assert_eq!(value & 0x20, 0);
}

/// Re-reading the instruments (the "modulator level is volume" box) rebuilds
/// the dialog. The new one holds no keys, so the chip must hold no notes: the
/// release of a key held across the rebuild has nothing left to match.
#[test]
fn rereading_the_instruments_lets_go_of_held_notes() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    harness.key_down(Key::Q);
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [72]);

    act(
        &mut harness,
        Action::Edit(EditAction::OpenInstruments {
            merge_modulator_level: true,
        }),
    );
    harness.run_steps(12);
    assert!(
        held_notes(&harness).is_empty(),
        "a new dialog holds nothing"
    );
    assert!(
        harness
            .state()
            .keyboard
            .as_ref()
            .is_none_or(|session| session.voices.held_notes().is_empty()),
        "and neither does the chip"
    );
    let (_, value) = last_key_write(&handles).expect("a key-off");
    assert_eq!(value & 0x20, 0);
}

/// With no output to be had, the first key says so. The keys pressed behind
/// that alert are not more attempts, and not more alerts.
#[test]
fn a_keyboard_with_no_output_says_so_once() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);

    handles.audio.borrow_mut().fail_next_load = true;
    harness.key_down(Key::Q);
    harness.run_steps(3);
    assert_eq!(harness.state().alerts.len(), 1);

    handles.audio.borrow_mut().fail_next_load = true;
    harness.key_down(Key::W);
    harness.key_down(Key::E);
    harness.run_steps(3);
    assert_eq!(harness.state().alerts.len(), 1);
    let audio = handles.audio.borrow();
    assert!(audio.fail_next_load, "no second attempt was made");
    assert_eq!(audio.load_count, 0);
}

#[test]
fn the_octave_knob_moves_the_keyboard() {
    let (mut harness, _handles) = tall_harness();
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    // Down to the bottom of its range: Z is then the lowest C there is.
    let center = harness.get_by_label("Octave").rect().center();
    drag_knob(&mut harness, center, -400.0);
    harness.key_down(Key::Z);
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [12]);
    harness.key_up(Key::Z);
    harness.run_steps(3);

    // A right-click is back to middle C.
    harness.get_by_label("Octave").click_secondary();
    harness.run_steps(3);
    harness.key_down(Key::Z);
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [60]);
}

#[test]
fn a_piano_key_sounds_while_the_pointer_holds_it() {
    let (mut harness, handles) = tall_harness();
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    let strip = harness.get_by_label("Piano").rect();

    // The strip's fifth key is E.
    let e = crate::widgets::piano::key_center(strip, 4);
    harness.drag_at(e);
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [64]);
    assert_eq!(handles.audio.borrow().load_count, 1);

    // Sliding to the next key lets go of the first.
    let f = crate::widgets::piano::key_center(strip, 5);
    harness.hover_at(f);
    harness.run_steps(3);
    assert_eq!(held_notes(&harness), [65]);

    harness.drop_at(f);
    harness.run_steps(3);
    assert!(held_notes(&harness).is_empty());
    let (_, value) = last_key_write(&handles).expect("a key-off");
    assert_eq!(value & 0x20, 0);
}

/// The keyboard plays the working copy, and a knob turned under a held note
/// is heard on that note -- as the one register that changed.
#[test]
fn a_knob_turned_under_a_held_note_is_sent_to_it() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    harness.key_down(Key::Q);
    harness.run_steps(3);
    let before = handles.audio.borrow().live_writes.len();

    harness
        .state_mut()
        .dialogs
        .instruments
        .as_mut()
        .unwrap()
        .set_field(PatchField::Feedback, 7);
    harness.run_steps(3);
    let audio = handles.audio.borrow();
    let sent = &audio.live_writes[before..];
    // Feedback 7 in bits 1-3, the lead's connection bit, both outputs on.
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].addr, 0xC0);
    assert_eq!(sent[0].data & 0x0E, 0x0E);
    assert_eq!(sent[0].data & 0x30, 0x30);
}

#[test]
fn switching_the_keyboard_off_lets_go_of_what_it_held() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    harness.key_down(Key::Q);
    harness.key_down(Key::E);
    harness.run_steps(3);
    assert_eq!(held_notes(&harness).len(), 2);

    toggle_keyboard(&mut harness);
    assert!(held_notes(&harness).is_empty());
    let audio = handles.audio.borrow();
    let offs: Vec<_> = audio.live_writes.iter().rev().take(2).collect();
    assert!(
        offs.iter()
            .all(|write| (0xB0..0xB9).contains(&write.addr) && write.data & 0x20 == 0),
        "{offs:?}"
    );
}

/// A burst the output does not take never reaches the chip, and the keyboard
/// must not go on as if it had: believing a patch loaded on a channel that
/// was never sent one, the next note there would be its pitch and key alone.
/// What is believed of the chip is true, or there is no session.
#[test]
fn a_note_the_output_does_not_take_ends_the_session() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    harness.key_down(Key::Q);
    harness.run_steps(3);
    harness.key_up(Key::Q);
    harness.run_steps(3);
    assert!(harness.state().keyboard.is_some());
    assert_eq!(handles.audio.borrow().load_count, 1);

    // The stream stops taking writes: stalled, or not running after all.
    handles.audio.borrow_mut().drop_live_writes = true;
    harness.key_down(Key::W);
    harness.run_steps(3);
    assert!(
        harness.state().keyboard.is_none(),
        "nothing of the note reached the chip, so nothing is believed of it"
    );
    assert!(!harness.state().auditioning);
    assert!(
        !handles.audio.borrow().playing,
        "and the output is given back"
    );
    harness.key_up(Key::W);
    harness.run_steps(3);

    // The next key starts over. The bed is loaded again, which resets the
    // chip, and the note is sent whole: set-up, patch, pitch and key.
    handles.audio.borrow_mut().drop_live_writes = false;
    let before = handles.audio.borrow().live_writes.len();
    harness.key_down(Key::E);
    harness.run_steps(3);
    let audio = handles.audio.borrow();
    assert_eq!(audio.load_count, 2);
    assert_eq!(audio.live_writes.len() - before, 3 + 11 + 2);
}

/// The same for a key coming up: a key-off that is dropped leaves the chip
/// holding a note nothing will ever let go. Ending the session silences it.
#[test]
fn a_release_the_output_does_not_take_does_not_leave_its_note_sounding() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    harness.key_down(Key::Q);
    harness.run_steps(3);
    assert!(handles.audio.borrow().playing);

    handles.audio.borrow_mut().drop_live_writes = true;
    harness.key_up(Key::Q);
    harness.run_steps(3);
    assert!(held_notes(&harness).is_empty());
    assert!(harness.state().keyboard.is_none());
    assert!(
        !handles.audio.borrow().playing,
        "the chip stops being played"
    );
}

/// How many test frames a stretch of seconds is: the harness steps a quarter
/// of a second at a time.
fn frames(seconds: f32) -> usize {
    (seconds * 4.0).ceil() as usize
}

/// A keyboard put down gives the output back: one key press must not keep the
/// stream playing, rendering silence, for as long as the dialog stays up.
#[test]
fn a_keyboard_left_alone_gives_the_output_back() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    harness.key_down(Key::Q);
    harness.run_steps(3);
    harness.key_up(Key::Q);
    harness.run_steps(3);
    assert!(harness.state().keyboard.is_some());

    // Long enough for a release to ring out, the session is still there...
    harness.run_steps(frames(3.0));
    assert!(harness.state().keyboard.is_some());
    assert!(handles.audio.borrow().playing);

    // ...and a good while after the last note, it is not.
    harness.run_steps(frames(12.0));
    assert!(harness.state().keyboard.is_none());
    assert!(!harness.state().auditioning);
    assert!(!handles.audio.borrow().playing, "the output was let go");

    // The next key simply starts another.
    harness.key_down(Key::W);
    harness.run_steps(3);
    assert!(harness.state().keyboard.is_some());
    assert_eq!(handles.audio.borrow().load_count, 2);
}

/// What ends a session is silence, not time: a note held for longer than the
/// session would wait on an idle keyboard is still held.
#[test]
fn a_held_note_keeps_the_session() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    harness.key_down(Key::Q);
    harness.run_steps(frames(30.0));
    assert!(harness.state().keyboard.is_some());
    assert!(handles.audio.borrow().playing);
    assert_eq!(held_notes(&harness), [72]);
    assert_eq!(handles.audio.borrow().load_count, 1);
}

#[test]
fn closing_the_dialog_ends_the_keyboards_session() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    harness.key_down(Key::Q);
    harness.run_steps(3);
    assert!(harness.state().auditioning);
    assert!(harness.state().keyboard.is_some());

    harness.state_mut().dialogs.instruments = None;
    harness.run_steps(2);
    assert!(!harness.state().auditioning);
    assert!(harness.state().keyboard.is_none());
    assert!(!handles.audio.borrow().playing);

    // And the song is the song again.
    harness.key_up(Key::Q);
    harness.run();
    harness.get_by_label("Play").click();
    harness.run_steps(3);
    let audio = handles.audio.borrow();
    let Some(vgms_synth::AudioSource::Vgm(file)) = &audio.loaded else {
        panic!("the song is a VGM")
    };
    assert_eq!(file.name, "instruments.vgm");
}

/// The Audition button plays its one note in the keyboard's place; the next
/// key takes the output back with a session of its own.
#[test]
fn an_audition_takes_the_output_from_the_keyboard_and_a_key_takes_it_back() {
    let (mut harness, handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    harness.key_press(Key::Q);
    harness.run_steps(3);
    assert!(harness.state().keyboard.is_some());

    harness.get_by_label("Audition").click();
    harness.run_steps(3);
    assert!(harness.state().keyboard.is_none());
    assert_eq!(handles.audio.borrow().load_count, 2);

    harness.key_down(Key::W);
    harness.run_steps(3);
    assert!(harness.state().keyboard.is_some());
    assert_eq!(handles.audio.borrow().load_count, 3);
    assert_eq!(held_notes(&harness), [74]);
}

/// The keyboard is how the dialog is set up: an apply rebuilds the dialog
/// and must leave it on, in its octave.
#[test]
fn an_apply_keeps_the_keyboard_on() {
    let (mut harness, _handles) = harness_with_vgm(&instruments_vgm());
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    edit_attack(&mut harness, 6);
    harness.get_by_label("Apply to Song").click();
    harness.run_steps(12);
    assert!(harness.query_by_label("Piano").is_some());
}

#[test]
fn snapshot_instruments_dialog_keyboard() {
    let (mut harness, _handles) = build_sized(
        Some(picked_vgm(&instruments_vgm())),
        false,
        true,
        egui::vec2(1000.0, 900.0),
    );
    open_instruments(&mut harness);
    toggle_keyboard(&mut harness);
    // A C major triad on the top row, to show the keys lit.
    for key in [Key::Q, Key::E, Key::T] {
        harness.key_down(key);
    }
    // Not `settled_snapshot`: the held notes are a session borrowing the
    // output, which asks for repaints for as long as it lasts, so there is no
    // settling to wait for.
    harness.remove_cursor();
    harness.run_steps(3);
    let _permit = crate::test_gpu::render_permit();
    harness.snapshot("instruments_dialog_keyboard");
}

#[test]
fn snapshot_instruments_dialog_macro() {
    let (mut harness, _handles) = build_sized(
        Some(picked_vgm(&crate::test_song::macro_vgm())),
        false,
        true,
        egui::vec2(1000.0, 1000.0),
    );
    open_instruments(&mut harness);
    settled_snapshot(&mut harness, "instruments_dialog_macro");
}

#[test]
fn snapshot_instruments_dialog_macro_page() {
    let (mut harness, _handles) = build_sized(
        Some(picked_vgm(&crate::test_song::macro_vgm())),
        false,
        true,
        egui::vec2(1000.0, 1000.0),
    );
    open_instruments(&mut harness);
    open_macro_page(&mut harness);
    settled_snapshot(&mut harness, "instruments_dialog_macro_page");
}

#[test]
fn snapshot_instruments_dialog() {
    let (mut harness, _handles) = build_sized(
        Some(picked_vgm(&instruments_vgm())),
        false,
        true,
        egui::vec2(1000.0, 900.0),
    );
    open_instruments(&mut harness);
    // The four-operator pad: the widest grid, and the two connection bits.
    harness
        .state_mut()
        .dialogs
        .instruments
        .as_mut()
        .unwrap()
        .select(1);
    // The wider grid resettles the dialog, as opening it did.
    harness.run_steps(12);
    settled_snapshot(&mut harness, "instruments_dialog");
}
