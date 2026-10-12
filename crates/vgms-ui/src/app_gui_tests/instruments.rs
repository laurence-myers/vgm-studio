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
