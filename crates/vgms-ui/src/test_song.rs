//! Songs for unit tests, built through `vgms-core`'s public constructors
//! (`vgms-core`'s own fixtures are `pub(crate)` to it).

use vgms_core::vgm::io::synthesise_header;
use vgms_core::{DroDataV1, DroDataV2, DroSong, OplType, VgmFile};

/// Wraps an OPL2 command stream in a real VGM container: a synthesised v1.51
/// header with the YM3812 clock (offset 0x50, spec-stable), the stream, an end
/// marker, then canonicalised through the reader/writer. VGM documents are held
/// as [`VgmFile`]s now, so the OPL test fixtures assemble bytes rather than a
/// VGM-flavoured `DroSong`.
fn assemble_opl2_vgm(name: &str, stream: &[u8]) -> Vec<u8> {
    let mut bytes = synthesise_header();
    bytes[0x50..0x54].copy_from_slice(&3_579_545u32.to_le_bytes());
    bytes.extend_from_slice(stream);
    bytes.push(0x66); // end marker
    let eof = (bytes.len() - 0x04) as u32;
    bytes[0x04..0x08].copy_from_slice(&eof.to_le_bytes());
    let file = vgms_core::vgm::file::read(name, &bytes).expect("a walkable OPL VGM");
    vgms_core::vgm::file::write(&file).expect("the OPL VGM writes back")
}

/// A 300 ms OPL2 tone: instruments, key-on, 200 ms of sound, key-off, 100 ms of
/// silence. Same stream as `vgms-synth`'s waveform test song.
pub(crate) fn tone_song() -> DroSong {
    DroSong::dro_v1(
        "tone.dro".to_owned(),
        DroDataV1::new(vec![
            0x20, 0x01, 0x40, 0x10, 0x60, 0xF0, 0x80, 0x7F, // modulator (fast release)
            0x23, 0x01, 0x43, 0x00, 0x63, 0xF0, 0x83, 0x7F, // carrier (fast release)
            0xA0, 0x98, 0xB0, 0x31, // frequency, key on
            0x00, 0xC7, // 200 ms of tone
            0xB0, 0x11, // key off
            0x00, 0x63, // 100 ms of silence
        ])
        .unwrap(),
        300,
        OplType::Opl2,
    )
}

/// The tone song as a dual-OPL2 file, so the strip's fixed hard-L/R Original
/// panning image can be exercised. The instruction stream is identical to
/// [`tone_song`]; only the declared chip type differs.
pub(crate) fn dual_tone_song() -> DroSong {
    DroSong::dro_v1(
        "dual.dro".to_owned(),
        DroDataV1::new(vec![
            0x20, 0x01, 0x40, 0x10, 0x60, 0xF0, 0x80, 0x7F, // modulator (fast release)
            0x23, 0x01, 0x43, 0x00, 0x63, 0xF0, 0x83, 0x7F, // carrier (fast release)
            0xA0, 0x98, 0xB0, 0x31, // frequency, key on
            0x00, 0xC7, // 200 ms of tone
            0xB0, 0x11, // key off
            0x00, 0x63, // 100 ms of silence
        ])
        .unwrap(),
        300,
        OplType::DualOpl2,
    )
}

/// Six 50 ms tone bursts, each followed by 50 ms of silence -- 600 ms in all,
/// with a delay every other instruction.
///
/// [`tone_song`]'s delays sit only at its very end, so every one of its first ten
/// instructions shares a timestamp of zero and any marked region among them
/// collapses onto the left edge. This one carries time across its whole width,
/// which is what a range drawn over the waveform needs to be visible at all.
pub(crate) fn paced_song() -> DroSong {
    let mut data = vec![
        0x20, 0x01, 0x40, 0x10, 0x60, 0xF0, 0x80, 0x7F, // modulator (fast release)
        0x23, 0x01, 0x43, 0x00, 0x63, 0xF0, 0x83, 0x7F, // carrier (fast release)
        0xA0, 0x98, // frequency
    ];
    for _ in 0..6 {
        data.extend_from_slice(&[
            0xB0, 0x31, // key on
            0x00, 0x31, // 50 ms of tone
            0xB0, 0x11, // key off
            0x00, 0x31, // 50 ms of silence
        ]);
    }
    DroSong::dro_v1(
        "paced.dro".to_owned(),
        DroDataV1::new(data).unwrap(),
        600,
        OplType::Opl2,
    )
}

/// The `vgms-core` v2 fixture rebuilt via public constructors: five register
/// writes, a short delay (177 ms), a long delay (49408 ms), then the same
/// fourteen instructions again. Total delay 99170 ms.
pub(crate) fn dro_song_v2() -> DroSong {
    let mut data: Vec<u8> = (0..10).collect();
    data.extend_from_slice(&[0xFE, 0xB0, 0xFF, 0xC0]);
    data.extend_from_within(..);
    DroSong::dro_v2(
        "test.dro".to_owned(),
        DroDataV2::new(
            data,
            vec![0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0x90, 0xA0],
            0xFE,
            0xFF,
        )
        .unwrap(),
        99_170,
        OplType::Opl3,
    )
}

/// A small OPL2 VGM the optimiser can shrink.
///
/// The OPL family's cores pace writes, so no register write is ever dropped
/// from it (see `vgms_core::redundancy`) -- what its files can still lose is
/// delay spelling: two adjacent waits re-encode as one. The split waits at
/// indices 3-4 and 7-8 are that shape, and merging them moves no write in
/// time, so the editor's render gate accepts the shrink.
pub(crate) fn redundant_vgm_bytes() -> Vec<u8> {
    assemble_opl2_vgm(
        "redundant.vgm",
        &[
            0x5A, 0x20, 0x01, // 0: mult
            0x5A, 0x40, 0x10, // 1: level
            0x5A, 0xB0, 0x31, // 2: key on
            0x61, 0x64, 0x00, // 3: wait 100 --
            0x61, 0xC8, 0x00, // 4: wait 200 -- merged into one wait 300
            0x5A, 0xB0, 0x11, // 5: key off
            0x61, 0x64, 0x00, // 6: wait 100 --
            0x61, 0x64, 0x00, // 7: wait 100 -- merged into one wait 200
        ],
    )
}

/// [`redundant_vgm_bytes`] read as a [`VgmFile`], the way the editor holds it.
pub(crate) fn redundant_vgm_file() -> VgmFile {
    vgms_core::vgm::file::read("redundant.vgm", &redundant_vgm_bytes()).unwrap()
}

/// An OPL2 VGM with a run of six consecutive waits between register writes, so
/// the instruction table's folding has a run to collapse.
pub(crate) fn folding_vgm() -> VgmFile {
    let bytes = assemble_opl2_vgm(
        "fold.vgm",
        &[
            0x5A, 0x20, 0x01, // write (index 0)
            0x5A, 0x40, 0x10, // write (index 1)
            0x70, 0x70, 0x70, 0x70, 0x70, 0x70, // six waits (indices 2..=7)
            0x5A, 0xB0, 0x31, // write (index 8)
        ],
    );
    vgms_core::vgm::file::read("fold.vgm", &bytes).unwrap()
}

/// An OPL2 VGM standing in for a whole sound-test session logged in one file:
/// three short "songs" parted by two one-second (44100-sample) silent gaps, well
/// over the 0.75 s default split threshold. Each song sets a distinct register
/// before its note, so a later piece's state-replay prelude has earlier writes to
/// restore. Named `*.vgm` so it round-trips through the VGM writer.
pub(crate) fn multi_song_capture_bytes() -> Vec<u8> {
    // 44100 samples = 0xAC44 (one second); 4410 = 0x113A (a tenth).
    let gap = [0x61, 0x44, 0xAC];
    let short = [0x61, 0x3A, 0x11];
    let mut stream = Vec::new();
    // song 1
    stream.extend_from_slice(&[0x5A, 0x20, 0x01, 0x5A, 0x40, 0x10, 0x5A, 0xB0, 0x31]);
    stream.extend_from_slice(&short);
    stream.extend_from_slice(&[0x5A, 0xB0, 0x11]);
    stream.extend_from_slice(&gap);
    // song 2
    stream.extend_from_slice(&[0x5A, 0x21, 0x02, 0x5A, 0xB1, 0x32]);
    stream.extend_from_slice(&short);
    stream.extend_from_slice(&[0x5A, 0xB1, 0x12]);
    stream.extend_from_slice(&gap);
    // song 3
    stream.extend_from_slice(&[0x5A, 0x22, 0x03, 0x5A, 0xB2, 0x33]);
    stream.extend_from_slice(&short);
    stream.extend_from_slice(&[0x5A, 0xB2, 0x13]);

    assemble_opl2_vgm("capture.vgm", &stream)
}

/// [`multi_song_capture_bytes`] read as a [`VgmFile`], the way the editor holds it.
pub(crate) fn multi_song_capture() -> VgmFile {
    vgms_core::vgm::file::read("capture.vgm", &multi_song_capture_bytes()).unwrap()
}

/// A DRO v2 stand-in for a sound-test session: three short songs parted by two
/// ~1024 ms silent gaps (over the 0.75 s = 750 ms default split threshold). Each
/// song sets a distinct register before its note, so a later piece's state-replay
/// prelude has earlier writes to restore. The DRO counterpart to
/// [`multi_song_capture`].
pub(crate) fn multi_song_capture_dro() -> DroSong {
    // Codemap slots: 0x20, 0x40, 0xB0, 0x21, 0xB1, 0x22, 0xB2.
    let codemap = vec![0x20, 0x40, 0xB0, 0x21, 0xB1, 0x22, 0xB2];
    let (short, long) = (0xFE, 0xFF);
    // A 100 ms short delay is `[short, 99]`; a 1024 ms long delay is `[long, 3]`
    // -> (3 + 1) << 8.
    let mut data = Vec::new();
    data.extend_from_slice(&[0, 0x01, 1, 0x10, short, 99, 2, 0x31]); // song 1
    data.extend_from_slice(&[long, 3]); // gap
    data.extend_from_slice(&[3, 0x02, short, 99, 4, 0x32]); // song 2
    data.extend_from_slice(&[long, 3]); // gap
    data.extend_from_slice(&[5, 0x03, short, 99, 6, 0x33]); // song 3

    DroSong::dro_v2(
        "capture.dro".to_owned(),
        DroDataV2::new(data, codemap, short, long).unwrap(),
        2348, // 3 x 100 ms + 2 x 1024 ms
        OplType::Opl2,
    )
}

/// An OPL2 VGM whose four-write body plays twice in a row after a short intro,
/// so the loop finder has a clean repeat to discover. The body's registers are
/// distinct, so only the whole-body repeat matches: the search reports one loop
/// running from the body's first write (instruction 3) to the repeat's (9).
pub(crate) fn looping_vgm_bytes() -> Vec<u8> {
    fn write(bytes: &mut Vec<u8>, reg: u8, value: u8) {
        bytes.extend_from_slice(&[0x5A, reg, value]);
    }
    let mut stream = Vec::new();
    // intro: two writes and a half-second delay (22050 samples)
    write(&mut stream, 0x20, 0x01);
    write(&mut stream, 0x40, 0x10);
    stream.extend_from_slice(&[0x61, 0x22, 0x56]);
    // body, twice: distinct writes parted by quarter-second delays (11025 samples),
    // so one loop body spans half a second.
    for _ in 0..2 {
        write(&mut stream, 0xA0, 0x11);
        stream.extend_from_slice(&[0x61, 0x11, 0x2B]);
        write(&mut stream, 0xB0, 0x22);
        write(&mut stream, 0xA3, 0x33);
        stream.extend_from_slice(&[0x61, 0x11, 0x2B]);
        write(&mut stream, 0xC0, 0x44);
    }
    assemble_opl2_vgm("looping.vgm", &stream)
}

/// [`looping_vgm_bytes`] read as a [`VgmFile`], the way the editor holds it.
pub(crate) fn looping_vgm() -> VgmFile {
    vgms_core::vgm::file::read("looping.vgm", &looping_vgm_bytes()).unwrap()
}

/// A three-instrument YMF262 song for the Instruments dialog: a two-operator
/// lead played at two velocities on two channels (once with a vibrato toggled
/// mid-note), a four-operator pad, and a rhythm-mode snare. The only fixture
/// with a four-operator or a rhythm voice in it -- every checked-in rip is OPL2.
pub(crate) fn instruments_vgm_bytes() -> Vec<u8> {
    use vgms_core::Bank;
    use vgms_core::opl_patch::slots::{ChannelId, OPERATOR_REGISTERS};

    fn write(stream: &mut Vec<u8>, bank: Bank, reg: u8, value: u8) {
        let opcode = if bank == Bank::Low { 0x5E } else { 0x5F };
        stream.extend_from_slice(&[opcode, reg, value]);
    }
    fn load(stream: &mut Vec<u8>, channel: u8, ops: [[u8; 5]; 2], fb_conn: u8) {
        let slots = ChannelId::new(Bank::Low, channel).slots();
        for (slot, bytes) in slots.iter().zip(ops) {
            for (base, value) in OPERATOR_REGISTERS.iter().zip(bytes) {
                write(stream, Bank::Low, base + slot, value);
            }
        }
        write(stream, Bank::Low, 0xC0 + channel, fb_conn);
    }
    fn wait(stream: &mut Vec<u8>, samples: u16) {
        stream.push(0x61);
        stream.extend_from_slice(&samples.to_le_bytes());
    }

    let lead = [
        [0x21, 0x1A, 0xF2, 0x53, 0x01],
        [0x01, 0x00, 0xF3, 0x74, 0x00],
    ];
    let mut quiet_lead = lead;
    quiet_lead[1][1] = 0x12;
    let pad_a = [
        [0x02, 0x24, 0x64, 0x35, 0x00],
        [0x01, 0x08, 0x75, 0x46, 0x02],
    ];
    let pad_b = [
        [0x01, 0x30, 0x53, 0x24, 0x04],
        [0x01, 0x00, 0x84, 0x57, 0x00],
    ];
    let hat_and_snare = [
        [0x01, 0x05, 0xF7, 0xB5, 0x00],
        [0x02, 0x04, 0xF8, 0xA6, 0x00],
    ];

    let mut stream = Vec::new();
    // OPL3 mode, and channels 1 and 4 paired for the pad.
    write(&mut stream, Bank::High, 0x05, 0x01);
    write(&mut stream, Bank::High, 0x04, 0x01);
    load(&mut stream, 0, pad_a, 0x31);
    load(&mut stream, 3, pad_b, 0x30);
    load(&mut stream, 1, lead, 0x38);
    load(&mut stream, 2, quiet_lead, 0x38);
    load(&mut stream, 7, hat_and_snare, 0x30);
    write(&mut stream, Bank::Low, 0xBD, 0x20);

    // The lead, loud, with a vibrato switched on part-way through.
    write(&mut stream, Bank::Low, 0xA1, 0x98);
    write(&mut stream, Bank::Low, 0xB1, 0x31);
    wait(&mut stream, 8820);
    write(&mut stream, Bank::Low, 0x24, 0x41);
    wait(&mut stream, 8820);
    write(&mut stream, Bank::Low, 0xB1, 0x11);
    // The pad, and the lead again, quieter, on another channel.
    write(&mut stream, Bank::Low, 0xA0, 0x58);
    write(&mut stream, Bank::Low, 0xB0, 0x2D);
    write(&mut stream, Bank::Low, 0xA2, 0xCA);
    write(&mut stream, Bank::Low, 0xB2, 0x31);
    wait(&mut stream, 17640);
    write(&mut stream, Bank::Low, 0xB2, 0x11);
    // The snare, twice.
    for _ in 0..2 {
        write(&mut stream, Bank::Low, 0xBD, 0x28);
        wait(&mut stream, 4410);
        write(&mut stream, Bank::Low, 0xBD, 0x20);
        wait(&mut stream, 4410);
    }
    write(&mut stream, Bank::Low, 0xB0, 0x0D);
    wait(&mut stream, 8820);

    let mut bytes = synthesise_header();
    // The YMF262 clock field (spec offset 0x5C), in place of the YM3812's.
    bytes[0x5C..0x60].copy_from_slice(&14_318_180u32.to_le_bytes());
    bytes.extend_from_slice(&stream);
    bytes.push(0x66); // end marker
    let eof = (bytes.len() - 0x04) as u32;
    bytes[0x04..0x08].copy_from_slice(&eof.to_le_bytes());
    let file = vgms_core::vgm::file::read("instruments.vgm", &bytes).expect("a walkable OPL3 VGM");
    vgms_core::vgm::file::write(&file).expect("the OPL3 VGM writes back")
}

/// [`instruments_vgm_bytes`] read as a [`VgmFile`], the way the editor holds it.
pub(crate) fn instruments_vgm() -> VgmFile {
    vgms_core::vgm::file::read("instruments.vgm", &instruments_vgm_bytes()).unwrap()
}

/// A YMF262 song that never switches OPL3 mode on: one two-operator
/// instrument, one note. The chip is an OPL3 and plays as an OPL2 -- four
/// waveforms, not eight -- which is what a driver written for the older chip
/// leaves it doing.
pub(crate) fn compat_opl3_vgm() -> VgmFile {
    let mut stream = Vec::new();
    for (reg, value) in [
        (0x20, 0x21),
        (0x40, 0x1A),
        (0x60, 0xF2),
        (0x80, 0x53),
        (0xE0, 0x00),
        (0x23, 0x01),
        (0x43, 0x04),
        (0x63, 0xF3),
        (0x83, 0x74),
        (0xE3, 0x00),
        (0xC0, 0x38),
        (0xA0, 0x98),
        (0xB0, 0x31),
    ] {
        stream.extend_from_slice(&[0x5E, reg, value]);
    }
    stream.extend_from_slice(&[0x61, 0x22, 0x56]);
    stream.extend_from_slice(&[0x5E, 0xB0, 0x11]);
    stream.extend_from_slice(&[0x61, 0x11, 0x2B]);

    let mut bytes = synthesise_header();
    // The YMF262 clock field (spec offset 0x5C), in place of the YM3812's.
    bytes[0x5C..0x60].copy_from_slice(&14_318_180u32.to_le_bytes());
    bytes.extend_from_slice(&stream);
    bytes.push(0x66); // end marker
    let eof = (bytes.len() - 0x04) as u32;
    bytes[0x04..0x08].copy_from_slice(&eof.to_le_bytes());
    vgms_core::vgm::file::read("compat.vgm", &bytes).expect("a walkable OPL3 VGM")
}

/// An OPL2 song whose one instrument *moves*: nine notes at three velocities
/// that each drop the carrier's level over the first two ticks and flip its
/// waveform on the second (a macro), then wobble the pitch (a software
/// vibrato) -- and a tenth note that fades its own way instead.
pub(crate) fn macro_vgm_bytes() -> Vec<u8> {
    fn write(stream: &mut Vec<u8>, reg: u8, value: u8) {
        stream.extend_from_slice(&[0x5A, reg, value]);
    }
    /// One 60 Hz tick.
    fn tick(stream: &mut Vec<u8>) {
        stream.push(0x62);
    }

    let mut stream = Vec::new();
    // Waveform select on, then the instrument.
    write(&mut stream, 0x01, 0x20);
    for (reg, value) in [
        (0x20, 0x21),
        (0x40, 0x1A),
        (0x60, 0xF2),
        (0x80, 0x53),
        (0xE0, 0x00),
        (0x23, 0x01),
        (0x63, 0xF3),
        (0x83, 0x74),
        (0xC0, 0x08),
    ] {
        write(&mut stream, reg, value);
    }
    for note in 0..10u8 {
        let level = [0, 6, 12][usize::from(note % 3)];
        write(&mut stream, 0x43, level);
        write(&mut stream, 0xE3, 0x00);
        write(&mut stream, 0xA0, 0x98);
        write(&mut stream, 0xB0, 0x31);
        tick(&mut stream);
        if note == 9 {
            // The odd one out: a fade of its own, no flip, no wobble.
            for step in 1..=4 {
                write(&mut stream, 0x43, level + step * 5);
                tick(&mut stream);
            }
        } else {
            write(&mut stream, 0x43, level + 3);
            tick(&mut stream);
            write(&mut stream, 0x43, level + 6);
            write(&mut stream, 0xE3, 0x02);
            tick(&mut stream);
            tick(&mut stream);
            for _ in 0..4 {
                for fnum in [0x9A, 0x98, 0x96, 0x98] {
                    write(&mut stream, 0xA0, fnum);
                    tick(&mut stream);
                }
            }
        }
        write(&mut stream, 0xB0, 0x11);
        tick(&mut stream);
        tick(&mut stream);
    }
    assemble_opl2_vgm("macro.vgm", &stream)
}

/// [`macro_vgm_bytes`] read as a [`VgmFile`], the way the editor holds it.
pub(crate) fn macro_vgm() -> VgmFile {
    vgms_core::vgm::file::read("macro.vgm", &macro_vgm_bytes()).unwrap()
}

/// A DRO v2 song whose first instruction is a delay and whose header length
/// disagrees with the summed delays -- both load-time warnings at once.
pub(crate) fn bogus_leading_delay_song() -> DroSong {
    DroSong::dro_v2(
        "bogus.dro".to_owned(),
        DroDataV2::new(
            vec![
                0xFE, 0x63, // 100 ms short delay -- the bogus leader
                0x00, 0x01, // register write
                0xFE, 0xC7, // 200 ms short delay
            ],
            vec![0x20],
            0xFE,
            0xFF,
        )
        .unwrap(),
        999, // header lies: the real total is 300 (200 after the auto-trim)
        OplType::Opl3,
    )
}
