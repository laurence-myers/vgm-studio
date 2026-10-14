//! The VGM header: every chip the spec can declare, and the fields around them.
//!
//! # The header ends where the data starts
//!
//! Every pointer in a VGM header is relative to its own position, and the
//! absolute data start (`0x34 + data offset`) is also the end of the header: a
//! field at or past it does not exist, and reads as zero. Real files lean on
//! this -- a minimal PC-AT rip can put its data at 0x60, so everything from
//! 0x60 on is absent rather than zero-filled, and reading it would be reading
//! the command stream.
//!
//! Versions before 1.50 have no data-offset field at all; their data always
//! starts at 0x40.
//!
//! # Where the chip clocks end
//!
//! The data offset is the hard bound: past `0x34 + data offset` the bytes are
//! the command stream, not header fields, and every field read stops there. A
//! v1.70 extra header, pointed at from `0xBC`, tightens that bound for the
//! chip-clock and settings reads -- the main header ends where the extra header
//! begins, mirroring the reference's `_hdrLenFile = min(dataOfs, extraHdrOfs)`
//! (vgmplayer.cpp ~289-298), so extra-header bytes are never misread as chip
//! clocks. The round-trip `raw` bytes keep the whole `..data_start` slice, so
//! an unedited save still writes the file back verbatim.
//!
//! The declared **version** is advisory, not a bound: a clock field the version
//! predates is still read as a chip (as the reference does), only logged --
//! the physical bounds above already stop a short header from inventing chips
//! out of the command stream.

use crate::error::{Error, Result};
use crate::io::ByteReader;

/// Header field offsets, as the VGM spec numbers them.
///
/// This is the one table; [`super::io`] reads the OPL subset from it.
pub(crate) mod offset {
    pub(crate) const MAGIC: usize = 0x00;
    pub(crate) const EOF: usize = 0x04;
    pub(crate) const VERSION: usize = 0x08;
    pub(crate) const GD3: usize = 0x14;
    pub(crate) const TOTAL_SAMPLES: usize = 0x18;
    pub(crate) const LOOP_OFFSET: usize = 0x1C;
    pub(crate) const LOOP_NUM_SAMPLES: usize = 0x20;
    pub(crate) const RATE: usize = 0x24;
    pub(crate) const SN76489_FEEDBACK: usize = 0x28;
    pub(crate) const SN76489_SHIFT_WIDTH: usize = 0x2A;
    pub(crate) const SN76489_FLAGS: usize = 0x2B;
    pub(crate) const DATA_OFFSET: usize = 0x34;
    pub(crate) const SEGA_PCM_INTERFACE: usize = 0x3C;
    pub(crate) const YM3812_CLOCK: usize = 0x50;
    pub(crate) const YMF262_CLOCK: usize = 0x5C;
    pub(crate) const AY8910_TYPE: usize = 0x78;
    pub(crate) const AY8910_FLAGS: usize = 0x79;
    pub(crate) const YM2203_AY_FLAGS: usize = 0x7A;
    pub(crate) const YM2608_AY_FLAGS: usize = 0x7B;
    pub(crate) const VOLUME_MODIFIER: usize = 0x7C;
    pub(crate) const LOOP_BASE: usize = 0x7E;
    pub(crate) const LOOP_MODIFIER: usize = 0x7F;
    pub(crate) const OKIM6258_FLAGS: usize = 0x94;
    pub(crate) const K054539_FLAGS: usize = 0x95;
    pub(crate) const C140_TYPE: usize = 0x96;
    pub(crate) const EXTRA_HEADER: usize = 0xBC;
    pub(crate) const ES5503_CHANNELS: usize = 0xD4;
    pub(crate) const ES5505_CHANNELS: usize = 0xD5;
    pub(crate) const C352_CLOCK_DIVIDER: usize = 0xD6;
}

/// Where the data starts when the file is too old to say (or declines to).
pub(crate) const LEGACY_DATA_START: usize = 0x40;
/// The first version with a data-offset field.
const DATA_OFFSET_VERSION: u32 = 0x0000_0150;
/// The oldest version this reader will open.
pub const MINIMUM_VERSION: u32 = 0x0000_0100;

/// Bit 30 of a clock: a second instance of this chip is present.
pub(crate) const DUAL_CHIP_FLAG: u32 = 0x4000_0000;
/// Bit 31 of a clock: the chip's variant, where the spec defines one.
pub(crate) const VARIANT_FLAG: u32 = 0x8000_0000;
/// What is left of a clock once the two flag bits are masked off.
const CLOCK_MASK: u32 = 0x3FFF_FFFF;

/// One of the sound chips a VGM file can declare.
///
/// Ordered by header offset, which is also roughly the order the spec added
/// them, and the order [`VgmHeader::chips`] reports them in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ChipKind {
    Sn76489,
    Ym2413,
    Ym2612,
    Ym2151,
    SegaPcm,
    Rf5c68,
    Ym2203,
    Ym2608,
    Ym2610,
    Ym3812,
    Ym3526,
    Y8950,
    Ymf262,
    Ymf278b,
    Ymf271,
    Ymz280b,
    Rf5c164,
    Pwm,
    Ay8910,
    GameBoyDmg,
    NesApu,
    MultiPcm,
    Upd7759,
    Okim6258,
    Okim6295,
    K051649,
    K054539,
    HuC6280,
    C140,
    K053260,
    Pokey,
    QSound,
    Scsp,
    WonderSwan,
    Vsu,
    Saa1099,
    Es5503,
    Es5505,
    X1010,
    C352,
    Ga20,
    Mikey,
}

/// How many chips the spec defines a clock field for.
pub const CHIP_COUNT: usize = 42;

/// What the spec says about one chip's clock field.
struct ChipSpec {
    kind: ChipKind,
    clock: usize,
    since: u32,
    name: &'static str,
    /// A stable identifier for config keys and core ids: lowercase, no
    /// punctuation. Spelled out rather than derived from `name` so that
    /// rewording a display name cannot silently move a user's settings.
    slug: &'static str,
    /// What bit 31 of the clock means, where the spec gives it a meaning.
    variant: Option<&'static str>,
}

/// The chip table, in [`ChipKind`] order -- which is also ascending by offset.
///
/// `ChipKind::spec` indexes this by the variant's discriminant, so the two must
/// stay in step; `the_chip_table_is_in_enum_order` is the guard.
const CHIPS: [ChipSpec; CHIP_COUNT] = {
    const fn chip(
        kind: ChipKind,
        clock: usize,
        since: u32,
        name: &'static str,
        slug: &'static str,
        variant: Option<&'static str>,
    ) -> ChipSpec {
        ChipSpec {
            kind,
            clock,
            since,
            name,
            slug,
            variant,
        }
    }
    use ChipKind as K;
    [
        chip(K::Sn76489, 0x0C, 0x100, "SN76489", "sn76489", Some("T6W28")),
        chip(K::Ym2413, 0x10, 0x100, "YM2413", "ym2413", None),
        chip(K::Ym2612, 0x2C, 0x110, "YM2612", "ym2612", Some("YM3438")),
        chip(K::Ym2151, 0x30, 0x110, "YM2151", "ym2151", Some("YM2164")),
        chip(K::SegaPcm, 0x38, 0x151, "Sega PCM", "segapcm", None),
        chip(K::Rf5c68, 0x40, 0x151, "RF5C68", "rf5c68", None),
        chip(K::Ym2203, 0x44, 0x151, "YM2203", "ym2203", None),
        chip(K::Ym2608, 0x48, 0x151, "YM2608", "ym2608", None),
        chip(K::Ym2610, 0x4C, 0x151, "YM2610", "ym2610", Some("YM2610B")),
        chip(K::Ym3812, 0x50, 0x151, "YM3812", "ym3812", None),
        chip(K::Ym3526, 0x54, 0x151, "YM3526", "ym3526", None),
        chip(K::Y8950, 0x58, 0x151, "Y8950", "y8950", None),
        chip(K::Ymf262, 0x5C, 0x151, "YMF262", "ymf262", None),
        chip(K::Ymf278b, 0x60, 0x151, "YMF278B", "ymf278b", None),
        chip(K::Ymf271, 0x64, 0x151, "YMF271", "ymf271", None),
        chip(K::Ymz280b, 0x68, 0x151, "YMZ280B", "ymz280b", None),
        chip(K::Rf5c164, 0x6C, 0x151, "RF5C164", "rf5c164", None),
        chip(K::Pwm, 0x70, 0x151, "PWM", "pwm", None),
        chip(K::Ay8910, 0x74, 0x151, "AY8910", "ay8910", None),
        chip(
            K::GameBoyDmg,
            0x80,
            0x161,
            "Game Boy DMG",
            "gameboydmg",
            None,
        ),
        chip(
            K::NesApu,
            0x84,
            0x161,
            "NES APU",
            "nesapu",
            Some("NES APU + FDS"),
        ),
        chip(K::MultiPcm, 0x88, 0x161, "MultiPCM", "multipcm", None),
        chip(K::Upd7759, 0x8C, 0x161, "uPD7759", "upd7759", None),
        chip(K::Okim6258, 0x90, 0x161, "OKIM6258", "okim6258", None),
        chip(K::Okim6295, 0x98, 0x161, "OKIM6295", "okim6295", None),
        chip(
            K::K051649,
            0x9C,
            0x161,
            "K051649",
            "k051649",
            Some("K052539"),
        ),
        chip(K::K054539, 0xA0, 0x161, "K054539", "k054539", None),
        chip(K::HuC6280, 0xA4, 0x161, "HuC6280", "huc6280", None),
        chip(K::C140, 0xA8, 0x161, "C140", "c140", None),
        chip(K::K053260, 0xAC, 0x161, "K053260", "k053260", None),
        chip(K::Pokey, 0xB0, 0x161, "POKEY", "pokey", None),
        chip(K::QSound, 0xB4, 0x161, "QSound", "qsound", None),
        chip(K::Scsp, 0xB8, 0x171, "SCSP", "scsp", None),
        chip(K::WonderSwan, 0xC0, 0x171, "WonderSwan", "wonderswan", None),
        chip(K::Vsu, 0xC4, 0x171, "VSU", "vsu", None),
        chip(K::Saa1099, 0xC8, 0x171, "SAA1099", "saa1099", None),
        chip(K::Es5503, 0xCC, 0x171, "ES5503", "es5503", None),
        chip(K::Es5505, 0xD0, 0x171, "ES5505", "es5505", Some("ES5506")),
        chip(K::X1010, 0xD8, 0x171, "X1-010", "x1010", None),
        chip(K::C352, 0xDC, 0x171, "C352", "c352", None),
        chip(K::Ga20, 0xE0, 0x171, "GA20", "ga20", None),
        chip(K::Mikey, 0xE4, 0x172, "Mikey", "mikey", None),
    ]
};

impl ChipKind {
    /// Every chip, in header order.
    pub fn all() -> impl Iterator<Item = Self> {
        CHIPS.iter().map(|spec| spec.kind)
    }

    const fn spec(self) -> &'static ChipSpec {
        &CHIPS[self as usize]
    }

    /// The chip's name as the spec writes it, e.g. `"YM2612"`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        self.spec().name
    }

    /// The chip's common family nickname, e.g. `"OPL3"` for the YMF262, or
    /// `None` for a part with no well-known short name.
    ///
    /// Yamaha's FM and PSG parts are known by these tags far more than by their
    /// part numbers, so the picker shows the nickname under the part name. It is
    /// a display alias only -- never a config key (that is [`slug`](Self::slug))
    /// and never the hardware variant (that is [`variant_name`](Self::variant_name)).
    #[must_use]
    pub const fn nickname(self) -> Option<&'static str> {
        Some(match self {
            Self::Ym2413 => "OPLL",
            Self::Ym2612 => "OPN2",
            Self::Ym2151 => "OPM",
            Self::Ym2203 => "OPN",
            Self::Ym2608 => "OPNA",
            Self::Ym2610 => "OPNB",
            Self::Ym3812 => "OPL2",
            Self::Ym3526 => "OPL",
            Self::Y8950 => "MSX-AUDIO",
            Self::Ymf262 => "OPL3",
            Self::Ymf278b => "OPL4",
            Self::Ymf271 => "OPX",
            Self::Sn76489 => "PSG",
            Self::Ay8910 => "SSG",
            Self::K051649 => "SCC",
            _ => return None,
        })
    }

    /// The chip's id in the spec's own numbering -- the byte the v1.70 extra
    /// header and the `0x90` DAC-stream setup command identify a chip by.
    ///
    /// It is the enum's own order, because the spec numbers chips in the order
    /// it added their clock fields, which is the order the header lays them out
    /// in. `the_chip_ids_match_the_spec` pins the ones worth naming.
    #[must_use]
    pub const fn id(self) -> u8 {
        self as u8
    }

    /// The chip an id in that numbering names, or `None` for one the spec has
    /// not assigned.
    ///
    /// Bit 7 is *not* handled here: in both places this numbering appears it
    /// carries a second-instance flag, and stripping it is the caller's job
    /// because only the caller knows what to do with the answer.
    #[must_use]
    pub fn from_id(id: u8) -> Option<Self> {
        CHIPS.get(id as usize).map(|spec| spec.kind)
    }

    /// The offset of this chip's clock field in the header.
    #[must_use]
    pub const fn clock_offset(self) -> usize {
        self.spec().clock
    }

    /// The first VGM version that defines this chip's clock field, as BCD.
    #[must_use]
    pub const fn since_version(self) -> u32 {
        self.spec().since
    }

    /// What bit 31 of this chip's clock means, where the spec defines it.
    #[must_use]
    pub const fn variant_name(self) -> Option<&'static str> {
        self.spec().variant
    }

    /// A stable identifier for config keys and core ids, e.g. `"ym2612"`.
    ///
    /// Lowercase and free of punctuation, so it drops into an ini key
    /// (`audio.core.ym2612`) or a core id (`"ym2612.nuked"`) without escaping.
    /// It is spelled out in the chip table rather than derived from
    /// [`name`](Self::name): a display name is copy and may be reworded, and a
    /// reworded slug would silently relocate a setting the user had chosen.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        self.spec().slug
    }

    /// The chip a slug names, or `None`. The inverse of [`slug`](Self::slug),
    /// for reading a config key back.
    #[must_use]
    pub fn from_slug(slug: &str) -> Option<Self> {
        CHIPS
            .iter()
            .find(|spec| spec.slug == slug)
            .map(|spec| spec.kind)
    }
}

/// The header fields an edit of the stream re-derives, as stored: see
/// [`VgmHeader::stream_fields`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamFields {
    loop_offset: u32,
    loop_samples: u32,
    total_samples: u32,
}

/// A chip a file actually declares: the clock, and what the flag bits say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChipUse {
    pub kind: ChipKind,
    /// The clock in Hz, with the dual and variant bits masked off.
    pub clock: u32,
    /// Bit 30: a second instance of this chip is present.
    pub dual: bool,
    /// Bit 31: the chip's variant, named by [`ChipKind::variant_name`].
    pub variant: bool,
}

impl ChipUse {
    /// Whether this is a T6W28 -- an SN76489 with split stereo, which the spec
    /// signals by setting *both* flag bits rather than by a variant bit alone.
    #[must_use]
    pub const fn is_t6w28(&self) -> bool {
        matches!(self.kind, ChipKind::Sn76489) && self.variant && self.dual
    }

    /// Whether this YM3812 asks for the SB Pro stereo image: the
    /// (spec-meaningless-for-OPL) bit-31 flag `dro2vgm` sets, meaning chip 1
    /// plays hard left and chip 2 hard right. The player owes that image
    /// itself -- an OPL2 has no pan of its own -- so the VGM engine reads this
    /// to hard-pan the instances.
    ///
    /// Keyed on bit 31 alone, per the reference: `vgmplayer.cpp` pans any
    /// YM3812 whose clock carries it, dual bit or not, so a degenerate
    /// single-chip file with bit 31 plays hard left at doubled level there --
    /// and now here too. The 27 genuine twin-YM3812 arcade boards carry the
    /// dual bit *without* bit 31 (one mono speaker), so they answer `false`
    /// and stay centred.
    #[must_use]
    pub const fn is_dual_opl2_stereo(&self) -> bool {
        matches!(self.kind, ChipKind::Ym3812) && self.variant
    }

    /// How to name this chip in a description or a UI, e.g. `"YM3438"`,
    /// `"YMF262 x2"`.
    ///
    /// The variant bit only renames the chip where the spec says what it means;
    /// `dro2vgm` sets it on dual OPL2 clocks where it means nothing, so an
    /// unnamed variant is passed over rather than guessed at.
    #[must_use]
    pub fn label(&self) -> String {
        if self.is_t6w28() {
            return "T6W28".to_owned();
        }
        let base = match (self.variant, self.kind.variant_name()) {
            (true, Some(variant)) => variant,
            _ => self.kind.name(),
        };
        if self.dual {
            format!("{base} x2")
        } else {
            base.to_owned()
        }
    }
}

/// A second-instance clock from the v1.70 extra header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtraClock {
    /// The chip's id in the extra header's own numbering, not [`ChipKind`].
    pub chip_id: u8,
    pub clock: u32,
}

/// A per-chip volume from the v1.70 extra header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtraVolume {
    pub chip_id: u8,
    /// Bit 7 of the chip id: the volume applies to the paired chip.
    pub paired: bool,
    /// Bit 0 of the flags byte: the volume applies to the second instance.
    pub second_instance: bool,
    /// Bit 15 clear: an absolute volume. Bit 15 set: a factor of `volume/0x100`.
    pub relative: bool,
    pub volume: u16,
}

/// The v1.70 extra header: per-chip clocks and volumes that do not fit the
/// fixed header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtraHeader {
    pub clocks: Vec<ExtraClock>,
    pub volumes: Vec<ExtraVolume>,
}

/// Chip settings that live in their own bytes rather than in a clock field.
///
/// Every one of these is zero when its field is outside the header. They exist
/// for the playback engine to come; nothing in the metadata tier reads them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChipSettings {
    pub sn76489_feedback: u16,
    pub sn76489_shift_width: u8,
    pub sn76489_flags: u8,
    pub sega_pcm_interface: u32,
    pub ay8910_type: u8,
    pub ay8910_flags: u8,
    pub ym2203_ay_flags: u8,
    pub ym2608_ay_flags: u8,
    pub okim6258_flags: u8,
    pub k054539_flags: u8,
    pub c140_type: u8,
    pub es5503_channels: u8,
    pub es5505_channels: u8,
    pub c352_clock_divider: u8,
}

/// A parsed VGM header, with its bytes kept verbatim.
///
/// The raw bytes are what a write emits, patched only where a value can have
/// changed -- the same discipline as [`VgmMeta`](super::VgmMeta), and what makes
/// an unedited round trip byte-exact even for chips this app knows nothing
/// about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VgmHeader {
    raw: Vec<u8>,
    version: u32,
    data_start: usize,
    gd3_offset: Option<usize>,
    total_samples: u32,
    loop_offset: u32,
    loop_num_samples: u32,
    rate: u32,
    volume_modifier: u8,
    loop_base: u8,
    loop_modifier: u8,
    chips: Vec<ChipUse>,
    tail_chip_ids: Vec<u8>,
    settings: ChipSettings,
    extra: Option<ExtraHeader>,
}

impl VgmHeader {
    /// Parses the header of a (decompressed) VGM file.
    ///
    /// # Errors
    /// If the magic is wrong, the version predates 1.00, or the data offset
    /// points outside the file.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut reader = ByteReader::new(bytes);
        let magic = reader.take(4)?;
        if magic != super::io::MAGIC {
            return Err(Error::file(format!(
                "Does not appear to be a VGM file (invalid header. Expected {}, found {}).",
                String::from_utf8_lossy(super::io::MAGIC),
                String::from_utf8_lossy(magic),
            )));
        }

        reader.seek(offset::VERSION)?;
        let version = reader.u32_le()?;
        if version < MINIMUM_VERSION {
            return Err(Error::file(format!(
                "Unsupported VGM version {}; v1.00 is the minimum.",
                format_version(version)
            )));
        }

        let data_start = data_start(bytes, version)?;
        if data_start > bytes.len() {
            return Err(Error::file(format!(
                "VGM data starts at {data_start:#X}, past the end of the {} byte file",
                bytes.len()
            )));
        }
        // Reads stop at the data, never past it: beyond this point the bytes are
        // the command stream, not header fields.
        let header = &bytes[..data_start];
        // The chip clocks and settings stop earlier still, where a v1.70 extra
        // header begins -- the reference's `_hdrLenFile = min(dataOfs,
        // extraHdrOfs)` (vgmplayer.cpp ~289-298). `raw` keeps the full slice;
        // only the read views are bounded, so extra-header bytes below the data
        // offset are never decoded as phantom chip clocks.
        let chip_header = &bytes[..chip_header_end(header, data_start)];

        let gd3_offset = match u32_at(header, offset::GD3) {
            0 => None,
            relative => Some(widen_offset(offset::GD3, relative)),
        };

        let chips = read_chips(chip_header, version);
        let tail_chip_ids = read_tail_chip_ids(chip_header);
        // The extra header is parsed from the full bytes, its pointer read from
        // the (always in-range) 0xBC field -- so the clocks/volumes lists that
        // sit past the cut stay readable, as the reference reads them from the
        // untouched file data.
        let extra = read_extra_header(bytes, header, version);

        Ok(Self {
            raw: header.to_vec(),
            version,
            data_start,
            gd3_offset,
            total_samples: u32_at(header, offset::TOTAL_SAMPLES),
            loop_offset: u32_at(header, offset::LOOP_OFFSET),
            loop_num_samples: u32_at(header, offset::LOOP_NUM_SAMPLES),
            rate: u32_at(header, offset::RATE),
            volume_modifier: u8_at(header, offset::VOLUME_MODIFIER),
            loop_base: u8_at(header, offset::LOOP_BASE),
            loop_modifier: u8_at(header, offset::LOOP_MODIFIER),
            chips,
            tail_chip_ids,
            settings: read_settings(chip_header),
            extra,
        })
    }

    /// The header bytes, from the magic up to the start of the command stream.
    #[must_use]
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    /// The declared version, as BCD: `0x151` is v1.51.
    #[must_use]
    pub const fn version(&self) -> u32 {
        self.version
    }

    /// The version as it is written, e.g. `"1.51"`.
    #[must_use]
    pub fn version_string(&self) -> String {
        format_version(self.version)
    }

    /// The absolute offset the command stream starts at, which is also the end
    /// of the header.
    #[must_use]
    pub const fn data_start(&self) -> usize {
        self.data_start
    }

    /// The absolute offset of the GD3 tag, if the file declares one.
    #[must_use]
    pub const fn gd3_offset(&self) -> Option<usize> {
        self.gd3_offset
    }

    /// The song's length in samples, as the header declares it.
    ///
    /// The metadata tier trusts this field, as `vgm_stat` does. Where the
    /// command stream disagrees, the reader says so.
    #[must_use]
    pub const fn total_samples(&self) -> u32 {
        self.total_samples
    }

    /// Sets the song's length in samples, in the parsed value and the raw bytes
    /// both. The field has existed since v1.00, so it is always there to set.
    pub fn set_total_samples(&mut self, samples: u32) {
        put_u32(&mut self.raw, offset::TOTAL_SAMPLES, samples);
        self.total_samples = samples;
    }

    /// The fields an edit of the stream re-derives -- the loop's offset and
    /// length and the song's length -- exactly as stored, for an undo to put
    /// back with [`Self::restore_stream_fields`] and touch nothing else.
    #[must_use]
    pub const fn stream_fields(&self) -> StreamFields {
        StreamFields {
            loop_offset: self.loop_offset,
            loop_samples: self.loop_num_samples,
            total_samples: self.total_samples,
        }
    }

    /// Puts back what [`Self::stream_fields`] captured, byte for byte.
    pub fn restore_stream_fields(&mut self, fields: StreamFields) {
        put_u32(&mut self.raw, offset::LOOP_OFFSET, fields.loop_offset);
        put_u32(&mut self.raw, offset::LOOP_NUM_SAMPLES, fields.loop_samples);
        self.loop_offset = fields.loop_offset;
        self.loop_num_samples = fields.loop_samples;
        self.set_total_samples(fields.total_samples);
    }

    /// Restamps the version, in the parsed value and the raw bytes both.
    ///
    /// Only the field: the header keeps its size, and readers find the data
    /// through the data-offset field rather than by assuming a size for the
    /// version. Returns whether the value changed.
    pub fn set_version(&mut self, version: u32) -> bool {
        if self.version == version {
            return false;
        }
        self.version = version;
        if self.raw.len() >= offset::VERSION + 4 {
            self.raw[offset::VERSION..offset::VERSION + 4].copy_from_slice(&version.to_le_bytes());
        }
        true
    }

    /// Sets the loop, as an absolute byte offset and a length in samples, or
    /// clears it with `None` -- both fields zero, as the spec wants for a file
    /// that does not loop.
    pub fn set_loop(&mut self, absolute: Option<usize>, samples: u32) {
        let (relative, samples) = match absolute {
            Some(absolute) => ((absolute - offset::LOOP_OFFSET) as u32, samples),
            None => (0, 0),
        };
        put_u32(&mut self.raw, offset::LOOP_OFFSET, relative);
        put_u32(&mut self.raw, offset::LOOP_NUM_SAMPLES, samples);
        self.loop_offset = relative;
        self.loop_num_samples = samples;
    }

    /// The loop's length in samples, or `None` if the file does not loop.
    #[must_use]
    pub const fn loop_samples(&self) -> Option<u32> {
        if self.loop_offset == 0 {
            None
        } else {
            Some(self.loop_num_samples)
        }
    }

    /// The absolute offset the loop restarts at, or `None` if it does not loop.
    #[must_use]
    pub const fn loop_offset(&self) -> Option<usize> {
        if self.loop_offset == 0 {
            None
        } else {
            Some(widen_offset(offset::LOOP_OFFSET, self.loop_offset))
        }
    }

    /// The `rate` field: the playback rate of the recorded system, or 0.
    #[must_use]
    pub const fn rate(&self) -> u32 {
        self.rate
    }

    #[must_use]
    pub const fn volume_modifier(&self) -> u8 {
        self.volume_modifier
    }

    /// Whether the header reaches the volume modifier at `0x7C`, which is when
    /// players read it.
    ///
    /// The spec lists the field as a v1.60 addition, but the reference player
    /// decides by header length, not version: VGMPlay 0.52's `ReadVGMHeader`
    /// takes the header to run to the data offset from 1.50 on ("to support
    /// things like the Volume Modifiers in v1.50 files") and to be `0x40` bytes
    /// before it, and libvgm's `vgmplayer.cpp` does the same. A v1.50 or v1.51
    /// file whose data starts at `0x80` plays at the modifier it carries. That
    /// is the rule this header is parsed by too, so the slot exists exactly
    /// when players will honour it.
    #[must_use]
    pub fn has_volume_modifier_slot(&self) -> bool {
        self.raw.len() > offset::VOLUME_MODIFIER
    }

    /// Sets the volume modifier, in the parsed value and the raw bytes both --
    /// the raw ones being what a write emits.
    ///
    /// Returns `false`, changing nothing, when the header has no slot for it
    /// ([`Self::has_volume_modifier_slot`]): before v1.50, or when the data
    /// starts before `0x7D`. [`crate::vgm::version::upgrade_for_volume_modifier`]
    /// makes room.
    pub fn set_volume_modifier(&mut self, modifier: u8) -> bool {
        let Some(slot) = self.raw.get_mut(offset::VOLUME_MODIFIER) else {
            return false;
        };
        *slot = modifier;
        self.volume_modifier = modifier;
        true
    }

    #[must_use]
    pub const fn loop_base(&self) -> u8 {
        self.loop_base
    }

    #[must_use]
    pub const fn loop_modifier(&self) -> u8 {
        self.loop_modifier
    }

    /// Whether the header reaches the loop base and modifier at `0x7E`/`0x7F`
    /// -- the same header-length rule as
    /// [`Self::has_volume_modifier_slot`], two bytes further on.
    #[must_use]
    pub fn has_loop_count_slots(&self) -> bool {
        self.raw.len() > offset::LOOP_MODIFIER
    }

    /// Sets the loop base and modifier -- the two bytes `vgm_stat`'s play-count
    /// formula reads.
    ///
    /// Returns `false` when the header stops before them and so has nowhere to
    /// put them; they are v1.51/v1.60 additions, and a shorter header predates
    /// both.
    pub fn set_loop_counts(&mut self, base: u8, modifier: u8) -> bool {
        if !self.has_loop_count_slots() {
            return false;
        }
        self.raw[offset::LOOP_BASE] = base;
        self.raw[offset::LOOP_MODIFIER] = modifier;
        self.loop_base = base;
        self.loop_modifier = modifier;
        true
    }

    /// How many times a file that asks to loop `loops` times actually plays,
    /// scaled by the loop base and modifier -- the reference's
    /// `GetModifiedLoopCount`: `(loops * modifier + 8) / 16 - base`, where a
    /// modifier of 0 means `0x10` (no scaling) and the base is a signed byte.
    /// Clamped to at least one play.
    ///
    /// The one home for this arithmetic: the player scales a user loop count
    /// with it, and `pack`'s track durations count `modified_loop_count(2)`.
    #[must_use]
    pub fn modified_loop_count(&self, loops: u32) -> u32 {
        let modifier = match self.loop_modifier {
            0 => 0x10,
            other => i64::from(other),
        };
        let base = i64::from(self.loop_base as i8);
        let count = (i64::from(loops) * modifier + 8) / 16 - base;
        u32::try_from(count.max(1)).unwrap_or(u32::MAX)
    }

    /// Every chip the file declares a non-zero clock for, in header order.
    #[must_use]
    pub fn chips(&self) -> &[ChipUse] {
        &self.chips
    }

    /// The declared chips past this table's 42 kinds -- the reference's tail
    /// rows (K007232, K005289, MSM5205, MSM5232, BSMT2000, ICS2115), returned
    /// as their extra-header ids `0x2A`-`0x2F`.
    ///
    /// The engine cannot play them (a roster gap), but the reference's
    /// whole-mix loudness normalisation counts every declared chip, so their
    /// presence must still weight the balance estimate. Computed once at parse
    /// from the bounded chip header (so an extra header below the data offset
    /// cannot forge them) and filtered so a tail id can never also be a real
    /// chip -- see [`read_tail_chip_ids`].
    #[must_use]
    pub fn tail_chip_ids(&self) -> &[u8] {
        &self.tail_chip_ids
    }

    /// Reassigns a v1.00/1.01 file's shared FM clock to `kind`.
    ///
    /// Those versions had one FM clock field (0x10), later the YM2413's alone;
    /// the reference scans the first FM command to learn which chip the file
    /// really writes (`ParseFileForFMClocks`) and moves the clock accordingly.
    /// The file reader performs that scan and calls this with its answer -- a
    /// projection only: the raw header bytes stay put, so a save still writes
    /// the file back verbatim.
    pub(crate) fn retarget_v101_fm(&mut self, kind: ChipKind) {
        if let Some(entry) = self
            .chips
            .iter_mut()
            .find(|entry| entry.kind == ChipKind::Ym2413)
        {
            entry.kind = kind;
        }
    }

    /// Whether `kind` is one of the chips this file declares.
    #[must_use]
    pub fn has_chip(&self, kind: ChipKind) -> bool {
        self.chips.iter().any(|chip| chip.kind == kind)
    }

    /// Whether every chip this file declares is an OPL the editor can open.
    ///
    /// A file with no chips at all is not OPL: there is nothing to play.
    #[must_use]
    pub fn is_opl_only(&self) -> bool {
        !self.chips.is_empty()
            && self.chips.iter().all(|chip| {
                matches!(
                    chip.kind,
                    ChipKind::Ym3812 | ChipKind::Ymf262 | ChipKind::Ym3526 | ChipKind::Y8950
                )
            })
    }

    /// The chips as a comma-separated list of labels, e.g. `"SN76489, YM2413"`.
    #[must_use]
    pub fn chip_list(&self) -> String {
        self.chips
            .iter()
            .map(ChipUse::label)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The per-chip settings bytes.
    #[must_use]
    pub const fn settings(&self) -> &ChipSettings {
        &self.settings
    }

    /// The v1.70 extra header, if the file has one.
    #[must_use]
    pub const fn extra(&self) -> Option<&ExtraHeader> {
        self.extra.as_ref()
    }

    /// The clock and variant one instance of `kind` runs at.
    ///
    /// Instance 0 -- and any instance the extra header does not list -- takes
    /// the base clock field. A second instance resolves through the v1.70
    /// extra-header clock list, as the reference's `GetChipClock` walks
    /// `_xHdrChipClk`, so a dual declaration whose two chips run at different
    /// clocks plays each at its own. The single source of truth for this, used
    /// at both core construction and rewind, so the two cannot drift.
    #[must_use]
    pub fn instance_clock(&self, kind: ChipKind, instance: u8) -> Option<(u32, bool)> {
        let base = self.chips.iter().find(|chip| chip.kind == kind)?;
        if instance != 0
            && let Some(entry) = self.extra.as_ref().and_then(|extra| {
                extra
                    .clocks
                    .iter()
                    .find(|entry| ChipKind::from_id(entry.chip_id) == Some(kind))
            })
        {
            return Some((entry.clock & CLOCK_MASK, entry.clock & VARIANT_FLAG != 0));
        }
        Some((base.clock, base.variant))
    }
}

// ---------------------------------------------------------------------------

/// Where the command stream starts.
///
/// Before v1.50 there is no data-offset field and the data always starts at
/// 0x40; a zero field means the same thing, which some writers rely on.
fn data_start(bytes: &[u8], version: u32) -> Result<usize> {
    if version < DATA_OFFSET_VERSION {
        return Ok(LEGACY_DATA_START);
    }
    let mut reader = ByteReader::new(bytes);
    reader.seek(offset::DATA_OFFSET)?;
    Ok(match reader.u32_le()? {
        0 => LEGACY_DATA_START,
        relative => widen_offset(offset::DATA_OFFSET, relative),
    })
}

/// Widens an untrusted relative pointer onto its base offset without wrapping.
///
/// `relative` is a `u32` straight from the file. On wasm32 a `usize` is also 32
/// bits, so `base + relative` could wrap to a small in-range value that then
/// reads the wrong bytes -- the same hazard `io/dro.rs` guards for its pair
/// count. Saturating instead lands past any real offset, so the bounds check
/// that always follows (a `.get()`, a `seek`, or a `> len`) rejects it cleanly.
pub(crate) const fn widen_offset(base: usize, relative: u32) -> usize {
    base.saturating_add(relative as usize)
}

/// A `u32` field, or zero if it falls outside the header.
fn u32_at(header: &[u8], at: usize) -> u32 {
    match header.get(at..at + 4) {
        Some(slice) => u32::from_le_bytes(slice.try_into().expect("a four byte slice")),
        None => 0,
    }
}

fn u16_at(header: &[u8], at: usize) -> u16 {
    match header.get(at..at + 2) {
        Some(slice) => u16::from_le_bytes(slice.try_into().expect("a two byte slice")),
        None => 0,
    }
}

fn u8_at(header: &[u8], at: usize) -> u8 {
    header.get(at).copied().unwrap_or(0)
}

/// Writes a `u32` field. The fields this is used on are all inside the smallest
/// legal header, so the slot always exists.
fn put_u32(header: &mut [u8], at: usize, value: u32) {
    header[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// Where the chip-clock and settings reads must stop: the data offset, or the
/// v1.70 extra header if one is pointed at from `0xBC` and begins below the
/// data. Mirrors the reference's `_hdrLenFile = min(dataOfs, extraHdrOfs)`
/// (vgmplayer.cpp ~289-293), which reads `0xBC` only for a header long enough
/// to hold it.
fn chip_header_end(header: &[u8], data_start: usize) -> usize {
    if data_start < offset::EXTRA_HEADER + 4 {
        return data_start;
    }
    match u32_at(header, offset::EXTRA_HEADER) {
        0 => data_start,
        // `.min` cuts only when the extra header resolves strictly below the
        // data (equal yields no cut, matching the reference's `>` test);
        // `widen_offset` saturates, so a bogus far pointer yields data_start.
        relative => widen_offset(offset::EXTRA_HEADER, relative).min(data_start),
    }
}

/// The declared tail chips, as their extra-header ids `0x2A`-`0x2F`.
///
/// The ids run from the roster boundary ([`CHIP_COUNT`]) up, at clock offsets
/// `0xE8`, `0xEC`, ... from the reference's `_CHIPCLK_OFS` table (the byte
/// after Mikey's clock at `0xE4`). The `from_id` filter is the double-count
/// guard: if the roster ever grows so an id in this range becomes a real
/// [`ChipKind`], `read_chips` counts it and this loop skips it, instead of both
/// counting it.
fn read_tail_chip_ids(chip_header: &[u8]) -> Vec<u8> {
    const TAIL_CLOCK_BASE: usize = 0xE8;
    let base = CHIP_COUNT as u8;
    (0u8..6)
        .map(|index| base + index)
        .filter(|&id| ChipKind::from_id(id).is_none())
        .filter(|&id| {
            let at = TAIL_CLOCK_BASE + usize::from(id - base) * 4;
            u32_at(chip_header, at) & CLOCK_MASK != 0
        })
        .collect()
}

fn read_chips(header: &[u8], version: u32) -> Vec<ChipUse> {
    let mut chips = Vec::new();
    for spec in &CHIPS {
        let raw = u32_at(header, spec.clock);
        let clock = raw & CLOCK_MASK;
        if clock == 0 {
            continue;
        }
        // Every clock field that physically fits before the data offset
        // counts, whatever version the file declares -- the reference reads
        // the header the same way, so a rip whose tool forgot to bump the
        // version still gets its chip instead of rendering it silent. The
        // bound is real: `header` ends at the data offset, and `u32_at` reads
        // absent fields as zero, so an old short header cannot invent chips
        // out of the data. A *declared-long* header with junk in a
        // later-version field is misread identically by the reference, which
        // is the parity this chooses. The version is still logged, because a
        // field past the declared version is worth a look.
        if version < spec.since {
            log::debug!(
                "VGM has bytes at the {} clock, which arrived in v{}, but calls itself v{}; \
                 reading them as a chip anyway, as the reference does",
                spec.name,
                format_version(spec.since),
                format_version(version)
            );
        }
        chips.push(ChipUse {
            kind: spec.kind,
            clock,
            dual: raw & DUAL_CHIP_FLAG != 0,
            variant: raw & VARIANT_FLAG != 0,
        });
    }
    chips
}

fn read_settings(header: &[u8]) -> ChipSettings {
    ChipSettings {
        sn76489_feedback: u16_at(header, offset::SN76489_FEEDBACK),
        sn76489_shift_width: u8_at(header, offset::SN76489_SHIFT_WIDTH),
        sn76489_flags: u8_at(header, offset::SN76489_FLAGS),
        sega_pcm_interface: u32_at(header, offset::SEGA_PCM_INTERFACE),
        ay8910_type: u8_at(header, offset::AY8910_TYPE),
        ay8910_flags: u8_at(header, offset::AY8910_FLAGS),
        ym2203_ay_flags: u8_at(header, offset::YM2203_AY_FLAGS),
        ym2608_ay_flags: u8_at(header, offset::YM2608_AY_FLAGS),
        okim6258_flags: u8_at(header, offset::OKIM6258_FLAGS),
        k054539_flags: u8_at(header, offset::K054539_FLAGS),
        c140_type: u8_at(header, offset::C140_TYPE),
        es5503_channels: u8_at(header, offset::ES5503_CHANNELS),
        es5505_channels: u8_at(header, offset::ES5505_CHANNELS),
        c352_clock_divider: u8_at(header, offset::C352_CLOCK_DIVIDER),
    }
}

/// Reads the v1.70 extra header, if the file points at one.
///
/// A malformed extra header is dropped with a warning rather than failing the
/// read: it only carries second-instance clocks and per-chip volumes, and the
/// bytes survive verbatim in the header either way, so losing the parse costs
/// nothing that matters before playback.
fn read_extra_header(bytes: &[u8], header: &[u8], version: u32) -> Option<ExtraHeader> {
    let relative = u32_at(header, offset::EXTRA_HEADER);
    if relative == 0 {
        return None;
    }
    let at = widen_offset(offset::EXTRA_HEADER, relative);
    match parse_extra_header(bytes, at) {
        Ok(extra) => {
            if version < 0x0000_0170 {
                log::warn!(
                    "VGM has a v1.70 extra header but calls itself v{}; reading it anyway",
                    format_version(version)
                );
            }
            Some(extra)
        }
        Err(error) => {
            log::warn!("Ignoring a malformed VGM extra header at {at:#X}: {error}");
            None
        }
    }
}

fn parse_extra_header(bytes: &[u8], at: usize) -> Result<ExtraHeader> {
    let mut reader = ByteReader::new(bytes);
    reader.seek(at)?;
    let size = reader.u32_le()? as usize;

    // The size covers the extra header's own fields, so it says which of them
    // exist -- a 4-byte one has neither list.
    let clocks_at = (size >= 8).then(|| reader.u32_le()).transpose()?;
    let volumes_at = (size >= 12).then(|| reader.u32_le()).transpose()?;

    let mut extra = ExtraHeader::default();
    // Each offset is relative to its own position: the clock field sits at
    // `at + 4`, the volume field at `at + 8`.
    if let Some(relative) = clocks_at.filter(|&relative| relative != 0) {
        reader.seek(widen_offset(at + 4, relative))?;
        let count = reader.u8()?;
        for _ in 0..count {
            extra.clocks.push(ExtraClock {
                chip_id: reader.u8()?,
                clock: reader.u32_le()?,
            });
        }
    }
    if let Some(relative) = volumes_at.filter(|&relative| relative != 0) {
        reader.seek(widen_offset(at + 8, relative))?;
        let count = reader.u8()?;
        for _ in 0..count {
            let chip_id = reader.u8()?;
            let flags = reader.u8()?;
            let volume = reader.u16_le()?;
            extra.volumes.push(ExtraVolume {
                chip_id: chip_id & 0x7F,
                paired: chip_id & 0x80 != 0,
                second_instance: flags & 0x01 != 0,
                relative: volume & 0x8000 != 0,
                volume: volume & 0x7FFF,
            });
        }
    }
    Ok(extra)
}

/// Formats a BCD version field the way the spec writes it: `0x151` is `1.51`.
#[must_use]
pub fn format_version(version: u32) -> String {
    format!("{:X}.{:02X}", (version >> 8) & 0xFF, version & 0xFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VGM_FIXTURE: &[u8] = include_bytes!("../../../../tests/lsl3_score_up.vgm");

    /// Builds a header of `size` bytes declaring `version`, with the data
    /// starting right after it.
    fn header(version: u32, size: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; size];
        bytes[..4].copy_from_slice(super::super::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, version);
        put_u32(
            &mut bytes,
            offset::DATA_OFFSET,
            (size - offset::DATA_OFFSET) as u32,
        );
        bytes
    }

    fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// A header plus a one-command body, so the data start is real.
    fn file(header: Vec<u8>) -> Vec<u8> {
        let mut bytes = header;
        bytes.push(0x66);
        bytes
    }

    #[test]
    fn the_chip_table_is_in_enum_order() {
        for (index, spec) in CHIPS.iter().enumerate() {
            assert_eq!(spec.kind as usize, index, "{} is out of order", spec.name);
        }
        assert_eq!(ChipKind::all().count(), CHIP_COUNT);
    }

    /// Slugs key config entries and core ids, so a duplicate would make two
    /// chips share one setting and a stray character would need escaping in an
    /// ini key. Both are the sort of thing a new chip row gets wrong once.
    #[test]
    fn every_slug_is_unique_and_key_safe() {
        let mut seen = std::collections::HashSet::new();
        for chip in ChipKind::all() {
            let slug = chip.slug();
            assert!(!slug.is_empty(), "{} has no slug", chip.name());
            assert!(
                slug.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
                "{slug} is not safe in an ini key"
            );
            assert!(seen.insert(slug), "{slug} is used twice");
            assert_eq!(ChipKind::from_slug(slug), Some(chip), "{slug} round-trips");
        }
        assert_eq!(ChipKind::from_slug("ym9999"), None);
    }

    /// The spec's chip numbering, spot-checked at the values that matter: the
    /// ends, and the chips whose DAC streams this engine will actually serve.
    #[test]
    fn the_chip_ids_match_the_spec() {
        for (id, kind) in [
            (0x00, ChipKind::Sn76489),
            (0x02, ChipKind::Ym2612),
            (0x04, ChipKind::SegaPcm),
            (0x11, ChipKind::Pwm),
            (0x17, ChipKind::Okim6258),
            (0x1B, ChipKind::HuC6280),
            (0x29, ChipKind::Mikey),
        ] {
            assert_eq!(kind.id(), id, "{}", kind.name());
            assert_eq!(ChipKind::from_id(id), Some(kind));
        }
        // One past the end is not a chip.
        assert_eq!(ChipKind::from_id(0x2A), None);
        // And every chip round-trips.
        for kind in ChipKind::all() {
            assert_eq!(ChipKind::from_id(kind.id()), Some(kind));
        }
    }

    #[test]
    fn a_restamped_version_reaches_the_raw_bytes() {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(b"Vgm ");
        bytes[offset::VERSION..offset::VERSION + 4].copy_from_slice(&0x171u32.to_le_bytes());
        bytes[offset::DATA_OFFSET..offset::DATA_OFFSET + 4]
            .copy_from_slice(&((0x100 - offset::DATA_OFFSET) as u32).to_le_bytes());
        let mut header = VgmHeader::parse(&bytes).unwrap();

        assert!(header.set_version(0x151), "it changed");
        assert_eq!(header.version(), 0x151);
        assert_eq!(
            &header.raw()[offset::VERSION..offset::VERSION + 4],
            &0x151u32.to_le_bytes(),
            "a write goes out through the bytes, which is what a save emits"
        );
        assert!(!header.set_version(0x151), "and setting it again does not");
    }

    #[test]
    fn the_chip_table_is_sorted_by_offset() {
        for pair in CHIPS.windows(2) {
            assert!(
                pair[0].clock < pair[1].clock,
                "{} at {:#X} should precede {} at {:#X}",
                pair[0].name,
                pair[0].clock,
                pair[1].name,
                pair[1].clock
            );
        }
    }

    /// Every clock field must be far enough into the header to be reachable,
    /// and none may collide with a field the spec puts elsewhere.
    #[test]
    fn no_chip_clock_overlaps_a_settings_byte() {
        let settings = [
            offset::SN76489_FEEDBACK,
            offset::SN76489_SHIFT_WIDTH,
            offset::SN76489_FLAGS,
            offset::SEGA_PCM_INTERFACE,
            offset::AY8910_TYPE,
            offset::VOLUME_MODIFIER,
            offset::LOOP_BASE,
            offset::LOOP_MODIFIER,
            offset::EXTRA_HEADER,
            offset::ES5503_CHANNELS,
            offset::C352_CLOCK_DIVIDER,
        ];
        for spec in &CHIPS {
            for byte in spec.clock..spec.clock + 4 {
                assert!(
                    !settings.contains(&byte),
                    "{}'s clock covers {byte:#X}",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn the_opl2_fixture_parses() {
        let parsed = VgmHeader::parse(VGM_FIXTURE).unwrap();
        assert_eq!(parsed.version(), 0x151);
        assert_eq!(parsed.version_string(), "1.51");
        assert_eq!(parsed.data_start(), 0x80);
        assert_eq!(parsed.raw(), &VGM_FIXTURE[..0x80]);
        assert_eq!(parsed.total_samples(), 118_320);
        assert_eq!(parsed.loop_offset(), None);
        assert_eq!(parsed.loop_samples(), None);
        assert_eq!(parsed.gd3_offset(), None);
        assert_eq!(parsed.rate(), 1000);

        let chips = parsed.chips();
        assert_eq!(chips.len(), 1);
        assert_eq!(chips[0].kind, ChipKind::Ym3812);
        assert_eq!(chips[0].clock, 3_579_545);
        assert!(!chips[0].dual);
        assert_eq!(parsed.chip_list(), "YM3812");
        assert!(parsed.is_opl_only());
    }

    #[test]
    fn a_field_past_the_data_start_does_not_exist() {
        // A minimal header stopping at 0x60 has no YM3812 field at 0x50... and
        // no AY8910 field at 0x74 to misread as a clock either.
        let mut bytes = header(0x151, 0x60);
        put_u32(&mut bytes, ChipKind::Ym2612.clock_offset(), 7_670_454);
        let mut bytes = file(bytes);
        // Command bytes that would read as a fat AY8910 clock if the header
        // were allowed to run past its end.
        bytes.extend_from_slice(&[0xFF; 32]);

        let parsed = VgmHeader::parse(&bytes).unwrap();
        assert_eq!(parsed.data_start(), 0x60);
        assert_eq!(parsed.raw().len(), 0x60);
        let kinds: Vec<ChipKind> = parsed.chips().iter().map(|chip| chip.kind).collect();
        assert_eq!(kinds, [ChipKind::Ym2612], "only the in-header clock counts");
    }

    #[test]
    fn a_pre_1_50_file_starts_its_data_at_0x40() {
        let mut bytes = vec![0u8; 0x40];
        bytes[..4].copy_from_slice(super::super::io::MAGIC);
        put_u32(&mut bytes, offset::VERSION, 0x101);
        put_u32(&mut bytes, ChipKind::Sn76489.clock_offset(), 3_579_545);
        put_u32(&mut bytes, ChipKind::Ym2413.clock_offset(), 3_579_545);
        // Deliberately garbage: a pre-1.50 file has no data-offset field, so
        // these bytes are not one.
        put_u32(&mut bytes, offset::DATA_OFFSET, 0xDEAD_BEEF);
        let bytes = file(bytes);

        let parsed = VgmHeader::parse(&bytes).unwrap();
        assert_eq!(parsed.data_start(), 0x40);
        assert_eq!(parsed.chip_list(), "SN76489, YM2413");
    }

    #[test]
    fn a_zero_data_offset_also_means_0x40() {
        let mut bytes = header(0x150, 0x40);
        put_u32(&mut bytes, offset::DATA_OFFSET, 0);
        put_u32(&mut bytes, ChipKind::Ym2612.clock_offset(), 7_670_454);
        let bytes = file(bytes);
        assert_eq!(VgmHeader::parse(&bytes).unwrap().data_start(), 0x40);
    }

    #[test]
    fn the_dual_bit_and_the_variant_bit_are_read_apart() {
        let mut bytes = header(0x151, 0x80);
        put_u32(
            &mut bytes,
            ChipKind::Ym2612.clock_offset(),
            7_670_454 | VARIANT_FLAG,
        );
        put_u32(
            &mut bytes,
            ChipKind::Ym2151.clock_offset(),
            3_579_545 | DUAL_CHIP_FLAG,
        );
        let bytes = file(bytes);

        let parsed = VgmHeader::parse(&bytes).unwrap();
        let [ym2612, ym2151] = parsed.chips() else {
            panic!("expected two chips, got {:?}", parsed.chips());
        };
        assert_eq!(ym2612.clock, 7_670_454, "the flag bits are masked off");
        assert!(ym2612.variant && !ym2612.dual);
        assert_eq!(ym2612.label(), "YM3438");
        assert!(ym2151.dual && !ym2151.variant);
        assert_eq!(ym2151.label(), "YM2151 x2");
        assert_eq!(parsed.chip_list(), "YM3438, YM2151 x2");
    }

    /// The T6W28 sets both bits, and is one chip rather than a pair.
    #[test]
    fn a_t6w28_is_named_rather_than_doubled() {
        let mut bytes = header(0x151, 0x80);
        put_u32(
            &mut bytes,
            ChipKind::Sn76489.clock_offset(),
            3_579_545 | VARIANT_FLAG | DUAL_CHIP_FLAG,
        );
        let bytes = file(bytes);
        let parsed = VgmHeader::parse(&bytes).unwrap();
        assert!(parsed.chips()[0].is_t6w28());
        assert_eq!(parsed.chip_list(), "T6W28");
    }

    /// `dro2vgm` sets bit 31 on dual OPL2 clocks, where the spec gives it no
    /// meaning. It must not invent a variant name.
    #[test]
    fn an_unnamed_variant_bit_does_not_rename_the_chip() {
        let mut bytes = header(0x151, 0x80);
        put_u32(
            &mut bytes,
            ChipKind::Ym3812.clock_offset(),
            3_579_545 | VARIANT_FLAG | DUAL_CHIP_FLAG,
        );
        let bytes = file(bytes);
        let parsed = VgmHeader::parse(&bytes).unwrap();
        assert_eq!(parsed.chip_list(), "YM3812 x2");
        assert!(parsed.is_opl_only());
    }

    /// The same bit-31 marker the player reads to hard-pan a dual OPL2: two
    /// YM3812s with it ask for the SB Pro stereo image; a mono twin (bit 30
    /// only), a lone chip, and an OPL3 never do.
    #[test]
    fn a_dual_opl2_with_bit_31_asks_for_stereo() {
        let ym3812 = |clock: u32| {
            let mut bytes = header(0x151, 0x80);
            put_u32(&mut bytes, ChipKind::Ym3812.clock_offset(), clock);
            VgmHeader::parse(&file(bytes)).unwrap().chips()[0].is_dual_opl2_stereo()
        };
        assert!(
            ym3812(3_579_545 | VARIANT_FLAG | DUAL_CHIP_FLAG),
            "the dro2vgm stereo pair"
        );
        assert!(
            !ym3812(3_579_545 | DUAL_CHIP_FLAG),
            "a mono arcade twin, bit 30 only"
        );
        assert!(!ym3812(3_579_545), "a lone YM3812");
        // Bit 31 without the dual bit: the reference pans it all the same
        // (hard left at doubled level), so the flag alone answers true.
        assert!(
            ym3812(3_579_545 | VARIANT_FLAG),
            "bit 31 alone still asks for the image, as the reference pans it"
        );

        // An OPL3 with both bits is a different chip, never this.
        let mut bytes = header(0x151, 0x80);
        put_u32(
            &mut bytes,
            ChipKind::Ymf262.clock_offset(),
            14_318_180 | VARIANT_FLAG | DUAL_CHIP_FLAG,
        );
        assert!(!VgmHeader::parse(&file(bytes)).unwrap().chips()[0].is_dual_opl2_stereo());
    }

    #[test]
    fn every_chip_the_spec_defines_can_be_declared_and_read_back() {
        // One file with all 42 clocks set, so nothing is missing from the table
        // and no two fields collide.
        let mut bytes = header(0x172, 0x100);
        for (index, kind) in ChipKind::all().enumerate() {
            put_u32(&mut bytes, kind.clock_offset(), 1_000 + index as u32);
        }
        let bytes = file(bytes);

        let parsed = VgmHeader::parse(&bytes).unwrap();
        assert_eq!(parsed.chips().len(), CHIP_COUNT);
        for (index, chip) in parsed.chips().iter().enumerate() {
            assert_eq!(chip.clock, 1_000 + index as u32, "{}", chip.kind.name());
            assert!(!chip.dual && !chip.variant);
        }
        assert!(!parsed.is_opl_only(), "a file this crowded is not OPL-only");
    }

    /// A clock field past the declared version still counts, as the reference
    /// reads it: a rip whose tool forgot the version bump keeps its chip. The
    /// real bound is physical -- a field past the data offset does not exist
    /// and reads as zero.
    #[test]
    fn a_clock_field_the_version_predates_is_still_a_chip() {
        // The version predates the field, but the header physically holds it.
        let mut bytes = header(0x151, 0x100);
        put_u32(&mut bytes, ChipKind::Mikey.clock_offset(), 16_000_000);
        let bytes = file(bytes);
        assert_eq!(VgmHeader::parse(&bytes).unwrap().chip_list(), "Mikey");

        // A short header ends before the field: no bytes, no chip. The data
        // offset is the bound, exactly as the reference bounds its reads.
        let mut bytes = header(0x151, 0x80);
        let clock = ChipKind::Mikey.clock_offset();
        assert!(clock >= 0x80, "Mikey's field must sit past this header");
        // The clock bytes land inside the *data*, where they are commands.
        while bytes.len() < clock + 4 {
            bytes.push(0);
        }
        bytes[clock..clock + 4].copy_from_slice(&16_000_000u32.to_le_bytes());
        let bytes = file(bytes);
        assert_eq!(VgmHeader::parse(&bytes).unwrap().chip_list(), "");
    }

    #[test]
    fn loop_fields_resolve_to_absolute_offsets() {
        let mut bytes = header(0x151, 0x80);
        put_u32(&mut bytes, ChipKind::Ym3812.clock_offset(), 3_579_545);
        put_u32(&mut bytes, offset::LOOP_OFFSET, (0x90 - 0x1C) as u32);
        put_u32(&mut bytes, offset::LOOP_NUM_SAMPLES, 44_100);
        put_u32(&mut bytes, offset::TOTAL_SAMPLES, 88_200);
        let mut bytes = file(bytes);
        bytes.resize(0x100, 0);

        let parsed = VgmHeader::parse(&bytes).unwrap();
        assert_eq!(parsed.loop_offset(), Some(0x90));
        assert_eq!(parsed.loop_samples(), Some(44_100));
        assert_eq!(parsed.total_samples(), 88_200);
    }

    #[test]
    fn a_zero_loop_offset_is_no_loop_whatever_the_length_says() {
        let mut bytes = header(0x151, 0x80);
        put_u32(&mut bytes, ChipKind::Ym3812.clock_offset(), 3_579_545);
        put_u32(&mut bytes, offset::LOOP_NUM_SAMPLES, 44_100);
        let bytes = file(bytes);
        let parsed = VgmHeader::parse(&bytes).unwrap();
        assert_eq!(parsed.loop_offset(), None);
        assert_eq!(parsed.loop_samples(), None);
    }

    #[test]
    fn settings_bytes_are_read() {
        let mut bytes = header(0x171, 0x100);
        put_u32(&mut bytes, ChipKind::Sn76489.clock_offset(), 3_579_545);
        bytes[offset::SN76489_FEEDBACK..offset::SN76489_FEEDBACK + 2]
            .copy_from_slice(&0x0009u16.to_le_bytes());
        bytes[offset::SN76489_SHIFT_WIDTH] = 16;
        bytes[offset::AY8910_TYPE] = 0x03;
        bytes[offset::C140_TYPE] = 0x02;
        bytes[offset::ES5503_CHANNELS] = 8;
        bytes[offset::C352_CLOCK_DIVIDER] = 72; // the usual 288, divided by 4
        let bytes = file(bytes);

        let settings = *VgmHeader::parse(&bytes).unwrap().settings();
        assert_eq!(settings.sn76489_feedback, 0x0009);
        assert_eq!(settings.sn76489_shift_width, 16);
        assert_eq!(settings.ay8910_type, 0x03);
        assert_eq!(settings.c140_type, 0x02);
        assert_eq!(settings.es5503_channels, 8);
        assert_eq!(settings.c352_clock_divider, 72);
    }

    /// A settings byte outside a short header reads as zero rather than as a
    /// command byte.
    #[test]
    fn settings_outside_the_header_read_as_zero() {
        let bytes = file(header(0x151, 0x40));
        let settings = *VgmHeader::parse(&bytes).unwrap().settings();
        assert_eq!(settings, ChipSettings::default());
    }

    // -- the v1.70 extra header ---------------------------------------------

    /// Builds a v1.71 file whose extra header sits right after the 0x100
    /// header, listing one second-instance clock and one chip volume.
    fn file_with_extra_header() -> Vec<u8> {
        let mut bytes = header(0x171, 0x100);
        put_u32(&mut bytes, ChipKind::Ym2612.clock_offset(), 7_670_454);

        // The extra header itself: {size, clock offset, volume offset}.
        let extra_at = 0xE8;
        put_u32(&mut bytes, offset::EXTRA_HEADER, (extra_at - 0xBC) as u32);
        put_u32(&mut bytes, extra_at, 12);
        // The clock list follows the three fields; the volume list follows it.
        put_u32(&mut bytes, extra_at + 4, 8);
        put_u32(&mut bytes, extra_at + 8, 11);
        let clocks_at = extra_at + 4 + 8;
        bytes[clocks_at] = 1; // one entry
        bytes[clocks_at + 1] = 0x02; // chip id
        put_u32(&mut bytes, clocks_at + 2, 8_000_000);
        let volumes_at = extra_at + 8 + 11;
        bytes[volumes_at] = 1;
        bytes[volumes_at + 1] = 0x02 | 0x80; // paired
        bytes[volumes_at + 2] = 0x01; // second instance
        bytes[volumes_at + 3..volumes_at + 5].copy_from_slice(&(0x8000u16 | 0x180).to_le_bytes());
        file(bytes)
    }

    #[test]
    fn the_extra_header_is_parsed() {
        let parsed = VgmHeader::parse(&file_with_extra_header()).unwrap();
        let extra = parsed.extra().expect("the file declares one");
        assert_eq!(
            extra.clocks,
            [ExtraClock {
                chip_id: 0x02,
                clock: 8_000_000
            }]
        );
        assert_eq!(
            extra.volumes,
            [ExtraVolume {
                chip_id: 0x02,
                paired: true,
                second_instance: true,
                relative: true,
                volume: 0x180,
            }]
        );
    }

    #[test]
    fn no_extra_header_offset_means_no_extra_header() {
        let bytes = file(header(0x171, 0x100));
        assert!(VgmHeader::parse(&bytes).unwrap().extra().is_none());
    }

    /// The extra header is a playback nicety; a broken one must not cost the
    /// file its tags.
    #[test]
    fn a_malformed_extra_header_is_dropped_rather_than_fatal() {
        let mut bytes = file(header(0x171, 0x100));
        put_u32(&mut bytes, offset::EXTRA_HEADER, 0x7FFF_FFFF);
        let parsed = VgmHeader::parse(&bytes).unwrap();
        assert!(parsed.extra().is_none());
        assert_eq!(parsed.version(), 0x171);
    }

    #[test]
    fn a_four_byte_extra_header_has_neither_list() {
        let mut bytes = header(0x171, 0x100);
        put_u32(&mut bytes, offset::EXTRA_HEADER, (0xE8 - 0xBC) as u32);
        put_u32(&mut bytes, 0xE8, 4);
        let bytes = file(bytes);
        let extra = VgmHeader::parse(&bytes).unwrap().extra().cloned().unwrap();
        assert_eq!(extra, ExtraHeader::default());
    }

    /// A v1.70 file whose extra header sits below the data offset: its bytes
    /// must never be read as chip clocks. The reference cuts the main header at
    /// the extra-header offset (`_hdrLenFile = min(dataOfs, extraHdrOfs)`); this
    /// fixture would otherwise decode phantom chips at 0xC0, 0xC4, 0xC8, ...
    #[test]
    fn an_extra_header_below_the_data_start_is_not_read_as_chips() {
        let mut bytes = header(0x171, 0x140); // data starts at 0x140
        put_u32(&mut bytes, ChipKind::Ym2612.clock_offset(), 7_670_454);

        // Extra header at 0xC0 -- below the data, so it must bound the reads.
        let extra_at = 0xC0usize;
        put_u32(&mut bytes, offset::EXTRA_HEADER, (extra_at - 0xBC) as u32);
        put_u32(&mut bytes, extra_at, 12); // size: both lists present
        put_u32(&mut bytes, extra_at + 4, 8); // clock list at 0xCC
        put_u32(&mut bytes, extra_at + 8, 11); // volume list at 0xD3
        let clocks_at = extra_at + 4 + 8;
        bytes[clocks_at] = 1;
        bytes[clocks_at + 1] = 0x02; // the Ym2612's second-instance clock
        put_u32(&mut bytes, clocks_at + 2, 8_000_000);
        let volumes_at = extra_at + 8 + 11;
        bytes[volumes_at] = 1;
        bytes[volumes_at + 1] = 0x02 | 0x80; // paired
        bytes[volumes_at + 2] = 0x01; // second instance
        bytes[volumes_at + 3..volumes_at + 5].copy_from_slice(&(0x8000u16 | 0x180).to_le_bytes());
        let bytes = file(bytes);

        let parsed = VgmHeader::parse(&bytes).unwrap();
        // Only the real chip is read; the extra-header bytes at 0xC0+ are not
        // decoded as WonderSwan/VSU/SAA1099/ES5503/... phantom clocks.
        let kinds: Vec<ChipKind> = parsed.chips().iter().map(|c| c.kind).collect();
        assert_eq!(kinds, [ChipKind::Ym2612]);
        assert!(parsed.tail_chip_ids().is_empty());
        // The cut does not break extra-header parsing: it is read from the full
        // file data, as the reference reads it.
        let extra = parsed.extra().expect("declared");
        assert_eq!(
            extra.clocks,
            [ExtraClock {
                chip_id: 0x02,
                clock: 8_000_000
            }]
        );
        assert_eq!(extra.volumes.len(), 1);
        // The round-trip bytes keep the whole `..data_start` slice.
        assert_eq!(parsed.raw().len(), 0x140);
        assert_eq!(parsed.data_start(), 0x140);
    }

    /// The extra header in [`file_with_extra_header`] sits at the tail-clock
    /// offsets (0xE8+); without the bound its size/list bytes would forge six
    /// tail chips. The cut zeroes those reads while leaving extra parsing
    /// intact (proven by the still-passing `the_extra_header_is_parsed`).
    #[test]
    fn an_extra_header_at_the_tail_offsets_forges_no_tail_chips() {
        let parsed = VgmHeader::parse(&file_with_extra_header()).unwrap();
        assert!(parsed.tail_chip_ids().is_empty());
    }

    /// The tail ids run from the roster boundary up, and none may collide with
    /// a real chip -- the invariant the tail loop and the balance TAIL table
    /// both rest on. This fails the day the roster grows into the tail range.
    #[test]
    fn no_tail_id_is_ever_a_real_chip() {
        for id in 0x2Au8..0x30 {
            assert!(ChipKind::from_id(id).is_none(), "id {id:#X} is a real chip");
        }
        assert_eq!(CHIP_COUNT, 0x2A);
        assert_eq!(ChipKind::Mikey.clock_offset() + 4, 0xE8);
    }

    /// `GetModifiedLoopCount`: the shared home for the loop-count scaling both
    /// the player and `pack`'s durations use.
    #[test]
    fn modified_loop_count_matches_vgm_stat() {
        let cases = [
            (0u8, 0u8, 2u32),
            (0, 0x10, 2),
            (0, 0x20, 4),
            // base 1 halves a user's Times(2) to a single play -- the #10 case.
            (1, 0, 1),
            (255, 0, 3), // base -1 as i8
            (10, 0, 1),  // clamped to >= 1
        ];
        for (base, modifier, expected) in cases {
            let mut parsed = VgmHeader::parse(&file(header(0x171, 0x100))).unwrap();
            assert!(parsed.set_loop_counts(base, modifier));
            assert_eq!(
                parsed.modified_loop_count(2),
                expected,
                "base {base:#X} modifier {modifier:#X}"
            );
        }
    }

    // -- rejections ---------------------------------------------------------

    #[test]
    fn rejects_a_bad_magic() {
        let mut bytes = file(header(0x151, 0x80));
        bytes[0] = b'X';
        assert!(VgmHeader::parse(&bytes).is_err());
    }

    #[test]
    fn rejects_a_version_below_1_00() {
        let bytes = file(header(0x99, 0x80));
        let error = VgmHeader::parse(&bytes).unwrap_err().to_string();
        assert!(error.contains("v1.00 is the minimum"), "{error}");
    }

    #[test]
    fn rejects_a_data_offset_past_the_end_of_the_file() {
        let mut bytes = file(header(0x151, 0x80));
        put_u32(&mut bytes, offset::DATA_OFFSET, 0x1000);
        let error = VgmHeader::parse(&bytes).unwrap_err().to_string();
        assert!(error.contains("past the end"), "{error}");
    }

    #[test]
    fn version_formatting_matches_the_spec() {
        assert_eq!(format_version(0x100), "1.00");
        assert_eq!(format_version(0x110), "1.10");
        assert_eq!(format_version(0x151), "1.51");
        assert_eq!(format_version(0x172), "1.72");
    }
}
