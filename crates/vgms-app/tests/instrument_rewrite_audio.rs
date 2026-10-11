//! The instrument rewrite, heard: rendered through the real OPL cores.
//!
//! The rewrite's own tests live in `vgms-core`, which has no synth -- they check
//! that the *stream* says the right thing. These check the claim a user cares
//! about, with the cores the app ships: an applied edit changes what is heard,
//! and undoing it puts back exactly what was heard before.

use std::sync::Arc;

use vgms_core::VgmFile;
use vgms_core::opl_patch::rewrite;
use vgms_core::opl_patch::{ExtractOptions, OpField, PatchField, extract_vgm};
use vgms_synth::{VerifyOptions, renders_identically};

const OPL_VGM: &[u8] = include_bytes!("../../../tests/lsl3_score_up.vgm");

fn fixture() -> VgmFile {
    vgms_core::vgm::file::read("lsl3_score_up.vgm", OPL_VGM).unwrap()
}

fn same_audio(a: &VgmFile, b: &VgmFile) -> bool {
    renders_identically(
        &Arc::new(a.clone()),
        &Arc::new(b.clone()),
        VerifyOptions::default(),
    )
    .is_identical()
}

#[test]
fn an_applied_edit_is_heard_and_undoing_it_is_not() {
    vgms_app::install_cores();
    let file = fixture();
    let set = extract_vgm(&file, ExtractOptions::default()).unwrap();

    // The first instrument's carrier, with a much slower attack.
    let attack = PatchField::Op {
        op: 1,
        field: OpField::Attack,
    };
    let before = set.patches[0].patch;
    let mut after = before;
    after.set(attack, 4);
    let (edited, report) = rewrite::apply(&file, &set, &[(0, after)]).unwrap();
    assert!(report.rewritten > 0);
    assert!(
        !same_audio(&file, &edited),
        "an edit to an instrument the song plays must change the render"
    );

    // Editing it back is the song as it was -- to the sample.
    let reread = extract_vgm(&edited, ExtractOptions::default()).unwrap();
    let (restored, _) = rewrite::apply(&edited, &reread, &[(0, before)]).unwrap();
    assert!(same_audio(&file, &restored));
}

#[test]
fn applying_no_edit_renders_identically() {
    vgms_app::install_cores();
    let file = fixture();
    let set = extract_vgm(&file, ExtractOptions::default()).unwrap();
    let unedited: Vec<_> = set
        .patches
        .iter()
        .enumerate()
        .map(|(id, entry)| (id, entry.patch))
        .collect();
    let (same, _) = rewrite::apply(&file, &set, &unedited).unwrap();
    assert!(same_audio(&file, &same));
}
