//! The Instruments dialog: the patches an OPL song plays, found by reading its
//! register writes. Modal.
//!
//! The table lists each instrument [`vgms_core::opl_patch`] extracted -- what
//! kind of voice it is, where it first sounds, which channels it visited and how
//! loudly it was played. Selecting one shows it on two pages, behind a tab
//! strip so the dialog stays one screen tall:
//!
//! - **Operators**: the voice as a synth's front panel has it. Each operator is
//!   a panel -- its envelope drawn over the four knobs that shape it, then its
//!   level, multiplier and key scaling, its waveform as a picture, and its four
//!   switches -- beside the algorithm diagram and the feedback knob.
//! - **Macro**: what the instrument does after its key-on, each step a knob.
//!
//! Either can be changed and auditioned: the audition is a one-note VGM played
//! through the ordinary audio path, so it sounds as the song would.
//!
//! Everything edited here is a working copy held by the dialog. The song is not
//! touched until an edit is applied to it.

use std::sync::Arc;

use egui_extras::{Column, TableBuilder};
use vgms_core::opl_patch::fui;
use vgms_core::opl_patch::macros::{self, MotionSet, PatchMotion};
use vgms_core::opl_patch::rewrite::MacroEdit;
use vgms_core::opl_patch::wopl::{self, WoplInstrument};
use vgms_core::opl_patch::{
    OpField, OplPatch, PatchEntry, PatchField, PatchId, PatchSet, WAVEFORM_NAMES,
};

use crate::action::{Action, EditAction, FileAction, PlaybackAction};
use crate::theme::tabs::{self, Tab};
use crate::theme::{Palette, bevel};
use crate::widgets::envelope::Envelope;
use crate::widgets::pan_knob::{self, VALUE_CELL, ValueKnob};
use crate::widgets::{algorithm, envelope, piano, wave_select};

/// How tall the instrument table may grow before it scrolls: its header and
/// four rows, with a sliver of the fifth to say there are more.
const TABLE_HEIGHT: f32 = 126.0;
/// The name field's width: a bank format's 32 characters and a little air.
const NAME_WIDTH: f32 = 280.0;
/// How tall an operator's envelope is drawn. Its width is the four knobs under
/// it, so each stage of the shape sits over the knob that sets it.
const ENVELOPE_HEIGHT: f32 = 56.0;
/// The gap between two operator panels.
const PANEL_GAP: f32 = 6.0;
/// One of an operator's four switches: a quarter of the knob row, less the gaps.
const SWITCH_SIZE: egui::Vec2 = egui::vec2(39.0, 22.0);
/// The gap between two switches, which with [`SWITCH_SIZE`] fills the knob row.
const SWITCH_GAP: f32 = 4.0;
/// The least height a page takes: the Operators page's, with one row of
/// panels. Held on every page, so changing tab does not move the buttons.
const PAGE_HEIGHT: f32 = 360.0;

/// Which page of the selected instrument is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InstrumentPage {
    /// The operators' knobs, and the voice's algorithm and feedback.
    #[default]
    Operators,
    /// What the instrument does after its key-on.
    Macro,
}

impl InstrumentPage {
    const ALL: [Self; 2] = [Self::Operators, Self::Macro];

    const fn label(self) -> &'static str {
        match self {
            Self::Operators => "Operators",
            Self::Macro => "Macro",
        }
    }
}

/// How the dialog is set up rather than what it holds: what outlives the
/// dialog being rebuilt on a rewritten or re-read song.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstrumentsView {
    /// What the Export button writes.
    pub export_format: ExportFormat,
    /// The page last chosen. An instrument with nothing on it shows Operators.
    pub page: InstrumentPage,
    /// Whether the typing keyboard plays the selected instrument.
    pub keyboard: bool,
    /// The octave of the keyboard's bottom letter row, `0..=`[`OCTAVE_MAX`]:
    /// 4 puts middle C on Z.
    pub octave: u8,
}

impl Default for InstrumentsView {
    fn default() -> Self {
        Self {
            export_format: ExportFormat::default(),
            page: InstrumentPage::default(),
            keyboard: false,
            octave: OCTAVE_DEFAULT,
        }
    }
}

/// The octave the keyboard starts in: middle C on Z, the C above it on Q.
const OCTAVE_DEFAULT: u8 = 4;
/// The highest octave the keyboard can be set to: its top key is then the
/// highest E a MIDI note number reaches.
const OCTAVE_MAX: u8 = 7;

/// The MIDI note of the keyboard's first key, the C of `octave`.
const fn keyboard_base(octave: u8) -> u8 {
    12 * (octave + 1)
}

/// What is holding a note down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldBy {
    /// A key of the typing keyboard.
    Key {
        /// Where the key is: what tells one key from another. Its physical
        /// position where the windowing layer gives one, else its name.
        place: egui::Key,
        /// What it typed when it went down, which is the name egui keeps it
        /// under and may not be the name it comes up with.
        typed: egui::Key,
    },
    /// The pointer, on the piano strip.
    Pointer,
}

impl HeldBy {
    /// Whether `other` is the same key, or the pointer again.
    fn is(self, other: Self) -> bool {
        match (self, other) {
            (Self::Key { place, .. }, Self::Key { place: other, .. }) => place == other,
            (Self::Pointer, Self::Pointer) => true,
            _ => false,
        }
    }
}

/// One thing the keyboard or the piano strip did this frame.
enum KeyboardEvent {
    /// A key was reported down -- struck or repeating, a note's or not --
    /// where it is and under what name. A key that is being held may be
    /// going by another name since.
    Named { place: egui::Key, typed: egui::Key },
    /// A key or the pointer went down on a note.
    Down(HeldBy, u8),
    /// A key came up: where it is, and what it types now -- `None` when the
    /// release was not seen and is only being inferred.
    KeyUp {
        place: egui::Key,
        typed: Option<egui::Key>,
    },
    /// The pointer left the key it was holding.
    PointerUp,
}

/// What Export writes for the selected instrument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportFormat {
    /// libADLMIDI's instrument file: ADLplug, discoDSP OPL, OPL3 Bank Editor.
    #[default]
    Opli,
    /// Furnace's instrument file, the one that carries a macro.
    Fui,
}

impl ExportFormat {
    const fn label(self) -> &'static str {
        match self {
            Self::Opli => "OPLI (.opli)",
            Self::Fui => "Furnace (.fui)",
        }
    }
}

#[derive(Debug)]
pub struct InstrumentsDialog {
    /// What was extracted, as the song stood when the dialog opened.
    set: Arc<PatchSet>,
    /// Each instrument's name, editable; starts as `Ins 001`.
    names: Vec<String>,
    /// Each instrument's working copy; starts as the extracted patch.
    patches: Vec<OplPatch>,
    /// What the instruments do after their key-on: macros, software LFOs.
    motion: MotionSet,
    /// Each instrument's macro step values as edited; starts as the macro's
    /// own, and is empty for an instrument with no macro.
    step_values: Vec<Vec<i16>>,
    selected: usize,
    /// The song's file name, which an exported bank is named after.
    song_name: String,
    /// Whether the song is a DRO, which applying an edit turns into a VGM.
    converts: bool,
    /// The export format, the page showing, and the keyboard's set-up.
    view: InstrumentsView,
    /// The notes being played, with what holds each down. Two keys can hold
    /// one note; it sounds until the last of them lets go.
    held: Vec<(HeldBy, u8)>,
    /// The other names a held key has gone down under since it was struck,
    /// as `(place, name)`: its repeats, once Shift has changed what it types.
    /// egui files each name as a key of its own, so each has to be let go of
    /// when the key is.
    renamed: Vec<(egui::Key, egui::Key)>,
    /// The patch the notes being held were last sent, to notice a knob being
    /// turned under them.
    sounding: Option<OplPatch>,
    /// Whether the name field had the keyboard this frame: typing a name must
    /// not play it.
    name_focused: bool,
    /// The piano key the pointer was held on this frame, in semitones from the
    /// strip's first.
    pointer_key: Option<u8>,
}

impl InstrumentsDialog {
    /// How the dialog is set up, for the dialog that replaces it.
    #[must_use]
    pub fn view(&self) -> InstrumentsView {
        self.view
    }

    /// Takes on a predecessor's set-up.
    pub fn set_view(&mut self, view: InstrumentsView) {
        self.view = view;
    }

    /// Sets what the Export button writes, as its drop-down does.
    #[cfg(test)]
    pub(crate) fn set_export_format(&mut self, format: ExportFormat) {
        self.view.export_format = format;
    }

    #[must_use]
    pub fn new(set: Arc<PatchSet>, song_name: &str, converts: bool) -> Self {
        let motion = macros::analyse(&set);
        Self {
            names: set.patches.iter().map(|entry| entry.name.clone()).collect(),
            patches: set.patches.iter().map(|entry| entry.patch).collect(),
            step_values: motion.patches.iter().map(macro_values).collect(),
            motion,
            selected: 0,
            song_name: song_name.to_owned(),
            converts,
            view: InstrumentsView::default(),
            held: Vec::new(),
            renamed: Vec::new(),
            sounding: None,
            name_focused: false,
            pointer_key: None,
            set,
        }
    }

    /// The MIDI notes being played, lowest first.
    #[cfg(any(test, feature = "e2e"))]
    pub(crate) fn held_notes(&self) -> Vec<u8> {
        let mut notes: Vec<u8> = self.held.iter().map(|&(_, note)| note).collect();
        notes.sort_unstable();
        notes.dedup();
        notes
    }

    /// Works out which notes went down and came up this frame -- from the
    /// typing keyboard and from the pointer on the piano strip -- and asks the
    /// app to play them.
    ///
    /// Called after the dialog is drawn, so it knows whether the name field
    /// has the keyboard and which piano key the pointer is on.
    fn play_keyboard(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if !self.view.keyboard || self.set.is_empty() {
            // Switched off under held keys: nothing is left to let them go.
            if !self.held.is_empty() {
                self.held.clear();
                self.renamed.clear();
                self.sounding = None;
                actions.push(Action::Playback(PlaybackAction::KeyboardSilence));
            }
            return;
        }
        let base = keyboard_base(self.view.octave);
        // What happened, in the order it happened, so that a key struck and
        // let go within one frame ends the frame let go and not held. (It is
        // not a note anyone hears: its two bursts reach the chip together,
        // or a buffer apart at most.)
        let mut happened: Vec<KeyboardEvent> = Vec::new();
        ctx.input(|input| {
            for event in &input.events {
                let egui::Event::Key {
                    key,
                    physical_key,
                    pressed: down,
                    repeat,
                    modifiers,
                } = event
                else {
                    continue;
                };
                // A key is the key in its place, whatever it types: the rows
                // are then the rows on any layout, and a key is still itself
                // when Shift changes what it is called.
                let place = physical_key.unwrap_or(*key);
                if !*down {
                    happened.push(KeyboardEvent::KeyUp {
                        place,
                        typed: Some(*key),
                    });
                    continue;
                }
                // Whatever else it is, it is a name the key is down under.
                happened.push(KeyboardEvent::Named { place, typed: *key });
                // Not the repeats of a held key, not a shortcut, and not while
                // a name is being typed.
                if *repeat
                    || self.name_focused
                    || modifiers.command
                    || modifiers.ctrl
                    || modifiers.alt
                {
                    continue;
                }
                if let Some(semitone) = piano::key_semitone(place) {
                    happened.push(KeyboardEvent::Down(
                        HeldBy::Key { place, typed: *key },
                        base + semitone,
                    ));
                }
            }
            // A key whose release never came -- the window lost the keyboard
            // under it -- would otherwise sound for ever.
            for &(by, _) in &self.held {
                if let HeldBy::Key { place, typed } = by
                    && (!input.focused || !input.keys_down.contains(&typed))
                {
                    happened.push(KeyboardEvent::KeyUp { place, typed: None });
                }
            }
        });
        // The pointer holds at most one key; sliding to another lets go of the
        // first.
        let pointing = self.pointer_key.map(|semitone| base + semitone);
        let pointed = self
            .held
            .iter()
            .find(|(by, _)| *by == HeldBy::Pointer)
            .map(|&(_, note)| note);
        if pointed != pointing {
            if pointed.is_some() {
                happened.push(KeyboardEvent::PointerUp);
            }
            if let Some(note) = pointing {
                happened.push(KeyboardEvent::Down(HeldBy::Pointer, note));
            }
        }

        let selected = self.selected.min(self.patches.len().saturating_sub(1));
        let patch = self.patches[selected];
        let depth = self.set.patches[selected].depth;
        // Names egui still has down for keys that have come up under another.
        let mut misnamed: Vec<egui::Key> = Vec::new();
        for event in happened {
            let lifted = match event {
                KeyboardEvent::Named { place, typed } => {
                    let held_as = self.held.iter().find_map(|&(held, _)| match held {
                        HeldBy::Key { place: p, typed } if p == place => Some(typed),
                        _ => None,
                    });
                    if held_as.is_some_and(|first| first != typed)
                        && !self.renamed.contains(&(place, typed))
                    {
                        self.renamed.push((place, typed));
                    }
                    continue;
                }
                KeyboardEvent::Down(by, note) => {
                    let already = self.held.iter().any(|&(held, _)| held.is(by));
                    if note <= vgms_core::opl_patch::live::NOTE_MAX && !already {
                        let sounding = self.held.iter().any(|&(_, other)| other == note);
                        self.held.push((by, note));
                        if !sounding {
                            actions.push(Action::Playback(PlaybackAction::KeyboardNoteOn {
                                patch: Box::new(patch),
                                note,
                                depth,
                            }));
                            self.sounding = Some(patch);
                        }
                    }
                    continue;
                }
                KeyboardEvent::KeyUp { place, typed } => {
                    let at = self.held.iter().position(
                        |&(held, _)| matches!(held, HeldBy::Key { place: p, .. } if p == place),
                    );
                    // egui files keys by name, and lets go of the one name a
                    // key comes up under. Any other it went down under --
                    // when it was struck, or repeating since -- egui would
                    // go on believing held, and every later press under that
                    // name a repeat.
                    if let Some(at) = at
                        && let HeldBy::Key { typed: first, .. } = self.held[at].0
                    {
                        let since = self.renamed.iter().filter(|&&(p, _)| p == place);
                        misnamed.extend(
                            core::iter::once(first)
                                .chain(since.map(|&(_, name)| name))
                                .filter(|&name| Some(name) != typed),
                        );
                        self.renamed.retain(|&(p, _)| p != place);
                    }
                    at
                }
                KeyboardEvent::PointerUp => self
                    .held
                    .iter()
                    .position(|&(held, _)| held == HeldBy::Pointer),
            };
            if let Some(at) = lifted {
                let (_, note) = self.held.remove(at);
                // Two keys can hold one note; it sounds until the last lets go.
                if !self.held.iter().any(|&(_, other)| other == note) {
                    actions.push(Action::Playback(PlaybackAction::KeyboardNoteOff { note }));
                }
            }
        }
        if !misnamed.is_empty() {
            ctx.input_mut(|input| {
                for key in &misnamed {
                    input.keys_down.remove(key);
                }
            });
        }
        if self.held.is_empty() {
            self.sounding = None;
        } else if self.sounding != Some(patch) {
            // A knob was turned under a held note: let it be heard on it.
            actions.push(Action::Playback(PlaybackAction::KeyboardRetouch {
                patch: Box::new(patch),
            }));
            self.sounding = Some(patch);
        }
    }

    /// The page showing for the selected instrument: the one chosen, unless
    /// that is the Macro page of an instrument that holds still.
    fn page(&self) -> InstrumentPage {
        let still = self
            .motion
            .patches
            .get(self.selected)
            .is_none_or(PatchMotion::is_still);
        if still {
            InstrumentPage::Operators
        } else {
            self.view.page
        }
    }

    /// The macro steps that differ from what the song does.
    #[must_use]
    pub fn macro_edits(&self) -> Vec<MacroEdit> {
        let mut edits = Vec::new();
        for (patch, (moves, values)) in self
            .motion
            .patches
            .iter()
            .zip(&self.step_values)
            .enumerate()
        {
            let original = macro_values(moves);
            for (step, (&value, &was)) in values.iter().zip(&original).enumerate() {
                if value != was {
                    edits.push(MacroEdit { patch, step, value });
                }
            }
        }
        edits
    }

    /// The selected instrument's macro step values, as edited.
    #[cfg(test)]
    pub(crate) fn macro_steps(&self) -> &[i16] {
        self.step_values
            .get(self.selected)
            .map_or(&[], Vec::as_slice)
    }

    /// Sets one step of the selected instrument's macro, as its widget does.
    #[cfg(test)]
    pub(crate) fn set_macro_step(&mut self, step: usize, value: i16) {
        if let Some(slot) = self
            .step_values
            .get_mut(self.selected)
            .and_then(|values| values.get_mut(step))
        {
            *slot = value;
        }
    }

    /// Takes on the names and the selection of the dialog this one replaces,
    /// after an apply rebuilt it on the rewritten song. Dropped if the song now
    /// has a different number of instruments -- an edit can make two the same
    /// -- since the names would no longer line up.
    pub fn carry_over(&mut self, names: Vec<String>, selected: usize) {
        if names.len() == self.names.len() {
            self.names = names;
            self.selected = selected.min(self.patches.len().saturating_sub(1));
        }
    }

    /// The instruments that differ from what was extracted, with what they
    /// should become.
    #[must_use]
    pub fn edits(&self) -> Vec<(PatchId, OplPatch)> {
        self.set
            .patches
            .iter()
            .zip(&self.patches)
            .enumerate()
            .filter(|(_, (entry, patch))| entry.patch != **patch)
            .map(|(id, (_, patch))| (id, *patch))
            .collect()
    }

    /// Loads `instrument` over the selected one's working copy, taking its name
    /// too if it has one.
    ///
    /// # Errors
    /// If the file's instrument is a different kind of voice from the selected
    /// one: a rewrite cannot turn a two-operator note into a four-operator one.
    pub fn replace_selected(&mut self, instrument: &WoplInstrument) -> Result<bool, String> {
        let Some(current) = self.patches.get(self.selected) else {
            return Err(crate::strings::INSTRUMENTS_NONE.to_owned());
        };
        let Some(mut patch) = instrument.patch() else {
            return Err(crate::strings::instruments_wrong_kind(
                "blank",
                current.kind.name(),
            ));
        };
        if patch.kind != current.kind {
            return Err(crate::strings::instruments_wrong_kind(
                patch.kind.name(),
                current.kind.name(),
            ));
        }
        // An OPLI is an OPL3 instrument; a YM3812 keeps only two bits of its
        // waveform, and so does a YMF262 that is not in OPL3 mode. Taken now
        // rather than left for the rewrite to mask when the edit is applied, so
        // that what the selector shows, what the audition plays and what the
        // song gets are one waveform and not three.
        let limit = self.waveform_max();
        let mut masked = false;
        for op in 0..patch.kind.operator_count() as u8 {
            let field = PatchField::Op {
                op,
                field: OpField::Waveform,
            };
            let asked = patch.get(field);
            if asked > limit {
                patch.set(field, asked & limit);
                masked = true;
            }
        }
        self.patches[self.selected] = patch;
        if !instrument.name.trim().is_empty() {
            self.names[self.selected] = instrument.name.clone();
        }
        Ok(masked)
    }

    /// The highest waveform the selected instrument can be given: what the
    /// chip, in the mode the song plays the instrument's notes in, has
    /// ([`PatchEntry::waveform_max`]). Also the mask the chip puts on one it is
    /// asked for.
    fn waveform_max(&self) -> u8 {
        self.set
            .patches
            .get(self.selected)
            .map_or(3, |entry| entry.waveform_max)
    }

    /// Asks the app to rewrite the song with every edit made here.
    fn on_apply(&self, actions: &mut Vec<Action>) {
        let edits = self.edits();
        let macro_edits = self.macro_edits();
        if edits.is_empty() && macro_edits.is_empty() {
            return;
        }
        actions.push(Action::Edit(EditAction::ApplyInstruments {
            set: Arc::clone(&self.set),
            edits,
            macro_edits,
            names: self.names.clone(),
            selected: self.selected,
        }));
    }

    /// How many instruments the dialog lists.
    #[must_use]
    pub fn patch_count(&self) -> usize {
        self.patches.len()
    }

    /// The working copy of instrument `index`.
    #[must_use]
    pub fn patch(&self, index: usize) -> Option<&OplPatch> {
        self.patches.get(index)
    }

    /// Whether instrument `index` has been changed from what was extracted: its
    /// registers, or a step of its macro.
    fn is_edited(&self, index: usize) -> bool {
        let registers = self
            .set
            .patches
            .get(index)
            .is_some_and(|entry| entry.patch != self.patches[index]);
        // Compared step by step rather than through `macro_values`: the table
        // asks this of every row on every frame.
        let steps = self
            .motion
            .patches
            .get(index)
            .and_then(|moves| moves.patch_macro.as_ref())
            .is_some_and(|found| {
                found
                    .steps
                    .iter()
                    .map(|step| step.value)
                    .ne(self.step_values[index].iter().copied())
            });
        registers || steps
    }

    /// Selects an instrument, as a click on its row does.
    #[cfg(test)]
    pub(crate) fn select(&mut self, index: usize) {
        self.selected = index.min(self.patches.len().saturating_sub(1));
    }

    /// Sets one field of the selected instrument, as its grid widget does.
    #[cfg(test)]
    pub(crate) fn set_field(&mut self, field: PatchField, value: u8) {
        if let Some(patch) = self.patches.get_mut(self.selected) {
            patch.set(field, value);
        }
    }

    /// Plays the selected instrument's working copy once, at the pitch its
    /// reference note was played at.
    fn on_audition(&self, actions: &mut Vec<Action>) {
        let (Some(patch), Some(entry)) = (
            self.patches.get(self.selected),
            self.set.patches.get(self.selected),
        ) else {
            return;
        };
        let pitch = self
            .set
            .notes
            .get(entry.reference)
            .map(|note| note.pitch)
            .unwrap_or_default();
        actions.push(Action::Playback(PlaybackAction::AuditionPatch {
            patch: Box::new(*patch),
            pitch,
            depth: entry.depth,
        }));
    }

    /// Saves the selected instrument's working copy, in the chosen format: an
    /// OPLI file, or a Furnace instrument with its macro as edited.
    fn on_export_selected(&self, actions: &mut Vec<Action>) {
        let (Some(patch), Some(name)) = (
            self.patches.get(self.selected),
            self.names.get(self.selected),
        ) else {
            return;
        };
        let stem = file_stem(name, "instrument");
        let (suggested_name, bytes) = match self.view.export_format {
            ExportFormat::Opli => (
                format!("{stem}.opli"),
                wopl::write_opli(&WoplInstrument::from_patch(name, patch)),
            ),
            ExportFormat::Fui => {
                // The macro as the dialog has it: the song's steps, the
                // dialog's values.
                let edited = self.motion.patches[self.selected]
                    .patch_macro
                    .as_ref()
                    .map(|found| {
                        let mut found = found.clone();
                        for (step, &value) in
                            found.steps.iter_mut().zip(&self.step_values[self.selected])
                        {
                            step.value = value;
                        }
                        found
                    });
                let motion = edited
                    .as_ref()
                    .map(|found| (found, self.motion.tick_samples));
                (format!("{stem}.fui"), fui::write_fui(name, patch, motion))
            }
        };
        actions.push(Action::File(FileAction::ExportInstruments {
            suggested_name,
            bytes,
        }));
    }

    /// Saves every instrument, as edited and named, as one WOPL bank.
    fn on_export_all(&self, actions: &mut Vec<Action>) {
        let bank = wopl::bank_from_set(&self.set, &self.names, &self.patches);
        // `song.vgm` exports as `song.wopl`.
        let stem = self
            .song_name
            .rsplit_once('.')
            .map_or(self.song_name.as_str(), |(stem, _)| stem);
        actions.push(Action::File(FileAction::ExportInstruments {
            suggested_name: format!("{}.wopl", file_stem(stem, "instruments")),
            bytes: wopl::write_wopl(&bank),
        }));
    }

    /// Draws the modal. Returns `false` once closed.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        palette: &Palette,
        actions: &mut Vec<Action>,
    ) -> bool {
        // The buttons sit in the pinned footer, not under the grid: the body
        // scrolls on a short window, and an Audition that has to be scrolled to
        // is one nobody finds. The body borrows `self` mutably, so the footer
        // works from values read here and reports its clicks through cells.
        let has_selection = !self.set.is_empty();
        // Both are read off the frame's widgets, and stand at "no" until one
        // says otherwise.
        self.name_focused = false;
        self.pointer_key = None;
        let edited = has_selection && self.is_edited(self.selected);
        let any_edited = !self.edits().is_empty() || !self.macro_edits().is_empty();
        let apply = std::cell::Cell::new(false);
        let replace = std::cell::Cell::new(false);
        let close = std::cell::Cell::new(false);
        let audition = std::cell::Cell::new(false);
        let reset = std::cell::Cell::new(false);
        let export_selected = std::cell::Cell::new(false);
        let export_all = std::cell::Cell::new(false);
        let open = super::dialog_modal_sized(
            ctx,
            "instruments-modal",
            "Instruments",
            palette,
            super::WIDE_MODAL_WIDTH,
            |ui| {
                if self.set.is_empty() {
                    ui.label(crate::strings::INSTRUMENTS_NONE);
                    return;
                }
                self.summary(ui, palette, actions);
                ui.add_space(6.0);
                self.table(ui, palette);
                ui.add_space(8.0);
                self.detail(ui, palette);
            },
            |ui| {
                super::dialog_footer(ui, |ui| {
                    if bevel::button(ui, palette, "Close").clicked() {
                        close.set(true);
                    }
                    ui.add_enabled_ui(any_edited, |ui| {
                        let button = bevel::button(ui, palette, "Apply to Song");
                        if button.clicked() {
                            apply.set(true);
                        }
                        button.on_hover_text(crate::strings::INSTRUMENTS_APPLY_HOVER);
                    });
                    ui.add_enabled_ui(edited, |ui| {
                        if bevel::button(ui, palette, "Reset")
                            .on_hover_text(crate::strings::INSTRUMENTS_RESET_HOVER)
                            .clicked()
                        {
                            reset.set(true);
                        }
                    });
                    ui.add_enabled_ui(has_selection, |ui| {
                        let button = bevel::button(ui, palette, "Audition");
                        if button.clicked() {
                            audition.set(true);
                        }
                        button.on_hover_text(crate::strings::INSTRUMENTS_AUDITION_HOVER);
                        let button = bevel::button(ui, palette, "Replace...");
                        if button.clicked() {
                            replace.set(true);
                        }
                        button.on_hover_text(crate::strings::INSTRUMENTS_REPLACE_HOVER);
                        let button = bevel::button(ui, palette, "Export All...");
                        if button.clicked() {
                            export_all.set(true);
                        }
                        button.on_hover_text(crate::strings::INSTRUMENTS_EXPORT_ALL_HOVER);
                        let button = bevel::button(ui, palette, "Export...");
                        if button.clicked() {
                            export_selected.set(true);
                        }
                        button.on_hover_text(crate::strings::INSTRUMENTS_EXPORT_HOVER);
                    });
                });
            },
        );
        if apply.get() {
            self.on_apply(actions);
        }
        if replace.get() {
            actions.push(Action::File(FileAction::PickInstrument));
        }
        if export_selected.get() {
            self.on_export_selected(actions);
        }
        if export_all.get() {
            self.on_export_all(actions);
        }
        if reset.get()
            && let Some(entry) = self.set.patches.get(self.selected)
        {
            self.patches[self.selected] = entry.patch;
            self.step_values[self.selected] = macro_values(&self.motion.patches[self.selected]);
        }
        if audition.get() {
            self.on_audition(actions);
        }
        self.play_keyboard(ctx, actions);
        open && !close.get()
    }

    /// The lines above the table: how much was found, and what the extractor
    /// wants said about the stream.
    fn summary(&self, ui: &mut egui::Ui, palette: &Palette, actions: &mut Vec<Action>) {
        ui.label(crate::strings::instruments_summary(
            self.set.patches.len(),
            self.set.notes.len(),
        ))
        .on_hover_text(crate::strings::INSTRUMENTS_INTRO);
        if self.converts {
            ui.colored_label(palette.muted, crate::strings::INSTRUMENTS_DRO_CONVERTS);
        }
        for warning in &self.set.warnings {
            ui.colored_label(palette.muted, warning.to_string());
        }
        // Offered only where it would change something: the song has patches
        // that differ in nothing but a modulator's level, or already has them
        // folded.
        let merged = self.set.options.merge_modulator_level;
        if merged || !self.set.families.is_empty() {
            let mut merge = merged;
            super::caption_checkbox(
                ui,
                crate::strings::INSTRUMENTS_MERGE_CAPTION,
                crate::strings::INSTRUMENTS_MERGE_HOVER,
                &mut merge,
                super::CaptionSide::Row,
            );
            if merge != merged {
                // A different question of the extractor: the dialog reopens on
                // its answer.
                actions.push(Action::Edit(EditAction::OpenInstruments {
                    merge_modulator_level: merge,
                }));
            }
            if !merged {
                let grouped: usize = self.set.families.iter().map(Vec::len).sum();
                ui.colored_label(
                    palette.muted,
                    crate::strings::instruments_families(self.set.families.len(), grouped),
                );
            }
        }
    }

    /// The scrollable instrument list: one row per patch, clickable to select.
    fn table(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        let row_height = ui.text_style_height(&egui::TextStyle::Monospace) + 6.0;
        let frame = egui::Frame::new()
            .fill(palette.data_bg)
            .inner_margin(egui::Margin::same(4));

        // Which rows have changes waiting to be applied -- to their registers
        // or to a step of their macro. Worked out here because the row closures
        // cannot ask `self`: they hold `selected` mutably.
        let edited: Vec<bool> = (0..self.patches.len())
            .map(|index| self.is_edited(index))
            .collect();
        // Disjoint borrows, so the row closures can read the set and the names
        // while taking `selected` mutably.
        let set = &self.set;
        let names = &self.names;
        let selected = &mut self.selected;
        frame.show(ui, |ui| {
            ui.style_mut().interaction.selectable_labels = false;
            let output = egui::ScrollArea::vertical()
                .max_height(TABLE_HEIGHT)
                .show(ui, |ui| {
                    TableBuilder::new(ui)
                        .striped(true)
                        .sense(egui::Sense::click())
                        .vscroll(false)
                        .column(Column::auto().at_least(28.0)) // #
                        .column(Column::auto().at_least(150.0)) // Name
                        .column(Column::auto().at_least(80.0)) // Kind
                        .column(Column::auto().at_least(64.0)) // First
                        .column(Column::auto().at_least(90.0)) // Channels
                        .column(Column::auto().at_least(56.0)) // Notes
                        .column(Column::auto().at_least(56.0)) // Level
                        .column(Column::remainder().at_least(24.0)) // flags
                        .header(row_height + 2.0, |mut header| {
                            for title in [
                                "#", "Name", "Kind", "First", "Channels", "Notes", "Level", "",
                            ] {
                                header.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(title)
                                            .monospace()
                                            .color(palette.data_text),
                                    );
                                });
                            }
                        })
                        .body(|mut body| {
                            for (index, entry) in set.patches.iter().enumerate() {
                                body.row(row_height, |mut row| {
                                    row.set_selected(*selected == index);
                                    cell(&mut row, palette.muted, &format!("{}", index + 1));
                                    // An asterisk marks a working copy that no
                                    // longer matches the song.
                                    let name = if edited[index] {
                                        format!("{} *", names[index])
                                    } else {
                                        names[index].clone()
                                    };
                                    cell(&mut row, palette.data_text, &name);
                                    cell(&mut row, palette.data_text, entry.patch.kind.name());
                                    cell(
                                        &mut row,
                                        palette.data_text,
                                        &super::fmt_time(set.first_seen_ms(index), 1000),
                                    );
                                    cell(
                                        &mut row,
                                        palette.data_text,
                                        &channel_list(entry.channels_seen),
                                    );
                                    cell(
                                        &mut row,
                                        palette.data_text,
                                        &entry.note_count.to_string(),
                                    );
                                    row.col(|ui| {
                                        ui.label(
                                            egui::RichText::new(level_range(entry.level_range))
                                                .monospace()
                                                .color(palette.data_text),
                                        )
                                        .on_hover_text(crate::strings::INSTRUMENTS_LEVEL_HOVER);
                                    });
                                    row.col(|ui| {
                                        let notes = entry_notes(entry);
                                        if !notes.is_empty() {
                                            ui.label(
                                                egui::RichText::new("!")
                                                    .monospace()
                                                    .color(palette.meter_high),
                                            )
                                            .on_hover_text(notes.join("\n"));
                                        }
                                    });
                                    if row.response().clicked() {
                                        *selected = index;
                                    }
                                });
                            }
                        });
                });
            crate::theme::frame_scroll_output(ui, palette, output.inner_rect, output.content_size);
        });
    }

    /// The selected instrument: its name, the tab strip, and the page showing.
    fn detail(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        let selected = self.selected.min(self.patches.len().saturating_sub(1));
        self.selected = selected;
        let kind = self.set.patches[selected].patch.kind;

        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Name")
                    .color(palette.data_label)
                    .strong(),
            );
            self.name_focused =
                super::text_field(ui, palette, &mut self.names[selected], NAME_WIDTH).has_focus();
            ui.colored_label(palette.muted, kind.name());
            // What the footer's Export writes. Beside the name because both
            // are about the file, not the sound.
            ui.add_space(16.0);
            ui.label("Export as")
                .on_hover_text(crate::strings::INSTRUMENTS_EXPORT_FORMAT_HOVER);
            crate::theme::style_dropdown(ui, palette);
            egui::ComboBox::from_id_salt("instrument-export-format")
                .selected_text(self.view.export_format.label())
                .show_ui(ui, |ui| {
                    for format in [ExportFormat::Opli, ExportFormat::Fui] {
                        ui.selectable_value(&mut self.view.export_format, format, format.label());
                    }
                });
        });
        ui.add_space(6.0);

        // The Macro tab keeps its place for an instrument that holds still, but
        // cannot be entered: there would be nothing on it.
        let still = self.motion.patches[selected].is_still();
        let page = self.page();
        let cells = InstrumentPage::ALL.map(|page| {
            Tab::new(page.label()).enabled(page == InstrumentPage::Operators || !still)
        });
        ui.horizontal(|ui| {
            if let Some(clicked) = tabs::strip(ui, palette, &cells, page as usize) {
                self.view.page = InstrumentPage::ALL[clicked];
            }
            // On the tab row rather than a page of its own: it is for playing
            // the instrument while its knobs are in reach, whichever page
            // they are on.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                bevel::toggle(
                    ui,
                    palette,
                    &mut self.view.keyboard,
                    crate::strings::INSTRUMENTS_KEYBOARD_CAPTION,
                )
                .on_hover_text(crate::strings::INSTRUMENTS_KEYBOARD_HOVER);
            });
        });
        ui.add_space(6.0);

        let waveform_max = self.waveform_max();
        ui.vertical(|ui| {
            ui.set_min_height(PAGE_HEIGHT);
            match page {
                InstrumentPage::Operators => {
                    self.operators_page(ui, palette, selected, waveform_max);
                }
                InstrumentPage::Macro => self.macro_page(ui, palette, selected, waveform_max),
            }
        });
        if self.view.keyboard {
            self.keyboard_row(ui, palette);
        }
    }

    /// The piano strip, lit where notes are held, and the octave it starts
    /// at. Shown while the typing keyboard is on.
    fn keyboard_row(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        let base = keyboard_base(self.view.octave);
        let lit: Vec<u8> = self
            .held
            .iter()
            .filter_map(|&(_, note)| note.checked_sub(base))
            .filter(|&semitone| semitone < piano::KEYS)
            .collect();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            // No hover text: the keys carry their own letters, and a tooltip
            // would sit over the ones being played.
            let (_, pointer) = piano::show(ui, palette, &lit, "Piano");
            self.pointer_key = pointer;
            ui.add_space(8.0);
            let mut octave = i16::from(self.view.octave);
            let knob = ValueKnob {
                caption: Some("Oct"),
                label: "Octave",
                range: 0..=i16::from(OCTAVE_MAX),
                default: i16::from(OCTAVE_DEFAULT),
                format: |value| value.to_string(),
                flagged: false,
            };
            if pan_knob::show_value(ui, palette, &mut octave, &knob)
                .on_hover_text(crate::strings::INSTRUMENTS_OCTAVE_HOVER)
                .changed()
            {
                self.view.octave = octave as u8;
            }
        });
    }

    /// The Operators page: the voice's algorithm and feedback, what is worth
    /// saying about the instrument, and a panel per operator.
    fn operators_page(
        &mut self,
        ui: &mut egui::Ui,
        palette: &Palette,
        selected: usize,
        waveform_max: u8,
    ) {
        let set = Arc::clone(&self.set);
        let entry = &set.patches[selected];
        let patch = &mut self.patches[selected];

        // Editing a field the song itself rewrites mid-note only half works,
        // and the place to say so is where the edit was made.
        let clashing: Vec<String> = entry
            .mutated_fields
            .iter()
            .filter(|&field| patch.get(field) != entry.patch.get(field))
            .map(|field| field.label(entry.patch.kind))
            .collect();
        let notes = entry_notes(entry);
        let has_voice = algorithm::count(patch.kind) > 0;
        if has_voice || !notes.is_empty() || !clashing.is_empty() {
            ui.horizontal_top(|ui| {
                if has_voice {
                    crate::theme::silkscreen_group(ui, palette.label, "Voice", |ui| {
                        voice_controls(ui, palette, patch, entry);
                    });
                    ui.add_space(PANEL_GAP);
                }
                // Beside the voice's controls rather than over them: the room
                // is there, and lines that come and go with the selection
                // would shift everything under them.
                ui.vertical(|ui| {
                    ui.add_space(8.0);
                    for note in notes {
                        ui.colored_label(palette.muted, note);
                    }
                    if !clashing.is_empty() {
                        // In the plain label ink: against the muted notes
                        // above it that is emphasis enough, and it reads on
                        // every case, which the selection accent does not.
                        ui.colored_label(
                            palette.label,
                            crate::strings::instruments_edit_mutated(&clashing.join(", ")),
                        );
                    }
                });
            });
            ui.add_space(PANEL_GAP);
        }

        // As many panels to a row as fit. A wrapping row would not do it: it
        // cannot wrap a panel it has not yet measured.
        let operators = patch.kind.operator_count();
        let panel_width = 4.0 * VALUE_CELL.x + 20.0;
        let per_row = (((ui.available_width() + PANEL_GAP) / (panel_width + PANEL_GAP)).floor()
            as usize)
            .clamp(1, operators);
        for row in (0..operators).collect::<Vec<_>>().chunks(per_row) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = PANEL_GAP;
                for &op in row {
                    operator_panel(ui, palette, patch, op, entry, waveform_max);
                }
            });
            ui.add_space(PANEL_GAP);
        }
    }

    /// The Macro page: the macro, each step's value a knob, then the software
    /// LFOs found on the instrument's notes and how many notes go their own
    /// way.
    fn macro_page(
        &mut self,
        ui: &mut egui::Ui,
        palette: &Palette,
        selected: usize,
        waveform_max: u8,
    ) {
        let moves = &self.motion.patches[selected];
        let entry = &self.set.patches[selected];
        if let Some(found) = &moves.patch_macro {
            ui.label(crate::strings::instruments_macro(
                found.carriers,
                entry.note_count,
                f64::from(self.motion.tick_samples) / 44.1,
            ))
            .on_hover_text(crate::strings::INSTRUMENTS_MOTION_HOVER);
            ui.add_space(4.0);
            let original = macro_values(moves);
            let values = &mut self.step_values[selected];
            // A long macro scrolls in the page rather than growing the dialog.
            let output = egui::ScrollArea::vertical()
                .id_salt("instrument-macro-steps")
                .max_height(PAGE_HEIGHT - 110.0)
                .show(ui, |ui| {
                    egui::Grid::new("instrument-macro-grid")
                        .num_columns(4)
                        .spacing([22.0, 4.0])
                        .show(ui, |ui| {
                            for title in ["Tick", "Time", "Field", "Value"] {
                                ui.label(
                                    egui::RichText::new(title)
                                        .color(palette.data_label)
                                        .strong(),
                                );
                            }
                            ui.end_row();
                            for (index, (step, value)) in
                                found.steps.iter().zip(values.iter_mut()).enumerate()
                            {
                                ui.label(step.tick.to_string());
                                ui.label(format!("{} ms", self.motion.ticks_to_ms(step.tick)));
                                let field = step.field.label(entry.patch.kind);
                                ui.label(&field);
                                // A level step is a distance from the note's own
                                // level, either way; anything else is a value in
                                // the field's range.
                                let max = i16::from(match step.field {
                                    PatchField::Op {
                                        field: OpField::Waveform,
                                        ..
                                    } => waveform_max,
                                    field => field.max(),
                                });
                                let label = format!("Tick {} {field}", step.tick);
                                let knob = ValueKnob {
                                    caption: None,
                                    label: &label,
                                    range: if step.is_relative() {
                                        -max..=max
                                    } else {
                                        0..=max
                                    },
                                    default: original[index],
                                    format: if step.is_relative() {
                                        |value| format!("{value:+}")
                                    } else {
                                        |value| value.to_string()
                                    },
                                    flagged: false,
                                };
                                pan_knob::show_value(ui, palette, value, &knob).on_hover_text(
                                    if step.is_relative() {
                                        crate::strings::INSTRUMENTS_MACRO_LEVEL_HOVER
                                    } else {
                                        crate::strings::INSTRUMENTS_MACRO_VALUE_HOVER
                                    },
                                );
                                ui.end_row();
                            }
                        });
                });
            crate::theme::frame_scroll_output(ui, palette, output.inner_rect, output.content_size);
            ui.add_space(6.0);
        }
        for lfo in &moves.lfos {
            ui.colored_label(
                palette.muted,
                crate::strings::instruments_lfo(
                    lfo.kind,
                    lfo.notes,
                    lfo.depth,
                    lfo.period_ticks,
                    self.motion.ticks_to_ms(lfo.period_ticks),
                ),
            );
        }
        if moves.loose_notes > 0 {
            ui.colored_label(
                palette.muted,
                crate::strings::instruments_loose_notes(moves.loose_notes),
            );
        }
    }
}

/// A macro's step values, in step order; empty where there is no macro.
fn macro_values(moves: &PatchMotion) -> Vec<i16> {
    moves
        .patch_macro
        .as_ref()
        .map(|found| found.steps.iter().map(|step| step.value).collect())
        .unwrap_or_default()
}

/// `name` made safe to offer as a file name: the characters no filesystem here
/// takes are replaced, and a name with nothing left falls back to `fallback`.
fn file_stem(name: &str, fallback: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || r#"\/:*?"<>|"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches('.');
    if cleaned.is_empty() {
        fallback.to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// One monospace table cell.
fn cell(row: &mut egui_extras::TableRow<'_, '_>, color: egui::Color32, text: &str) {
    row.col(|ui| {
        ui.label(egui::RichText::new(text).monospace().color(color));
    });
}

/// `what`, with the note that the song changes it mid-note where it does.
fn hover_text(what: &str, mutated: bool) -> String {
    if mutated {
        format!("{what}\n{}", crate::strings::INSTRUMENTS_FIELD_MUTATED)
    } else {
        what.to_owned()
    }
}

/// A knob for one ranged field of `patch`, captioned `caption`. A right-click
/// returns it to what the song plays; a field the song changes mid-note has
/// its readout in red.
fn field_knob(
    ui: &mut egui::Ui,
    palette: &Palette,
    patch: &mut OplPatch,
    field: PatchField,
    caption: &str,
    hover: &str,
    entry: &PatchEntry,
) {
    let mutated = entry.mutated_fields.contains(field);
    let label = field.label(patch.kind);
    let mut value = i16::from(patch.get(field));
    let knob = ValueKnob {
        caption: Some(caption),
        label: &label,
        range: 0..=i16::from(field.max()),
        default: i16::from(entry.patch.get(field)),
        format: |value| value.to_string(),
        flagged: mutated,
    };
    let response = pan_knob::show_value(ui, palette, &mut value, &knob);
    if response.changed() {
        patch.set(field, value as u8);
    }
    response.on_hover_text(hover_text(hover, mutated));
}

/// The voice's own controls: the algorithm diagram, which is also how the
/// connection bits are set, and operator 1's feedback.
fn voice_controls(ui: &mut egui::Ui, palette: &Palette, patch: &mut OplPatch, entry: &PatchEntry) {
    let mutated = (0..2).any(|which| entry.mutated_fields.contains(PatchField::Connection(which)));
    algorithm::show(ui, palette, patch, "Algorithm", mutated).on_hover_text(hover_text(
        crate::strings::INSTRUMENTS_ALGORITHM_HOVER,
        mutated,
    ));
    field_knob(
        ui,
        palette,
        patch,
        PatchField::Feedback,
        "FB",
        crate::strings::INSTRUMENTS_FEEDBACK_HOVER,
        entry,
    );
}

/// One operator as a panel: its envelope over the four knobs that shape it,
/// then level, multiplier, key scaling and the waveform, then its switches.
fn operator_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    patch: &mut OplPatch,
    op: usize,
    entry: &PatchEntry,
    waveform_max: u8,
) {
    let role = if patch.carriers()[op] {
        "Carrier"
    } else {
        "Modulator"
    };
    let at = |field: OpField| PatchField::Op {
        op: op as u8,
        field,
    };
    crate::theme::silkscreen_group(ui, palette.label, &format!("{} {role}", op + 1), |ui| {
        ui.vertical(|ui| {
            // The rows are exactly four knob cells wide, so the envelope sits
            // square over them.
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 4.0);
            let shape = Envelope {
                attack: patch.get(at(OpField::Attack)),
                decay: patch.get(at(OpField::Decay)),
                sustain_level: patch.get(at(OpField::SustainLevel)),
                release: patch.get(at(OpField::Release)),
                sustained: patch.get(at(OpField::Sustain)) == 1,
                level: patch.get(at(OpField::Level)),
            };
            envelope::show(
                ui,
                palette,
                shape,
                egui::vec2(4.0 * VALUE_CELL.x, ENVELOPE_HEIGHT),
                &format!("Envelope (operator {})", op + 1),
            )
            .on_hover_text(crate::strings::INSTRUMENTS_ENVELOPE_HOVER);

            ui.horizontal(|ui| {
                for (field, caption) in [
                    (OpField::Attack, "A"),
                    (OpField::Decay, "D"),
                    (OpField::SustainLevel, "S"),
                    (OpField::Release, "R"),
                ] {
                    let hover = crate::strings::instruments_field_hover(field);
                    field_knob(ui, palette, patch, at(field), caption, hover, entry);
                }
            });
            ui.horizontal(|ui| {
                for (field, caption) in [
                    (OpField::Level, "Level"),
                    (OpField::Multiplier, "Mult"),
                    (OpField::KeyScaleLevel, "KSL"),
                ] {
                    let hover = crate::strings::instruments_field_hover(field);
                    field_knob(ui, palette, patch, at(field), caption, hover, entry);
                }
                let field = at(OpField::Waveform);
                let mutated = entry.mutated_fields.contains(field);
                let mut value = patch.get(field).min(waveform_max);
                let response = wave_select::show(
                    ui,
                    palette,
                    &mut value,
                    waveform_max,
                    "Wave",
                    &field.label(patch.kind),
                    mutated,
                );
                if response.changed() {
                    patch.set(field, value);
                }
                response.on_hover_text(hover_text(
                    WAVEFORM_NAMES[usize::from(patch.get(field) & 0x07)],
                    mutated,
                ));
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = SWITCH_GAP;
                for (field, text) in [
                    (OpField::Tremolo, "Trem"),
                    (OpField::Vibrato, "Vib"),
                    (OpField::Sustain, "Sus"),
                    (OpField::Ksr, "KSR"),
                ] {
                    let mutated = entry.mutated_fields.contains(at(field));
                    let mut on = patch.get(at(field)) == 1;
                    let response = bevel::toggle_sized(ui, palette, &mut on, text, SWITCH_SIZE);
                    if response.changed() {
                        patch.set(at(field), u8::from(on));
                    }
                    if mutated {
                        // The switches have no readout to ink; a rule along
                        // the pad's foot says the same thing.
                        ui.painter().hline(
                            response.rect.shrink(3.0).x_range(),
                            response.rect.bottom() - 2.5,
                            egui::Stroke::new(2.0, palette.meter_high),
                        );
                    }
                    response.on_hover_text(hover_text(
                        crate::strings::instruments_field_hover(field),
                        mutated,
                    ));
                }
            });
        });
    });
}

/// What is worth saying about an instrument beyond its numbers, a line each.
fn entry_notes(entry: &PatchEntry) -> Vec<String> {
    let mut notes = Vec::new();
    if !entry.mutated_fields.is_empty() {
        let fields: Vec<String> = entry
            .mutated_fields
            .iter()
            .map(|field| field.label(entry.patch.kind))
            .collect();
        notes.push(crate::strings::instruments_mutated(
            entry.mutated_notes,
            &fields.join(", "),
        ));
    }
    if entry.masked_waveform {
        notes.push(crate::strings::INSTRUMENTS_MASKED_WAVEFORM.to_owned());
    }
    if entry.assumed_defaults {
        notes.push(crate::strings::INSTRUMENTS_ASSUMED_DEFAULTS.to_owned());
    }
    notes
}

/// A level range as the table shows it: one number, or `loudest-quietest`.
fn level_range((loudest, quietest): (u8, u8)) -> String {
    if loudest == quietest {
        loudest.to_string()
    } else {
        format!("{loudest}-{quietest}")
    }
}

/// The channels a `channels_seen` mask names, numbered from 1 and with runs
/// collapsed: `1-3, 7`.
fn channel_list(mask: u32) -> String {
    let mut parts = Vec::new();
    let mut flat = 0usize;
    while flat < vgms_core::opl_patch::slots::CHANNEL_COUNT {
        if mask & (1 << flat) == 0 {
            flat += 1;
            continue;
        }
        let start = flat;
        while flat + 1 < vgms_core::opl_patch::slots::CHANNEL_COUNT && mask & (1 << (flat + 1)) != 0
        {
            flat += 1;
        }
        parts.push(if start == flat {
            format!("{}", start + 1)
        } else {
            format!("{}-{}", start + 1, flat + 1)
        });
        flat += 1;
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use vgms_core::OplType;
    use vgms_core::opl_patch::{DrumKind, ExtractOptions, PatchKind, extract_vgm};

    fn fixture_set() -> Arc<PatchSet> {
        let file = crate::test_song::instruments_vgm();
        Arc::new(extract_vgm(&file, ExtractOptions::default()).unwrap())
    }

    #[test]
    fn the_fixture_holds_one_of_each_kind_of_voice() {
        let set = fixture_set();
        let kinds: Vec<PatchKind> = set.patches.iter().map(|entry| entry.patch.kind).collect();
        assert_eq!(
            kinds,
            [
                PatchKind::TwoOp,
                PatchKind::FourOp,
                PatchKind::Drum(DrumKind::Snare)
            ]
        );
        // The lead was played twice, at two levels, on two channels.
        let lead = &set.patches[0];
        assert_eq!(lead.note_count, 2);
        assert_eq!(lead.level_range, (0x00, 0x12));
        assert_eq!(lead.channels_seen, 0b110);
        assert_eq!(lead.mutated_notes, 1);
        assert_eq!(set.patches[2].note_count, 2);
        assert!(set.warnings.is_empty());
    }

    #[test]
    fn the_dialog_starts_on_the_extracted_patches() {
        let set = fixture_set();
        let dialog = InstrumentsDialog::new(Arc::clone(&set), "instruments.vgm", false);
        assert_eq!(dialog.patch_count(), 3);
        for (index, entry) in set.patches.iter().enumerate() {
            assert_eq!(dialog.patch(index), Some(&entry.patch));
            assert!(!dialog.is_edited(index));
        }
        assert_eq!(dialog.names, ["Ins 001", "Ins 002", "Ins 003"]);
    }

    #[test]
    fn auditioning_plays_the_working_copy_at_the_reference_pitch() {
        let set = fixture_set();
        let mut dialog = InstrumentsDialog::new(Arc::clone(&set), "instruments.vgm", false);
        let waveform = PatchField::Op {
            op: 1,
            field: OpField::Waveform,
        };
        dialog.set_field(waveform, 3);
        assert!(dialog.is_edited(0));

        let mut actions = Vec::new();
        dialog.on_audition(&mut actions);
        let [Action::Playback(PlaybackAction::AuditionPatch { patch, pitch, .. })] = &actions[..]
        else {
            panic!("expected an audition, got {actions:?}")
        };
        assert_eq!(patch.get(waveform), 3, "the edit is what is heard");
        assert_eq!(pitch.fnum, 0x198);
        assert_eq!(pitch.block, 4);
    }

    #[test]
    fn exporting_the_selection_saves_the_working_copy_as_an_opli() {
        let set = fixture_set();
        let mut dialog = InstrumentsDialog::new(Arc::clone(&set), "instruments.vgm", false);
        dialog.select(1);
        dialog.names[1] = "Warm: Pad?".to_owned();
        dialog.set_field(PatchField::Feedback, 5);

        let mut actions = Vec::new();
        dialog.on_export_selected(&mut actions);
        let [
            Action::File(FileAction::ExportInstruments {
                suggested_name,
                bytes,
            }),
        ] = &actions[..]
        else {
            panic!("expected an export, got {actions:?}")
        };
        // The characters a file name cannot hold are replaced; the instrument
        // keeps its real name inside the file.
        assert_eq!(suggested_name, "Warm_ Pad_.opli");
        let instrument = wopl::read_opli(bytes).unwrap();
        assert_eq!(instrument.name, "Warm: Pad?");
        let patch = instrument.patch().unwrap();
        assert_eq!(patch.kind, PatchKind::FourOp);
        assert_eq!(patch.feedback(), 5, "the edit is what is exported");
    }

    #[test]
    fn exporting_everything_saves_one_bank_named_after_the_song() {
        let set = fixture_set();
        let mut dialog = InstrumentsDialog::new(Arc::clone(&set), "instruments.vgm", false);
        dialog.names[0] = "Lead".to_owned();

        let mut actions = Vec::new();
        dialog.on_export_all(&mut actions);
        let [
            Action::File(FileAction::ExportInstruments {
                suggested_name,
                bytes,
            }),
        ] = &actions[..]
        else {
            panic!("expected an export, got {actions:?}")
        };
        assert_eq!(suggested_name, "instruments.wopl");
        let bank = wopl::read_wopl(bytes).unwrap();
        // The lead and the pad are melodic; the snare is a rhythm-mode drum.
        assert_eq!(bank.melodic[0].instruments[0].name, "Lead");
        assert_eq!(
            bank.melodic[0].instruments[1].patch().map(|p| p.kind),
            Some(PatchKind::FourOp)
        );
        assert!(bank.melodic[0].instruments[2].patch().is_none());
        assert_eq!(
            bank.percussion[0].instruments[38].patch(),
            Some(set.patches[2].patch)
        );
    }

    #[test]
    fn applying_sends_only_the_instruments_that_changed() {
        let set = fixture_set();
        let mut dialog = InstrumentsDialog::new(Arc::clone(&set), "instruments.vgm", false);
        let mut actions = Vec::new();
        dialog.on_apply(&mut actions);
        assert!(actions.is_empty(), "nothing is edited yet");

        dialog.select(2);
        let decay = PatchField::Op {
            op: 0,
            field: OpField::Decay,
        };
        dialog.set_field(decay, 3);
        dialog.names[2] = "Snare".to_owned();
        dialog.on_apply(&mut actions);
        let [
            Action::Edit(EditAction::ApplyInstruments {
                set: sent,
                edits,
                macro_edits,
                names,
                selected,
            }),
        ] = &actions[..]
        else {
            panic!("expected an apply, got {actions:?}")
        };
        assert!(Arc::ptr_eq(sent, &set));
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].0, 2);
        assert_eq!(edits[0].1.get(decay), 3);
        assert!(macro_edits.is_empty());
        assert_eq!(names[2], "Snare");
        assert_eq!(*selected, 2);
    }

    fn macro_dialog() -> InstrumentsDialog {
        let file = crate::test_song::macro_vgm();
        let set = Arc::new(extract_vgm(&file, ExtractOptions::default()).unwrap());
        InstrumentsDialog::new(set, "macro.vgm", false)
    }

    #[test]
    fn the_macro_fixture_has_a_macro_a_vibrato_and_one_loose_note() {
        let dialog = macro_dialog();
        assert_eq!(dialog.patch_count(), 1);
        let moves = &dialog.motion.patches[0];
        let found = moves.patch_macro.as_ref().expect("a macro");
        assert_eq!(found.carriers, 9);
        // Level +3, then on the second tick level +6 and the waveform flip.
        assert_eq!(dialog.macro_steps(), [3, 6, 2]);
        let ticks: Vec<u32> = found.steps.iter().map(|step| step.tick).collect();
        assert_eq!(ticks, [1, 2, 2]);
        assert_eq!(moves.loose_notes, 1);
        assert_eq!(moves.lfos.len(), 1);
        assert_eq!(moves.lfos[0].notes, 9);
        assert_eq!(moves.lfos[0].period_ticks, 4);
    }

    /// Exported for Furnace, the instrument takes its macro with it -- as the
    /// dialog has it, edits included.
    #[test]
    fn a_furnace_export_carries_the_macro_as_edited() {
        let mut dialog = macro_dialog();
        dialog.set_export_format(ExportFormat::Fui);
        dialog.set_macro_step(1, 9);

        let mut actions = Vec::new();
        dialog.on_export_selected(&mut actions);
        let [
            Action::File(FileAction::ExportInstruments {
                suggested_name,
                bytes,
            }),
        ] = &actions[..]
        else {
            panic!("expected an export, got {actions:?}")
        };
        assert_eq!(suggested_name, "Ins 001.fui");
        assert!(bytes.starts_with(b"FINS"));
        // Operator 2's level macro: the patch's own level, then +3, then the
        // edited +9, one value per 60 Hz tick.
        let at = bytes
            .windows(2)
            .position(|pair| pair == b"O2")
            .expect("the carrier's macro block");
        let block = &bytes[at + 4..];
        // Header length, then the level macro (code 6), three ticks long.
        assert_eq!(&block[..4], [8, 0, 6, 3]);
        assert_eq!(&block[10..13], [0, 3, 9]);

        // The default is still the format the VSTs load, with no macro in it.
        let mut dialog = macro_dialog();
        let mut actions = Vec::new();
        dialog.set_macro_step(1, 9);
        dialog.on_export_selected(&mut actions);
        let [Action::File(FileAction::ExportInstruments { suggested_name, .. })] = &actions[..]
        else {
            panic!("expected an export, got {actions:?}")
        };
        assert_eq!(suggested_name, "Ins 001.opli");
    }

    #[test]
    fn an_edited_macro_step_is_an_edit_to_apply() {
        let mut dialog = macro_dialog();
        assert!(dialog.macro_edits().is_empty());
        assert!(!dialog.is_edited(0));

        dialog.set_macro_step(1, 9);
        assert!(dialog.is_edited(0), "the instrument shows as changed");
        assert_eq!(
            dialog.macro_edits(),
            [MacroEdit {
                patch: 0,
                step: 1,
                value: 9
            }]
        );
        // The registers themselves are untouched.
        assert!(dialog.edits().is_empty());

        let mut actions = Vec::new();
        dialog.on_apply(&mut actions);
        let [
            Action::Edit(EditAction::ApplyInstruments {
                edits, macro_edits, ..
            }),
        ] = &actions[..]
        else {
            panic!("expected an apply, got {actions:?}")
        };
        assert!(edits.is_empty());
        assert_eq!(macro_edits.len(), 1);

        // Setting it back leaves nothing to apply.
        dialog.set_macro_step(1, 6);
        assert!(dialog.macro_edits().is_empty());
    }

    #[test]
    fn the_macro_page_shows_only_for_an_instrument_that_moves() {
        let mut dialog = InstrumentsDialog::new(fixture_set(), "instruments.vgm", false);
        dialog.view.page = InstrumentPage::Macro;
        // The pad is keyed once and never touched again: there is no page.
        dialog.select(1);
        assert_eq!(dialog.page(), InstrumentPage::Operators);
        // The choice is kept for the next instrument that has one.
        assert_eq!(dialog.view().page, InstrumentPage::Macro);

        let mut moving = macro_dialog();
        assert_eq!(moving.page(), InstrumentPage::Operators, "the first tab");
        moving.view.page = InstrumentPage::Macro;
        assert_eq!(moving.page(), InstrumentPage::Macro);
    }

    #[test]
    fn a_reopened_dialog_keeps_its_names_and_selection() {
        let set = fixture_set();
        let mut dialog = InstrumentsDialog::new(Arc::clone(&set), "instruments.vgm", false);
        let names = vec!["Lead".to_owned(), "Pad".to_owned(), "Snare".to_owned()];
        dialog.carry_over(names.clone(), 1);
        assert_eq!(dialog.names, names);
        assert_eq!(dialog.selected, 1);
        // Names for a different number of instruments would not line up.
        dialog.carry_over(vec!["Only".to_owned()], 0);
        assert_eq!(dialog.names, names);
    }

    #[test]
    fn replacing_from_a_file_takes_the_patch_and_its_name() {
        let set = fixture_set();
        let mut dialog = InstrumentsDialog::new(Arc::clone(&set), "instruments.vgm", false);
        let mut patch = set.patches[0].patch;
        patch.set(PatchField::Feedback, 7);
        dialog
            .replace_selected(&WoplInstrument::from_patch("Buzz", &patch))
            .unwrap();
        assert_eq!(dialog.patch(0), Some(&patch));
        assert_eq!(dialog.names[0], "Buzz");
        assert_eq!(dialog.edits(), [(0, patch)]);

        // A four-operator instrument cannot go where a two-operator one plays.
        let pad = WoplInstrument::from_patch("Pad", &set.patches[1].patch);
        let error = dialog.replace_selected(&pad).unwrap_err();
        assert!(error.contains("4-op"), "{error}");
        assert_eq!(dialog.patch(0), Some(&patch), "the slot is left as it was");
        assert!(dialog.replace_selected(&WoplInstrument::blank()).is_err());
    }

    /// An OPLI file is an OPL3 instrument and may ask for a waveform a YM3812
    /// does not have. What the dialog then holds must be what the song's chip
    /// would make of it -- which is what applying it writes -- so that the
    /// selector, the audition and the song all agree.
    #[test]
    fn replacing_into_an_opl2_song_keeps_to_the_waveforms_its_chip_has() {
        let mut dialog = macro_dialog();
        let waveform = PatchField::Op {
            op: 1,
            field: OpField::Waveform,
        };
        let mut wide = *dialog.patch(0).unwrap();
        wide.set(waveform, 5);
        let instrument = WoplInstrument::from_patch("Wide", &wide);
        assert_eq!(
            instrument.patch().unwrap().get(waveform),
            5,
            "the file itself carries it"
        );

        let masked = dialog.replace_selected(&instrument).unwrap();
        assert_eq!(dialog.patch(0).unwrap().get(waveform), 1, "5 on a YM3812");
        assert!(masked, "and the caller is told");

        // A YMF262 song has all eight, and nothing to change.
        let mut dialog = InstrumentsDialog::new(fixture_set(), "instruments.vgm", false);
        let mut wide = *dialog.patch(0).unwrap();
        wide.set(waveform, 5);
        let masked = dialog
            .replace_selected(&WoplInstrument::from_patch("Wide", &wide))
            .unwrap();
        assert_eq!(dialog.patch(0).unwrap().get(waveform), 5);
        assert!(!masked);
    }

    /// It is the chip's mode that says how many waveforms there are, not its
    /// type: a YMF262 that was never put in OPL3 mode keeps two bits of a
    /// waveform, as a YM3812 does, and that is how applying the edit writes
    /// it. A limit drawn from the type alone showed 5, auditioned 5 and wrote
    /// 1.
    #[test]
    fn replacing_into_a_ymf262_outside_opl3_mode_keeps_to_its_four_waveforms() {
        let file = crate::test_song::compat_opl3_vgm();
        let set = Arc::new(extract_vgm(&file, ExtractOptions::default()).unwrap());
        assert_eq!(set.opl_type, OplType::Opl3);
        let mut dialog = InstrumentsDialog::new(Arc::clone(&set), "compat.vgm", false);
        let waveform = PatchField::Op {
            op: 1,
            field: OpField::Waveform,
        };
        let mut wide = *dialog.patch(0).unwrap();
        wide.set(waveform, 5);

        let masked = dialog
            .replace_selected(&WoplInstrument::from_patch("Wide", &wide))
            .unwrap();
        assert!(masked, "the caller is told");
        let held = dialog.patch(0).unwrap().get(waveform);
        assert_eq!(held, 1, "5 outside OPL3 mode");

        // And that is what applying it gives the song: nothing left for the
        // rewrite to mask, and so nothing for it to report.
        let (rewritten, report) =
            vgms_core::opl_patch::rewrite::apply(&file, &set, &dialog.edits()).unwrap();
        assert!(!report.waveform_unavailable);
        let reread = extract_vgm(&rewritten, ExtractOptions::default()).unwrap();
        assert_eq!(reread.patches[0].patch.get(waveform), held);
    }

    #[test]
    fn a_file_stem_drops_what_a_file_name_cannot_hold() {
        assert_eq!(file_stem("Ins 001", "x"), "Ins 001");
        assert_eq!(file_stem("a/b\\c:d", "x"), "a_b_c_d");
        assert_eq!(file_stem("  ...  ", "fallback"), "fallback");
        assert_eq!(file_stem("", "fallback"), "fallback");
    }

    #[test]
    fn channel_lists_collapse_runs() {
        assert_eq!(channel_list(0), "");
        assert_eq!(channel_list(0b1), "1");
        assert_eq!(channel_list(0b100_0111), "1-3, 7");
        assert_eq!(channel_list(1 << 17), "18");
        assert_eq!(channel_list(0b11 << 16), "17-18");
    }

    #[test]
    fn a_level_range_is_one_number_when_it_never_moved() {
        assert_eq!(level_range((4, 4)), "4");
        assert_eq!(level_range((0, 18)), "0-18");
    }

    #[test]
    fn an_instruments_notes_name_what_the_song_does_to_it() {
        let set = fixture_set();
        let notes = entry_notes(&set.patches[0]);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("Vibrato (operator 2)"), "{notes:?}");
        assert!(entry_notes(&set.patches[1]).is_empty());
    }
}
