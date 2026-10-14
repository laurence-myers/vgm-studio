//! The Instruments keyboard, all the way to the sound card.
//!
//! Every other test of a hand-keyed note stops one layer short of the output:
//! the engine is rendered directly, the audio service is a recorder, the
//! RetroWave board is a fake serial port, the worklet runs under Node. None of
//! them opens a device, so none of them runs the one path the desktop app
//! actually plays through -- the switching service, the native service's
//! "is the stream live" gate, the live-write queue, and the cpal callback that
//! drains it.
//!
//! This one does, which is why it is ignored: it needs an output device, and
//! it plays a (very quiet) note for half a second. Run it by hand:
//!
//! ```text
//! cargo test -p vgms-app --test keyboard_live_audio -- --ignored
//! ```

use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

use vgms_app::services::SwitchingAudioService;
use vgms_core::ChipKind;
use vgms_core::config::AudioConfig;
use vgms_core::opl_patch::live::{LiveVoices, RegWrite, keyboard_bed_vgm};
use vgms_core::opl_patch::{Operator, OplPatch, PatchKind};
use vgms_core::vgm::stream::ChipTarget;
use vgms_synth::{AudioSource, LiveWrite, LoopConfig, LoopCount};
use vgms_ui::AudioService;

/// `writes`, addressed to the bed's one chip.
fn live(writes: &[RegWrite]) -> Vec<LiveWrite> {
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

/// The loudest the output has been since last asked, either side.
fn peak(audio: &mut SwitchingAudioService) -> f32 {
    let [left, right] = audio.take_peaks().expect("a stream is open");
    left.max(right)
}

#[test]
#[ignore = "opens the default audio output and plays a quiet note"]
fn a_note_keyed_by_hand_is_heard_through_the_sound_card() {
    vgms_app::install_cores();
    let bed = keyboard_bed_vgm("keyboard.vgm").expect("the bed assembles");
    let rows = bed.len();
    // Turned right down: this is a test, not a performance. The peaks are
    // measured after the boost, so they are small too.
    let config = AudioConfig {
        boost: 0.02,
        ..AudioConfig::default()
    };

    let mut audio = SwitchingAudioService::new();
    audio
        .load(AudioSource::Vgm(Arc::new(bed)), &config)
        .expect("an output device to play through");
    audio.set_loop(Some(LoopConfig {
        start: 0,
        end: rows,
        count: LoopCount::Infinite,
        start_frames: 0,
    }));

    // A sustained voice with the fastest release there is.
    let mut patch = OplPatch::blank(PatchKind::TwoOp);
    patch.ops[0] = Operator::from_bytes([0x21, 0x1A, 0xF2, 0x53, 0x00]);
    patch.ops[1] = Operator::from_bytes([0x21, 0x00, 0xF3, 0x7F, 0x00]);
    patch.fb_conn = [0x08, 0];

    // Keyed before the stream runs, a note is dropped rather than owed -- and
    // the service says so. These are voices of their own for that reason:
    // nothing of the burst reached the chip, so the voices that play the real
    // note below must not have been told it did.
    let mut unheard = LiveVoices::new();
    assert!(!audio.write_live(&live(&unheard.note_on(&patch, 69, 0))));
    assert!(!audio.write_live(&live(&unheard.note_off(69))));
    audio.play().expect("the stream starts");
    sleep(Duration::from_millis(300));
    let bed_alone = peak(&mut audio);
    assert!(bed_alone < 1e-4, "the bed is silent, got {bed_alone}");

    let mut voices = LiveVoices::new();
    assert!(audio.write_live(&live(&voices.note_on(&patch, 69, 0))));
    sleep(Duration::from_millis(500));
    let held = peak(&mut audio);
    assert!(held > 5e-4, "the note is heard, got {held}");
    assert!(audio.is_playing() && !audio.is_finished());

    assert!(audio.write_live(&live(&voices.note_off(69))));
    sleep(Duration::from_millis(300));
    // What was measured while it died away is not the question.
    let _ = peak(&mut audio);
    sleep(Duration::from_millis(300));
    let let_go = peak(&mut audio);
    assert!(
        let_go < held / 20.0,
        "and stops once it is let go: {let_go} after {held}"
    );
    audio.pause();
}
