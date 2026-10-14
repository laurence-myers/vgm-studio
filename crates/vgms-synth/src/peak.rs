//! Peak-level measurement.
//!
//! Drives the same [`VgmEngine`](crate::vgm_engine::VgmEngine) the WAV render
//! does, but instead of writing
//! the mixed frames anywhere it scans them for the loudest one and throws them
//! away -- no allocation, no boost, no limiter. This is the sample-exact
//! equivalent of running vgmtools' `vgm_vol` over a rendered WAV, without the
//! render-to-disk step: the number it returns feeds a VGM volume-modifier
//! suggestion and the "match volume" playback boost (both
//! [`vgms_core::volume`](../../vgms_core/volume/index.html)).
//!
//! # Which render to measure
//!
//! A peak belongs to the output waveform, and the resampler shapes that: over
//! a corpus sample, a sinc render peaked a median 0.2 dB above the linear one
//! and up to 2 dB above it (band-limiting a hard edge makes it overshoot), and
//! in one file in seven it peaked *below*. No single measurement is right for
//! every player, so the method is the user's choice -- [`PeakResampling`].

use std::sync::Arc;

use vgms_core::VgmFile;

use crate::resample::ResampleMode;
use crate::vgm_engine::VgmEngine;

/// The headroom [`PeakResampling::LinearHeadroom`] holds back, in dB: enough
/// to cover every unclipped file in the corpus sample that set it (the worst
/// sinc render landed 1.84 dB over a linear-derived modifier).
pub const HEADROOM_DB: f32 = 2.0;

/// How a peak measurement is made -- a user-facing choice, stored in the
/// config by its slug.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PeakResampling {
    /// Linear resampling: the cheap one, and the conversion VGMPlay and most
    /// classic players use.
    Linear,
    /// Linear resampling, then [`HEADROOM_DB`] held back from whatever gain the
    /// peak suggests -- linear's speed, with room for the overshoot a
    /// band-limited render of the same file adds.
    #[default]
    LinearHeadroom,
    /// Sinc resampling: the band-limited render, at a sinc render's cost.
    Sinc,
    /// Whatever playback is set to, so the measurement is of what is heard.
    Playback,
}

impl PeakResampling {
    /// Every choice, in the order a picker lists them.
    pub const ALL: [Self; 4] = [
        Self::Linear,
        Self::LinearHeadroom,
        Self::Sinc,
        Self::Playback,
    ];

    /// The ini spelling, following the registry's slug convention.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::LinearHeadroom => "linear-headroom",
            Self::Sinc => "sinc",
            Self::Playback => "playback",
        }
    }

    /// The choice an ini value names, or `None` for one this build does not
    /// know -- the caller decides the fallback, as with
    /// [`ResampleMode::from_slug`].
    #[must_use]
    pub fn from_slug(slug: &str) -> Option<Self> {
        let slug = slug.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|choice| choice.slug() == slug)
    }

    /// The concrete method this choice means while playback resamples by
    /// `playback`.
    #[must_use]
    pub const fn method(self, playback: ResampleMode) -> PeakMethod {
        let (resampling, headroom_db) = match self {
            Self::Linear => (ResampleMode::Linear, 0.0),
            Self::LinearHeadroom => (ResampleMode::Linear, HEADROOM_DB),
            Self::Sinc => (ResampleMode::Sinc, 0.0),
            Self::Playback => (playback, 0.0),
        };
        PeakMethod {
            resampling,
            headroom_db,
        }
    }
}

/// A [`PeakResampling`] choice resolved against the playback mode: what one
/// measurement actually does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeakMethod {
    /// How the measured render brings each chip to the output rate.
    pub resampling: ResampleMode,
    /// The headroom the resulting [`Peak`] asks for, in dB; `0.0` for none.
    pub headroom_db: f32,
}

/// The loudest sample a render produces, and whether it reached full scale.
///
/// `max_level` is `max |sample|` over the whole render, saturated into `i16`'s
/// positive range: a sample of `i16::MIN` (`-32768`, whose magnitude `i16`
/// cannot hold) reads as `32767` and sets `clipped`, exactly as a genuine
/// full-scale sample already would. `clipped` mirrors `vgm_vol`'s
/// `MaxLvl >= 0x7FFF` warning -- the signal touched full scale, so a louder
/// source would have clipped.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Peak {
    /// The loudest `|sample|` in the render, in `i16` full-scale units
    /// (`0..=32767`).
    pub max_level: i16,
    /// Whether the peak reached full scale (`>= 0x7FFF`).
    pub clipped: bool,
    /// How far short of full scale a gain derived from this peak should stop,
    /// in dB -- the measurement's [`PeakMethod::headroom_db`], carried with the
    /// peak so a later change of method cannot be applied to it. What is
    /// *shown* as the peak is always [`Self::max_level`];
    /// [`Self::gain_level`] is what a gain is worked out from.
    pub headroom_db: f32,
}

impl Peak {
    /// Full scale -- the largest magnitude `i16` can represent, `0x7FFF`.
    pub const FULL_SCALE: i16 = i16::MAX;

    /// Builds a [`Peak`] from a running `max |sample|` held as a `u16` (so
    /// `-32768`'s magnitude of `32768` is representable). Saturates `max_level`
    /// to [`Self::FULL_SCALE`] and flags `clipped` at or above it.
    fn from_abs(abs: u16, headroom_db: f32) -> Self {
        Self {
            max_level: abs.min(Self::FULL_SCALE as u16) as i16,
            clipped: abs >= Self::FULL_SCALE as u16,
            headroom_db,
        }
    }

    /// The level to work a gain out from: [`Self::max_level`] raised by the
    /// headroom, saturated at full scale -- so a gain that brings *this* to
    /// full scale leaves the measured peak [`Self::headroom_db`] short of it.
    /// Silence stays silence.
    #[must_use]
    pub fn gain_level(&self) -> i16 {
        if self.headroom_db <= 0.0 {
            return self.max_level;
        }
        let raised = f64::from(self.max_level) * 10f64.powf(f64::from(self.headroom_db) / 20.0);
        raised.round().min(f64::from(Self::FULL_SCALE)) as i16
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
/// [`render_vgm_wav`](crate::render_vgm_wav) writes at `method`'s resampling.
/// A chip this app has no core for contributes silence, so measure only what
/// [`playability`](crate::playability) says would be heard.
#[must_use]
pub fn measure_vgm_peak(file: Arc<VgmFile>, sample_rate: u32, method: PeakMethod) -> Peak {
    measure_vgm_peak_cancellable(file, sample_rate, method, &mut |_| {}, &mut || true)
        .expect("a measurement that is never cancelled always completes")
}

/// As [`measure_vgm_peak`], reporting progress to `on_progress` and polling
/// `keep_going` so a background scan can be abandoned. `None` iff `keep_going`
/// returned `false`. The task service's volume scans go through here.
#[must_use]
pub fn measure_vgm_peak_cancellable(
    file: Arc<VgmFile>,
    sample_rate: u32,
    method: PeakMethod,
    on_progress: &mut dyn FnMut(u64),
    keep_going: &mut dyn FnMut() -> bool,
) -> Option<Peak> {
    let mut engine = VgmEngine::new(file, sample_rate);
    engine.set_resample_mode(method.resampling);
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
    Some(Peak::from_abs(abs_peak, method.headroom_db))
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

    /// Each choice measures the render it names -- and the fixture tells the
    /// two modes apart, so a choice wired to the wrong one would show.
    #[test]
    fn each_choice_measures_the_render_it_names() {
        crate::testing::install_registry_with_stub();
        let linear = rendered_peak(ResampleMode::Linear);
        let sinc = rendered_peak(ResampleMode::Sinc);
        assert!(linear > 1000, "the fixture is audible: peak {linear}");
        assert_ne!(linear, sinc, "the fixture must tell the modes apart");

        let measure = |choice: PeakResampling, playback| {
            measure_vgm_peak(square_file(), RATE, choice.method(playback))
        };
        // Playback's own mode is ignored by the three fixed choices...
        for playback in [ResampleMode::Linear, ResampleMode::Sinc] {
            assert_eq!(
                measure(PeakResampling::Linear, playback),
                Peak::from_abs(linear, 0.0)
            );
            assert_eq!(
                measure(PeakResampling::LinearHeadroom, playback),
                Peak::from_abs(linear, HEADROOM_DB)
            );
            assert_eq!(
                measure(PeakResampling::Sinc, playback),
                Peak::from_abs(sinc, 0.0)
            );
        }
        // ...and followed by the fourth.
        assert_eq!(
            measure(PeakResampling::Playback, ResampleMode::Linear),
            Peak::from_abs(linear, 0.0)
        );
        assert_eq!(
            measure(PeakResampling::Playback, ResampleMode::Sinc),
            Peak::from_abs(sinc, 0.0)
        );
    }

    #[test]
    fn the_headroom_raises_the_gain_level_and_not_the_peak() {
        let plain = Peak::from_abs(10_000, 0.0);
        assert_eq!(plain.gain_level(), 10_000);

        let padded = Peak::from_abs(10_000, HEADROOM_DB);
        assert_eq!(
            padded.max_level, 10_000,
            "the peak shown is the one measured"
        );
        // +2 dB is a factor of 1.2589.
        assert_eq!(padded.gain_level(), 12_589);

        // Within 2 dB of full scale there is no more room to ask for, and that
        // is not a clip.
        let loud = Peak::from_abs(30_000, HEADROOM_DB);
        assert_eq!(loud.gain_level(), Peak::FULL_SCALE);
        assert!(!loud.clipped);
        // Silence is not lifted off the floor.
        assert_eq!(Peak::from_abs(0, HEADROOM_DB).gain_level(), 0);
    }

    #[test]
    fn the_slugs_round_trip_and_the_default_is_linear_with_headroom() {
        for choice in PeakResampling::ALL {
            assert_eq!(PeakResampling::from_slug(choice.slug()), Some(choice));
        }
        assert_eq!(
            PeakResampling::from_slug(" Linear-Headroom "),
            Some(PeakResampling::LinearHeadroom)
        );
        assert_eq!(PeakResampling::from_slug("cubic"), None);
        assert_eq!(PeakResampling::default(), PeakResampling::LinearHeadroom);
    }
}
