//! Peak-level measurement.
//!
//! Drives the same [`VgmEngine`](crate::vgm_engine::VgmEngine) the WAV render
//! does, but instead of writing
//! the mixed frames anywhere it scans them for the loudest one and throws them
//! away -- no allocation, no boost, no limiter. This is the equivalent of
//! running vgmtools' `vgm_vol` over a WAV rendered with linear resampling,
//! without the render-to-disk step: the number it returns feeds a VGM
//! volume-modifier suggestion and the "match volume" playback boost (both
//! [`vgms_core::volume`](../../vgms_core/volume/index.html)).

use std::sync::Arc;

use vgms_core::VgmFile;

use crate::resample::ResampleMode;
use crate::vgm_engine::VgmEngine;

/// The loudest sample a render produces, and whether it reached full scale.
///
/// `max_level` is `max |sample|` over the whole render, saturated into `i16`'s
/// positive range: a sample of `i16::MIN` (`-32768`, whose magnitude `i16`
/// cannot hold) reads as `32767` and sets `clipped`, exactly as a genuine
/// full-scale sample already would. `clipped` mirrors `vgm_vol`'s
/// `MaxLvl >= 0x7FFF` warning -- the signal touched full scale, so a louder
/// source would have clipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peak {
    /// The loudest `|sample|` in the render, in `i16` full-scale units
    /// (`0..=32767`).
    pub max_level: i16,
    /// Whether the peak reached full scale (`>= 0x7FFF`).
    pub clipped: bool,
}

impl Peak {
    /// Full scale -- the largest magnitude `i16` can represent, `0x7FFF`.
    pub const FULL_SCALE: i16 = i16::MAX;

    /// Builds a [`Peak`] from a running `max |sample|` held as a `u16` (so
    /// `-32768`'s magnitude of `32768` is representable). Saturates `max_level`
    /// to [`Self::FULL_SCALE`] and flags `clipped` at or above it.
    fn from_abs(abs: u16) -> Self {
        Self {
            max_level: abs.min(Self::FULL_SCALE as u16) as i16,
            clipped: abs >= Self::FULL_SCALE as u16,
        }
    }
}

/// Measures the peak of a full render of `file` at `sample_rate`, through the
/// multichip engine -- a DRO is projected to its VGM first, so every document
/// measures the same way it plays.
///
/// One pass: a freshly built [`VgmEngine`] has no
/// [`LoopConfig`](crate::LoopConfig) and never wraps, and every sample a loop
/// would replay already occurs in that pass. No boost and no muting or panning,
/// so it reports the file's own un-boosted level -- the same signal the faithful
/// [`render_vgm_wav`](crate::render_vgm_wav) writes with
/// [`ResampleMode::Linear`].
/// A chip this app has no core for contributes silence, so measure only what
/// [`playability`](crate::playability) says would be heard.
///
/// The resampling is always linear, whatever playback uses -- the waveform
/// render's rule, for its reason: sinc spends ~36 taps per *source* frame, so
/// on a fast chip it rivals the emulation itself, and a whole-pack scan pays
/// that once per track. A sinc render of the same file can therefore peak a
/// little differently: linear's box average shaves the peaks of bright content
/// that sinc keeps.
#[must_use]
pub fn measure_vgm_peak(file: Arc<VgmFile>, sample_rate: u32) -> Peak {
    measure_vgm_peak_cancellable(file, sample_rate, &mut |_| {}, &mut || true)
        .expect("a measurement that is never cancelled always completes")
}

/// As [`measure_vgm_peak`], reporting progress to `on_progress` and polling
/// `keep_going` so a background scan can be abandoned. `None` iff `keep_going`
/// returned `false`. The task service's volume scans go through here.
#[must_use]
pub fn measure_vgm_peak_cancellable(
    file: Arc<VgmFile>,
    sample_rate: u32,
    on_progress: &mut dyn FnMut(u64),
    keep_going: &mut dyn FnMut() -> bool,
) -> Option<Peak> {
    let mut engine = VgmEngine::new(file, sample_rate);
    // Always linear, not the playback choice: see [`measure_vgm_peak`].
    engine.set_resample_mode(ResampleMode::Linear);
    let mut buffer = vec![0i16; 4096 * 2];
    let mut abs_peak: u16 = 0;
    loop {
        if !keep_going() {
            return None;
        }
        let frames = engine.render(&mut buffer);
        for &sample in &buffer[..frames * 2] {
            abs_peak = abs_peak.max(sample.unsigned_abs());
        }
        on_progress(engine.position().frames_rendered);
        if frames < buffer.len() / 2 {
            break;
        }
    }
    Some(Peak::from_abs(abs_peak))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vgms_core::vgm::ChipKind;

    /// Off the stub's native 44.1 kHz, so the resampler is in the path.
    const RATE: u32 = 48_000;

    /// A one-second SN76489 VGM with Tone 1 at full volume: through the test
    /// stub, a square wave -- whose edges are where the two modes part ways,
    /// sinc ringing past the level linear interpolation stays within.
    fn square_file() -> Arc<VgmFile> {
        fn put(bytes: &mut [u8], at: usize, value: u32) {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(b"Vgm ");
        put(&mut bytes, 0x08, 0x151);
        put(&mut bytes, 0x34, 0x100 - 0x34);
        put(&mut bytes, ChipKind::Sn76489.clock_offset(), 3_579_545);
        bytes.extend_from_slice(&[0x50, 0x90, 0x61, 0x44, 0xAC, 0x66]);
        let eof = bytes.len();
        put(&mut bytes, 0x04, (eof - 4) as u32);
        Arc::new(vgms_core::vgm::file::read("song.vgm", &bytes).unwrap())
    }

    /// The loudest `|sample|` of an un-boosted 16-bit WAV render in `mode`.
    fn rendered_peak(mode: ResampleMode) -> u16 {
        let wav = crate::render_vgm_wav(square_file(), RATE, 16, 1.0, mode).unwrap();
        hound::WavReader::new(std::io::Cursor::new(wav))
            .unwrap()
            .samples::<i16>()
            .map(|sample| sample.unwrap().unsigned_abs())
            .max()
            .unwrap()
    }

    /// The measurement is the linear render's peak, whatever playback is set
    /// to -- and the fixture tells the two modes apart, so this would catch the
    /// measurement going back to sinc.
    #[test]
    fn the_peak_is_the_linear_renders() {
        crate::testing::install_registry_with_stub();
        let linear = rendered_peak(ResampleMode::Linear);
        assert!(linear > 1000, "the fixture is audible: peak {linear}");
        assert_eq!(
            measure_vgm_peak(square_file(), RATE),
            Peak::from_abs(linear)
        );
        assert_ne!(
            linear,
            rendered_peak(ResampleMode::Sinc),
            "the fixture must tell the modes apart"
        );
    }
}
