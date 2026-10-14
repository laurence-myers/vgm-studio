//! Edit Instruction: one row's chip, register and value, or a wait's length.
//! Insert Instruction: the same form, empty, for a new write. Modal; OK
//! applies the change (undoably) and closes.

use vgms_core::vgm::edit::MAX_WAIT;
use vgms_core::vgm::{ChipTarget, InsertSide};

use crate::action::{Action, EditAction};
use crate::editor::RowValue;
use crate::theme::Palette;

/// The lines the preview is held at: a register name and up to eight fields
/// (the OPL's `0xBD`, the most a documented register has).
const PREVIEW_LINES: f32 = 9.0;

/// Which row the dialog acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Changing row `index`.
    Edit { index: usize },
    /// Adding a row at `at`, joining the row on `side`.
    Insert { at: usize, side: InsertSide },
}

/// What the dialog is filling in.
#[derive(Debug)]
enum Form {
    Write {
        /// The chips, instances and ports on offer, the row's own among them.
        targets: Vec<ChipTarget>,
        target: usize,
        register: String,
        value: String,
    },
    Wait {
        samples: String,
    },
}

#[derive(Debug)]
pub struct InstructionDialog {
    mode: Mode,
    form: Form,
    /// The first field takes the keyboard on the first frame, so a value can
    /// be typed straight after Enter opened the dialog.
    focus_pending: bool,
}

impl InstructionDialog {
    /// The dialog for row `index`, which holds `value`. `targets` are the
    /// file's own writable chips (`Editor::row_targets`).
    #[must_use]
    pub fn edit(index: usize, value: RowValue, mut targets: Vec<ChipTarget>) -> Self {
        let form = match value {
            RowValue::Write { target, addr, data } => {
                if !targets.contains(&target) {
                    targets.insert(0, target);
                }
                let target = targets
                    .iter()
                    .position(|&candidate| candidate == target)
                    .expect("inserted above");
                Form::Write {
                    targets,
                    target,
                    register: format!("{addr:02X}"),
                    value: format!("{data:02X}"),
                }
            }
            RowValue::Wait(samples) => Form::Wait {
                samples: samples.to_string(),
            },
        };
        Self {
            mode: Mode::Edit { index },
            form,
            focus_pending: true,
        }
    }

    /// The dialog for a new write at `at`, on `side`, to one of `targets`
    /// (not empty: the app offers Insert only when there is a chip to write).
    #[must_use]
    pub fn insert(at: usize, side: InsertSide, targets: Vec<ChipTarget>) -> Self {
        debug_assert!(!targets.is_empty(), "a write needs a chip");
        Self {
            mode: Mode::Insert { at, side },
            form: Form::Write {
                targets,
                target: 0,
                register: String::new(),
                value: String::new(),
            },
            focus_pending: true,
        }
    }

    /// Whether nothing has been typed into a new row yet: no complaint is
    /// shown about fields the user has not reached.
    fn untouched(&self) -> bool {
        matches!(self.mode, Mode::Insert { .. })
            && matches!(&self.form, Form::Write { register, value, .. }
                if register.trim().is_empty() && value.trim().is_empty())
    }

    /// What the fields say, or why they say nothing usable.
    fn parsed(&self) -> Result<RowValue, &'static str> {
        match &self.form {
            Form::Write {
                targets,
                target,
                register,
                value,
            } => {
                let target = targets[*target];
                let (max_addr, max_data) = vgms_core::vgm::edit::write_limits(target)
                    .ok_or(crate::strings::INSTRUCTION_CHIP_UNWRITABLE)?;
                let addr = parse_hex(register)
                    .filter(|&addr| addr <= max_addr)
                    .ok_or(crate::strings::INSTRUCTION_BAD_REGISTER)?;
                let data = parse_hex(value)
                    .filter(|&data| data <= max_data)
                    .ok_or(crate::strings::INSTRUCTION_BAD_VALUE)?;
                Ok(RowValue::Write { target, addr, data })
            }
            Form::Wait { samples } => samples
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|&samples| samples <= MAX_WAIT)
                .map(RowValue::Wait)
                .ok_or(crate::strings::INSTRUCTION_BAD_WAIT),
        }
    }

    /// Draws the modal. Returns `false` once closed.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        palette: &Palette,
        actions: &mut Vec<Action>,
    ) -> bool {
        let footer = super::Footer::new(palette, "OK");
        let title = match self.mode {
            Mode::Edit { index } => format!("Edit Instruction {index:#06X}"),
            Mode::Insert { at, .. } => format!("Insert Instruction at {at:#06X}"),
        };
        let mut submitted = false;
        let open = super::dialog_modal(
            ctx,
            "instruction-modal",
            &title,
            palette,
            |ui| {
                submitted = self.body(ui, palette);
            },
            |ui| footer.show(ui),
        );
        if (footer.primary_clicked() || submitted)
            && let Ok(value) = self.parsed()
        {
            actions.push(Action::Edit(match self.mode {
                Mode::Edit { index } => EditAction::EditInstructionSubmitted { index, value },
                Mode::Insert { at, side } => {
                    EditAction::InsertInstructionSubmitted { at, side, value }
                }
            }));
            return false;
        }
        open && !footer.closed()
    }

    /// The fields and the line under them. Returns whether Enter was pressed
    /// in a field.
    fn body(&mut self, ui: &mut egui::Ui, palette: &Palette) -> bool {
        let focus = std::mem::take(&mut self.focus_pending);
        let mut fields = Vec::new();
        egui::Grid::new("instruction-grid")
            .num_columns(2)
            .spacing([10.0, 6.0])
            .show(ui, |ui| match &mut self.form {
                Form::Write {
                    targets,
                    target,
                    register,
                    value,
                } => {
                    ui.label("Chip:");
                    ui.scope(|ui| {
                        crate::theme::style_dropdown(ui, palette);
                        egui::ComboBox::from_id_salt("instruction-chip")
                            .selected_text(targets[*target].label())
                            .width(160.0)
                            .show_ui(ui, |ui| {
                                for (index, candidate) in targets.iter().enumerate() {
                                    if ui
                                        .selectable_label(index == *target, candidate.label())
                                        .clicked()
                                    {
                                        *target = index;
                                    }
                                }
                            });
                    });
                    ui.end_row();
                    ui.label("Register (hex):");
                    fields.push(super::text_field(ui, palette, register, 80.0));
                    ui.end_row();
                    ui.label("Value (hex):");
                    fields.push(super::text_field(ui, palette, value, 80.0));
                    ui.end_row();
                }
                Form::Wait { samples } => {
                    ui.label("Samples:");
                    fields.push(super::text_field(ui, palette, samples, 120.0));
                    ui.end_row();
                }
            });
        if focus && let Some(first) = fields.first() {
            first.request_focus();
        }
        ui.add_space(6.0);
        // Held at the height of the longest register's description, so the
        // dialog does not jump about as a register is typed.
        let line = ui.text_style_height(&egui::TextStyle::Body) + ui.spacing().item_spacing.y;
        ui.vertical(|ui| {
            ui.set_min_height(line * PREVIEW_LINES);
            match self.parsed() {
                Ok(value) => {
                    for line in preview(value) {
                        ui.colored_label(palette.muted, line);
                    }
                }
                Err(_) if self.untouched() => {}
                Err(why) => {
                    ui.colored_label(palette.meter_high, why);
                }
            }
        });
        let enter = ui.input(|input| input.key_pressed(egui::Key::Enter));
        enter && fields.iter().any(egui::Response::has_focus)
    }
}

/// A hex number, with or without a `0x` prefix.
fn parse_hex(text: &str) -> Option<u16> {
    let text = text.trim();
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    u16::from_str_radix(digits, 16).ok()
}

/// What a row holding `value` means: a write's register and each field of
/// its value, or a wait's length in time.
fn preview(value: RowValue) -> Vec<String> {
    match value {
        RowValue::Write { target, addr, data } => {
            let Some(doc) = vgms_core::chip_docs::register_doc(target.kind, target.port, addr)
            else {
                return vec![crate::strings::INSTRUCTION_UNDOCUMENTED.to_owned()];
            };
            std::iter::once(doc.name.to_owned())
                .chain(doc.fields.iter().map(|field| {
                    let shift = field.mask.trailing_zeros();
                    format!("{}: {}", field.description, (data & field.mask) >> shift)
                }))
                .collect()
        }
        RowValue::Wait(samples) => {
            let ms = f64::from(samples) * 1000.0 / f64::from(vgms_core::vgm::VGM_SAMPLE_RATE);
            vec![format!("{ms:.2} ms")]
        }
    }
}

#[cfg(test)]
mod tests {
    use vgms_core::vgm::{ChipKind, ChipTarget};

    use super::*;

    const OPL2: ChipTarget = ChipTarget {
        kind: ChipKind::Ym3812,
        instance: 0,
        port: 0,
    };

    fn write(addr: u16, data: u16) -> RowValue {
        RowValue::Write {
            target: OPL2,
            addr,
            data,
        }
    }

    #[test]
    fn hex_reads_with_or_without_its_prefix() {
        assert_eq!(parse_hex("b0"), Some(0xB0));
        assert_eq!(parse_hex(" 0x2A "), Some(0x2A));
        assert_eq!(parse_hex("0XFF"), Some(0xFF));
        assert_eq!(parse_hex(""), None);
        assert_eq!(parse_hex("g1"), None);
    }

    #[test]
    fn the_fields_read_back_as_the_row() {
        let dialog = InstructionDialog::edit(3, write(0xB0, 0x31), vec![OPL2]);
        assert_eq!(dialog.parsed(), Ok(write(0xB0, 0x31)));

        let mut dialog = InstructionDialog::edit(3, write(0xB0, 0x31), vec![OPL2]);
        if let Form::Write { value, .. } = &mut dialog.form {
            *value = "100".to_owned();
        }
        assert_eq!(dialog.parsed(), Err(crate::strings::INSTRUCTION_BAD_VALUE));

        let mut dialog = InstructionDialog::edit(3, RowValue::Wait(735), Vec::new());
        assert_eq!(dialog.parsed(), Ok(RowValue::Wait(735)));
        if let Form::Wait { samples } = &mut dialog.form {
            *samples = "65536".to_owned();
        }
        assert_eq!(dialog.parsed(), Err(crate::strings::INSTRUCTION_BAD_WAIT));
    }

    /// A row written to a chip the header does not declare still opens on
    /// its own chip, rather than silently on another.
    #[test]
    fn the_rows_own_chip_is_always_on_offer() {
        let dialog = InstructionDialog::edit(0, write(0x20, 1), Vec::new());
        let Form::Write {
            targets, target, ..
        } = &dialog.form
        else {
            panic!("a write");
        };
        assert_eq!(targets[*target], OPL2);
    }

    /// The preview's fixed height holds every register an OPL row can name.
    #[test]
    fn every_opl_register_fits_the_preview() {
        for (kind, port) in [
            (ChipKind::Ym3812, 0),
            (ChipKind::Ymf262, 0),
            (ChipKind::Ymf262, 1),
        ] {
            for addr in 0..=0xFF {
                let target = ChipTarget {
                    kind,
                    instance: 0,
                    port,
                };
                let lines = preview(RowValue::Write {
                    target,
                    addr,
                    data: 0,
                });
                assert!(
                    lines.len() as f32 <= PREVIEW_LINES,
                    "{} {addr:#04X}: {lines:?}",
                    target.label()
                );
            }
        }
    }

    #[test]
    fn a_key_on_write_is_described_field_by_field() {
        let lines = preview(write(0xB0, 0x31));
        assert!(lines.len() > 1, "{lines:?}");
        assert!(
            lines[1..].iter().all(|line| line.contains(": ")),
            "{lines:?}"
        );
        assert_eq!(preview(RowValue::Wait(441)), ["10.00 ms"]);
    }
}
