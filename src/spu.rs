//! The SPU ("Sound Processing Unit"): the PlayStation's sound chip.
//!
//! How PS1 sound works, in short:
//! - The SPU has its own 512KB of memory ("SPU RAM"), separate from the main 2MB. Games copy
//!   their sound effects and instrument samples into it (usually with DMA channel 4).
//! - Sounds are stored compressed as "ADPCM": blocks of 16 bytes that each hold 28 samples.
//!   Each sample is only 4 bits, plus a "guess" (filter) from the two samples before it.
//! - 24 "voices" can play at the same time. Each voice plays one sample from SPU RAM at its
//!   own speed (pitch), shaped by a volume envelope (ADSR: Attack, Decay, Sustain, Release),
//!   and has its own left/right volume.
//! - Everything gets mixed together, plus CD audio (music straight off the disc), plus an
//!   echo effect ("reverb") that works inside SPU RAM, and comes out as 44,100 stereo
//!   samples per second - CD quality.
//!
//! The CPU runs at 33,868,800 cycles per second, which is exactly 768 x 44,100, so the SPU
//! makes one output sample every 768 CPU cycles.
//!
//! Everything here follows the psx-spx / nocash "PlayStation Specifications" SPU chapter
//! (hardware-tested descriptions of the real chip).

/// SPU RAM size: 512KB.
pub const SPU_RAM_SIZE: usize = 512 * 1024;
/// CPU cycles per output sample (33.8688 MHz / 44100 Hz).
pub const CYCLES_PER_SAMPLE: u32 = 768;
/// How many CD audio sample pairs we keep waiting (about 0.19 seconds).
const CD_QUEUE: usize = 8192;
/// If nobody takes the output samples, keep at most this many (2 seconds of stereo).
const MAX_OUT: usize = 44_100 * 2 * 2;

/// The hardware's interpolation table: 512 numbers that make a smooth bell curve.
/// The SPU blends the 4 most recent samples using these as weights (this is
/// "Gaussian interpolation"), which makes pitched-up/down sounds smooth instead of steppy.
/// Copied exactly from the table in psx-spx (every group of 4 matching weights adds up
/// to about 0x7F80, just under 1.0 - a unit test checks this).
pub static GAUSS: [i32; 512] = [
    -0x001, -0x001, -0x001, -0x001, -0x001, -0x001, -0x001, -0x001,
    -0x001, -0x001, -0x001, -0x001, -0x001, -0x001, -0x001, -0x001,
    0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0001,
    0x0001, 0x0001, 0x0001, 0x0002, 0x0002, 0x0002, 0x0003, 0x0003,
    0x0003, 0x0004, 0x0004, 0x0005, 0x0005, 0x0006, 0x0007, 0x0007,
    0x0008, 0x0009, 0x0009, 0x000A, 0x000B, 0x000C, 0x000D, 0x000E,
    0x000F, 0x0010, 0x0011, 0x0012, 0x0013, 0x0015, 0x0016, 0x0018,
    0x0019, 0x001B, 0x001C, 0x001E, 0x0020, 0x0021, 0x0023, 0x0025,
    0x0027, 0x0029, 0x002C, 0x002E, 0x0030, 0x0033, 0x0035, 0x0038,
    0x003A, 0x003D, 0x0040, 0x0043, 0x0046, 0x0049, 0x004D, 0x0050,
    0x0054, 0x0057, 0x005B, 0x005F, 0x0063, 0x0067, 0x006B, 0x006F,
    0x0074, 0x0078, 0x007D, 0x0082, 0x0087, 0x008C, 0x0091, 0x0096,
    0x009C, 0x00A1, 0x00A7, 0x00AD, 0x00B3, 0x00BA, 0x00C0, 0x00C7,
    0x00CD, 0x00D4, 0x00DB, 0x00E3, 0x00EA, 0x00F2, 0x00FA, 0x0101,
    0x010A, 0x0112, 0x011B, 0x0123, 0x012C, 0x0135, 0x013F, 0x0148,
    0x0152, 0x015C, 0x0166, 0x0171, 0x017B, 0x0186, 0x0191, 0x019C,
    0x01A8, 0x01B4, 0x01C0, 0x01CC, 0x01D9, 0x01E5, 0x01F2, 0x0200,
    0x020D, 0x021B, 0x0229, 0x0237, 0x0246, 0x0255, 0x0264, 0x0273,
    0x0283, 0x0293, 0x02A3, 0x02B4, 0x02C4, 0x02D6, 0x02E7, 0x02F9,
    0x030B, 0x031D, 0x0330, 0x0343, 0x0356, 0x036A, 0x037E, 0x0392,
    0x03A7, 0x03BC, 0x03D1, 0x03E7, 0x03FC, 0x0413, 0x042A, 0x0441,
    0x0458, 0x0470, 0x0488, 0x04A0, 0x04B9, 0x04D2, 0x04EC, 0x0506,
    0x0520, 0x053B, 0x0556, 0x0572, 0x058E, 0x05AA, 0x05C7, 0x05E4,
    0x0601, 0x061F, 0x063E, 0x065C, 0x067C, 0x069B, 0x06BB, 0x06DC,
    0x06FD, 0x071E, 0x0740, 0x0762, 0x0784, 0x07A7, 0x07CB, 0x07EF,
    0x0813, 0x0838, 0x085D, 0x0883, 0x08A9, 0x08D0, 0x08F7, 0x091E,
    0x0946, 0x096F, 0x0998, 0x09C1, 0x09EB, 0x0A16, 0x0A40, 0x0A6C,
    0x0A98, 0x0AC4, 0x0AF1, 0x0B1E, 0x0B4C, 0x0B7A, 0x0BA9, 0x0BD8,
    0x0C07, 0x0C38, 0x0C68, 0x0C99, 0x0CCB, 0x0CFD, 0x0D30, 0x0D63,
    0x0D97, 0x0DCB, 0x0E00, 0x0E35, 0x0E6B, 0x0EA1, 0x0ED7, 0x0F0F,
    0x0F46, 0x0F7F, 0x0FB7, 0x0FF1, 0x102A, 0x1065, 0x109F, 0x10DB,
    0x1116, 0x1153, 0x118F, 0x11CD, 0x120B, 0x1249, 0x1288, 0x12C7,
    0x1307, 0x1347, 0x1388, 0x13C9, 0x140B, 0x144D, 0x1490, 0x14D4,
    0x1517, 0x155C, 0x15A0, 0x15E6, 0x162C, 0x1672, 0x16B9, 0x1700,
    0x1747, 0x1790, 0x17D8, 0x1821, 0x186B, 0x18B5, 0x1900, 0x194B,
    0x1996, 0x19E2, 0x1A2E, 0x1A7B, 0x1AC8, 0x1B16, 0x1B64, 0x1BB3,
    0x1C02, 0x1C51, 0x1CA1, 0x1CF1, 0x1D42, 0x1D93, 0x1DE5, 0x1E37,
    0x1E89, 0x1EDC, 0x1F2F, 0x1F82, 0x1FD6, 0x202A, 0x207F, 0x20D4,
    0x2129, 0x217F, 0x21D5, 0x222C, 0x2282, 0x22DA, 0x2331, 0x2389,
    0x23E1, 0x2439, 0x2492, 0x24EB, 0x2545, 0x259E, 0x25F8, 0x2653,
    0x26AD, 0x2708, 0x2763, 0x27BE, 0x281A, 0x2876, 0x28D2, 0x292E,
    0x298B, 0x29E7, 0x2A44, 0x2AA1, 0x2AFF, 0x2B5C, 0x2BBA, 0x2C18,
    0x2C76, 0x2CD4, 0x2D33, 0x2D91, 0x2DF0, 0x2E4F, 0x2EAE, 0x2F0D,
    0x2F6C, 0x2FCC, 0x302B, 0x308B, 0x30EA, 0x314A, 0x31AA, 0x3209,
    0x3269, 0x32C9, 0x3329, 0x3389, 0x33E9, 0x3449, 0x34A9, 0x3509,
    0x3569, 0x35C9, 0x3629, 0x3689, 0x36E8, 0x3748, 0x37A8, 0x3807,
    0x3867, 0x38C6, 0x3926, 0x3985, 0x39E4, 0x3A43, 0x3AA2, 0x3B00,
    0x3B5F, 0x3BBD, 0x3C1B, 0x3C79, 0x3CD7, 0x3D35, 0x3D92, 0x3DEF,
    0x3E4C, 0x3EA9, 0x3F05, 0x3F62, 0x3FBD, 0x4019, 0x4074, 0x40D0,
    0x412A, 0x4185, 0x41DF, 0x4239, 0x4292, 0x42EB, 0x4344, 0x439C,
    0x43F4, 0x444C, 0x44A3, 0x44FA, 0x4550, 0x45A6, 0x45FC, 0x4651,
    0x46A6, 0x46FA, 0x474E, 0x47A1, 0x47F4, 0x4846, 0x4898, 0x48E9,
    0x493A, 0x498A, 0x49D9, 0x4A29, 0x4A77, 0x4AC5, 0x4B13, 0x4B5F,
    0x4BAC, 0x4BF7, 0x4C42, 0x4C8D, 0x4CD7, 0x4D20, 0x4D68, 0x4DB0,
    0x4DF7, 0x4E3E, 0x4E84, 0x4EC9, 0x4F0E, 0x4F52, 0x4F95, 0x4FD7,
    0x5019, 0x505A, 0x509A, 0x50DA, 0x5118, 0x5156, 0x5194, 0x51D0,
    0x520C, 0x5247, 0x5281, 0x52BA, 0x52F3, 0x532A, 0x5361, 0x5397,
    0x53CC, 0x5401, 0x5434, 0x5467, 0x5499, 0x54CA, 0x54FA, 0x5529,
    0x5558, 0x5585, 0x55B2, 0x55DE, 0x5609, 0x5632, 0x565B, 0x5684,
    0x56AB, 0x56D1, 0x56F6, 0x571B, 0x573E, 0x5761, 0x5782, 0x57A3,
    0x57C3, 0x57E2, 0x57FF, 0x581C, 0x5838, 0x5853, 0x586D, 0x5886,
    0x589E, 0x58B5, 0x58CB, 0x58E0, 0x58F4, 0x5907, 0x5919, 0x592A,
    0x593A, 0x5949, 0x5958, 0x5965, 0x5971, 0x597C, 0x5986, 0x598F,
    0x5997, 0x599E, 0x59A4, 0x59A9, 0x59AD, 0x59B0, 0x59B2, 0x59B3,
];

/// The reverb runs at half speed (22,050 Hz). To change the speed of the sound going into
/// and out of it without making it crunchy, the SPU uses this 39-step filter
/// (a "FIR filter"). The numbers add up to about 0x8000 (= 1.0).
pub static REVERB_FIR: [i32; 39] = [
    -0x0001, 0x0000, 0x0002, 0x0000, -0x000A, 0x0000, 0x0023, 0x0000,
    -0x0067, 0x0000, 0x010A, 0x0000, -0x0268, 0x0000, 0x0534, 0x0000,
    -0x0B90, 0x0000, 0x2806, 0x4000, 0x2806, 0x0000, -0x0B90, 0x0000,
    0x0534, 0x0000, -0x0268, 0x0000, 0x010A, 0x0000, -0x0067, 0x0000,
    0x0023, 0x0000, -0x000A, 0x0000, 0x0002, 0x0000, -0x0001,
];

/// ADPCM "filters": each one is a recipe for guessing the next sample from the last two.
/// The 4-bit numbers stored in a block are only the *difference* from that guess.
const FILTER_POS: [i32; 5] = [0, 60, 115, 98, 122];
const FILTER_NEG: [i32; 5] = [0, 0, -52, -55, -60];

/// Keep a number inside the range a 16-bit sample can hold.
#[inline(always)]
fn clamp16(v: i32) -> i32 { v.clamp(-0x8000, 0x7fff) }

/// Decode one 16-byte ADPCM block into 28 samples.
///
/// Byte 0 = shift (bits 0-3) and filter (bits 4-6), byte 1 = loop flags, bytes 2..16 = 28
/// four-bit numbers (low half of each byte first). `old`/`older` are the last two samples
/// decoded before this block - the filter uses them to guess the next sample.
pub fn decode_adpcm_block(block: &[u8; 16], old: &mut i16, older: &mut i16, out: &mut [i16; 28]) {
    let mut shift = (block[0] & 0x0f) as u32;
    if shift > 12 { shift = 9; } // shifts 13-15 are "reserved" and act like 9 on real hardware
    let filter = (((block[0] >> 4) & 7) as usize).min(4); // only 5 filters exist
    let (f0, f1) = (FILTER_POS[filter], FILTER_NEG[filter]);
    for i in 0..28 {
        let byte = block[2 + i / 2];
        let nibble = if i & 1 == 0 { byte & 0x0f } else { byte >> 4 };
        // put the 4-bit number at the top of a 16-bit value (that makes it signed: -8..7),
        // then shift it back down: a bigger shift = a quieter sample
        let t = ((nibble as i16) << 12) as i32 >> shift;
        // add the filter's guess (the "+32 >> 6" is "divide by 64, rounded")
        let s = clamp16(t + ((*old as i32 * f0 + *older as i32 * f1 + 32) >> 6));
        *older = *old;
        *old = s as i16;
        out[i] = s as i16;
    }
}

/// Settings for one envelope step: how fast and in which direction a volume moves.
/// Used by the ADSR envelope and by "sweep" volumes - the hardware uses the same logic.
#[derive(Clone, Copy, Debug)]
pub struct EnvRate {
    pub exponential: bool,
    pub decreasing: bool,
    /// "phase negative": only for sweep volumes, flips which way the steps go
    pub negative: bool,
    /// 0 (fast) ..31 (slow)
    pub shift: u32,
    /// 0..3 = steps of +7,+6,+5,+4 (or -8,-7,-6,-5 when decreasing)
    pub step: u32,
    /// some settings with every bit set never move at all
    pub frozen: bool,
}

/// Move a volume one 44.1kHz tick along its envelope (psx-spx "Envelope Operation").
///
/// The hardware has a counter: each tick it adds an amount that depends on the shift, and
/// only when the counter's top bit (0x8000) turns on does the volume actually change.
/// Small shifts change the volume every tick by a big step; big shifts wait many ticks
/// between small steps.
pub fn envelope_tick(level: &mut i16, counter: &mut u32, r: EnvRate) {
    let lvl = *level as i32;
    let mut step: i32 = 7 - r.step as i32; // +7,+6,+5,+4
    if r.decreasing ^ r.negative { step = !step; } // NOT turns +7..+4 into -8..-5
    step <<= 11u32.saturating_sub(r.shift);
    let mut inc: u32 = 0x8000 >> r.shift.saturating_sub(11).min(31);
    if r.exponential && !r.decreasing && lvl > 0x6000 {
        // "exponential increase" is a trick: above 0x6000 it just goes slower
        if r.shift < 10 { step >>= 2; } else if r.shift >= 11 { inc >>= 2; } else { step >>= 1; inc >>= 1; }
    } else if r.exponential && r.decreasing {
        // exponential decrease: the step gets smaller as the volume gets quieter
        step = (step * lvl) >> 15;
    }
    if !r.frozen { inc = inc.max(1); }
    *counter += inc;
    if *counter & 0x8000 == 0 { return; } // not time to step yet
    *counter = 0;
    let new = lvl + step;
    let new = if !r.decreasing {
        new.clamp(-0x8000, 0x7fff)
    } else if r.negative {
        new.clamp(-0x8000, 0)
    } else {
        new.max(0)
    };
    *level = new as i16;
}

/// A volume that is either fixed, or "sweeps" up/down by itself over time.
/// Used for each voice's left/right volume and for the main volume.
#[derive(Clone, Copy, Default)]
pub struct Sweep {
    /// the register as the CPU wrote it
    pub reg: u16,
    /// the volume right now (what the "current volume" registers show)
    pub level: i16,
    counter: u32,
}

impl Sweep {
    fn write(&mut self, v: u16) { self.reg = v; self.counter = 0; }
    /// Runs once per output sample.
    #[inline]
    fn tick(&mut self) {
        let v = self.reg;
        if v & 0x8000 == 0 {
            // fixed volume: bits 0-14 hold volume/2 (the hardware applies it on its next tick)
            self.level = (v << 1) as i16;
        } else {
            let r = EnvRate {
                exponential: v & 0x4000 != 0,
                decreasing: v & 0x2000 != 0,
                negative: v & 0x1000 != 0,
                shift: ((v >> 2) & 0x1f) as u32,
                step: (v & 3) as u32,
                frozen: v & 0x7f == 0x7f,
            };
            envelope_tick(&mut self.level, &mut self.counter, r);
        }
    }
}

/// Which part of its ADSR envelope a voice is in.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Phase {
    /// getting louder after Key On, up to full volume (0x7FFF)
    Attack,
    /// getting quieter, down to the sustain level
    Decay,
    /// holding (or slowly moving) until Key Off
    Sustain,
    /// fading out after Key Off, down to silence
    Release,
    /// silent
    #[default]
    Off,
}

/// One of the 24 voices.
#[derive(Clone, Copy)]
pub struct Voice {
    pub vol_l: Sweep,
    pub vol_r: Sweep,
    /// how fast to play: 0x1000 = normal speed (44100 Hz)
    pub pitch: u16,
    /// where the sound starts, in 8-byte units
    pub start: u16,
    /// ADSR settings: low and high 16 bits
    pub adsr_lo: u16,
    pub adsr_hi: u16,
    /// where to jump back to when a block says "loop" (8-byte units)
    pub repeat: u16,
    /// the ADSR volume right now (0..0x7FFF)
    pub level: i16,
    pub phase: Phase,
    env_counter: u32,
    /// byte address of the 16-byte block being played
    addr: u32,
    /// bits 12+ = which of the 28 samples we're on, bits 4-11 = how far to the next one
    counter: u32,
    /// the 3 last samples of the previous block, then the 28 samples of this block
    samples: [i16; 31],
    /// the ADPCM filter's memory (last two decoded samples)
    old: i16,
    older: i16,
    /// loop flags of the current block
    flags: u8,
    /// a new block must be read before the next sample
    need_block: bool,
    /// this voice has been keyed on at least once (until then it reads nothing)
    started: bool,
    /// the last output sample after the envelope ("VxOUTX"): used by pitch modulation
    /// and by the voice 1 / voice 3 capture buffers
    pub out: i16,
}

impl Default for Voice {
    fn default() -> Self {
        Voice {
            vol_l: Sweep::default(), vol_r: Sweep::default(), pitch: 0, start: 0, adsr_lo: 0, adsr_hi: 0,
            repeat: 0, level: 0, phase: Phase::Off, env_counter: 0, addr: 0, counter: 0, samples: [0; 31],
            old: 0, older: 0, flags: 0, need_block: false, started: false, out: 0,
        }
    }
}

impl Voice {
    /// The envelope settings for the phase the voice is in.
    fn rate(&self) -> EnvRate {
        let (lo, hi) = (self.adsr_lo as u32, self.adsr_hi as u32);
        match self.phase {
            Phase::Attack => {
                let (shift, step) = ((lo >> 10) & 0x1f, (lo >> 8) & 3);
                EnvRate { exponential: lo & 0x8000 != 0, decreasing: false, negative: false, shift, step, frozen: shift == 31 && step == 3 }
            }
            Phase::Decay => EnvRate { exponential: true, decreasing: true, negative: false, shift: (lo >> 4) & 0xf, step: 0, frozen: false },
            Phase::Sustain => {
                let (shift, step) = ((hi >> 8) & 0x1f, (hi >> 6) & 3);
                EnvRate { exponential: hi & 0x8000 != 0, decreasing: hi & 0x4000 != 0, negative: false, shift, step, frozen: shift == 31 && step == 3 }
            }
            Phase::Release | Phase::Off => {
                let shift = hi & 0x1f;
                EnvRate { exponential: hi & 0x20 != 0, decreasing: true, negative: false, shift, step: 0, frozen: shift == 31 }
            }
        }
    }

    /// Run the ADSR envelope for one tick.
    fn adsr_tick(&mut self) {
        if self.phase == Phase::Off { return; }
        let r = self.rate();
        envelope_tick(&mut self.level, &mut self.env_counter, r);
        let next = match self.phase {
            Phase::Attack if self.level == 0x7fff => Some(Phase::Decay),
            // sustain level: (N+1) * 0x800
            Phase::Decay if (self.level as i32) <= (((self.adsr_lo & 0xf) as i32 + 1) << 11) => Some(Phase::Sustain),
            Phase::Release if self.level == 0 => Some(Phase::Off),
            _ => None,
        };
        if let Some(p) = next { self.phase = p; self.env_counter = 0; }
    }

    fn key_on(&mut self) {
        self.addr = (self.start as u32) << 3;
        self.repeat = self.start; // psx-spx: Key On also copies the start address to the repeat address
        self.counter = 0;
        self.samples = [0; 31];
        self.old = 0;
        self.older = 0;
        self.phase = Phase::Attack;
        self.level = 0;
        self.env_counter = 0;
        self.need_block = true;
        self.started = true;
    }

    fn key_off(&mut self) {
        if self.phase != Phase::Off { self.phase = Phase::Release; self.env_counter = 0; }
    }
}

/// A WAV file we keep adding the SPU's output to (debug option: env var PSXP_WAV=path).
#[derive(Clone)]
struct WavDump {
    path: String,
    pending: Vec<u8>,
    data_bytes: u32,
    ok: bool,
}

impl WavDump {
    fn create(path: String) -> Self {
        let ok = std::fs::write(&path, wav_header(0)).is_ok();
        if !ok { eprintln!("[spu] couldn't create WAV file {path}"); }
        WavDump { path, pending: Vec::with_capacity(65536), data_bytes: 0, ok }
    }
    fn push(&mut self, l: i16, r: i16) {
        self.pending.extend_from_slice(&l.to_le_bytes());
        self.pending.extend_from_slice(&r.to_le_bytes());
        if self.pending.len() >= 32768 { self.flush(); }
    }
    /// Append what we have to the file and fix up the sizes in its header.
    fn flush(&mut self) {
        if !self.ok || self.pending.is_empty() { return; }
        use std::io::{Seek, SeekFrom, Write};
        let res = (|| -> std::io::Result<()> {
            let mut f = std::fs::OpenOptions::new().write(true).open(&self.path)?;
            f.seek(SeekFrom::End(0))?;
            f.write_all(&self.pending)?;
            self.data_bytes += self.pending.len() as u32;
            f.seek(SeekFrom::Start(0))?;
            f.write_all(&wav_header(self.data_bytes))?;
            Ok(())
        })();
        if res.is_err() { self.ok = false; }
        self.pending.clear();
    }
}

/// The 44-byte header at the front of a .wav file (44100 Hz, 16-bit, stereo).
fn wav_header(data_bytes: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    let mut put = |o: usize, b: &[u8]| h[o..o + b.len()].copy_from_slice(b);
    put(0, b"RIFF");
    put(4, &(36 + data_bytes).to_le_bytes());
    put(8, b"WAVEfmt ");
    put(16, &16u32.to_le_bytes());
    put(20, &1u16.to_le_bytes()); // plain PCM
    put(22, &2u16.to_le_bytes()); // stereo
    put(24, &44100u32.to_le_bytes());
    put(28, &(44100u32 * 4).to_le_bytes());
    put(32, &4u16.to_le_bytes());
    put(34, &16u16.to_le_bytes());
    put(36, b"data");
    put(40, &data_bytes.to_le_bytes());
    h
}

/// The whole sound chip.
#[derive(Clone)]
pub struct Spu {
    /// 512KB of sound memory, as 16-bit halfwords
    pub ram: Vec<u16>,
    pub voices: [Voice; 24],
    /// every register as last written, for reading back (0x1F801C00..0x1F801FFF)
    regs: Vec<u16>,
    pub main_l: Sweep,
    pub main_r: Sweep,
    /// SPUCNT (0x1F801DAA): on/off, mute, noise speed, reverb on, IRQ on, transfer mode, CD on
    pub ctrl: u16,
    /// voices that are in pitch modulation / noise / reverb ("echo on") mode
    pmon: u32,
    non: u32,
    eon: u32,
    /// "ENDX": a bit per voice that turns on when it reaches the end of its sample
    endx: u32,
    // ---- moving data in and out of SPU RAM ----
    /// the internal "current address" for transfers, in bytes
    xfer_addr: u32,
    fifo: [u16; 32],
    fifo_len: usize,
    /// how many CPU cycles the "busy" flag stays on after a manual write
    busy: u32,
    /// counts halfwords for the "repeat" read modes
    read_rep: u32,
    // ---- interrupts ----
    /// SPUSTAT bit 6: the SPU interrupt happened (cleared when the game turns IRQ off)
    irq_flag: bool,
    /// tells the bus to raise IRQ 9 (the interrupt line to the CPU)
    irq_pending: bool,
    // ---- noise generator ----
    noise_level: u16,
    noise_timer: i32,
    // ---- capture buffers ----
    capture_pos: u32,
    // ---- reverb ----
    /// where the reverb is in its work area right now (bytes)
    reverb_addr: u32,
    /// recent reverb input / output samples, for the 39-step resampling filter
    rev_in: [[i16; 64]; 2],
    rev_out: [[i16; 64]; 2],
    rev_pos: usize,
    /// false = left's turn, true = right's turn (the reverb does one side per sample)
    rev_right: bool,
    // ---- CD audio coming in from the CD-ROM chip ----
    cd_queue: Vec<(i16, i16)>,
    cd_read: usize,
    cd_count: usize,
    // ---- timing and output ----
    cycles: u32,
    out: Vec<i16>,
    wav: Option<WavDump>,
}

impl Default for Spu {
    fn default() -> Self { Self::new() }
}

impl Spu {
    pub fn new() -> Self {
        Spu {
            ram: vec![0; SPU_RAM_SIZE / 2],
            voices: [Voice::default(); 24],
            regs: vec![0; 0x200],
            main_l: Sweep::default(),
            main_r: Sweep::default(),
            ctrl: 0,
            pmon: 0,
            non: 0,
            eon: 0,
            endx: 0,
            xfer_addr: 0,
            fifo: [0; 32],
            fifo_len: 0,
            busy: 0,
            read_rep: 0,
            irq_flag: false,
            irq_pending: false,
            noise_level: 0,
            noise_timer: 0,
            capture_pos: 0,
            reverb_addr: 0,
            rev_in: [[0; 64]; 2],
            rev_out: [[0; 64]; 2],
            rev_pos: 0,
            rev_right: false,
            cd_queue: vec![(0, 0); CD_QUEUE],
            cd_read: 0,
            cd_count: 0,
            cycles: 0,
            out: Vec::with_capacity(MAX_OUT),
            wav: std::env::var("PSXP_WAV").ok().filter(|s| !s.is_empty()).map(WavDump::create),
        }
    }

    // =====================================================================
    // What the rest of the emulator calls
    // =====================================================================

    /// Let some CPU cycles pass. Makes one stereo sample every 768 cycles.
    /// Returns true if the SPU wants to interrupt the CPU (IRQ 9).
    pub fn tick(&mut self, cycles: u32) -> bool {
        self.busy = self.busy.saturating_sub(cycles);
        self.cycles += cycles;
        while self.cycles >= CYCLES_PER_SAMPLE {
            self.cycles -= CYCLES_PER_SAMPLE;
            self.generate_sample();
        }
        std::mem::take(&mut self.irq_pending)
    }

    /// The CD-ROM chip hands us one stereo CD audio sample (44,100 per second).
    /// We keep a small queue; if it overflows, the oldest sample is dropped.
    pub fn push_cd_audio(&mut self, left: i16, right: i16) {
        if self.cd_count == CD_QUEUE {
            self.cd_read = (self.cd_read + 1) % CD_QUEUE;
            self.cd_count -= 1;
        }
        let w = (self.cd_read + self.cd_count) % CD_QUEUE;
        self.cd_queue[w] = (left, right);
        self.cd_count += 1;
    }

    #[allow(dead_code)]
    /// How many CD audio samples are waiting (lets the CD-ROM chip avoid overfilling).
    pub fn cd_audio_queued(&self) -> usize { self.cd_count }

    #[allow(dead_code)]
    /// Give the frontend every sample made so far: left, right, left, right... at 44,100 Hz.
    pub fn take_samples(&mut self) -> Vec<i16> {
        std::mem::replace(&mut self.out, Vec::with_capacity(4096))
    }

    #[allow(dead_code)]
    /// Same as take_samples, but copies into the caller's buffer (no new memory needed).
    pub fn drain_samples_into(&mut self, dst: &mut Vec<i16>) {
        dst.extend_from_slice(&self.out);
        self.out.clear();
    }

    #[allow(dead_code)]
    /// Write anything still waiting to the WAV dump file (if PSXP_WAV is set).
    pub fn flush_wav(&mut self) {
        if let Some(w) = &mut self.wav { w.flush(); }
    }

    /// CPU reads from 0x1F801C00..0x1F801FFF. 32-bit reads are two 16-bit reads.
    pub fn read(&mut self, addr: u32, size: u32) -> u32 {
        match size {
            4 => self.read16(addr) as u32 | (self.read16(addr + 2) as u32) << 16,
            2 => self.read16(addr) as u32,
            _ => (self.read16(addr & !1) >> (8 * (addr & 1))) as u32 & 0xff,
        }
    }

    /// CPU writes to 0x1F801C00..0x1F801FFF. The SPU is on a 16-bit bus: 32-bit writes become
    /// two 16-bit writes, 8-bit writes to even addresses become 16-bit writes, and 8-bit writes
    /// to odd addresses are ignored.
    pub fn write(&mut self, addr: u32, v: u32, size: u32) {
        match size {
            4 => { self.write16(addr, v as u16); self.write16(addr + 2, (v >> 16) as u16); }
            2 => self.write16(addr, v as u16),
            _ => if addr & 1 == 0 { self.write16(addr, v as u16) },
        }
    }

    /// DMA channel 4, SPU -> main RAM: gives the next 2 halfwords.
    pub fn dma_read(&mut self) -> u32 {
        let lo = self.transfer_read() as u32;
        let hi = self.transfer_read() as u32;
        lo | hi << 16
    }

    /// DMA channel 4, main RAM -> SPU: takes 2 halfwords.
    pub fn dma_write(&mut self, v: u32) {
        self.transfer_write(v as u16);
        self.transfer_write((v >> 16) as u16);
    }

    // =====================================================================
    // Registers
    // =====================================================================

    fn read16(&mut self, addr: u32) -> u16 {
        let off = (addr & 0x3fe) as usize;
        match off {
            0x000..=0x17f => {
                let v = &self.voices[off >> 4];
                match (off >> 1) & 7 {
                    6 => v.level as u16,   // current ADSR volume
                    7 => v.repeat,         // the hardware changes this when it finds a loop-start block
                    _ => self.regs[off >> 1],
                }
            }
            0x19c => self.endx as u16,
            0x19e => (self.endx >> 16) as u16,
            0x1ae => self.status(),
            0x1b8 => self.main_l.level as u16,
            0x1ba => self.main_r.level as u16,
            0x200..=0x25f => {
                let v = &self.voices[(off - 0x200) >> 2];
                if off & 2 == 0 { v.vol_l.level as u16 } else { v.vol_r.level as u16 }
            }
            _ => self.regs[off >> 1],
        }
    }

    fn write16(&mut self, addr: u32, v: u16) {
        let off = (addr & 0x3fe) as usize;
        self.regs[off >> 1] = v;
        match off {
            0x000..=0x17f => {
                let voice = &mut self.voices[off >> 4];
                match (off >> 1) & 7 {
                    0 => voice.vol_l.write(v),
                    1 => voice.vol_r.write(v),
                    2 => voice.pitch = v,
                    3 => voice.start = v,
                    4 => voice.adsr_lo = v,
                    5 => voice.adsr_hi = v,
                    6 => voice.level = v as i16, // lets the game set the envelope volume directly
                    _ => voice.repeat = v,
                }
            }
            0x180 => self.main_l.write(v),
            0x182 => self.main_r.write(v),
            0x188 => self.key_on(v as u32),
            0x18a => self.key_on((v as u32 & 0xff) << 16),
            0x18c => self.key_off(v as u32),
            0x18e => self.key_off((v as u32 & 0xff) << 16),
            0x190 | 0x192 => self.pmon = self.reg32(0x190) & 0xff_fffe, // voice 0 can't be modulated
            0x194 | 0x196 => self.non = self.reg32(0x194) & 0xff_ffff,
            0x198 | 0x19a => self.eon = self.reg32(0x198) & 0xff_ffff,
            0x1a2 => self.reverb_addr = (v as u32) << 3, // also restarts the reverb position
            0x1a6 => self.xfer_addr = (v as u32) << 3,
            0x1a8 => {
                if self.fifo_len < 32 { self.fifo[self.fifo_len] = v; self.fifo_len += 1; }
                // already in manual-write mode: the data goes straight through
                if (self.ctrl >> 4) & 3 == 1 { self.flush_fifo(); }
            }
            0x1aa => self.write_ctrl(v),
            0x1b8 => self.main_l.level = v as i16,
            0x1ba => self.main_r.level = v as i16,
            0x200..=0x25f => {
                let voice = &mut self.voices[(off - 0x200) >> 2];
                if off & 2 == 0 { voice.vol_l.level = v as i16 } else { voice.vol_r.level = v as i16 }
            }
            _ => {}
        }
    }

    /// Two neighbouring 16-bit registers as one 32-bit value.
    fn reg32(&self, off: usize) -> u32 { self.regs[off >> 1] as u32 | (self.regs[(off >> 1) + 1] as u32) << 16 }

    /// A reverb setting register (0..31 = 0x1F801DC0..0x1F801DFE).
    #[inline(always)]
    fn rv(&self, n: usize) -> u16 { self.regs[0xe0 + n] }

    /// SPUSTAT (0x1F801DAE), the status register.
    fn status(&self) -> u16 {
        let c = self.ctrl;
        let mode = (c >> 4) & 3;
        let mut s = c & 0x3f; // bits 0-5 copy SPUCNT
        if self.irq_flag { s |= 1 << 6; }
        if c & 0x20 != 0 { s |= 1 << 7; } // a DMA mode is on
        if mode == 2 { s |= 1 << 8; } // wants DMA writes
        if mode == 3 { s |= 1 << 9; } // wants DMA reads
        if self.busy > 0 { s |= 1 << 10; }
        if self.capture_pos & 0x100 != 0 { s |= 1 << 11; } // capture buffers: second half
        s
    }

    fn write_ctrl(&mut self, v: u16) {
        let old_mode = (self.ctrl >> 4) & 3;
        self.ctrl = v;
        // IRQ enable off (or the whole SPU off) = "acknowledge": clear the interrupt flag
        if v & 0x40 == 0 || v & 0x8000 == 0 { self.irq_flag = false; }
        let mode = (v >> 4) & 3;
        if mode != old_mode { self.read_rep = 0; }
        // manual write: send whatever is in the FIFO to SPU RAM
        if mode == 1 { self.flush_fifo(); }
        if v & 0x8000 == 0 {
            // SPU off: all voices are silenced (the hardware keeps them keyed off)
            for voice in self.voices.iter_mut() { voice.phase = Phase::Off; voice.level = 0; }
        }
    }

    fn key_on(&mut self, bits: u32) {
        if self.ctrl & 0x8000 == 0 { return; } // ignored while the SPU is off
        for i in 0..24 {
            if bits & (1 << i) != 0 {
                self.voices[i].key_on();
                self.endx &= !(1 << i);
            }
        }
    }

    fn key_off(&mut self, bits: u32) {
        for i in 0..24 {
            if bits & (1 << i) != 0 { self.voices[i].key_off(); }
        }
    }

    // =====================================================================
    // Moving data in and out of SPU RAM
    // =====================================================================

    /// The SPU RAM data transfer "type" (0x1F801DAC bits 1-3). Normally 2.
    fn xfer_type(&self) -> u16 { (self.regs[0x1ac >> 1] >> 1) & 7 }

    /// Manual write: move the FIFO's halfwords into SPU RAM.
    /// Odd transfer types repeat or skip halfwords (psx-spx lists exactly how).
    fn flush_fifo(&mut self) {
        let n = self.fifo_len;
        if n == 0 { return; }
        let ty = self.xfer_type();
        for i in 0..n {
            let v = match ty {
                2 => self.fifo[i],
                3 => self.fifo[i & !1],          // A,A,C,C,...
                4 => self.fifo[i & !3],          // A,A,A,A,E,E,E,E,...
                5 => self.fifo[(i | 7).min(n - 1)], // H,H,H,H,H,H,H,H,...
                _ => self.fifo[n - 1],           // "fill": the last halfword everywhere
            };
            self.ram_write(self.xfer_addr, v);
            self.xfer_addr = (self.xfer_addr + 2) & 0x7_fffe;
        }
        self.fifo_len = 0;
        // the transfer takes a little while on the real chip; games wait for the busy flag
        self.busy = self.busy.max(n as u32 * 32);
    }

    fn transfer_write(&mut self, v: u16) {
        self.ram_write(self.xfer_addr, v);
        self.xfer_addr = (self.xfer_addr + 2) & 0x7_fffe;
    }

    fn transfer_read(&mut self) -> u16 {
        let v = self.ram[(self.xfer_addr >> 1) as usize];
        self.touch(self.xfer_addr);
        // in the "repeat" types the same halfword is read 2/4/8 times
        let rep = match self.xfer_type() { 3 => 2, 4 => 4, 5 => 8, _ => 1 };
        self.read_rep += 1;
        if self.read_rep >= rep {
            self.read_rep = 0;
            self.xfer_addr = (self.xfer_addr + 2) & 0x7_fffe;
        }
        v
    }

    #[inline(always)]
    fn ram_write(&mut self, addr: u32, v: u16) {
        self.ram[((addr >> 1) & 0x3_ffff) as usize] = v;
        self.touch(addr);
    }

    /// Every SPU RAM access goes past the IRQ address check: if a voice, a transfer, a
    /// capture write or the reverb touches that spot, the SPU interrupts the CPU.
    #[inline(always)]
    fn touch(&mut self, addr: u32) {
        // IRQs need SPUCNT bit 15 (SPU on) and bit 6 (IRQ on); once the flag is up it stays
        // up until the game acknowledges it
        if self.ctrl & 0x8040 != 0x8040 || self.irq_flag { return; }
        if (addr & 0x7_fff8) == (self.regs[0x1a4 >> 1] as u32) << 3 {
            self.irq_flag = true;
            self.irq_pending = true;
        }
    }

    // =====================================================================
    // Making sound
    // =====================================================================

    /// Read and decode the 16-byte block a voice is pointing at.
    fn load_block(&mut self, v: &mut Voice) {
        let base = ((v.addr >> 1) & 0x3_fff8) as usize;
        let mut block = [0u8; 16];
        for i in 0..8 {
            let h = self.ram[base + i];
            block[i * 2] = h as u8;
            block[i * 2 + 1] = (h >> 8) as u8;
        }
        // keep the last 3 samples of the previous block: the interpolation needs them
        let (prev, cur) = v.samples.split_at_mut(3);
        prev.copy_from_slice(&cur[25..28]);
        let mut decoded = [0i16; 28];
        decode_adpcm_block(&block, &mut v.old, &mut v.older, &mut decoded);
        cur.copy_from_slice(&decoded);
        v.flags = block[1];
        // "loop start" flag: remember this block as the place to jump back to
        if v.flags & 4 != 0 { v.repeat = (v.addr >> 3) as u16; }
        v.need_block = false;
    }

    /// One voice makes one sample. `mod_in` is the previous voice's output (for pitch
    /// modulation). Returns the sample after the envelope.
    #[inline]
    fn run_voice(&mut self, i: usize, mod_in: i16) -> i16 {
        let mut v = self.voices[i];
        if !v.started { return 0; }
        if v.need_block { self.load_block(&mut v); }
        let idx = (v.counter >> 12) as usize; // which sample in the block (0..27)
        // the chip reads the block header and the halfword holding the current sample
        // every tick, so those reads can set off the SPU interrupt
        if self.ctrl & 0x40 != 0 {
            self.touch(v.addr);
            self.touch((v.addr + 2 + (idx as u32 / 4) * 2) & 0x7_fffe);
        }

        // 1. the raw sample: noise, or the ADPCM sample smoothed by Gaussian interpolation
        let raw = if self.non & (1 << i) != 0 {
            self.noise_level as i16 as i32
        } else {
            let g = ((v.counter >> 4) & 0xff) as usize;
            let s = &v.samples[idx..idx + 4]; // oldest, older, old, new
            ((GAUSS[0x0ff - g] * s[0] as i32) >> 15)
                + ((GAUSS[0x1ff - g] * s[1] as i32) >> 15)
                + ((GAUSS[0x100 + g] * s[2] as i32) >> 15)
                + ((GAUSS[g] * s[3] as i32) >> 15)
        };
        // 2. the ADSR envelope
        let out = ((raw * v.level as i32) >> 15) as i16;
        v.out = out;

        // 3. move forward through the sample by the pitch
        let mut step = v.pitch as u32;
        if self.pmon & (1 << i) != 0 {
            // pitch modulation: the previous voice's loudness bends this voice's pitch
            let factor = mod_in as i32 + 0x8000; // 0 .. 0xFFFF (0.0 .. 2.0)
            step = ((((step as i16) as i32 * factor) >> 15) as u32) & 0xffff;
        }
        step = step.min(0x4000);
        v.counter += step;
        if v.counter >> 12 >= 28 {
            // finished this block: look at its loop flags
            v.counter -= 28 << 12;
            if v.flags & 1 != 0 {
                // "loop end": mark ENDX and jump to the repeat address
                self.endx |= 1 << i;
                v.addr = (v.repeat as u32) << 3;
                if v.flags & 2 == 0 {
                    // ...without "loop repeat": the voice is silenced
                    v.phase = Phase::Release;
                    v.level = 0;
                }
            } else {
                v.addr = (v.addr + 16) & 0x7_fff0;
            }
            v.need_block = true;
        }

        // 4. the envelope moves on one tick
        v.adsr_tick();
        self.voices[i] = v;
        out
    }

    /// The noise generator (shared by every voice in noise mode).
    fn noise_tick(&mut self) {
        let shift = (self.ctrl >> 10) & 0xf;
        let step = ((self.ctrl >> 8) & 3) as i32 + 4;
        self.noise_timer -= step;
        let n = self.noise_level;
        let parity = ((n >> 15) ^ (n >> 12) ^ (n >> 11) ^ (n >> 10) ^ 1) & 1;
        if self.noise_timer < 0 {
            self.noise_level = (n << 1) | parity;
            self.noise_timer += 0x20000 >> shift;
            if self.noise_timer < 0 { self.noise_timer += 0x20000 >> shift; }
        }
    }

    /// Work out one 44.1kHz stereo sample.
    fn generate_sample(&mut self) {
        self.noise_tick();

        // ---- the 24 voices ----
        let (mut dry_l, mut dry_r, mut wet_l, mut wet_r) = (0i32, 0i32, 0i32, 0i32);
        let mut prev = 0i16;
        for i in 0..24 {
            let out = self.run_voice(i, prev);
            prev = out;
            let v = &mut self.voices[i];
            let l = (out as i32 * v.vol_l.level as i32) >> 15;
            let r = (out as i32 * v.vol_r.level as i32) >> 15;
            v.vol_l.tick();
            v.vol_r.tick();
            dry_l += l;
            dry_r += r;
            if self.eon & (1 << i) != 0 { wet_l += l; wet_r += r; }
        }
        let (v1, v3) = (self.voices[1].out, self.voices[3].out);

        // ---- CD audio ----
        let (cd_l, cd_r) = if self.cd_count > 0 {
            let s = self.cd_queue[self.cd_read];
            self.cd_read = (self.cd_read + 1) % CD_QUEUE;
            self.cd_count -= 1;
            s
        } else {
            (0, 0)
        };
        let (mut cdv_l, mut cdv_r) = (0, 0);
        if self.ctrl & 1 != 0 {
            cdv_l = (cd_l as i32 * self.regs[0x1b0 >> 1] as i16 as i32) >> 15;
            cdv_r = (cd_r as i32 * self.regs[0x1b2 >> 1] as i16 as i32) >> 15;
            if self.ctrl & 4 != 0 { wet_l += cdv_l; wet_r += cdv_r; }
        }

        // ---- capture buffers: CD left/right (before volume) and voices 1 and 3 ----
        let p = self.capture_pos << 1;
        let can_irq = self.regs[0x1ac >> 1] & 0xc != 0; // capture IRQs need 0x1F801DAC bit 2 or 3
        for (base, s) in [(0x000, cd_l), (0x400, cd_r), (0x800, v1), (0xc00, v3)] {
            let a = base + p;
            self.ram[(a >> 1) as usize] = s as u16;
            if can_irq { self.touch(a); }
        }
        self.capture_pos = (self.capture_pos + 1) & 0x1ff;

        // ---- reverb ----
        let (rev_l, rev_r) = self.reverb(clamp16(wet_l) as i16, clamp16(wet_r) as i16);

        // ---- final mix ----
        let unmuted = self.ctrl & 0x4000 != 0; // mute doesn't affect CD audio
        let (mut l, mut r) = (cdv_l, cdv_r);
        if unmuted { l += clamp16(dry_l) + rev_l; r += clamp16(dry_r) + rev_r; }
        let l = clamp16((clamp16(l) * self.main_l.level as i32) >> 15) as i16;
        let r = clamp16((clamp16(r) * self.main_r.level as i32) >> 15) as i16;
        self.main_l.tick();
        self.main_r.tick();

        if self.out.len() + 2 > MAX_OUT {
            // nobody is taking the samples: throw away the oldest half
            self.out.drain(..MAX_OUT / 2);
        }
        self.out.push(l);
        self.out.push(r);
        if let Some(w) = &mut self.wav { w.push(l, r); }
    }

    // =====================================================================
    // Reverb (echo), worked out inside SPU RAM
    // =====================================================================

    /// Halfword index of a spot in the reverb work area, `rel` bytes from the current position.
    /// The work area goes from mBASE to the end of SPU RAM and wraps around.
    #[inline(always)]
    fn rev_index(&self, rel: i32) -> usize {
        let base = (self.rv_base()) as i64;
        let size = 0x8_0000 - base;
        let off = (self.reverb_addr as i64 - base + rel as i64).rem_euclid(size);
        (((base + off) >> 1) & 0x3_ffff) as usize
    }
    #[inline(always)]
    fn rv_base(&self) -> u32 { (self.regs[0x1a2 >> 1] as u32) << 3 }

    #[inline(always)]
    fn rev_read(&mut self, rel: i32) -> i32 {
        let i = self.rev_index(rel);
        self.touch((i as u32) << 1);
        self.ram[i] as i16 as i32
    }
    /// Writes only happen when reverb is switched on (SPUCNT bit 7); otherwise it's a read.
    #[inline(always)]
    fn rev_write(&mut self, rel: i32, v: i32) {
        let i = self.rev_index(rel);
        self.touch((i as u32) << 1);
        if self.ctrl & 0x80 != 0 { self.ram[i] = clamp16(v) as u16; }
    }

    /// Feed one sample pair into the reverb and get one pair out (both at 44.1kHz).
    /// Inside, the reverb runs at 22.05kHz: it does the left side on one tick and the right
    /// side on the next.
    fn reverb(&mut self, in_l: i16, in_r: i16) -> (i32, i32) {
        self.rev_pos = (self.rev_pos + 1) & 63;
        let pos = self.rev_pos;
        self.rev_in[0][pos] = in_l;
        self.rev_in[1][pos] = in_r;

        let side = self.rev_right as usize;
        // slow the input down to 22.05kHz with the FIR filter
        let input = clamp16(fir(&self.rev_in[side], pos) >> 15);
        let result = self.reverb_side(side, input);
        // speed the output back up: one side gets the new value, the other a 0 ("zero stuffing")
        self.rev_out[side][pos] = result as i16;
        self.rev_out[side ^ 1][pos] = 0;
        if self.rev_right {
            // both sides done: move one halfword forward through the work area
            let base = self.rv_base();
            self.reverb_addr = ((self.reverb_addr + 2) & 0x7_fffe).max(base);
        }
        self.rev_right = !self.rev_right;
        // the zero-stuffed output has half the loudness, so this divides by 0x4000, not 0x8000
        let l = clamp16(fir(&self.rev_out[0], pos) >> 14);
        let r = clamp16(fir(&self.rev_out[1], pos) >> 14);
        (l, r)
    }

    /// The psx-spx reverb formula for one side (0 = left, 1 = right).
    fn reverb_side(&mut self, s: usize, input: i32) -> i32 {
        let r = |me: &Self, n: usize| me.rv(n) as i16 as i32; // a volume register
        let a = |me: &Self, n: usize| (me.rv(n) as i32) << 3; // an address register, in bytes
        let mul = |x: i32, vol: i32| ((x as i64 * vol as i64) >> 15) as i32;

        let (v_iir, v_wall) = (r(self, 2), r(self, 7));
        let (v_apf1, v_apf2) = (r(self, 8), r(self, 9));
        let lin = mul(input, r(self, 30 + s)); // vLIN / vRIN

        let m_same = a(self, 10 + s);
        let d_same = a(self, 16 + s);
        let m_diff = a(self, 18 + s);
        let d_diff = a(self, 25 - s); // the OTHER side's dDIFF (left uses dRDIFF)
        let m_apf1 = a(self, 26 + s);
        let m_apf2 = a(self, 28 + s);
        let (d_apf1, d_apf2) = (a(self, 0), a(self, 1));

        // same-side reflection
        let dsame = self.rev_read(d_same);
        let same_prev = self.rev_read(m_same - 2);
        let ddiff = self.rev_read(d_diff);
        self.rev_write(m_same, mul(lin + mul(dsame, v_wall) - same_prev, v_iir) + same_prev);
        // different-side reflection
        let diff_prev = self.rev_read(m_diff - 2);
        let comb1 = self.rev_read(a(self, 12 + s));
        self.rev_write(m_diff, mul(lin + mul(ddiff, v_wall) - diff_prev, v_iir) + diff_prev);
        // early echo (comb filter)
        let comb2 = self.rev_read(a(self, 14 + s));
        let comb3 = self.rev_read(a(self, 20 + s));
        let comb4 = self.rev_read(a(self, 22 + s));
        let mut out = mul(comb1, r(self, 3)) + mul(comb2, r(self, 4)) + mul(comb3, r(self, 5)) + mul(comb4, r(self, 6));
        // late reverb: two all-pass filters
        let apf1 = self.rev_read(m_apf1 - d_apf1);
        let apf2 = self.rev_read(m_apf2 - d_apf2);
        out = clamp16(out - mul(v_apf1, apf1));
        self.rev_write(m_apf1, out);
        out = clamp16(mul(out, v_apf1) + apf1);
        out = clamp16(out - mul(v_apf2, apf2));
        self.rev_write(m_apf2, out);
        out = clamp16(mul(out, v_apf2) + apf2);
        // output volume (vLOUT / vROUT)
        mul(out, self.regs[(0x184 >> 1) + s] as i16 as i32)
    }
}

/// Run the 39-step reverb resampling filter over the most recent samples of a ring buffer
/// (`pos` = the newest). Only every other number in the filter is non-zero (plus the middle
/// one), so we skip the zeros.
#[inline(always)]
fn fir(ring: &[i16; 64], pos: usize) -> i32 {
    let mut sum = 0i32;
    let mut k = 0;
    while k < 39 {
        sum += REVERB_FIR[k] * ring[(pos.wrapping_sub(k)) & 63] as i32;
        k += 2;
    }
    sum + REVERB_FIR[19] * ring[(pos.wrapping_sub(19)) & 63] as i32
}


// ---------------- save states (see state.rs: every field is listed, saved or skipped) ----------------
crate::snap_enum!(Phase { Attack, Decay, Sustain, Release, Off });
crate::snap!(Sweep { reg, level, counter });
crate::snap!(Voice { vol_l, vol_r, pitch, start, adsr_lo, adsr_hi, repeat, level, phase, env_counter, addr,
    counter, samples, old, older, flags, need_block, started, out });
crate::snap_list!(Voice; [Voice; 24]);
crate::snap!(Spu { ram, voices, regs, main_l, main_r, ctrl, pmon, non, eon, endx, xfer_addr, fifo, fifo_len, busy,
    read_rep, irq_flag, irq_pending, noise_level, noise_timer, capture_pos, reverb_addr, rev_in, rev_out, rev_pos,
    rev_right, cd_queue, cd_read, cd_count, cycles }
    // sound already made for the speakers, and the debug .wav file
    skip { out, wav });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gauss_table_matches_psx_spx() {
        assert_eq!(GAUSS.len(), 512);
        assert_eq!(GAUSS[0], -1);
        assert_eq!(GAUSS[0x100], 0x1307);
        assert_eq!(GAUSS[0x1ff], 0x59b3);
        // each set of 4 weights used together adds up to 0x7F7F..0x7F81 (psx-spx says so)
        for i in 0..256 {
            let s = GAUSS[i] + GAUSS[0xff - i] + GAUSS[0x100 + i] + GAUSS[0x1ff - i];
            assert!((0x7f7f..=0x7f81).contains(&s), "i={i:#x} sum={s:#x}");
        }
        // the bell curve rises from the start to the end
        for i in 1..512 { assert!(GAUSS[i] >= GAUSS[i - 1]); }
    }

    #[test]
    fn fir_coefficients_add_to_one() {
        assert_eq!(REVERB_FIR.iter().sum::<i32>(), 0x7ffe);
        let mut ring = [0i16; 64];
        for x in ring.iter_mut() { *x = 1000; }
        assert_eq!(fir(&ring, 10) >> 15, 999); // a steady signal passes through (almost) unchanged
    }

    #[test]
    fn adpcm_filter0_and_shift() {
        // filter 0, shift 0: nibble 7 -> 0x7000, nibble 8 (-8) -> -0x8000, nibble 1 -> 0x1000
        let mut b = [0u8; 16];
        b[0] = 0x00;
        b[2] = 0x87; // samples 0 = 7, 1 = -8
        b[3] = 0x01; // sample 2 = 1, sample 3 = 0
        let (mut o, mut oo) = (0, 0);
        let mut out = [0; 28];
        decode_adpcm_block(&b, &mut o, &mut oo, &mut out);
        assert_eq!(&out[..4], &[0x7000, -0x8000, 0x1000, 0]);
        // shift 4: everything 16x quieter
        b[0] = 0x04;
        decode_adpcm_block(&b, &mut o, &mut oo, &mut out);
        assert_eq!(&out[..3], &[0x0700, -0x0800, 0x0100]);
        // shifts 13..15 act like 9
        b[0] = 0x0d;
        decode_adpcm_block(&b, &mut o, &mut oo, &mut out);
        assert_eq!(out[0], 0x7000 >> 9);
    }

    #[test]
    fn adpcm_filters_use_previous_samples() {
        // filter 1 (60/64 of the last sample), all nibbles zero: the sound slowly fades
        let mut b = [0u8; 16];
        b[0] = 0x10;
        let (mut old, mut older) = (1000i16, 0i16);
        let mut out = [0; 28];
        decode_adpcm_block(&b, &mut old, &mut older, &mut out);
        assert_eq!(out[0], ((1000 * 60 + 32) >> 6) as i16); // 938
        assert_eq!(out[1], ((938 * 60 + 32) >> 6) as i16);
        // filter 2: 115/64 * old - 52/64 * older
        b[0] = 0x20;
        let (mut old, mut older) = (1000i16, 500i16);
        decode_adpcm_block(&b, &mut old, &mut older, &mut out);
        assert_eq!(out[0], ((1000 * 115 - 500 * 52 + 32) >> 6) as i16);
        // filter 4 with a big guess saturates instead of wrapping around
        b[0] = 0x40;
        b[2] = 0x07;
        let (mut old, mut older) = (0x7fffi16, 0i16);
        decode_adpcm_block(&b, &mut old, &mut older, &mut out);
        assert_eq!(out[0], 0x7fff);
        // filter values 5-7 don't exist; they behave like filter 4 here
        b[0] = 0x70;
        let (mut o2, mut oo2) = (100i16, 50i16);
        let mut out2 = [0; 28];
        b[2] = 0;
        decode_adpcm_block(&b, &mut o2, &mut oo2, &mut out2);
        assert_eq!(out2[0], ((100 * 122 - 50 * 60 + 32) >> 6) as i16);
    }

    fn run_env(start: i16, r: EnvRate, ticks: usize) -> Vec<i16> {
        let (mut l, mut c) = (start, 0u32);
        (0..ticks).map(|_| { envelope_tick(&mut l, &mut c, r); l }).collect()
    }

    #[test]
    fn adsr_linear_attack() {
        // shift 0, step 0 (+7): +7 << 11 = 0x3800 per tick
        let r = EnvRate { exponential: false, decreasing: false, negative: false, shift: 0, step: 0, frozen: false };
        assert_eq!(run_env(0, r, 4), vec![0x3800, 0x7000, 0x7fff, 0x7fff]);
        // shift 13, step 3 (+4): steps of 4, but only every 4th tick (0x8000 >> 2 per tick)
        let r = EnvRate { shift: 13, step: 3, ..r };
        assert_eq!(run_env(0, r, 8), vec![0, 0, 0, 4, 4, 4, 4, 8]);
    }

    #[test]
    fn adsr_exponential_decrease() {
        // shift 11, step -8: each step is -8 * level / 0x8000
        let r = EnvRate { exponential: true, decreasing: true, negative: false, shift: 11, step: 0, frozen: false };
        let v = run_env(0x7fff, r, 3);
        assert_eq!(v[0], 0x7fff - 8); // (-8 * 0x7fff) >> 15 = -8
        // it always reaches exactly 0 (the step rounds down to at least -1)
        let v = run_env(0x7fff, EnvRate { shift: 0, ..r }, 2000);
        assert_eq!(*v.last().unwrap(), 0);
        assert!(v.windows(2).all(|w| w[1] <= w[0]));
    }

    #[test]
    fn adsr_exponential_attack_slows_above_6000() {
        let r = EnvRate { exponential: true, decreasing: false, negative: false, shift: 0, step: 0, frozen: false };
        assert_eq!(run_env(0x6001, r, 1), vec![0x6001 + (0x3800 >> 2)]);
        assert_eq!(run_env(0x3000, r, 1), vec![0x3000 + 0x3800]);
    }

    #[test]
    fn adsr_slow_rates() {
        // rate 0x7F (shift 31, step 3) never moves at all
        let r = EnvRate { exponential: false, decreasing: false, negative: false, shift: 31, step: 3, frozen: true };
        assert!(run_env(100, r, 100_000).iter().all(|&x| x == 100));
        // psx-spx: rate 0x76 behaves like 0x6A (every shift above 26 waits 0x8000 ticks)
        let a = EnvRate { shift: 29, step: 2, frozen: false, ..r };
        let b = EnvRate { shift: 26, step: 2, frozen: false, ..r };
        assert_eq!(run_env(0, a, 0x10001), run_env(0, b, 0x10001));
        assert_eq!(run_env(0, a, 0x8000).last(), Some(&5));
    }

    #[test]
    fn adsr_full_envelope() {
        let mut v = Voice::default();
        v.adsr_lo = (8 << 4) | 8; // fastest linear attack, decay shift 8, sustain level 8
        v.adsr_hi = (1 << 14) | (20 << 8) | 0x0005; // sustain: slow linear decrease; release shift 5
        v.key_on();
        let mut phases = vec![];
        for _ in 0..20_000 {
            v.adsr_tick();
            if phases.last() != Some(&v.phase) { phases.push(v.phase); }
        }
        assert_eq!(phases, vec![Phase::Attack, Phase::Decay, Phase::Sustain]);
        assert!(v.level as i32 <= 9 << 11);
        v.key_off();
        for _ in 0..20_000 { v.adsr_tick(); }
        assert_eq!(v.phase, Phase::Off);
        assert_eq!(v.level, 0);
    }

    #[test]
    fn sweep_volume() {
        let mut s = Sweep::default();
        s.write(0x3fff);
        s.tick();
        assert_eq!(s.level, 0x7ffe);
        s.write(0x4000); // bit 14 set without bit 15 = negative volume
        s.tick();
        assert_eq!(s.level, -0x8000);
        // sweep: linear increase, shift 0 step 0 -> reaches 0x7FFF fast
        s.write(0x0000);
        s.tick();
        s.write(0x8000);
        for _ in 0..4 { s.tick(); }
        assert_eq!(s.level, 0x7fff);
        // linear decrease back to 0
        s.write(0x8000 | 0x2000);
        for _ in 0..4 { s.tick(); }
        assert_eq!(s.level, 0);
    }

    /// Put a little sample in SPU RAM, play it, and check what comes out.
    #[test]
    fn voice_plays_and_loops() {
        let mut spu = Spu::new();
        spu.wav = None;
        spu.write16(0x1f801daa, 0xc000); // SPU on, unmuted
        spu.write16(0x1f801d80, 0x3fff); // main volume
        spu.write16(0x1f801d82, 0x3fff);
        // a block at 0x1000: filter 0 shift 0, all nibbles 4 (=0x4000), flags: loop start+end+repeat
        let base = 0x1000 / 2;
        spu.ram[base] = 0x0700; // shift 0, filter 0, flags 7
        for i in 1..8 { spu.ram[base + i] = 0x4444; }
        let v = 0x1f801c00 + 16 * 2; // voice 2
        spu.write16(v, 0x3fff);
        spu.write16(v + 2, 0x3fff);
        spu.write16(v + 4, 0x1000); // normal speed
        spu.write16(v + 6, 0x1000 / 8);
        spu.write16(v + 8, 0x000f); // instant attack, sustain level 15 (=max)
        spu.write16(v + 10, 0xc000 | (31 << 8) | (3 << 6)); // sustain never changes
        spu.write16(0x1f801d88, 1 << 2); // key on
        spu.tick(768 * 200);
        let out = spu.take_samples();
        assert_eq!(out.len(), 400);
        // after the envelope is up, a steady 0x4000 sample comes out at about half volume
        let l = out[398] as i32;
        assert!((0x1f00..0x2100).contains(&l), "{l:#x}");
        assert_eq!(out[398], out[399]);
        // it hit the loop end, so ENDX is set
        assert_eq!(spu.read(0x1f801d9c, 2) & 4, 4);
        // and it keeps playing (loop repeat)
        assert!(spu.voices[2].level > 0);
    }

    #[test]
    fn irq_on_voice_read_and_transfer() {
        let mut spu = Spu::new();
        spu.wav = None;
        spu.write16(0x1f801daa, 0xc040); // on, IRQ enabled
        spu.write16(0x1f801da4, 0x2000 / 8);
        // a transfer writing over the IRQ address sets the flag
        spu.write16(0x1f801da6, 0x1ff8 / 8);
        for _ in 0..8 { spu.write16(0x1f801da8, 0); }
        spu.write16(0x1f801daa, 0xc040 | (1 << 4)); // manual write
        assert!(spu.irq_flag);
        assert!(spu.tick(1));
        assert_ne!(spu.read(0x1f801dae, 2) & 0x40, 0);
        // acknowledge
        spu.write16(0x1f801daa, 0xc000);
        assert_eq!(spu.read(0x1f801dae, 2) & 0x40, 0);
        // a voice reading the block sets it again
        spu.write16(0x1f801daa, 0xc040);
        spu.ram[0x2000 / 2] = 0x0300;
        spu.write16(0x1f801c06, 0x2000 / 8);
        spu.write16(0x1f801c04, 0x1000);
        spu.write16(0x1f801d88, 1);
        assert!(spu.tick(768));
    }

    #[test]
    fn transfers_round_trip() {
        let mut spu = Spu::new();
        spu.wav = None;
        spu.write16(0x1f801dac, 4);
        spu.write16(0x1f801daa, 0xc000 | (2 << 4));
        spu.write16(0x1f801da6, 0x1000 / 8);
        for i in 0..16u32 { spu.dma_write(i * 0x0101_0101); }
        spu.write16(0x1f801daa, 0xc000 | (3 << 4));
        spu.write16(0x1f801da6, 0x1000 / 8);
        for i in 0..16u32 { assert_eq!(spu.dma_read(), i * 0x0101_0101); }
        // SPUSTAT copies SPUCNT's low 6 bits
        assert_eq!(spu.read(0x1f801dae, 2) & 0x3f, 0x30);
        // manual write with "rep2" type: A,B,C,D -> A,A,C,C
        spu.write16(0x1f801dac, 3 << 1);
        spu.write16(0x1f801daa, 0xc000);
        spu.write16(0x1f801da6, 0x2000 / 8);
        for v in [1, 2, 3, 4] { spu.write16(0x1f801da8, v); }
        spu.write16(0x1f801daa, 0xc000 | (1 << 4));
        assert_eq!(&spu.ram[0x1000..0x1004], &[1, 1, 3, 3]);
    }

    #[test]
    fn reverb_echoes_and_stays_stable() {
        let mut spu = Spu::new();
        spu.wav = None;
        // the "Room" preset from psx-spx
        let room: [u16; 32] = [
            0x007D, 0x005B, 0x6D80, 0x54B8, 0xBED0, 0x0000, 0x0000, 0xBA80,
            0x5800, 0x5300, 0x04D6, 0x0333, 0x03F0, 0x0227, 0x0374, 0x01EF,
            0x0334, 0x01B5, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x0000,
            0x0000, 0x0000, 0x01B4, 0x0136, 0x00B8, 0x005C, 0x8000, 0x8000,
        ];
        for (i, &v) in room.iter().enumerate() { spu.write16(0x1f801dc0 + 2 * i as u32, v); }
        spu.write16(0x1f801da2, ((0x80000 - 0x26c0) / 8) as u16);
        spu.write16(0x1f801d84, 0x3000);
        spu.write16(0x1f801d86, 0x3000);
        spu.write16(0x1f801daa, 0xc080); // on, unmuted, reverb on
        let mut energy_late = 0i64;
        let mut peak = 0i32;
        for t in 0..44100 {
            // a short loud click at the start, then silence
            let x = if t < 8 { 0x7000 } else { 0 };
            let (l, r) = spu.reverb(x, x);
            peak = peak.max(l.abs()).max(r.abs());
            if (2000..20000).contains(&t) { energy_late += (l as i64).pow(2) + (r as i64).pow(2); }
        }
        // something echoes back after the click...
        assert!(energy_late > 0, "no echo");
        assert!(peak < 0x8000);
        // ...and it dies away instead of blowing up
        let mut tail = 0i32;
        for _ in 0..44100 * 4 { let (l, r) = spu.reverb(0, 0); tail = tail.max(l.abs()).max(r.abs()); }
        assert!(tail < 64, "reverb didn't fade: {tail}");
        // with reverb writes off, the work area isn't changed
        spu.write16(0x1f801daa, 0xc000);
        let before = spu.ram.clone();
        for _ in 0..1000 { spu.reverb(0x4000, 0x4000); }
        assert!(before == spu.ram);
    }

    #[test]
    fn cd_audio_mixes_and_is_captured() {
        let mut spu = Spu::new();
        spu.wav = None;
        spu.write16(0x1f801daa, 0x0001); // SPU "off" and muted: CD audio still plays
        spu.write16(0x1f801d80, 0x3fff);
        spu.write16(0x1f801d82, 0x3fff);
        spu.write16(0x1f801db0, 0x7fff);
        spu.write16(0x1f801db2, 0x7fff);
        for _ in 0..4 { spu.push_cd_audio(0x2000, -0x2000); }
        spu.tick(768 * 4);
        let out = spu.take_samples();
        assert!(out[6] > 0x0f00 && out[7] < -0x0f00, "{out:?}");
        assert_eq!(spu.ram[0], 0x2000);
        assert_eq!(spu.ram[0x200], (-0x2000i16) as u16);
    }
}
