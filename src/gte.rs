//! The GTE ("Geometry Transformation Engine"): the PS1's 3D math helper chip.
//!
//! The CPU can't do 3D math fast on its own, so Sony bolted this onto it as
//! "coprocessor 2". A game loads numbers into the GTE's registers (points, a rotation
//! matrix, light colors...), runs one command, and reads back the answer. For example
//! RTPS takes one 3D point and gives back where it lands on the screen.
//!
//! Everything here is fixed-point math (whole numbers that pretend to have a fraction
//! part), because the PS1 has no floating point at all. "1.0" is usually written as
//! 0x1000 (4096), so "x >> 12" means "divide by 4096".
//!
//! The answers must match a real PS1 bit-for-bit, including all the weird clamping and
//! error flags, because games depend on them. This file follows the "GTE" chapter of
//! the nocash PlayStation Specifications (psx-spx).
//!
//! On top of that, PSXP "exceeds the hardware": RTPS/RTPT also save an exact (floating
//! point) screen position next to the rounded one. See `precise_sxy` below.

/// Reciprocal table used by the GTE's divider (the "UNR" table, 257 entries).
/// Entry i is a first guess for 1/x where x = 1.0 + i/256. It's built with the same
/// formula the hardware's ROM was made from, right when the program is compiled.
pub const UNR_TABLE: [u8; 257] = make_unr_table();

const fn make_unr_table() -> [u8; 257] {
    let mut table = [0u8; 257];
    let mut i = 0;
    while i < 257 {
        let v = (0x40000 / (i as i32 + 0x100) + 1) / 2 - 0x101;
        table[i] = if v < 0 { 0 } else { v as u8 };
        i += 1;
    }
    table
}

/// The GTE's divider: works out roughly (h / sz3) as a 16.16 fixed-point number
/// (so 1.0 comes back as 0x10000), exactly the way the hardware does it.
///
/// It doesn't really divide. It looks up a first guess of 1/sz3 in `UNR_TABLE`, then
/// improves the guess with one step of "Newton-Raphson" (a trick that roughly doubles
/// how many digits of the guess are right), then multiplies by h. The answer is
/// sometimes off by one from a true division, and games' graphics depend on matching
/// that, so we copy it exactly.
///
/// Only call this when `h < sz3 * 2` (otherwise the answer is too big and the GTE gives
/// up with 0x1FFFF and an error flag; `rtp` handles that case).
pub fn unr_divide(h: u16, sz3: u16) -> u32 {
    // slide both numbers left until sz3's top bit is set, so it's 0x8000..0xFFFF
    let shift = sz3.leading_zeros();
    let n = (h as u64) << shift;
    let d = (sz3 as u64) << shift;
    // first guess for 1/d from the table (u = 0x101..0x200)
    let u = UNR_TABLE[((d - 0x7fc0) >> 7) as usize] as u64 + 0x101;
    // one Newton-Raphson step makes the guess much more accurate
    let d = (0x200_0080 - d * u) >> 8;
    let d = (0x80 + d * u) >> 8;
    // multiply by h (and round), and never return more than 0x1FFFF
    (((n * d) + 0x8000) >> 16).min(0x1ffff) as u32
}

// FLAG register bits (the GTE's "something got clamped / overflowed" report).
const FLAG_IR0: u32 = 1 << 12; // IR0 clamped to 0..0x1000
const FLAG_SY2: u32 = 1 << 13; // screen Y clamped to -0x400..0x3FF
const FLAG_SX2: u32 = 1 << 14; // screen X clamped
const FLAG_MAC0_NEG: u32 = 1 << 15; // MAC0 went below -2^31
const FLAG_MAC0_POS: u32 = 1 << 16; // MAC0 went above 2^31-1
const FLAG_DIV: u32 = 1 << 17; // divide overflow (point too close / behind the camera)
const FLAG_SZ3_OTZ: u32 = 1 << 18; // SZ3 or OTZ clamped to 0..0xFFFF
// bits 19..21: color FIFO B/G/R clamped to 0..255
// bits 22..24: IR3/IR2/IR1 clamped
// bits 25..27: MAC3/MAC2/MAC1 went below -2^43
// bits 28..30: MAC3/MAC2/MAC1 went above 2^43-1
/// Which flags count as a real "error" for the summary bit 31.
const FLAG_ERROR_MASK: u32 = 0x7f87_e000;

/// A 3x3 matrix of 1.3.12 fixed-point numbers (0x1000 = 1.0).
pub type Matrix = [[i16; 3]; 3];

/// Everything the GTE remembers. All plain fields, so save states can just copy it.
#[derive(Clone, Debug, Default)]
pub struct Gte {
    // ---------- data registers (cop2r0..31) ----------
    /// The three input points V0, V1, V2 as [x, y, z].
    pub v: [[i16; 3]; 3],
    /// Input color R, G, B plus a "code" byte that gets copied to the output colors.
    pub rgbc: [u8; 4],
    /// Ordering-table Z: the average depth AVSZ3/AVSZ4 work out (for sorting polygons).
    pub otz: u16,
    /// IR0..IR3: 16-bit "intermediate" results. IR0 is the depth-cue (fog) amount.
    pub ir: [i16; 4],
    /// Screen X/Y FIFO: the last three projected points. Index 2 is the newest.
    pub sxy: [[i16; 2]; 3],
    /// Screen Z FIFO: the last four depths. Index 3 is the newest.
    pub sz: [u16; 4],
    /// Color FIFO: the last three output colors [r, g, b, code]. Index 2 is the newest.
    pub rgb: [[u8; 4]; 3],
    /// "Prohibited" register 23. Does nothing, but holds whatever you write to it.
    pub res1: u32,
    /// MAC0..MAC3: 32-bit results ("multiply-accumulate").
    pub mac: [i32; 4],
    /// Leading-zero counter input. LZCR (register 31) counts its leading 0s (or 1s).
    pub lzcs: u32,

    // ---------- control registers (cop2r32..63) ----------
    /// Rotation matrix (turns points to face the camera).
    pub rt: Matrix,
    /// Translation vector (moves points relative to the camera).
    pub tr: [i32; 3],
    /// Light direction matrix (one row per light, up to 3 lights).
    pub llm: Matrix,
    /// Background (ambient) light color.
    pub bk: [i32; 3],
    /// Light color matrix (one column per light).
    pub lcm: Matrix,
    /// Far color: the fog color that depth cueing fades towards.
    pub fc: [i32; 3],
    /// Screen offset (where 0,0 lands on screen), 16.16 fixed point.
    pub ofx: i32,
    pub ofy: i32,
    /// Projection plane distance (how "zoomed in" the camera is).
    pub h: u16,
    /// Depth cueing coefficients: IR0 = DQA * (H / z) + DQB.
    pub dqa: i16,
    pub dqb: i32,
    /// Average-Z scale factors for AVSZ3 and AVSZ4.
    pub zsf3: i16,
    pub zsf4: i16,
    /// Error flags from the last command (bits 12..30; bit 31 is worked out on read).
    pub flag: u32,

    // ---------- current command settings ----------
    /// Shift amount: 12 if the command's "sf" bit is set, otherwise 0.
    sf: u32,
    /// "lm" bit: clamp IR1..3 at 0 instead of -0x8000 (no negative colors).
    lm: bool,

    // ---------- PSXP extra: better than the real hardware ----------
    /// Exact screen positions that go with the SXY FIFO: (x, y, z) per entry,
    /// index 2 is the newest, and it shifts exactly when the SXY FIFO shifts.
    ///
    /// The real PS1 rounds every projected point to a whole pixel (and its divider is
    /// only roughly right), which makes polygons jitter ("wobble") as things move. When
    /// PSXP draws at 4K that would look awful, so RTPS/RTPT also work out the point with
    /// floating point math and no rounding, and keep it here. x and y are in the same
    /// pixel units as SX/SY (the integer SX is basically floor(x)); z is the depth in
    /// the same units as SZ. A GPU renderer can use these instead of the integer ones.
    ///
    /// Games never see these: they don't change any integer result. If a point gets
    /// clamped (off screen, too close to the camera...) or a game writes SXY registers
    /// itself, the entry just holds the integer values, so it's always safe to use.
    pub precise_sxy: [(f32, f32, f32); 3],
}

impl Gte {
    pub fn new() -> Self {
        Self::default()
    }

    // =====================================================================
    // Reading and writing registers (MFC2/MTC2/CFC2/CTC2/LWC2/SWC2)
    // =====================================================================

    /// Read a data register (what MFC2 and SWC2 see).
    pub fn read_data(&self, reg: u32) -> u32 {
        match reg & 31 {
            // VXY: x in the low half, y in the high half
            r @ (0 | 2 | 4) => pack(self.v[r as usize / 2][0], self.v[r as usize / 2][1]),
            // VZ, IR: 16-bit signed numbers, so the top half copies the sign bit
            r @ (1 | 3 | 5) => self.v[r as usize / 2][2] as i32 as u32,
            6 => u32::from_le_bytes(self.rgbc),
            7 => self.otz as u32, // unsigned, so the top half is 0
            r @ 8..=11 => self.ir[r as usize - 8] as i32 as u32,
            r @ 12..=14 => pack(self.sxy[r as usize - 12][0], self.sxy[r as usize - 12][1]),
            15 => pack(self.sxy[2][0], self.sxy[2][1]), // SXYP reads as SXY2
            r @ 16..=19 => self.sz[r as usize - 16] as u32,
            r @ 20..=22 => u32::from_le_bytes(self.rgb[r as usize - 20]),
            23 => self.res1,
            r @ 24..=27 => self.mac[r as usize - 24] as u32,
            28 | 29 => self.orgb(), // IRGB reads back as ORGB
            30 => self.lzcs,
            _ => self.lzcr(),
        }
    }

    /// Write a data register (what MTC2 and LWC2 do).
    pub fn write_data(&mut self, reg: u32, v: u32) {
        match reg & 31 {
            r @ (0 | 2 | 4) => {
                let p = &mut self.v[r as usize / 2];
                p[0] = v as i16;
                p[1] = (v >> 16) as i16;
            }
            r @ (1 | 3 | 5) => self.v[r as usize / 2][2] = v as i16,
            6 => self.rgbc = v.to_le_bytes(),
            7 => self.otz = v as u16,
            r @ 8..=11 => self.ir[r as usize - 8] = v as i16,
            r @ 12..=14 => {
                let i = r as usize - 12;
                self.sxy[i] = [v as i16, (v >> 16) as i16];
                self.sync_precise(i);
            }
            15 => {
                // writing SXYP pushes a new point onto the FIFO, like RTPS does
                self.push_sxy(v as i16, (v >> 16) as i16);
                self.sync_precise(2);
            }
            r @ 16..=19 => self.sz[r as usize - 16] = v as u16,
            r @ 20..=22 => self.rgb[r as usize - 20] = v.to_le_bytes(),
            23 => self.res1 = v,
            r @ 24..=27 => self.mac[r as usize - 24] = v as i32,
            28 => {
                // IRGB: a 15-bit color (5 bits each) that gets spread into IR1..IR3
                self.ir[1] = ((v & 0x1f) << 7) as i16;
                self.ir[2] = (((v >> 5) & 0x1f) << 7) as i16;
                self.ir[3] = (((v >> 10) & 0x1f) << 7) as i16;
            }
            29 => {} // ORGB is read-only
            30 => self.lzcs = v,
            _ => {} // LZCR is read-only
        }
    }

    /// Read a control register (what CFC2 sees).
    pub fn read_ctrl(&self, reg: u32) -> u32 {
        match reg & 31 {
            r @ 0..=4 => read_matrix(&self.rt, r),
            r @ 5..=7 => self.tr[r as usize - 5] as u32,
            r @ 8..=12 => read_matrix(&self.llm, r - 8),
            r @ 13..=15 => self.bk[r as usize - 13] as u32,
            r @ 16..=20 => read_matrix(&self.lcm, r - 16),
            r @ 21..=23 => self.fc[r as usize - 21] as u32,
            24 => self.ofx as u32,
            25 => self.ofy as u32,
            // hardware bug: H is unsigned, but reads back as if it were signed
            26 => self.h as i16 as i32 as u32,
            27 => self.dqa as i32 as u32,
            28 => self.dqb as u32,
            29 => self.zsf3 as i32 as u32,
            30 => self.zsf4 as i32 as u32,
            _ => {
                // bit 31 is "any error happened", worked out from the other bits
                let error = (self.flag & FLAG_ERROR_MASK != 0) as u32;
                self.flag | (error << 31)
            }
        }
    }

    /// Write a control register (what CTC2 does).
    pub fn write_ctrl(&mut self, reg: u32, v: u32) {
        match reg & 31 {
            r @ 0..=4 => write_matrix(&mut self.rt, r, v),
            r @ 5..=7 => self.tr[r as usize - 5] = v as i32,
            r @ 8..=12 => write_matrix(&mut self.llm, r - 8, v),
            r @ 13..=15 => self.bk[r as usize - 13] = v as i32,
            r @ 16..=20 => write_matrix(&mut self.lcm, r - 16, v),
            r @ 21..=23 => self.fc[r as usize - 21] = v as i32,
            24 => self.ofx = v as i32,
            25 => self.ofy = v as i32,
            26 => self.h = v as u16,
            27 => self.dqa = v as i16,
            28 => self.dqb = v as i32,
            29 => self.zsf3 = v as i16,
            30 => self.zsf4 = v as i16,
            _ => self.flag = v & 0x7fff_f000, // only bits 12..30 can be written
        }
    }

    /// ORGB: IR1..IR3 squished back down into a 15-bit color (each part 0..31).
    fn orgb(&self) -> u32 {
        let c = |i: usize| ((self.ir[i] >> 7).clamp(0, 0x1f)) as u32;
        c(1) | (c(2) << 5) | (c(3) << 10)
    }

    /// LZCR: how many bits at the top of LZCS are the same as its very top bit.
    fn lzcr(&self) -> u32 {
        if (self.lzcs as i32) < 0 { self.lzcs.leading_ones() } else { self.lzcs.leading_zeros() }
    }

    // =====================================================================
    // Commands
    // =====================================================================

    /// Run a GTE command (a COP2 instruction with bit 25 set).
    ///
    /// Instruction bits: 0-5 which command, 10 "lm", 13-14 MVMVA translation vector,
    /// 15-16 MVMVA multiply vector, 17-18 MVMVA matrix, 19 "sf".
    pub fn command(&mut self, ins: u32) {
        self.sf = if ins & (1 << 19) != 0 { 12 } else { 0 };
        self.lm = ins & (1 << 10) != 0;
        let op = ins & 0x3f;
        // every real command starts by clearing the error flags
        if !matches!(
            op,
            0x01 | 0x06 | 0x0c | 0x10 | 0x11 | 0x12 | 0x13 | 0x14 | 0x16 | 0x1b | 0x1c | 0x1e | 0x20
                | 0x28 | 0x29 | 0x2a | 0x2d | 0x2e | 0x30 | 0x3d | 0x3e | 0x3f
        ) {
            return; // not a known command: do nothing
        }
        self.flag = 0;
        match op {
            0x01 => self.rtp(0, true), // RTPS: project one point
            0x30 => {
                // RTPT: project three points (depth cue only for the last one)
                self.rtp(0, false);
                self.rtp(1, false);
                self.rtp(2, true);
            }
            0x06 => self.nclip(),
            0x0c => self.op(),
            0x10 => {
                // DPCS: fade the input color towards the far (fog) color by IR0
                let m = self.rgbc_shifted();
                self.interpolate(m);
                self.finish_color();
            }
            0x2a => {
                // DPCT: DPCS on the 3 colors in the color FIFO (always takes the oldest)
                for _ in 0..3 {
                    let c = self.rgb[0];
                    let m = [(c[0] as i64) << 16, (c[1] as i64) << 16, (c[2] as i64) << 16];
                    self.interpolate(m);
                    self.finish_color();
                }
            }
            0x11 => {
                // INTPL: like DPCS, but starts from IR1..IR3 instead of a color
                let m = [(self.ir[1] as i64) << 12, (self.ir[2] as i64) << 12, (self.ir[3] as i64) << 12];
                self.interpolate(m);
                self.finish_color();
            }
            0x12 => self.mvmva(ins),
            0x13 => self.ncd(0),                                   // NCDS
            0x16 => { self.ncd(0); self.ncd(1); self.ncd(2); }     // NCDT
            0x1b => self.ncc(0),                                   // NCCS
            0x3f => { self.ncc(0); self.ncc(1); self.ncc(2); }     // NCCT
            0x1e => self.nc(0),                                    // NCS
            0x20 => { self.nc(0); self.nc(1); self.nc(2); }        // NCT
            0x14 => {
                // CDP: light color + depth cue, starting from IR (no normal vector)
                self.light_color();
                let m = self.color_times_ir();
                self.interpolate(m);
                self.finish_color();
            }
            0x1c => {
                // CC: light color, starting from IR
                self.light_color();
                let m = self.color_times_ir();
                self.shift_into_mac(m);
                self.finish_color();
            }
            0x29 => {
                // DCPL: depth cue a lit color (color * IR)
                let m = self.color_times_ir();
                self.interpolate(m);
                self.finish_color();
            }
            0x28 => {
                // SQR: square IR1..IR3
                for i in 1..4 {
                    let x = self.ir[i] as i64;
                    let v = self.set_mac(i, x * x);
                    self.set_ir(i, v, self.lm);
                }
            }
            0x3d => {
                // GPF: IR1..3 times IR0
                for i in 1..4 {
                    let v = self.set_mac(i, self.ir[i] as i64 * self.ir[0] as i64);
                    self.set_ir(i, v, self.lm);
                }
                self.push_color();
            }
            0x3e => {
                // GPL: MAC1..3 + IR1..3 times IR0
                for i in 1..4 {
                    let base = (self.mac[i] as i64) << self.sf;
                    let sum = self.check_mac(i, base + self.ir[i] as i64 * self.ir[0] as i64);
                    let v = self.set_mac(i, sum);
                    self.set_ir(i, v, self.lm);
                }
                self.push_color();
            }
            0x2d => {
                // AVSZ3: average of the 3 newest depths, for sorting triangles
                let sum = self.sz[1] as i64 + self.sz[2] as i64 + self.sz[3] as i64;
                let v = self.set_mac0(self.zsf3 as i64 * sum);
                self.otz = self.clamp_otz(v >> 12);
            }
            0x2e => {
                // AVSZ4: average of all 4 depths, for sorting quads
                let sum = self.sz.iter().map(|&z| z as i64).sum::<i64>();
                let v = self.set_mac0(self.zsf4 as i64 * sum);
                self.otz = self.clamp_otz(v >> 12);
            }
            _ => unreachable!(),
        }
    }

    // ---------- the building blocks every command uses ----------

    /// MAC1..3 are really 44 bits wide inside the GTE. If a sum goes past that, set
    /// the overflow flag and wrap it around like the hardware does.
    #[inline(always)]
    fn check_mac(&mut self, i: usize, v: i64) -> i64 {
        if v > 0x7ff_ffff_ffff {
            self.flag |= 1 << (31 - i); // bits 30, 29, 28
        } else if v < -0x800_0000_0000 {
            self.flag |= 1 << (28 - i); // bits 27, 26, 25
        }
        (v << 20) >> 20 // keep only the low 44 bits (with the sign)
    }

    /// Store a 44-bit result into MAC1..3 after shifting by sf. Returns what MAC ends up
    /// holding (cut down to 32 bits), which is what IR gets clamped from.
    #[inline(always)]
    fn set_mac(&mut self, i: usize, v: i64) -> i64 {
        let v = (self.check_mac(i, v) >> self.sf) as i32;
        self.mac[i] = v;
        v as i64
    }

    /// Store into MAC0 (32 bits), flagging if it didn't fit. Returns the full value.
    #[inline(always)]
    fn set_mac0(&mut self, v: i64) -> i64 {
        if v > 0x7fff_ffff {
            self.flag |= FLAG_MAC0_POS;
        } else if v < -0x8000_0000 {
            self.flag |= FLAG_MAC0_NEG;
        }
        self.mac[0] = v as i32;
        v
    }

    /// Store into IR1..3, clamping to -0x8000..0x7FFF (or 0..0x7FFF with lm) and flagging.
    #[inline(always)]
    fn set_ir(&mut self, i: usize, v: i64, lm: bool) {
        let min = if lm { 0 } else { -0x8000 };
        if v < min || v > 0x7fff {
            self.flag |= 1 << (25 - i); // bits 24, 23, 22
        }
        self.ir[i] = v.clamp(min, 0x7fff) as i16;
    }

    /// Copy MAC1..3 into IR1..3 (with clamping).
    #[inline(always)]
    fn mac_to_ir(&mut self) {
        for i in 1..4 {
            self.set_ir(i, self.mac[i] as i64, self.lm);
        }
    }

    fn clamp_otz(&mut self, v: i64) -> u16 {
        if !(0..=0xffff).contains(&v) {
            self.flag |= FLAG_SZ3_OTZ;
        }
        v.clamp(0, 0xffff) as u16
    }

    /// Multiply a matrix by a vector and add a translation (times 0x1000), the GTE's
    /// most common job. Results go to MAC1..3 and IR1..3.
    fn mat_vec(&mut self, m: &Matrix, v: [i16; 3], t: [i32; 3]) {
        for i in 0..3 {
            let mut acc = (t[i] as i64) << 12;
            // the overflow check happens after every addition, not just at the end
            acc = self.check_mac(i + 1, acc + m[i][0] as i64 * v[0] as i64);
            acc = self.check_mac(i + 1, acc + m[i][1] as i64 * v[1] as i64);
            acc = self.check_mac(i + 1, acc + m[i][2] as i64 * v[2] as i64);
            let r = self.set_mac(i + 1, acc);
            self.set_ir(i + 1, r, self.lm);
        }
    }

    /// Push a new color onto the color FIFO, made from MAC1..3 / 16 (clamped to 0..255).
    fn push_color(&mut self) {
        let mut c = [0u8; 4];
        for i in 0..3 {
            let v = self.mac[i + 1] >> 4;
            if !(0..=0xff).contains(&v) {
                self.flag |= 1 << (21 - i); // bits 21, 20, 19
            }
            c[i] = v.clamp(0, 0xff) as u8;
        }
        c[3] = self.rgbc[3]; // the "code" byte is copied as-is
        self.rgb[0] = self.rgb[1];
        self.rgb[1] = self.rgb[2];
        self.rgb[2] = c;
    }

    /// Last step of every color command: IR = MAC, and push the color.
    fn finish_color(&mut self) {
        self.mac_to_ir();
        self.push_color();
    }

    /// The input color times 0x10000, the starting point for DPCS.
    fn rgbc_shifted(&self) -> [i64; 3] {
        [(self.rgbc[0] as i64) << 16, (self.rgbc[1] as i64) << 16, (self.rgbc[2] as i64) << 16]
    }

    /// The input color times IR1..3 (times 16): the lit color, before shifting.
    fn color_times_ir(&self) -> [i64; 3] {
        let mut m = [0i64; 3];
        for i in 0..3 {
            m[i] = ((self.rgbc[i] as i64) * (self.ir[i + 1] as i64)) << 4;
        }
        m
    }

    /// MAC1..3 = m >> sf (no depth cueing).
    fn shift_into_mac(&mut self, m: [i64; 3]) {
        for i in 0..3 {
            self.set_mac(i + 1, m[i]);
        }
    }

    /// Depth cueing (fog): MAC = m + (far color - m) * IR0, then shifted by sf.
    /// IR0 = 0 means "keep the color", IR0 = 0x1000 means "all fog".
    fn interpolate(&mut self, m: [i64; 3]) {
        for i in 0..3 {
            // how far the color is from the far color (cut down to 32 bits like a MAC
            // register, and this middle step always clamps as if lm were off)
            let diff = self.check_mac(i + 1, ((self.fc[i] as i64) << 12) - m[i]);
            self.set_ir(i + 1, ((diff >> self.sf) as i32) as i64, false);
            let v = self.check_mac(i + 1, self.ir[i + 1] as i64 * self.ir[0] as i64 + m[i]);
            self.set_mac(i + 1, v);
        }
    }

    /// Lighting step 1: how much each light hits the surface (light matrix * normal Vn).
    fn light_direction(&mut self, n: usize) {
        let m = self.llm;
        self.mat_vec(&m, self.v[n], [0; 3]);
    }

    /// Lighting step 2: mix the light colors by those amounts, plus the background light.
    fn light_color(&mut self) {
        let m = self.lcm;
        let ir = [self.ir[1], self.ir[2], self.ir[3]];
        self.mat_vec(&m, ir, self.bk);
    }

    /// NCS/NCT: normal vector -> lit color (no surface color).
    fn nc(&mut self, n: usize) {
        self.light_direction(n);
        self.light_color();
        self.finish_color();
    }

    /// NCCS/NCCT: normal vector -> lit color times the surface color.
    fn ncc(&mut self, n: usize) {
        self.light_direction(n);
        self.light_color();
        let m = self.color_times_ir();
        self.shift_into_mac(m);
        self.finish_color();
    }

    /// NCDS/NCDT: normal vector -> lit color times surface color, then depth cued.
    fn ncd(&mut self, n: usize) {
        self.light_direction(n);
        self.light_color();
        let m = self.color_times_ir();
        self.interpolate(m);
        self.finish_color();
    }

    /// NCLIP: which way a triangle on screen is facing (for backface culling).
    /// MAC0 is positive for one winding order, negative for the other, 0 if flat.
    fn nclip(&mut self) {
        let [x0, y0] = self.sxy[0].map(|v| v as i64);
        let [x1, y1] = self.sxy[1].map(|v| v as i64);
        let [x2, y2] = self.sxy[2].map(|v| v as i64);
        self.set_mac0(x0 * y1 + x1 * y2 + x2 * y0 - x0 * y2 - x1 * y0 - x2 * y1);
    }

    /// OP: cross product of IR1..3 and the diagonal of the rotation matrix.
    fn op(&mut self) {
        let d = [self.rt[0][0] as i64, self.rt[1][1] as i64, self.rt[2][2] as i64];
        let ir = [self.ir[1] as i64, self.ir[2] as i64, self.ir[3] as i64];
        let r = [
            ir[2] * d[1] - ir[1] * d[2],
            ir[0] * d[2] - ir[2] * d[0],
            ir[1] * d[0] - ir[0] * d[1],
        ];
        for i in 0..3 {
            let v = self.set_mac(i + 1, r[i]);
            self.set_ir(i + 1, v, self.lm);
        }
    }

    /// MVMVA: general "matrix times vector plus translation", picked by instruction bits.
    fn mvmva(&mut self, ins: u32) {
        let m: Matrix = match (ins >> 17) & 3 {
            0 => self.rt,
            1 => self.llm,
            2 => self.lcm,
            _ => {
                // there's no 4th matrix: the hardware ends up using this junk instead
                let r = (self.rgbc[0] as i16) << 4;
                [
                    [-r, r, self.ir[0]],
                    [self.rt[0][2]; 3],
                    [self.rt[1][1]; 3],
                ]
            }
        };
        let v: [i16; 3] = match (ins >> 15) & 3 {
            0 => self.v[0],
            1 => self.v[1],
            2 => self.v[2],
            _ => [self.ir[1], self.ir[2], self.ir[3]],
        };
        match (ins >> 13) & 3 {
            0 => self.mat_vec(&m, v, self.tr),
            1 => self.mat_vec(&m, v, self.bk),
            2 => {
                // Hardware bug with the far color as translation: the first column
                // (FC*0x1000 + M*1*Vx) is only used for the error flags, and then thrown
                // away. The result is just the other two columns.
                for i in 0..3 {
                    let first = self.check_mac(i + 1, ((self.fc[i] as i64) << 12) + m[i][0] as i64 * v[0] as i64);
                    self.set_ir(i + 1, ((first >> self.sf) as i32) as i64, false); // flags only, IR gets overwritten
                    let mut acc = self.check_mac(i + 1, m[i][1] as i64 * v[1] as i64);
                    acc = self.check_mac(i + 1, acc + m[i][2] as i64 * v[2] as i64);
                    let r = self.set_mac(i + 1, acc);
                    self.set_ir(i + 1, r, self.lm);
                }
            }
            _ => self.mat_vec(&m, v, [0; 3]),
        }
    }

    /// RTPS/RTPT for one point (V0, V1 or V2): rotate, move, and project it onto the
    /// screen. `last` is true for the final point, which also does depth cueing.
    fn rtp(&mut self, n: usize, last: bool) {
        // collect this point's flags on their own for a moment, so we can tell if
        // anything got clamped for this point (for the precise coordinates)
        let earlier_flags = self.flag;
        self.flag = 0;

        // 1. rotate + translate: view-space position (full 44-bit values in raw)
        let v = self.v[n];
        let mut raw = [0i64; 3];
        for i in 0..3 {
            let mut acc = (self.tr[i] as i64) << 12;
            acc = self.check_mac(i + 1, acc + self.rt[i][0] as i64 * v[0] as i64);
            acc = self.check_mac(i + 1, acc + self.rt[i][1] as i64 * v[1] as i64);
            acc = self.check_mac(i + 1, acc + self.rt[i][2] as i64 * v[2] as i64);
            raw[i] = acc;
        }
        let x = self.set_mac(1, raw[0]);
        let y = self.set_mac(2, raw[1]);
        let z = self.set_mac(3, raw[2]);
        self.set_ir(1, x, self.lm); // (x, y, z here are the 32-bit MAC values)
        self.set_ir(2, y, self.lm);
        // IR3 quirk: the value is clamped normally, but the flag is based on
        // (z >> 12) no matter what sf says
        let min = if self.lm { 0 } else { -0x8000 };
        self.ir[3] = z.clamp(min, 0x7fff) as i16;
        let z12 = raw[2] >> 12;
        if !(-0x8000..=0x7fff).contains(&z12) {
            self.flag |= 1 << 22;
        }

        // 2. depth goes into the SZ FIFO
        let sz3 = self.clamp_otz(z12);
        self.sz = [self.sz[1], self.sz[2], self.sz[3], sz3];

        // 3. perspective divide: things further away get closer to the middle
        let div = if (self.h as u32) < (sz3 as u32) * 2 {
            unr_divide(self.h, sz3) as i64
        } else {
            self.flag |= FLAG_DIV;
            0x1ffff
        };

        // 4. screen position = offset + position * (H / z)
        let sx = self.set_mac0(div * self.ir[1] as i64 + self.ofx as i64) >> 16;
        let sy = self.set_mac0(div * self.ir[2] as i64 + self.ofy as i64) >> 16;
        let sx = self.clamp_screen(sx, FLAG_SX2);
        let sy = self.clamp_screen(sy, FLAG_SY2);
        self.push_sxy(sx, sy);

        // 5. depth cueing (how foggy this point is), only for the last point
        if last {
            let d = self.set_mac0(div * self.dqa as i64 + self.dqb as i64) >> 12;
            if !(0..=0x1000).contains(&d) {
                self.flag |= FLAG_IR0;
            }
            self.ir[0] = d.clamp(0, 0x1000) as i16;
        }

        // 6. PSXP extra: the exact (unrounded) screen position. Never touches what games see.
        let point_flags = self.flag;
        self.flag |= earlier_flags;
        // (push_sxy already shifted the precise FIFO along with the integer one)
        // anything clamped/overflowed for this point -> just use the integer answer
        const UNSAFE: u32 = 0x7f80_0000 | FLAG_SZ3_OTZ | FLAG_DIV | FLAG_MAC0_POS | FLAG_MAC0_NEG | FLAG_SX2 | FLAG_SY2;
        let depth = raw[2] as f64 / 4096.0; // same units as SZ3
        self.precise_sxy[2] = if point_flags & UNSAFE == 0 && depth > 0.0 {
            let scale = (1u64 << self.sf) as f64; // the IR1/IR2 units
            let k = self.h as f64 / depth;
            let px = self.ofx as f64 / 65536.0 + (raw[0] as f64 / scale) * k;
            let py = self.ofy as f64 / 65536.0 + (raw[1] as f64 / scale) * k;
            (px as f32, py as f32, depth as f32)
        } else {
            (sx as f32, sy as f32, sz3 as f32)
        };
    }

    /// Clamp a screen coordinate to -0x400..0x3FF, setting the given flag if it didn't fit.
    fn clamp_screen(&mut self, v: i64, flag: u32) -> i16 {
        if !(-0x400..=0x3ff).contains(&v) {
            self.flag |= flag;
        }
        v.clamp(-0x400, 0x3ff) as i16
    }

    /// Push a point onto the screen XY FIFO (the oldest one falls off).
    fn push_sxy(&mut self, x: i16, y: i16) {
        self.sxy[0] = self.sxy[1];
        self.sxy[1] = self.sxy[2];
        self.sxy[2] = [x, y];
        self.precise_sxy[0] = self.precise_sxy[1];
        self.precise_sxy[1] = self.precise_sxy[2];
        // (rtp overwrites precise_sxy[2] itself; direct writes call sync_precise)
    }

    /// A game wrote an SXY register itself: the precise copy becomes the integer one.
    /// SXY0..2 usually go with SZ1..3, so that's where the depth comes from.
    fn sync_precise(&mut self, i: usize) {
        let [x, y] = self.sxy[i];
        self.precise_sxy[i] = (x as f32, y as f32, self.sz[i + 1] as f32);
    }

    /// The precise (sub-pixel) screen position of SXY FIFO entry `i` (0 = oldest),
    /// as (x, y, z). For a renderer that wants to draw without PS1 wobble.
    #[allow(dead_code)] // the 4K renderer will use this
    pub fn precise_vertex(&self, i: usize) -> (f32, f32, f32) {
        self.precise_sxy[i]
    }
}

/// Put two 16-bit numbers into one 32-bit register (lo in bits 0-15, hi in 16-31).
#[inline(always)]
fn pack(lo: i16, hi: i16) -> u32 {
    (lo as u16 as u32) | ((hi as u16 as u32) << 16)
}

/// A matrix is stored in 5 registers: 2 numbers each, and the last one (M33) alone.
fn read_matrix(m: &Matrix, r: u32) -> u32 {
    let e = (r * 2) as usize; // which element (0..8) is in the low half
    if r == 4 {
        m[2][2] as i32 as u32 // M33 alone, sign-extended
    } else {
        pack(m[e / 3][e % 3], m[(e + 1) / 3][(e + 1) % 3])
    }
}

fn write_matrix(m: &mut Matrix, r: u32, v: u32) {
    let e = (r * 2) as usize;
    if r == 4 {
        m[2][2] = v as i16;
    } else {
        m[e / 3][e % 3] = v as i16;
        m[(e + 1) / 3][(e + 1) % 3] = (v >> 16) as i16;
    }
}


// ---------------- save states (see state.rs: every field is listed, saved or skipped) ----------------
crate::snap!(Gte { v, rgbc, otz, ir, sxy, sz, rgb, res1, mac, lzcs, rt, tr, llm, bk, lcm, fc, ofx, ofy, h,
    dqa, dqb, zsf3, zsf4, flag, sf, lm, precise_sxy });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unr_table_matches_hardware() {
        // spot checks against the table in the PS1's GTE
        assert_eq!(UNR_TABLE[0], 0xff);
        assert_eq!(UNR_TABLE[1], 0xfd);
        assert_eq!(UNR_TABLE[2], 0xfb);
        assert_eq!(UNR_TABLE[0x0f], 0xe3);
        assert_eq!(UNR_TABLE[0x3f], 0x9a);
        assert_eq!(UNR_TABLE[0x40], 0x99);
        assert_eq!(UNR_TABLE[0xfe], 0x00);
        assert_eq!(UNR_TABLE[0xff], 0x00);
        assert_eq!(UNR_TABLE[0x100], 0x00);
        // it only ever goes down
        assert!(UNR_TABLE.windows(2).all(|w| w[0] >= w[1]));
    }

    #[test]
    fn unr_divide_edge_cases() {
        assert_eq!(unr_divide(0, 1), 0);
        assert_eq!(unr_divide(1, 1), 0x10000); // 1/1 = 1.0
        assert_eq!(unr_divide(0x100, 0x200), 0x8000); // 0.5
        assert_eq!(unr_divide(0xffff, 0xffff), 0xffff); // one short of 1.0, just like the real chip
        assert_eq!(unr_divide(0xfffe, 0x7fff), 0x1fffe); // nearly 2.0, the biggest it gets
        // never far from a true (rounded) division: the real chip is at most 3 off (out of up to 0x1FFFF)
        let mut worst = 0;
        for sz in (1u32..=0xffff).step_by(3) {
            for h in (0u32..(sz * 2).min(0x10000)).step_by(41) {
                let exact = (((h as u64) << 17) / sz as u64 + 1) / 2;
                let got = unr_divide(h as u16, sz as u16) as u64;
                worst = worst.max(got.abs_diff(exact));
            }
        }
        assert!(worst <= 3, "divider was {worst} off");
    }

    #[test]
    fn register_masking() {
        let mut g = Gte::new();
        g.write_data(1, 0x1234_8765); // VZ0: 16-bit signed
        assert_eq!(g.read_data(1), 0xffff_8765);
        g.write_data(7, 0x1234_8765); // OTZ: 16-bit unsigned
        assert_eq!(g.read_data(7), 0x0000_8765);
        g.write_data(9, 0x0000_7fff); // IR1
        assert_eq!(g.read_data(9), 0x7fff);
        g.write_data(16, 0xffff_ffff); // SZ0
        assert_eq!(g.read_data(16), 0xffff);
        // IRGB spreads into IR1..3, and reads back as ORGB
        g.write_data(28, 0xffff_ffff);
        assert_eq!(g.read_data(9), 0xf80);
        assert_eq!(g.read_data(11), 0xf80);
        assert_eq!(g.read_data(28), 0x7fff);
        g.write_data(9, 0xffff_8000); // negative IR1 -> 0 in ORGB
        assert_eq!(g.read_data(29), 0x7fe0);
        // SXYP pushes onto the FIFO
        g.write_data(12, 1);
        g.write_data(13, 2);
        g.write_data(14, 3);
        g.write_data(15, 4);
        assert_eq!([g.read_data(12), g.read_data(13), g.read_data(14), g.read_data(15)], [2, 3, 4, 4]);
        assert_eq!(g.precise_vertex(2), (4.0, 0.0, 0.0));
        // LZCR counts leading zeros, or leading ones for negative numbers
        g.write_data(30, 0);
        assert_eq!(g.read_data(31), 32);
        g.write_data(30, 0xffff_ffff);
        assert_eq!(g.read_data(31), 32);
        g.write_data(30, 0x0001_0000);
        assert_eq!(g.read_data(31), 15);
        g.write_data(30, 0xf000_0000);
        assert_eq!(g.read_data(31), 4);
        g.write_data(31, 1234); // read-only
        assert_eq!(g.read_data(31), 4);
        // H is unsigned but reads back sign-extended
        g.write_ctrl(26, 0x1234_8000);
        assert_eq!(g.read_ctrl(26), 0xffff_8000);
        assert_eq!(g.h, 0x8000);
        // RT33 sign-extended, RT11/RT12 packed
        g.write_ctrl(4, 0x0000_ffff);
        assert_eq!(g.read_ctrl(4), 0xffff_ffff);
        g.write_ctrl(0, 0x8001_7ffe);
        assert_eq!(g.read_ctrl(0), 0x8001_7ffe);
        assert_eq!(g.rt[0], [0x7ffe, -0x7fff, 0]);
        // FLAG: low 12 bits are always 0, bit 31 is the error summary
        g.write_ctrl(31, 0xffff_ffff);
        assert_eq!(g.read_ctrl(31), 0xffff_f000);
        g.write_ctrl(31, 1 << 19); // color clamp isn't an "error"
        assert_eq!(g.read_ctrl(31), 1 << 19);
        g.write_ctrl(31, 1 << 13);
        assert_eq!(g.read_ctrl(31), (1 << 13) | (1 << 31));
    }

    /// A simple camera looking straight ahead, for the precise-coordinate tests.
    fn camera(z: i32) -> Gte {
        let mut g = Gte::new();
        g.rt = [[0x1000, 0, 0], [0, 0x1000, 0], [0, 0, 0x1000]]; // no rotation
        g.tr = [0, 0, z]; // push points z units in front of the camera
        g.h = 1000;
        g.ofx = 160 << 16; // middle of a 320x240 screen
        g.ofy = 120 << 16;
        g
    }

    #[test]
    fn precise_coordinates() {
        const RTPS: u32 = 0x0008_0001; // sf=1
        const RTPT: u32 = 0x0008_0030;
        // a point 1/3 of a pixel right of the middle: the PS1 can only say "160"
        let mut g = camera(3000);
        g.v[0] = [1, 1, 0];
        g.command(RTPS);
        assert_eq!(g.sxy[2], [160, 120]);
        let (x, y, z) = g.precise_vertex(2);
        assert!((x - 160.333_33).abs() < 1e-3 && (y - 120.333_33).abs() < 1e-3, "{x} {y}");
        assert_eq!(z, 3000.0);

        // RTPT: three points, and the FIFO shifts the precise copies along
        let mut g = camera(2000);
        g.v = [[10, 0, 0], [0, 10, 0], [-7, -7, 1000]];
        g.command(RTPT);
        let want = [(165.0, 120.0, 2000.0), (160.0, 125.0, 2000.0), (160.0 - 7.0 / 3.0, 120.0 - 7.0 / 3.0, 3000.0)];
        for i in 0..3 {
            let (x, y, z) = g.precise_vertex(i);
            assert!((x - want[i].0).abs() < 1e-3 && (y - want[i].1).abs() < 1e-3 && z == want[i].2, "{i}: {x} {y} {z}");
            // the integer answer is always the precise one rounded down (give or take
            // the divider being slightly off)
            assert!((x.floor() - g.sxy[i][0] as f32).abs() <= 1.0);
        }

        // a point behind the camera gets clamped, so the precise copy is just the integer one
        let mut g = camera(-100);
        g.v[0] = [50, 50, 0];
        g.command(RTPS);
        let [sx, sy] = g.sxy[2];
        assert_eq!(g.precise_vertex(2), (sx as f32, sy as f32, 0.0));

        // writing SXY2 directly overwrites the precise copy too
        g.write_data(14, 0x0002_0001);
        assert_eq!(g.precise_vertex(2), (1.0, 2.0, g.sz[3] as f32));
    }

    /// Replays every test in the ps1-tests gte-fuzz log (inputs and outputs captured on
    /// a real PS1) straight against the GTE, and reports any register that differs.
    #[test]
    fn hardware_fuzz_log() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/roms/gte-fuzz/gte_valid_0xc0ffee_50.log");
        let Ok(log) = std::fs::read_to_string(path) else {
            eprintln!("skipping: {path} not found");
            return;
        };
        let hex = |l: &str| u32::from_str_radix(l.rsplit("0x").next().unwrap().trim(), 16).unwrap();
        let mut input = [0u32; 64];
        let mut expected = [0u32; 64];
        let mut ins = 0;
        let mut name = String::new();
        let (mut tests, mut failed) = (0, 0);
        let mut first_fail: std::collections::BTreeMap<String, String> = Default::default();
        let mut check = |name: &str, ins: u32, input: &[u32; 64], expected: &[u32; 64]| {
            let mut g = Gte::new();
            for r in 0..32 {
                g.write_data(r, input[r as usize]);
            }
            for r in 0..32 {
                g.write_ctrl(r, input[32 + r as usize]);
            }
            if ins != u32::MAX {
                g.command(ins);
            }
            let mut diffs = String::new();
            for r in 0..64u32 {
                let got = if r < 32 { g.read_data(r) } else { g.read_ctrl(r - 32) };
                if got != expected[r as usize] {
                    diffs += &format!("  r[{r}] in {:08x} got {got:08x} want {:08x}\n", input[r as usize], expected[r as usize]);
                }
            }
            tests += 1;
            if !diffs.is_empty() {
                failed += 1;
                let key = name.split(" (").next().unwrap().to_string();
                first_fail.entry(key).or_insert_with(|| format!("{name} ins={ins:08x}\n{diffs}"));
            }
        };
        for line in log.lines() {
            if let Some(rest) = line.strip_prefix("> r[") {
                input[rest.split(']').next().unwrap().parse::<usize>().unwrap()] = hex(line);
            } else if let Some(rest) = line.strip_prefix("< r[") {
                let r: usize = rest.split(']').next().unwrap().parse().unwrap();
                expected[r] = hex(line);
                if r == 63 {
                    check(&name, ins, &input, &expected);
                }
            } else if line.starts_with("-------------- GTE 0x40") {
                // the last section runs no command at all, it just checks the registers
                ins = u32::MAX;
            } else if line.starts_with("GTE 0x") && line.contains("(sf=") {
                // e.g. "GTE 0x01 RTPS (sf=0, lm=1, tx=2, vx=1, mx=0)"
                let op = u32::from_str_radix(&line[6..8], 16).unwrap();
                let field = |k: &str| -> u32 {
                    let s = &line[line.find(k).unwrap() + k.len()..];
                    s[..1].parse().unwrap()
                };
                ins = op | field("sf=") << 19 | field("lm=") << 10 | field("tx=") << 13 | field("vx=") << 15 | field("mx=") << 17;
                name = line.to_string();
            }
        }
        for f in first_fail.values() {
            eprintln!("{f}");
        }
        eprintln!("fuzz log: {} of {tests} tests match the real PS1", tests - failed);
        assert!(tests > 0);
        assert_eq!(failed, 0);
    }
}
