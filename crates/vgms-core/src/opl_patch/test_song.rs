//! A hand-built OPL VGM for this module's tests: the rewrite, the macro
//! analysis and the exports all need a real file with real rows, not just an
//! instruction list.

use super::extract::{ExtractOptions, PatchSet, extract_vgm};
use super::patch::{OpField, PatchField};
use super::slots::{ChannelId, OPERATOR_REGISTERS};
use crate::song::{Bank, OplType};
use crate::vgm::VgmFile;
use crate::vgm::data::opl_write_opcode;
use crate::vgm::header::offset;
use crate::vgm::io::{put_chip_clocks, synthesise_header};
use crate::vgm::stream::END_OF_DATA;

pub(crate) const PIANO_MOD: [u8; 5] = [0x21, 0x1A, 0xF2, 0x53, 0x00];
pub(crate) const PIANO_CAR: [u8; 5] = [0x01, 0x04, 0xF3, 0x74, 0x00];
pub(crate) const BASS_MOD: [u8; 5] = [0x02, 0x10, 0xC4, 0x25, 0x00];
pub(crate) const BASS_CAR: [u8; 5] = [0x01, 0x00, 0xD5, 0x36, 0x00];

/// A hand-built OPL VGM stream.
pub(crate) struct Song {
    opl_type: OplType,
    stream: Vec<u8>,
    samples: u32,
    /// How many rows have been written: the index the next one will have.
    pub(crate) rows: usize,
}

impl Song {
    pub(crate) fn new(opl_type: OplType) -> Self {
        Self {
            opl_type,
            stream: Vec::new(),
            samples: 0,
            rows: 0,
        }
    }

    pub(crate) fn write_to(&mut self, bank: Bank, reg: u8, value: u8) -> &mut Self {
        let opcode = opl_write_opcode(self.opl_type, bank).unwrap();
        self.stream.extend_from_slice(&[opcode, reg, value]);
        self.rows += 1;
        self
    }

    pub(crate) fn low(&mut self, reg: u8, value: u8) -> &mut Self {
        self.write_to(Bank::Low, reg, value)
    }

    pub(crate) fn wait(&mut self, samples: u16) -> &mut Self {
        self.stream.push(0x61);
        self.stream.extend_from_slice(&samples.to_le_bytes());
        self.samples += u32::from(samples);
        self.rows += 1;
        self
    }

    pub(crate) fn load(
        &mut self,
        channel: u8,
        modulator: [u8; 5],
        carrier: [u8; 5],
        fb: u8,
    ) -> &mut Self {
        let [m, c] = ChannelId::new(Bank::Low, channel).slots();
        for (group, base) in OPERATOR_REGISTERS.iter().enumerate() {
            self.low(base + m, modulator[group]);
            self.low(base + c, carrier[group]);
        }
        self.low(0xC0 + channel, fb)
    }

    pub(crate) fn key_on(&mut self, channel: u8) -> &mut Self {
        self.low(0xA0 + channel, 0x98).low(0xB0 + channel, 0x31)
    }

    pub(crate) fn key_off(&mut self, channel: u8) -> &mut Self {
        self.low(0xB0 + channel, 0x11)
    }

    /// One row of another stream, as its raw command bytes, lasting `samples`.
    pub(crate) fn row(&mut self, raw: &[u8], samples: u32) -> &mut Self {
        self.stream.extend_from_slice(raw);
        self.samples += samples;
        self.rows += 1;
        self
    }

    /// A note of a patch that is already loaded.
    pub(crate) fn note(&mut self, channel: u8, samples: u16) -> &mut Self {
        self.key_on(channel)
            .wait(samples)
            .key_off(channel)
            .wait(100)
    }

    pub(crate) fn file(&self) -> VgmFile {
        let mut bytes = synthesise_header();
        put_chip_clocks(&mut bytes, self.opl_type).unwrap();
        bytes[offset::TOTAL_SAMPLES..offset::TOTAL_SAMPLES + 4]
            .copy_from_slice(&self.samples.to_le_bytes());
        bytes.extend_from_slice(&self.stream);
        bytes.push(END_OF_DATA);
        let eof = (bytes.len() - offset::EOF) as u32;
        bytes[offset::EOF..offset::EOF + 4].copy_from_slice(&eof.to_le_bytes());
        crate::vgm::file::read("song.vgm", &bytes).unwrap()
    }

    /// The instruments of [`Self::file`].
    pub(crate) fn extract(&self) -> PatchSet {
        extract(&self.file())
    }
}

/// One 60 Hz tick, in samples.
pub(crate) const TICK: u16 = 735;

/// A note on channel 1 with a software envelope: the carrier's level stepped
/// down by `depth` on each of the first three ticks, then held for `hold`
/// ticks. The level is reset before the key-on, as a driver resets it.
pub(crate) fn enveloped_note(song: &mut Song, level: u8, depth: u8, hold: u16) {
    song.low(0x43, level).key_on(0);
    for step in 1..=3 {
        song.wait(TICK).low(0x43, level + step * depth);
    }
    song.wait(TICK * hold).key_off(0).wait(TICK * 4);
}

pub(crate) fn extract(file: &VgmFile) -> PatchSet {
    extract_vgm(file, ExtractOptions::default()).unwrap()
}

/// The whole file as it would be saved.
pub(crate) fn bytes(file: &VgmFile) -> Vec<u8> {
    crate::vgm::file::write(file).unwrap()
}

pub(crate) fn op(op: u8, field: OpField) -> PatchField {
    PatchField::Op { op, field }
}
