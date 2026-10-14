//! An OPL patch: the register bytes that make a timbre, and what makes two of
//! them the same instrument.
//!
//! A patch is held as the chip holds it -- raw register bytes, one
//! [`Operator`] per slot plus the feedback/connection bits -- because that is
//! also how every bank format stores one, so an export is a copy rather than an
//! encoding. The typed view is [`PatchField`]: each named bit-field of those
//! bytes, readable and writable on its own. Fields, not bytes, are what get
//! compared and edited; a driver that rewrites register `0x40` whole has still
//! only changed the level if the key-scale bits came out the same.

use super::slots::{CHANNEL_SLOTS, DrumKind, OPERATOR_REGISTERS};

/// One named bit-field of an operator's five register bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum OpField {
    /// `0x20` bit 7: amplitude modulation on.
    Tremolo,
    /// `0x20` bit 6: pitch modulation on.
    Vibrato,
    /// `0x20` bit 5: the envelope holds at the sustain level while keyed.
    Sustain,
    /// `0x20` bit 4: envelope rates scale with pitch.
    Ksr,
    /// `0x20` bits 0-3: frequency multiplier.
    Multiplier,
    /// `0x40` bits 6-7: level attenuation with pitch.
    KeyScaleLevel,
    /// `0x40` bits 0-5: total level, an attenuation -- `0` is loudest.
    Level,
    /// `0x60` bits 4-7.
    Attack,
    /// `0x60` bits 0-3.
    Decay,
    /// `0x80` bits 4-7.
    SustainLevel,
    /// `0x80` bits 0-3.
    Release,
    /// `0xE0` bits 0-2 (0-1 on a YM3812).
    Waveform,
}

impl OpField {
    /// Every operator field, in register order, most significant bits first.
    pub const ALL: [Self; 12] = [
        Self::Tremolo,
        Self::Vibrato,
        Self::Sustain,
        Self::Ksr,
        Self::Multiplier,
        Self::KeyScaleLevel,
        Self::Level,
        Self::Attack,
        Self::Decay,
        Self::SustainLevel,
        Self::Release,
        Self::Waveform,
    ];

    /// Which of the five operator register groups holds this field, as an index
    /// into [`OPERATOR_REGISTERS`](super::slots::OPERATOR_REGISTERS).
    #[must_use]
    pub const fn group(self) -> usize {
        match self {
            Self::Tremolo | Self::Vibrato | Self::Sustain | Self::Ksr | Self::Multiplier => 0,
            Self::KeyScaleLevel | Self::Level => 1,
            Self::Attack | Self::Decay => 2,
            Self::SustainLevel | Self::Release => 3,
            Self::Waveform => 4,
        }
    }

    /// The field's bits within its register byte.
    #[must_use]
    pub const fn mask(self) -> u8 {
        match self {
            Self::Tremolo => 0x80,
            Self::Vibrato => 0x40,
            Self::Sustain => 0x20,
            Self::Ksr => 0x10,
            Self::Multiplier => 0x0F,
            Self::KeyScaleLevel => 0xC0,
            Self::Level => 0x3F,
            Self::Attack | Self::SustainLevel => 0xF0,
            Self::Decay | Self::Release => 0x0F,
            Self::Waveform => 0x07,
        }
    }

    /// The largest value the field holds.
    #[must_use]
    pub const fn max(self) -> u8 {
        self.mask() >> self.mask().trailing_zeros()
    }

    /// Whether the field is a quantity (a rate, a level, a multiplier) rather
    /// than a choice (a flag, a waveform).
    ///
    /// The distinction is what an edit means for a value the song writes
    /// mid-note: a quantity moves by the same amount the patch moved, so a
    /// software envelope keeps its shape; a choice is only replaced where it
    /// was the patch's own.
    #[must_use]
    pub const fn is_numeric(self) -> bool {
        !matches!(
            self,
            Self::Tremolo | Self::Vibrato | Self::Sustain | Self::Ksr | Self::Waveform
        )
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Tremolo => "Tremolo",
            Self::Vibrato => "Vibrato",
            Self::Sustain => "Sustain",
            Self::Ksr => "KSR",
            Self::Multiplier => "Multiplier",
            Self::KeyScaleLevel => "Key scale level",
            Self::Level => "Level",
            Self::Attack => "Attack",
            Self::Decay => "Decay",
            Self::SustainLevel => "Sustain level",
            Self::Release => "Release",
            Self::Waveform => "Waveform",
        }
    }

    /// What the register documentation calls the field -- the same wording the
    /// instruction table's Description column uses for a write that changes it.
    #[must_use]
    pub fn description(self) -> &'static str {
        let register = u16::from(OPERATOR_REGISTERS[self.group()]);
        crate::regdata::register_kind(register)
            .and_then(|kind| {
                kind.bitmasks()
                    .iter()
                    .find(|bitmask| bitmask.mask == self.mask())
            })
            .map_or(self.name(), |bitmask| bitmask.description)
    }

    const fn index(self) -> u8 {
        self as u8
    }
}

/// What each waveform select value plays. A YM3812 has the first four.
pub const WAVEFORM_NAMES: [&str; 8] = [
    "Sine",
    "Half sine",
    "Absolute sine",
    "Quarter sine (pulse)",
    "Sine, alternate periods",
    "Absolute sine, alternate periods",
    "Square",
    "Derived square",
];

/// One operator's five register bytes, in register order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Operator {
    /// `0x20`: tremolo, vibrato, sustain, KSR, multiplier.
    pub avekm: u8,
    /// `0x40`: key scale level, total level.
    pub ksl_tl: u8,
    /// `0x60`: attack rate, decay rate.
    pub ar_dr: u8,
    /// `0x80`: sustain level, release rate.
    pub sl_rr: u8,
    /// `0xE0`: waveform select.
    pub ws: u8,
}

impl Operator {
    /// The five bytes in register order (`0x20`, `0x40`, `0x60`, `0x80`, `0xE0`).
    #[must_use]
    pub const fn bytes(self) -> [u8; 5] {
        [self.avekm, self.ksl_tl, self.ar_dr, self.sl_rr, self.ws]
    }

    #[must_use]
    pub const fn from_bytes(bytes: [u8; 5]) -> Self {
        Self {
            avekm: bytes[0],
            ksl_tl: bytes[1],
            ar_dr: bytes[2],
            sl_rr: bytes[3],
            ws: bytes[4],
        }
    }

    /// The byte of register group `group` (see [`OpField::group`]).
    #[must_use]
    pub const fn byte(self, group: usize) -> u8 {
        self.bytes()[group]
    }

    /// Replaces the byte of register group `group`.
    pub fn set_byte(&mut self, group: usize, value: u8) {
        let mut bytes = self.bytes();
        bytes[group] = value;
        *self = Self::from_bytes(bytes);
    }

    /// The value of one field, shifted down to start at bit 0.
    #[must_use]
    pub const fn get(self, field: OpField) -> u8 {
        (self.byte(field.group()) & field.mask()) >> field.mask().trailing_zeros()
    }

    /// Sets one field, leaving the rest of its byte alone. A value past the
    /// field's range is clamped to it.
    pub fn set(&mut self, field: OpField, value: u8) {
        let mask = field.mask();
        let value = value.min(field.max()) << mask.trailing_zeros();
        let byte = self.byte(field.group());
        self.set_byte(field.group(), (byte & !mask) | value);
    }

    /// Total level: `0` loudest, `63` quietest.
    #[must_use]
    pub const fn level(self) -> u8 {
        self.get(OpField::Level)
    }
}

/// What kind of voice a patch plays on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PatchKind {
    /// An ordinary channel: a modulator and a carrier.
    TwoOp,
    /// A YMF262 four-operator pair: two channels played as one voice.
    FourOp,
    /// One of rhythm mode's drums.
    Drum(DrumKind),
}

impl PatchKind {
    /// How many operators the voice has: one for every drum but the bass drum.
    #[must_use]
    pub const fn operator_count(self) -> usize {
        match self {
            Self::TwoOp | Self::Drum(DrumKind::BassDrum) => 2,
            Self::FourOp => 4,
            Self::Drum(_) => 1,
        }
    }

    /// The operator-slot offsets a voice of this kind occupies when it plays on
    /// `channel` (the *first* channel of a four-operator pair), in the order a
    /// patch holds its operators, and how many of them are meaningful.
    #[must_use]
    pub const fn slots(self, channel: u8) -> ([u8; 4], usize) {
        match self {
            Self::TwoOp => {
                let [m, c] = CHANNEL_SLOTS[channel as usize];
                ([m, c, 0, 0], 2)
            }
            Self::FourOp => {
                let [m1, c1] = CHANNEL_SLOTS[channel as usize];
                let [m2, c2] = CHANNEL_SLOTS[channel as usize + 3];
                ([m1, c1, m2, c2], 4)
            }
            Self::Drum(DrumKind::BassDrum) => ([0x10, 0x13, 0, 0], 2),
            Self::Drum(DrumKind::HiHat) => ([0x11, 0, 0, 0], 1),
            Self::Drum(DrumKind::Snare) => ([0x14, 0, 0, 0], 1),
            Self::Drum(DrumKind::Tom) => ([0x12, 0, 0, 0], 1),
            Self::Drum(DrumKind::Cymbal) => ([0x15, 0, 0, 0], 1),
        }
    }

    /// The channels whose `0xC0` register the voice reads, for
    /// [`OplPatch::fb_conn`]'s two bytes. The single-operator drums read none:
    /// the chip zeroes their channels' modulation in rhythm mode.
    #[must_use]
    pub const fn feedback_channels(self, channel: u8) -> [Option<u8>; 2] {
        match self {
            Self::TwoOp | Self::Drum(DrumKind::BassDrum) => [Some(channel), None],
            Self::FourOp => [Some(channel), Some(channel + 3)],
            Self::Drum(_) => [None, None],
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::TwoOp => "2-op",
            Self::FourOp => "4-op",
            Self::Drum(drum) => drum.name(),
        }
    }

    const fn tag(self) -> u8 {
        match self {
            Self::TwoOp => 0,
            Self::FourOp => 1,
            Self::Drum(drum) => 2 + drum.index(),
        }
    }
}

/// One named field of a whole patch: an operator's, or the voice's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PatchField {
    /// A field of operator `op` (`0..4`, in [`OplPatch::ops`] order).
    Op { op: u8, field: OpField },
    /// `0xC0` bits 1-3 of the voice's first channel: operator 1's self-feedback.
    Feedback,
    /// `0xC0` bit 0: how the operators are wired. `Connection(0)` is the first
    /// channel's; `Connection(1)` the second channel's of a four-operator pair.
    Connection(u8),
}

impl PatchField {
    /// Whether the field is a quantity rather than a choice. See
    /// [`OpField::is_numeric`].
    #[must_use]
    pub const fn is_numeric(self) -> bool {
        match self {
            Self::Op { field, .. } => field.is_numeric(),
            Self::Feedback => true,
            Self::Connection(_) => false,
        }
    }

    /// The largest value the field holds.
    #[must_use]
    pub const fn max(self) -> u8 {
        match self {
            Self::Op { field, .. } => field.max(),
            Self::Feedback => 7,
            Self::Connection(_) => 1,
        }
    }

    /// How the field is named where its operator is not already a column: in a
    /// sentence, a list, a macro step.
    #[must_use]
    pub fn label(self, kind: PatchKind) -> String {
        match self {
            Self::Op { op, field } => format!("{} (operator {})", field.name(), op + 1),
            Self::Feedback => "Feedback".to_owned(),
            // A four-operator voice has two connection bits; together they pick
            // one of its four algorithms.
            Self::Connection(which) if matches!(kind, PatchKind::FourOp) => {
                format!("Connection {}", which + 1)
            }
            Self::Connection(_) => "Connection".to_owned(),
        }
    }

    /// A stable `0..51` position, for [`FieldSet`].
    const fn bit(self) -> u32 {
        match self {
            Self::Op { op, field } => op as u32 * 12 + field.index() as u32,
            Self::Feedback => 48,
            Self::Connection(which) => 49 + which as u32,
        }
    }

    const fn from_bit(bit: u32) -> Self {
        match bit {
            0..=47 => Self::Op {
                op: (bit / 12) as u8,
                field: OpField::ALL[(bit % 12) as usize],
            },
            48 => Self::Feedback,
            _ => Self::Connection((bit - 49) as u8),
        }
    }
}

/// A set of [`PatchField`]s, small enough to copy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct FieldSet(u64);

impl FieldSet {
    #[must_use]
    pub const fn new() -> Self {
        Self(0)
    }

    pub fn insert(&mut self, field: PatchField) {
        self.0 |= 1 << field.bit();
    }

    #[must_use]
    pub const fn contains(self, field: PatchField) -> bool {
        self.0 & (1 << field.bit()) != 0
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub const fn len(self) -> usize {
        self.0.count_ones() as usize
    }

    /// Adds every field of `other`.
    pub fn extend(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// The fields in the set, operators first.
    pub fn iter(self) -> impl Iterator<Item = PatchField> {
        (0..51)
            .filter(move |bit| self.0 & (1 << bit) != 0)
            .map(PatchField::from_bit)
    }
}

/// What two snapshots must share to be the same instrument. See
/// [`OplPatch::identity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PatchIdentity([u8; 23]);

/// The mask of a `0xC0` byte's feedback bits.
const FEEDBACK_MASK: u8 = 0x0E;
/// The mask of a `0xC0` byte's connection bit.
const CONNECTION_MASK: u8 = 0x01;

/// One instrument, as register bytes.
///
/// Operators are in signal-chain order. For a two-operator voice (and the bass
/// drum) `ops[0]` is the modulator and `ops[1]` the carrier. For a
/// four-operator voice they are the chip's operators 1-4: the first channel's
/// modulator and carrier, then the second channel's. A single-operator drum has
/// only `ops[0]`. Operators past [`PatchKind::operator_count`] are zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OplPatch {
    pub ops: [Operator; 4],
    /// The feedback/connection bits of the voice's `0xC0` registers: bits 0-3
    /// of the first channel's, and bit 0 alone of a four-operator pair's second
    /// (operator 3 never reads its own feedback). The stereo bits are not part
    /// of a patch.
    pub fb_conn: [u8; 2],
    pub kind: PatchKind,
}

impl OplPatch {
    /// A silent patch of `kind`: every register zero.
    #[must_use]
    pub const fn blank(kind: PatchKind) -> Self {
        Self {
            ops: [Operator::from_bytes([0; 5]); 4],
            fb_conn: [0; 2],
            kind,
        }
    }

    /// Operator 1's self-feedback, `0..=7`.
    #[must_use]
    pub const fn feedback(&self) -> u8 {
        (self.fb_conn[0] & FEEDBACK_MASK) >> 1
    }

    /// The connection bit of the voice's first (`0`) or second (`1`) channel.
    #[must_use]
    pub const fn connection(&self, which: usize) -> u8 {
        self.fb_conn[which] & CONNECTION_MASK
    }

    /// The value of one field.
    #[must_use]
    pub const fn get(&self, field: PatchField) -> u8 {
        match field {
            PatchField::Op { op, field } => self.ops[op as usize].get(field),
            PatchField::Feedback => self.feedback(),
            PatchField::Connection(which) => self.connection(which as usize),
        }
    }

    /// Sets one field, clamped to its range.
    pub fn set(&mut self, field: PatchField, value: u8) {
        let value = value.min(field.max());
        match field {
            PatchField::Op { op, field } => self.ops[op as usize].set(field, value),
            PatchField::Feedback => {
                self.fb_conn[0] = (self.fb_conn[0] & !FEEDBACK_MASK) | (value << 1);
            }
            PatchField::Connection(which) => {
                let byte = &mut self.fb_conn[which as usize];
                *byte = (*byte & !CONNECTION_MASK) | value;
            }
        }
    }

    /// Every field a voice of this kind has, operators first.
    #[must_use]
    pub fn fields(&self) -> Vec<PatchField> {
        let mut fields = Vec::new();
        for op in 0..self.kind.operator_count() as u8 {
            fields.extend(OpField::ALL.map(|field| PatchField::Op { op, field }));
        }
        match self.kind {
            PatchKind::TwoOp | PatchKind::Drum(DrumKind::BassDrum) => {
                fields.extend([PatchField::Feedback, PatchField::Connection(0)]);
            }
            PatchKind::FourOp => fields.extend([
                PatchField::Feedback,
                PatchField::Connection(0),
                PatchField::Connection(1),
            ]),
            PatchKind::Drum(_) => {}
        }
        fields
    }

    /// Which operators are heard directly rather than modulating another.
    ///
    /// The four-operator table is the chip's own, read off Nuked-OPL3's
    /// `OPL3_ChannelSetupAlg` with the two connection bits as `(C1, C2)`:
    /// `(0,0)` a four-deep chain, `(1,0)` operator 1 beside a three-deep chain,
    /// `(0,1)` two two-deep chains, `(1,1)` operators 1 and 4 beside a
    /// two-deep chain in the middle.
    #[must_use]
    pub const fn carriers(&self) -> [bool; 4] {
        match self.kind {
            PatchKind::TwoOp => [self.connection(0) == 1, true, false, false],
            // Rhythm mode routes only the bass drum's carrier to the output;
            // with the connection bit set its modulator is simply not heard.
            PatchKind::Drum(DrumKind::BassDrum) => [false, true, false, false],
            // Every other drum is its one operator, straight out.
            PatchKind::Drum(_) => [true, false, false, false],
            PatchKind::FourOp => match (self.connection(0), self.connection(1)) {
                (0, 0) => [false, false, false, true],
                (1, 0) => [true, false, false, true],
                (0, _) => [false, true, false, true],
                (_, _) => [true, false, true, true],
            },
        }
    }

    /// How loud this snapshot is: the smallest total level among its carriers,
    /// so `0` is full volume. This is the note's velocity, and the part of the
    /// register state that is *not* the instrument.
    #[must_use]
    pub fn level(&self) -> u8 {
        let carriers = self.carriers();
        (0..self.kind.operator_count())
            .filter(|&op| carriers[op])
            .map(|op| self.ops[op].level())
            .min()
            .unwrap_or(0)
    }

    /// This patch with everything a voice of its kind does not read set to zero:
    /// the operators it does not have, the `0xC0` bits it ignores, and the
    /// unused high bits of the waveform bytes.
    #[must_use]
    pub fn canonical(mut self) -> Self {
        let count = self.kind.operator_count();
        for (index, op) in self.ops.iter_mut().enumerate() {
            if index < count {
                op.ws &= OpField::Waveform.mask();
            } else {
                *op = Operator::default();
            }
        }
        let [first, second] = self.kind.feedback_channels(0);
        self.fb_conn[0] &= if first.is_some() {
            FEEDBACK_MASK | CONNECTION_MASK
        } else {
            0
        };
        self.fb_conn[1] &= if second.is_some() { CONNECTION_MASK } else { 0 };
        self
    }

    /// What this snapshot must share with another to be the same instrument.
    ///
    /// Everything the voice reads, except its loudness: each carrier's total
    /// level is replaced by its distance above the loudest carrier's. One
    /// carrier therefore contributes nothing; several keep their balance
    /// against each other, which is timbre, and lose the common shift, which is
    /// velocity. A modulator's level is timbre and stays -- unless
    /// `merge_modulator_level` asks for it to go too, for the drivers that scale
    /// the modulator with velocity as well.
    #[must_use]
    pub fn identity(&self, merge_modulator_level: bool) -> PatchIdentity {
        let patch = self.canonical();
        let carriers = patch.carriers();
        let loudest = patch.level();
        let mut bytes = [0u8; 23];
        bytes[0] = patch.kind.tag();
        for (index, op) in patch.ops.iter().enumerate() {
            let mut op = *op;
            if carriers[index] {
                op.set(OpField::Level, op.level() - loudest);
            } else if merge_modulator_level {
                op.set(OpField::Level, 0);
            }
            bytes[1 + index * 5..6 + index * 5].copy_from_slice(&op.bytes());
        }
        bytes[21] = patch.fb_conn[0];
        bytes[22] = patch.fb_conn[1];
        PatchIdentity(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(bytes: [u8; 5]) -> Operator {
        Operator::from_bytes(bytes)
    }

    fn two_op(modulator: [u8; 5], carrier: [u8; 5], fb_conn: u8) -> OplPatch {
        OplPatch {
            ops: [
                op(modulator),
                op(carrier),
                Operator::default(),
                Operator::default(),
            ],
            fb_conn: [fb_conn, 0],
            kind: PatchKind::TwoOp,
        }
    }

    #[test]
    fn fields_read_and_write_their_own_bits_only() {
        let mut operator = op([0xFF; 5]);
        for field in OpField::ALL {
            assert_eq!(operator.get(field), field.max(), "{field:?}");
        }
        operator.set(OpField::Level, 0);
        assert_eq!(operator.ksl_tl, 0xC0, "the key scale bits are untouched");
        operator.set(OpField::Attack, 3);
        assert_eq!(operator.ar_dr, 0x3F);
        // Out-of-range values clamp rather than spill into the neighbour.
        operator.set(OpField::Decay, 200);
        assert_eq!(operator.ar_dr, 0x3F);
    }

    #[test]
    fn every_field_of_a_register_group_tiles_its_byte() {
        for group in 0..5 {
            let covered = OpField::ALL
                .iter()
                .filter(|f| f.group() == group)
                .fold(0u8, |acc, f| {
                    assert_eq!(acc & f.mask(), 0, "{f:?} overlaps");
                    acc | f.mask()
                });
            let expected = if group == 4 { 0x07 } else { 0xFF };
            assert_eq!(covered, expected, "group {group}");
        }
    }

    /// Every field's mask is one the register documentation names, so the
    /// description is the documentation's and not the fallback.
    #[test]
    fn every_field_is_described_by_the_register_documentation() {
        for field in OpField::ALL {
            let register = u16::from(OPERATOR_REGISTERS[field.group()]);
            let kind = crate::regdata::register_kind(register).unwrap();
            assert!(
                kind.bitmasks().iter().any(|b| b.mask == field.mask()),
                "{field:?} has no documented bitmask"
            );
            assert!(!field.description().is_empty());
        }
        assert_eq!(OpField::Sustain.description(), "Sustain");
        assert_eq!(OpField::Ksr.description(), "KSR (envelope scaling)");
    }

    #[test]
    fn the_carrier_level_is_velocity_not_identity() {
        let loud = two_op(
            [0x21, 0x1A, 0xF2, 0x53, 0x01],
            [0x01, 0x00, 0xF3, 0x74, 0],
            0x08,
        );
        let quiet = two_op(
            [0x21, 0x1A, 0xF2, 0x53, 0x01],
            [0x01, 0x2F, 0xF3, 0x74, 0],
            0x08,
        );
        assert_eq!(loud.identity(false), quiet.identity(false));
        assert_eq!(loud.level(), 0);
        assert_eq!(quiet.level(), 0x2F);
    }

    #[test]
    fn the_carriers_key_scale_bits_are_identity() {
        let a = two_op(
            [0x21, 0x1A, 0xF2, 0x53, 0],
            [0x01, 0x00, 0xF3, 0x74, 0],
            0x08,
        );
        let b = two_op(
            [0x21, 0x1A, 0xF2, 0x53, 0],
            [0x01, 0x40, 0xF3, 0x74, 0],
            0x08,
        );
        assert_ne!(a.identity(false), b.identity(false));
    }

    #[test]
    fn the_modulator_level_is_identity_unless_merged() {
        let a = two_op(
            [0x21, 0x1A, 0xF2, 0x53, 0],
            [0x01, 0x00, 0xF3, 0x74, 0],
            0x08,
        );
        let b = two_op(
            [0x21, 0x10, 0xF2, 0x53, 0],
            [0x01, 0x00, 0xF3, 0x74, 0],
            0x08,
        );
        assert_ne!(a.identity(false), b.identity(false));
        assert_eq!(a.identity(true), b.identity(true));
    }

    #[test]
    fn additive_carriers_keep_their_balance_and_lose_the_common_shift() {
        // Connection bit set: both operators are carriers.
        let a = two_op(
            [0x01, 0x05, 0xF2, 0x53, 0],
            [0x01, 0x00, 0xF3, 0x74, 0],
            0x01,
        );
        let shifted = two_op(
            [0x01, 0x15, 0xF2, 0x53, 0],
            [0x01, 0x10, 0xF3, 0x74, 0],
            0x01,
        );
        let rebalanced = two_op(
            [0x01, 0x00, 0xF2, 0x53, 0],
            [0x01, 0x00, 0xF3, 0x74, 0],
            0x01,
        );
        assert_eq!(a.identity(false), shifted.identity(false));
        assert_ne!(a.identity(false), rebalanced.identity(false));
        assert_eq!(shifted.level(), 0x10);
    }

    #[test]
    fn the_stereo_bits_are_not_identity() {
        let centre = two_op(
            [0x21, 0x1A, 0xF2, 0x53, 0],
            [0x01, 0x00, 0xF3, 0x74, 0],
            0x38,
        );
        let left = two_op(
            [0x21, 0x1A, 0xF2, 0x53, 0],
            [0x01, 0x00, 0xF3, 0x74, 0],
            0x18,
        );
        assert_eq!(centre.identity(false), left.identity(false));
        assert_eq!(centre.canonical().fb_conn, [0x08, 0]);
    }

    #[test]
    fn four_op_carriers_follow_the_two_connection_bits() {
        let carriers = |c1, c2| {
            let mut patch = OplPatch::blank(PatchKind::FourOp);
            patch.set(PatchField::Connection(0), c1);
            patch.set(PatchField::Connection(1), c2);
            patch.carriers()
        };
        assert_eq!(carriers(0, 0), [false, false, false, true]);
        assert_eq!(carriers(1, 0), [true, false, false, true]);
        assert_eq!(carriers(0, 1), [false, true, false, true]);
        assert_eq!(carriers(1, 1), [true, false, true, true]);
    }

    #[test]
    fn four_op_identity_blanks_exactly_the_carriers() {
        // Algorithm (1,1): operators 1, 3 and 4 are carriers; operator 2 is not.
        let mut patch = OplPatch::blank(PatchKind::FourOp);
        patch.set(PatchField::Connection(0), 1);
        patch.set(PatchField::Connection(1), 1);
        let mut louder_carriers = patch;
        for op in [0, 2, 3] {
            patch.ops[op].set(OpField::Level, 20);
            louder_carriers.ops[op].set(OpField::Level, 5);
        }
        assert_eq!(patch.identity(false), louder_carriers.identity(false));

        let mut other_modulator = patch;
        other_modulator.ops[1].set(OpField::Level, 9);
        assert_ne!(patch.identity(false), other_modulator.identity(false));
    }

    #[test]
    fn the_second_channels_feedback_bits_are_dead_in_a_four_op_voice() {
        let mut a = OplPatch::blank(PatchKind::FourOp);
        let mut b = a;
        a.fb_conn = [0x06, 0x01];
        b.fb_conn = [0x06, 0x0F];
        assert_eq!(a.identity(false), b.identity(false));
    }

    #[test]
    fn a_single_operator_drum_ignores_everything_but_its_operator() {
        let mut snare = OplPatch::blank(PatchKind::Drum(DrumKind::Snare));
        snare.ops[0] = op([0x01, 0x00, 0xF7, 0xB5, 0x00]);
        let mut noisy = snare;
        noisy.fb_conn = [0x0E, 0x01];
        noisy.ops[1] = op([0xFF; 5]);
        assert_eq!(snare.identity(false), noisy.identity(false));
        // The same bytes as a hi-hat are a different instrument.
        let mut hat = snare;
        hat.kind = PatchKind::Drum(DrumKind::HiHat);
        assert_ne!(snare.identity(false), hat.identity(false));
    }

    #[test]
    fn a_field_set_holds_what_it_was_given() {
        let fields = [
            PatchField::Op {
                op: 0,
                field: OpField::Tremolo,
            },
            PatchField::Op {
                op: 3,
                field: OpField::Waveform,
            },
            PatchField::Feedback,
            PatchField::Connection(1),
        ];
        let mut set = FieldSet::new();
        assert!(set.is_empty());
        for field in fields {
            set.insert(field);
        }
        assert_eq!(set.len(), 4);
        assert_eq!(set.iter().collect::<Vec<_>>(), fields);
        assert!(!set.contains(PatchField::Connection(0)));
    }

    #[test]
    fn a_patch_lists_only_the_fields_its_kind_has() {
        assert_eq!(OplPatch::blank(PatchKind::TwoOp).fields().len(), 26);
        assert_eq!(OplPatch::blank(PatchKind::FourOp).fields().len(), 51);
        assert_eq!(
            OplPatch::blank(PatchKind::Drum(DrumKind::BassDrum))
                .fields()
                .len(),
            26
        );
        assert_eq!(
            OplPatch::blank(PatchKind::Drum(DrumKind::Tom))
                .fields()
                .len(),
            12
        );
    }
}
