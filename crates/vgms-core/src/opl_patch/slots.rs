//! Which operator slots and registers belong to which voice.
//!
//! An OPL's operator registers are not addressed by channel. Each of the five
//! operator register groups (`0x20`, `0x40`, `0x60`, `0x80`, `0xE0`) spans 22
//! addresses, of which 18 are operator *slots*; a channel owns two of them, a
//! modulator and a carrier three addresses apart. These are the tables that say
//! which, plus the two rearrangements a chip can make of them: the YMF262's
//! four-operator pairs, and rhythm mode's five drums.

use crate::song::Bank;

/// Channels per register file: nine on a YM3812, nine per port on a YMF262.
pub const CHANNELS_PER_BANK: u8 = 9;
/// Channels across both register files.
pub const CHANNEL_COUNT: usize = 18;

/// Each channel's operator-slot offsets, `[modulator, carrier]`.
pub const CHANNEL_SLOTS: [[u8; 2]; CHANNELS_PER_BANK as usize] = [
    [0x00, 0x03],
    [0x01, 0x04],
    [0x02, 0x05],
    [0x08, 0x0B],
    [0x09, 0x0C],
    [0x0A, 0x0D],
    [0x10, 0x13],
    [0x11, 0x14],
    [0x12, 0x15],
];

/// The base addresses of the five per-operator register groups, in the order a
/// patch holds their bytes.
pub const OPERATOR_REGISTERS: [u8; 5] = [0x20, 0x40, 0x60, 0x80, 0xE0];

/// The first channel-frequency register (`0xA0`-`0xA8`).
pub const FREQUENCY_LOW: u8 = 0xA0;
/// The first key-on / block / frequency-high register (`0xB0`-`0xB8`).
pub const KEY_ON: u8 = 0xB0;
/// The first feedback / connection register (`0xC0`-`0xC8`).
pub const FEEDBACK_CONNECTION: u8 = 0xC0;
/// The key-on bit of a `0xB0`-`0xB8` write.
pub const KEY_ON_BIT: u8 = 0x20;
/// The rhythm-mode enable bit of register `0xBD`.
pub const RHYTHM_BIT: u8 = 0x20;
/// The waveform-select enable bit of a YM3812's register `0x01`.
pub const WAVEFORM_SELECT_ENABLE: u8 = 0x20;
/// The YMF262's four-operator enables, on the high register file.
pub const FOUR_OP_ENABLE: u8 = 0x04;
/// The YMF262's OPL3-mode ("NEW") enable, on the high register file.
pub const OPL3_ENABLE: u8 = 0x05;

/// One channel of one register file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChannelId {
    pub bank: Bank,
    /// `0..9` within the bank.
    pub index: u8,
}

impl ChannelId {
    #[must_use]
    pub const fn new(bank: Bank, index: u8) -> Self {
        Self { bank, index }
    }

    /// `0..18`: the low file's nine channels, then the high file's.
    #[must_use]
    pub const fn flat(self) -> usize {
        self.bank.index() as usize * CHANNELS_PER_BANK as usize + self.index as usize
    }

    /// The inverse of [`Self::flat`].
    #[must_use]
    pub const fn from_flat(flat: usize) -> Option<Self> {
        if flat >= CHANNEL_COUNT {
            return None;
        }
        let bank = Bank::from_bit((flat / CHANNELS_PER_BANK as usize) as u8);
        Some(Self::new(bank, (flat % CHANNELS_PER_BANK as usize) as u8))
    }

    /// This channel's `[modulator, carrier]` slot offsets.
    #[must_use]
    pub const fn slots(self) -> [u8; 2] {
        CHANNEL_SLOTS[self.index as usize]
    }

    /// The channel this one pairs with as the *first* half of a four-operator
    /// voice: channels 0, 1 and 2 of a file pair with 3, 4 and 5.
    #[must_use]
    pub const fn four_op_second(self) -> Option<Self> {
        if self.index < 3 {
            Some(Self::new(self.bank, self.index + 3))
        } else {
            None
        }
    }

    /// The channel this one pairs with as the *second* half of a four-operator
    /// voice.
    #[must_use]
    pub const fn four_op_first(self) -> Option<Self> {
        if self.index >= 3 && self.index < 6 {
            Some(Self::new(self.bank, self.index - 3))
        } else {
            None
        }
    }

    /// The bit of register `0x104` that pairs this channel, whichever half of
    /// the pair it is: bits 0-2 for the low file's pairs, 3-5 for the high.
    #[must_use]
    pub const fn four_op_bit(self) -> Option<u8> {
        if self.index >= 6 {
            return None;
        }
        Some(self.index % 3 + 3 * self.bank.index())
    }

    /// `1..=18`, the way channels are numbered for a reader.
    #[must_use]
    pub const fn number(self) -> usize {
        self.flat() + 1
    }
}

/// The channel and operator (`0` modulator, `1` carrier) a slot offset belongs
/// to, or `None` for the four addresses in each group that are not slots
/// (`0x06`, `0x07`, `0x0E`, `0x0F`) and anything past `0x15`. A write to one of
/// those is a hardware no-op.
#[must_use]
pub const fn slot_owner(offset: u8) -> Option<(u8, u8)> {
    let (base, first_channel) = match offset {
        0x00..=0x05 => (0x00, 0),
        0x08..=0x0D => (0x08, 3),
        0x10..=0x15 => (0x10, 6),
        _ => return None,
    };
    let within = offset - base;
    Some((first_channel + within % 3, within / 3))
}

/// One of rhythm mode's five drums.
///
/// Rhythm mode (register `0xBD` bit 5) takes channels 6, 7 and 8 away from the
/// melodic voices and plays their six operators as five drums, each keyed by its
/// own bit of `0xBD`. The bass drum keeps both of channel 6's operators; the
/// other four are one operator each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DrumKind {
    BassDrum,
    Snare,
    Tom,
    Cymbal,
    HiHat,
}

impl DrumKind {
    /// In the order of their `0xBD` bits, most significant first.
    pub const ALL: [Self; 5] = [
        Self::BassDrum,
        Self::Snare,
        Self::Tom,
        Self::Cymbal,
        Self::HiHat,
    ];

    /// This drum's key bit in register `0xBD`.
    #[must_use]
    pub const fn key_bit(self) -> u8 {
        match self {
            Self::BassDrum => 0x10,
            Self::Snare => 0x08,
            Self::Tom => 0x04,
            Self::Cymbal => 0x02,
            Self::HiHat => 0x01,
        }
    }

    /// The channel whose operators this drum plays on.
    #[must_use]
    pub const fn channel(self) -> u8 {
        match self {
            Self::BassDrum => 6,
            Self::Snare | Self::HiHat => 7,
            Self::Tom | Self::Cymbal => 8,
        }
    }

    /// Whether this drum is the one operator that is its channel's *modulator*
    /// slot (the hi-hat and the tom) rather than its carrier slot (the snare and
    /// the cymbal). Meaningless for the bass drum, which has both.
    #[must_use]
    pub const fn is_modulator_slot(self) -> bool {
        matches!(self, Self::HiHat | Self::Tom)
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::BassDrum => "Bass drum",
            Self::Snare => "Snare",
            Self::Tom => "Tom",
            Self::Cymbal => "Cymbal",
            Self::HiHat => "Hi-hat",
        }
    }

    /// `0..5`, in [`Self::ALL`] order.
    #[must_use]
    pub const fn index(self) -> u8 {
        self as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_slot_names_the_channel_that_lists_it() {
        for (channel, slots) in CHANNEL_SLOTS.iter().enumerate() {
            assert_eq!(slot_owner(slots[0]), Some((channel as u8, 0)));
            assert_eq!(slot_owner(slots[1]), Some((channel as u8, 1)));
        }
    }

    #[test]
    fn the_gaps_in_an_operator_group_are_not_slots() {
        for offset in [0x06, 0x07, 0x0E, 0x0F, 0x16, 0x1F] {
            assert_eq!(slot_owner(offset), None, "{offset:#04X}");
        }
        let slots = (0u8..0x20).filter(|&o| slot_owner(o).is_some()).count();
        assert_eq!(slots, 18);
    }

    #[test]
    fn flat_numbering_round_trips() {
        for flat in 0..CHANNEL_COUNT {
            let channel = ChannelId::from_flat(flat).unwrap();
            assert_eq!(channel.flat(), flat);
        }
        assert_eq!(ChannelId::from_flat(CHANNEL_COUNT), None);
        assert_eq!(ChannelId::new(Bank::High, 0).number(), 10);
    }

    #[test]
    fn four_op_pairs_share_their_enable_bit() {
        for bank in [Bank::Low, Bank::High] {
            for first in 0..3 {
                let a = ChannelId::new(bank, first);
                let b = a.four_op_second().unwrap();
                assert_eq!(b.index, first + 3);
                assert_eq!(b.four_op_first(), Some(a));
                assert_eq!(a.four_op_bit(), b.four_op_bit());
                assert_eq!(a.four_op_bit(), Some(first + 3 * bank.index()));
            }
            for lone in 6..9 {
                let channel = ChannelId::new(bank, lone);
                assert_eq!(channel.four_op_bit(), None);
                assert_eq!(channel.four_op_second(), None);
                assert_eq!(channel.four_op_first(), None);
            }
        }
    }

    #[test]
    fn the_five_drums_cover_five_distinct_key_bits() {
        let bits = DrumKind::ALL.iter().fold(0, |acc, d| acc | d.key_bit());
        assert_eq!(bits, 0x1F);
    }
}
