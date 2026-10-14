//! The VGM metadata dialog. Modal.
//!
//! - The loop start is an *instruction index* (`VgmMeta::loop_point`), not a
//!   raw byte offset, and may be empty for "no loop".
//! - The loop length in samples is derived from the loop point, so it is
//!   displayed read-only rather than edited.
//! - Save applies the metadata, and invalid input gets an error box.
//! - The VGM version is shown and can be changed. A version the file cannot be
//!   written as -- below what its chips or commands need -- is listed but
//!   disabled, with the reason on hover ([`version::retarget_blockers`]). A
//!   field the chosen version predates is disabled and saved as zero.

use vgms_core::vgm::header::format_version;
use vgms_core::vgm::version::{self, LOOP_BASE_SINCE, LOOP_MODIFIER_SINCE, VOLUME_MODIFIER_SINCE};

use crate::action::{Action, EditAction, MixerAction, UiAction};
use crate::theme::{Palette, bevel};

/// These fields all hold a number, so they are sized for one rather than
/// stretched across the dialog. They still wrap and grow rather than hiding
/// whatever ends up typed or pasted into them.
const FIELD_WIDTH: f32 = 160.0;

/// Formats a loop-point instruction index for its field: hex with the `0x`
/// prefix, matching the editor's "Pos." column (`{:#06X}`), so a value looked up
/// in the table reads the same as it is typed here.
fn format_pos(index: usize) -> String {
    format!("{index:#06X}")
}

/// Parses a loop-point field as hex, tolerating an optional `0x`/`0X` prefix and
/// surrounding whitespace. `None` if it is not a hex number (the caller decides
/// whether an empty field means "no loop" / "end of song" before calling).
fn parse_pos(text: &str) -> Option<usize> {
    let trimmed = text.trim();
    let digits = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    usize::from_str_radix(digits, 16).ok()
}

/// One entry in the version picker.
#[derive(Debug, Clone, PartialEq, Eq)]
struct VersionChoice {
    version: u32,
    /// Why the file cannot be written as this version; `None` when it can.
    blocked: Option<String>,
}

/// The versions the picker lists for a file declaring `current`: every one the
/// spec defines from the writer's floor up, plus `current` itself if it is older
/// (a pre-1.50 file can keep its version, but not be brought down to another
/// pre-1.50 one -- this app never shrinks a header). `blocked` says why each is
/// unavailable; the file's own version never is.
fn version_choices(current: u32, blocked: impl Fn(u32) -> Vec<String>) -> Vec<VersionChoice> {
    let mut versions: Vec<u32> = version::KNOWN_VERSIONS
        .into_iter()
        .filter(|&known| known >= version::FLOOR)
        .collect();
    if !versions.contains(&current) {
        versions.push(current);
        versions.sort_unstable();
    }
    versions
        .into_iter()
        .map(|version| VersionChoice {
            version,
            blocked: (version != current)
                .then(|| blocked(version))
                .filter(|why| !why.is_empty())
                .map(|why| why.join("; ")),
        })
        .collect()
}

/// A version as the picker shows it: `"1.51"`, or `"1.51 (current)"` for the
/// one the file declares.
fn version_label(version: u32, current: u32) -> String {
    if version == current {
        format!("{} (current)", format_version(version))
    } else {
        format_version(version)
    }
}

#[derive(Debug)]
pub struct VgmMetadataDialog {
    /// The version the file declares, for the picker's "(current)" mark.
    current_version: u32,
    /// The version Save restamps the file as.
    version: u32,
    versions: Vec<VersionChoice>,
    loop_point: String,
    loop_end: String,
    loop_base: String,
    loop_modifier: String,
    volume_modifier: String,
    /// A linear multiplier the user can type instead of the raw byte; "Apply"
    /// floors it to the nearest ladder value and writes that into
    /// [`Self::volume_modifier`]. Kept as its own text so a half-typed value is
    /// not snapped out from under the user.
    volume_multiplier: String,
    /// The peak from the most recent "Measure", for the dBFS/clipping readout.
    /// `None` until a measurement lands.
    measured: Option<vgms_synth::Peak>,
    /// One past the highest valid loop point.
    song_len: usize,
    /// Cumulative samples before each instruction (len = `song_len + 1`),
    /// captured at open so the read-only loop-length readout can be recomputed
    /// live from the typed loop point.
    samples_prefix: Vec<u32>,
}

impl VgmMetadataDialog {
    /// The dialog for a document held as a VGM, whose fields are in the header
    /// itself and whose row times come from its own waits. (A DRO carries no VGM
    /// metadata, so there is no `DroSong`-based constructor.)
    #[must_use]
    pub fn for_vgm(file: &vgms_core::VgmFile, measured: Option<vgms_synth::Peak>) -> Option<Self> {
        let stream = file.stream()?;
        let mut prefix = Vec::with_capacity(stream.len() + 1);
        let mut elapsed = 0u32;
        prefix.push(elapsed);
        for index in 0..stream.len() {
            elapsed = elapsed.saturating_add(stream.wait_samples(index));
            prefix.push(elapsed);
        }
        let current = file.header.version();
        let versions = version_choices(current, |to| version::retarget_blockers(file, to));
        let mut dialog = Self::from_fields(
            current,
            versions,
            file.loop_index(),
            file.loop_end_index(),
            file.header.loop_base(),
            file.header.loop_modifier(),
            file.header.volume_modifier(),
            stream.len(),
            prefix,
        );
        // Seed the last measurement (an editor "Match" or a prior "Measure") so
        // the readout and the "From measured" button light up without a re-scan.
        // The header's own saved modifier is left as-is; only a button press fills.
        dialog.measured = measured;
        Some(dialog)
    }

    #[allow(clippy::too_many_arguments)]
    fn from_fields(
        current_version: u32,
        versions: Vec<VersionChoice>,
        loop_point: Option<usize>,
        loop_end: Option<usize>,
        loop_base: u8,
        loop_modifier: u8,
        volume_modifier: u8,
        song_len: usize,
        samples_prefix: Vec<u32>,
    ) -> Self {
        Self {
            current_version,
            version: current_version,
            versions,
            loop_point: loop_point.map_or_else(String::new, format_pos),
            loop_end: loop_end.map_or_else(String::new, format_pos),
            loop_base: loop_base.to_string(),
            loop_modifier: loop_modifier.to_string(),
            volume_modifier: volume_modifier.to_string(),
            volume_multiplier: String::new(),
            measured: None,
            song_len,
            samples_prefix,
        }
    }

    /// Fills the volume-modifier field with the value that would bring the just-
    /// measured `peak` to full scale, and remembers the peak for the readout.
    /// Called by the app when a "Measure" scan lands.
    pub fn apply_measured_peak(&mut self, peak: vgms_synth::Peak) {
        self.set_modifier_from_peak(peak);
        self.measured = Some(peak);
    }

    /// Fills the modifier byte with the one that lifts `peak` to full scale
    /// (less the headroom its measurement asked for), without touching the
    /// stored measurement. Shared by the "Measure" scan (which then stores the
    /// peak) and the "From measured" button (which reuses the peak already
    /// stored).
    fn set_modifier_from_peak(&mut self, peak: vgms_synth::Peak) {
        self.volume_modifier =
            vgms_core::suggest_volume_modifier(peak.gain_level(), None).to_string();
    }

    /// Floors a typed linear multiplier onto the modifier ladder and writes the
    /// resulting byte into the modifier field. Flooring (not rounding) keeps the
    /// applied factor at or below what was asked, so it never overshoots into
    /// clipping. A non-numeric field is left alone rather than cleared.
    fn apply_multiplier(&mut self) {
        if let Ok(factor) = self.volume_multiplier.trim().parse::<f32>() {
            self.volume_modifier = vgms_core::floor_volume_modifier(factor).to_string();
        }
    }

    /// The "= N.NNx" gloss beside the volume-modifier field: what factor the
    /// typed byte asks players for, plus the measured peak's dBFS (and a clipping
    /// note, and the headroom the suggestion kept back) once a measurement has
    /// landed. `(invalid)` if the byte does not parse.
    fn volume_modifier_readout(&self) -> String {
        let Ok(byte) = self.volume_modifier.trim().parse::<u8>() else {
            return "(invalid)".to_owned();
        };
        let factor = vgms_core::volume_modifier_factor(byte);
        let mut text = format!("= {factor:.2}\u{00d7}");
        if let Some(peak) = self.measured {
            let dbfs = vgms_core::peak_dbfs(peak.max_level);
            text.push_str(&format!("  (peak {dbfs:.1} dBFS"));
            if peak.clipped {
                text.push_str(", clipping");
            }
            if peak.headroom_db > 0.0 {
                text.push_str(&format!(", {} dB headroom", peak.headroom_db));
            }
            text.push(')');
        }
        text
    }

    /// Draws the modal. Returns `false` once closed.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        palette: &Palette,
        actions: &mut Vec<Action>,
    ) -> bool {
        let footer = super::Footer::new(palette, "Save");
        let open = super::dialog_modal(
            ctx,
            "vgm-metadata-modal",
            "VGM Metadata",
            palette,
            |ui| {
                egui::Grid::new("vgm-meta-grid")
                    .num_columns(2)
                    .spacing([10.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("VGM version:");
                        crate::theme::style_dropdown(ui, palette);
                        egui::ComboBox::from_id_salt("vgm-meta-version")
                            .selected_text(version_label(self.version, self.current_version))
                            .show_ui(ui, |ui| {
                                for choice in &self.versions {
                                    let label = version_label(choice.version, self.current_version);
                                    let item = ui.add_enabled(
                                        choice.blocked.is_none(),
                                        egui::Button::selectable(
                                            self.version == choice.version,
                                            label,
                                        ),
                                    );
                                    if let Some(why) = &choice.blocked {
                                        item.on_disabled_hover_text(
                                            crate::strings::vgm_metadata_version_blocked(why),
                                        );
                                    } else if item.clicked() {
                                        self.version = choice.version;
                                    }
                                }
                            })
                            .response
                            .on_hover_text(crate::strings::VGM_METADATA_VERSION_HINT);
                        ui.end_row();

                        ui.label("Loop start (Pos., hex):");
                        ui.add(
                            super::wrapping_edit(&mut self.loop_point, palette, FIELD_WIDTH, 1)
                                .return_key(None)
                                .hint_text("empty = no loop"),
                        );
                        ui.end_row();

                        ui.label("Loop end (Pos., hex):");
                        ui.add(
                            super::wrapping_edit(&mut self.loop_end, palette, FIELD_WIDTH, 1)
                                .return_key(None)
                                .hint_text("empty = end of song"),
                        );
                        ui.end_row();

                        ui.label("Loop length (samples):");
                        let mut samples = self.loop_samples_display();
                        ui.add_enabled(
                            false,
                            super::wrapping_edit(&mut samples, palette, FIELD_WIDTH, 1),
                        );
                        ui.end_row();

                        let version = self.version;
                        for (label, value, since) in [
                            ("Loop base:", &mut self.loop_base, LOOP_BASE_SINCE),
                            (
                                "Loop modifier:",
                                &mut self.loop_modifier,
                                LOOP_MODIFIER_SINCE,
                            ),
                        ] {
                            ui.label(label);
                            ui.add_enabled_ui(version >= since, |ui| {
                                super::text_field(ui, palette, value, FIELD_WIDTH)
                                    .on_disabled_hover_text(
                                        crate::strings::vgm_metadata_field_needs(since),
                                    );
                            });
                            ui.end_row();
                        }
                        let volume_allowed = version >= VOLUME_MODIFIER_SINCE;
                        let volume_hint =
                            crate::strings::vgm_metadata_field_needs(VOLUME_MODIFIER_SINCE);

                        // Volume modifier gets a "Measure" button that scans and
                        // fills it from the song's peak, a "From measured" button
                        // that reuses a peak already measured (in the editor or a
                        // prior scan) without re-scanning, and a live gloss of what
                        // the byte means.
                        ui.label("Volume modifier:");
                        ui.add_enabled_ui(volume_allowed, |ui| {
                            ui.horizontal(|ui| {
                                super::text_field(ui, palette, &mut self.volume_modifier, 70.0)
                                    .on_disabled_hover_text(&volume_hint);
                                if bevel::button(ui, palette, "Measure")
                                    .on_hover_text(crate::strings::VGM_METADATA_MEASURE_HINT)
                                    .clicked()
                                {
                                    actions.push(Action::Mixer(MixerAction::MeasureVolumeModifier));
                                }
                                ui.add_enabled_ui(self.measured.is_some(), |ui| {
                                    if bevel::button(ui, palette, "From measured")
                                        .on_hover_text(
                                            crate::strings::VGM_METADATA_FROM_MEASURED_HINT,
                                        )
                                        .clicked()
                                        && let Some(peak) = self.measured
                                    {
                                        self.set_modifier_from_peak(peak);
                                    }
                                });
                                ui.label(self.volume_modifier_readout());
                            })
                        });
                        ui.end_row();

                        // An alternative way in: type a linear multiplier and
                        // floor it onto the ladder, rather than the raw byte above.
                        ui.label("Volume multiplier:");
                        ui.add_enabled_ui(volume_allowed, |ui| {
                            ui.horizontal(|ui| {
                                super::text_field(ui, palette, &mut self.volume_multiplier, 70.0)
                                    .on_disabled_hover_text(&volume_hint);
                                ui.label("\u{00d7}");
                                if bevel::button(ui, palette, "Apply")
                                    .on_hover_text(crate::strings::VGM_METADATA_MULTIPLIER_HINT)
                                    .clicked()
                                {
                                    self.apply_multiplier();
                                }
                            })
                        });
                        ui.end_row();
                    });
            },
            |ui| footer.show(ui),
        );
        // Only a clicked Save runs the validation; a refused one leaves the dialog open.
        let saved = footer.primary_clicked() && self.save(actions);
        open && !(footer.closed() || saved)
    }

    /// Parses and emits the save; `false` (with an error box queued) if any
    /// field is invalid.
    fn save(&mut self, actions: &mut Vec<Action>) -> bool {
        let trimmed = self.loop_point.trim();
        let loop_point = if trimmed.is_empty() {
            None
        } else {
            match parse_pos(trimmed) {
                Some(index) if index < self.song_len => Some(index),
                _ => {
                    actions.push(Action::Ui(UiAction::Alert {
                        title: crate::strings::VGM_METADATA_INVALID_TITLE.to_owned(),
                        message: crate::strings::vgm_metadata_loop_start_message(self.song_len),
                    }));
                    return false;
                }
            }
        };

        // An end is only meaningful with a start, and must leave a region: the
        // engine refuses an empty one anyway, so catch it here where it can be
        // explained rather than silently ignored.
        let loop_end = match (loop_point, self.parsed_end()) {
            (None, _) => None,
            (Some(_), None) => {
                actions.push(Action::Ui(UiAction::Alert {
                    title: crate::strings::VGM_METADATA_INVALID_TITLE.to_owned(),
                    message: crate::strings::vgm_metadata_loop_end_message(self.song_len),
                }));
                return false;
            }
            (Some(start), Some(end)) if end <= start => {
                actions.push(Action::Ui(UiAction::Alert {
                    title: crate::strings::VGM_METADATA_INVALID_TITLE.to_owned(),
                    message: crate::strings::VGM_METADATA_LOOP_END_AFTER_START.to_owned(),
                }));
                return false;
            }
            // An end at the end of the song is the default, and storing it as
            // such is what lets a later trim widen the loop with the song.
            (Some(_), Some(end)) => (end < self.song_len).then_some(end),
        };

        // A field the chosen version predates is disabled, so whatever it still
        // shows is neither checked nor kept: it saves as zero.
        let field = |text: &str, since: u32| {
            if self.version >= since {
                text.trim().parse::<u8>()
            } else {
                Ok(0)
            }
        };
        let parsed = (
            field(&self.loop_base, LOOP_BASE_SINCE),
            field(&self.loop_modifier, LOOP_MODIFIER_SINCE),
            field(&self.volume_modifier, VOLUME_MODIFIER_SINCE),
        );
        let (Ok(loop_base), Ok(loop_modifier), Ok(volume_modifier)) = parsed else {
            actions.push(Action::Ui(UiAction::Alert {
                title: crate::strings::VGM_METADATA_INVALID_TITLE.to_owned(),
                message: crate::strings::VGM_METADATA_UPDATE_ERROR.to_owned(),
            }));
            return false;
        };

        actions.push(Action::Edit(EditAction::SaveVgmMetadata {
            version: self.version,
            loop_point,
            loop_end,
            loop_base,
            loop_modifier,
            volume_modifier,
        }));
        true
    }

    /// The loop length in samples for the currently-typed pair, derived live from
    /// the prefix captured at open: "(no loop)" when there is no loop point, and
    /// "(invalid)" when either field is not a usable instruction index.
    ///
    /// This is the header's `loop # samples`, which is why it is shown rather
    /// than edited -- it is a consequence of the two indices, not a third fact.
    fn loop_samples_display(&self) -> String {
        let trimmed = self.loop_point.trim();
        if trimmed.is_empty() {
            return "(no loop)".to_owned();
        }
        let Some(start) = parse_pos(trimmed) else {
            return "(invalid)".to_owned();
        };
        let Some(end) = self.parsed_end() else {
            return "(invalid)".to_owned();
        };
        if start >= self.song_len || start >= end {
            return "(invalid)".to_owned();
        }
        self.samples_prefix[end]
            .saturating_sub(self.samples_prefix[start])
            .to_string()
    }

    /// The typed loop end as an index into the samples prefix, defaulting to the
    /// end of the song when the field is empty. `None` if it does not parse or
    /// reaches past the song.
    fn parsed_end(&self) -> Option<usize> {
        let trimmed = self.loop_end.trim();
        if trimmed.is_empty() {
            return Some(self.song_len);
        }
        parse_pos(trimmed).filter(|&end| end <= self.song_len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dialog over a 4-instruction song whose loop length from each index is
    /// `100 - prefix[index]`.
    fn dialog() -> VgmMetadataDialog {
        VgmMetadataDialog {
            current_version: 0x171,
            version: 0x171,
            versions: version_choices(0x171, |_| Vec::new()),
            loop_point: String::new(),
            loop_end: String::new(),
            loop_base: "0".to_owned(),
            loop_modifier: "0".to_owned(),
            volume_modifier: "0".to_owned(),
            volume_multiplier: String::new(),
            measured: None,
            song_len: 4,
            samples_prefix: vec![0, 10, 30, 60, 100],
        }
    }

    #[test]
    fn loop_points_parse_as_hex_with_an_optional_prefix() {
        assert_eq!(parse_pos("0x1A"), Some(0x1A));
        assert_eq!(parse_pos("1a"), Some(0x1A));
        assert_eq!(parse_pos("  0X0F  "), Some(0x0F));
        assert_eq!(
            parse_pos("10"),
            Some(0x10),
            "bare digits are hex, not decimal"
        );
        assert_eq!(parse_pos(""), None);
        assert_eq!(parse_pos("zz"), None);
    }

    #[test]
    fn loop_points_display_as_prefixed_hex() {
        assert_eq!(format_pos(0), "0x0000");
        assert_eq!(format_pos(0x1A), "0x001A");
        assert_eq!(format_pos(0x1_2345), "0x12345");
    }

    #[test]
    fn for_fields_seeds_the_loop_fields_in_hex() {
        let dialog = VgmMetadataDialog::from_fields(
            0x151,
            Vec::new(),
            Some(0x2A),
            Some(0x30),
            0,
            0,
            0,
            0x40,
            vec![0; 0x41],
        );
        assert_eq!(dialog.loop_point, "0x002A");
        assert_eq!(dialog.loop_end, "0x0030");
    }

    #[test]
    fn readout_tracks_the_typed_loop_point() {
        let mut dialog = dialog();
        dialog.loop_point = "2".to_owned();
        assert_eq!(dialog.loop_samples_display(), "70"); // 100 - 30
        dialog.loop_point = "3".to_owned();
        assert_eq!(dialog.loop_samples_display(), "40"); // 100 - 60
    }

    #[test]
    fn readout_measures_between_the_two_markers() {
        let mut dialog = dialog();
        dialog.loop_point = "1".to_owned();
        assert_eq!(dialog.loop_samples_display(), "90", "empty end = 100 - 10");
        dialog.loop_end = "3".to_owned();
        assert_eq!(dialog.loop_samples_display(), "50", "60 - 10");
        dialog.loop_end = "4".to_owned(); // == len, the end of the song
        assert_eq!(dialog.loop_samples_display(), "90");
    }

    #[test]
    fn readout_rejects_an_end_that_bounds_nothing() {
        let mut dialog = dialog();
        dialog.loop_point = "2".to_owned();
        for end in ["2", "1", "5", "x"] {
            dialog.loop_end = end.to_owned();
            assert_eq!(dialog.loop_samples_display(), "(invalid)", "end {end:?}");
        }
    }

    #[test]
    fn saving_an_end_at_the_songs_end_stores_the_default() {
        let mut dialog = dialog();
        dialog.loop_point = "1".to_owned();
        dialog.loop_end = "4".to_owned(); // == song_len
        let mut actions = Vec::new();
        assert!(dialog.save(&mut actions));
        assert!(matches!(
            actions.as_slice(),
            [Action::Edit(EditAction::SaveVgmMetadata {
                loop_point: Some(1),
                loop_end: None,
                ..
            })]
        ));
    }

    #[test]
    fn saving_an_end_that_bounds_nothing_is_refused_with_a_reason() {
        let mut dialog = dialog();
        dialog.loop_point = "2".to_owned();
        dialog.loop_end = "2".to_owned();
        let mut actions = Vec::new();
        assert!(!dialog.save(&mut actions));
        assert!(matches!(
            actions.as_slice(),
            [Action::Ui(UiAction::Alert { .. })]
        ));
    }

    #[test]
    fn measuring_fills_the_field_from_the_peak() {
        let mut dialog = dialog();
        // A half-scale peak suggests a +6 dB modifier: byte 0x20 = 32.
        dialog.apply_measured_peak(vgms_synth::Peak {
            max_level: 0x4000,
            clipped: false,
            headroom_db: 0.0,
        });
        assert_eq!(dialog.volume_modifier, "32");
        // Saving carries the freshly measured byte through.
        let mut actions = Vec::new();
        assert!(dialog.save(&mut actions));
        assert!(matches!(
            actions.as_slice(),
            [Action::Edit(EditAction::SaveVgmMetadata {
                volume_modifier: 32,
                ..
            })]
        ));
    }

    #[test]
    fn a_peak_measured_with_headroom_suggests_that_much_less() {
        let mut dialog = dialog();
        // Half scale again, but the measurement asked for 2 dB of headroom: 4 dB
        // of gain rather than 6, floored onto the ladder at byte 21.
        dialog.apply_measured_peak(vgms_synth::Peak {
            max_level: 0x4000,
            clipped: false,
            headroom_db: 2.0,
        });
        assert_eq!(dialog.volume_modifier, "21");
        // The readout still shows the peak as measured, and says why the factor
        // stops short of it.
        let readout = dialog.volume_modifier_readout();
        assert!(readout.contains("peak -6.0 dBFS"), "{readout}");
        assert!(readout.contains("2 dB headroom"), "{readout}");
    }

    #[test]
    fn applying_a_multiplier_floors_it_onto_the_ladder() {
        let mut dialog = dialog();
        // An exact ladder value lands on its byte: 2.0x -> 0x20 = 32.
        dialog.volume_multiplier = "2.0".to_owned();
        dialog.apply_multiplier();
        assert_eq!(dialog.volume_modifier, "32");
        // A between-rungs value floors below itself, never above (clip-safe):
        // 2.3x decodes back to <= 2.3.
        dialog.volume_multiplier = "2.3".to_owned();
        dialog.apply_multiplier();
        let byte: u8 = dialog.volume_modifier.parse().expect("a byte");
        assert!(vgms_core::volume_modifier_factor(byte) <= 2.3);
        // A non-numeric field is left alone, not cleared.
        dialog.volume_modifier = "5".to_owned();
        dialog.volume_multiplier = "??".to_owned();
        dialog.apply_multiplier();
        assert_eq!(dialog.volume_modifier, "5");
    }

    #[test]
    fn from_measured_fills_the_byte_from_a_seeded_peak() {
        // for_vgm seeds `measured` from the app's last measurement; the "From
        // measured" button reuses it with no fresh scan.
        let mut dialog = dialog();
        dialog.measured = Some(vgms_synth::Peak {
            max_level: 0x4000, // half scale -> +6 dB = 0x20 = 32
            clipped: false,
            headroom_db: 0.0,
        });
        dialog.set_modifier_from_peak(dialog.measured.expect("seeded"));
        assert_eq!(dialog.volume_modifier, "32");
        assert!(
            dialog.measured.is_some(),
            "the stored peak is left in place"
        );
    }

    #[test]
    fn the_volume_readout_decodes_the_byte_and_notes_clipping() {
        let mut dialog = dialog();
        // Byte 32 = 0x20 = a 2x factor, before any measurement.
        dialog.volume_modifier = "32".to_owned();
        assert_eq!(dialog.volume_modifier_readout(), "= 2.00\u{00d7}");
        // After a clipping measurement, the peak and a clipping note are appended.
        dialog.apply_measured_peak(vgms_synth::Peak {
            max_level: 0x7FFF,
            clipped: true,
            headroom_db: 0.0,
        });
        let readout = dialog.volume_modifier_readout();
        assert!(readout.contains("dBFS"), "{readout}");
        assert!(readout.contains("clipping"), "{readout}");
        // A non-numeric byte reads as invalid rather than panicking.
        dialog.volume_modifier = "??".to_owned();
        assert_eq!(dialog.volume_modifier_readout(), "(invalid)");
    }

    #[test]
    fn readout_handles_empty_and_out_of_range() {
        let mut dialog = dialog();
        dialog.loop_point = "   ".to_owned();
        assert_eq!(dialog.loop_samples_display(), "(no loop)");
        dialog.loop_point = "4".to_owned(); // == song_len, out of range
        assert_eq!(dialog.loop_samples_display(), "(invalid)");
        dialog.loop_point = "x".to_owned();
        assert_eq!(dialog.loop_samples_display(), "(invalid)");
    }

    #[test]
    fn the_picker_lists_every_writable_version_and_keeps_an_older_current_one() {
        let listed = |current| -> Vec<u32> {
            version_choices(current, |_| Vec::new())
                .into_iter()
                .map(|choice| choice.version)
                .collect()
        };
        assert_eq!(
            listed(0x171),
            [0x150, 0x151, 0x160, 0x161, 0x170, 0x171, 0x172]
        );
        // A pre-1.50 file can stay as it is, but never go to another old one.
        assert_eq!(
            listed(0x110),
            [0x110, 0x150, 0x151, 0x160, 0x161, 0x170, 0x171, 0x172]
        );
    }

    #[test]
    fn a_version_too_old_for_the_chips_is_listed_but_blocked() {
        // An OPL2 file at 1.71: the YM3812 needs 1.51.
        let mut bytes = vgms_core::vgm::io::synthesise_header();
        bytes[0x08..0x0C].copy_from_slice(&0x171u32.to_le_bytes());
        bytes[0x50..0x54].copy_from_slice(&3_579_545u32.to_le_bytes());
        bytes.extend_from_slice(&[0x5A, 0x20, 0x01, 0x66]);
        let eof = (bytes.len() - 4) as u32;
        bytes[0x04..0x08].copy_from_slice(&eof.to_le_bytes());
        let file = vgms_core::vgm::file::read("x.vgm", &bytes).unwrap();

        let dialog = VgmMetadataDialog::for_vgm(&file, None).unwrap();
        assert_eq!(dialog.version, 0x171, "it opens on the file's own version");
        let blocked: Vec<(u32, bool)> = dialog
            .versions
            .iter()
            .map(|choice| (choice.version, choice.blocked.is_some()))
            .collect();
        assert_eq!(
            blocked,
            [
                (0x150, true),
                (0x151, false),
                (0x160, false),
                (0x161, false),
                (0x170, false),
                (0x171, false),
                (0x172, false),
            ]
        );
        let why = dialog.versions[0].blocked.as_deref().unwrap();
        assert!(why.contains("YM3812"), "{why}");
    }

    #[test]
    fn fields_the_version_predates_save_as_zero_and_skip_validation() {
        let mut dialog = dialog();
        dialog.loop_base = "2".to_owned();
        dialog.loop_modifier = "3".to_owned();
        dialog.volume_modifier = "not a byte".to_owned();
        // 1.50: no loop counts at all; the volume modifier is allowed, so the
        // bad byte is still caught.
        dialog.version = 0x150;
        let mut actions = Vec::new();
        assert!(!dialog.save(&mut actions), "the volume byte is checked");

        dialog.volume_modifier = "32".to_owned();
        actions.clear();
        assert!(dialog.save(&mut actions));
        assert!(matches!(
            actions.as_slice(),
            [Action::Edit(EditAction::SaveVgmMetadata {
                version: 0x150,
                loop_base: 0,
                loop_modifier: 0,
                volume_modifier: 32,
                ..
            })]
        ));

        // 1.51 brings the loop modifier back, still not the loop base.
        dialog.version = 0x151;
        actions.clear();
        assert!(dialog.save(&mut actions));
        assert!(matches!(
            actions.as_slice(),
            [Action::Edit(EditAction::SaveVgmMetadata {
                loop_base: 0,
                loop_modifier: 3,
                ..
            })]
        ));
    }
}
