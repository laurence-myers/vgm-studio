use std::sync::Arc;

use vgms_core::opl_patch::live::{LiveVoices, RegWrite, keyboard_bed_vgm};
use vgms_core::opl_patch::rewrite::MacroEdit;
use vgms_core::opl_patch::{
    Audition, ExtractOptions, OplPatch, PatchId, PatchSet, Pitch, audition_vgm,
};
use vgms_core::vgm::stream::ChipTarget;
use vgms_core::{ChipKind, VgmFile};
use vgms_synth::LiveWrite;

use super::*;

/// How long a keyboard session outlasts its last note, in seconds: long enough
/// for a release to ring out and for a player to draw breath, short enough
/// that a keyboard put down does not go on rendering a silent chip, and
/// keeping the output from the song, for as long as the dialog stays up.
///
/// What ends is the playing. The session's end pauses and rewinds the stream,
/// as Stop does; the device, the worklet node or the serial port stays open
/// behind it, as after any Stop.
const KEYBOARD_LINGER_SECS: f64 = 10.0;

/// The Instruments dialog's keyboard, while it has the audio output.
#[derive(Debug)]
pub(super) struct KeyboardSession {
    /// The notes being held, and what the chip holds for them.
    pub(super) voices: LiveVoices,
    /// When the last held note was let go, by egui's clock; `None` while one
    /// is held, or until the frame after the session began.
    quiet_since: Option<f64>,
}

/// `writes` addressed to the one chip an audition or a keyboard bed plays:
/// the first YMF262.
fn live_writes(writes: &[RegWrite]) -> Vec<LiveWrite> {
    writes
        .iter()
        .map(|write| LiveWrite {
            target: ChipTarget {
                kind: ChipKind::Ymf262,
                instance: 0,
                port: write.port,
            },
            addr: u16::from(write.reg),
            data: u16::from(write.value),
        })
        .collect()
}

impl VgmStudioApp {
    // -- the Instruments dialog ----------------------------------------------

    /// Opens the Instruments dialog on what the loaded OPL song plays.
    ///
    /// Also how the dialog reopens itself: ticking its "modulator level is
    /// volume" box asks the extractor a different question, and the dialog is
    /// rebuilt on the answer.
    pub(super) fn on_open_instruments(&mut self, merge_modulator_level: bool) {
        if !self.require_document() {
            return;
        }
        let options = ExtractOptions {
            merge_modulator_level,
        };
        let name = self.editor.document_name().unwrap_or_default().to_owned();
        // A DRO cannot store an edit; applying one turns it into a VGM, and the
        // dialog says so up front.
        let converts = self.editor.has_dro();
        // A dialog already up is being rebuilt, not opened: it keeps its
        // export format and its page.
        let view = self
            .dialogs
            .instruments
            .as_ref()
            .map(InstrumentsDialog::view);
        // But not the keys it was holding: the new dialog knows of none, so a
        // key held across the rebuild would have no release to match, and its
        // note would sound until the dialog closed.
        self.keyboard_silence();
        match self.editor.instruments(options) {
            Some(set) => {
                let mut dialog = InstrumentsDialog::new(set, &name, converts);
                if let Some(view) = view {
                    dialog.set_view(view);
                }
                self.dialogs.instruments = Some(dialog);
            }
            // The menu hides the item for anything else, so this is a stale
            // shortcut on a VGM for other chips.
            None => self.status = crate::strings::APP_STATUS_INSTRUMENTS_OPL_ONLY.to_owned(),
        }
    }

    /// Applies the Instruments dialog's edits to the song, then reopens the
    /// dialog on the song as it now is.
    ///
    /// Reopened rather than left: the dialog's notes are positions in the
    /// stream that was just rewritten, and its "original" patches are no longer
    /// what the song plays. The names and the selection are carried across, so
    /// to the user it is the same dialog with the asterisks gone.
    pub(super) fn on_apply_instruments(
        &mut self,
        set: &PatchSet,
        edits: &[(PatchId, OplPatch)],
        macro_edits: &[MacroEdit],
        names: Vec<String>,
        selected: usize,
    ) {
        // An audition holds the output; the song is about to need it back.
        self.end_audition();
        // Read before anything closes the dialog: converting a DRO does.
        let view = self
            .dialogs
            .instruments
            .as_ref()
            .map(InstrumentsDialog::view);
        let outcome = match self.editor.apply_instrument_edits(set, edits, macro_edits) {
            Ok(outcome) => outcome,
            Err(message) => {
                self.alerts.push_back(Alert::error(message));
                return;
            }
        };
        let report = outcome.report;
        if report.rewritten == 0 && report.injected == 0 {
            self.status = crate::strings::APP_STATUS_INSTRUMENTS_UNCHANGED.to_owned();
            return;
        }
        // An instrument counts once whether its registers, its macro or both
        // were edited.
        let mut touched: Vec<PatchId> = edits
            .iter()
            .map(|&(id, _)| id)
            .chain(macro_edits.iter().map(|edit| edit.patch))
            .collect();
        touched.sort_unstable();
        touched.dedup();
        self.status = crate::strings::app_status_instruments_applied(
            touched.len(),
            report.notes,
            report.rewritten,
            report.injected,
        );
        if outcome.converted {
            // The document is a different one now: whatever else was open on
            // the DRO goes, as it does for Convert to VGM.
            self.close_song_dialogs();
            self.scroll_to = Some(table::ScrollTo::centered(0));
        }
        self.after_edit();
        // The rewrite remaps the stored loop itself, but added writes shift the
        // rows the loop is armed by.
        self.push_loop_config();
        if report.clamped > 0 || report.waveform_unavailable {
            self.alerts.push_back(Alert::new(
                crate::strings::APP_INSTRUMENTS_APPLIED_TITLE,
                crate::strings::app_instruments_applied_caveats(
                    report.clamped,
                    report.waveform_unavailable,
                ),
            ));
        }
        self.on_open_instruments(set.options.merge_modulator_level);
        if let Some(dialog) = self.dialogs.instruments.as_mut() {
            dialog.carry_over(names, selected);
            if let Some(view) = view {
                dialog.set_view(view);
            }
        }
    }

    /// Loads a picked `.opli` file into the Instruments dialog's selected slot.
    pub(super) fn replace_instrument_from(&mut self, file: &PickedFile) {
        let Some(dialog) = self.dialogs.instruments.as_mut() else {
            // The dialog closed while the picker was up; there is no slot left
            // to load into.
            return;
        };
        let loaded = vgms_core::opl_patch::wopl::read_opli(&file.bytes)
            .map_err(|error| error.to_string())
            .and_then(|instrument| dialog.replace_selected(&instrument));
        match loaded {
            Ok(masked) => {
                self.status = crate::strings::app_status_instrument_loaded(&file.name, masked);
            }
            Err(message) => self.alerts.push_back(Alert::new(
                crate::strings::APP_ERR_OPEN_FILE_TITLE,
                crate::strings::app_instrument_not_loaded(&file.name, &message),
            )),
        }
    }

    /// Plays `patch` once, on its own.
    ///
    /// The audition is a one-note VGM handed to the ordinary audio output, so it
    /// takes the song's place there. Nothing is restored by hand afterwards:
    /// clearing `audio_revision` is what makes the next Play reload the song,
    /// exactly as a pack preview leaves it.
    pub(super) fn audition_patch(&mut self, patch: &OplPatch, pitch: Pitch, depth: u8) {
        let audition = Audition {
            pitch,
            depth,
            ..Audition::default()
        };
        match audition_vgm("audition.vgm", patch, audition) {
            Ok(file) => {
                self.borrow_output(file, false);
            }
            Err(error) => self.alerts.push_back(Alert::error(error.to_string())),
        }
    }

    /// Plays `file` in the song's place, as an audition: the one note of the
    /// Audition button played once, or -- `endless` -- the silent bed the
    /// keyboard keys its notes into, played round and round until the session
    /// is ended. Returns whether it is playing; a failure is already on the
    /// alert queue.
    fn borrow_output(&mut self, file: VgmFile, endless: bool) -> bool {
        // `load` tears down the song's stream whether or not it succeeds, so
        // the revision goes first -- and with it any keyboard session, whose
        // notes were keyed into the stream this one replaces.
        self.audio_revision = None;
        self.auditioning = false;
        self.keyboard = None;
        self.audio.pause();
        // Every row, from the first: the loop does not reset the chip, so a
        // held note crosses the seam, and the bed's one write is the same
        // each time round.
        let looped = endless.then(|| LoopConfig {
            start: 0,
            end: file.len(),
            count: LoopCount::Infinite,
            start_frames: 0,
        });
        let source = vgms_synth::AudioSource::Vgm(Arc::new(file));
        if let Err(message) = self.audio.load(source, &self.config.audio) {
            self.alerts.push_back(Alert::error(message));
            return false;
        }
        // The mixer is set up for the song: its mutes, pans and trims are for
        // other channels, and its loop for another timeline.
        self.audio.set_muting(Muting::all());
        self.audio.set_chip_muting(ChipMuting::new());
        self.audio.set_chip_panning(ChipPanning::new());
        self.audio.set_chip_trims(ChipTrims::new());
        self.audio.set_loop(looped);
        if let Err(message) = self.audio.play() {
            self.audio.unload();
            self.alerts.push_back(Alert::error(message));
            return false;
        }
        self.auditioning = true;
        // Not the song's playback: its end must not snap the song's cursor.
        self.was_playing = false;
        true
    }

    /// Stops an audition and hands the output back to the song (which reloads on
    /// its next Play). Does nothing when none is running.
    pub(super) fn end_audition(&mut self) {
        if !self.auditioning {
            return;
        }
        self.audio.pause();
        self.audio.rewind();
        self.audio_revision = None;
        self.auditioning = false;
        self.keyboard = None;
    }

    // -- the Instruments dialog's keyboard -------------------------------------

    /// The keyboard's voices, with the bed they play into loaded and running.
    ///
    /// The first key of a session takes the audio output, as an audition does;
    /// every key after it only writes registers. `None` if the output could
    /// not be had -- already reported.
    fn keyboard_voices(&mut self) -> Option<&mut LiveVoices> {
        if self.keyboard.is_none() {
            let file = match keyboard_bed_vgm("keyboard.vgm") {
                Ok(file) => file,
                Err(error) => {
                    self.alerts.push_back(Alert::error(error.to_string()));
                    return None;
                }
            };
            if !self.borrow_output(file, true) {
                return None;
            }
            self.keyboard = Some(KeyboardSession {
                voices: LiveVoices::new(),
                quiet_since: None,
            });
        }
        self.keyboard.as_mut().map(|session| &mut session.voices)
    }

    /// Whether the keyboard has been put down: a session is running, holds no
    /// note, and has held none for [`KEYBOARD_LINGER_SECS`]. `now` is egui's
    /// clock.
    ///
    /// What ends a session is silence rather than time. It borrows the audio
    /// output and renders the chip for as long as it lasts, so one key press
    /// must not cost that for as long as the dialog stays open -- and a note
    /// being held must never be cut off for having been held a long time.
    pub(super) fn keyboard_put_down(&mut self, now: f64) -> bool {
        let Some(session) = self.keyboard.as_mut() else {
            return false;
        };
        if session.voices.is_holding() {
            session.quiet_since = None;
            return false;
        }
        now - *session.quiet_since.get_or_insert(now) >= KEYBOARD_LINGER_SECS
    }

    /// Keys `note` (a MIDI note number) with `patch` and holds it.
    pub(super) fn keyboard_note_on(&mut self, patch: &OplPatch, note: u8, depth: u8) {
        // An alert is in front of the dialog and has the user's attention; its
        // keys are not notes. This is also what keeps a keyboard with no output
        // to play through from stacking an alert for every key pressed behind
        // the first.
        if !self.alerts.is_empty() {
            return;
        }
        let Some(voices) = self.keyboard_voices() else {
            return;
        };
        let writes = voices.note_on(patch, note, depth);
        self.keyboard_send(&writes);
    }

    /// Lets go of `note`. Nothing, with no keyboard session to hold it.
    pub(super) fn keyboard_note_off(&mut self, note: u8) {
        if let Some(session) = self.keyboard.as_mut() {
            let writes = session.voices.note_off(note);
            self.keyboard_send(&writes);
        }
    }

    /// Brings the notes being held up to date with an edited `patch`.
    pub(super) fn keyboard_retouch(&mut self, patch: &OplPatch) {
        if let Some(session) = self.keyboard.as_mut() {
            let writes = session.voices.retouch(patch);
            self.keyboard_send(&writes);
        }
    }

    /// Lets go of every held note. The session stays: its releases ring out,
    /// and the next key is two writes rather than a reload.
    pub(super) fn keyboard_silence(&mut self) {
        if let Some(session) = self.keyboard.as_mut() {
            let writes = session.voices.release_all();
            self.keyboard_send(&writes);
        }
    }

    /// Makes the writes a keyboard session's [`LiveVoices`] has just worked
    /// out -- and accounted for as made.
    ///
    /// If the output does not take them (its stream is not running after all,
    /// or is too far behind to queue them) the chip has none of the burst,
    /// and the session's account of the chip is wrong from here: a channel
    /// believed loaded that was never sent its patch, a note believed let go
    /// that is still keyed. Nothing is patched up. The session ends, which
    /// silences the chip, and the next key begins another: the bed loaded
    /// again, the chip reset by it, and nothing believed of it yet.
    fn keyboard_send(&mut self, writes: &[RegWrite]) {
        if !writes.is_empty() && !self.audio.write_live(&live_writes(writes)) {
            self.end_audition();
        }
    }
}
