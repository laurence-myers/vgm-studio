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
