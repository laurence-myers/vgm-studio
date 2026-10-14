//! The headless editor: the loaded song, its undo history, selection and
//! per-row analysis, and every edit operation the UI invokes. No egui in here,
//! so the whole editing workflow is testable without a window.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use vgms_core::opl_patch::rewrite::{self, MacroEdit, RewriteReport};
use vgms_core::opl_patch::{ExtractOptions, OplPatch, PatchId, PatchSet, extract_vgm};
use vgms_core::undo::{
    DeleteCommands, DeleteInstructions, ReplaceStream, ReplaceVgm, UpdateHeader,
};
use vgms_core::{
    CropOutcome, DroSong, FindTarget, Instruction, OplType, RowAnalysis, SongFileType,
    UndoController, UndoableCommand, VgmCommand, VgmFile, convert, io,
};

use crate::analysis::AnalysisCache;
use crate::markers::RangeMarkers;
use crate::platform::PickedFile;
use crate::selection::Selection;

pub(crate) mod fold;
use fold::{FoldKind, FoldMap};
pub(crate) use fold::{FoldSummary, VisibleRow};
mod rows;
pub use rows::RowValue;

/// What the undo stack calls a crop. The two region edits share one entry
/// point, and this is how it tells them apart.
const CROP_DESCRIPTION: &str = "Crop to Marked Region";

/// One row of the instruction table, filled from whichever document is open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowCells {
    pub position: String,
    /// The OPL bank, or the chip a command targets in a VGM held as one.
    pub bank: String,
    pub register: String,
    pub value: String,
    pub description: String,
    /// The long "every option this register has" text, shown on hover. Empty
    /// for a row with no OPL register behind it to describe.
    pub hover: String,
}

/// A source of timeline facts for the waveform and the transport: the OPL song
/// when there is one, else the whole VGM.
///
/// Both answer the same two questions -- the total time, and which command
/// plays at a given fraction along -- from the stream's own delays, so a
/// waveform click lands on the same row whichever document is open. The VGM arm
/// reads [`VgmFile::stream_total_ms`], not the header's claim, so a lying header
/// cannot put the cursor where the audio is not.
#[derive(Debug, Clone, Copy)]
pub enum TimeSource<'a> {
    Song(&'a DroSong),
    Vgm(&'a VgmFile),
}

impl TimeSource<'_> {
    /// The document's length in milliseconds.
    #[must_use]
    pub fn total_ms(&self) -> u32 {
        match self {
            Self::Song(song) => song.total_delay_ms(),
            Self::Vgm(file) => file.stream_total_ms(),
        }
    }

    /// The time command `index` plays at, or `None` past the end.
    #[must_use]
    pub fn ms_offset_at(&self, index: usize) -> Option<u32> {
        match self {
            Self::Song(song) => song.ms_offset_at(index),
            Self::Vgm(file) => file.ms_offset_at(index),
        }
    }

    /// The command playing at `pct` along the timeline, and its time. The
    /// returned milliseconds always equal [`ms_offset_at`](Self::ms_offset_at)
    /// of the returned index, so a click and the row it selects agree.
    #[must_use]
    pub fn index_and_ms_offset_at_pct(&self, pct: f64) -> Option<(usize, u32)> {
        match self {
            Self::Song(song) => song.index_and_ms_offset_at_pct(pct),
            Self::Vgm(file) => file.index_and_ms_offset_at_pct(pct),
        }
    }
}

/// What the loaded document supports, for the panels that only suit some of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DocCapabilities {
    /// Something would be heard: an OPL stream, or a VGM with at least one chip
    /// this app has a core for. The transport, waveform, position readout and
    /// peak meter all mean something.
    pub playable: bool,
    /// Whether anything would come out of rendering it to a WAV: an OPL stream,
    /// or a VGM with at least one chip this app has a core for. A file whose
    /// chips are all unknown renders silence, which is not worth offering.
    pub renderable: bool,
}

/// The "every option this register has" hover text for a multichip write, or
/// empty when the chip or register is undocumented.
///
/// The counterpart of [`DroSong::instruction_description`] for a VGM row: the
/// register's full meaning (its name and every field), distinct from the
/// Description column, which names only the fields a write changed.
fn register_hover(kind: vgms_core::vgm::ChipKind, port: u8, addr: u16) -> String {
    let Some(doc) = vgms_core::chip_docs::register_doc(kind, port, addr) else {
        return String::new();
    };
    if doc.fields.is_empty() {
        return doc.name.to_owned();
    }
    let fields = doc
        .fields
        .iter()
        .map(|field| field.description)
        .collect::<Vec<_>>()
        .join(" / ");
    format!("{}: {fields}", doc.name)
}

/// Why a file did not open in the editor.
///
/// The distinction is the whole point: "this is not a song" and "this is a
/// perfectly good VGM whose chips are not OPL" deserve different answers, and
/// only the first is an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadFailure {
    /// Not a song this app can read, with the reader's message.
    Unreadable(String),
    /// A readable VGM container whose command stream will not walk, so there
    /// are no rows to show for it.
    Unwalkable {
        /// Boxed: far larger than the other arm, and this is the rare case.
        file: Box<VgmFile>,
        /// The folder it sits in, so the dialog can offer to open that folder
        /// as a pack. `None` on the web, where a picked file has no path.
        folder: Option<PathBuf>,
    },
}

/// What Edit > Optimize did to the loaded VGM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptimizeVgmOutcome {
    /// The file shrank (and, on native, verified identical): commands removed
    /// and bytes saved.
    Optimized { removed: usize, saved: usize },
    /// Nothing to gain, or no VGM is loaded.
    NothingToDo,
    /// The pass shrank the file but it was kept because the render differed or
    /// could not be verified; carries a one-line reason.
    KeptOriginal(String),
}

/// What [`Editor::apply_instrument_edits`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstrumentEditOutcome {
    /// What the rewrite changed. All zeroes when the edits changed nothing, in
    /// which case the document was left alone.
    pub report: RewriteReport,
    /// Whether a DRO became a VGM to hold the result.
    pub converted: bool,
}

/// What [`Editor::set_vgm_metadata`] had to do beyond storing the fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VgmMetadataOutcome {
    /// The loop point was past the end of the current song and was cleared.
    pub loop_dropped: bool,
    /// The version (e.g. `"1.51"`) the file declared before it was restamped.
    pub version_changed_from: Option<String>,
    /// Why the new version, or room for the loop counts and volume modifier,
    /// could not be given; the version and those fields were left as they were.
    pub refused: Option<String>,
}

/// What loading a DRO found, for the two load-time warning dialogs.
/// Always all-clear for a VGM.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoadReport {
    /// A bogus leading delay was removed -- the "DRO auto-trimmed" box.
    pub auto_trimmed: bool,
    /// The header length disagrees with the summed delays -- the "DRO timing
    /// mismatch" box. Checked *after* the auto-trim.
    pub delay_mismatch: bool,
}

#[derive(Debug, Default)]
pub struct Editor {
    /// A DRO, the only format this app still holds as a decoded OPL stream.
    dro: Option<DroSong>,
    /// A VGM -- every VGM, whatever its chips. **At most one of `dro` and `vgm`
    /// is ever `Some`**; a load clears both before installing either.
    ///
    /// This is the document. Editing goes through it, and the file's own bytes
    /// are what a save writes back, so a file that is only retagged is returned
    /// byte for byte.
    vgm: Option<VgmFile>,
    /// The loaded VGM shared by value, rebuilt on every edit (see
    /// [`Self::refresh_vgm_views`]). A `VgmFile` clone copies its command index
    /// too -- 20 MiB / ~8 ms for a command-dense 4 MiB rip -- so caching it once
    /// per edit is what lets [`Self::doc_source`] hand it to a background job as a
    /// reference-count bump rather than a fresh clone every time.
    ///
    /// A VGM has no projected `DroSong` any longer: every OPL-stream reading (the
    /// analyser, the audio, the render) works off this file's own command stream,
    /// so an OPL VGM takes exactly the path any other VGM does.
    vgm_source: Option<Arc<VgmFile>>,
    /// Where the song was loaded from or last saved to. `None` on the web, and
    /// after Convert to VGM -- the converted song has no file yet, so Save
    /// falls through to Save As rather than writing VGM bytes over the
    /// original `.dro`.
    pub path: Option<PathBuf>,
    undo: UndoController<DroSong>,
    /// The VGM-held document's own history. Separate because the two stacks
    /// hold commands over different targets, and only one document is ever
    /// loaded, so they can never both be live.
    vgm_undo: UndoController<VgmFile>,
    /// The loop markers before and after each command in `vgm_undo`, by the
    /// same index, so undo and redo can put them back: the markers live
    /// here, not in the file the commands act on. `None` for a step recorded
    /// before the history was last reset. See [`Self::record_vgm_markers`].
    vgm_markers: Vec<Option<(RangeMarkers, RangeMarkers)>>,
    pub selection: Selection,
    /// The marked-out loop region, tracked through edits alongside the
    /// selection. A view onto the song until [`Editor::apply_loop_to_metadata`]
    /// writes it into the file.
    pub markers: RangeMarkers,
    analysis: AnalysisCache,
    /// Bumped on every change to the song. Consumers (the waveform render, the
    /// audio snapshot) compare it to decide staleness.
    revision: u64,
    /// The revision at the last load / convert / successful save. The song is
    /// "clean" while `revision` still equals it. Revision is monotonic, so a
    /// simple equality check suffices (an undo back to the saved point reads
    /// dirty -- a safe over-prompt, never a missed one).
    saved_revision: Option<u64>,
    /// Whether a metadata edit (GD3 tag, VGM loop fields) is unsaved.
    ///
    /// Tracked apart from `revision` because the two answer different questions.
    /// `revision` means "the instruction stream changed", and the audio snapshot
    /// and waveform render key off it; a tag edit changes neither, so bumping it
    /// would reload the stream and re-render the wave for nothing -- and
    /// interrupt playback to do it. This flag carries the "unsaved" half on its
    /// own. Metadata edits are not undoable, so it only ever clears on a save or
    /// a fresh song.
    metadata_dirty: bool,
    /// The instruction table's folding view. Rebuilt lazily by
    /// [`Self::ensure_folds`] whenever the document's length has changed since it
    /// was last built, so it always matches what is loaded.
    fold: FoldMap,
    /// The instruments last extracted from the document, with the revision and
    /// the options they were read at. Keyed on the revision rather than
    /// invalidated by hand: every stream edit bumps it, so a stale set simply
    /// stops matching.
    instruments: Option<(u64, ExtractOptions, Arc<PatchSet>)>,
}

impl Editor {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The loaded document as an OPL instruction stream, if it is a DRO.
    ///
    /// `None` for a VGM of any chips, OPL included: a VGM is played, rendered and
    /// analysed straight from its own command stream now, not a `DroSong` projected
    /// off it. The OPL-stream questions a VGM can still answer are asked of its
    /// [`VgmFile`] (`stream()`, [`Self::row_analysis`], [`VgmFile::is_opl`]).
    #[must_use]
    pub fn dro_song(&self) -> Option<&DroSong> {
        self.dro.as_ref()
    }

    /// Whether a DRO is loaded -- the document that *is* an editable OPL `DroSong`.
    ///
    /// This is the "DRO-only" gate: DRO Info, Convert to VGM/DRO, and the delay
    /// navigation's OPL-instruction search key off it. For "does this document
    /// have any OPL reading at all, DRO or OPL VGM" ask [`Self::is_opl`].
    #[must_use]
    pub fn has_dro(&self) -> bool {
        self.dro_song().is_some()
    }

    /// Whether the loaded document is OPL -- a DRO, or a VGM whose chips are an
    /// OPL set. This is the "reaches the OPL board / has the OPL mixer vocabulary"
    /// question, true for both a DRO and an OPL VGM (unlike [`Self::has_dro`],
    /// which is a DRO alone now that a VGM keeps no projected `DroSong`).
    #[must_use]
    pub fn is_opl(&self) -> bool {
        self.dro.is_some() || self.vgm.as_ref().is_some_and(VgmFile::is_opl)
    }

    /// The loaded document as a VGM, if it is one held that way.
    #[must_use]
    pub fn vgm(&self) -> Option<&VgmFile> {
        self.vgm.as_ref()
    }

    /// The loaded document as a [`DocSource`] -- the one handle every background
    /// job and the audio backend take, instead of five `match (snapshot, vgm)`
    /// triads each cloning the file.
    ///
    /// A DRO hands out its `DroSong` (the `Dro` arm); every VGM, OPL included, hands
    /// out its file (the `Vgm` arm) -- there is no projected `DroSong` behind a VGM
    /// any more. Split and Crop want the file *first*, to keep its header -- they
    /// ask [`Self::vgm_arc`]. `None` with nothing loaded. The `Vgm` arm is the
    /// cached `Arc` ([`Self::refresh_vgm_views`]), so either arm is a cheap clone.
    #[must_use]
    pub fn doc_source(&self) -> Option<vgms_core::DocSource> {
        self.snapshot()
            .map(vgms_core::DocSource::Dro)
            .or_else(|| self.vgm_source.clone().map(vgms_core::DocSource::Vgm))
    }

    /// The loaded VGM as the cached `Arc<VgmFile>`, a reference-count bump rather
    /// than a clone. `None` for a DRO (or nothing). What Split and Crop reach for
    /// to prefer the file's own header over the OPL projection.
    #[must_use]
    pub fn vgm_arc(&self) -> Option<Arc<VgmFile>> {
        self.vgm_source.clone()
    }

    /// The instruments the loaded OPL document plays, or `None` when it is not
    /// an OPL document (or nothing is open).
    ///
    /// A DRO is read through the same VGM projection that plays it, so what is
    /// found is what is heard -- the projection supplies the waveform-select
    /// enable a v1 capture leaves out. The note indices in the set are therefore
    /// rows of that projection, not of the DRO.
    ///
    /// Extraction walks the whole stream, so the result is kept until the
    /// stream next changes.
    pub fn instruments(&mut self, options: ExtractOptions) -> Option<Arc<PatchSet>> {
        if let Some((revision, cached, set)) = &self.instruments
            && *revision == self.revision
            && *cached == options
        {
            return Some(Arc::clone(set));
        }
        let set = match (&self.dro, &self.vgm) {
            (Some(song), _) => extract_vgm(&convert::opl_song_to_vgm_file(song).ok()?, options)?,
            (None, Some(file)) => extract_vgm(file, options)?,
            (None, None) => return None,
        };
        let set = Arc::new(set);
        self.instruments = Some((self.revision, options, Arc::clone(&set)));
        Some(set)
    }

    /// Rewrites the song so that each instrument named in `edits` plays as its
    /// replacement, undoably ("Edit Instruments").
    ///
    /// `set` must be the one [`Self::instruments`] gave for the song as it now
    /// stands; the rewrite refuses a stale one. An edit that changes nothing
    /// leaves the document, and its undo history, alone. `macro_edits` change
    /// steps of the instruments' macros in the same pass.
    ///
    /// A DRO cannot hold the result: its edit runs over the same VGM projection
    /// that plays it, and the document *becomes* that VGM -- as Convert to VGM
    /// would make it, history wiped, except that it is left unsaved, since it
    /// now differs from anything on disk.
    ///
    /// # Errors
    /// If nothing is loaded, the document is not an OPL song, or the rewrite
    /// refuses the edits (a stale set, a replacement of another kind of voice).
    pub fn apply_instrument_edits(
        &mut self,
        set: &PatchSet,
        edits: &[(PatchId, OplPatch)],
        macro_edits: &[MacroEdit],
    ) -> Result<InstrumentEditOutcome, String> {
        if let Some(song) = self.dro.as_ref() {
            let file = convert::dro_to_vgm(song).map_err(|e| e.to_string())?;
            let (edited, report) = rewrite::apply_with_macros(&file, set, edits, macro_edits)
                .map_err(|e| e.to_string())?;
            let changed = report.rewritten > 0 || report.injected > 0;
            if changed {
                self.load_vgm(edited, None);
                self.saved_revision = None;
            }
            return Ok(InstrumentEditOutcome {
                report,
                converted: changed,
            });
        }
        let file = self
            .vgm
            .as_mut()
            .ok_or(crate::strings::EDITOR_NO_SONG_LOADED)?;
        let (edited, report) =
            rewrite::apply_with_macros(file, set, edits, macro_edits).map_err(|e| e.to_string())?;
        if report.rewritten > 0 || report.injected > 0 {
            let before = self.markers;
            self.vgm_undo
                .execute(Box::new(ReplaceVgm::new("Edit Instruments", edited)), file);
            // Added writes shift the rows after them, so a selection no longer
            // means what it did; the loop is remapped inside the file itself.
            self.selection.clear();
            self.reset_markers();
            self.record_vgm_markers(before);
            self.bump_revision();
        }
        Ok(InstrumentEditOutcome {
            report,
            converted: false,
        })
    }

    /// The timeline the waveform and the transport read from: the OPL song's
    /// when there is one (a DRO, or a VGM the editor projects to OPL), else the
    /// whole VGM's -- so a Mega Drive rip gets a clickable, seekable waveform
    /// too. `None` only when nothing is open.
    #[must_use]
    pub fn timeline(&self) -> Option<TimeSource<'_>> {
        if let Some(song) = self.dro_song() {
            Some(TimeSource::Song(song))
        } else {
            self.vgm.as_ref().map(TimeSource::Vgm)
        }
    }

    /// Whether anything at all is open, of either kind.
    ///
    /// Use this for "is there a document" questions -- the row count, the dirty
    /// prompt, whether Save means anything. [`Self::has_dro`] stays the
    /// narrower question: is there a *song*, with instructions to analyse and
    /// audio to render.
    #[must_use]
    pub fn has_document(&self) -> bool {
        self.dro.is_some() || self.vgm.is_some()
    }

    /// The loaded document's own file name, whichever slot holds it -- what a
    /// Save As offers as the suggested name. `None` with nothing open.
    ///
    /// The VGM slot is asked first: a VGM is the document even when it also has
    /// an OPL projection, so reading its name (rather than the projected song's)
    /// works for a VGM whose chips are not OPL and has no projection at all.
    #[must_use]
    pub fn document_name(&self) -> Option<&str> {
        self.vgm
            .as_ref()
            .map(|file| file.name.as_str())
            .or_else(|| self.dro.as_ref().map(|song| song.name.as_str()))
    }

    /// What the loaded document can do, for the panels that only make sense
    /// against some of it.
    #[must_use]
    pub fn capabilities(&self) -> DocCapabilities {
        // The two questions were the same while OPL was the only thing this app
        // could play, and they are the same answer for every document except a
        // VGM whose chips it has cores for.
        let audible = self.renderable();
        DocCapabilities {
            // With *nothing* loaded these still show, greyed -- that is how an
            // empty editor has always looked, and it is where the transport
            // lives. They go only for a document nothing would come out of.
            playable: audible || !self.has_document(),
            renderable: audible,
        }
    }

    /// Whether anything would be heard from the loaded document: an OPL stream,
    /// or a VGM with at least one chip this app has a core for.
    fn renderable(&self) -> bool {
        self.has_dro()
            || self.vgm.as_ref().is_some_and(|file| {
                let chips: Vec<_> = file.header.chips().iter().map(|chip| chip.kind).collect();
                vgms_synth::playability(&chips).can_play()
            })
    }

    /// The number of rows, `0` with nothing open.
    #[must_use]
    pub fn len(&self) -> usize {
        match (&self.dro, &self.vgm) {
            (Some(song), _) => song.len(),
            (None, Some(file)) => file.len(),
            (None, None) => 0,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether the song has unsaved changes (drives the discard-changes prompts).
    ///
    /// Covers metadata edits as well as instruction edits, so a GD3 tag or a
    /// loop point cannot be typed in and lost to an Open or a close without a
    /// word -- a loop region is deliberate work, not a stray field edit.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.has_document() && (self.saved_revision != Some(self.revision) || self.metadata_dirty)
    }

    /// An immutable snapshot of the current song, for the audio output and
    /// background tasks. A full clone: snapshots must not alias the editable
    /// song.
    #[must_use]
    pub fn snapshot(&self) -> Option<Arc<DroSong>> {
        // A DRO only: it *is* the editable document, so a snapshot must not alias
        // it. A VGM is snapshotted as its own file ([`Self::vgm_arc`]); there is
        // no projected `DroSong` behind one any more.
        self.dro.clone().map(Arc::new)
    }

    /// Records that the document changed, and rebuilds its OPL view with it.
    ///
    /// Every edit goes through here, so the projection can never be one edit
    /// behind what the table, the analyser and the synth are reading.
    fn bump_revision(&mut self) {
        self.revision += 1;
        self.refresh_vgm_views();
        // Rows moved, so what the cache holds against each index is stale. The
        // DRO paths invalidate it themselves as well; doing it here is what
        // covers the edits made through the file.
        self.analysis.invalidate();
    }

    /// Re-derives the loop markers from the document's own stored loop, after
    /// an edit that rebuilt the stream wholesale.
    fn reset_markers(&mut self) {
        self.markers = match (&self.dro, &self.vgm) {
            (Some(song), _) => RangeMarkers::from_song(song),
            (None, Some(file)) => RangeMarkers::from_vgm(file),
            (None, None) => RangeMarkers::default(),
        };
    }

    /// Rebuilds the by-value `Arc<VgmFile>` [`Self::doc_source`] hands out, so it
    /// can never be one edit behind the file. Called after every edit that touches
    /// the stream or its metadata, and after a load; `None` when no VGM is held.
    fn refresh_vgm_views(&mut self) {
        self.vgm_source = self.vgm.as_ref().cloned().map(Arc::new);
    }

    // -- loading and saving --------------------------------------------------

    /// Parses and installs `file`, replacing any current document and wiping the
    /// undo history (which makes the auto-trim non-undoable).
    ///
    /// A VGM is held as a VGM whatever its chips: the file's own bytes are the
    /// document, and the OPL ones additionally get a projection. A DRO is held
    /// as the decoded OPL stream it is -- there is no VGM container to keep.
    ///
    /// # Errors
    /// [`LoadFailure`], which distinguishes a file this app cannot read at all
    /// from a VGM whose commands will not walk. The current document is left
    /// untouched either way.
    pub fn load(&mut self, file: PickedFile) -> Result<LoadReport, LoadFailure> {
        match vgms_core::vgm::file::read(&file.name, &file.bytes) {
            // A VGM whose commands walk: the ordinary case.
            Ok(vgm) if vgm.stream().is_some() => {
                self.load_vgm(vgm, file.path);
                return Ok(LoadReport::default());
            }
            // A VGM container this app cannot walk the commands of. Readable
            // enough to describe, not enough to show rows for.
            Ok(vgm) => {
                return Err(LoadFailure::Unwalkable {
                    file: Box::new(vgm),
                    folder: file
                        .path
                        .as_deref()
                        .and_then(Path::parent)
                        .map(Path::to_path_buf),
                });
            }
            // Not a VGM this app can read at all, so by elimination it is a DRO
            // (or unreadable): hand it straight to the DRO reader below.
            Err(_) => {}
        }

        // DRO only. `file::read` above is the sole VGM path, and it accepts a
        // strict superset of what the old VGM reader did (both parse the same
        // header, then `file::read` keeps even an unwalkable stream), so a `.vgm`
        // that reached here could never have loaded through `read_song`'s VGM
        // branch either -- routing straight to `io::dro::read` drops that dead
        // fallback and leaves DRO opened by exactly one path, VGM by another.
        let mut song = match io::dro::read(&file.name, &file.bytes) {
            Ok(song) => song,
            Err(error) => return Err(LoadFailure::Unreadable(error.to_string())),
        };
        self.vgm = None;
        self.vgm_undo.reset();
        self.vgm_markers.clear();

        let mut report = LoadReport::default();
        if song.file_type == SongFileType::Dro {
            if song.instruction(0).is_some_and(Instruction::is_delay) {
                // Applied directly rather than through the controller, so it is
                // never undoable.
                DeleteInstructions::new([0]).apply(&mut song);
                report.auto_trimmed = true;
            }
            report.delay_mismatch = song.ms_length != song.total_delay_ms();
        }

        self.markers = RangeMarkers::from_song(&song);
        self.dro = Some(song);
        self.path = file.path;
        self.undo.reset();
        self.selection.clear();
        self.analysis.invalidate();
        self.bump_revision();
        self.saved_revision = Some(self.revision);
        self.metadata_dirty = false;
        Ok(report)
    }

    /// Installs an already-parsed VGM: the load path pack mode's "open in
    /// editor" takes, and the one [`Self::load`] funnels every VGM through.
    ///
    /// The same teardown as a DRO load: any current document goes, and both
    /// undo histories with it.
    pub fn load_vgm(&mut self, file: VgmFile, path: Option<PathBuf>) {
        self.dro = None;
        self.undo.reset();
        self.markers = RangeMarkers::from_vgm(&file);
        self.vgm = Some(file);
        self.refresh_vgm_views();
        self.vgm_undo.reset();
        self.vgm_markers.clear();
        self.path = path;
        self.selection.clear();
        self.analysis.invalidate();
        self.bump_revision();
        self.saved_revision = Some(self.revision);
        self.metadata_dirty = false;
    }

    /// Drops the document, leaving the editor as it starts: File > Close.
    ///
    /// The undo history goes with it. What it holds are edits to a song that is
    /// no longer here, and an empty editor has nothing to undo *into*.
    pub fn close(&mut self) {
        self.dro = None;
        self.vgm = None;
        self.vgm_undo.reset();
        self.vgm_markers.clear();
        self.path = None;
        self.markers = RangeMarkers::default();
        self.undo.reset();
        self.selection.clear();
        self.analysis.invalidate();
        self.bump_revision();
        // Nothing is loaded, so nothing is unsaved: the dirty flag must not
        // keep prompting about a song that has gone.
        self.saved_revision = Some(self.revision);
        self.metadata_dirty = false;
    }

    /// The current song serialised in its own format, for saving.
    ///
    /// # Errors
    /// If no song is loaded, or its data and declared format disagree.
    pub fn save_bytes(&self) -> Result<Vec<u8>, String> {
        if let Some(file) = self.vgm.as_ref() {
            // Its own writer, never the OPL one: that re-derives the chip
            // clocks from a `DroSong`'s OPL type, which this file does not have.
            let bytes = if file.name.to_ascii_lowercase().ends_with(".vgz") {
                vgms_core::vgm::file::write_gzipped(file)
            } else {
                vgms_core::vgm::file::write(file)
            };
            return bytes.map_err(|e| e.to_string());
        }
        let song = self
            .dro
            .as_ref()
            .ok_or(crate::strings::EDITOR_NO_SONG_LOADED)?;
        io::write_song(song).map_err(|e| e.to_string())
    }

    /// Records where a save landed: the song takes the saved name, and the
    /// path (when the platform has one) becomes the target for the next Save.
    ///
    /// Returns `true` when the new name flips a VGM between `.vgm` and `.vgz`
    /// -- the serialised bytes predate the rename, so the caller must re-save
    /// to get the compression the name promises.
    pub fn record_saved(&mut self, name: String, path: Option<PathBuf>) -> bool {
        let is_vgz = name.to_ascii_lowercase().ends_with(".vgz");
        if self.vgm.is_some() {
            let was_vgz = {
                let file = self.vgm.as_mut().expect("just checked is_some");
                let was = file.name.to_ascii_lowercase().ends_with(".vgz");
                file.name = name;
                was
            };
            if path.is_some() {
                self.path = path;
            }
            // The projection and cached handle hold the old name; a rename does
            // not go through an edit, so refresh them here rather than leaving
            // `doc_source` to report the pre-Save-As name.
            self.refresh_vgm_views();
            return was_vgz != is_vgz;
        }
        let Some(song) = self.dro.as_mut() else {
            return false;
        };
        song.name = name;
        if path.is_some() {
            self.path = path;
        }
        // A DRO is never a VGZ, so renaming one never flips the compression that
        // the VGM branch above reports.
        false
    }

    /// Marks the current state as saved, clearing both halves of the dirty flag
    /// (the discard-changes prompts key off [`Self::is_dirty`]).
    pub fn mark_saved(&mut self) {
        self.saved_revision = Some(self.revision);
        self.metadata_dirty = false;
    }

    // -- editing -------------------------------------------------------------

    /// Deletes the selected instructions, then selects the row that slid into
    /// the first deleted slot. Returns whether anything was deleted.
    pub fn delete_selection(&mut self) -> bool {
        if self.vgm.is_some() {
            return self.delete_vgm_selection();
        }
        let Some(song) = self.dro.as_mut() else {
            return false;
        };
        if self.selection.is_empty() {
            return false;
        }
        let first_deleted = self
            .selection
            .first()
            .expect("the selection was just checked non-empty");
        let deleted: Vec<usize> = self.selection.iter().collect();
        let command = DeleteInstructions::new(deleted.iter().copied());
        self.undo.execute(Box::new(command), song);

        // The same rule the song's own loop point moved by, so a marked region
        // and the metadata it may have been applied to cannot drift apart.
        self.markers.after_delete(&deleted, song.len());
        self.selection.after_delete(first_deleted, song.len());
        self.analysis.invalidate();
        self.bump_revision();
        true
    }

    /// The VGM-held document's half of [`Self::optimize_vgm`].
    ///
    /// Goes out through whole-file bytes rather than editing in place, because
    /// the desktop route hands them to the vgmtools optimisers as a file (see
    /// `crate::optimize`). On native the result is verified by rendering before
    /// it is installed -- a shrink that changes what the file plays is kept back
    /// with its reason rather than applied (D-orw-4).
    ///
    /// Whatever route ran, it drops only what its per-chip rules call safe and
    /// drops nothing at all from a chip it has no rules for.
    fn optimize_vgm_document(
        &mut self,
        optimizer: vgms_core::config::OptimizerChoice,
        sample_roms: bool,
        dac_runs: bool,
    ) -> OptimizeVgmOutcome {
        let Some(file) = self.vgm.as_mut() else {
            return OptimizeVgmOutcome::NothingToDo;
        };
        let before_bytes = file.body.raw().len();
        let before_commands = file.len();

        let Ok(plain) = vgms_core::vgm::file::write(file) else {
            return OptimizeVgmOutcome::NothingToDo;
        };
        let accepted =
            match crate::optimize::optimized_editor(&plain, optimizer, sample_roms, dac_runs) {
                crate::optimize::EditorOptimize::Accepted(bytes) => bytes,
                crate::optimize::EditorOptimize::Nothing => return OptimizeVgmOutcome::NothingToDo,
                crate::optimize::EditorOptimize::Kept(reason) => {
                    return OptimizeVgmOutcome::KeptOriginal(reason);
                }
            };
        let Ok(mut edited) = vgms_core::vgm::file::read(&file.name, &accepted) else {
            return OptimizeVgmOutcome::NothingToDo;
        };
        edited.name = file.name.clone();

        let saved = before_bytes.saturating_sub(edited.body.raw().len());
        let removed = before_commands.saturating_sub(edited.len());

        let before = self.markers;
        self.vgm_undo
            .execute(Box::new(ReplaceVgm::new("Optimize VGM", edited)), file);
        self.selection.clear();
        self.reset_markers();
        self.record_vgm_markers(before);
        self.bump_revision();
        OptimizeVgmOutcome::Optimized { removed, saved }
    }

    /// The VGM-held document's half of [`Self::delete_selection`].
    ///
    /// The same shape, over the other target: the marked-region markers are not
    /// carried (that document has no loop region to mark yet), and the analysis
    /// cache is OPL-only, so neither is touched.
    fn delete_vgm_selection(&mut self) -> bool {
        let Some(file) = self.vgm.as_mut() else {
            return false;
        };
        if self.selection.is_empty() {
            return false;
        }
        let first_deleted = self
            .selection
            .first()
            .expect("the selection was just checked non-empty");
        let deleted: Vec<usize> = self.selection.iter().collect();
        let before = self.markers;
        self.vgm_undo
            .execute(Box::new(DeleteCommands::new(deleted.clone())), file);
        let len = file.len();
        // The same rule the file's own loop point moved by, so a marked region
        // and the metadata it may have been applied to cannot drift apart.
        self.markers.after_delete(&deleted, len);
        self.record_vgm_markers(before);
        self.selection.after_delete(first_deleted, len);
        self.bump_revision();
        true
    }

    /// Optimises the loaded VGM: strips redundant register writes and merges the
    /// delays left behind, undoably, and (on native) verifies the result renders
    /// identically before installing it.
    ///
    /// The stream is rebuilt wholesale (delay runs re-encode), so the selection
    /// is cleared and the loop markers are re-derived from the song's remapped
    /// loop metadata, exactly as a fresh load or conversion would.
    pub fn optimize_vgm(
        &mut self,
        optimizer: vgms_core::config::OptimizerChoice,
        sample_roms: bool,
        dac_runs: bool,
    ) -> OptimizeVgmOutcome {
        self.optimize_vgm_document(optimizer, sample_roms, dac_runs)
    }

    /// Crops the song to the marked region, deleting everything outside it.
    ///
    /// The kept region is prefixed with the writes that recreate the register
    /// state the stream had reached at its start, so it opens on the chip state
    /// it would have had mid-play rather than on a silent chip.
    ///
    /// Returns `(kept, restored)`: how many instructions survive, and how many of
    /// those the state prelude contributed. `None` when there is no song, or the
    /// markers still cover all of it -- there would be nothing to crop away.
    pub fn crop_to_markers(&mut self) -> Option<(usize, usize)> {
        // What survives and what the patch added are exactly what the shared
        // helper reports.
        self.replace_stream(CROP_DESCRIPTION, vgms_core::crop::crop_to_region)
    }

    /// Deletes the marked region, keeping everything outside it.
    ///
    /// The writes that carry the chip's register state across the cut are spliced
    /// in at the seam, so what follows still plays on the state it was written
    /// against -- including the "trim the intro" case, where the region starts at
    /// the very beginning and the patch is the whole state replay.
    ///
    /// Returns `(removed, bridged)`: how many instructions the region held, and
    /// how many the seam patch contributed. `None` on the same terms as
    /// [`Self::crop_to_markers`].
    pub fn delete_marked_region(&mut self) -> Option<(usize, usize)> {
        let removed = self.markers.end() - self.markers.start();
        let (_, bridged) =
            self.replace_stream("Delete Marked Region", vgms_core::crop::delete_region)?;
        Some((removed, bridged))
    }

    /// Runs a marked-region edit and installs its rebuilt stream undoably,
    /// returning `(new_len, patch_len)`.
    ///
    /// The stream is rebuilt wholesale (a state patch is spliced in, and the loop
    /// metadata remapped across it), so the selection is cleared and the markers
    /// re-derived from the song's own remapped loop, exactly as
    /// [`Self::optimize_vgm`] does.
    ///
    /// A region covering the whole song is declined for both edits: it marks
    /// nothing out, so neither has anything to do -- which is also the predicate
    /// the menu items enable on.
    fn replace_stream(
        &mut self,
        description: &'static str,
        edit: fn(&DroSong, usize, usize) -> Option<CropOutcome>,
    ) -> Option<(usize, usize)> {
        if self.vgm.is_some() {
            return self.replace_vgm_stream(description);
        }
        let (start, end) = (self.markers.start(), self.markers.end());
        let song = self.dro.as_mut()?;
        if self.markers.is_full(song.len()) {
            return None;
        }
        let outcome = edit(song, start, end)?;
        let stats = (outcome.len(), outcome.patch_len);
        self.undo
            .execute(Box::new(ReplaceStream::new(description, outcome)), song);
        self.markers = RangeMarkers::from_song(song);
        self.selection.clear();
        self.analysis.invalidate();
        self.bump_revision();
        Some(stats)
    }

    /// The same marked-region edit against a document held as a VGM.
    ///
    /// One implementation of each edit serves both: `vgms_core` does the work
    /// against the file's own stream, and the only thing that differs here is
    /// which undo stack the before-and-after pair lands on.
    fn replace_vgm_stream(&mut self, description: &'static str) -> Option<(usize, usize)> {
        let (start, end) = (self.markers.start(), self.markers.end());
        let file = self.vgm.as_mut()?;
        if self.markers.is_full(file.len()) {
            return None;
        }
        let mut edited = file.clone();
        let report = match description {
            CROP_DESCRIPTION => edited.crop_to_region(start, end),
            _ => edited.delete_region(start, end),
        }?;
        let stats = (edited.len(), report.restored);
        let before = self.markers;
        self.vgm_undo
            .execute(Box::new(ReplaceVgm::new(description, edited)), file);
        self.reset_markers();
        self.record_vgm_markers(before);
        self.selection.clear();
        self.bump_revision();
        Some(stats)
    }

    /// Where the loaded VGM's header disagrees with its own command stream.
    ///
    /// Empty for a DRO (whose header is a different shape) and for the
    /// overwhelming majority of VGMs.
    #[must_use]
    pub fn audit_header(&self) -> Vec<vgms_core::vgm::HeaderFinding> {
        self.vgm
            .as_ref()
            .map(vgms_core::vgm::audit::audit)
            .unwrap_or_default()
    }

    /// Corrects what [`Self::audit_header`] found, returning how many fields
    /// changed. Marks the document dirty; the user still has to save.
    ///
    /// Not undoable, and deliberately so: it is a metadata edit like the GD3
    /// and loop dialogs, tracked by the same dirty flag rather than the
    /// instruction-stream history.
    pub fn fix_header(&mut self) -> usize {
        let Some(file) = self.vgm.as_mut() else {
            return 0;
        };
        let fixed = vgms_core::vgm::audit::fix(file).len();
        if fixed > 0 {
            self.metadata_dirty = true;
            self.bump_revision();
        }
        fixed
    }

    /// Reverts the last edit, returning its description for the status bar,
    /// or `None` when there is nothing to undo. Selection is left alone (its
    /// indices may now point at different rows), except that rows past the new
    /// end are dropped -- nonexistent rows cannot stay selected.
    pub fn undo(&mut self) -> Option<String> {
        if let Some(file) = self.vgm.as_mut() {
            let description = self.vgm_undo.undo(file)?.to_owned();
            let len = file.len();
            self.selection.truncate_to(len);
            // The step just undone is the one the stack now stands at.
            let step = self.vgm_markers.get(self.vgm_undo.applied()).copied();
            self.restore_markers(step.flatten().map(|(before, after)| (after, before)), len);
            self.bump_revision();
            return Some(description);
        }
        let song = self.dro.as_mut()?;
        let description = self.undo.undo(song)?.to_owned();
        self.selection.truncate_to(song.len());
        self.markers.clamp_to(song.len());
        self.analysis.invalidate();
        self.bump_revision();
        Some(description)
    }

    /// Records the loop markers around the VGM command just executed:
    /// `before` as they were, and the current ones as the edit left them.
    /// Call once per `vgm_undo.execute`, after the markers have been moved.
    fn record_vgm_markers(&mut self, before: RangeMarkers) {
        let step = self.vgm_undo.applied().saturating_sub(1);
        // A redo tail the execute discarded goes; a history reset since the
        // last record leaves steps with nothing known about them.
        self.vgm_markers.truncate(step);
        self.vgm_markers.resize(step, None);
        self.vgm_markers.push(Some((before, self.markers)));
    }

    /// After an undo or redo: `step` is the markers the edit (or its undo)
    /// left, and the ones to go back to. They go back when nobody has moved
    /// them since; otherwise they are only kept inside the song's `len` rows.
    fn restore_markers(&mut self, step: Option<(RangeMarkers, RangeMarkers)>, len: usize) {
        match step {
            Some((left, back)) if self.markers == left => self.markers = back,
            _ => self.markers.clamp_to(len),
        }
    }

    /// Re-applies the last undone edit.
    pub fn redo(&mut self) -> Option<String> {
        if let Some(file) = self.vgm.as_mut() {
            let description = self.vgm_undo.redo(file)?.to_owned();
            let len = file.len();
            self.selection.truncate_to(len);
            let step = self.vgm_undo.applied().checked_sub(1);
            let step = step.and_then(|step| self.vgm_markers.get(step).copied());
            self.restore_markers(step.flatten(), len);
            self.bump_revision();
            return Some(description);
        }
        let song = self.dro.as_mut()?;
        let description = self.undo.redo(song)?.to_owned();
        self.selection.truncate_to(song.len());
        self.markers.clamp_to(song.len());
        self.analysis.invalidate();
        self.bump_revision();
        Some(description)
    }

    /// Applies the DRO Info dialog's header edit, undoably.
    pub fn update_header(&mut self, opl_type: OplType, ms_length: u32) {
        let Some(song) = self.dro.as_mut() else {
            return;
        };
        self.undo
            .execute(Box::new(UpdateHeader::new(opl_type, ms_length)), song);
        // The waveform and the audio snapshot re-key on the revision.
        self.bump_revision();
    }

    /// Replaces the DRO song with its VGM conversion. Not undoable: the
    /// history is wiped.
    ///
    /// The result is a VGM like any other -- [`dro_to_vgm`](convert::dro_to_vgm)
    /// builds a real `VgmFile` directly -- so it drops into the VGM slot and the
    /// DRO slot keeps holding only DROs.
    ///
    /// # Errors
    /// If no song is loaded, it is already a VGM, or the conversion fails.
    pub fn convert_to_vgm(&mut self) -> Result<(), String> {
        let song = self
            .dro
            .as_ref()
            .ok_or(crate::strings::EDITOR_NO_SONG_LOADED)?;
        let file = convert::dro_to_vgm(song).map_err(|e| e.to_string())?;

        // No path: the converted song has no file yet, so Save falls through to
        // Save As rather than writing VGM bytes over the original `.dro`.
        self.load_vgm(file, None);
        Ok(())
    }

    /// Replaces the DRO v2 song with its v1 conversion. Not undoable: the
    /// history is wiped, as [`Self::convert_to_vgm`] does.
    ///
    /// The song is renamed `<stem>_1.<ext>`, matching `vgmstudio convert`'s output
    /// name -- so a following Save As cannot silently overwrite the v2 original.
    ///
    /// # Errors
    /// If no song is loaded, or it is not a DRO v2.
    pub fn convert_to_dro1(&mut self) -> Result<(), String> {
        let song = self
            .dro
            .as_ref()
            .ok_or(crate::strings::EDITOR_NO_SONG_LOADED)?;
        let mut converted = convert::dro2_to_dro1(song).map_err(|e| e.to_string())?;
        converted.name = convert::dro1_default_name(&converted.name);
        // v1 re-encodes the stream (bank switches, escapes), so a marked region
        // no longer means what it did.
        self.markers = RangeMarkers::from_song(&converted);
        self.dro = Some(converted);
        self.path = None;
        self.undo.reset();
        self.selection.clear();
        self.analysis.invalidate();
        self.bump_revision();
        self.saved_revision = Some(self.revision);
        self.metadata_dirty = false;
        Ok(())
    }

    /// Applies the GD3 tag editor's Save. Not undoable. Ignored unless the song
    /// is a VGM.
    pub fn set_gd3_tag(&mut self, tag: vgms_core::Gd3Tag) {
        // Only a real change dirties the song: the dialog's Save fires whether or
        // not anything was typed, and prompting to discard nothing is noise.
        let Some(file) = self
            .vgm
            .as_mut()
            .filter(|file| file.tag.as_ref() != Some(&tag))
        else {
            return;
        };
        file.tag = Some(tag);
        // Not a revision bump: a tag changes nothing the audio or the waveform
        // is rendered from, and bumping would reload both.
        self.refresh_vgm_views();
        self.metadata_dirty = true;
    }

    /// Applies the edited VGM header fields, and restamps the file as `version`
    /// (`None` keeps its own). Not undoable. The outcome says what the caller
    /// should surface rather than let pass silently.
    ///
    /// An out-of-range loop point (for the *current* song, possibly shortened
    /// since the dialog opened) is dropped rather than stored: the VGM writer
    /// panics on a loop point past the end.
    ///
    /// A loop count or volume modifier the target version predates is cleared
    /// (`version::LOOP_BASE_SINCE` and friends) -- the dialog disables those
    /// fields, and this is the backstop. A field the version allows but the
    /// header has no slot for (its data starts before `0x80`) gets one: the
    /// header grows, through the same verified [`vgms_core::vgm::version::retarget`]
    /// a version change goes through. If that is refused the version and those
    /// fields stay as they were and the outcome says why; the loop point still
    /// lands.
    pub fn set_vgm_metadata(
        &mut self,
        version: Option<u32>,
        loop_point: Option<usize>,
        loop_end: Option<usize>,
        loop_base: u8,
        loop_modifier: u8,
        volume_modifier: u8,
    ) -> VgmMetadataOutcome {
        use vgms_core::vgm::version::{
            LOOP_BASE_SINCE, LOOP_MODIFIER_SINCE, VOLUME_MODIFIER_SINCE, retarget,
        };

        let mut outcome = VgmMetadataOutcome::default();
        let Some(file) = self.vgm.as_mut() else {
            return outcome;
        };
        let from = file.header.version();
        let to = version.unwrap_or(from);
        let allowed = |value: u8, since: u32| if to >= since { value } else { 0 };
        let loop_base = allowed(loop_base, LOOP_BASE_SINCE);
        let loop_modifier = allowed(loop_modifier, LOOP_MODIFIER_SINCE);
        let volume_modifier = allowed(volume_modifier, VOLUME_MODIFIER_SINCE);

        // What the header holds now, against what it holds after. The setters
        // report whether the header had *room* for the field, not whether the
        // value moved, so the comparison has to be made here.
        let fields = |file: &VgmFile| {
            (
                file.header.version(),
                file.loop_index(),
                file.loop_end_index(),
                file.header.loop_base(),
                file.header.loop_modifier(),
                file.header.volume_modifier(),
            )
        };
        let before = fields(file);
        let start_before = file.header.data_start();

        let needs_room = (volume_modifier != 0 && !file.header.has_volume_modifier_slot())
            || ((loop_base, loop_modifier) != (0, 0) && !file.header.has_loop_count_slots());
        if to != from || needs_room {
            // The counts go in before the rewrite as well as after: a lower
            // target must not still hold a field it predates when `retarget`
            // checks, and a slot that is missing now exists after.
            let mut next = VgmFile::clone(file);
            next.header.set_loop_counts(loop_base, loop_modifier);
            next.header.set_volume_modifier(volume_modifier);
            match retarget(&next, to) {
                Ok(mut retargeted) => {
                    retargeted.header.set_loop_counts(loop_base, loop_modifier);
                    retargeted.header.set_volume_modifier(volume_modifier);
                    // The stream is untouched (the rewrite checks it), so rows,
                    // markers and selection all still line up.
                    *file = retargeted;
                }
                Err(error) => outcome.refused = Some(error.to_string()),
            }
        } else {
            file.header.set_loop_counts(loop_base, loop_modifier);
            file.header.set_volume_modifier(volume_modifier);
        }

        let len = file.len();
        let clamped = loop_point.filter(|&index| index < len);
        outcome.loop_dropped = clamped != loop_point;
        let clamped_end = clamped
            .and_then(|start| loop_end.filter(|&end| end <= len && end > start && end < len));
        file.set_loop_rows(clamped, clamped_end);

        if file.header.version() != from {
            outcome.version_changed_from = Some(vgms_core::vgm::header::format_version(from));
        }
        let changed = fields(file) != before || file.header.data_start() != start_before;
        self.markers = RangeMarkers::from_vgm(file);
        self.refresh_vgm_views();
        self.metadata_dirty |= changed;
        outcome
    }

    /// Writes the marked region into the song's VGM loop fields.
    ///
    /// Not undoable, matching the other metadata edits. Returns
    /// `false` for a DRO, which has nowhere to put a loop -- the caller turns
    /// that into the "convert to VGM first" message.
    ///
    /// A region covering the whole song still writes a loop: `0..len` is a
    /// perfectly ordinary "loop the lot". The end is stored only when it stops
    /// short of the tail, since `None` already means "to the end" and keeping it
    /// that way is what lets a later trim widen the loop with the song.
    pub fn apply_loop_to_metadata(&mut self) -> bool {
        let Some(file) = self.vgm.as_mut() else {
            return false;
        };
        let len = file.len();
        let (start, end) = (self.markers.start(), self.markers.end());
        let before = (file.loop_index(), file.loop_end_index());
        file.set_loop_rows(Some(start), (end < len).then_some(end));
        self.metadata_dirty |= before != (file.loop_index(), file.loop_end_index());
        // The markers follow what was actually stored, which is not always what
        // was asked for: a header holds the loop's *length in samples*, so an
        // end sharing its instant with the rows before it comes back as the
        // first of them. Leaving the markers where the user put them would leave
        // the "unapplied" cue lit on a loop that just was.
        self.reset_markers();
        self.refresh_vgm_views();
        true
    }

    /// Whether the marked region differs from what the song's metadata records,
    /// i.e. whether applying it would change anything. Drives the unsaved cue on
    /// the waveform markers. Always `false` for a DRO, which stores no loop.
    #[must_use]
    pub fn loop_markers_are_unapplied(&self) -> bool {
        let Some(file) = self.vgm.as_ref() else {
            return false;
        };
        let stored_end = file.loop_end_index().unwrap_or(file.len());
        file.loop_index() != Some(self.markers.start()) || stored_end != self.markers.end()
    }

    // -- queries -------------------------------------------------------------

    /// Find Register / delay navigation: the next match strictly after (or
    /// before) the highest selected row, starting from the top when nothing is
    /// selected.
    #[must_use]
    pub fn find_next(&self, target: FindTarget, look_backwards: bool) -> Option<usize> {
        let song = self.dro_song()?;
        let start = self.selection.last().unwrap_or(0);
        song.find_next_instruction(start, target, look_backwards)
    }

    /// The multichip counterpart: the next command matching `target` in the
    /// VGM stream, for a document with no OPL reading. `None` when the document
    /// is not a walkable VGM.
    #[must_use]
    pub fn find_next_vgm(
        &self,
        target: vgms_core::vgm::VgmFindTarget,
        look_backwards: bool,
    ) -> Option<usize> {
        let stream = self.vgm.as_ref()?.stream()?;
        let start = self.selection.last().unwrap_or(0);
        stream.find_next(start, target, look_backwards)
    }

    /// The Bank and Description columns for one table row.
    ///
    /// The two arms are the same call; they are written out because each has to
    /// borrow a different field alongside the cache, and `dro_song()` borrows the
    /// whole editor.
    fn row_analysis(&mut self, index: usize) -> Option<RowAnalysis> {
        if let Some(song) = self.dro.as_ref() {
            return self.analysis.row(song, index);
        }
        // An OPL VGM's rows are analysed straight from its command stream, not a
        // projected `DroSong`. This arm is only reached for an OPL VGM -- a non-OPL
        // VGM takes the chip-row path in `row_cells`, and a DRO returned above.
        let stream = self.vgm.as_ref()?.stream()?;
        self.analysis.row_vgm(stream, index)
    }

    /// Whether the table shows chip-named rows rather than OPL ones.
    ///
    /// The question is not which slot holds the document -- every VGM is held
    /// as one -- but whether it has an OPL stream to name registers from. A
    /// VGM for chips there is no OPL reading of gets rows named by the chip
    /// each command writes to; an OPL VGM keeps the OPL bank/register rows,
    /// analysed straight from its stream ([`Self::row_analysis`]).
    fn shows_chip_rows(&self) -> bool {
        self.vgm.as_ref().is_some_and(|file| !file.is_opl())
    }

    /// The widest chip label the table's second column must fit, or `None` when
    /// the document shows OPL bank rows (a bank index needs no such sizing, so
    /// the column keeps its narrow default).
    #[must_use]
    pub fn widest_chip_label(&self) -> Option<String> {
        if !self.shows_chip_rows() {
            return None;
        }
        self.vgm.as_ref()?.widest_chip_label()
    }

    /// The foldable category of instruction `index`: a delay, a DAC write, or
    /// `None` for a register write (or anything else that never folds).
    fn fold_kind(&self, index: usize) -> Option<FoldKind> {
        if let Some(file) = self.vgm.as_ref() {
            return match file.stream()?.get(index)? {
                VgmCommand::Wait(_) => Some(FoldKind::Wait),
                VgmCommand::DacWrite { .. } => Some(FoldKind::Dac),
                _ => None,
            };
        }
        match self.dro.as_ref()?.instruction(index)? {
            Instruction::DelayMs { .. } | Instruction::DelaySamples { .. } => Some(FoldKind::Wait),
            _ => None,
        }
    }

    /// Rebuilds the folding view when a document change has left it stale. Cheap
    /// to call every frame: it only walks the stream when the row count differs
    /// from the last build.
    pub(crate) fn ensure_folds(&mut self) {
        let len = self.len();
        if !self.fold.is_current_for(len) {
            self.fold = FoldMap::build(len, |index| self.fold_kind(index));
        }
    }

    /// How many rows the table draws (folded runs count as one, or one plus their
    /// length when expanded). Call [`Self::ensure_folds`] first.
    #[must_use]
    pub(crate) fn visible_len(&self) -> usize {
        self.fold.visible_len()
    }

    /// What visible row `visible` shows -- an instruction or a fold summary.
    #[must_use]
    pub(crate) fn visible_row(&self, visible: usize) -> Option<VisibleRow> {
        self.fold.row_at(visible)
    }

    /// The visible row that shows instruction `index` (its own row, or the
    /// summary of the collapsed fold hiding it), for scrolling it into view.
    #[must_use]
    pub(crate) fn visible_of(&self, index: usize) -> usize {
        self.fold.visible_of(index)
    }

    /// Toggles the fold whose summary is at visible row `visible`.
    pub(crate) fn toggle_fold(&mut self, visible: usize) {
        self.fold.toggle(visible);
    }

    /// Expands the fold hiding instruction `index`, so a jump to it lands on a
    /// visible row rather than on the summary that was covering it.
    pub(crate) fn reveal(&mut self, index: usize) {
        self.fold.reveal(index);
    }

    /// What the instruction table's five columns are called for the loaded
    /// document. Only the second differs: an OPL song's rows have a bank, and
    /// rows for other chips name the chip they write to.
    #[must_use]
    pub fn column_titles(&self) -> [&'static str; 5] {
        let second = if self.shows_chip_rows() {
            "Chip"
        } else {
            "Bank"
        };
        ["Pos.", second, "Reg.", "Value", "Description"]
    }

    /// [`Self::row_cells`] for tests, which have only a shared reference.
    #[cfg(test)]
    #[must_use]
    pub fn row_cells_for_test(&self, index: usize) -> RowCells {
        let mut clone_free = RowCells {
            position: format!("{index:#06X}"),
            ..RowCells::default()
        };
        if let Some(stream) = self.vgm.as_ref().and_then(VgmFile::stream) {
            clone_free.description = stream.describe(index);
        }
        clone_free
    }

    /// The cells of row `index`, whichever kind of document is loaded.
    ///
    /// The table asks for these rather than reaching into a `DroSong`, so it does
    /// not have to know which kind it is drawing.
    #[must_use]
    pub fn row_cells(&mut self, index: usize) -> RowCells {
        let position = format!("{index:#06X}");
        if self.shows_chip_rows() {
            // `stream` borrows `self.vgm`, the analyser borrows `self.analysis`
            // -- disjoint fields, so both live at once without cloning the
            // stream.
            let Some(stream) = self.vgm.as_ref().and_then(VgmFile::stream) else {
                return RowCells {
                    position,
                    ..RowCells::default()
                };
            };
            let (chip, register, value, hover) = match stream.get(index) {
                Some(VgmCommand::Write { target, addr, data }) => (
                    target.label(),
                    format!("{addr:#06X}"),
                    format!("{data:#04X}"),
                    register_hover(target.kind, target.port, addr),
                ),
                _ => (String::new(), String::new(), String::new(), String::new()),
            };
            // A documented chip gets the changed-field description; anything
            // else keeps the generic one-liner.
            let description = self
                .analysis
                .chip_row(stream, index)
                .unwrap_or_else(|| stream.describe(index));
            return RowCells {
                position,
                bank: chip,
                register,
                value,
                description,
                hover,
            };
        }

        let analysis = self.row_analysis(index);
        // The OPL instruction at this row: a DRO decodes its own; an OPL VGM
        // decodes the command straight from its stream (the same projection the
        // analyser walks). Both feed the identical display helpers, so a row reads
        // the same however the document is held -- there is no projected `DroSong`.
        let instruction = if let Some(song) = self.dro.as_ref() {
            song.instruction(index)
        } else {
            self.vgm
                .as_ref()
                .and_then(VgmFile::opl)
                .and_then(|opl| opl.instruction(index))
        };
        let Some(instruction) = instruction else {
            return RowCells {
                position,
                ..RowCells::default()
            };
        };
        RowCells {
            position,
            bank: analysis
                .as_ref()
                .map_or_else(String::new, |a| a.bank.index().to_string()),
            register: instruction.register_display(),
            value: instruction.value_display(),
            description: analysis.map_or_else(String::new, |a| a.description.into_owned()),
            hover: instruction.description().to_owned(),
        }
    }

    // Only one document is ever loaded, so exactly one of the two histories can
    // be non-empty -- the VGM-held one is consulted first, and answers `false`
    // for an OPL song because it was reset when that song loaded.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        if self.vgm.is_some() {
            return self.vgm_undo.can_undo();
        }
        self.undo.can_undo()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        if self.vgm.is_some() {
            return self.vgm_undo.can_redo();
        }
        self.undo.can_redo()
    }

    #[must_use]
    pub fn undo_description(&self) -> Option<&str> {
        if self.vgm.is_some() {
            return self.vgm_undo.undo_description();
        }
        self.undo.undo_description()
    }

    #[must_use]
    pub fn redo_description(&self) -> Option<&str> {
        if self.vgm.is_some() {
            return self.vgm_undo.redo_description();
        }
        self.undo.redo_description()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selection::ClickModifiers;
    use crate::test_song::{bogus_leading_delay_song, dro_song_v2, folding_vgm, tone_song};

    fn picked(song: &DroSong) -> PickedFile {
        PickedFile {
            name: song.name.clone(),
            path: Some(PathBuf::from(format!("C:/songs/{}", song.name))),
            bytes: io::write_song(song).unwrap(),
        }
    }

    fn loaded(song: &DroSong) -> (Editor, LoadReport) {
        let mut editor = Editor::new();
        let report = editor.load(picked(song)).unwrap();
        (editor, report)
    }

    /// The VGM counterpart of [`loaded`]: serialise a `VgmFile` and open it, so a
    /// converted DRO takes the same load path a real `.vgm` does.
    fn loaded_vgm(file: &VgmFile) -> (Editor, LoadReport) {
        let picked = PickedFile {
            name: file.name.clone(),
            path: Some(PathBuf::from(format!("C:/songs/{}", file.name))),
            bytes: vgms_core::vgm::file::write(file).unwrap(),
        };
        let mut editor = Editor::new();
        let report = editor.load(picked).unwrap();
        (editor, report)
    }

    /// A run of same-kind commands folds to a summary row in the table, and
    /// clicking it (via `toggle_fold`) reveals the run again -- the whole point
    /// of the feature, exercised through the editor the way the table drives it.
    #[test]
    fn a_run_of_waits_folds_into_a_summary_row() {
        let (mut editor, _) = loaded_vgm(&folding_vgm());
        editor.ensure_folds();
        let len = editor.len();
        assert!(
            editor.visible_len() < len,
            "the wait run collapses the table"
        );

        let (visible, summary) = (0..editor.visible_len())
            .find_map(|row| match editor.visible_row(row) {
                Some(VisibleRow::Summary(summary)) => Some((row, summary)),
                _ => None,
            })
            .expect("a fold summary row");
        assert_eq!(summary.len, 6, "the six waits fold together");
        assert_eq!(summary.start, 2, "the run starts after the two writes");
        assert!(!summary.expanded, "runs collapse by default");

        // Expanding shows the six waits under the summary.
        let collapsed = editor.visible_len();
        editor.toggle_fold(visible);
        assert_eq!(editor.visible_len(), collapsed + 6, "the run reappears");
    }

    #[test]
    fn loading_a_clean_dro_reports_nothing() {
        let (editor, report) = loaded(&dro_song_v2());
        assert_eq!(report, LoadReport::default());
        assert_eq!(editor.len(), 14);
        assert!(editor.path.is_some());
        assert!(!editor.can_undo());
    }

    #[test]
    fn a_bogus_leading_delay_is_trimmed_and_both_warnings_fire() {
        let (editor, report) = loaded(&bogus_leading_delay_song());
        assert!(report.auto_trimmed);
        assert!(report.delay_mismatch, "999 in the header, 200 measured");
        // The delay is gone, and the trim is not undoable.
        let song = editor.dro_song().unwrap();
        assert_eq!(song.len(), 2);
        assert!(!song.instruction(0).unwrap().is_delay());
        assert!(!editor.can_undo());
    }

    #[test]
    fn the_mismatch_check_runs_after_the_trim() {
        // A header honest about the full 300 ms: deleting the 100 ms leading
        // delay also subtracts it from the header, so post-trim they agree --
        // the mismatch check must run *after* the trim to see that.
        let mut source = bogus_leading_delay_song();
        source.ms_length = 300;
        let (editor, report) = loaded(&source);
        assert!(report.auto_trimmed);
        assert!(!report.delay_mismatch);
        assert_eq!(editor.dro_song().unwrap().ms_length, 200);
    }

    #[test]
    fn vgm_songs_are_never_auto_trimmed() {
        // A VGM opening on a sample delay must load untouched (auto-trim is
        // DRO-only). Convert the bogus-delay song directly, so its leading
        // delay survives into the VGM. The song is OPL3-typed, so the
        // conversion opens with the two zero-delay reset pre-writes (0x105,
        // 0x104); the bogus delay sits right after them.
        const DELAY_AT: usize = 2;
        let vgm = convert::dro_to_vgm(&bogus_leading_delay_song()).unwrap();
        assert!(vgm.opl().unwrap().instruction(DELAY_AT).unwrap().is_delay());

        let (editor, report) = loaded_vgm(&vgm);
        assert_eq!(report, LoadReport::default());
        assert_eq!(editor.len(), vgm.len());
        assert!(
            editor
                .vgm()
                .unwrap()
                .opl()
                .unwrap()
                .instruction(DELAY_AT)
                .unwrap()
                .is_delay()
        );
    }

    #[test]
    fn a_failed_load_keeps_the_current_song() {
        let (mut editor, _) = loaded(&dro_song_v2());
        let error = editor
            .load(PickedFile {
                name: "junk.dro".to_owned(),
                path: None,
                bytes: vec![0; 4],
            })
            .unwrap_err();
        assert!(
            matches!(error, LoadFailure::Unreadable(message) if !message.is_empty()),
            "junk is unreadable, not a VGM for other chips"
        );
        assert_eq!(editor.len(), 14, "the old song survives a failed load");
        assert!(editor.path.is_some());
    }

    /// A file *named* `.vgm` whose bytes are not a VGM is Unreadable, never a
    /// held document. This pins the invariant mg-1b's edit rests on: there is no
    /// VGM fallback below `file::read`, so a `.vgm` name cannot smuggle a file
    /// past it into the (DRO-only) reader and back out as a document.
    #[test]
    fn a_dot_vgm_that_is_not_a_vgm_is_unreadable_not_held() {
        let (mut editor, _) = loaded(&dro_song_v2());
        let error = editor
            .load(PickedFile {
                name: "broken.vgm".to_owned(),
                path: Some(PathBuf::from("C:/rips/broken.vgm")),
                bytes: vec![0u8; 8],
            })
            .unwrap_err();
        assert!(
            matches!(error, LoadFailure::Unreadable(message) if !message.is_empty()),
            "a malformed .vgm is unreadable, not held"
        );
        assert!(editor.vgm().is_none(), "and is never held as a VGM");
        assert_eq!(editor.len(), 14, "the old song survives");
    }

    /// A VGM whose chips are not OPL is not a broken file. It opens like any
    /// other VGM -- it just has no OPL stream to project, which is what makes
    /// the OPL-only features absent for it.
    #[test]
    fn a_vgm_for_other_chips_opens_as_a_vgm() {
        let (mut editor, _) = loaded(&dro_song_v2());
        editor
            .load(PickedFile {
                name: "sonic.vgm".to_owned(),
                path: Some(PathBuf::from("C:/rips/Sonic/sonic.vgm")),
                bytes: mega_drive_vgm(),
            })
            .expect("it opens");

        assert_eq!(editor.vgm().expect("held as a VGM").chip_list(), "YM2612");
        assert!(editor.dro_song().is_none(), "and has no OPL projection");
        assert!(!editor.capabilities().playable);
        assert_eq!(editor.path, Some(PathBuf::from("C:/rips/Sonic/sonic.vgm")));
    }

    /// An OPL VGM is held only as a VGM: there is no projected `DroSong` behind it
    /// any more (`dro_song()` is `None`), yet it is playable and analysed straight
    /// from its own stream -- exactly the path any other VGM takes.
    #[test]
    fn an_opl_vgm_is_held_as_a_vgm_with_no_projection() {
        let vgm = convert::dro_to_vgm(&dro_song_v2()).unwrap();
        let (editor, _) = loaded_vgm(&vgm);

        assert!(editor.vgm().is_some(), "the file itself is the document");
        assert!(
            editor.dro_song().is_none(),
            "and there is no projected Song"
        );
        assert!(editor.vgm().unwrap().is_opl(), "but it is an OPL VGM");
        assert!(editor.capabilities().playable);
    }

    /// An OPL VGM's rows are analysed straight from its command stream (k-3), so
    /// the table still shows OPL bank/register descriptions rather than chip rows,
    /// and every column agrees with the analyser reading the file's projection.
    #[test]
    fn an_opl_vgm_analyses_its_rows_from_the_stream() {
        let vgm = convert::dro_to_vgm(&dro_song_v2()).unwrap();
        let (mut editor, _) = loaded_vgm(&vgm);
        assert_eq!(editor.column_titles()[1], "Bank", "OPL rows, not chip rows");

        // The oracle: the analyser reading the file's own command stream (k-3's
        // `row_vgm`). Every row's Bank and Description column the editor paints
        // must match what the analyser produces for the same row -- two different
        // rendering paths over the one decoded instruction.
        let reference: Vec<_> = {
            let file = editor.vgm().expect("held as a VGM");
            let stream = file.stream().expect("an OPL VGM has a stream");
            let mut analyzer = vgms_core::RegisterAnalyzer::new();
            (0..stream.len())
                .map(|index| analyzer.row_vgm(stream, index).expect("row in range"))
                .collect()
        };
        assert_eq!(reference.len(), editor.len());
        for (index, expected) in reference.iter().enumerate() {
            let cells = editor.row_cells(index);
            assert_eq!(
                cells.bank,
                expected.bank.index().to_string(),
                "row {index} bank"
            );
            assert_eq!(
                cells.description, &*expected.description,
                "row {index} desc"
            );
        }
    }

    /// The point of the cache: `doc_source`/`vgm_arc` hand out the same file
    /// across calls (no clone per call), and a fresh one once an edit rebuilds
    /// the views -- so a background job can never read one edit behind.
    #[test]
    fn the_cached_doc_source_is_shared_and_rebuilt_on_an_edit() {
        let vgm = convert::dro_to_vgm(&dro_song_v2()).unwrap();
        let (mut editor, _) = loaded_vgm(&vgm);

        let first = editor.vgm_arc().expect("a VGM is loaded");
        assert!(
            Arc::ptr_eq(&first, &editor.vgm_arc().unwrap()),
            "two reads share the cached file, not a fresh clone each"
        );

        editor.selection.select_only(0);
        assert!(editor.delete_selection());
        assert!(
            !Arc::ptr_eq(&first, &editor.vgm_arc().unwrap()),
            "an edit rebuilds the cache"
        );
    }

    /// A Save As renames the file without going through an edit, so
    /// `record_saved` must refresh the cached views itself or `doc_source` would
    /// keep reporting the pre-rename name.
    #[test]
    fn a_rename_reaches_the_cached_doc_source() {
        let vgm = convert::dro_to_vgm(&dro_song_v2()).unwrap();
        let (mut editor, _) = loaded_vgm(&vgm);
        editor.record_saved("renamed.vgm".to_owned(), None);
        assert_eq!(editor.doc_source().unwrap().name(), "renamed.vgm");
        assert_eq!(editor.vgm_arc().unwrap().name, "renamed.vgm");
    }

    /// A documented chip's rows get the changed-field description and the
    /// register's full meaning on hover; a command with nothing documented
    /// keeps the generic one-liner and an empty hover.
    #[test]
    fn documented_chip_rows_describe_their_fields() {
        let (mut editor, _) = loaded(&dro_song_v2());
        editor
            .load(PickedFile {
                name: "md.vgm".to_owned(),
                path: None,
                bytes: mega_drive_vgm(),
            })
            .expect("it opens");

        // Row 0: YM2612 0x28 key on -- a first write, so every field counts.
        let key_on = editor.row_cells(0);
        assert_eq!(key_on.bank, "YM2612");
        assert_eq!(key_on.description, "Operator on/off mask / Channel");
        assert!(
            key_on.hover.contains("Key on/off"),
            "the register's full meaning on hover: {:?}",
            key_on.hover
        );

        // Row 1: the DAC write is not a register write, so it keeps the
        // generic one-liner (now "delay"-worded) and has nothing to hover.
        let dac = editor.row_cells(1);
        assert!(dac.description.contains("DAC"), "{}", dac.description);
        assert!(dac.hover.is_empty(), "nothing documented to hover");
    }

    /// The Save As suggestion reads the document's own name for either kind of
    /// document -- including a VGM whose chips are not OPL and has no projection.
    #[test]
    fn document_name_names_either_kind_of_document() {
        let mut editor = Editor::new();
        assert_eq!(editor.document_name(), None, "nothing open");

        let (editor_dro, _) = loaded(&dro_song_v2());
        assert_eq!(
            editor_dro.document_name(),
            Some(dro_song_v2().name.as_str())
        );

        editor
            .load(PickedFile {
                name: "md.vgm".to_owned(),
                path: None,
                bytes: mega_drive_vgm(),
            })
            .expect("it opens");
        assert!(
            editor.dro_song().is_none(),
            "no OPL projection to fall back on"
        );
        assert_eq!(editor.document_name(), Some("md.vgm"));
    }

    /// A minimal YM2612 VGM whose body the OPL command table cannot even size.
    fn mega_drive_vgm() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(b"Vgm ");
        bytes[0x08..0x0C].copy_from_slice(&0x161u32.to_le_bytes());
        bytes[0x34..0x38].copy_from_slice(&(0x100u32 - 0x34).to_le_bytes());
        bytes[0x2C..0x30].copy_from_slice(&7_670_454u32.to_le_bytes());
        bytes[0x18..0x1C].copy_from_slice(&44_100u32.to_le_bytes());
        bytes.extend_from_slice(&[0x52, 0x28, 0xF0, 0x80, 0x66]);
        let eof = bytes.len();
        bytes[0x04..0x08].copy_from_slice(&((eof - 4) as u32).to_le_bytes());
        bytes
    }

    #[test]
    fn deleting_the_selection_reselects_and_bumps_the_revision() {
        let (mut editor, _) = loaded(&dro_song_v2());
        let before = editor.revision();
        editor.selection.click(1, ClickModifiers::default());
        editor.selection.click(
            3,
            ClickModifiers {
                toggle: true,
                extend: false,
            },
        );

        assert!(editor.delete_selection());
        assert_eq!(editor.len(), 12);
        assert_eq!(editor.selection.iter().collect::<Vec<_>>(), [1]);
        assert!(editor.revision() > before);
        assert!(editor.can_undo());
        assert_eq!(editor.undo_description(), Some("Delete Instruction(s)"));
    }

    #[test]
    fn instruments_are_read_once_per_revision() {
        let (mut editor, _) = loaded(&tone_song());
        let options = ExtractOptions::default();
        let first = editor
            .instruments(options)
            .expect("a DRO is an OPL document");
        assert_eq!(first.patches.len(), 1);
        assert_eq!(first.notes.len(), 1);
        // Asking again hands back the same set, not a second walk.
        let again = editor.instruments(options).unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        // Different options are a different question.
        let merged = editor
            .instruments(ExtractOptions {
                merge_modulator_level: true,
            })
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &merged));

        // An edit to the stream makes the cached set stale.
        editor.selection.select_only(0);
        assert!(editor.delete_selection());
        let after = editor.instruments(options).unwrap();
        assert!(!Arc::ptr_eq(&first, &after));
    }

    fn attack_edit(set: &PatchSet) -> (PatchId, OplPatch) {
        use vgms_core::opl_patch::{OpField, PatchField};
        let mut patch = set.patches[0].patch;
        patch.set(
            PatchField::Op {
                op: 1,
                field: OpField::Attack,
            },
            6,
        );
        (0, patch)
    }

    #[test]
    fn an_instrument_edit_is_one_undoable_step() {
        let (mut editor, _) = loaded_vgm(&crate::test_song::instruments_vgm());
        let options = ExtractOptions::default();
        let set = editor.instruments(options).unwrap();
        let original = editor.vgm().unwrap().clone();
        let edit = attack_edit(&set);

        let outcome = editor.apply_instrument_edits(&set, &[edit], &[]).unwrap();
        assert!(!outcome.converted);
        assert!(outcome.report.rewritten > 0);
        assert_eq!(outcome.report.notes, 2);
        assert!(editor.is_dirty());
        assert_eq!(editor.undo_description(), Some("Edit Instruments"));
        // The instruments are read afresh from the rewritten song.
        let after = editor.instruments(options).unwrap();
        assert_eq!(after.patches[0].patch, edit.1);
        assert_eq!(after.notes.len(), set.notes.len());

        assert_eq!(editor.undo(), Some("Edit Instruments".to_owned()));
        assert_eq!(editor.vgm().unwrap(), &original);
        assert_eq!(editor.instruments(options).unwrap().patches, set.patches);
    }

    #[test]
    fn an_instrument_edit_that_changes_nothing_is_not_an_edit() {
        let (mut editor, _) = loaded_vgm(&crate::test_song::instruments_vgm());
        let set = editor.instruments(ExtractOptions::default()).unwrap();
        let same = (0, set.patches[0].patch);
        let before = editor.revision();
        let outcome = editor.apply_instrument_edits(&set, &[same], &[]).unwrap();
        assert_eq!(outcome.report, RewriteReport::default());
        assert_eq!(editor.revision(), before);
        assert!(!editor.can_undo());
        assert!(!editor.is_dirty());
    }

    #[test]
    fn a_stale_instrument_set_is_refused() {
        let (mut editor, _) = loaded_vgm(&crate::test_song::instruments_vgm());
        let set = editor.instruments(ExtractOptions::default()).unwrap();
        let edit = attack_edit(&set);
        // The song changes under the set.
        editor.selection.select_only(0);
        assert!(editor.delete_selection());
        assert!(editor.apply_instrument_edits(&set, &[edit], &[]).is_err());
    }

    /// A DRO cannot store the result, so the document becomes the VGM it plays
    /// as -- unsaved, and with nowhere to save to yet.
    #[test]
    fn an_instrument_edit_turns_a_dro_into_a_vgm() {
        let (mut editor, _) = loaded(&tone_song());
        let set = editor.instruments(ExtractOptions::default()).unwrap();
        let edit = attack_edit(&set);
        let outcome = editor.apply_instrument_edits(&set, &[edit], &[]).unwrap();
        assert!(outcome.converted);
        assert!(editor.dro_song().is_none());
        assert!(editor.vgm().is_some_and(VgmFile::is_opl));
        assert_eq!(editor.path, None);
        assert!(editor.is_dirty());
        let after = editor.instruments(ExtractOptions::default()).unwrap();
        assert_eq!(after.patches[0].patch, edit.1);
    }

    #[test]
    fn a_document_that_is_not_opl_has_no_instruments() {
        let mut editor = Editor::new();
        assert!(editor.instruments(ExtractOptions::default()).is_none());
        let picked = PickedFile {
            name: "md.vgm".to_owned(),
            path: None,
            bytes: mega_drive_vgm(),
        };
        editor.load(picked).unwrap();
        assert!(editor.instruments(ExtractOptions::default()).is_none());
    }

    #[test]
    fn deleting_with_no_selection_does_nothing() {
        let (mut editor, _) = loaded(&dro_song_v2());
        let before = editor.revision();
        assert!(!editor.delete_selection());
        assert_eq!(editor.revision(), before);
    }

    #[test]
    fn undo_and_redo_round_trip_with_descriptions() {
        let (mut editor, _) = loaded(&dro_song_v2());
        let original = editor.dro_song().unwrap().clone();
        editor.selection.select_only(0);
        editor.delete_selection();

        assert_eq!(editor.undo(), Some("Delete Instruction(s)".to_owned()));
        assert_eq!(editor.dro_song().unwrap(), &original);
        assert_eq!(editor.redo(), Some("Delete Instruction(s)".to_owned()));
        assert_eq!(editor.len(), 13);
        assert_eq!(editor.redo(), None);
    }

    #[test]
    fn header_edits_are_undoable() {
        let (mut editor, _) = loaded(&dro_song_v2());
        editor.update_header(OplType::Opl2, 42);
        let song = editor.dro_song().unwrap();
        assert_eq!(song.opl_type, OplType::Opl2);
        assert_eq!(song.ms_length, 42);

        // Undo must restore the original ms_length, not the new value; this
        // pins that.
        assert_eq!(editor.undo(), Some("DRO Header Changes".to_owned()));
        let song = editor.dro_song().unwrap();
        assert_eq!(song.opl_type, OplType::Opl3);
        assert_eq!(song.ms_length, 99_170);
    }

    #[test]
    fn convert_to_vgm_replaces_the_song_and_clears_the_path() {
        let (mut editor, _) = loaded(&tone_song());
        editor.selection.select_only(2);
        editor.convert_to_vgm().unwrap();

        let file = editor.vgm().expect("converting installs a VGM file");
        assert!(file.name.ends_with(".vgm"));
        assert!(editor.dro_song().is_none(), "no projected Song behind it");
        // Save does not write VGM bytes over the original .dro path -- the
        // converted song has no path until Save As.
        assert!(editor.path.is_none());
        assert!(editor.selection.is_empty());
        assert!(!editor.can_undo());

        assert!(editor.convert_to_vgm().is_err(), "already a VGM");
    }

    #[test]
    fn convert_to_dro1_downgrades_the_song_and_renames_it() {
        let (mut editor, _) = loaded(&dro_song_v2());
        editor.selection.select_only(2);
        let before = editor.dro_song().unwrap().total_delay_ms();

        editor.convert_to_dro1().unwrap();

        let song = editor.dro_song().unwrap();
        assert_eq!(song.file_version, vgms_core::song::DRO_FILE_V1);
        // The name `vgmstudio convert` would have written, so Save As cannot
        // silently overwrite the v2 the conversion came from.
        assert_eq!(song.name, "test_1.dro");
        assert_eq!(song.total_delay_ms(), before, "timing is preserved");
        assert!(editor.path.is_none());
        assert!(editor.selection.is_empty());
        assert!(!editor.can_undo(), "the conversion is not undoable");
        assert!(!editor.is_dirty(), "a fresh conversion has nothing to save");
    }

    #[test]
    fn convert_to_dro1_refuses_anything_that_is_not_a_v2() {
        // A v1 is already there...
        let (mut editor, _) = loaded(&tone_song());
        assert!(editor.convert_to_dro1().is_err());

        // ...and a VGM has no v1 to become.
        let (mut editor, _) = loaded(&tone_song());
        editor.convert_to_vgm().unwrap();
        assert!(editor.convert_to_dro1().is_err());
    }

    #[test]
    fn find_next_starts_from_the_highest_selected_row() {
        let (mut editor, _) = loaded(&dro_song_v2());
        let target: FindTarget = "0x50".parse().unwrap();
        assert_eq!(editor.find_next(target, false), Some(2));

        editor.selection.select_only(2);
        assert_eq!(editor.find_next(target, false), Some(9));
        assert_eq!(editor.find_next(target, true), None, "nothing before 2");
    }

    #[test]
    fn redo_drops_selected_rows_past_the_new_end() {
        let (mut editor, _) = loaded(&dro_song_v2());
        // Delete the last four rows, undo, select the (restored) last row,
        // then redo the delete: the selection would point past the end.
        for row in 10..14 {
            editor.selection.click(
                row,
                ClickModifiers {
                    toggle: true,
                    extend: false,
                },
            );
        }
        editor.delete_selection();
        editor.undo();
        editor.selection.select_only(13);

        editor.redo();
        assert_eq!(editor.len(), 10);
        assert!(
            editor.selection.is_empty(),
            "rows past the end cannot stay selected"
        );
        assert!(!editor.delete_selection(), "so there is nothing to delete");
    }

    #[test]
    fn an_out_of_range_loop_point_is_dropped_not_stored() {
        let (mut editor, _) = loaded(&tone_song());
        editor.convert_to_vgm().unwrap();
        let len = editor.len();

        // The dialog captured a longer song than the one being edited now.
        let dropped = editor
            .set_vgm_metadata(None, Some(len + 50), None, 0, 0, 0)
            .loop_dropped;
        assert!(dropped, "the caller is told the loop point was dropped");
        assert_eq!(editor.vgm().unwrap().vgm_meta().loop_point, None);
        // The write path must not panic on what was just stored.
        editor.save_bytes().unwrap();

        // A valid loop point still lands, and is not reported as dropped.
        let dropped = editor
            .set_vgm_metadata(Some(0x160), Some(len - 1), None, 1, 2, 3)
            .loop_dropped;
        assert!(!dropped);
        let meta = editor.vgm().unwrap().vgm_meta();
        assert_eq!(meta.loop_point, Some(len - 1));
        // The converted file is v1.51; the loop base needs the 1.60 asked for.
        assert_eq!(
            (meta.loop_base, meta.loop_modifier, meta.volume_modifier),
            (1, 2, 3)
        );
        editor.save_bytes().unwrap();
    }

    /// An SN76489 VGM declaring `version` with its data at `header_len`: a few
    /// writes and waits, so it has rows to loop.
    fn sized_vgm(version: u32, header_len: usize) -> VgmFile {
        sized_vgm_with(
            version,
            header_len,
            &[0x50, 0x9F, 0x62, 0x50, 0xBF, 0x62, 0x66],
        )
    }

    /// [`sized_vgm`] with `stream` as its commands.
    fn sized_vgm_with(version: u32, header_len: usize, stream: &[u8]) -> VgmFile {
        fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        let mut bytes = vec![0u8; header_len];
        bytes[..4].copy_from_slice(b"Vgm ");
        put_u32(&mut bytes, 0x08, version);
        if version >= 0x150 {
            put_u32(&mut bytes, 0x34, (header_len - 0x34) as u32);
        }
        put_u32(&mut bytes, 0x0C, 3_579_545); // SN76489 clock
        bytes.extend_from_slice(stream);
        let eof = bytes.len();
        put_u32(&mut bytes, 0x04, (eof - 0x04) as u32);
        vgms_core::vgm::file::read("old.vgm", &bytes).unwrap()
    }

    fn saved(editor: &Editor) -> VgmFile {
        vgms_core::vgm::file::read("old.vgm", &editor.save_bytes().unwrap()).unwrap()
    }

    fn counts(file: &VgmFile) -> (u8, u8, u8) {
        let meta = file.vgm_meta();
        (meta.loop_base, meta.loop_modifier, meta.volume_modifier)
    }

    #[test]
    fn keeping_an_old_version_clears_the_fields_it_predates() {
        // v1.10: players read none of the three, so none is kept.
        let (mut editor, _) = loaded_vgm(&sized_vgm(0x110, 0x40));

        let outcome = editor.set_vgm_metadata(None, Some(1), None, 1, 2, 0x20);

        assert_eq!(outcome, VgmMetadataOutcome::default());
        let file = saved(&editor);
        assert_eq!(file.header.version(), 0x110);
        assert_eq!(counts(&file), (0, 0, 0));
        assert_eq!(file.vgm_meta().loop_point, Some(1), "the loop still lands");
    }

    #[test]
    fn raising_the_version_gives_the_fields_a_slot() {
        let (mut editor, _) = loaded_vgm(&sized_vgm(0x110, 0x40));
        let rows = editor.len();

        let outcome = editor.set_vgm_metadata(Some(0x160), Some(1), None, 1, 2, 0x20);

        assert_eq!(outcome.version_changed_from.as_deref(), Some("1.10"));
        assert_eq!(outcome.refused, None);
        assert!(editor.is_dirty());
        assert_eq!(editor.len(), rows, "the stream is untouched");
        let file = saved(&editor);
        assert_eq!(file.header.version(), 0x160);
        assert_eq!(file.header.data_start(), 0x80);
        assert_eq!(counts(&file), (1, 2, 0x20));
        assert_eq!(file.vgm_meta().loop_point, Some(1));
    }

    #[test]
    fn a_short_header_grows_at_its_own_version() {
        // v1.51 allows a loop modifier, but its data starts at 0x60.
        let (mut editor, _) = loaded_vgm(&sized_vgm(0x151, 0x60));

        let outcome = editor.set_vgm_metadata(None, None, None, 0, 3, 0);

        assert_eq!(outcome, VgmMetadataOutcome::default(), "no version change");
        assert!(editor.is_dirty());
        let file = saved(&editor);
        assert_eq!(file.header.version(), 0x151);
        assert_eq!(file.header.data_start(), 0x80);
        assert_eq!(counts(&file), (0, 3, 0));
    }

    #[test]
    fn lowering_the_version_clears_what_it_predates() {
        let mut original = sized_vgm(0x171, 0x100);
        original.header.set_loop_counts(1, 2);
        let (mut editor, _) = loaded_vgm(&original);

        // The loop base is a 1.60 field; at 1.51 it goes, the rest stays.
        let outcome = editor.set_vgm_metadata(Some(0x151), None, None, 1, 2, 0x20);

        assert_eq!(outcome.version_changed_from.as_deref(), Some("1.71"));
        let file = saved(&editor);
        assert_eq!(file.header.version(), 0x151);
        assert_eq!(counts(&file), (0, 2, 0x20));
    }

    #[test]
    fn a_refused_version_keeps_the_old_one_and_says_why() {
        // `0x41 xx` grows an operand at 1.60, so 1.51 cannot be raised past it.
        let (mut editor, _) = loaded_vgm(&sized_vgm_with(
            0x151,
            0x80,
            &[0x41, 0x00, 0x50, 0x9F, 0x62, 0x66],
        ));

        let outcome = editor.set_vgm_metadata(Some(0x160), Some(1), None, 1, 0, 0);

        let why = outcome.refused.expect("reported, not dropped silently");
        assert!(why.contains("0x41"), "{why}");
        assert_eq!(outcome.version_changed_from, None);
        let file = saved(&editor);
        assert_eq!(file.header.version(), 0x151);
        assert_eq!(counts(&file), (0, 0, 0), "the loop base waited on 1.60");
        assert_eq!(file.vgm_meta().loop_point, Some(1), "the loop still lands");
    }

    #[test]
    fn a_loop_end_is_only_kept_while_it_bounds_a_real_region() {
        let (mut editor, _) = loaded(&tone_song());
        editor.convert_to_vgm().unwrap();
        let len = editor.len();

        // Inside the song and after the start: kept, and the markers follow it.
        //
        // Not necessarily at the row that was asked for. A header stores the
        // loop's *length in samples*, so an end sharing its instant with the
        // rows before it comes back as the first row at that instant -- the
        // file cannot express the difference. What matters is that it still
        // bounds a real region, and that the markers say what was stored.
        editor.set_vgm_metadata(None, Some(1), Some(len - 1), 0, 0, 0);
        let stored = editor.vgm().unwrap().vgm_meta().loop_end;
        assert!(
            matches!(stored, Some(end) if (2..len).contains(&end)),
            "a real region inside the song, got {stored:?}"
        );
        assert_eq!(
            (editor.markers.start(), editor.markers.end()),
            (1, stored.unwrap()),
            "the markers describe what was just stored"
        );

        // At the end of the song: stored as `None`, which already means that --
        // and is what lets a later trim widen the loop with the song.
        editor.set_vgm_metadata(None, Some(1), Some(len), 0, 0, 0);
        assert_eq!(editor.vgm().unwrap().vgm_meta().loop_end, None);

        // At or before the start, or past the song: no region to bound.
        for end in [Some(1), Some(0), Some(len + 5)] {
            editor.set_vgm_metadata(None, Some(1), end, 0, 0, 0);
            assert_eq!(
                editor.vgm().unwrap().vgm_meta().loop_end,
                None,
                "end {end:?} does not bound a region"
            );
        }

        // And an end without a start describes a region with no beginning.
        editor.set_vgm_metadata(None, None, Some(2), 0, 0, 0);
        let meta = editor.vgm().unwrap().vgm_meta();
        assert_eq!((meta.loop_point, meta.loop_end), (None, None));
        editor.save_bytes().unwrap();
    }

    // -- crop / delete marked region -----------------------------------------

    #[test]
    fn cropping_keeps_the_marked_region_behind_a_state_prelude() {
        let (mut editor, _) = loaded(&dro_song_v2());
        let len = editor.len();
        editor.markers.set_start(4, len);
        editor.markers.set_end(12, len);
        editor.selection.select_only(13);
        let before = editor.revision();

        let (kept, restored) = editor.crop_to_markers().expect("a real crop");
        assert!(restored > 0, "there is register state to restore");
        assert_eq!(kept, 8 + restored, "the region, behind its prelude");
        assert_eq!(editor.len(), kept);

        // The stream was rebuilt, so nothing may still point into the old one.
        assert!(editor.selection.is_empty());
        assert!(editor.markers.is_full(editor.len()));
        assert!(editor.revision() > before);
        assert!(editor.is_dirty());
        assert_eq!(editor.undo_description(), Some("Crop to Marked Region"));
    }

    #[test]
    fn deleting_the_marked_region_bridges_the_seam() {
        let (mut editor, _) = loaded(&dro_song_v2());
        let len = editor.len();
        editor.markers.set_start(3, len);
        editor.markers.set_end(9, len);

        let (removed, bridged) = editor.delete_marked_region().expect("a real cut");
        assert_eq!(removed, 6, "the region held six instructions");
        assert_eq!(editor.len(), len - removed + bridged);
        assert_eq!(editor.undo_description(), Some("Delete Marked Region"));
    }

    #[test]
    fn both_edits_undo_back_to_the_original_song() {
        for crop in [true, false] {
            let (mut editor, _) = loaded(&dro_song_v2());
            let original = editor.dro_song().unwrap().clone();
            let len = editor.len();
            editor.markers.set_start(2, len);
            editor.markers.set_end(10, len);

            let done = if crop {
                editor.crop_to_markers()
            } else {
                editor.delete_marked_region()
            };
            assert!(done.is_some());
            assert_ne!(editor.dro_song().unwrap(), &original);

            editor.undo();
            assert_eq!(
                editor.dro_song().unwrap(),
                &original,
                "undo must restore the song exactly (crop: {crop})"
            );
            // The markers were reset by the edit, so they come back clamped to
            // the restored song rather than to where they were.
            assert!(editor.markers.end() <= editor.len());

            editor.redo();
            assert_ne!(editor.dro_song().unwrap(), &original);
        }
    }

    #[test]
    fn neither_edit_runs_while_the_markers_cover_the_whole_song() {
        // The markers mark nothing out, so there is nothing to keep or cut --
        // which is also what the menu items enable on.
        let (mut editor, _) = loaded(&dro_song_v2());
        assert!(editor.markers.is_full(editor.len()));
        let before = editor.revision();

        assert!(editor.crop_to_markers().is_none());
        assert!(editor.delete_marked_region().is_none());
        assert_eq!(editor.revision(), before);
        assert!(!editor.can_undo());
        assert!(!editor.is_dirty());
    }

    #[test]
    fn neither_edit_runs_without_a_song() {
        let mut editor = Editor::new();
        assert!(editor.crop_to_markers().is_none());
        assert!(editor.delete_marked_region().is_none());
    }

    #[test]
    fn cropping_a_vgm_re_derives_the_markers_from_the_remapped_loop() {
        let (mut editor, _) = loaded(&tone_song());
        editor.convert_to_vgm().unwrap();
        let len = editor.len();
        // A loop that starts inside the region being kept.
        editor.set_vgm_metadata(None, Some(2), None, 0, 0, 0);
        editor.markers.set_start(1, len);
        editor.markers.set_end(len - 1, len);

        let (kept, restored) = editor.crop_to_markers().expect("a real crop");
        // The loop moved with the stream: down by the region's start, up past
        // the prelude -- and the markers were re-derived from it, so they now
        // describe the stored loop rather than the pre-crop region.
        let loop_point = editor.vgm().unwrap().vgm_meta().loop_point;
        assert_eq!(loop_point, Some(2 - 1 + restored));
        assert_eq!(editor.markers.start(), 2 - 1 + restored);
        assert_eq!(editor.markers.end(), kept);
        // And the result is still a file the writer accepts.
        editor.save_bytes().unwrap();
    }

    #[test]
    fn deleting_the_intro_keeps_the_rest_playing_on_the_right_state() {
        // The case the whole state patch exists for: cut from the very start, so
        // the surviving tail would otherwise open on a silent chip.
        let (mut editor, _) = loaded(&dro_song_v2());
        let len = editor.len();
        editor.markers.set_start(0, len);
        editor.markers.set_end(8, len);

        let (removed, bridged) = editor.delete_marked_region().expect("a real cut");
        assert_eq!(removed, 8);
        assert!(bridged > 0, "the whole reached state has to be replayed");
        // Every register the intro had set is restored ahead of the tail.
        let song = editor.dro_song().unwrap();
        assert_eq!(editor.len(), len - removed + bridged);
        assert!(song.instruction(0).is_some_and(|i| !i.is_delay()));
    }

    #[test]
    fn is_dirty_tracks_edits_and_saves() {
        assert!(!Editor::new().is_dirty(), "no song is never dirty");

        let (mut editor, _) = loaded(&dro_song_v2());
        assert!(!editor.is_dirty(), "a freshly loaded song is clean");

        editor.selection.select_only(0);
        assert!(editor.delete_selection(), "a row was deleted");
        assert!(editor.is_dirty(), "an edit dirties it");

        editor.mark_saved();
        assert!(!editor.is_dirty(), "saving cleans it");

        editor.selection.select_only(0);
        editor.delete_selection();
        assert!(editor.is_dirty(), "a further edit dirties it again");
    }

    #[test]
    fn metadata_edits_dirty_the_song_without_invalidating_the_audio() {
        let (mut editor, _) = loaded(&tone_song());
        editor.convert_to_vgm().unwrap();
        assert!(!editor.is_dirty(), "a fresh conversion is clean");
        let revision = editor.revision();

        editor.set_vgm_metadata(None, Some(1), None, 0, 0, 0);
        assert!(editor.is_dirty(), "a loop point is unsaved work");
        // The instruction stream did not change, so the audio snapshot and the
        // waveform must stay valid -- bumping the revision would reload the
        // stream and re-render the wave for nothing, interrupting playback.
        assert_eq!(editor.revision(), revision, "the stream is untouched");

        editor.mark_saved();
        assert!(!editor.is_dirty(), "saving clears it");

        editor.set_gd3_tag(vgms_core::Gd3Tag {
            track_name_en: "Loop Test".to_owned(),
            ..Default::default()
        });
        assert!(editor.is_dirty(), "a tag edit is unsaved work too");
        assert_eq!(editor.revision(), revision);
    }

    #[test]
    fn a_metadata_save_that_changes_nothing_leaves_the_song_clean() {
        // Both dialogs' Save fires whether or not anything was typed, and the
        // apply-loop action re-applies whatever is already marked. Prompting to
        // discard nothing would train the prompt to be ignored.
        let (mut editor, _) = loaded(&tone_song());
        editor.convert_to_vgm().unwrap();
        editor.set_vgm_metadata(None, Some(1), None, 0, 0, 0);
        editor.mark_saved();

        editor.set_vgm_metadata(None, Some(1), None, 0, 0, 0);
        assert!(
            !editor.is_dirty(),
            "re-saving identical values changes nothing"
        );

        editor.set_gd3_tag(vgms_core::Gd3Tag::default());
        editor.mark_saved();
        editor.set_gd3_tag(vgms_core::Gd3Tag::default());
        assert!(!editor.is_dirty(), "re-saving an identical tag likewise");

        // The markers already match the metadata, so applying them is a no-op.
        assert!(editor.apply_loop_to_metadata());
        assert!(!editor.is_dirty(), "applying what is already stored");
    }

    #[test]
    fn applying_a_loop_region_dirties_the_song() {
        let (mut editor, _) = loaded(&tone_song());
        editor.convert_to_vgm().unwrap();
        let len = editor.len();
        editor.markers.set_start(1, len);
        editor.markers.set_end(len - 1, len);

        assert!(editor.apply_loop_to_metadata());
        assert!(
            editor.is_dirty(),
            "a loop region is deliberate work, and must not be lost silently"
        );
    }

    #[test]
    fn loading_a_song_clears_a_metadata_edit() {
        let (mut editor, _) = loaded(&tone_song());
        editor.convert_to_vgm().unwrap();
        editor.set_vgm_metadata(None, Some(1), None, 0, 0, 0);
        assert!(editor.is_dirty());

        editor.load(picked(&tone_song())).unwrap();
        assert!(!editor.is_dirty(), "a freshly loaded song is clean");
    }

    #[test]
    fn snapshots_do_not_alias_the_editable_song() {
        let (mut editor, _) = loaded(&dro_song_v2());
        let snapshot = editor.snapshot().unwrap();
        editor.selection.select_only(0);
        editor.delete_selection();
        assert_eq!(snapshot.len(), 14, "the snapshot is unaffected by edits");
        assert_eq!(editor.len(), 13);
    }
}
