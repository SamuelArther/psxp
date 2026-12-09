//! The MDEC ("Macroblock DECoder"): the PS1's video chip.
//!
//! Full-motion videos (FMVs) are stored squashed down, a bit like JPEG pictures. The CPU
//! hands the squashed data to the MDEC, and the MDEC hands back finished pixels that the
//! game then copies into VRAM so the GPU can show them.
//!
//! How a picture is squashed (and how the MDEC un-squashes it):
//! 1. The picture is cut into 16x16 "macroblocks". Each one is stored as six 8x8 "blocks":
//!    two blocks of color (Cr = how red, Cb = how blue, both blurry, one value per 2x2
//!    pixels) and four blocks of brightness (Y1..Y4, one value per pixel).
//! 2. Each block isn't stored as 64 pixels but as 64 "frequencies" (how much smooth
//!    shading and how much fine detail it has). Most fine-detail numbers are 0, so they are
//!    stored as "skip this many zeros, then this number" pairs ("run-length" coding).
//! 3. The numbers were also divided down ("quantized") to make them smaller; the MDEC
//!    multiplies them back up using a quant table.
//! 4. The IDCT ("inverse discrete cosine transform") turns the 64 frequencies back into
//!    64 pixels.
//! 5. Finally brightness + color (YUV) is turned into red/green/blue (RGB).
//!
//! Black-and-white pictures (4-bit or 8-bit output) are just one Y block per 8x8 square,
//! with no color step.
//!
//! The ports:
//!   1F801820 write: command / parameter words     read: decoded pixels
//!   1F801824 write: control (reset, DMA enables)  read: status
//! Games normally feed it with DMA channel 0 and empty it with DMA channel 1.

use std::collections::VecDeque;

/// The order the 64 numbers of a block are stored in: a zigzag from the top-left (smooth
/// shading) to the bottom-right (finest detail). ZIGZAG[pixel position] = position in the
/// stored list.
const ZIGZAG: [u8; 64] = [
    0, 1, 5, 6, 14, 15, 27, 28,
    2, 4, 7, 13, 16, 26, 29, 42,
    3, 8, 12, 17, 25, 30, 41, 43,
    9, 11, 18, 24, 31, 40, 44, 53,
    10, 19, 23, 32, 39, 45, 52, 54,
    20, 22, 33, 38, 46, 51, 55, 60,
    21, 34, 37, 47, 50, 56, 59, 61,
    35, 36, 48, 49, 57, 58, 62, 63,
];

/// The zigzag table turned around: ZAGZIG[position in the stored list] = pixel position.
const ZAGZIG: [u8; 64] = {
    let mut t = [0u8; 64];
    let mut i = 0;
    while i < 64 { t[ZIGZAG[i] as usize] = i as u8; i += 1; }
    t
};

/// How many words the output FIFO can hold before the MDEC has to wait for someone to read.
/// (Measured from the step-by-step test's real-hardware log: the status bits there change
/// exactly when this is 49 words, plus the one word sitting in the read register. That's
/// one 8x8 block of 24-bit pixels (48 words) and one more word, probably a little holding
/// spot between the color converter and the FIFO.)
const OUT_FIFO_WORDS: usize = 49;

/// After a new (colored) macroblock's Cr block is decoded, the status keeps saying "Cr"
/// (block 4) until the output FIFO holds at most this many words (plus the one in the read
/// register). Measured from the step-by-step test's real-hardware log: the Cr data (and even
/// the start of Cb) is taken in as soon as the last brightness block of the macroblock
/// before has gone into the FIFO, but the status says "Cr" for 8 more reads, and only then
/// "Cb". That's when 41 words are left to read: 40 in the FIFO and 1 in the read register.
/// (Probably a step inside the chip we can't see; only the status shows it.)
const NEW_MACROBLOCK_ROOM: usize = 40;

/// A word of decoded pixels, plus where it belongs in its 16x16 macroblock (DMA uses that
/// to put the four 8x8 brightness blocks side by side in RAM).
#[derive(Clone, Copy, Default, Debug)]
pub struct OutWord {
    pub v: u32,
    /// Which Y block it came from (0..3 = Y1..Y4), for colored output.
    block: u8,
    /// Which word of that block it is.
    word: u8,
}

/// What the MDEC is doing with the words written to 1F801820.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Cmd {
    /// Waiting for a command word.
    Idle,
    /// MDEC(1): un-squashing macroblocks.
    Decode,
    /// MDEC(2): receiving quant tables (`color` = also the color table).
    QuantTable { color: bool },
    /// MDEC(3): receiving the IDCT table.
    ScaleTable,
}

#[derive(Clone)]
pub struct Mdec {
    // ---- control register ----
    /// "Data-in request" enabled: lets DMA0 feed us.
    dma_in_on: bool,
    /// "Data-out request" enabled: lets DMA1 empty us.
    dma_out_on: bool,

    // ---- the current command ----
    cmd: Cmd,
    /// The last command word (its bits 25-28 show up in the status register).
    cmd_word: u32,
    /// Parameter words still expected.
    words_left: u32,
    /// Status bits 0-15: parameter words remaining minus 1 (FFFF = none).
    status_low: u16,
    /// Table words collected so far (for MDEC(2) and MDEC(3)).
    params: Vec<u32>,

    // ---- input side ----
    /// Halfwords waiting to be decoded. The hardware takes the input in 32-word chunks:
    /// the chunk fills up, then it's "locked" (status: FIFO full) until the decoder has
    /// used up every halfword of it.
    fifo_in: VecDeque<u16>,
    in_locked: bool,

    // ---- the decoder ----
    /// Which block of the macroblock is being decoded: 0=Cr 1=Cb 2..5=Y1..Y4 (color);
    /// always 2 (a lone Y block) for black-and-white.
    blk_n: u8,
    /// True once the first number (the "DC" value) of the current block has arrived.
    in_block: bool,
    /// The block's 64 numbers being filled in (in half steps: 2 = 1.0, see `dequant`).
    coef: [i16; 64],
    /// Position in the zigzag list.
    k: u32,
    /// The block's quantization scale (bits 10-15 of its first halfword).
    q_scale: u32,
    /// The two color blocks of the current macroblock, after the IDCT.
    cr: [i16; 64],
    cb: [i16; 64],
    /// A finished brightness block that has to wait because the color converter is busy.
    held: Option<(u8, [i16; 64])>,
    /// True while the status still says "Cr" after the Cr block is done (see
    /// NEW_MACROBLOCK_ROOM).
    cr_wait: bool,

    // ---- output side ----
    /// The color converter: pixel words of one block, waiting to fit into the output FIFO.
    conv: VecDeque<OutWord>,
    /// Which block the converter is working on (status bits 16-18).
    conv_block: u8,
    fifo_out: VecDeque<OutWord>,
    /// The word sitting in the read register, ready for the next read.
    latch: Option<OutWord>,
    /// What reading an empty MDEC gives back (the last word read).
    last_read: u32,

    // ---- tables ----
    /// Quant tables (in zigzag order): brightness (Y) and color (Cr/Cb).
    iq_y: [u8; 64],
    iq_uv: [u8; 64],
    /// The IDCT table (64 signed numbers with 14 fraction bits).
    scale: [i16; 64],

    // ---- DMA bookkeeping (used by the bus) ----
    /// Words moved in or out so far (the bus watches this to know when to retry DMAs).
    pub moved: u64,
    /// Words already done inside the current DMA block, for channels 0 and 1.
    pub dma_pos: [u32; 2],
    /// The address + block count each DMA had when we last left it. If they're different
    /// next time, the game started a new transfer, so `dma_pos` starts again from 0.
    pub dma_left_at: [(u32, u32); 2],
}

impl Mdec {
    pub fn new() -> Self {
        Mdec {
            dma_in_on: false,
            dma_out_on: false,
            cmd: Cmd::Idle,
            cmd_word: 0,
            words_left: 0,
            status_low: 0,
            params: Vec::new(),
            fifo_in: VecDeque::new(),
            in_locked: false,
            blk_n: 0,
            in_block: false,
            coef: [0; 64],
            k: 0,
            q_scale: 0,
            cr: [0; 64],
            cb: [0; 64],
            held: None,
            cr_wait: false,
            conv: VecDeque::new(),
            conv_block: 0,
            fifo_out: VecDeque::new(),
            latch: None,
            last_read: 0,
            iq_y: [0; 64],
            iq_uv: [0; 64],
            scale: [0; 64],
            moved: 0,
            dma_pos: [0; 2],
            dma_left_at: [(u32::MAX, 0); 2],
        }
    }

    // ---------- the ports ----------

    /// CPU (or DMA) reads 1F801820 (offset 0) or 1F801824 (offset 4).
    pub fn read(&mut self, offset: u32) -> u32 {
        if offset == 0 { self.read_data().v } else { self.status() }
    }

    /// CPU (or DMA) writes 1F801820 (offset 0) or 1F801824 (offset 4).
    pub fn write(&mut self, offset: u32, v: u32) {
        if offset == 0 { self.write_data(v) } else { self.control(v) }
    }

    /// 1F801824 write: bit 31 = reset, bit 30 = allow DMA in, bit 29 = allow DMA out.
    fn control(&mut self, v: u32) {
        if v & (1 << 31) != 0 {
            // Reset: drop everything (status becomes 80040000).
            let (iq_y, iq_uv, scale, moved) = (self.iq_y, self.iq_uv, self.scale, self.moved);
            *self = Mdec::new();
            // the tables survive a reset
            self.iq_y = iq_y;
            self.iq_uv = iq_uv;
            self.scale = scale;
            self.moved = moved;
        }
        self.dma_in_on = v & (1 << 30) != 0;
        self.dma_out_on = v & (1 << 29) != 0;
    }

    /// 1F801824 read: the status register.
    pub fn status(&self) -> u32 {
        let mut s = 0;
        if self.latch.is_none() { s |= 1 << 31; } // output empty
        if self.in_locked { s |= 1 << 30; } // input full (or last word received)
        if self.busy() { s |= 1 << 29; }
        if self.dma_in_on && self.wants_word() { s |= 1 << 28; }
        if self.dma_out_on && self.out_request() { s |= 1 << 27; }
        s |= ((self.cmd_word >> 25) & 0xf) << 23; // depth, signed, bit 15 (copied from the command)
        s |= (self.current_block() as u32) << 16;
        s | self.status_low as u32
    }

    /// "Busy": a command is still taking parameters, decoding, or has pixels left to read.
    fn busy(&self) -> bool {
        self.words_left > 0 || self.in_locked || self.held.is_some()
            || !self.conv.is_empty() || !self.fifo_out.is_empty() || self.latch.is_some()
    }

    /// Status bits 16-18. While the converter is working: the block it's converting.
    /// Otherwise: the block the decoder is waiting for. (0..3 = Y1..Y4, 4 = Cr, 5 = Cb;
    /// black-and-white is always 4.)
    fn current_block(&self) -> u8 {
        if !self.conv.is_empty() { return self.conv_block; }
        if self.cr_wait { return 4; }
        if self.mono() { 4 } else { [4, 5, 0, 1, 2, 3][self.blk_n as usize] }
    }

    /// "Data-out request": set while there's a good amount of output (more than half the
    /// FIFO), or once all the input is in and there's anything left at all.
    /// (Matches the real-hardware step-by-step log.)
    fn out_request(&self) -> bool {
        self.latch.is_some()
            && (self.fifo_out.len() > OUT_FIFO_WORDS / 2 || (self.words_left == 0 && !self.in_locked && self.cmd == Cmd::Decode && !self.fifo_out.is_empty()))
    }

    /// Can the MDEC take a parameter word right now? (This is the "data-in request".)
    pub fn wants_word(&self) -> bool {
        self.words_left > 0 && !self.in_locked
    }

    /// Output depth: 0 = 4-bit, 1 = 8-bit, 2 = 24-bit, 3 = 15-bit.
    fn depth(&self) -> u32 { (self.cmd_word >> 27) & 3 }
    fn mono(&self) -> bool { self.depth() < 2 }
    fn signed(&self) -> bool { self.cmd_word & (1 << 26) != 0 }
    fn bit15(&self) -> bool { self.cmd_word & (1 << 25) != 0 }

    /// A word arrives at 1F801820: either a new command or one of its parameters.
    pub fn write_data(&mut self, v: u32) {
        self.moved += 1;
        if self.words_left == 0 {
            self.start_command(v);
            return;
        }
        self.words_left -= 1;
        self.status_low = self.status_low.wrapping_sub(1);
        match self.cmd {
            Cmd::Decode => {
                self.fifo_in.push_back(v as u16);
                self.fifo_in.push_back((v >> 16) as u16);
                // a full 32-word chunk (or the very last word) goes to the decoder
                if self.fifo_in.len() >= 64 || self.words_left == 0 { self.in_locked = true; }
                self.run();
            }
            Cmd::QuantTable { color } => {
                self.params.push(v);
                if self.words_left == 0 {
                    let bytes: Vec<u8> = self.params.iter().flat_map(|w| w.to_le_bytes()).collect();
                    self.iq_y.copy_from_slice(&bytes[0..64]);
                    if color { self.iq_uv.copy_from_slice(&bytes[64..128]); }
                    self.cmd = Cmd::Idle;
                }
            }
            Cmd::ScaleTable => {
                self.params.push(v);
                if self.words_left == 0 {
                    for (i, w) in self.params.iter().enumerate() {
                        self.scale[i * 2] = *w as u16 as i16;
                        self.scale[i * 2 + 1] = (*w >> 16) as u16 as i16;
                    }
                    self.cmd = Cmd::Idle;
                }
            }
            Cmd::Idle => {}
        }
    }

    fn start_command(&mut self, v: u32) {
        self.cmd_word = v;
        self.params.clear();
        match v >> 29 {
            1 => {
                // MDEC(1): decode. Bits 0-15 = how many parameter words follow.
                self.cmd = Cmd::Decode;
                self.words_left = v & 0xffff;
                // a new picture starts with a fresh macroblock
                self.blk_n = if self.mono() { 2 } else { 0 };
                self.in_block = false;
                self.held = None;
                self.cr_wait = false;
            }
            2 => {
                // MDEC(2): 64 bytes of brightness table, and another 64 if bit 0 says "color too"
                let color = v & 1 != 0;
                self.cmd = Cmd::QuantTable { color };
                self.words_left = if color { 32 } else { 16 };
            }
            3 => {
                // MDEC(3): 64 halfwords of IDCT table
                self.cmd = Cmd::ScaleTable;
                self.words_left = 32;
            }
            _ => {
                // MDEC(0) and 4..7 do nothing, but bits 0-15 still show up in the status
                self.cmd = Cmd::Idle;
                self.words_left = 0;
                self.status_low = v as u16;
                return;
            }
        }
        self.status_low = (self.words_left as u16).wrapping_sub(1);
    }

    /// Read 1F801820: the next word of pixels (or the last one again, if there are none).
    pub fn read_data(&mut self) -> OutWord {
        match self.latch.take() {
            Some(w) => {
                self.moved += 1;
                self.last_read = w.v;
                self.run();
                w
            }
            None => OutWord { v: self.last_read, ..Default::default() },
        }
    }

    /// Is there a word to read?
    pub fn has_output(&self) -> bool { self.latch.is_some() }

    /// For DMA1: how many words away from its read order a word must go in RAM, so that the
    /// four 8x8 brightness blocks end up as one 16x16 picture. (Reading by hand gives the
    /// blocks one after another instead.)
    pub fn dma_reorder(&self, w: &OutWord) -> i32 {
        let row_words: u32 = match self.depth() { 2 => 6, 3 => 4, _ => return 0 };
        let block_words = row_words * 8;
        let b = w.block as u32;
        let (row, col) = (w.word as u32 / row_words, w.word as u32 % row_words);
        let read_pos = b * block_words + w.word as u32;
        let ram_pos = (row + 8 * (b >> 1)) * row_words * 2 + (b & 1) * row_words + col;
        ram_pos as i32 - read_pos as i32
    }

    // ---------- the decoder ----------

    /// Do as much work as possible: move finished pixels along, decode input halfwords.
    fn run(&mut self) {
        loop {
            // pixels: converter -> output FIFO -> read register
            while self.fifo_out.len() < OUT_FIFO_WORDS {
                match self.conv.pop_front() { Some(w) => self.fifo_out.push_back(w), None => break }
            }
            if self.latch.is_none() { self.latch = self.fifo_out.pop_front(); }
            // a waiting brightness block goes to the converter once it's free
            if self.held.is_some() {
                if !self.conv.is_empty() { return; } // still busy: everything waits
                let (n, y) = self.held.take().unwrap();
                self.convert(n, &y);
                continue;
            }
            // the status stops saying "Cr" once the output FIFO is low enough
            if self.cr_wait && self.fifo_out.len() <= NEW_MACROBLOCK_ROOM { self.cr_wait = false; }
            if !self.in_locked { return; }
            let Some(&h) = self.fifo_in.front() else {
                // used up the whole chunk: the CPU/DMA may write the next one
                self.in_locked = false;
                return;
            };
            if !self.in_block {
                if h == 0xfe00 { self.fifo_in.pop_front(); continue; } // padding between blocks
                // a new macroblock's color block would overwrite the color the converter
                // is still using, so it has to wait
                if !self.mono() && self.blk_n == 0 && !self.conv.is_empty() { return; }
                self.fifo_in.pop_front();
                self.start_block(h);
            } else {
                self.fifo_in.pop_front();
                self.next_value(h);
            }
        }
    }

    /// Which quant table this block uses.
    fn qt(&self) -> &[u8; 64] {
        if !self.mono() && self.blk_n < 2 { &self.iq_uv } else { &self.iq_y }
    }

    /// The first halfword of a block: bits 10-15 = scale, bits 0-9 = the "DC" value
    /// (the block's average brightness/color).
    fn start_block(&mut self, h: u16) {
        self.coef = [0; 64];
        self.q_scale = (h >> 10) as u32;
        self.k = 0;
        self.in_block = true;
        // the DC value is multiplied by the table but NOT by the scale (it acts like scale 8)
        let val = if self.q_scale == 0 { dequant(signed10(h) * 16) } else { dequant(signed10(h) * self.qt()[0] as i32 * 8) };
        self.store(val);
    }

    /// The next halfword of a block: bits 10-15 = how many zeros to skip, bits 0-9 = the
    /// next number. (FE00 skips past the end: "end of block".)
    fn next_value(&mut self, h: u16) {
        self.k += (h >> 10) as u32 + 1;
        if self.k > 63 { return self.finish_block(); }
        let val = if self.q_scale == 0 {
            dequant(signed10(h) * 16)
        } else {
            // multiply back up by the table and the scale (dequant then divides by 8)
            dequant(signed10(h) * self.qt()[self.k as usize] as i32 * self.q_scale as i32)
        };
        self.store(val);
        // a block that reached its 64th number is done, even without an end code
        if self.k == 63 { self.finish_block(); }
    }

    /// Put a number in the block (saturated to -1024..1023.5), un-zigzagging it.
    /// (Scale 0 is a special mode that stores the numbers in plain order.)
    fn store(&mut self, val: i32) {
        let val = val.clamp(-0x800, 0x7ff) as i16;
        let pos = if self.q_scale == 0 { self.k } else { ZAGZIG[self.k as usize] as u32 };
        self.coef[pos as usize] = val;
    }

    fn finish_block(&mut self) {
        self.in_block = false;
        let out = idct(&self.coef, &self.scale);
        if self.mono() {
            self.give_y(2, out);
            return;
        }
        match self.blk_n {
            0 => {
                self.cr = out;
                // the status keeps saying "Cr" for a while (see NEW_MACROBLOCK_ROOM)
                self.cr_wait = self.fifo_out.len() > NEW_MACROBLOCK_ROOM;
            }
            1 => self.cb = out,
            n => self.give_y(n, out),
        }
        self.blk_n = (self.blk_n + 1) % 6;
    }

    /// A finished brightness block goes to the converter (or waits for it).
    fn give_y(&mut self, n: u8, y: [i16; 64]) {
        if self.conv.is_empty() { self.convert(n, &y) } else { self.held = Some((n, y)) }
    }

    /// Turn a brightness block (plus the color blocks) into pixel words.
    fn convert(&mut self, n: u8, y: &[i16; 64]) {
        let signed = self.signed();
        let block = n - 2; // 0..3 = Y1..Y4
        self.conv_block = if self.mono() { 4 } else { block };
        let mut words: Vec<u32> = Vec::with_capacity(48);
        match self.depth() {
            0 | 1 => {
                // black and white: each pixel is one brightness byte
                let px: Vec<i32> = y.iter().map(|&v| mono_pixel(v)).collect();
                if self.depth() == 1 {
                    let byte = |v: i32| if signed { v as u8 } else { (v as u8) ^ 0x80 };
                    for c in px.chunks(4) { words.push(u32::from_le_bytes([byte(c[0]), byte(c[1]), byte(c[2]), byte(c[3])])); }
                } else {
                    // 4-bit: the 8-bit value divided by 16, rounded to the nearest (and kept in
                    // range), 8 pixels per word, first pixel in the lowest bits
                    let nibble = |v: i32| if signed { ((v + 8) >> 4).clamp(-8, 7) as u32 & 0xf } else { ((v + 128 + 8) >> 4).min(15) as u32 };
                    for c in px.chunks(8) {
                        words.push(c.iter().enumerate().fold(0, |w, (i, &p)| w | (nibble(p) << (4 * i))));
                    }
                }
            }
            depth => {
                // color: which quarter of the 16x16 macroblock this Y block covers
                let (xx, yy) = ((block as usize & 1) * 8, (block as usize >> 1) * 8);
                let mut rgb = [[0i32; 3]; 64];
                for py in 0..8 {
                    for px in 0..8 {
                        // the color blocks cover the whole macroblock at half resolution
                        let c = (px + xx) / 2 + (py + yy) / 2 * 8;
                        rgb[px + py * 8] = yuv_to_rgb256(y[px + py * 8], self.cr[c], self.cb[c]);
                    }
                }
                if depth == 2 {
                    // 24-bit: red, green, blue bytes one after another
                    let bytes: Vec<u8> = rgb.iter().flatten().map(|&v| to_bits(v, 8, signed) as u8).collect();
                    for c in bytes.chunks(4) { words.push(u32::from_le_bytes([c[0], c[1], c[2], c[3]])); }
                } else {
                    // 15-bit: 5 bits each of red, green, blue (+ bit 15 if asked), 2 pixels per word
                    let top = if self.bit15() { 0x8000 } else { 0 };
                    let p15 = |p: [i32; 3]| to_bits(p[0], 5, signed) | to_bits(p[1], 5, signed) << 5 | to_bits(p[2], 5, signed) << 10 | top;
                    for c in rgb.chunks(2) { words.push(p15(c[0]) | p15(c[1]) << 16); }
                }
            }
        }
        for (i, v) in words.into_iter().enumerate() {
            self.conv.push_back(OutWord { v, block, word: i as u8 });
        }
    }
}

/// Bits 0-9 of a halfword as a signed number (-512..511).
fn signed10(h: u16) -> i32 { ((h as i32) << 22) >> 22 }

/// Turn "number x table x scale" into the value the IDCT uses.
///
/// The MDEC keeps one bit after the point (it counts in half steps), and it always
/// makes that half-step number odd, so the value always ends in ".5": 2.0 becomes 1.5,
/// -2.0 becomes -1.5. (Moving an even number one step toward zero is the same trick MPEG
/// video uses to stop rounding errors building up.) Real-hardware pictures show this
/// clearly: an expected 2.0 always comes out as 1.5, an expected 2.375 also as 1.5.
///
/// `x` is 8 times the real value, so x / 4 is the value in half steps (rounded down).
pub fn dequant(x: i32) -> i32 {
    let half_steps = x >> 2;
    if half_steps & 1 == 0 && half_steps != 0 { half_steps - half_steps.signum() } else { half_steps }
}

/// The IDCT: turn 64 frequencies (in half steps) into 64 pixels.
///
/// Two passes of matrix maths with the scale table (each entry is 2^15 x a cosine):
/// first down each column, then across each row.
///
/// The chip doesn't do this maths with all the bits. It uses only the top bits of each
/// table entry (psx-spx says "only the upper 13bit"), and after every single multiply it
/// throws away the bottom bits of the answer (rounding down) before adding the eight
/// answers up. Exactly how many bits, in each pass, was found by trying every choice
/// against the real-hardware pictures of the mdec/frame test (15-bit and 24-bit, 76,800
/// pixels each). Only this one matches every pixel:
///   pass 1: the table's top 13 bits (entry >> 3); each multiply >> 7; the sum >> 4
///   pass 2: the table's top 12 bits (entry >> 4); each multiply >> 7; the sum rounded >> 8
/// (Using all the bits, the old way, got about 1 pixel in 20 wrong by 1.)
pub fn idct(coef: &[i16; 64], scale: &[i16; 64]) -> [i16; 64] {
    let s = |row: usize, col: usize| scale[row * 8 + col] as i64;
    // pass 1 (down the columns): tmp[u][y] = sum over v of coef[v][u] * table[v][y]
    let mut tmp = [0i64; 64];
    for u in 0..8 {
        for y in 0..8 {
            let mut sum = 0;
            for v in 0..8 { sum += (coef[v * 8 + u] as i64 * (s(v, y) >> 3)) >> 7; }
            tmp[u * 8 + y] = sum >> 4;
        }
    }
    // pass 2 (across the rows): pixel[y][x] = sum over u of tmp[u][y] * table[u][x]
    let mut out = [0i16; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0;
            for u in 0..8 { sum += (tmp[u * 8 + y] * (s(u, x) >> 4)) >> 7; }
            // all the shifts together: 3+7+4 + 4+7+8 = 33 bits = the two 2^15 tables
            // (30 bits), x2 for half steps and x8 for the IDCT's usual "divide by 8"
            out[y * 8 + x] = ((sum + (1 << 7)) >> 8).clamp(-0x8000, 0x7fff) as i16;
        }
    }
    out
}

/// Squeeze a number into 9 bits (wrapping around like the hardware does), then into
/// -128..127.
fn clip9(v: i32) -> i32 { ((v << 23) >> 23).clamp(-128, 127) }

/// A black-and-white pixel from the IDCT's output.
fn mono_pixel(y: i16) -> i32 { clip9(y as i32) }

/// Brightness + color -> red, green, blue, in 1/256ths (so -128.0..127.0 is -32768..32512):
///   R = Y + 1.402 Cr          (359/256)
///   G = Y - 0.3437 Cb - 0.7143 Cr   (88/256 and 183/256, with their low bits cut off)
///   B = Y + 1.772 Cb          (454/256)
/// The fractions are kept until the very end and only then rounded to 8 or 5 bits: the
/// real-hardware 15-bit and 24-bit captures of the same picture only agree that way.
/// Y, Cr and Cb first go through the same 9-bit squeeze as black-and-white pixels: a very
/// dark Y like -130 counts as -128. (The real-hardware frame test has a few pixels like
/// that; they only match this way.)
pub fn yuv_to_rgb256(y: i16, cr: i16, cb: i16) -> [i32; 3] {
    let (y, cr, cb) = (clip9(y as i32) * 256, clip9(cr as i32), clip9(cb as i32));
    [
        y + 359 * cr,
        y + ((-88 * cb) & !31) + ((-183 * cr) & !7),
        y + 454 * cb,
    ]
}

/// Round a color value (in 1/256ths, from yuv_to_rgb256) to an output channel of `bits`
/// bits (8 for 24-bit color, 5 for 15-bit), saturating instead of wrapping.
/// Unsigned output adds 128 (0..255) like the black-and-white output does.
fn to_bits(v256: i32, bits: u32, signed: bool) -> u32 {
    let shift = 16 - bits; // 1/256ths -> 8 bits is >> 8, -> 5 bits is >> 11
    let v = (v256 + (1 << (shift - 1))) >> shift;
    let half = 1 << (bits - 1);
    let v = v.clamp(-half, half - 1);
    if signed { (v as u32) & ((1 << bits) - 1) } else { (v + half) as u32 }
}

/// DMA for the MDEC lives here so bus.rs only needs a couple of lines.
impl crate::bus::Bus {
    /// Run MDEC DMA channel `ch` (0 = RAM into the MDEC, 1 = MDEC out to RAM) for as long as
    /// the MDEC can take (or give) words. Returns true once the whole transfer is done;
    /// false means "waiting for the MDEC", and it will be tried again later.
    pub(crate) fn mdec_dma_step(&mut self, ch: usize) -> bool {
        let c = self.dma_chcr[ch];
        let sync = (c >> 9) & 3;
        let step: u32 = if c & 2 != 0 { 4u32.wrapping_neg() } else { 4 };
        let bs = match self.dma_bcr[ch] & 0xffff { 0 => 0x10000, n => n };
        if self.mdec.dma_left_at[ch] != (self.dma_madr[ch], self.dma_bcr[ch]) { self.mdec.dma_pos[ch] = 0; }
        let done = self.mdec_dma_move(ch, sync, step, bs);
        self.mdec.dma_left_at[ch] = if done { (u32::MAX, 0) } else { (self.dma_madr[ch], self.dma_bcr[ch]) };
        done
    }

    fn mdec_dma_move(&mut self, ch: usize, sync: u32, step: u32, bs: u32) -> bool {
        loop {
            let pos = self.mdec.dma_pos[ch];
            // sync mode 0: one block of BS words; sync mode 1: BA blocks of BS words
            // (a block count of 0 means 0x10000 blocks, so it's only checked after counting down)
            if sync == 0 && pos >= bs { self.mdec.dma_pos[ch] = 0; return true; }
            let addr = self.dma_madr[ch].wrapping_add(pos.wrapping_mul(step));
            if ch == 0 {
                if !(self.mdec.dma_in_on && self.mdec.wants_word()) { return false; }
                let a = (addr & 0x1f_fffc) as usize;
                let v = u32::from_le_bytes([self.ram[a], self.ram[a + 1], self.ram[a + 2], self.ram[a + 3]]);
                self.mdec.write_data(v);
            } else {
                if !(self.mdec.dma_out_on && self.mdec.has_output()) { return false; }
                let w = self.mdec.read_data();
                // DMA1 puts the 8x8 blocks side by side as a 16x16 macroblock
                let a = (addr.wrapping_add((self.mdec.dma_reorder(&w) * 4) as u32) & 0x1f_fffc) as usize;
                self.ram[a..a + 4].copy_from_slice(&w.v.to_le_bytes());
            }
            self.mdec.dma_pos[ch] += 1;
            if sync != 0 && self.mdec.dma_pos[ch] == bs {
                // a whole block done: move the address on and count it off
                self.dma_madr[ch] = self.dma_madr[ch].wrapping_add(bs.wrapping_mul(step)) & 0xff_ffff;
                self.dma_bcr[ch] = self.dma_bcr[ch].wrapping_sub(0x1_0000);
                self.mdec.dma_pos[ch] = 0;
                if self.dma_bcr[ch] >> 16 == 0 { return true; }
            }
        }
    }
}


// ---------------- save states (see state.rs: every field is listed, saved or skipped) ----------------
crate::snap!(Mdec { dma_in_on, dma_out_on, cmd, cmd_word, words_left, status_low, params, fifo_in, in_locked,
    blk_n, in_block, coef, k, q_scale, cr, cb, held, cr_wait, conv, conv_block, fifo_out, latch, last_read, iq_y, iq_uv,
    scale, moved, dma_pos, dma_left_at });
crate::snap!(OutWord { v, block, word });
crate::snap_list!(OutWord; VecDeque<OutWord>);

impl crate::state::Snap for Cmd {
    fn save(&self, out: &mut Vec<u8>) {
        out.push(match self { Cmd::Idle => 0, Cmd::Decode => 1, Cmd::QuantTable { color: false } => 2, Cmd::QuantTable { color: true } => 3, Cmd::ScaleTable => 4 });
    }
    fn load(&mut self, data: &[u8]) {
        *self = match data.first() {
            Some(0) => Cmd::Idle, Some(1) => Cmd::Decode, Some(2) => Cmd::QuantTable { color: false },
            Some(3) => Cmd::QuantTable { color: true }, Some(4) => Cmd::ScaleTable, _ => return,
        };
    }
}
impl crate::state::Snap for Option<(u8, [i16; 64])> {
    fn save(&self, out: &mut Vec<u8>) { if let Some((b, c)) = self { out.push(*b); c.save(out); } }
    fn load(&mut self, data: &[u8]) {
        if data.is_empty() { *self = None; return; }
        let mut c = [0i16; 64];
        c.load(&data[1..]);
        *self = Some((data[0], c));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The standard IDCT table every PS1 game sends (from the MDEC(3) docs).
    const STD_SCALE: [u16; 64] = [
        0x5A82, 0x5A82, 0x5A82, 0x5A82, 0x5A82, 0x5A82, 0x5A82, 0x5A82,
        0x7D8A, 0x6A6D, 0x471C, 0x18F8, 0xE707, 0xB8E3, 0x9592, 0x8275,
        0x7641, 0x30FB, 0xCF04, 0x89BE, 0x89BE, 0xCF04, 0x30FB, 0x7641,
        0x6A6D, 0xE707, 0x8275, 0xB8E3, 0x471C, 0x7D8A, 0x18F8, 0x9592,
        0x5A82, 0xA57D, 0xA57D, 0x5A82, 0x5A82, 0xA57D, 0xA57D, 0x5A82,
        0x471C, 0x8275, 0x18F8, 0x6A6D, 0x9592, 0xE707, 0x7D8A, 0xB8E3,
        0x30FB, 0x89BE, 0x7641, 0xCF04, 0xCF04, 0x7641, 0x89BE, 0x30FB,
        0x18F8, 0xB8E3, 0x6A6D, 0x8275, 0x7D8A, 0x9592, 0x471C, 0xE707,
    ];
    fn std_scale() -> [i16; 64] { STD_SCALE.map(|v| v as i16) }

    /// An MDEC with every quant table entry = 2 and the standard IDCT table.
    fn mdec_with_tables() -> Mdec {
        let mut m = Mdec::new();
        m.write_data(0x4000_0001); // quant tables (Y and color)
        for _ in 0..32 { m.write_data(0x0202_0202); }
        m.write_data(0x6000_0000); // IDCT table
        let s = std_scale();
        for i in 0..32 { m.write_data(s[i * 2] as u16 as u32 | (s[i * 2 + 1] as u16 as u32) << 16); }
        m
    }

    /// Feed a decode command and its halfwords (like the step-by-step test does: write
    /// until the input is full, then read until the output is empty), return all output.
    fn decode(m: &mut Mdec, cmd: u32, halfwords: &[u16]) -> Vec<u32> {
        m.write_data(cmd | (halfwords.len() as u32 + 1) / 2);
        feed(m, halfwords)
    }

    /// Feed the parameter halfwords of a decode command that's already been written.
    fn feed(m: &mut Mdec, halfwords: &[u16]) -> Vec<u32> {
        let mut hw = halfwords.to_vec();
        if hw.len() % 2 == 1 { hw.push(0xfe00); }
        let mut out = Vec::new();
        for pair in hw.chunks(2) {
            while m.status() & (1 << 30) != 0 { out.push(m.read_data().v); }
            m.write_data(pair[0] as u32 | (pair[1] as u32) << 16);
        }
        while m.has_output() { out.push(m.read_data().v); }
        out
    }

    #[test]
    fn dequant_is_odd_half_steps() {
        // x is 8 times the value; results are in half steps and always odd
        assert_eq!(dequant(16), 3); // 2.0 -> 1.5
        assert_eq!(dequant(19), 3); // 2.375 -> 1.5
        assert_eq!(dequant(22), 5); // 2.75 -> 2.5
        assert_eq!(dequant(-16), -3); // -2.0 -> -1.5
        assert_eq!(dequant(-19), -5); // -2.375 -> -2.5 (rounds down first)
        assert_eq!(dequant(0), 0);
        assert_eq!(dequant(8 * 60), 119); // DC 60 -> 59.5
    }

    #[test]
    fn idct_dc_only_is_flat() {
        // only the DC number: every pixel is DC / 8 (here 100.5 / 8 -> 12.56 -> 13)
        let mut c = [0i16; 64];
        c[0] = 201; // half steps: 100.5
        assert!(idct(&c, &std_scale()).iter().all(|&p| p == 13));
        c[0] = -801; // -400.5 / 8 = -50.06
        assert!(idct(&c, &std_scale()).iter().all(|&p| p == -50));
    }

    #[test]
    fn idct_matches_real_maths() {
        // one horizontal frequency: pixels follow a cosine across, the same on every row
        let mut c = [0i16; 64];
        c[1] = 801; // 400.5
        let out = idct(&c, &std_scale());
        for x in 0..8 {
            let want = 400.5 / 8.0 * 2f64.sqrt() * ((2 * x + 1) as f64 * std::f64::consts::PI / 16.0).cos();
            for y in 0..8 { assert!((out[y * 8 + x] as f64 - want).abs() <= 1.0, "x={x} got {} want {want}", out[y * 8 + x]); }
        }
    }

    #[test]
    fn rle_decode_and_zigzag() {
        let mut m = mdec_with_tables();
        // one block: DC 10 (scale 1), skip 2 zeros then -3, then the end code
        m.write_data(0x2800_0002); // decode, 8-bit mono, 2 words
        m.write_data((1 << 10 | 10) | ((2 << 10) | (-3i32 as u32 & 0x3ff)) << 16);
        m.write_data(0xfe00_fe00);
        // (the decoder keeps the last block's numbers around)
        assert_eq!(m.coef[0], 39); // DC: 10 * table 2 = 20 -> 19.5
        assert_eq!(ZAGZIG[3], 16); // the 4th number in zigzag order is row 2, column 0
        assert_eq!(m.coef[16], -1); // -3 * 2 * scale 1 / 8 = -0.75 -> -0.5
        assert_eq!(m.coef.iter().filter(|&&c| c != 0).count(), 2);
    }

    #[test]
    fn block_ends_by_itself_at_64_numbers() {
        let mut m = mdec_with_tables();
        // "skip 62 zeros, then 0" fills position 63, which ends the block with no end code
        let out = decode(&mut m, 0x2800_0000, &[1 << 10, 0xf800, 1 << 10, 0xf800]);
        assert_eq!(out.len(), 32); // two 8x8 blocks of 8-bit pixels
    }

    #[test]
    fn rle_saturates() {
        let mut m = mdec_with_tables();
        m.iq_y = [255; 64];
        m.write_data(0x2800_0001);
        m.write_data((1 << 10) | 0x1ff | 0xfe00 << 16); // DC 511 * 255 is way over 1023
        assert_eq!(m.coef[0], 0x7ff);
    }

    #[test]
    fn mono_8bit_and_4bit() {
        let mut m = mdec_with_tables();
        // DC 41 * 2 = 82 -> 81.5 -> pixels 81.5/8 = 10.2 -> 10; unsigned adds 128 -> 138
        let out = decode(&mut m, 0x2800_0000, &[(1 << 10) | 41, 0xfe00]);
        assert_eq!(out, vec![0x8a8a_8a8a; 16]);
        // 4-bit: 138 / 16 = 8.6 -> 9 (rounded), 8 pixels per word
        let out = decode(&mut m, 0x2000_0000, &[(1 << 10) | 41, 0xfe00]);
        assert_eq!(out, vec![0x9999_9999; 8]);
    }

    #[test]
    fn yuv_conversion() {
        let rgb = |y, cr, cb| yuv_to_rgb256(y, cr, cb).map(|v| (v + 128) >> 8);
        assert_eq!(rgb(0, 0, 0), [0, 0, 0]);
        assert_eq!(rgb(50, 0, 0), [50, 50, 50]); // no color: grey
        assert_eq!(rgb(0, 46, 0), [65, -33, 0]); // 1.402 * 46 = 64.5 -> 65 (359/256 is a bit more)
        assert_eq!(rgb(0, 0, -11), [0, 4, -20]); // 1.772 * -11 = -19.49 -> -20
        // saturation happens when rounding to output bits
        assert_eq!(to_bits(yuv_to_rgb256(120, 100, 0)[0], 8, true), 127);
        assert_eq!(to_bits(yuv_to_rgb256(-120, 0, -100)[2], 8, false), 0);
        // 15-bit rounds the full-precision value, not the 8-bit one: 99.5 is 12.4 -> 12
        assert_eq!(to_bits(99 * 256 + 128 - 128 * 256, 5, false), 12);
        assert_eq!(to_bits(100 * 256 - 128 * 256, 5, false), 13);
    }

    #[test]
    fn color_15bit_order_status_and_reorder() {
        let mut m = Mdec::new();
        assert_eq!(m.status(), 0x8004_0000); // after power-on / reset
        let mut m = mdec_with_tables();
        m.control(0x6000_0000); // let DMA requests show
        // grey macroblock: Cr = Cb = 0, Y = 0 -> every pixel 128 -> 16 in 5 bits
        let mut hw = vec![];
        for _ in 0..6 { hw.extend([1 << 10, 0xfe00]); }
        m.write_data(0x3a00_0006); // 15-bit, bit 15 set, 6 words
        assert_eq!(m.status(), 0xb684_0005); // empty out, busy, DMA-in request, depth 15, bit15, block Cr, 5 left
        let out = feed(&mut m, &hw);
        assert_eq!(out.len(), 128);
        let p = 16 | 16 << 5 | 16 << 10 | 0x8000;
        assert!(out.iter().all(|&w| w == p | p << 16));
        assert_eq!(m.status() & !0xffff, 0x8684_0000); // done: empty, not busy
        // DMA reordering: word 4 of Y1 (its second row) goes 8 words in (after a 16-pixel row)
        let w = OutWord { v: 0, block: 0, word: 4 };
        assert_eq!(4 + m.dma_reorder(&w), 8);
        let w = OutWord { v: 0, block: 3, word: 0 }; // Y4 starts at row 8, column 8
        assert_eq!(96 + m.dma_reorder(&w), 8 * 8 + 4);
    }

    #[test]
    fn input_is_taken_in_32_word_chunks() {
        let mut m = mdec_with_tables();
        m.write_data(0x3000_0040); // 24-bit, 64 words
        for i in 0..31 {
            m.write_data(0xfe00_fe00);
            assert_eq!(m.status() & (1 << 30), 0, "word {i}");
        }
        m.write_data(0xfe00_fe00); // 32nd word: the chunk goes to the decoder (all padding, used up)
        assert_eq!(m.status() & (1 << 30), 0);
        assert_eq!(m.status() & 0xffff, 0x1f);
    }
}
