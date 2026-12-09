//! Zstandard decompression, written from RFC 8878. Used by the "zstd" / "cdzs" codecs in
//! CHD files.
//!
//! Zstandard is LZ77 ("copy N bytes from D bytes back") with two kinds of entropy coding:
//!   - Huffman codes for the literal bytes (the bytes that aren't copies)
//!   - FSE ("finite state entropy", a kind of ANS) for the copy instructions. FSE is like a
//!     Huffman code that can spend fractions of a bit per symbol.
//!
//! A file is one or more frames; each frame is a list of blocks; a compressed block has a
//! literals section (the plain bytes) and a sequences section ("take L literals, then copy
//! M bytes from O back"). Most of the bit streams are read BACKWARDS, from the last byte.

type R<T> = Result<T, String>;

fn err<T>(m: &str) -> R<T> { Err(format!("zstd: {m}")) }

fn highbit(v: u32) -> u32 { 31 - v.leading_zeros() }

// ---------------------------------------------------------------------------------------
// Bit readers
// ---------------------------------------------------------------------------------------

/// Forward reader, lowest bit first (used for FSE table descriptions).
struct Fwd<'a> { d: &'a [u8], pos: usize }

impl Fwd<'_> {
    fn peek(&self, n: u32) -> u32 {
        let mut v = 0u64;
        for k in 0..5 {
            let i = (self.pos >> 3) + k;
            if i < self.d.len() { v |= (self.d[i] as u64) << (k * 8); }
        }
        ((v >> (self.pos & 7)) & ((1u64 << n) - 1)) as u32
    }
    fn skip(&mut self, n: u32) { self.pos += n as usize; }
    fn get(&mut self, n: u32) -> u32 { let v = self.peek(n); self.skip(n); v }
}

/// Backward reader: starts at the end of the data (just below the "1" marker bit in the
/// last byte) and reads towards the start. `pos` is how many bits are left; reading past
/// the start gives zero bits and makes `pos` negative (which some loops use to stop).
struct Back<'a> { d: &'a [u8], pos: i64 }

impl<'a> Back<'a> {
    fn new(d: &'a [u8]) -> R<Self> {
        let last = *d.last().ok_or("zstd: empty bit stream")?;
        if last == 0 { return err("bit stream has no end marker"); }
        Ok(Back { d, pos: (d.len() as i64 - 1) * 8 + highbit(last as u32) as i64 })
    }
    /// the next n bits (n <= 32) without using them up
    fn peek(&self, n: u32) -> u32 {
        if n == 0 { return 0; }
        let start = self.pos - n as i64;
        let mut v = 0u64;
        // gather the bytes covering [start, pos)
        let first = start.div_euclid(8);
        for k in 0..6i64 {
            let i = first + k;
            if i >= 0 && (i as usize) < self.d.len() { v |= (self.d[i as usize] as u64) << (k * 8); }
        }
        ((v >> start.rem_euclid(8)) & ((1u64 << n) - 1)) as u32
    }
    fn get(&mut self, n: u32) -> u32 { let v = self.peek(n); self.pos -= n as i64; v }
}

// ---------------------------------------------------------------------------------------
// FSE tables
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct FseEntry { symbol: u8, bits: u8, base: u16 }

#[derive(Clone)]
struct Fse { log: u32, t: Vec<FseEntry> }

impl Fse {
    /// Build the decoding table from each symbol's probability (out of 2^log). A probability
    /// of -1 means "less than 1": those symbols get one slot at the very end.
    fn build(probs: &[i16], log: u32) -> R<Fse> {
        let size = 1usize << log;
        let mut t = vec![FseEntry::default(); size];
        let mut next = vec![0u32; probs.len()];
        let mut high = size - 1;
        for (s, &p) in probs.iter().enumerate() {
            if p == -1 {
                t[high].symbol = s as u8;
                high = high.wrapping_sub(1);
                next[s] = 1;
            } else {
                next[s] = p.max(0) as u32;
            }
        }
        // spread the symbols over the table in a fixed, jumpy order
        let step = (size >> 1) + (size >> 3) + 3;
        let mask = size - 1;
        let mut pos = 0usize;
        for (s, &p) in probs.iter().enumerate() {
            for _ in 0..p.max(0) {
                t[pos].symbol = s as u8;
                loop {
                    pos = (pos + step) & mask;
                    if pos <= high || high == usize::MAX { break; }
                }
            }
        }
        if pos != 0 { return err("FSE table doesn't add up"); }
        for e in t.iter_mut() {
            let s = e.symbol as usize;
            let n = next[s];
            next[s] += 1;
            let bits = log - highbit(n);
            e.bits = bits as u8;
            e.base = ((n << bits) as usize - size) as u16;
        }
        Ok(Fse { log, t })
    }

    /// A table that always gives the same symbol and reads no bits (the "RLE" mode).
    fn rle(symbol: u8) -> Fse { Fse { log: 0, t: vec![FseEntry { symbol, bits: 0, base: 0 }] } }

    /// Read a table description (the probabilities, squeezed) from the start of `d`.
    /// Returns the table and how many bytes it used.
    fn read(d: &[u8], max_symbol: usize, max_log: u32) -> R<(Fse, usize)> {
        let mut b = Fwd { d, pos: 0 };
        let log = b.get(4) + 5;
        if log > max_log { return err("FSE table too big"); }
        let mut remaining = (1i32 << log) + 1;
        let mut threshold = 1i32 << log;
        let mut nbits = log + 1;
        let mut probs: Vec<i16> = Vec::new();
        while remaining > 1 {
            if probs.len() > max_symbol { return err("FSE table has too many symbols"); }
            let max = 2 * threshold - 1 - remaining;
            let low = b.peek(nbits - 1) as i32;
            let mut count = if low < max {
                b.skip(nbits - 1);
                low
            } else {
                let mut c = b.peek(nbits) as i32;
                if c >= threshold { c -= max; }
                b.skip(nbits);
                c
            };
            count -= 1; // stored one higher so -1 ("less than 1") fits
            remaining -= count.abs();
            probs.push(count as i16);
            if count == 0 {
                // a run of more zero-probability symbols: 2-bit counts, 3 = "3 more and keep going"
                loop {
                    let r = b.get(2);
                    for _ in 0..r { probs.push(0); }
                    if r != 3 { break; }
                }
            }
            while remaining < threshold { nbits -= 1; threshold >>= 1; }
        }
        if remaining != 1 || probs.len() > max_symbol + 1 { return err("bad FSE table description"); }
        let used = b.pos.div_ceil(8);
        if used > d.len() { return err("FSE table description ran past the end"); }
        Ok((Fse::build(&probs, log)?, used))
    }
}

/// One FSE decoder state walking a table.
struct State { s: usize }

impl State {
    fn init(f: &Fse, b: &mut Back) -> State { State { s: b.get(f.log) as usize } }
    fn symbol(&self, f: &Fse) -> u8 { f.t[self.s].symbol }
    fn update(&mut self, f: &Fse, b: &mut Back) {
        let e = f.t[self.s];
        self.s = e.base as usize + b.get(e.bits as u32) as usize;
    }
}

// ---------------------------------------------------------------------------------------
// Huffman (for literals)
// ---------------------------------------------------------------------------------------

#[derive(Clone)]
struct Huff { max: u32, t: Vec<(u8, u8)> } // (symbol, bits) for every max-bit pattern

impl Huff {
    /// Read the Huffman description at the start of `d`; returns it and the bytes used.
    fn read(d: &[u8]) -> R<(Huff, usize)> {
        let h = *d.first().ok_or("zstd: missing Huffman table")? as usize;
        let mut w: Vec<u8> = Vec::new();
        let used;
        if h >= 128 {
            // weights stored directly, 4 bits each
            let n = h - 127;
            used = 1 + n.div_ceil(2);
            let bytes = d.get(1..used).ok_or("zstd: Huffman table ran past the end")?;
            for i in 0..n { let b = bytes[i / 2]; w.push(if i % 2 == 0 { b >> 4 } else { b & 15 }); }
        } else {
            // weights squeezed with FSE: two states taking turns
            used = 1 + h;
            let src = d.get(1..used).ok_or("zstd: Huffman table ran past the end")?;
            let (f, n) = Fse::read(src, 255, 6)?;
            let mut b = Back::new(&src[n..])?;
            let mut s1 = State::init(&f, &mut b);
            let mut s2 = State::init(&f, &mut b);
            loop {
                if w.len() > 255 { return err("too many Huffman weights"); }
                w.push(s1.symbol(&f));
                s1.update(&f, &mut b);
                if b.pos < 0 { w.push(s2.symbol(&f)); break; }
                w.push(s2.symbol(&f));
                s2.update(&f, &mut b);
                if b.pos < 0 { w.push(s1.symbol(&f)); break; }
            }
        }
        // the last symbol's weight isn't stored: it's whatever makes the total a power of 2
        let mut total = 0u32;
        for &x in &w {
            if x > 11 { return err("Huffman weight too big"); }
            if x > 0 { total += 1 << (x - 1); }
        }
        if total == 0 { return err("empty Huffman table"); }
        let max = highbit(total) + 1;
        let left = (1u32 << max) - total;
        if !left.is_power_of_two() { return err("Huffman weights don't add up"); }
        w.push((highbit(left) + 1) as u8);
        if max > 11 { return err("Huffman codes too long"); }
        // fill the table: lowest weights (longest codes) first, each symbol in order
        let mut t = vec![(0u8, 0u8); 1 << max];
        let mut pos = 0usize;
        for weight in 1..=max as u8 {
            for (s, &x) in w.iter().enumerate() {
                if x != weight { continue; }
                let n = 1usize << (weight - 1);
                let bits = (max + 1 - weight as u32) as u8;
                t[pos..pos + n].fill((s as u8, bits));
                pos += n;
            }
        }
        Ok((Huff { max, t }, used))
    }

    /// Decode `n` bytes from one backward stream.
    fn stream(&self, d: &[u8], n: usize, out: &mut Vec<u8>) -> R<()> {
        let mut b = Back::new(d)?;
        for _ in 0..n {
            let (s, bits) = self.t[b.peek(self.max) as usize];
            b.pos -= bits as i64;
            out.push(s);
        }
        if b.pos != 0 { return err("literal stream didn't end where it should"); }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------
// Sequence codes
// ---------------------------------------------------------------------------------------

/// literal length codes 0..35: (base, extra bits)
const LL: [(u32, u8); 36] = [
    (0, 0), (1, 0), (2, 0), (3, 0), (4, 0), (5, 0), (6, 0), (7, 0), (8, 0), (9, 0), (10, 0), (11, 0),
    (12, 0), (13, 0), (14, 0), (15, 0), (16, 1), (18, 1), (20, 1), (22, 1), (24, 2), (28, 2), (32, 3),
    (40, 3), (48, 4), (64, 6), (128, 7), (256, 8), (512, 9), (1024, 10), (2048, 11), (4096, 12),
    (8192, 13), (16384, 14), (32768, 15), (65536, 16),
];
/// match length codes 0..52: (base, extra bits)
const ML: [(u32, u8); 53] = [
    (3, 0), (4, 0), (5, 0), (6, 0), (7, 0), (8, 0), (9, 0), (10, 0), (11, 0), (12, 0), (13, 0), (14, 0),
    (15, 0), (16, 0), (17, 0), (18, 0), (19, 0), (20, 0), (21, 0), (22, 0), (23, 0), (24, 0), (25, 0),
    (26, 0), (27, 0), (28, 0), (29, 0), (30, 0), (31, 0), (32, 0), (33, 0), (34, 0), (35, 1), (37, 1),
    (39, 1), (41, 1), (43, 2), (47, 2), (51, 3), (59, 3), (67, 4), (83, 4), (99, 5), (131, 7), (259, 8),
    (515, 9), (1027, 10), (2051, 11), (4099, 12), (8195, 13), (16387, 14), (32771, 15), (65539, 16),
];
/// the built-in ("predefined") probabilities
const LL_DEFAULT: [i16; 36] = [4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1, -1, -1, -1, -1];
const ML_DEFAULT: [i16; 53] = [1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1];
const OF_DEFAULT: [i16; 29] = [1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1];

/// Things that carry over from one block to the next inside a frame.
struct FrameState {
    huff: Option<Huff>,
    ll: Option<Fse>,
    of: Option<Fse>,
    ml: Option<Fse>,
    reps: [usize; 3],
}

// ---------------------------------------------------------------------------------------
// Frames and blocks
// ---------------------------------------------------------------------------------------

/// Decompress zstd data (one or more frames). `max_out` guards against broken input.
pub fn decompress(input: &[u8], max_out: usize) -> R<Vec<u8>> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p < input.len() {
        let magic = u32::from_le_bytes(input.get(p..p + 4).ok_or("zstd: data ended inside a frame header")?.try_into().unwrap());
        if magic & 0xffff_fff0 == 0x184d_2a50 {
            // a "skippable" frame: 4 bytes of size, then stuff to ignore
            let n = u32::from_le_bytes(input.get(p + 4..p + 8).ok_or("zstd: bad skippable frame")?.try_into().unwrap()) as usize;
            p += 8 + n;
            continue;
        }
        if magic != 0xfd2f_b528 { return err("not zstd data (bad magic number)"); }
        p = frame(input, p + 4, &mut out, max_out)?;
    }
    if p > input.len() { return err("data ended too soon"); }
    Ok(out)
}

fn frame(d: &[u8], mut p: usize, out: &mut Vec<u8>, max_out: usize) -> R<usize> {
    let start = out.len();
    let fhd = *d.get(p).ok_or("zstd: missing frame header")?;
    p += 1;
    let fcs_flag = fhd >> 6;
    let single = fhd & 0x20 != 0;
    let checksum = fhd & 0x04 != 0;
    let did_size = [0, 1, 2, 4][(fhd & 3) as usize];
    if fhd & 0x08 != 0 { return err("reserved bit set in frame header"); }
    if !single { p += 1; } // window size: we keep everything anyway
    let did = d.get(p..p + did_size).ok_or("zstd: frame header cut short")?;
    if did.iter().any(|&x| x != 0) { return err("needs a dictionary (not supported)"); }
    p += did_size;
    let fcs_size = match fcs_flag { 0 => single as usize, 1 => 2, 2 => 4, _ => 8 };
    let fcs_bytes = d.get(p..p + fcs_size).ok_or("zstd: frame header cut short")?;
    let mut fcs = 0u64;
    for (i, &x) in fcs_bytes.iter().enumerate() { fcs |= (x as u64) << (8 * i); }
    if fcs_size == 2 { fcs += 256; }
    p += fcs_size;
    let mut st = FrameState { huff: None, ll: None, of: None, ml: None, reps: [1, 4, 8] };
    loop {
        let h = d.get(p..p + 3).ok_or("zstd: block header cut short")?;
        let h = h[0] as u32 | (h[1] as u32) << 8 | (h[2] as u32) << 16;
        p += 3;
        let last = h & 1 != 0;
        let size = (h >> 3) as usize;
        match (h >> 1) & 3 {
            0 => { out.extend_from_slice(d.get(p..p + size).ok_or("zstd: raw block cut short")?); p += size; }
            1 => { let v = *d.get(p).ok_or("zstd: RLE block cut short")?; out.resize(out.len() + size, v); p += 1; }
            2 => {
                let blk = d.get(p..p + size).ok_or("zstd: compressed block cut short")?;
                block(blk, out, start, &mut st)?;
                p += size;
            }
            _ => return err("reserved block type"),
        }
        if out.len() > max_out { return err("more data than expected"); }
        if last { break; }
    }
    if fcs_size > 0 && (out.len() - start) as u64 != fcs { return err("frame size doesn't match its header"); }
    if checksum { p += 4; } // (an XXH64 checksum of the frame; the CHD's own checks cover us)
    Ok(p)
}

fn block(d: &[u8], out: &mut Vec<u8>, frame_start: usize, st: &mut FrameState) -> R<()> {
    // ----- literals section -----
    let b0 = *d.first().ok_or("zstd: empty block")? as usize;
    let kind = b0 & 3;
    let fmt = (b0 >> 2) & 3;
    let byte = |i: usize| -> R<usize> { d.get(i).map(|&x| x as usize).ok_or("zstd: literals header cut short".into()) };
    let mut lits: Vec<u8> = Vec::new();
    let p; // where the sequences section starts
    if kind < 2 {
        let (regen, hsize) = match fmt {
            0 | 2 => (b0 >> 3, 1),
            1 => ((b0 >> 4) | byte(1)? << 4, 2),
            _ => ((b0 >> 4) | byte(1)? << 4 | byte(2)? << 12, 3),
        };
        if kind == 0 {
            lits.extend_from_slice(d.get(hsize..hsize + regen).ok_or("zstd: raw literals cut short")?);
            p = hsize + regen;
        } else {
            lits.resize(regen, byte(hsize)? as u8);
            p = hsize + 1;
        }
    } else {
        let (hsize, bits) = match fmt { 0 | 1 => (3, 10), 2 => (4, 14), _ => (5, 18) };
        let mut h = 0u64;
        for i in 0..hsize { h |= (byte(i)? as u64) << (8 * i); }
        let mask = (1u64 << bits) - 1;
        let regen = ((h >> 4) & mask) as usize;
        let comp = ((h >> (4 + bits)) & mask) as usize;
        let src = d.get(hsize..hsize + comp).ok_or("zstd: compressed literals cut short")?;
        let mut q = 0;
        if kind == 2 {
            let (hf, n) = Huff::read(src)?;
            st.huff = Some(hf);
            q = n;
        }
        let hf = st.huff.as_ref().ok_or("zstd: literals reuse a Huffman table that doesn't exist")?;
        lits.reserve(regen);
        if fmt == 0 {
            hf.stream(&src[q..], regen, &mut lits)?;
        } else {
            // four streams, with a 6-byte jump table giving the sizes of the first three
            let j = src.get(q..q + 6).ok_or("zstd: jump table cut short")?;
            let s1 = u16::from_le_bytes([j[0], j[1]]) as usize;
            let s2 = u16::from_le_bytes([j[2], j[3]]) as usize;
            let s3 = u16::from_le_bytes([j[4], j[5]]) as usize;
            let mut at = q + 6;
            let each = regen.div_ceil(4);
            for sz in [s1, s2, s3] {
                hf.stream(src.get(at..at + sz).ok_or("zstd: literal stream cut short")?, each, &mut lits)?;
                at += sz;
            }
            if regen < 3 * each { return err("bad literal sizes"); }
            hf.stream(src.get(at..).ok_or("zstd: literal stream cut short")?, regen - 3 * each, &mut lits)?;
        }
        p = hsize + comp;
    }

    // ----- sequences section -----
    let s = &d[p..];
    let s0 = *s.first().ok_or("zstd: missing sequence count")? as usize;
    let (nseq, mut q) = if s0 < 128 { (s0, 1) }
        else if s0 < 255 { (((s0 - 128) << 8) + *s.get(1).ok_or("zstd: cut short")? as usize, 2) }
        else { (*s.get(1).ok_or("zstd: cut short")? as usize + ((*s.get(2).ok_or("zstd: cut short")? as usize) << 8) + 0x7f00, 3) };
    if nseq == 0 {
        out.extend_from_slice(&lits);
        return Ok(());
    }
    let modes = *s.get(q).ok_or("zstd: missing table modes")?;
    q += 1;
    if modes & 3 != 0 { return err("reserved bits in table modes"); }
    // each table: predefined, RLE (one symbol), described here, or "same as last block"
    let table = |mode: u8, slot: &mut Option<Fse>, default: &[i16], dlog: u32, max_sym: usize, max_log: u32, q: &mut usize| -> R<()> {
        match mode {
            0 => *slot = Some(Fse::build(default, dlog)?),
            1 => {
                let v = *s.get(*q).ok_or("zstd: cut short")?;
                if v as usize > max_sym { return err("RLE symbol too big"); }
                *slot = Some(Fse::rle(v));
                *q += 1;
            }
            2 => {
                let (f, n) = Fse::read(s.get(*q..).ok_or("zstd: cut short")?, max_sym, max_log)?;
                *slot = Some(f);
                *q += n;
            }
            _ => if slot.is_none() { return err("repeat of a table that doesn't exist"); },
        }
        Ok(())
    };
    table(modes >> 6, &mut st.ll, &LL_DEFAULT, 6, 35, 9, &mut q)?;
    table((modes >> 4) & 3, &mut st.of, &OF_DEFAULT, 5, 31, 8, &mut q)?;
    table((modes >> 2) & 3, &mut st.ml, &ML_DEFAULT, 6, 52, 9, &mut q)?;
    let (llt, oft, mlt) = (st.ll.as_ref().unwrap(), st.of.as_ref().unwrap(), st.ml.as_ref().unwrap());

    let mut b = Back::new(s.get(q..).ok_or("zstd: missing sequence bits")?)?;
    let mut lls = State::init(llt, &mut b);
    let mut ofs = State::init(oft, &mut b);
    let mut mls = State::init(mlt, &mut b);
    let mut lit_pos = 0usize;
    for i in 0..nseq {
        let ofc = ofs.symbol(oft) as u32;
        let (mlb, mlx) = ML[mls.symbol(mlt) as usize];
        let (llb, llx) = LL[lls.symbol(llt) as usize];
        if ofc > 31 { return err("offset code too big"); }
        // extra bits come in this order: offset, match length, literal length
        let ofv = (1u64 << ofc) as usize + b.get(ofc) as usize;
        let ml = (mlb + b.get(mlx as u32)) as usize;
        let ll = (llb + b.get(llx as u32)) as usize;
        if i + 1 < nseq {
            lls.update(llt, &mut b);
            mls.update(mlt, &mut b);
            ofs.update(oft, &mut b);
        }
        // offsets 1-3 mean "one of the last three offsets" (shifted by one if ll == 0)
        let r = &mut st.reps;
        let offset = if ofv > 3 {
            let o = ofv - 3;
            *r = [o, r[0], r[1]];
            o
        } else {
            let idx = ofv - 1 + (ll == 0) as usize;
            match idx {
                0 => r[0],
                1 => { let o = r[1]; *r = [o, r[0], r[2]]; o }
                2 => { let o = r[2]; *r = [o, r[0], r[1]]; o }
                _ => { let o = r[0].wrapping_sub(1); if o == 0 || o > usize::MAX / 2 { return err("bad repeat offset"); } *r = [o, r[0], r[1]]; o }
            }
        };
        // copy the literals, then the match
        let l = lits.get(lit_pos..lit_pos + ll).ok_or("zstd: sequence wants more literals than there are")?;
        out.extend_from_slice(l);
        lit_pos += ll;
        if offset > out.len() - frame_start { return err("copy from before the start"); }
        let from = out.len() - offset;
        for k in 0..ml { let v = out[from + k]; out.push(v); }
    }
    if b.pos != 0 { return err("sequence bits didn't end where they should"); }
    out.extend_from_slice(&lits[lit_pos..]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The inputs the test files were made from (see tests/vectors/make_vectors.py).
    fn inputs() -> Vec<Vec<u8>> {
        let mut text = Vec::new();
        for i in 0..400u32 { text.extend(format!("{i}: PSXP reads discs. The quick brown fox {} jumps.\n", i * 7 % 13).bytes()); }
        let mut x = 7u32;
        let mut noise: Vec<u8> = (0..5000).map(|_| { x = x.wrapping_mul(1103515245).wrapping_add(12345); (x >> 16) as u8 }).collect();
        noise.extend_from_within(1000..3000); // a long copy far back
        let mut mixed: Vec<u8> = Vec::new();
        for i in 0..300_000u32 { mixed.push(if i % 1000 < 980 { (i / 1000) as u8 } else { (i.wrapping_mul(2654435761) >> 24) as u8 }); }
        vec![Vec::new(), b"a".to_vec(), text, noise, vec![0x55; 200_000], mixed]
    }

    #[test]
    fn python_zstandard_vectors() {
        // made with the "zstandard" Python package at several levels (1, 3, 19) and with
        // its content checksum on, so many different block/literal/table types show up
        let files = [
            (0, include_bytes!("../../tests/vectors/zstd_0_l3.zst").as_slice()),
            (1, include_bytes!("../../tests/vectors/zstd_1_l3.zst").as_slice()),
            (2, include_bytes!("../../tests/vectors/zstd_2_l1.zst").as_slice()),
            (2, include_bytes!("../../tests/vectors/zstd_2_l19.zst").as_slice()),
            (3, include_bytes!("../../tests/vectors/zstd_3_l3.zst").as_slice()),
            (3, include_bytes!("../../tests/vectors/zstd_3_l19.zst").as_slice()),
            (4, include_bytes!("../../tests/vectors/zstd_4_l3.zst").as_slice()),
            (5, include_bytes!("../../tests/vectors/zstd_5_l1.zst").as_slice()),
            (5, include_bytes!("../../tests/vectors/zstd_5_l19.zst").as_slice()),
        ];
        let inputs = inputs();
        for (n, (which, f)) in files.iter().enumerate() {
            let got = decompress(f, 1 << 24).unwrap_or_else(|e| panic!("file {n}: {e}"));
            assert!(got == inputs[*which], "file {n} decoded wrong");
        }
    }

    #[test]
    fn hand_made_frames() {
        // raw block "abc" (last), single-segment, size 3 in the header
        let raw = [0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x03, 0x19, 0x00, 0x00, b'a', b'b', b'c'];
        assert_eq!(decompress(&raw, 100).unwrap(), b"abc");
        // RLE block: 5 x 'z'
        let rle = [0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x05, 0x2b, 0x00, 0x00, b'z'];
        assert_eq!(decompress(&rle, 100).unwrap(), b"zzzzz");
        // a skippable frame in front is ignored
        let mut both = vec![0x50, 0x2a, 0x4d, 0x18, 2, 0, 0, 0, 9, 9];
        both.extend_from_slice(&raw);
        assert_eq!(decompress(&both, 100).unwrap(), b"abc");
        // garbage
        assert!(decompress(b"not zstd", 100).is_err());
        assert!(decompress(&raw[..10], 100).is_err());
    }
}
