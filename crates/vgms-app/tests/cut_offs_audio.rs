//! Note cut-offs, heard: rendered through the real OPL cores.
//!
//! `vgms_core::vgm::edit::cut_offs` is tested there for the writes it makes.
//! This checks what a user would: a cut-off silences the note it cuts, once
//! the instrument's release has run.

use std::sync::Arc;

use vgms_core::VgmFile;
use vgms_core::vgm::edit::cut_offs;
use vgms_core::vgm::{InsertSide, StreamEdit};
use vgms_synth::VgmEngine;

const RATE: u32 = 44_100;

/// An OPL2 tone with a fast release: both operators loaded, the note keyed on
/// at row 9, 200 ms of it (row 10), a key-off, and 100 ms of silence.
fn tone() -> VgmFile {
    let mut bytes = vgms_core::vgm::io::synthesise_header();
    bytes[0x50..0x54].copy_from_slice(&3_579_545u32.to_le_bytes());
    for (reg, value) in [
        (0x20, 0x01),
        (0x40, 0x10),
        (0x60, 0xF0),
        (0x80, 0x7F),
        (0x23, 0x01),
        (0x43, 0x00),
        (0x63, 0xF0),
        (0x83, 0x7F),
        (0xA0, 0x98),
        (0xB0, 0x31),
    ] {
        bytes.extend_from_slice(&[0x5A, reg, value]);
    }
    bytes.extend_from_slice(&[0x61, 0x74, 0x22]); // 8820 samples
    bytes.extend_from_slice(&[0x5A, 0xB0, 0x11]);
    bytes.extend_from_slice(&[0x61, 0x3A, 0x11]); // 4410 samples
    bytes.push(0x66);
    let eof = (bytes.len() - 0x04) as u32;
    bytes[0x04..0x08].copy_from_slice(&eof.to_le_bytes());
    vgms_core::vgm::file::read("tone.vgm", &bytes).unwrap()
}

/// The summed absolute level of frames `from..to` of `file`, rendered.
fn level(file: &VgmFile, from: usize, to: usize) -> i64 {
    let mut engine = VgmEngine::new(Arc::new(file.clone()), RATE);
    let mut buffer = vec![0i16; to * 2];
    let mut filled = 0;
    while filled < to {
        let rendered = engine.render(&mut buffer[filled * 2..]);
        if rendered == 0 {
            break;
        }
        filled += rendered;
    }
    buffer[from * 2..filled * 2]
        .iter()
        .map(|&sample| i64::from(sample).abs())
        .sum()
}

#[test]
fn a_cut_off_silences_the_note_it_cuts() {
    vgms_app::install_cores();
    let original = tone();
    let rows = cut_offs(original.stream().unwrap(), &original.header, 10);
    assert_eq!(rows.len(), 1, "one voice is sounding");

    let mut cut = original.clone();
    cut.splice(&StreamEdit::Insert {
        at: 10,
        rows,
        side: InsertSide::Above,
    })
    .unwrap();

    // From 50 ms -- well past a release of rate 15 -- to the original's own
    // key-off at 200 ms.
    let (from, to) = (RATE as usize / 20, RATE as usize / 5);
    let heard = level(&original, from, to);
    let after_cut = level(&cut, from, to);
    assert!(heard > 0, "the tone sounds to begin with");
    assert!(
        after_cut * 1000 < heard,
        "the cut tone is silent: {after_cut} against {heard}"
    );
}
