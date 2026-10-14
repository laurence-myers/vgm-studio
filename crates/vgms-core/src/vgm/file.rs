//! A VGM file: one model, whatever chips it declares.
//!
//! There is no second kind of VGM. A Mega Drive rip and an AdLib rip are the
//! same thing here -- a header, a command stream and a tag -- and every
//! chip-agnostic feature (tags, durations, trimming, export) works on both.
//!
//! What an OPL file has is *more*, not different: [`VgmFile::opl`] hands out a
//! projection of the same stream as OPL instructions, and that is what the
//! register analyser, find-register and the synth read. `None` from it does
//! not mean the file is broken; it means the OPL extras do not
//! apply. See [`vgm::projection`](crate::vgm::projection).
//!
//! # Byte-exact retagging
//!
//! Reading a file and writing it back reproduces it exactly: the header is
//! verbatim, the body is verbatim (padding between the end-of-data marker and
//! the tag included), and only the EOF and GD3 offsets are patched -- to the
//! values they already held. The single exception is a file that stores its
//! GD3 *before* its data, which cannot round-trip because the rewritten tag
//! goes at the end; see [`write()`].

#[cfg(test)]
use std::io::{Read, Write};

#[cfg(test)]
use flate2::Compression;
#[cfg(test)]
use flate2::read::GzDecoder;
#[cfg(test)]
use flate2::write::GzEncoder;

use crate::chip_state::{self, ChipState};
use crate::error::{Error, Result};
use crate::song::{OplType, slide_index_past_deletion};
use crate::vgm::ChipKind;
use crate::vgm::data::{Gd3Tag, VgmMeta};
use crate::vgm::edit::StreamEdit;
use crate::vgm::header::{LEGACY_DATA_START, StreamFields, VgmHeader, offset, widen_offset};
use crate::vgm::io::{is_gzipped, parse_gd3_tag, write_gd3_tag};
use crate::vgm::projection::{OplProjection, opl_type_of};
use crate::vgm::stream::{END_OF_DATA, VgmCommand, VgmStream};

/// The header block a GD3 tag carries before its strings: magic, version, length.
const GD3_PREAMBLE: usize = 12;
/// A GD3 stored before the data can only be relocated if it sits past every
/// pointer field the relocation has to patch.
const LAST_POINTER_FIELD_END: usize = offset::EXTRA_HEADER + 4;

/// A VGM file's command stream.
///
/// Normally [`Commands`](VgmBody::Commands): walked, indexed and describable.
/// [`Opaque`](VgmBody::Opaque) is the fallback for a stream that will not walk
/// -- a command with no defined length, or one running off the end. Such a file
/// keeps its tags, which is the whole reason the fallback exists; it just
/// cannot be edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VgmBody {
    Commands(VgmStream),
    Opaque(Vec<u8>),
}

impl VgmBody {
    /// The raw bytes, whatever the representation.
    #[must_use]
    pub fn raw(&self) -> &[u8] {
        match self {
            Self::Commands(stream) => stream.raw(),
            Self::Opaque(bytes) => bytes,
        }
    }

    /// The parsed stream, if the body walked.
    #[must_use]
    pub const fn stream(&self) -> Option<&VgmStream> {
        match self {
            Self::Commands(stream) => Some(stream),
            Self::Opaque(_) => None,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.raw().len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.raw().is_empty()
    }
}

/// What a region edit had to do, for the status bar to report.
///
/// Neither field is an error. `restored` says how many commands were re-emitted
/// to put the chips where the music expects them; `unmodelled` counts the
/// commands in the discarded span whose state this app cannot replay -- a PCM
/// RAM write, a reserved opcode -- which is a caveat worth showing, not a
/// reason to refuse the edit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RegionReport {
    pub restored: usize,
    pub unmodelled: usize,
}

/// The bytes of rows `from..to`.
fn span(stream: &VgmStream, from: usize, to: usize) -> &[u8] {
    let start = stream.byte_offset(from).unwrap_or(0);
    let end = stream.byte_offset(to).unwrap_or(start);
    &stream.raw()[start..end]
}

/// The bytes of rows `start..end`, with the chip state the discarded head had
/// established in front of them when `state_replay` is set.
///
/// Returns the bytes, the length of that prelude (so a caller can place a loop
/// that moved with the region), and what the fold could and could not model.
/// The end-of-data marker is the caller's to add: what follows the region
/// differs between an edit and an extraction.
fn region_bytes(
    stream: &VgmStream,
    start: usize,
    end: usize,
    state_replay: bool,
) -> (Vec<u8>, usize, RegionReport) {
    let mut bytes = Vec::new();
    let mut report = RegionReport::default();
    if state_replay {
        let head = ChipState::fold(stream, start);
        report = RegionReport {
            unmodelled: chip_state::unmodelled_commands(stream, start).len(),
            restored: head.restore_indices().len(),
        };
        bytes = ChipState::bytes_for(stream, &head.restore_indices());
    }
    let prelude_len = bytes.len();
    bytes.extend_from_slice(span(stream, start, end));
    (bytes, prelude_len, report)
}

/// A VGM file for any chip, with its tags editable and its music left alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VgmFile {
    /// The file's own name, as it was opened. Renaming is the caller's to do.
    pub name: String,
    pub header: VgmHeader,
    pub body: VgmBody,
    pub tag: Option<Gd3Tag>,
    /// The OPL this file presents as, if it presents as one at all.
    ///
    /// Cached because answering needs a walk of the whole stream (every
    /// command must *be* an OPL instruction, not merely the header say so --
    /// see [`opl_type_of`]), and the answer is asked for far more often than
    /// the stream changes. Recomputed by every edit that touches the stream.
    opl: Option<OplType>,
}

impl VgmFile {
    /// The song's length in samples, from the header.
    #[must_use]
    pub const fn total_samples(&self) -> u32 {
        self.header.total_samples()
    }

    /// The song's length in milliseconds, from the header.
    #[must_use]
    pub fn total_ms(&self) -> u32 {
        crate::util::smp_to_ms(self.header.total_samples(), crate::util::VGM_SAMPLE_RATE)
    }

    /// The song's length in milliseconds, summed from the stream's own delays.
    ///
    /// The header's [`total_ms`](Self::total_ms) is a claim; this is the fact.
    /// The timeline (waveform, cursor, seeks) uses this so a lying header
    /// cannot put the cursor somewhere the audio is not. Zero when the body
    /// holds no parsed stream.
    #[must_use]
    pub fn stream_total_ms(&self) -> u32 {
        self.stream().map_or(0, |stream| {
            crate::util::smp64_to_ms(stream.total_samples(), crate::util::VGM_SAMPLE_RATE)
        })
    }

    /// The time at which command `index` plays, in milliseconds.
    ///
    /// The counterpart of [`DroSong::ms_offset_at`](crate::DroSong::ms_offset_at);
    /// `None` when the body holds no parsed stream or `index` is past its end.
    #[must_use]
    pub fn ms_offset_at(&self, index: usize) -> Option<u32> {
        let stream = self.stream()?;
        if index > stream.len() {
            return None;
        }
        Some(crate::util::smp64_to_ms(
            stream.samples_before(index),
            crate::util::VGM_SAMPLE_RATE,
        ))
    }

    /// Maps a position along the waveform (`0.0 ..= 1.0`) to a command and the
    /// time at which it plays.
    ///
    /// The returned milliseconds always equal [`ms_offset_at`](Self::ms_offset_at)
    /// of the returned index, so selecting the row and seeking to it agree --
    /// the same contract as
    /// [`DroSong::index_and_ms_offset_at_pct`](crate::DroSong::index_and_ms_offset_at_pct).
    #[must_use]
    pub fn index_and_ms_offset_at_pct(&self, position_pct: f64) -> Option<(usize, u32)> {
        let stream = self.stream()?;
        let (index, samples) = stream.index_at_pct(position_pct)?;
        Some((
            index,
            crate::util::smp64_to_ms(samples, crate::util::VGM_SAMPLE_RATE),
        ))
    }

    /// The loop's length in samples, or `None` if the file does not loop.
    #[must_use]
    pub const fn loop_samples(&self) -> Option<u32> {
        self.header.loop_samples()
    }

    /// The chips this file declares, e.g. `"SN76489, YM2612"`.
    #[must_use]
    pub fn chip_list(&self) -> String {
        self.header.chip_list()
    }

    /// The widest chip label the instruction table could show for this file,
    /// used to size the "Chip" column so a name never wraps.
    ///
    /// Built from the declared chips: each part name, its `#2` second-instance
    /// suffix where a second instance is present, plus headroom for the ` p1`
    /// port suffix a banked chip's rows carry (allowed for unconditionally so
    /// the column never has to grow when such a row scrolls into view).
    #[must_use]
    pub fn widest_chip_label(&self) -> Option<String> {
        self.header
            .chips()
            .iter()
            .map(|chip| {
                let mut label = chip.kind.name().to_owned();
                if chip.dual {
                    label.push_str(" #2");
                }
                label.push_str(" p1");
                label
            })
            .max_by_key(String::len)
    }

    /// Whether the OPL editor could open this file instead.
    ///
    /// True does not promise the editor *will* succeed -- the command stream
    /// still has to decode -- only that the chips are ones it knows.
    #[must_use]
    pub fn is_opl_only(&self) -> bool {
        self.header.is_opl_only()
    }

    /// This file's commands seen as OPL instructions, when it is an OPL file.
    ///
    /// The gate for every OPL-only feature: the register analyser, the
    /// synth, find-register, the OPL optimiser. `None` is not a failure --
    /// it means "this VGM is not an OPL one", and everything chip-agnostic
    /// still applies.
    #[must_use]
    pub fn opl(&self) -> Option<OplProjection<'_>> {
        Some(OplProjection::new(self.stream()?, self.opl?))
    }

    /// Whether the OPL-only features apply to this file.
    #[must_use]
    pub const fn is_opl(&self) -> bool {
        self.opl.is_some()
    }

    /// Decides whether a body is an OPL one: the header must name a single OPL,
    /// and every command must actually be an instruction for it.
    fn derive_opl(header: &VgmHeader, body: &VgmBody) -> Option<OplType> {
        let opl = opl_type_of(header)?;
        body.stream()
            .is_some_and(crate::vgm::projection::is_wholly_opl)
            .then_some(opl)
    }

    /// The VGM-only header fields as a [`VgmMeta`]: the loop as instruction
    /// indices, the modifiers, the tag, and the header bytes verbatim.
    #[must_use]
    pub fn vgm_meta(&self) -> VgmMeta {
        VgmMeta {
            loop_point: self.loop_index(),
            loop_end: self.loop_end_index(),
            loop_base: self.header.loop_base(),
            loop_modifier: self.header.loop_modifier(),
            volume_modifier: self.header.volume_modifier(),
            tag: self.tag.clone(),
            header: self.header.raw().to_vec(),
        }
    }

    /// Where the loop stops, as an exclusive row index, or `None` for "runs to
    /// the end".
    ///
    /// The header states the loop's length in samples, which usually means the
    /// end of the file; a shorter value landing on a command boundary is how a
    /// loop that stops early is expressed, and is materialised so that saving
    /// does not silently widen it. See [`VgmMeta::loop_end`].
    #[must_use]
    pub fn loop_end_index(&self) -> Option<usize> {
        let stream = self.stream()?;
        let start = self.loop_index()?;
        let declared = u64::from(self.header.loop_samples()?);
        if declared >= stream.samples_from(start) {
            // Equal is the ordinary "loops to the end"; longer is a stale
            // header the stream disagrees with. Neither bounds a region.
            return None;
        }
        // The first row at exactly `declared` samples past the loop point.
        stream.boundary_after(start, declared)
    }

    /// The parsed command stream, or `None` if it would not walk.
    #[must_use]
    pub const fn stream(&self) -> Option<&VgmStream> {
        self.body.stream()
    }

    /// How many commands the stream holds, or 0 if it would not walk.
    #[must_use]
    pub fn len(&self) -> usize {
        self.stream().map_or(0, VgmStream::len)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The command the loop restarts at, as an index into the stream.
    ///
    /// `None` when the file does not loop, its stream did not walk, or its loop
    /// pointer lands somewhere that is not a command boundary -- a corrupt
    /// pointer, which is not worth carrying forward.
    #[must_use]
    pub fn loop_index(&self) -> Option<usize> {
        let stream = self.stream()?;
        let absolute = self.header.loop_offset()?;
        let in_stream = absolute.checked_sub(self.header.data_start())?;
        stream.index_at_byte_offset(in_stream)
    }

    /// Removes the commands at `indices`, and brings the header back into step:
    /// the sample total, and the loop's offset and length.
    ///
    /// Doing the repatch *here*, rather than in [`write()`], is what keeps an
    /// untouched file byte-exact: the writer never recomputes anything, so a
    /// file that is only retagged cannot have a disagreeing header quietly
    /// "corrected" underneath it. The header's own bytes stay the one truth.
    ///
    /// Returns whether anything was removed.
    pub fn delete_commands(&mut self, indices: &[usize]) -> bool {
        let Some(stream) = self.body.stream() else {
            return false;
        };
        let before = stream.len();
        let mut sorted: Vec<usize> = indices.iter().copied().filter(|&i| i < before).collect();
        sorted.sort_unstable();
        sorted.dedup();
        if sorted.is_empty() {
            return false;
        }
        // Where the loop was -- the point and any deliberately-short end --
        // and what the header claims, captured before the stream changes.
        let claims = self.header_claims();

        let VgmBody::Commands(stream) = &mut self.body else {
            unreachable!("checked above");
        };
        stream.delete_many(&sorted);
        let surviving = stream.len();

        let moved = claims
            .loop_index
            .and_then(|index| slide_index_past_deletion(index, &sorted, surviving));
        let moved_end = claims
            .loop_end
            .and_then(|end| slide_index_past_deletion(end, &sorted, surviving));
        // Deleting the entire loop body leaves `moved == moved_end` -- a
        // zero-sample loop, which `repatch_header` (inside) clears. The
        // lengths move by the time deleted, as a splice's do.
        self.move_header(&claims, moved, moved_end);
        self.refresh_opl();
        true
    }

    /// Keeps only rows `start..end`, prefixed by the chip state the discarded
    /// head had established.
    ///
    /// The music from `start` on was written against chips that had already
    /// been configured, and those writes are in the part being thrown away --
    /// so they are folded into a state and re-emitted first: data blocks, then
    /// each latched register's last write in the order it happened. Notes that
    /// were sounding at `start` re-attack, which is what `vgm_trim` does too.
    ///
    /// Returns what could not be modelled (see [`RegionReport`]), or `None` if
    /// the region is empty, out of range, or the stream did not walk.
    pub fn crop_to_region(&mut self, start: usize, end: usize) -> Option<RegionReport> {
        let stream = self.stream()?;
        let end = end.min(stream.len());
        if start >= end {
            return None;
        }
        let (mut bytes, prelude_len, report) = region_bytes(stream, start, end, true);
        bytes.push(END_OF_DATA);

        // A loop inside the kept region moves with it; one starting in the
        // discarded head clamps to the first kept row -- *after* the prelude,
        // so a wrap replays the kept loop content but never the state replay
        // (whose data blocks a repeat must not reload). The loop shortens by
        // exactly the in-loop samples the crop discarded. One starting at or
        // past the crop's end is gone with the tail it pointed into.
        let base = stream.byte_offset(start).unwrap_or(0);
        let new_loop = self.loop_index().and_then(|at| {
            if at < start {
                Some(prelude_len)
            } else if at < end {
                Some(prelude_len + stream.byte_offset(at).unwrap_or(0) - base)
            } else {
                None
            }
        });
        // A deliberately-short loop end inside the kept region moves with it too;
        // an end at or past the crop lets the loop run to the new tail instead.
        // An end at or before the crop's start means no loop content survived:
        // it clamps onto the clamped start, and `repatch_header` clears the
        // degenerate pair.
        let new_loop_end = self.loop_end_index().and_then(|e| {
            new_loop?;
            if e <= start {
                Some(prelude_len)
            } else if e <= end {
                Some(prelude_len + stream.byte_offset(e).unwrap_or(0) - base)
            } else {
                None
            }
        });
        self.rebuild(bytes, new_loop, new_loop_end);
        Some(report)
    }

    /// Lifts rows `start..end` out into a standalone file, leaving this one
    /// alone.
    ///
    /// The same cut as [`Self::crop_to_region`], but as a new file rather than
    /// an edit: the piece declares the same chips at the same clocks (it is the
    /// same music, played on the same hardware), carries this file's tag, and
    /// does not loop -- the source's loop described the whole capture, not this
    /// piece of it.
    ///
    /// `state_replay` prefixes the chip state the discarded head established;
    /// without it the piece starts on a blank chip, which is only what a caller
    /// wants when it is cutting at a point it knows to be silence.
    /// `tail_samples` appends that much extra silence as a decay tail.
    ///
    /// Returns the piece and what could not be modelled, or `None` if the
    /// region is empty, out of range, or the stream did not walk.
    #[must_use]
    pub fn extract_region(
        &self,
        start: usize,
        end: usize,
        state_replay: bool,
        tail_samples: u32,
    ) -> Option<(Self, RegionReport)> {
        let stream = self.stream()?;
        let end = end.min(stream.len());
        if start >= end {
            return None;
        }
        let (mut bytes, _prelude_len, report) = region_bytes(stream, start, end, state_replay);
        crate::vgm::data::append_wait(&mut bytes, u64::from(tail_samples));
        bytes.push(END_OF_DATA);

        let mut piece = self.clone();
        piece.rebuild(bytes, None, None);
        Some((piece, report))
    }

    /// Removes rows `start..end`, bridging the seam with what that span
    /// actually changed.
    ///
    /// Not every write in the removed span is re-emitted -- only the cells
    /// whose value differs across it, plus any data block it loaded (banks are
    /// cumulative, so a later seek still indexes them). What follows the seam
    /// therefore meets the chips in the state it expects.
    ///
    /// Returns what could not be modelled, or `None` if the region is empty,
    /// out of range, or the stream did not walk.
    pub fn delete_region(&mut self, start: usize, end: usize) -> Option<RegionReport> {
        let stream = self.stream()?;
        let end = end.min(stream.len());
        if start >= end {
            return None;
        }
        let before = ChipState::fold(stream, start);
        let after = ChipState::fold(stream, end);
        let patch = after.changes_from(&before);
        let report = RegionReport {
            unmodelled: chip_state::unmodelled_commands(stream, end).len()
                - chip_state::unmodelled_commands(stream, start).len(),
            restored: patch.len(),
        };

        let mut bytes = span(stream, 0, start).to_vec();
        bytes.extend(ChipState::bytes_for(stream, &patch));
        let tail_at = bytes.len();
        bytes.extend_from_slice(span(stream, end, stream.len()));
        bytes.push(END_OF_DATA);

        // A loop before the cut keeps its offset; one after it slides to the
        // new tail; one *inside* it clamps to the seam -- the first surviving
        // row *after* the bridge writes, so a wrap replays the surviving loop
        // content but never the seam's synthetic patch (which can hold data
        // blocks a repeat must not reload). The loop shortens by exactly the
        // in-loop samples the cut removed. If its end went with the same cut,
        // the clamped pair is degenerate and `repatch_header` clears it.
        let new_loop = self.loop_index().and_then(|at| {
            if at < start {
                stream.byte_offset(at)
            } else if at >= end {
                Some(tail_at + stream.byte_offset(at)? - stream.byte_offset(end)?)
            } else {
                Some(tail_at)
            }
        });
        // The deliberately-short loop end moves the same way. Its end is
        // exclusive, so it may sit exactly on the cut's start.
        let new_loop_end = self.loop_end_index().and_then(|e| {
            if e <= start {
                stream.byte_offset(e)
            } else if e >= end {
                Some(tail_at + stream.byte_offset(e)? - stream.byte_offset(end)?)
            } else {
                // The end sat inside the deleted span: the loop's own tail went
                // with the cut, so the end clamps to the seam. The loop shortens
                // by exactly the in-loop samples removed (the bridge writes at
                // the seam are zero-wait) -- it must not fall through as "no
                // end" and silently widen to the new tail.
                stream.byte_offset(start)
            }
        });
        self.rebuild(bytes, new_loop, new_loop_end);
        Some(report)
    }

    /// A standalone file built from a filtered command-stream `body`: this
    /// file's header and tag, the new `body` (which must end with the `0x66`
    /// marker), and the loop moved to `loop_at`/`loop_end_at` -- byte offsets
    /// into `body`, or `None` for "no loop" / "runs to the end".
    ///
    /// The song-format channel splitter's seam: it filters the stream in
    /// `vgms-synth` (which cannot reach [`rebuild`](Self::rebuild)), so it hands
    /// the rebuilt bytes and the loop's new offsets here. Timing is the caller's
    /// to preserve; the header's sample total and loop are repatched from the
    /// body as it now stands, exactly as an in-place edit would.
    #[must_use]
    pub fn with_filtered_body(
        &self,
        body: Vec<u8>,
        loop_at: Option<usize>,
        loop_end_at: Option<usize>,
    ) -> Self {
        let mut file = self.clone();
        file.rebuild(body, loop_at, loop_end_at);
        file
    }

    /// Installs rebuilt stream bytes, leaving the header alone.
    ///
    /// For the structural half of a header fix, which repatches the derived
    /// fields itself afterwards. Everything else should use [`Self::rebuild`],
    /// which keeps the header in step for you.
    pub(crate) fn replace_stream(&mut self, bytes: Vec<u8>) {
        if let Ok(stream) = VgmStream::parse(bytes, self.header.version()) {
            self.body = VgmBody::Commands(stream);
            self.refresh_opl();
        }
    }

    /// Installs a rebuilt stream and brings the header back into step.
    ///
    /// `loop_at` and `loop_end_at` are byte offsets into the *new* stream: the
    /// loop point and its deliberately-short end, both moved by the caller into
    /// post-edit coordinates. `None` loop point means a file that no longer loops;
    /// `None` end means the loop runs to the stream's end.
    fn rebuild(&mut self, bytes: Vec<u8>, loop_at: Option<usize>, loop_end_at: Option<usize>) {
        let version = self.header.version();
        let stream = match VgmStream::parse(bytes, version) {
            Ok(stream) => stream,
            Err(error) => {
                // Unreachable: every byte came from a stream that already
                // walked, spliced only at command boundaries.
                log::error!("rebuilt VGM stream does not walk ({error}); leaving it alone");
                return;
            }
        };
        let total = stream.total_samples();
        let loop_index = loop_at.and_then(|at| stream.index_at_byte_offset(at));
        let loop_end = loop_end_at.and_then(|at| stream.index_at_byte_offset(at));
        self.body = VgmBody::Commands(stream);
        self.repatch_header(loop_index, loop_end, total);
        self.refresh_opl();
    }

    /// Sets the loop to the rows `start..end`, or clears it with `None`.
    ///
    /// The editor holds a loop as a pair of row indices; the file holds it as a
    /// byte offset and a sample count. This is the conversion, and the only
    /// place it happens.
    ///
    /// `end` is exclusive, and `None` means "to the end of the song" -- which
    /// is what the spec defines the length field as. An `end` short of that is
    /// how a loop that stops early is expressed; other players ignore it, but
    /// it survives a save and a reload here.
    pub fn set_loop_rows(&mut self, start: Option<usize>, end: Option<usize>) {
        let Some(stream) = self.stream() else {
            return;
        };
        let Some(start) = start.filter(|&start| start < stream.len()) else {
            self.header.set_loop(None, 0);
            return;
        };
        let to_end = stream.samples_from(start);
        let samples = match end.filter(|&end| end > start && end < stream.len()) {
            Some(end) => to_end - stream.samples_from(end),
            None => to_end,
        };
        let at = stream
            .byte_offset(start)
            .map(|offset| self.header.data_start() + offset);
        self.header
            .set_loop(at, u32::try_from(samples).unwrap_or(u32::MAX));
    }

    /// Drops the register writes that change nothing.
    ///
    /// The `vgm_cmp` pass, generalised. Every chip the format defines is
    /// classified register by register in [`crate::redundancy`], and a register
    /// that triggers rather than latches keeps every write -- so running this
    /// over an unfamiliar file is safe rather than merely likely to be; worst
    /// case it does nothing.
    ///
    /// Both halves run: dropping a write from between two delays leaves them
    /// adjacent, and two waits in a row cost more bytes than one wait of their
    /// sum, so the strip is followed by a merge. A stream with nothing to do
    /// comes back byte-identical.
    ///
    /// Returns how many commands went, or `None` if the stream did not shrink.
    /// A file that gains nothing is left **exactly** as it was, byte for byte
    /// (the work happens on a copy) -- re-spelling delays at the same length is
    /// not an improvement, and rewriting a file to no purpose would make an
    /// already-optimal rip show up as modified.
    pub fn optimize(&mut self) -> Option<usize> {
        let before_rows = self.len();
        let before_bytes = self.body.raw().len();
        // A deliberately-short loop's length in samples, and the whole stream's
        // play time -- both invariants of the pass: phase 1 only drops zero-wait
        // writes, and phase 2 merges delays, which preserves their sum. `rebuild`
        // would widen the loop to the full tail, so it is restored afterwards.
        let loop_samples_before = self.header.loop_samples();
        let play_time_before = self.stream()?.total_samples();
        let mut work = self.clone();

        // Phase 1: the redundant writes, which slides the loop past them.
        let stream = work.stream()?;
        let redundant = crate::redundancy::redundant_indices(stream, work.loop_index());
        if !redundant.is_empty() {
            work.delete_commands(&redundant);
        }

        // Phase 2: the delays those left adjacent. The loop point *and* the
        // deliberately-short loop end are merge barriers, so both stay on
        // command boundaries and come back as offsets into the stream -- which
        // is what `rebuild` wants; it does the data-start arithmetic itself.
        // Without the end barrier the boundary row could vanish into a merged
        // wait, and the next edit's `loop_end_index` would find nothing and
        // widen the loop to the tail.
        let loop_end = work.loop_end_index();
        let stream = work.stream()?;
        let (bytes, loop_at, loop_end_at) =
            crate::optimize::merge_stream_delays(stream, work.loop_index(), loop_end);
        work.rebuild(bytes, loop_at, loop_end_at);

        // Post-condition (sw-1b): merging delays must preserve total play time,
        // so the loop plays for exactly as long as before. When the end sits on
        // a row, threading it through `rebuild` re-derives the same length; when
        // it does not (a boundary mid-wait, or a stale header), `rebuild` widened
        // to the tail, so restore the declared length. Either way, assert the
        // play time really did survive rather than trusting it.
        if loop_end.is_none()
            && let (Some(absolute), Some(samples)) =
                (work.header.loop_offset(), loop_samples_before)
        {
            work.header.set_loop(Some(absolute), samples);
        }
        debug_assert_eq!(
            work.stream().map(VgmStream::total_samples),
            Some(play_time_before),
            "optimize must preserve total play time"
        );

        if work.body.raw().len() >= before_bytes {
            return None;
        }
        let removed = before_rows.saturating_sub(work.len());
        *self = work;
        Some(removed)
    }

    /// Searches for a block of commands that recurs later in the stream -- the
    /// shape a raw rip has when the capture ran through the loop twice.
    ///
    /// Ranked best-first. What a command *means* never enters into it, so this
    /// works on any chip's file.
    #[must_use]
    pub fn find_loops(&self, min_len_commands: usize) -> Vec<crate::loopfind::Candidate> {
        let Some(stream) = self.stream() else {
            return Vec::new();
        };
        let mut found = Vec::new();
        crate::loopfind::find_loops_in_stream(
            stream,
            min_len_commands,
            &mut |candidate| found.push(candidate),
            &|| false,
        );
        crate::loopfind::rank(&mut found);
        found
    }

    /// Takes on `other`'s metadata -- the tag, and the header fields the
    /// metadata dialog sets: the version (rewriting as
    /// [`retarget`](crate::vgm::version::retarget) does, which may grow the
    /// header), the loop counts and the volume modifier. The stream and the
    /// fields it derives (loop, length) stay this file's own.
    ///
    /// For an undo that swaps a whole file back: the metadata edits made
    /// since are not undoable, so they must not go with it. A version this
    /// file cannot be rewritten as is left as it was.
    pub fn carry_metadata_from(&mut self, other: &Self) {
        self.tag.clone_from(&other.tag);
        let to = other.header.version();
        if to != self.header.version() {
            match crate::vgm::version::retarget(self, to) {
                Ok(retargeted) => {
                    self.header = retargeted.header;
                    self.body = retargeted.body;
                }
                Err(error) => log::warn!("an undo kept the version: {error}"),
            }
        }
        self.header
            .set_loop_counts(other.header.loop_base(), other.header.loop_modifier());
        self.header
            .set_volume_modifier(other.header.volume_modifier());
        self.refresh_opl();
    }

    /// Undoes a [`Self::delete_commands`]: puts `entries` back where they
    /// were, and the header with them. `before` and `after` are the header's
    /// [`stream_fields`](VgmHeader::stream_fields) on either side of the
    /// delete.
    ///
    /// While the header still holds `after`, `before` goes back verbatim --
    /// a loop point that was itself deleted slid onto its successor, and no
    /// arithmetic can slide it back. When something has changed those fields
    /// since (see [`Self::unsplice`]), the loop instead slides forward past
    /// the rows put back and the lengths regain the time deleted.
    pub fn undelete(
        &mut self,
        entries: &[(usize, Box<[u8]>)],
        fields: (StreamFields, StreamFields),
        rows: (LoopRows, LoopRows),
    ) {
        let (before, after) = fields;
        let untouched = self.header.stream_fields() == after;
        let claims = self.header_claims();
        if let VgmBody::Commands(stream) = &mut self.body {
            stream.insert_many(entries);
        }
        if untouched {
            self.header.restore_stream_fields(before);
        } else {
            // Row `index` of the shorter stream is the `index`-th row that
            // survived the delete.
            let put_back = |mut index: usize| {
                for &(at, _) in entries {
                    if at <= index {
                        index += 1;
                    }
                }
                index
            };
            // A boundary still where the delete left it goes back where the
            // delete found it -- onto its own row, if that was deleted and it
            // slid onto the next. One moved since is carried forward instead.
            let (rows_before, rows_after) = rows;
            let restore = |now: Option<usize>, left: Option<usize>, found: Option<usize>| {
                if now == left {
                    found
                } else {
                    now.map(put_back)
                }
            };
            let loop_index = restore(claims.loop_index, rows_after.start, rows_before.start);
            let loop_end = restore(claims.loop_end, rows_after.end, rows_before.end);
            self.move_header(&claims, loop_index, loop_end);
        }
        self.refresh_opl();
    }

    /// The rows the loop starts and (when it stops short) ends at.
    #[must_use]
    pub fn loop_rows(&self) -> LoopRows {
        LoopRows {
            start: self.loop_index(),
            end: self.loop_end_index(),
        }
    }

    /// Changes one row, or adds rows, and brings the header into step: the
    /// sample total, and the loop's offset and length. The loop point and a
    /// deliberately short loop end stay on the rows they were on; rows
    /// inserted on a boundary go to the side [`InsertSide`] names (see
    /// [`vgm::edit`](crate::vgm::edit)).
    ///
    /// Returns the bytes a [`StreamEdit::Replace`] took out (nothing for an
    /// insert), which is what [`Self::unsplice`] needs to put them back.
    ///
    /// # Errors
    /// If the stream did not walk, a row index is out of range, or a row's
    /// bytes are not exactly one command. Nothing is changed then.
    ///
    /// [`InsertSide`]: crate::vgm::InsertSide
    pub fn splice(&mut self, edit: &StreamEdit) -> Result<Option<Box<[u8]>>> {
        self.check_splice(edit)?;
        let claims = self.header_claims();
        let VgmBody::Commands(stream) = &mut self.body else {
            unreachable!("checked by check_splice");
        };
        let (removed, loop_index, loop_end) = match edit {
            StreamEdit::Replace { index, bytes } => (
                Some(stream.replace(*index, bytes)),
                claims.loop_index,
                claims.loop_end,
            ),
            StreamEdit::Insert { at, rows, side } => {
                stream.insert_rows(*at, rows);
                let slide = |boundary: usize| {
                    crate::vgm::edit::slide_boundary(boundary, *at, rows.len(), *side)
                };
                (
                    None,
                    claims.loop_index.map(slide),
                    claims.loop_end.map(slide),
                )
            }
        };
        self.move_header(&claims, loop_index, loop_end);
        self.refresh_opl();
        Ok(removed)
    }

    /// What the header claims, and what the stream says those claims stand
    /// for, before an edit: what [`Self::move_header`] moves from.
    fn header_claims(&self) -> HeaderClaims {
        let loop_index = self.loop_index();
        let loop_end = self.loop_end_index();
        let (total, span) = self.stream().map_or((0, None), |stream| {
            (
                stream.total_samples(),
                loop_span(stream, loop_index, loop_end),
            )
        });
        HeaderClaims {
            loop_index,
            loop_end,
            declared_total: self.header.total_samples(),
            declared_loop: self.header.loop_samples(),
            total,
            span,
        }
    }

    /// Brings the header into step after an edit of the stream: the loop
    /// pointer onto `loop_index` (ending at `loop_end`), and the lengths moved
    /// by the time the edit added or took away, from what the header said in
    /// `claims`. A header a sample off its stream stays as its writer left it
    /// (correcting it is Fix Header's job), and a write -- no time at all --
    /// leaves both lengths alone.
    fn move_header(
        &mut self,
        claims: &HeaderClaims,
        loop_index: Option<usize>,
        loop_end: Option<usize>,
    ) {
        let Some(stream) = self.body.stream() else {
            return;
        };
        let total = stream.total_samples();
        let span = loop_span(stream, loop_index, loop_end);
        self.repatch_header(loop_index, loop_end, total);
        let moved = |declared: u32, before: u64, after: u64| {
            let moved = i128::from(declared) + i128::from(after) - i128::from(before);
            u32::try_from(moved.max(0)).unwrap_or(u32::MAX)
        };
        self.header
            .set_total_samples(moved(claims.declared_total, claims.total, total));
        if let (Some(declared), Some(before), Some(after), Some(at)) = (
            claims.declared_loop,
            claims.span,
            span,
            self.header.loop_offset(),
        ) {
            self.header
                .set_loop(Some(at), moved(declared, before, after));
        }
    }

    /// Whether [`Self::splice`] would take `edit`, without making it -- for a
    /// caller that must not record an edit the file refuses (an undo step
    /// cannot report failure).
    ///
    /// # Errors
    /// As [`Self::splice`].
    pub fn check_splice(&self, edit: &StreamEdit) -> Result<()> {
        let Some(stream) = self.body.stream() else {
            return Err(Error::file("this VGM's commands could not be read"));
        };
        let len = stream.len();
        let version = stream.version();
        match edit {
            StreamEdit::Replace { index, bytes } => {
                if *index >= len {
                    return Err(Error::file("no such row"));
                }
                crate::vgm::edit::check_command(bytes, version)?;
            }
            StreamEdit::Insert { at, rows, .. } => {
                if *at > len {
                    return Err(Error::file("no such row"));
                }
                if rows.is_empty() {
                    return Err(Error::file("no rows to insert"));
                }
                for row in rows {
                    crate::vgm::edit::check_command(row, version)?;
                }
            }
        }
        Ok(())
    }

    /// Undoes a [`Self::splice`]: `removed` is what it returned, and `before`
    /// and `after` the header's [`stream_fields`](VgmHeader::stream_fields)
    /// on either side of it.
    ///
    /// When the header still holds `after`, `before` goes back verbatim --
    /// exact, where working the loop back out would not be. When something
    /// has changed those fields since (a version upgrade that grew the header
    /// and moved the data, a new loop point, Fix Header), writing `before`
    /// over it would undo that too, or leave a loop pointer between rows;
    /// instead the loop slides back over the rows taken out and the lengths
    /// lose the edit's own time, as [`Self::splice`] moved them. Nothing else
    /// in the header is touched.
    pub fn unsplice(
        &mut self,
        edit: &StreamEdit,
        removed: Option<&[u8]>,
        before: StreamFields,
        after: StreamFields,
    ) {
        let untouched = self.header.stream_fields() == after;
        let claims = self.header_claims();
        let mut taken_out = Vec::new();
        if let VgmBody::Commands(stream) = &mut self.body {
            match (edit, removed) {
                (StreamEdit::Replace { index, .. }, Some(bytes)) => {
                    stream.replace(*index, bytes);
                }
                (StreamEdit::Insert { at, rows, .. }, _) => {
                    taken_out = (*at..*at + rows.len()).collect();
                    stream.delete_many(&taken_out);
                }
                (StreamEdit::Replace { .. }, None) => {}
            }
        }
        if untouched {
            self.header.restore_stream_fields(before);
        } else {
            let len = self.len();
            let slide = |index: usize| slide_index_past_deletion(index, &taken_out, len);
            let loop_index = claims.loop_index.and_then(slide);
            let loop_end = claims.loop_end.and_then(slide);
            self.move_header(&claims, loop_index, loop_end);
        }
        self.refresh_opl();
    }

    /// Re-answers "is this an OPL file?" after the stream changed.
    ///
    /// It can genuinely change: deleting the one command that was not an OPL
    /// instruction makes the rest of the file an OPL one.
    fn refresh_opl(&mut self) {
        self.opl = Self::derive_opl(&self.header, &self.body);
    }

    /// Rewrites the header's derived fields from the stream as it now stands.
    ///
    /// `loop_end` is the deliberately-short loop's exclusive end row, threaded
    /// through the edit that moved it. When present, the loop length is the span
    /// between the loop point and that end -- not the whole tail -- so an edit
    /// cannot widen a loop the user meant to stop early. See
    /// [`loop_end_index`](Self::loop_end_index).
    fn repatch_header(
        &mut self,
        loop_index: Option<usize>,
        loop_end: Option<usize>,
        total_samples: u64,
    ) {
        // An edit that removed the whole loop body leaves the two markers
        // converged (or, clamped from opposite sides of a cut, inverted): a
        // zero-row span, which is no loop at all. Clear it here, in the one
        // place every edit funnels through, rather than let the degenerate pair
        // fall through the `end > index` filter below and widen to the tail.
        let loop_index = match (loop_index, loop_end) {
            (Some(index), Some(end)) if end <= index => None,
            _ => loop_index,
        };
        let data_start = self.header.data_start();
        let (absolute, loop_samples) = match (loop_index, self.body.stream()) {
            (Some(index), Some(stream)) => {
                let at = stream.byte_offset(index).map(|offset| data_start + offset);
                let to_end = stream.samples_from(index);
                let after = match loop_end.filter(|&end| end > index) {
                    Some(end) => to_end.saturating_sub(stream.samples_from(end)),
                    None => to_end,
                };
                (at, u32::try_from(after).unwrap_or(u32::MAX))
            }
            _ => (None, 0),
        };
        self.header.set_loop(absolute, loop_samples);
        self.header
            .set_total_samples(u32::try_from(total_samples).unwrap_or(u32::MAX));
    }
}

/// Reads any VGM or VGZ file, whatever chips it declares.
///
/// # Errors
/// If the gzip stream is corrupt, the magic is wrong, the version predates
/// 1.00, the data offset points outside the file, or a declared GD3 tag is
/// malformed.
pub fn read(name: &str, bytes: &[u8]) -> Result<VgmFile> {
    if is_gzipped(bytes) {
        let decoded = crate::vgm::gzip::gunzip(bytes)?;
        read_uncompressed(name, &decoded)
    } else {
        read_uncompressed(name, bytes)
    }
}

/// Serialises a file back to VGM bytes.
///
/// The header and body go out verbatim and only the EOF and GD3 offsets are
/// patched, so an unedited file reproduces itself byte for byte.
///
/// A file whose GD3 sits *before* its data is the one shape that cannot: the
/// rewritten tag always goes at the end, so the old bytes are cut out of the
/// header and the data, loop and extra-header pointers slide back by what was
/// removed. The result is a smaller, conventionally ordered file with the same
/// music and the same tag.
///
/// # Errors
/// If the header is too short to hold the fields being patched, or an embedded
/// GD3 declares a length that runs past it.
pub fn write(file: &VgmFile) -> Result<Vec<u8>> {
    let mut header = file.header.raw().to_vec();
    if header.len() < LEGACY_DATA_START {
        return Err(Error::file(format!(
            "VGM header is {} bytes; the smallest legal header is {LEGACY_DATA_START:#X}",
            header.len()
        )));
    }
    if let Some(at) = file.header.gd3_offset().filter(|&at| at < header.len()) {
        relocate_embedded_gd3(&mut header, at)?;
    }

    let gd3 = file.tag.as_ref().map(write_gd3_tag);
    let mut out = header;
    out.extend_from_slice(file.body.raw());

    let gd3_start = out.len();
    if let Some(gd3) = &gd3 {
        out.extend_from_slice(gd3);
    }

    let eof = out.len();
    put_u32(&mut out, offset::EOF, (eof - offset::EOF) as u32);
    put_u32(
        &mut out,
        offset::GD3,
        if gd3.is_some() {
            (gd3_start - offset::GD3) as u32
        } else {
            0
        },
    );
    Ok(out)
}

/// Serialises a file to gzipped VGZ bytes.
///
/// # Errors
/// As [`write()`], plus any compression failure.
pub fn write_gzipped(file: &VgmFile) -> Result<Vec<u8>> {
    let plain = write(file)?;
    crate::vgm::gzip::gzip(&plain)
}

// ---------------------------------------------------------------------------

fn read_uncompressed(name: &str, bytes: &[u8]) -> Result<VgmFile> {
    let mut header = VgmHeader::parse(bytes)?;
    let data_start = header.data_start();

    // The EOF field is the file's own idea of where it ends. Trust it only as
    // far as the bytes actually go: a truncated download should still open for
    // its tags, and a file with junk appended should not swallow the junk.
    let declared_eof = match u32_at(bytes, offset::EOF) {
        0 => bytes.len(),
        relative => widen_offset(offset::EOF, relative),
    };
    if declared_eof > bytes.len() {
        log::warn!(
            "VGM header claims the file ends at {declared_eof:#X}, past its actual {:#X} bytes",
            bytes.len()
        );
    }
    let file_end = declared_eof.min(bytes.len());

    // A tag before the data is either a deliberate but unusual layout or a
    // stale pointer; either way it is not part of the command stream.
    let tag_at = header.gd3_offset();
    let mut body_end = file_end.max(data_start);
    if let Some(at) = tag_at
        && at >= data_start
        && at < body_end
    {
        body_end = at;
    }
    let body = bytes
        .get(data_start..body_end)
        .ok_or_else(|| {
            Error::file(format!(
                "VGM data runs from {data_start:#X} to {body_end:#X}, outside the {} byte file",
                bytes.len()
            ))
        })?
        .to_vec();
    // A stream that will not walk is kept whole rather than refused: the file's
    // tags are still perfectly good, and they are what this type is for.
    let body = match VgmStream::parse(body, header.version()) {
        Ok(stream) => {
            let from_stream = stream.total_samples();
            let declared = u64::from(header.total_samples());
            if from_stream != declared {
                log::warn!(
                    "VGM header claims {declared} samples, but its delays sum to {from_stream}"
                );
            }
            // v1.00/1.01 had one FM clock field, later the YM2413's alone. A
            // Mega Drive or arcade rip of that age declares its YM2612 or
            // YM2151 there, so trusting the field builds a silent YM2413 and
            // the FM writes find no chip. The reference scans the first FM
            // command to learn which chip the file means
            // (ParseFileForFMClocks); this is that scan, over the decoded
            // stream. A projection only -- the raw bytes are untouched.
            if header.version() < 0x110 && header.has_chip(ChipKind::Ym2413) {
                for index in 0..stream.len() {
                    match stream.get(index) {
                        Some(VgmCommand::Write { target, .. }) => match target.kind {
                            ChipKind::Ym2413 => break,
                            ChipKind::Ym2612 | ChipKind::Ym2151 => {
                                header.retarget_v101_fm(target.kind);
                                break;
                            }
                            _ => {}
                        },
                        None => break,
                        _ => {}
                    }
                }
            }
            VgmBody::Commands(stream)
        }
        Err(error) => {
            log::warn!("{name}: keeping the VGM data unparsed ({error})");
            // `parse` consumed the vector, so rebuild the span it was given.
            VgmBody::Opaque(bytes[data_start..body_end].to_vec())
        }
    };

    let tag = match tag_at {
        Some(at) if at < data_start && at < LAST_POINTER_FIELD_END => {
            // The tag would overlap the header's own fields, so the pointer is
            // corrupt rather than unusual. Dropping it loses nothing that could
            // be trusted, and keeps the file openable.
            log::warn!(
                "VGM GD3 pointer at {at:#X} lands inside the header's own fields; ignoring the tag"
            );
            None
        }
        Some(at) => Some(parse_gd3_tag(bytes, at)?),
        None => None,
    };

    let opl = VgmFile::derive_opl(&header, &body);
    Ok(VgmFile {
        name: name.to_owned(),
        header,
        body,
        tag,
        opl,
    })
}

/// Cuts a GD3 stored inside the header out, sliding every pointer past it.
///
/// The tag is rewritten at the end of the file, so its old bytes are dead
/// weight. Each pointer field sits before the tag (the caller has checked
/// that), so only the *targets* move: a pointer whose target was past the tag
/// loses exactly the bytes that were removed.
fn relocate_embedded_gd3(header: &mut Vec<u8>, at: usize) -> Result<()> {
    if at < LAST_POINTER_FIELD_END {
        // Unreachable via `read`, which drops such a pointer, but a hand-built
        // file could still carry one.
        return Err(Error::file(format!(
            "VGM GD3 pointer at {at:#X} lands inside the header's own fields"
        )));
    }
    let length = u32_at(header, at + 8) as usize;
    let end = at
        .checked_add(GD3_PREAMBLE + length)
        .filter(|&end| end <= header.len())
        .ok_or_else(|| {
            Error::file(format!(
                "VGM GD3 at {at:#X} declares {length} bytes, which runs past the header's {:#X}",
                header.len()
            ))
        })?;

    header.drain(at..end);
    let removed = (end - at) as u32;
    for field in [
        offset::DATA_OFFSET,
        offset::LOOP_OFFSET,
        offset::EXTRA_HEADER,
    ] {
        slide_pointer(header, field, at, removed);
    }
    Ok(())
}

/// Subtracts `removed` from a relative pointer whose target sat past `cut`.
///
/// A zero pointer means "absent" for every field this is used on, and stays
/// zero.
fn slide_pointer(header: &mut [u8], field: usize, cut: usize, removed: u32) {
    if field + 4 > header.len() {
        return;
    }
    let relative = u32_at(header, field);
    if relative == 0 {
        return;
    }
    // The target is `field + relative`; only pointers aimed past the cut move.
    // Widen in `u64` so a corrupt pointer near 4 GiB cannot wrap the comparison
    // on wasm32, and subtract saturating so one aimed *inside* the removed block
    // clamps rather than panicking. Both are unreachable through `read`, which
    // drops such a pointer, but a hand-built file could still carry one.
    let target = field as u64 + u64::from(relative);
    if target > cut as u64 {
        put_u32(header, field, relative.saturating_sub(removed));
    }
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    match bytes.get(at..at + 4) {
        Some(slice) => u32::from_le_bytes(slice.try_into().expect("a four byte slice")),
        None => 0,
    }
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// Where a file's loop sits, as rows: see [`VgmFile::loop_rows`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoopRows {
    /// The loop point's row, if the file loops.
    pub start: Option<usize>,
    /// The deliberately short loop end's row, exclusive, if it stops short.
    pub end: Option<usize>,
}

/// What a header claimed before an edit of the stream, beside the stream's
/// own account of it: see `VgmFile::header_claims`.
struct HeaderClaims {
    loop_index: Option<usize>,
    loop_end: Option<usize>,
    declared_total: u32,
    declared_loop: Option<u32>,
    /// The stream's length, and the loop's span in it.
    total: u64,
    span: Option<u64>,
}

/// The time a loop spans in `stream`: from `start` to the deliberately short
/// `end`, or to the end of the song. `None` without a loop.
fn loop_span(stream: &VgmStream, start: Option<usize>, end: Option<usize>) -> Option<u64> {
    let start = start?;
    let tail = end.map_or(0, |end| stream.samples_from(end));
    Some(stream.samples_from(start).saturating_sub(tail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vgm::header::ChipKind;
    use crate::vgm::io::GD3_MAGIC;

    const VGM_FIXTURE: &[u8] = include_bytes!("../../../../tests/lsl3_score_up.vgm");

    fn tag() -> Gd3Tag {
        Gd3Tag {
            track_name_en: "Green Hill Zone".to_owned(),
            game_name_en: "Sonic the Hedgehog".to_owned(),
            system_name_en: "Sega Mega Drive".to_owned(),
            track_author_en: "Masato Nakamura".to_owned(),
            release_date: "1991-07-26".to_owned(),
            ..Gd3Tag::default()
        }
    }

    /// A synthetic Mega Drive file: a YM2612 and an SN76489, a body of bytes
    /// this app cannot decode, and optionally a tag at the end.
    fn mega_drive(with_tag: bool) -> Vec<u8> {
        build(0x161, 0x100, MEGA_DRIVE_BODY, with_tag)
    }

    /// A YM2612 DAC write, a PSG write, a wait, and the end marker -- none of
    /// which the OPL command table can size.
    const MEGA_DRIVE_BODY: &[u8] = &[
        0x52, 0x28, 0xF0, // YM2612 port 0
        0x50, 0x9F, // SN76489
        0x61, 0x10, 0x27, // wait 10000
        0x80, // DAC write + wait 0
        0x66, // end of data
    ];

    fn build(version: u32, header_size: usize, body: &[u8], with_tag: bool) -> Vec<u8> {
        let mut header = vec![0u8; header_size];
        header[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut header, offset::VERSION, version);
        put_u32(
            &mut header,
            offset::DATA_OFFSET,
            (header_size - offset::DATA_OFFSET) as u32,
        );
        put_u32(&mut header, ChipKind::Ym2612.clock_offset(), 7_670_454);
        put_u32(&mut header, ChipKind::Sn76489.clock_offset(), 3_579_545);
        put_u32(&mut header, offset::TOTAL_SAMPLES, 10_000);

        let mut out = header;
        out.extend_from_slice(body);
        if with_tag {
            let gd3_at = out.len();
            put_u32(&mut out, offset::GD3, (gd3_at - offset::GD3) as u32);
            out.extend_from_slice(&write_gd3_tag(&tag()));
        }
        let eof = out.len();
        put_u32(&mut out, offset::EOF, (eof - offset::EOF) as u32);
        out
    }

    /// v1.00/1.01 stored every FM chip's clock in the (later) YM2413 field;
    /// the reader scans the first FM command to learn which chip the file
    /// means, as the reference's `ParseFileForFMClocks` does. A projection
    /// only: the raw header bytes are untouched.
    #[test]
    fn a_v101_file_gives_its_fm_clock_to_the_chip_it_writes() {
        let v101 = |body: &[u8]| {
            let mut header = vec![0u8; 0x40];
            header[..4].copy_from_slice(crate::vgm::io::MAGIC);
            put_u32(&mut header, offset::VERSION, 0x101);
            put_u32(&mut header, ChipKind::Ym2413.clock_offset(), 7_670_454);
            let mut out = header;
            out.extend_from_slice(body);
            let eof = out.len();
            put_u32(&mut out, offset::EOF, (eof - offset::EOF) as u32);
            out
        };
        // The first FM command is a YM2612 write: the clock moves there.
        let file = read("t.vgm", &v101(&[0x52, 0x28, 0xF1, 0x66])).unwrap();
        assert_eq!(file.chip_list(), "YM2612");
        assert_eq!(file.header.chips()[0].clock, 7_670_454);
        // A YM2151 write moves it there instead.
        let file = read("t.vgm", &v101(&[0x54, 0x28, 0xF1, 0x66])).unwrap();
        assert_eq!(file.chip_list(), "YM2151");
        // A genuine YM2413 write keeps the field's own meaning.
        let file = read("t.vgm", &v101(&[0x51, 0x28, 0xF1, 0x66])).unwrap();
        assert_eq!(file.chip_list(), "YM2413");
    }

    #[test]
    fn reads_a_file_whose_chips_the_editor_cannot_open() {
        let file = read("sonic.vgm", &mega_drive(true)).unwrap();
        assert_eq!(file.name, "sonic.vgm");
        assert_eq!(file.chip_list(), "SN76489, YM2612");
        assert!(!file.is_opl_only());
        assert_eq!(file.total_samples(), 10_000);
        assert_eq!(file.total_ms(), 227);
        assert_eq!(file.tag.as_ref(), Some(&tag()));
        assert_eq!(file.body.raw(), MEGA_DRIVE_BODY);
    }

    /// The timeline methods answer from the stream's own delays, not from the
    /// header's claim -- a lying header cannot put the cursor where the audio
    /// is not.
    #[test]
    fn the_timeline_reads_from_the_stream_not_the_header() {
        // Body rows: write, write, delay 10000, DAC write (delay 0) -- but a
        // header that swears the song is ten times longer.
        let mut bytes = mega_drive(false);
        put_u32(&mut bytes, offset::TOTAL_SAMPLES, 100_000);
        let file = read("sonic.vgm", &bytes).unwrap();

        assert_eq!(file.total_ms(), 2268, "the header's claim");
        assert_eq!(file.stream_total_ms(), 227, "the stream's fact");
        assert_eq!(file.ms_offset_at(0), Some(0));
        assert_eq!(file.ms_offset_at(2), Some(0), "the delay's own start");
        assert_eq!(file.ms_offset_at(3), Some(227), "after the delay");
        assert_eq!(file.ms_offset_at(4), Some(227), "len() is the total");
        assert_eq!(file.ms_offset_at(5), None);
        assert_eq!(file.index_and_ms_offset_at_pct(1.0), Some((3, 227)));
    }

    /// The point of the opaque body: commands the closed OPL table could not
    /// size pass through untouched.
    #[test]
    fn the_body_survives_commands_the_opl_reader_cannot_size() {
        let file = read("sonic.vgm", &mega_drive(true)).unwrap();
        assert_eq!(file.body.len(), MEGA_DRIVE_BODY.len());
    }

    #[test]
    fn an_unedited_file_round_trips_byte_for_byte() {
        for with_tag in [false, true] {
            let original = mega_drive(with_tag);
            let file = read("sonic.vgm", &original).unwrap();
            assert_eq!(write(&file).unwrap(), original, "with_tag {with_tag}");
        }
    }

    /// The real OPL2 capture goes through this reader too -- it is a
    /// VGM like any other, and pack mode reaches for this path when the editor
    /// declines a file.
    #[test]
    fn the_opl2_fixture_round_trips_through_the_chip_agnostic_path() {
        let file = read("lsl3.vgm", VGM_FIXTURE).unwrap();
        assert!(file.is_opl_only());
        assert_eq!(file.chip_list(), "YM3812");
        assert_eq!(file.total_samples(), 118_320);
        assert_eq!(write(&file).unwrap(), VGM_FIXTURE);
    }

    #[test]
    fn retagging_rewrites_only_the_tag() {
        let original = mega_drive(true);
        let mut file = read("sonic.vgm", &original).unwrap();
        file.tag.as_mut().unwrap().notes = "Ripped by nobody".to_owned();

        let written = write(&file).unwrap();
        let reread = read("sonic.vgm", &written).unwrap();
        assert_eq!(reread.tag.unwrap().notes, "Ripped by nobody");
        assert_eq!(reread.body, file.body, "the music is untouched");
        // Past the EOF and GD3 pointers, which a longer tag legitimately moves,
        // every header byte is the one the file arrived with.
        let after_pointers = offset::GD3 + 4;
        assert_eq!(
            &written[after_pointers..file.header.data_start()],
            &original[after_pointers..file.header.data_start()],
            "and so is the rest of the header"
        );
    }

    #[test]
    fn adding_a_tag_to_an_untagged_file() {
        let mut file = read("sonic.vgm", &mega_drive(false)).unwrap();
        assert!(file.tag.is_none());
        file.tag = Some(tag());

        let written = write(&file).unwrap();
        let reread = read("sonic.vgm", &written).unwrap();
        assert_eq!(reread.tag.as_ref(), Some(&tag()));
        assert_eq!(reread.body, file.body);

        let gd3_at = reread.header.gd3_offset().unwrap();
        assert_eq!(&written[gd3_at..gd3_at + 4], GD3_MAGIC);
    }

    #[test]
    fn removing_a_tag_zeroes_its_offset() {
        let mut file = read("sonic.vgm", &mega_drive(true)).unwrap();
        file.tag = None;
        let written = write(&file).unwrap();
        assert_eq!(u32_at(&written, offset::GD3), 0);
        assert_eq!(written, mega_drive(false));
    }

    #[test]
    fn the_eof_field_matches_the_bytes_written() {
        let file = read("sonic.vgm", &mega_drive(true)).unwrap();
        let written = write(&file).unwrap();
        assert_eq!(
            u32_at(&written, offset::EOF) as usize + offset::EOF,
            written.len()
        );
    }

    #[test]
    fn a_vgz_reads_and_writes() {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&mega_drive(true)).unwrap();
        let compressed = encoder.finish().unwrap();

        let file = read("sonic.vgz", &compressed).unwrap();
        assert_eq!(file.chip_list(), "SN76489, YM2612");

        let written = write_gzipped(&file).unwrap();
        assert!(is_gzipped(&written));
        let mut plain = Vec::new();
        GzDecoder::new(&written[..])
            .read_to_end(&mut plain)
            .unwrap();
        assert_eq!(plain, mega_drive(true));
    }

    /// Padding between the end-of-data marker and the tag lives in the body, so
    /// it survives rather than being silently dropped.
    #[test]
    fn padding_before_the_tag_is_kept_with_the_body() {
        let mut body = MEGA_DRIVE_BODY.to_vec();
        body.extend_from_slice(&[0u8; 16]);
        let original = build(0x161, 0x100, &body, true);

        let file = read("padded.vgm", &original).unwrap();
        assert_eq!(file.body.len(), body.len());
        assert_eq!(write(&file).unwrap(), original);
    }

    #[test]
    fn junk_after_the_declared_end_is_not_swallowed() {
        let mut bytes = mega_drive(false);
        let honest = bytes.len();
        bytes.extend_from_slice(b"trailing junk");

        let file = read("junk.vgm", &bytes).unwrap();
        assert_eq!(file.body.len(), honest - file.header.data_start());
        assert_eq!(write(&file).unwrap(), mega_drive(false));
    }

    #[test]
    fn a_truncated_file_still_opens_for_its_tags() {
        let mut bytes = mega_drive(false);
        bytes.truncate(bytes.len() - 4);
        let file = read("short.vgm", &bytes).unwrap();
        assert_eq!(file.chip_list(), "SN76489, YM2612");
        assert_eq!(
            file.body.raw(),
            &MEGA_DRIVE_BODY[..MEGA_DRIVE_BODY.len() - 4]
        );
    }

    #[test]
    fn a_minimal_header_with_data_at_0x60_opens() {
        // The shape the OPL reader rejects outright, for a file this app has no
        // core for.
        let mut header = vec![0u8; 0x60];
        header[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut header, offset::VERSION, 0x151);
        put_u32(&mut header, offset::DATA_OFFSET, (0x60 - 0x34) as u32);
        put_u32(&mut header, ChipKind::Ym3812.clock_offset(), 3_579_545);
        let mut bytes = header;
        bytes.extend_from_slice(&[0x5A, 0x20, 0x01, 0x66]);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);

        let file = read("minimal.vgm", &bytes).unwrap();
        assert_eq!(file.header.data_start(), 0x60);
        assert_eq!(file.chip_list(), "YM3812");
        assert_eq!(write(&file).unwrap(), bytes);
    }

    // -- deleting commands --------------------------------------------------

    /// A file whose stream is easy to reason about: a write, a 10000-sample
    /// wait, a write, a 20000-sample wait, a write. Loop at index 2.
    fn trimmable() -> Vec<u8> {
        const STREAM: &[u8] = &[
            0x52, 0x28, 0xF0, // 0: YM2612 write
            0x61, 0x10, 0x27, // 1: wait 10000
            0x50, 0x9F, // 2: SN76489 write   <- the loop
            0x61, 0x20, 0x4E, // 3: wait 20000
            0x52, 0x28, 0x00, // 4: YM2612 write
            0x66, // end
        ];
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x161);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x100 - offset::DATA_OFFSET) as u32,
        );
        put_u32(&mut bytes, ChipKind::Ym2612.clock_offset(), 7_670_454);
        put_u32(&mut bytes, ChipKind::Sn76489.clock_offset(), 3_579_545);
        put_u32(&mut bytes, offset::TOTAL_SAMPLES, 30_000);
        // The loop starts at the third command, six bytes into the stream.
        put_u32(
            &mut bytes,
            offset::LOOP_OFFSET,
            (0x100 + 6 - offset::LOOP_OFFSET) as u32,
        );
        put_u32(&mut bytes, offset::LOOP_NUM_SAMPLES, 20_000);
        bytes.extend_from_slice(STREAM);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);
        bytes
    }

    #[test]
    fn the_trimmable_fixture_reads_as_expected() {
        let file = read("t.vgm", &trimmable()).unwrap();
        assert_eq!(file.len(), 5);
        assert_eq!(file.loop_index(), Some(2));
        assert_eq!(file.stream().unwrap().total_samples(), 30_000);
        assert_eq!(write(&file).unwrap(), trimmable());
    }

    /// Deleting a command before the loop drags the loop's byte offset back
    /// with it, and shortens nothing.
    #[test]
    fn deleting_before_the_loop_moves_its_offset_but_not_its_length() {
        let mut file = read("t.vgm", &trimmable()).unwrap();
        file.delete_commands(&[0]); // the leading three-byte write

        assert_eq!(file.len(), 4);
        assert_eq!(file.loop_index(), Some(1));
        assert_eq!(
            file.header.loop_samples(),
            Some(20_000),
            "the loop is intact"
        );
        assert_eq!(file.header.total_samples(), 30_000, "no time was removed");
        assert_eq!(
            file.header.loop_offset(),
            Some(0x100 + 3),
            "three bytes earlier"
        );

        // And it survives the write: re-reading finds the same loop.
        let reread = read("t.vgm", &write(&file).unwrap()).unwrap();
        assert_eq!(reread.loop_index(), Some(1));
        assert_eq!(reread.header.loop_samples(), Some(20_000));
    }

    #[test]
    fn deleting_a_wait_inside_the_loop_shortens_the_song_and_the_loop() {
        let mut file = read("t.vgm", &trimmable()).unwrap();
        file.delete_commands(&[3]); // the 20000-sample wait, after the loop

        assert_eq!(file.loop_index(), Some(2), "unmoved");
        assert_eq!(file.header.total_samples(), 10_000);
        assert_eq!(file.header.loop_samples(), Some(0));
        assert_eq!(read("t.vgm", &write(&file).unwrap()).unwrap().len(), 4);
    }

    #[test]
    fn deleting_a_wait_before_the_loop_shortens_only_the_song() {
        let mut file = read("t.vgm", &trimmable()).unwrap();
        file.delete_commands(&[1]); // the 10000-sample wait
        assert_eq!(file.header.total_samples(), 20_000);
        assert_eq!(file.header.loop_samples(), Some(20_000));
        assert_eq!(file.loop_index(), Some(1));
    }

    #[test]
    fn deleting_from_the_loop_onward_clears_the_loop() {
        let mut file = read("t.vgm", &trimmable()).unwrap();
        file.delete_commands(&[2, 3, 4]);
        assert_eq!(file.loop_index(), None);
        assert_eq!(file.header.loop_offset(), None);
        assert_eq!(file.header.loop_samples(), None);
        assert_eq!(file.header.total_samples(), 10_000);
    }

    #[test]
    fn deleting_nothing_changes_nothing() {
        let mut file = read("t.vgm", &trimmable()).unwrap();
        assert!(!file.delete_commands(&[]));
        assert!(!file.delete_commands(&[99]), "out of range is ignored");
        assert_eq!(write(&file).unwrap(), trimmable(), "byte for byte");
    }

    /// Deleting a data block takes its whole payload -- it is one command, and
    /// the bytes after it must not be misread as commands of their own.
    #[test]
    fn deleting_a_data_block_removes_its_payload_too() {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x161);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x100 - offset::DATA_OFFSET) as u32,
        );
        put_u32(&mut bytes, ChipKind::Ym2612.clock_offset(), 7_670_454);
        bytes.extend_from_slice(&[0x67, 0x66, 0x00, 8, 0, 0, 0]);
        bytes.extend_from_slice(&[0xAB; 8]);
        bytes.extend_from_slice(&[0x62, 0x66]);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);

        let mut file = read("b.vgm", &bytes).unwrap();
        assert_eq!(file.len(), 2);
        file.delete_commands(&[0]);
        assert_eq!(file.len(), 1);
        assert_eq!(
            file.body.raw(),
            &[0x62, 0x66],
            "the block and all fifteen of its bytes are gone"
        );
    }

    #[test]
    fn a_delete_is_undoable_back_to_the_original_bytes() {
        use crate::undo::{DeleteCommands, UndoController};

        let original = trimmable();
        let mut file = read("t.vgm", &original).unwrap();
        let mut undo = UndoController::new();

        undo.execute(Box::new(DeleteCommands::new([0, 3])), &mut file);
        assert_eq!(file.len(), 3);
        assert_eq!(file.header.total_samples(), 10_000);

        undo.undo(&mut file);
        assert_eq!(file.len(), 5);
        assert_eq!(file.loop_index(), Some(2));
        assert_eq!(
            write(&file).unwrap(),
            original,
            "undo restores the file exactly, header included"
        );

        undo.redo(&mut file);
        assert_eq!(file.len(), 3);
        assert_eq!(file.header.total_samples(), 10_000);
    }

    /// The loop point itself being deleted loses information -- it slides onto
    /// its successor -- so undo must restore the captured header, not try to
    /// slide it back.
    #[test]
    fn undo_restores_a_loop_point_that_was_itself_deleted() {
        use crate::undo::{DeleteCommands, UndoController};

        let original = trimmable();
        let mut file = read("t.vgm", &original).unwrap();
        let mut undo = UndoController::new();

        undo.execute(Box::new(DeleteCommands::new([2])), &mut file);
        assert_eq!(file.loop_index(), Some(2), "slid onto the next command");

        undo.undo(&mut file);
        assert_eq!(write(&file).unwrap(), original);
    }

    // -- splicing rows in -----------------------------------------------------

    use crate::vgm::edit::{InsertSide, StreamEdit};

    fn insert(at: usize, rows: &[&[u8]], side: InsertSide) -> StreamEdit {
        StreamEdit::Insert {
            at,
            rows: rows.iter().map(|row| Box::from(*row)).collect(),
            side,
        }
    }

    fn replace(index: usize, bytes: &[u8]) -> StreamEdit {
        StreamEdit::Replace {
            index,
            bytes: Box::from(bytes),
        }
    }

    /// Changing a write's value swaps its one data byte and nothing else.
    #[test]
    fn replacing_a_write_changes_only_its_bytes() {
        let original = trimmable();
        let mut file = read("t.vgm", &original).unwrap();
        let removed = file.splice(&replace(0, &[0x52, 0x28, 0x0F])).unwrap();
        assert_eq!(removed.as_deref(), Some(&[0x52, 0x28, 0xF0][..]));

        let written = write(&file).unwrap();
        let differing: Vec<usize> = (0..original.len())
            .filter(|&at| written[at] != original[at])
            .collect();
        assert_eq!(written.len(), original.len());
        assert_eq!(differing, [0x100 + 2], "the data byte alone");
    }

    /// A wait edited longer moves the song's length, and the loop's when it
    /// is inside it; edited from short to long form, it moves later offsets.
    #[test]
    fn replacing_a_wait_retimes_the_song_and_the_loop() {
        let mut file = read("t.vgm", &trimmable()).unwrap();
        file.splice(&replace(3, &[0x61, 0x30, 0x75])).unwrap(); // 30000
        assert_eq!(file.header.total_samples(), 40_000);
        assert_eq!(file.header.loop_samples(), Some(30_000));
        assert_eq!(file.loop_index(), Some(2));

        let mut file = read("t.vgm", &trimmable()).unwrap();
        file.splice(&replace(1, &[0x70])).unwrap(); // wait 1, two bytes shorter
        assert_eq!(file.header.total_samples(), 20_001);
        assert_eq!(file.header.loop_samples(), Some(20_000));
        assert_eq!(file.loop_index(), Some(2));
        assert_eq!(file.header.loop_offset(), Some(0x100 + 4));
    }

    #[test]
    fn a_row_inserted_on_the_loop_point_joins_the_row_beside_it() {
        // Above the loop's first row: in the loop, which now starts with it.
        let mut file = read("t.vgm", &trimmable()).unwrap();
        file.splice(&insert(2, &[&[0x52, 0x28, 0x01]], InsertSide::Above))
            .unwrap();
        assert_eq!(file.len(), 6);
        assert_eq!(file.loop_index(), Some(2));
        assert_eq!(
            file.stream().unwrap().raw_command(2),
            Some(&[0x52, 0x28, 0x01][..])
        );

        // Below the row before it: outside, and the loop still starts on its
        // own row.
        let mut file = read("t.vgm", &trimmable()).unwrap();
        file.splice(&insert(2, &[&[0x52, 0x28, 0x01]], InsertSide::Below))
            .unwrap();
        assert_eq!(file.loop_index(), Some(3));
        assert_eq!(
            file.stream().unwrap().raw_command(3),
            Some(&[0x50, 0x9F][..])
        );

        // A write takes no time, so neither length moves.
        assert_eq!(file.header.total_samples(), 30_000);
        assert_eq!(file.header.loop_samples(), Some(20_000));
        let reread = read("t.vgm", &write(&file).unwrap()).unwrap();
        assert_eq!(reread.loop_index(), Some(3));
    }

    #[test]
    fn rows_go_in_before_the_end_marker() {
        let mut file = read("t.vgm", &trimmable()).unwrap();
        file.splice(&insert(
            5,
            &[&[0x52, 0x28, 0x01], &[0x71]],
            InsertSide::Below,
        ))
        .unwrap();
        assert_eq!(file.len(), 7);
        assert_eq!(file.header.total_samples(), 30_002);
        assert_eq!(
            file.header.loop_samples(),
            Some(20_002),
            "the loop ran to the end"
        );
        assert!(file.body.raw().ends_with(&[0x52, 0x28, 0x01, 0x71, 0x66]));
    }

    /// A loop that stops short keeps stopping on its own row, whichever side
    /// of it rows go in.
    #[test]
    fn a_short_loop_end_stays_on_its_row() {
        // Rows: 0 write, 1 wait 100, 2 write <- loop, 3 wait 200,
        // 4 write <- end, 5 wait 300.
        let stream: &[u8] = &[
            0x5A, 0x20, 0x01, 0x61, 100, 0, 0x5A, 0x20, 0x02, 0x61, 200, 0, 0x5A, 0x20, 0x03, 0x61,
            0x2C, 0x01, 0x66,
        ];
        let base = {
            let mut bytes = vec![0u8; 0x100];
            bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
            put_u32(&mut bytes, offset::VERSION, 0x161);
            put_u32(
                &mut bytes,
                offset::DATA_OFFSET,
                (0x100 - offset::DATA_OFFSET) as u32,
            );
            put_u32(&mut bytes, ChipKind::Ym3812.clock_offset(), 3_579_545);
            put_u32(&mut bytes, offset::TOTAL_SAMPLES, 600);
            bytes.extend_from_slice(stream);
            let eof = bytes.len();
            put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);
            let mut file = read("s.vgm", &bytes).unwrap();
            file.set_loop_rows(Some(2), Some(4));
            file
        };
        assert_eq!(base.loop_end_index(), Some(4));
        assert_eq!(base.header.loop_samples(), Some(200));

        for (at, side, end) in [
            (1, InsertSide::Above, 5),
            (3, InsertSide::Above, 5),
            (4, InsertSide::Below, 5),
            (4, InsertSide::Above, 4),
            (5, InsertSide::Above, 4),
        ] {
            let mut file = base.clone();
            file.splice(&insert(at, &[&[0x71]], side)).unwrap();
            assert_eq!(file.loop_end_index(), Some(end), "at {at} {side:?}");
            let inside = usize::from(at > 2 && end == 5) * 2;
            assert_eq!(
                file.header.loop_samples(),
                Some(200 + inside as u32),
                "at {at} {side:?}"
            );
        }
    }

    #[test]
    fn a_splice_that_is_not_one_command_is_refused() {
        let original = trimmable();
        let mut file = read("t.vgm", &original).unwrap();
        assert!(file.splice(&replace(9, &[0x71])).is_err(), "no such row");
        assert!(
            file.splice(&replace(0, &[0x52, 0x28])).is_err(),
            "cut short"
        );
        assert!(
            file.splice(&replace(0, &[0x71, 0x71])).is_err(),
            "two commands"
        );
        assert!(
            file.splice(&insert(6, &[&[0x71]], InsertSide::Above))
                .is_err()
        );
        assert!(file.splice(&insert(0, &[], InsertSide::Above)).is_err());
        assert!(
            file.splice(&insert(0, &[&[0x66]], InsertSide::Above))
                .is_err()
        );
        assert_eq!(write(&file).unwrap(), original, "nothing was changed");
    }

    #[test]
    fn a_splice_is_undoable_back_to_the_original_bytes() {
        use crate::undo::{SpliceCommands, UndoController};

        let original = trimmable();
        for edit in [
            replace(3, &[0x70]),
            replace(2, &[0x50, 0x80]),
            insert(
                2,
                &[&[0x52, 0x28, 0x01], &[0x61, 0x00, 0x01]],
                InsertSide::Above,
            ),
            insert(2, &[&[0x52, 0x28, 0x01]], InsertSide::Below),
            insert(5, &[&[0x71]], InsertSide::Below),
        ] {
            let mut file = read("t.vgm", &original).unwrap();
            let mut undo = UndoController::new();
            undo.execute(
                Box::new(SpliceCommands::new("Edit", edit.clone())),
                &mut file,
            );
            let edited = write(&file).unwrap();
            assert_ne!(edited, original, "{edit:?}");

            undo.undo(&mut file);
            assert_eq!(write(&file).unwrap(), original, "undo of {edit:?}");
            undo.redo(&mut file);
            assert_eq!(write(&file).unwrap(), edited, "redo of {edit:?}");
        }
    }

    /// A header whose lengths are a sample off its stream (a rounding writer;
    /// two such rips are in the corpus) keeps its own claims: a splice moves
    /// them by the time it adds or takes away, and corrects nothing else --
    /// that is Fix Header's job.
    #[test]
    fn a_splice_moves_the_headers_lengths_by_its_own_time_only() {
        let mut bytes = trimmable();
        put_u32(&mut bytes, offset::TOTAL_SAMPLES, 29_999);
        put_u32(&mut bytes, offset::LOOP_NUM_SAMPLES, 19_999);
        let file = read("t.vgm", &bytes).unwrap();
        assert_eq!(
            file.loop_end_index(),
            None,
            "short of the stream, but on no row"
        );

        // A write takes no time: neither length moves.
        let mut written = file.clone();
        written
            .splice(&insert(3, &[&[0x52, 0x28, 0x01]], InsertSide::Above))
            .unwrap();
        assert_eq!(written.header.total_samples(), 29_999);
        assert_eq!(written.header.loop_samples(), Some(19_999));

        // A wait inside the loop moves both by what it changed.
        let mut waited = file.clone();
        waited.splice(&replace(3, &[0x61, 0x30, 0x75])).unwrap(); // +10000
        assert_eq!(waited.header.total_samples(), 39_999);
        assert_eq!(waited.header.loop_samples(), Some(29_999));

        // Before the loop: the song's length only.
        let mut intro = file;
        intro.splice(&replace(1, &[0x70])).unwrap(); // 10000 -> 1
        assert_eq!(intro.header.total_samples(), 20_000);
        assert_eq!(intro.header.loop_samples(), Some(19_999));
    }

    /// Undo puts back what the splice moved -- the loop and the length -- and
    /// nothing else: a header change made since (the metadata dialog's, which
    /// is not undoable) survives it.
    #[test]
    fn undoing_a_splice_keeps_a_later_header_change() {
        use crate::undo::{SpliceCommands, UndoController};

        let mut file = read("t.vgm", &trimmable()).unwrap();
        let mut undo = UndoController::new();
        undo.execute(
            Box::new(SpliceCommands::new(
                "Edit",
                insert(0, &[&[0x52, 0x28, 0x01]], InsertSide::Above),
            )),
            &mut file,
        );
        assert!(file.header.set_loop_counts(2, 0x20));
        assert!(file.header.set_volume_modifier(0x10));

        undo.undo(&mut file);
        assert_eq!(
            (file.header.loop_base(), file.header.loop_modifier()),
            (2, 0x20)
        );
        assert_eq!(file.header.volume_modifier(), 0x10);
        assert_eq!(file.loop_index(), Some(2), "the loop is back on its row");
        assert_eq!(file.len(), 5);
    }

    /// A loop-length field left set beside a zero loop offset -- "no loop" to
    /// the spec, but bytes all the same -- comes back exactly.
    #[test]
    fn undoing_a_splice_restores_the_stored_fields_verbatim() {
        use crate::undo::{SpliceCommands, UndoController};

        let mut bytes = trimmable();
        put_u32(&mut bytes, offset::LOOP_OFFSET, 0);
        let mut file = read("t.vgm", &bytes).unwrap();
        assert_eq!(file.header.loop_offset(), None);
        let mut undo = UndoController::new();
        undo.execute(
            Box::new(SpliceCommands::new("Edit", replace(3, &[0x70]))),
            &mut file,
        );
        undo.undo(&mut file);
        assert_eq!(write(&file).unwrap(), bytes);
    }

    /// An OPL write added to an OPL file leaves it an OPL file.
    /// [`trimmable`]'s stream behind a 0x40-byte v1.50 header: one a version
    /// upgrade has to grow, moving the data (and the loop pointer) later.
    fn trimmable_short_header() -> Vec<u8> {
        let long = trimmable();
        let mut bytes = long[..0x40].to_vec();
        put_u32(&mut bytes, offset::VERSION, 0x150);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x40 - offset::DATA_OFFSET) as u32,
        );
        put_u32(
            &mut bytes,
            offset::LOOP_OFFSET,
            (0x40 + 6 - offset::LOOP_OFFSET) as u32,
        );
        bytes.extend_from_slice(&long[0x100..]);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);
        bytes
    }

    /// A header change made between an edit and its undo -- here a version
    /// upgrade, which grows the header and moves the data later -- must not
    /// be written over with the loop pointer from before it.
    #[test]
    fn undoing_a_splice_after_the_header_grew_keeps_the_loop() {
        use crate::undo::{SpliceCommands, UndoController};

        let mut file = read("t.vgm", &trimmable_short_header()).unwrap();
        assert_eq!(file.loop_index(), Some(2));
        let mut undo = UndoController::new();
        undo.execute(
            Box::new(SpliceCommands::new(
                "Edit",
                insert(0, &[&[0x52, 0x28, 0x01]], InsertSide::Above),
            )),
            &mut file,
        );
        file = crate::vgm::version::retarget(&file, 0x161).unwrap();
        assert_eq!(file.header.data_start(), 0x80, "the header grew");
        assert_eq!(file.loop_index(), Some(3));

        undo.undo(&mut file);
        assert_eq!(file.len(), 5);
        assert_eq!(file.loop_index(), Some(2), "the loop is still on its row");
        assert_eq!(file.header.loop_samples(), Some(20_000));
        assert_eq!(file.header.data_start(), 0x80, "and the upgrade stands");
    }

    /// A length corrected between an edit and its undo (Fix Header) stays
    /// corrected: undo takes back only the edit's own time.
    #[test]
    fn undoing_a_splice_keeps_a_later_length_correction() {
        use crate::undo::{SpliceCommands, UndoController};

        let mut file = read("t.vgm", &trimmable()).unwrap();
        let mut undo = UndoController::new();
        undo.execute(
            Box::new(SpliceCommands::new("Edit", replace(3, &[0x70]))), // 20000 -> 1
            &mut file,
        );
        assert_eq!(file.header.total_samples(), 10_001);
        file.header.set_total_samples(12_345);

        undo.undo(&mut file);
        assert_eq!(file.header.total_samples(), 12_345 + 19_999);
        assert_eq!(file.header.loop_samples(), Some(20_000));
    }

    /// Deleting keeps the header's own claims the way a splice does: a
    /// write deleted (no time) leaves a loop length a sample off its stream
    /// as it was.
    #[test]
    fn a_delete_moves_the_headers_lengths_by_its_own_time_only() {
        let mut bytes = trimmable();
        put_u32(&mut bytes, offset::TOTAL_SAMPLES, 29_999);
        put_u32(&mut bytes, offset::LOOP_NUM_SAMPLES, 19_999);
        let mut file = read("t.vgm", &bytes).unwrap();
        file.delete_commands(&[4]); // the last write, inside the loop
        assert_eq!(file.header.total_samples(), 29_999);
        assert_eq!(file.header.loop_samples(), Some(19_999));
        file.delete_commands(&[3]); // the loop's wait
        assert_eq!(file.header.total_samples(), 9_999);
        assert_eq!(file.header.loop_samples(), Some(0));
    }

    /// Undoing a delete after the header grew keeps the loop on its row, as
    /// undoing a splice does.
    #[test]
    fn undoing_a_delete_after_the_header_grew_keeps_the_loop() {
        use crate::undo::{DeleteCommands, UndoController};

        let mut file = read("t.vgm", &trimmable_short_header()).unwrap();
        let mut undo = UndoController::new();
        undo.execute(Box::new(DeleteCommands::new([0])), &mut file);
        assert_eq!(file.loop_index(), Some(1));
        file = crate::vgm::version::retarget(&file, 0x161).unwrap();
        assert_eq!(file.header.data_start(), 0x80);

        undo.undo(&mut file);
        assert_eq!(file.len(), 5);
        assert_eq!(file.loop_index(), Some(2), "the loop is still on its row");
        assert_eq!(file.header.loop_samples(), Some(20_000));
    }

    /// An OPL2 file whose loop stops short: rows 0 write, 1 wait 100,
    /// 2 write <- loop, 3 wait 200, 4 write <- end, 5 wait 300.
    fn short_loop() -> VgmFile {
        let stream: &[u8] = &[
            0x5A, 0x20, 0x01, 0x61, 100, 0, 0x5A, 0x20, 0x02, 0x61, 200, 0, 0x5A, 0x20, 0x03, 0x61,
            0x2C, 0x01, 0x66,
        ];
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x161);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x100 - offset::DATA_OFFSET) as u32,
        );
        put_u32(&mut bytes, ChipKind::Ym3812.clock_offset(), 3_579_545);
        put_u32(&mut bytes, offset::TOTAL_SAMPLES, 600);
        bytes.extend_from_slice(stream);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);
        let mut file = read("s.vgm", &bytes).unwrap();
        file.set_loop_rows(Some(2), Some(4));
        file
    }

    /// The undo paths taken when the header changed since the edit carry a
    /// loop that stops short as well as one that runs to the end: point and
    /// end back on their rows, the loop its own length.
    #[test]
    fn undo_after_a_header_change_keeps_a_short_loop() {
        use crate::undo::{DeleteCommands, SpliceCommands, UndoableCommand};

        let check = |command: &mut dyn UndoableCommand<VgmFile>, what: &str| {
            let mut file = short_loop();
            command.apply(&mut file);
            file.header.set_total_samples(9_999); // Fix Header, say
            command.revert(&mut file);
            assert_eq!(file.len(), 6, "{what}");
            assert_eq!(file.loop_index(), Some(2), "{what}");
            assert_eq!(file.loop_end_index(), Some(4), "{what}");
            assert_eq!(file.header.loop_samples(), Some(200), "{what}");
        };
        check(
            &mut SpliceCommands::new("Edit", insert(3, &[&[0x71]], InsertSide::Above)),
            "a wait inserted inside it",
        );
        check(
            &mut SpliceCommands::new("Edit", insert(0, &[&[0x71]], InsertSide::Above)),
            "a wait inserted before it",
        );
        check(
            &mut SpliceCommands::new("Edit", replace(3, &[0x61, 0x90, 0x01])),
            "its wait lengthened",
        );
        check(&mut DeleteCommands::new([0, 1]), "rows deleted before it");
        check(&mut DeleteCommands::new([5]), "a row deleted after it");
    }

    /// A loop point whose own row was deleted slid onto its successor; when
    /// the header changed between the delete and its undo, the loop still
    /// goes back onto the row put back, not the one after it.
    #[test]
    fn undoing_a_delete_of_the_loop_row_after_a_header_change_restores_it() {
        use crate::undo::{DeleteCommands, UndoController};

        let mut file = read("t.vgm", &trimmable()).unwrap();
        let mut undo = UndoController::new();
        undo.execute(Box::new(DeleteCommands::new([2])), &mut file); // the loop row
        assert_eq!(file.loop_index(), Some(2), "slid onto the next row");
        file.header.set_total_samples(12_345); // Fix Header, say

        undo.undo(&mut file);
        assert_eq!(file.len(), 5);
        assert_eq!(file.loop_index(), Some(2), "back on the row put back");
        assert_eq!(file.header.loop_samples(), Some(20_000));
    }

    /// Undoing (and redoing) an edit that swaps the whole file -- Optimize,
    /// Crop, Edit Instruments -- takes back the edit, not the metadata changes
    /// made since: a version upgrade, a volume modifier, the tag.
    #[test]
    fn undoing_a_whole_file_edit_keeps_later_metadata() {
        use crate::undo::{ReplaceVgm, UndoController};

        let mut file = read("t.vgm", &trimmable_short_header()).unwrap();
        let mut edited = file.clone();
        edited.delete_commands(&[0]);
        let mut undo = UndoController::new();
        undo.execute(Box::new(ReplaceVgm::new("Optimize VGM", edited)), &mut file);

        file = crate::vgm::version::retarget(&file, 0x161).unwrap();
        assert!(file.header.set_volume_modifier(0x10));
        file.tag = Some(Gd3Tag {
            track_name_en: "Kept".to_owned(),
            ..Gd3Tag::default()
        });
        let kept = |file: &VgmFile| {
            (
                file.header.version(),
                file.header.volume_modifier(),
                file.tag.as_ref().map(|tag| tag.track_name_en.clone()),
            )
        };
        let expected = (0x161, 0x10, Some("Kept".to_owned()));

        undo.undo(&mut file);
        assert_eq!(file.len(), 5, "the edit is undone");
        assert_eq!(kept(&file), expected);
        assert_eq!(file.loop_index(), Some(2));

        undo.redo(&mut file);
        assert_eq!(file.len(), 4, "and redone");
        assert_eq!(kept(&file), expected);
        assert_eq!(file.loop_index(), Some(1));
    }

    #[test]
    fn an_opl_write_spliced_into_an_opl_file_keeps_it_opl() {
        let mut file = read("lsl3.vgm", VGM_FIXTURE).unwrap();
        assert!(file.is_opl());
        file.splice(&insert(0, &[&[0x5A, 0xB0, 0x00]], InsertSide::Above))
            .unwrap();
        assert!(file.is_opl());
    }

    // -- crop and delete-region ---------------------------------------------

    /// A Mega Drive stream with configuration up front and music after, so a
    /// crop has real state to carry across.
    ///
    /// ```text
    /// 0: YM2612 0x22 <- 0x08   LFO on          (configuration)
    /// 1: YM2612 0x27 <- 0x00   channel 3 mode  (configuration)
    /// 2: SN76489 <- 0x9F       PSG volume      (configuration)
    /// 3: wait 10000
    /// 4: YM2612 0x28 <- 0xF0   key on          (music)
    /// 5: wait 20000
    /// 6: YM2612 0x28 <- 0x00   key off
    /// 7: wait 735
    /// ```
    fn configured() -> Vec<u8> {
        const STREAM: &[u8] = &[
            0x52, 0x22, 0x08, //
            0x52, 0x27, 0x00, //
            0x50, 0x9F, //
            0x61, 0x10, 0x27, //
            0x52, 0x28, 0xF0, //
            0x61, 0x20, 0x4E, //
            0x52, 0x28, 0x00, //
            0x62, //
            0x66,
        ];
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x161);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x100 - offset::DATA_OFFSET) as u32,
        );
        put_u32(&mut bytes, ChipKind::Ym2612.clock_offset(), 7_670_454);
        put_u32(&mut bytes, ChipKind::Sn76489.clock_offset(), 3_579_545);
        put_u32(&mut bytes, offset::TOTAL_SAMPLES, 30_735);
        bytes.extend_from_slice(STREAM);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);
        bytes
    }

    /// The state a stream leaves the chips in, for comparing before and after.
    fn state_of(file: &VgmFile) -> Vec<(String, u16)> {
        let stream = file.stream().unwrap();
        let mut cells: Vec<(String, u16)> = Vec::new();
        for index in 0..stream.len() {
            if let Some(VgmCommand::Write { target, addr, data }) = stream.get(index) {
                let key = format!("{} {addr:#06X}", target.label());
                match cells.iter_mut().find(|(name, _)| *name == key) {
                    Some(cell) => cell.1 = data,
                    None => cells.push((key, data)),
                }
            }
        }
        cells.sort();
        cells
    }

    /// The hard requirement: cropping a VGM for chips this app has no core for.
    /// The music that survives must meet the chips configured as they were.
    #[test]
    fn cropping_a_non_opl_vgm_carries_the_configuration_across() {
        let original = read("md.vgm", &configured()).unwrap();
        assert!(!original.is_opl(), "no OPL, and no core for these chips");
        let full_state = state_of(&original);

        let mut cropped = original.clone();
        // Keep the music (rows 4..8), throwing away the configuration.
        let report = cropped.crop_to_region(4, 8).expect("a real region");
        assert_eq!(report.unmodelled, 0);
        assert_eq!(report.restored, 3, "two YM2612 registers and the PSG");

        // Every register the discarded head had set is set again.
        assert_eq!(
            state_of(&cropped),
            full_state,
            "the chips end up where they were"
        );
        // And the kept music is still there, in order.
        let stream = cropped.stream().unwrap();
        assert_eq!(stream.len(), 3 + 4, "the restore, then the four kept rows");
        assert_eq!(stream.describe(3), "YM2612 0x0028 <- 0xF0");
        assert_eq!(stream.describe(4), "delay 20000");
        assert_eq!(
            cropped.header.total_samples(),
            20_735,
            "the header follows what is left"
        );
    }

    /// A restore never invents a write: the bytes are the source's own, so the
    /// cropped file is still a valid VGM that reads back identically.
    #[test]
    fn a_cropped_file_round_trips() {
        let mut file = read("md.vgm", &configured()).unwrap();
        file.crop_to_region(4, 8);
        let written = write(&file).unwrap();
        let reread = read("md.vgm", &written).unwrap();
        assert_eq!(reread.body, file.body);
        assert_eq!(reread.header.total_samples(), 20_735);
        assert_eq!(write(&reread).unwrap(), written);
    }

    /// Cutting the middle out: what follows the seam must meet the chips in the
    /// state the removed span would have left them.
    #[test]
    fn deleting_a_region_bridges_the_seam_with_the_state_it_changed() {
        let original = read("md.vgm", &configured()).unwrap();
        let full_state = state_of(&original);

        let mut edited = original.clone();
        // Remove the configuration and the first note (rows 0..5).
        let report = edited.delete_region(0, 5).expect("a real region");
        // The two YM2612 configuration registers, the PSG, and the key-on the
        // span ended on -- which re-attacks, as it does in `vgm_trim`.
        assert_eq!(report.restored, 4);

        assert_eq!(
            state_of(&edited),
            full_state,
            "the chips still reach the same state"
        );
        assert_eq!(edited.header.total_samples(), 20_735);
    }

    /// Only what *changed* crosses the seam. A span that rewrote a register
    /// with the value it already held contributes nothing.
    #[test]
    fn a_deleted_region_that_changed_nothing_adds_nothing() {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x161);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x100 - offset::DATA_OFFSET) as u32,
        );
        put_u32(&mut bytes, ChipKind::Ym2612.clock_offset(), 7_670_454);
        bytes.extend_from_slice(&[
            0x52, 0x28, 0x01, // 0
            0x62, // 1
            0x52, 0x28, 0x01, // 2: the same value again
            0x62, // 3
            0x52, 0x30, 0x71, // 4
            0x66,
        ]);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);

        let mut file = read("x.vgm", &bytes).unwrap();
        file.delete_region(2, 4).unwrap();
        let stream = file.stream().unwrap();
        assert_eq!(stream.len(), 3, "rows 0 and 1, then row 4 -- no patch");
        assert_eq!(stream.describe(2), "YM2612 0x0030 <- 0x71");
    }

    /// A data block loaded before the crop point comes back: the banks are
    /// cumulative, so the music after the cut still indexes it.
    #[test]
    fn cropping_keeps_a_data_block_the_discarded_head_loaded() {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x161);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x100 - offset::DATA_OFFSET) as u32,
        );
        put_u32(&mut bytes, ChipKind::Ym2612.clock_offset(), 7_670_454);
        bytes.extend_from_slice(&[0x67, 0x66, 0x00, 4, 0, 0, 0, 1, 2, 3, 4]); // 0
        bytes.extend_from_slice(&[0x62]); // 1
        bytes.extend_from_slice(&[0x80]); // 2: a DAC write, which reads the bank
        bytes.extend_from_slice(&[0x62]); // 3
        bytes.push(0x66);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);

        let mut file = read("dac.vgm", &bytes).unwrap();
        file.crop_to_region(2, 4).unwrap();
        let stream = file.stream().unwrap();
        assert_eq!(
            stream.describe(0),
            "data block 0x00 (uncompressed stream), 4 bytes",
            "the block is re-emitted first"
        );
        assert_eq!(stream.len(), 3, "the block, the DAC write, the wait");
    }

    #[test]
    fn a_loop_inside_a_cropped_region_moves_with_it() {
        let mut bytes = configured();
        // Loop at row 6 (the key-off), inside the region kept below.
        let source = read("md.vgm", &bytes).unwrap();
        let at = source.header.data_start() + source.stream().unwrap().byte_offset(6).unwrap();
        put_u32(
            &mut bytes,
            offset::LOOP_OFFSET,
            (at - offset::LOOP_OFFSET) as u32,
        );
        put_u32(&mut bytes, offset::LOOP_NUM_SAMPLES, 735);

        let mut file = read("md.vgm", &bytes).unwrap();
        assert_eq!(file.loop_index(), Some(6));
        file.crop_to_region(4, 8).unwrap();
        // Three restored rows, then old 4,5,6 -> the loop lands on row 5.
        assert_eq!(file.loop_index(), Some(5));
        assert_eq!(file.header.loop_samples(), Some(735));
    }

    #[test]
    fn a_loop_starting_in_the_cropped_head_clamps_to_the_kept_region() {
        // A full-tail loop from row 0. Cropping to rows 4..8 removes the
        // 10000-sample head from *inside* the loop, so the start clamps to the
        // first kept row and the loop shortens by exactly what was discarded.
        let mut bytes = configured();
        let source = read("md.vgm", &bytes).unwrap();
        let at = source.header.data_start() + source.stream().unwrap().byte_offset(0).unwrap();
        put_u32(
            &mut bytes,
            offset::LOOP_OFFSET,
            (at - offset::LOOP_OFFSET) as u32,
        );
        put_u32(&mut bytes, offset::LOOP_NUM_SAMPLES, 30_735);

        let mut file = read("md.vgm", &bytes).unwrap();
        file.crop_to_region(4, 8).unwrap();
        assert!(file.loop_index().is_some(), "the loop start clamped");
        assert_eq!(
            file.header.loop_samples(),
            Some(20_735),
            "shortened by the 10000-sample head the crop removed from inside it"
        );
    }

    /// A loop pointing wholly *past* the kept region has nothing left to clamp
    /// to -- every one of its samples was discarded -- so it clears.
    #[test]
    fn a_loop_wholly_past_a_cropped_region_is_dropped() {
        let mut bytes = configured();
        let source = read("md.vgm", &bytes).unwrap();
        let at = source.header.data_start() + source.stream().unwrap().byte_offset(6).unwrap();
        put_u32(
            &mut bytes,
            offset::LOOP_OFFSET,
            (at - offset::LOOP_OFFSET) as u32,
        );
        put_u32(&mut bytes, offset::LOOP_NUM_SAMPLES, 735);

        let mut file = read("md.vgm", &bytes).unwrap();
        file.crop_to_region(0, 4).unwrap();
        assert_eq!(file.loop_index(), None, "it pointed into the cut tail");
        assert_eq!(file.header.loop_offset(), None);
    }

    /// A short loop wholly inside the *discarded head*: its clamped start and
    /// clamped end converge on the first kept row, and the degenerate pair
    /// clears rather than surviving as a zero-sample (or widened) loop.
    #[test]
    fn a_loop_wholly_in_the_cropped_head_is_dropped() {
        let mut file = read("md.vgm", &configured()).unwrap();
        file.set_loop_rows(Some(3), Some(5)); // 10000 samples, all in rows 3..5
        assert_eq!(file.header.loop_samples(), Some(10_000));

        file.crop_to_region(5, 8).unwrap();
        assert_eq!(file.loop_index(), None, "none of the loop survived");
        assert_eq!(file.header.loop_offset(), None);
    }

    #[test]
    fn a_loop_after_a_deleted_region_slides_to_the_new_seam() {
        let mut bytes = configured();
        let source = read("md.vgm", &bytes).unwrap();
        let at = source.header.data_start() + source.stream().unwrap().byte_offset(6).unwrap();
        put_u32(
            &mut bytes,
            offset::LOOP_OFFSET,
            (at - offset::LOOP_OFFSET) as u32,
        );
        put_u32(&mut bytes, offset::LOOP_NUM_SAMPLES, 735);

        let mut file = read("md.vgm", &bytes).unwrap();
        file.delete_region(3, 5).unwrap(); // the first wait and the key-on
        assert_eq!(
            file.stream().unwrap().describe(file.loop_index().unwrap()),
            "YM2612 0x0028 <- 0x00",
            "the loop still points at the key-off it pointed at"
        );
    }

    #[test]
    fn an_empty_or_backwards_region_does_nothing() {
        let mut file = read("md.vgm", &configured()).unwrap();
        assert!(file.crop_to_region(4, 4).is_none());
        assert!(file.crop_to_region(5, 2).is_none());
        assert!(file.delete_region(4, 4).is_none());
        assert_eq!(write(&file).unwrap(), configured(), "byte for byte");
    }

    /// A crop past a command whose state cannot be replayed says so, rather
    /// than refusing the edit or pretending it restored everything.
    #[test]
    fn a_crop_past_an_unmodelled_command_reports_it() {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x161);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x100 - offset::DATA_OFFSET) as u32,
        );
        put_u32(&mut bytes, ChipKind::Ym2612.clock_offset(), 7_670_454);
        bytes.extend_from_slice(&[0x68, 0x66, 0x01, 1, 2, 3, 4, 5, 6, 7, 8, 9]); // 0
        bytes.extend_from_slice(&[0x52, 0x28, 0x01]); // 1
        bytes.extend_from_slice(&[0x62, 0x62]); // 2, 3
        bytes.push(0x66);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);

        let mut file = read("ram.vgm", &bytes).unwrap();
        let report = file.crop_to_region(2, 4).unwrap();
        assert_eq!(report.unmodelled, 1, "the PCM RAM write cannot be replayed");
        assert_eq!(report.restored, 1, "the register write can");
    }

    /// The same path serves an OPL VGM -- there is one crop, not an OPL one and
    /// another. The projection survives it, so the file is still an OPL file.
    #[test]
    fn cropping_an_opl_vgm_keeps_it_an_opl_vgm() {
        let original = read("lsl3.vgm", VGM_FIXTURE).unwrap();
        assert!(original.is_opl());
        let full_state = state_of(&original);
        let rows = original.len();

        let mut file = original.clone();
        file.crop_to_region(10, rows).unwrap();
        assert!(file.is_opl(), "still OPL after the crop");
        assert_eq!(
            state_of(&file),
            full_state,
            "the registers the head had set are set again"
        );
        // The head is gone, so the song is shorter by exactly its waits -- even
        // though the restore put a comparable number of *rows* back.
        let head_samples = original.stream().unwrap().total_samples()
            - original.stream().unwrap().samples_from(10);
        assert_eq!(
            u64::from(file.header.total_samples()),
            u64::from(original.header.total_samples()) - head_samples
        );
    }

    // -- optimising ----------------------------------------------------------

    /// A file with nothing to gain is left alone *byte for byte*. Re-spelling a
    /// run of delays at the same length is not an improvement, and rewriting a
    /// file to no purpose would make an already-optimal rip show up as modified.
    #[test]
    fn an_already_optimal_file_is_untouched() {
        // Two short waits whose merged encoding is the same two bytes in the
        // other order.
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x161);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x100 - offset::DATA_OFFSET) as u32,
        );
        put_u32(&mut bytes, ChipKind::Ym2612.clock_offset(), 7_670_454);
        bytes.extend_from_slice(&[0x52, 0x22, 0x08, 0x7F, 0x78, 0x52, 0x23, 0x09, 0x66]);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);

        let mut file = read("x.vgm", &bytes).unwrap();
        assert_eq!(file.optimize(), None, "there is nothing to gain");
        assert_eq!(write(&file).unwrap(), bytes, "so nothing changed");
    }

    /// And when there *is* something to gain, both halves run: the repeated
    /// write goes, and the delays it separated are merged into one.
    #[test]
    fn optimizing_strips_a_write_and_merges_the_delays_it_separated() {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x161);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x100 - offset::DATA_OFFSET) as u32,
        );
        // A chip the built-in optimiser drops redundant writes from:
        // the YMZ280B, whose registers are pure latches and whose one core applies
        // writes immediately (see `crate::redundancy`).
        put_u32(&mut bytes, ChipKind::Ymz280b.clock_offset(), 3_579_545);
        bytes.extend_from_slice(&[
            0x5D, 0x20, 0x08, // 0: a write
            0x61, 0x10, 0x27, // 1: wait 10000
            0x5D, 0x20, 0x08, // 2: the same value again -- droppable
            0x61, 0x20, 0x4E, // 3: wait 20000
            0x66,
        ]);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);

        let mut file = read("x.vgm", &bytes).unwrap();
        let before = file.stream().unwrap().total_samples();
        assert!(file.optimize().is_some());

        let stream = file.stream().unwrap();
        assert_eq!(stream.len(), 2, "the write, then one merged wait");
        assert_eq!(stream.describe(1), "delay 30000");
        assert_eq!(
            stream.total_samples(),
            before,
            "the time is conserved exactly"
        );
        assert_eq!(file.header.total_samples(), 30_000, "and the header agrees");
    }

    /// Optimising must not widen a deliberately-short loop: merging the delays it
    /// leaves adjacent preserves the play time, so the loop keeps its length
    /// rather than snapping to the full tail (sw-1, sw-1b).
    #[test]
    fn optimizing_preserves_a_deliberately_short_loop() {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x161);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x100 - offset::DATA_OFFSET) as u32,
        );
        // The YMZ280B: pure latches, immediate-write core, so dedup applies.
        put_u32(&mut bytes, ChipKind::Ymz280b.clock_offset(), 3_579_545);
        bytes.extend_from_slice(&[
            0x5D, 0x20, 0x08, // 0: write A          (loop start)
            0x61, 0x10, 0x27, // 1: wait 10000
            0x5D, 0x20, 0x08, // 2: write A again -- redundant, dropped
            0x61, 0x20, 0x4E, // 3: wait 20000
            0x5D, 0x21, 0x09, // 4: write B          (loop end, exclusive)
            0x61, 0x00, 0x05, // 5: wait 1280
            0x66,
        ]);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);

        let mut file = read("x.vgm", &bytes).unwrap();
        file.set_loop_rows(Some(0), Some(4));
        assert_eq!(file.header.loop_samples(), Some(30_000), "a short loop");

        assert!(
            file.optimize().is_some(),
            "the redundant write goes and the delays it separated merge"
        );
        assert_eq!(
            file.header.loop_samples(),
            Some(30_000),
            "the loop keeps its length, not widened to the 31280-sample tail"
        );
        assert_eq!(file.loop_index(), Some(0), "and still starts where it did");
    }

    /// The harder shape: the loop's exclusive end sits *on* the redundant write,
    /// with waits on both sides. Phase 1 deletes the write and the end slides
    /// onto the second wait; without the loop-end merge barrier, phase 2 would
    /// fold the two waits into one, the boundary row would vanish, and -- with
    /// the header still numerically right -- the *next* edit's `loop_end_index`
    /// would find no row and widen the loop to the tail.
    #[test]
    fn optimizing_keeps_the_short_loops_end_on_a_row_boundary() {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x161);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x100 - offset::DATA_OFFSET) as u32,
        );
        // The YMZ280B: pure latches, immediate-write core, so dedup applies.
        put_u32(&mut bytes, ChipKind::Ymz280b.clock_offset(), 3_579_545);
        bytes.extend_from_slice(&[
            0x5D, 0x20, 0x08, // 0: write A          (loop start)
            0x61, 0x10, 0x27, // 1: wait 10000
            0x5D, 0x20, 0x08, // 2: write A again -- redundant (loop end, exclusive)
            0x61, 0x20, 0x4E, // 3: wait 20000
            0x5D, 0x21, 0x09, // 4: write B
            0x61, 0x00, 0x05, // 5: wait 1280
            0x66,
        ]);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);

        let mut file = read("x.vgm", &bytes).unwrap();
        file.set_loop_rows(Some(0), Some(2));
        assert_eq!(file.header.loop_samples(), Some(10_000), "a short loop");

        assert!(file.optimize().is_some(), "the redundant write goes");
        assert_eq!(
            file.header.loop_samples(),
            Some(10_000),
            "the loop keeps its length through the optimize"
        );
        assert_eq!(
            file.loop_end_index(),
            Some(2),
            "and its end still sits on a row: the two waits it landed between \
             were not merged across it"
        );

        // The real proof: a later, unrelated edit re-derives the loop end from
        // that row. Delete write B (outside the loop); the loop must not widen.
        file.delete_commands(&[3]);
        assert_eq!(
            file.header.loop_samples(),
            Some(10_000),
            "the next edit still sees the boundary -- the loop did not widen"
        );
    }

    /// Find Loop, for a chip with no OPL anywhere in it: a body that recurs is
    /// a body that recurs, whatever wrote it.
    #[test]
    fn a_repeated_block_is_found_in_a_non_opl_stream() {
        let body: &[u8] = &[
            0x52, 0x28, 0xF0, //
            0x61, 0x10, 0x27, //
            0x50, 0x9F, //
            0x52, 0x30, 0x71, //
            0x62, //
        ];
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0x52, 0x22, 0x08]); // an intro write
        stream.extend_from_slice(body);
        stream.extend_from_slice(body); // ...and the capture ran round again
        stream.push(0x66);

        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x161);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (0x100 - offset::DATA_OFFSET) as u32,
        );
        put_u32(&mut bytes, ChipKind::Ym2612.clock_offset(), 7_670_454);
        put_u32(&mut bytes, ChipKind::Sn76489.clock_offset(), 3_579_545);
        bytes.extend_from_slice(&stream);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);

        let file = read("md.vgm", &bytes).unwrap();
        assert!(!file.is_opl(), "and no OPL to fall back on");
        let best = file.find_loops(3).into_iter().next().expect("a candidate");

        // The body is five rows, so it starts at 1 and repeats at 6.
        assert_eq!(best.loop_point, 1);
        assert_eq!(best.loop_end, 6);
        assert!(best.ends_at_eof, "the repeat runs to the end");

        // And the candidate can be applied, which is the point of finding it.
        let mut file = file;
        file.set_loop_rows(Some(best.loop_point), Some(best.loop_end));
        assert_eq!(file.loop_index(), Some(1));
        assert_eq!(
            read("md.vgm", &write(&file).unwrap()).unwrap().loop_index(),
            Some(1),
            "and it survives a save"
        );
    }

    #[test]
    fn a_stream_with_no_repeat_offers_no_candidate() {
        let file = read("md.vgm", &configured()).unwrap();
        assert!(file.find_loops(3).is_empty());
    }

    // -- the loop, as the editor holds it ------------------------------------

    #[test]
    fn setting_the_loop_from_rows_writes_the_offset_and_the_length() {
        let mut file = read("md.vgm", &configured()).unwrap();
        // Row 4 is the key-on; 20735 samples follow it.
        file.set_loop_rows(Some(4), None);
        assert_eq!(file.loop_index(), Some(4));
        assert_eq!(file.header.loop_samples(), Some(20_735));

        // And it survives a write, which is the point of storing it as rows.
        let reread = read("md.vgm", &write(&file).unwrap()).unwrap();
        assert_eq!(reread.loop_index(), Some(4));
    }

    /// An end short of the song's own is how a loop that stops early is
    /// expressed: the length field carries the region, not the tail.
    #[test]
    fn a_loop_end_shortens_the_declared_length() {
        let mut file = read("md.vgm", &configured()).unwrap();
        file.set_loop_rows(Some(4), Some(6));
        assert_eq!(file.header.loop_samples(), Some(20_000));
        assert_eq!(file.loop_end_index(), Some(6), "and it reads back");
    }

    /// A deliberately-short loop must survive an edit that does not touch its
    /// region: `repatch_header` threads the loop end through, so it is not
    /// widened to the full tail on every edit (sw-1).
    #[test]
    fn a_short_loop_survives_a_delete_without_widening() {
        let mut file = read("md.vgm", &configured()).unwrap();
        file.set_loop_rows(Some(4), Some(6)); // a 20000-sample loop, stops early
        assert_eq!(file.header.loop_samples(), Some(20_000));

        // Delete a zero-wait write before the loop; the loop region is untouched.
        assert!(file.delete_commands(&[0]));
        assert_eq!(file.loop_index(), Some(3), "the loop point slid back one");
        assert_eq!(
            file.header.loop_samples(),
            Some(20_000),
            "the short loop is preserved, not widened to the full tail"
        );
    }

    /// The rule an edit follows is "the loop shortens by the samples removed
    /// from inside it" -- so removing *all* of them leaves a zero-sample loop,
    /// which is no loop at all. It must clear, not fall through as "no end"
    /// and widen to the tail.
    #[test]
    fn deleting_the_entire_loop_body_clears_the_loop() {
        let mut file = read("md.vgm", &configured()).unwrap();
        file.set_loop_rows(Some(4), Some(6)); // a 20000-sample loop, stops early
        assert_eq!(file.header.loop_samples(), Some(20_000));

        // Both loop rows go; the two markers converge on the same survivor.
        assert!(file.delete_commands(&[4, 5]));
        assert_eq!(
            file.header.loop_offset(),
            None,
            "an emptied loop clears rather than widening to the tail"
        );
        assert_eq!(file.header.loop_samples(), None);
    }

    /// A region delete that swallows the loop's *end* clamps the end to the
    /// seam: the loop shortens by exactly the in-loop samples the cut removed,
    /// and must not widen to the new tail just because its end row is gone.
    #[test]
    fn a_region_delete_over_the_loop_end_clamps_it_to_the_seam() {
        let mut file = read("md.vgm", &configured()).unwrap();
        // Loop rows 3..6: wait 10000, a write, wait 20000 -- 30000 samples.
        file.set_loop_rows(Some(3), Some(6));
        assert_eq!(file.header.loop_samples(), Some(30_000));

        // Cut rows 5..7: the 20000-sample wait inside the loop and the write
        // after it. The loop end (row 6) sits inside the cut.
        file.delete_region(5, 7).expect("a valid region");
        assert_eq!(file.loop_index(), Some(3), "the start is untouched");
        assert_eq!(
            file.header.loop_samples(),
            Some(10_000),
            "the loop shortened by exactly the 20000 samples the cut removed \
             from inside it, instead of widening to the tail"
        );
        assert!(
            file.loop_end_index().is_some(),
            "and the clamped end sits on a real row, so later edits keep it"
        );
    }

    /// The mirror case: a region delete that swallows the loop's *start* clamps
    /// it to the seam -- the first surviving row after the bridge writes, so a
    /// wrap replays the surviving loop content but never the bridge (whose data
    /// blocks a repeat must not reload).
    #[test]
    fn a_region_delete_over_the_loop_start_clamps_it_to_the_seam() {
        let mut file = read("md.vgm", &configured()).unwrap();
        // Loop rows 3..6: wait 10000, a write, wait 20000 -- 30000 samples.
        file.set_loop_rows(Some(3), Some(6));
        assert_eq!(file.header.loop_samples(), Some(30_000));

        // Cut rows 2..5: a pre-loop write, then the loop's first 10000 samples.
        file.delete_region(2, 5).expect("a valid region");
        assert_eq!(
            file.header.loop_samples(),
            Some(20_000),
            "the loop shortened by exactly the 10000 in-loop samples the cut \
             removed; the pre-loop row it also removed cost the loop nothing"
        );
        assert!(
            file.loop_end_index().is_some(),
            "the surviving end still bounds it"
        );
    }

    /// And when the cut swallows the *whole* loop, the clamped start (after the
    /// seam) and clamped end (before it) come back inverted -- a degenerate
    /// pair `repatch_header` clears rather than letting it widen to the tail.
    #[test]
    fn a_region_delete_over_the_whole_loop_clears_it() {
        let mut file = read("md.vgm", &configured()).unwrap();
        file.set_loop_rows(Some(3), Some(6)); // 30000 samples, all in rows 3..6
        assert_eq!(file.header.loop_samples(), Some(30_000));

        file.delete_region(2, 7).expect("a valid region");
        assert_eq!(file.loop_index(), None, "none of the loop survived");
        assert_eq!(file.header.loop_offset(), None);
    }

    #[test]
    fn clearing_the_loop_zeroes_both_fields() {
        let mut file = read("md.vgm", &configured()).unwrap();
        file.set_loop_rows(Some(4), None);
        file.set_loop_rows(None, None);
        assert_eq!(file.header.loop_offset(), None);
        assert_eq!(file.header.loop_samples(), None);
    }

    #[test]
    fn a_loop_row_past_the_end_is_no_loop() {
        let mut file = read("md.vgm", &configured()).unwrap();
        file.set_loop_rows(Some(999), None);
        assert_eq!(file.header.loop_offset(), None);
    }

    #[test]
    fn the_loop_counts_round_trip() {
        let mut file = read("md.vgm", &configured()).unwrap();
        assert!(file.header.set_loop_counts(3, 0x20));
        assert_eq!(file.header.loop_base(), 3);
        assert_eq!(file.header.loop_modifier(), 0x20);
        let reread = read("md.vgm", &write(&file).unwrap()).unwrap();
        assert_eq!(reread.header.loop_base(), 3);
        assert_eq!(reread.header.loop_modifier(), 0x20);
    }

    /// A header that stops before the fields cannot grow them, and says so
    /// rather than writing past its own end.
    #[test]
    fn a_short_header_refuses_the_loop_counts() {
        let mut header = vec![0u8; 0x60];
        header[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut header, offset::VERSION, 0x151);
        put_u32(&mut header, offset::DATA_OFFSET, (0x60 - 0x34) as u32);
        put_u32(&mut header, ChipKind::Ym3812.clock_offset(), 3_579_545);
        let mut bytes = header;
        bytes.extend_from_slice(&[0x5A, 0x20, 0x01, 0x66]);
        let eof = bytes.len();
        put_u32(&mut bytes, offset::EOF, (eof - offset::EOF) as u32);

        let mut file = read("short.vgm", &bytes).unwrap();
        assert!(!file.header.set_loop_counts(3, 0x20));
        assert_eq!(write(&file).unwrap(), bytes, "and nothing was written");
    }

    // -- a tag stored before the data ---------------------------------------

    /// Builds the awkward shape: header fields, then the GD3, then the data.
    fn tag_before_data() -> Vec<u8> {
        let gd3 = write_gd3_tag(&tag());
        let fields = 0x100;
        let data_at = fields + gd3.len();

        let mut out = vec![0u8; fields];
        out[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut out, offset::VERSION, 0x161);
        put_u32(
            &mut out,
            offset::DATA_OFFSET,
            (data_at - offset::DATA_OFFSET) as u32,
        );
        put_u32(&mut out, offset::GD3, (fields - offset::GD3) as u32);
        put_u32(&mut out, ChipKind::Ym2612.clock_offset(), 7_670_454);
        // A loop pointing at the wait, three bytes into the data.
        put_u32(
            &mut out,
            offset::LOOP_OFFSET,
            (data_at + 5 - offset::LOOP_OFFSET) as u32,
        );
        put_u32(&mut out, offset::LOOP_NUM_SAMPLES, 10_000);

        out.extend_from_slice(&gd3);
        out.extend_from_slice(MEGA_DRIVE_BODY);
        let eof = out.len();
        put_u32(&mut out, offset::EOF, (eof - offset::EOF) as u32);
        out
    }

    #[test]
    fn a_tag_before_the_data_is_read() {
        let file = read("odd.vgm", &tag_before_data()).unwrap();
        assert_eq!(file.tag.as_ref(), Some(&tag()));
        assert_eq!(
            file.body.raw(),
            MEGA_DRIVE_BODY,
            "the tag is not in the body"
        );
    }

    /// Writing moves the tag to the end and slides everything that pointed
    /// past it, so the file becomes conventional without losing its loop.
    #[test]
    fn writing_relocates_a_tag_stored_before_the_data() {
        let original = tag_before_data();
        let file = read("odd.vgm", &original).unwrap();
        let written = write(&file).unwrap();

        let reread = read("odd.vgm", &written).unwrap();
        assert_eq!(reread.tag.as_ref(), Some(&tag()));
        assert_eq!(reread.body.raw(), MEGA_DRIVE_BODY);
        assert_eq!(
            reread.header.data_start(),
            0x100,
            "the tag's bytes are gone"
        );
        assert_eq!(reread.header.chip_list(), "YM2612");

        // The loop still points at the same command, five bytes into the data.
        assert_eq!(reread.header.loop_offset(), Some(0x100 + 5));
        assert_eq!(reread.header.loop_samples(), Some(10_000));
        assert!(
            reread.header.gd3_offset().unwrap() > reread.header.data_start(),
            "the tag is at the end now"
        );
        assert_eq!(written.len(), original.len(), "nothing gained or lost");

        // And once relocated, it round-trips like any other file.
        assert_eq!(write(&reread).unwrap(), written);
    }

    /// A GD3 pointer landing among the header's own fields is corrupt, not
    /// unusual: the file still opens, without a tag.
    #[test]
    fn a_gd3_pointer_inside_the_header_fields_is_ignored() {
        let mut bytes = mega_drive(false);
        put_u32(&mut bytes, offset::GD3, (0x40 - offset::GD3) as u32);
        let file = read("bad.vgm", &bytes).unwrap();
        assert!(file.tag.is_none());
        assert_eq!(file.chip_list(), "SN76489, YM2612");
    }

    // -- rejections ---------------------------------------------------------

    #[test]
    fn rejects_a_bad_magic() {
        let mut bytes = mega_drive(false);
        bytes[0] = b'X';
        assert!(read("bad.vgm", &bytes).is_err());
    }

    #[test]
    fn rejects_a_malformed_tag() {
        let mut bytes = mega_drive(true);
        let gd3_at = read("sonic.vgm", &bytes)
            .unwrap()
            .header
            .gd3_offset()
            .unwrap();
        bytes[gd3_at] = b'X';
        assert!(read("sonic.vgm", &bytes).is_err());
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod proptests {
    use super::*;
    use crate::vgm::header::{CHIP_COUNT, ChipKind};
    use proptest::prelude::*;

    /// Assembles a plausible VGM from parts: any version, any header size, any
    /// set of chips, any body.
    fn synthetic(
        version: u32,
        header_size: usize,
        clocks: Vec<(usize, u32)>,
        body: Vec<u8>,
        tag: Option<Gd3Tag>,
    ) -> Vec<u8> {
        let mut header = vec![0u8; header_size];
        header[..4].copy_from_slice(crate::vgm::io::MAGIC);
        put_u32(&mut header, offset::VERSION, version);
        put_u32(
            &mut header,
            offset::DATA_OFFSET,
            (header_size - offset::DATA_OFFSET) as u32,
        );
        for (chip, clock) in clocks {
            let at = ChipKind::all()
                .nth(chip)
                .expect("a chip index")
                .clock_offset();
            if at + 4 <= header_size {
                put_u32(&mut header, at, clock);
            }
        }

        let mut out = header;
        out.extend_from_slice(&body);
        if let Some(tag) = &tag {
            let gd3_at = out.len();
            put_u32(&mut out, offset::GD3, (gd3_at - offset::GD3) as u32);
            out.extend_from_slice(&write_gd3_tag(tag));
        }
        let eof = out.len();
        put_u32(&mut out, offset::EOF, (eof - offset::EOF) as u32);
        out
    }

    proptest! {
        /// The load-bearing property: whatever a file declares, reading it and
        /// writing it back reproduces it exactly. Anything else would make
        /// retagging a pack destructive.
        #[test]
        fn any_synthetic_file_round_trips_byte_for_byte(
            version in prop::sample::select(vec![0x100u32, 0x101, 0x110, 0x150, 0x151, 0x160, 0x161, 0x170, 0x171, 0x172]),
            header_size in prop::sample::select(vec![0x40usize, 0x60, 0x80, 0xC0, 0x100]),
            clocks in prop::collection::vec((0..CHIP_COUNT, 1u32..100_000_000), 0..6),
            body in prop::collection::vec(any::<u8>(), 0..64),
            has_tag in any::<bool>(),
        ) {
            let tag = has_tag.then(|| Gd3Tag {
                track_name_en: "t".to_owned(),
                ..Gd3Tag::default()
            });
            let bytes = synthetic(version, header_size, clocks, body, tag);
            let file = read("p.vgm", &bytes)?;
            prop_assert_eq!(write(&file)?, bytes);
        }

        /// Every chip a file declares must come back out, with its clock intact
        /// and its flag bits read apart from it.
        #[test]
        fn declared_chips_survive_the_read(
            clocks in prop::collection::vec((0..CHIP_COUNT, 1u32..0x3FFF_FFFF), 0..8),
        ) {
            let bytes = synthetic(0x172, 0x100, clocks.clone(), vec![0x66], None);
            let file = read("p.vgm", &bytes)?;

            // Two entries for the same chip write the same field, so the later
            // one is what the file ends up declaring.
            let expected: Vec<(usize, u32)> = clocks
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>()
                .into_iter()
                .collect();

            let found: Vec<(usize, u32)> = file
                .header
                .chips()
                .iter()
                .map(|chip| (chip.kind as usize, chip.clock))
                .collect();
            prop_assert_eq!(found, expected);
        }
    }
}
