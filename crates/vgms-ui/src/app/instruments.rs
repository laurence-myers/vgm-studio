use std::sync::Arc;

use vgms_core::opl_patch::{Audition, ExtractOptions, OplPatch, Pitch, audition_vgm};

use super::*;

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
        match self.editor.instruments(options) {
            Some(set) => self.dialogs.instruments = Some(InstrumentsDialog::new(set, &name)),
            // The menu hides the item for anything else, so this is a stale
            // shortcut on a VGM for other chips.
            None => self.status = crate::strings::APP_STATUS_INSTRUMENTS_OPL_ONLY.to_owned(),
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
        let file = match audition_vgm("audition.vgm", patch, audition) {
            Ok(file) => file,
            Err(error) => {
                self.alerts.push_back(Alert::error(error.to_string()));
                return;
            }
        };
        // `load` tears down the song's stream whether or not it succeeds, so
        // the revision goes first.
        self.audio_revision = None;
        self.auditioning = false;
        self.audio.pause();
        let source = vgms_synth::AudioSource::Vgm(Arc::new(file));
        if let Err(message) = self.audio.load(source, &self.config.audio) {
            self.alerts.push_back(Alert::error(message));
            return;
        }
        // The mixer is set up for the song: its mutes, pans and trims are for
        // other channels, and its loop for another timeline.
        self.audio.set_muting(Muting::all());
        self.audio.set_chip_muting(ChipMuting::new());
        self.audio.set_chip_panning(ChipPanning::new());
        self.audio.set_chip_trims(ChipTrims::new());
        self.audio.set_loop(None);
        if let Err(message) = self.audio.play() {
            self.audio.unload();
            self.alerts.push_back(Alert::error(message));
            return;
        }
        self.auditioning = true;
        // Not the song's playback: its end must not snap the song's cursor.
        self.was_playing = false;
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
    }
}
