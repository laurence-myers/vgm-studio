//! Edit Instruction: one row's chip, register and value, or a wait's length.
//! Insert Instruction: the same form, empty, for a new write. Modal; OK
//! applies the change (undoably) and closes.
//!
//! Under the fields, what the register is: its name, the channel and
//! operator it acts on, and each field of its value -- shown as soon as the
//! register is known, before a value is. Beside the register field, every
//! documented register of the chosen chip, to pick one by what it does.

use vgms_core::vgm::edit::{MAX_WAIT, reaches_chip, register_place, write_limits};
use vgms_core::vgm::{ChipTarget, InsertSide};

use crate::action::{Action, EditAction};
use crate::editor::RowValue;
use crate::theme::Palette;

/// The lines the description is held at: a register name, its place, up to
/// eight fields (the OPL's `0xBD`, the most a documented register has), and
/// a complaint about the value.
const PREVIEW_LINES: f32 = 11.0;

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
        /// The documented registers of `targets[target]`, as the picker lists
        /// them, and the target they were listed for.
        named: (ChipTarget, Vec<(u16, String)>),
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
                let index = targets
                    .iter()
                    .position(|&candidate| candidate == target)
                    .expect("inserted above");
                Form::Write {
                    targets,
                    target: index,
                    register: format!("{addr:02X}"),
                    value: format!("{data:02X}"),
                    named: (target, named_registers(target)),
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
        let first = targets[0];
        Self {
            mode: Mode::Insert { at, side },
            form: Form::Write {
                targets,
                target: 0,
                register: String::new(),
                value: String::new(),
                named: (first, named_registers(first)),
            },
            focus_pending: true,
        }
    }

    /// What the fields say, or why they say nothing usable.
    fn parsed(&self) -> Result<RowValue, &'static str> {
        match &self.form {
            Form::Write {
                targets,
                target,
                register,
                value,
                ..
            } => {
                let target = targets[*target];
                let (max_addr, max_data) =
                    write_limits(target).ok_or(crate::strings::INSTRUCTION_CHIP_UNWRITABLE)?;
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

    /// The lines under the fields: what the register is (and, once there is
    /// a value, what each field of it holds), or what is wrong with what was
    /// typed. Each line says whether it is a complaint.
    fn description(&self) -> Vec<(String, bool)> {
        let Form::Write {
            targets,
            target,
            register,
            value,
            ..
        } = &self.form
        else {
            return match self.parsed() {
                Ok(value) => vec![(wait_time(value), false)],
                Err(why) => vec![(why.to_owned(), true)],
            };
        };
        let target = targets[*target];
        let Some((max_addr, max_data)) = write_limits(target) else {
            return vec![(crate::strings::INSTRUCTION_CHIP_UNWRITABLE.to_owned(), true)];
        };
        let Some(addr) = parse_hex(register).filter(|&addr| addr <= max_addr) else {
            if register.trim().is_empty() {
                return Vec::new();
            }
            return vec![(crate::strings::INSTRUCTION_BAD_REGISTER.to_owned(), true)];
        };
        let data = parse_hex(value).filter(|&data| data <= max_data);
        let mut lines: Vec<(String, bool)> = describe_write(target, addr, data)
            .into_iter()
            .map(|line| (line, false))
            .collect();
        if data.is_none() && !value.trim().is_empty() {
            lines.push((crate::strings::INSTRUCTION_BAD_VALUE.to_owned(), true));
        }
        lines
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

    /// The fields and the lines under them. Returns whether Enter was pressed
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
                    named,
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
                    if named.0 != targets[*target] {
                        *named = (targets[*target], named_registers(targets[*target]));
                    }
                    ui.label("Register (hex):");
                    ui.horizontal(|ui| {
                        fields.push(super::text_field(ui, palette, register, 80.0));
                        register_picker(ui, palette, register, &named.1);
                    });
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
        let lines = self.description();
        ui.vertical(|ui| {
            ui.set_min_height(line * PREVIEW_LINES);
            for (text, complaint) in lines {
                let color = if complaint {
                    palette.meter_high
                } else {
                    palette.muted
                };
                ui.colored_label(color, text);
            }
        });
        // A fresh press only: the repeats of an Enter held down since it
        // opened the dialog must not OK it before anything is typed.
        let enter = ui.input(|input| {
            input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed: true,
                        repeat: false,
                        ..
                    }
                )
            })
        });
        enter && fields.iter().any(egui::Response::has_focus)
    }
}

/// The drop-down of documented registers beside the register field: picking
/// one writes its address into the field, and the field's register shows as
/// the selection.
fn register_picker(
    ui: &mut egui::Ui,
    palette: &Palette,
    register: &mut String,
    named: &[(u16, String)],
) {
    if named.is_empty() {
        return;
    }
    let current = parse_hex(register);
    let selected = named
        .iter()
        .find(|&&(addr, _)| Some(addr) == current)
        .map_or("", |(_, label)| label.as_str());
    ui.scope(|ui| {
        crate::theme::style_dropdown(ui, palette);
        // Truncated, or the longer names would push the dialog wider than
        // its own heading.
        egui::ComboBox::from_id_salt("instruction-register")
            .selected_text(selected)
            .width(260.0)
            .truncate()
            .height(300.0)
            .show_ui(ui, |ui| {
                for (addr, label) in named {
                    if ui.selectable_label(Some(*addr) == current, label).clicked() {
                        *register = format!("{addr:02X}");
                    }
                }
            });
    });
}

/// A hex number, with or without a `0x` prefix.
fn parse_hex(text: &str) -> Option<u16> {
    u16::from_str_radix(super::hex_digits(text), 16).ok()
}

/// Every register of `target` that is documented, as the picker lists it:
/// the address, its name and where it acts.
fn named_registers(target: ChipTarget) -> Vec<(u16, String)> {
    let Some((max_addr, _)) = write_limits(target) else {
        return Vec::new();
    };
    (0..=max_addr)
        .filter(|&addr| reaches_chip(target, addr))
        .filter_map(|addr| {
            let doc = vgms_core::chip_docs::register_doc(target.kind, target.port, addr)?;
            let label = match register_place(target, addr) {
                Some(place) => format!("{addr:02X}  {}, {place}", doc.name),
                None => format!("{addr:02X}  {}", doc.name),
            };
            Some((addr, label))
        })
        .collect()
}

/// What register `addr` of `target` is: its name, where it acts, and its
/// fields -- with what `data` puts in each, when there is a value.
fn describe_write(target: ChipTarget, addr: u16, data: Option<u16>) -> Vec<String> {
    let place = if reaches_chip(target, addr) {
        register_place(target, addr).map(|place| format!("On {place}."))
    } else {
        Some(crate::strings::INSTRUCTION_IGNORED_REGISTER.to_owned())
    };
    let Some(doc) = vgms_core::chip_docs::register_doc(target.kind, target.port, addr) else {
        return std::iter::once(crate::strings::INSTRUCTION_UNDOCUMENTED.to_owned())
            .chain(place)
            .collect();
    };
    std::iter::once(doc.name.to_owned())
        .chain(place)
        .chain(doc.fields.iter().map(|field| match data {
            Some(data) => {
                let shift = field.mask.trailing_zeros();
                format!("{}: {}", field.description, (data & field.mask) >> shift)
            }
            None => field.description.to_owned(),
        }))
        .collect()
}

/// A wait's length in time.
fn wait_time(value: RowValue) -> String {
    let RowValue::Wait(samples) = value else {
        return String::new();
    };
    let ms = f64::from(samples) * 1000.0 / f64::from(vgms_core::vgm::VGM_SAMPLE_RATE);
    format!("{ms:.2} ms")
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

    fn set_fields(dialog: &mut InstructionDialog, new_register: &str, new_value: &str) {
        if let Form::Write {
            register, value, ..
        } = &mut dialog.form
        {
            *register = new_register.to_owned();
            *value = new_value.to_owned();
        }
    }

    fn texts(dialog: &InstructionDialog) -> Vec<String> {
        dialog
            .description()
            .into_iter()
            .map(|(text, _)| text)
            .collect()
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
        set_fields(&mut dialog, "B0", "100");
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

    /// The register is described as soon as it is typed: its name, where it
    /// acts and its fields, before there is a value to read them from.
    #[test]
    fn a_register_is_described_before_its_value() {
        let mut dialog = InstructionDialog::insert(0, InsertSide::Above, vec![OPL2]);
        assert!(
            dialog.description().is_empty(),
            "nothing typed, nothing said"
        );

        set_fields(&mut dialog, "43", "");
        assert_eq!(
            texts(&dialog),
            [
                "Key Scale Level / Output Level",
                "On channel 1, carrier.",
                "Key Scale Level",
                "Output Level",
            ]
        );

        set_fields(&mut dialog, "43", "3F");
        assert_eq!(texts(&dialog)[3], "Output Level: 63");

        set_fields(&mut dialog, "43", "1FF");
        let lines = dialog.description();
        assert_eq!(
            lines.last(),
            Some(&(crate::strings::INSTRUCTION_BAD_VALUE.to_owned(), true)),
            "the register stays described above the complaint"
        );

        set_fields(&mut dialog, "zz", "");
        assert_eq!(
            dialog.description(),
            [(crate::strings::INSTRUCTION_BAD_REGISTER.to_owned(), true)]
        );
    }

    #[test]
    fn a_wait_is_described_in_time() {
        let dialog = InstructionDialog::edit(0, RowValue::Wait(441), Vec::new());
        assert_eq!(texts(&dialog), ["10.00 ms"]);
    }

    /// The picker lists every documented register, with where it acts.
    #[test]
    fn the_picker_names_each_register_and_its_place() {
        let named = named_registers(OPL2);
        let label = |addr| {
            named
                .iter()
                .find(|&&(candidate, _)| candidate == addr)
                .map(|(_, label)| label.as_str())
        };
        assert_eq!(
            label(0xB3),
            Some("B3  Key On / Octave / Frequency (high 2 bits), channel 4")
        );
        assert_eq!(
            label(0xBD),
            Some("BD  AM depth / Vibrato depth / Percussion control")
        );
        assert_eq!(label(0x26), None, "not a register at all");
        assert!(named.len() > 100, "every operator slot: {}", named.len());
    }

    /// The description's fixed height holds every register an OPL row can
    /// name, with a complaint under it.
    #[test]
    fn every_opl_register_fits_the_description() {
        for (kind, port) in [
            (ChipKind::Ym3812, 0),
            (ChipKind::Ymf262, 0),
            (ChipKind::Ymf262, 1),
        ] {
            let target = ChipTarget {
                kind,
                instance: 0,
                port,
            };
            for addr in 0..=0xFF {
                let lines = describe_write(target, addr, Some(0));
                assert!(
                    lines.len() as f32 + 1.0 <= PREVIEW_LINES,
                    "{} {addr:#04X}: {lines:?}",
                    target.label()
                );
            }
        }
    }
}
