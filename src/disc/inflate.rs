//! DEFLATE decompression ("inflate"), written from RFC 1951.
//!
//! DEFLATE is the squeezing used by .zip files, PNG pictures, and (here) the "zlib" / "cdzl"
//! codecs in CHD files and every block of a PSP .pbp file. It mixes two tricks:
//!   1. LZ77: "copy 20 bytes from 300 bytes back" instead of repeating them
//!   2. Huffman codes: common things get short bit patterns, rare things long ones
//!
//! The data is a series of blocks. Each block is stored as-is, or uses fixed (built-in)
//! Huffman codes, or brings its own ("dynamic") codes at its start.
//!
//! Bits are read starting from the lowest bit of each byte.

/// Reads bits, lowest bit first.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    count: u32,
    /// how many made-up zero bytes we've had to add past the end (only OK if never used)
    padded: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self { Bits { data, pos: 0, buf: 0, count: 0, padded: 0 } }

    /// make sure at least `n` (up to 32) bits are waiting in `buf`
    fn fill(&mut self, n: u32) {
        while self.count < n {
            let b = if self.pos < self.data.len() { self.data[self.pos] } else { self.padded += 1; 0 };
            self.pos += 1;
            self.buf |= (b as u64) << self.count;
            self.count += 8;
        }
    }

    fn peek(&mut self, n: u32) -> u32 {
        self.fill(n);
        (self.buf & ((1u64 << n) - 1)) as u32
    }

    fn skip(&mut self, n: u32) -> Result<(), String> {
        self.buf >>= n;
        self.count -= n;
        // using bits that were really past the end of the input means the data was cut short
        if self.used_bits() > self.data.len() * 8 { return Err("deflate: compressed data ended too soon".into()); }
        Ok(())
    }

    fn get(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 { return Ok(0); }
        let v = self.peek(n);
        self.skip(n)?;
        Ok(v)
    }

    fn used_bits(&self) -> usize { self.pos * 8 - self.count as usize }

    /// throw away the rest of the current byte (stored blocks start on a byte boundary)
    fn align(&mut self) {
        let drop = self.count % 8;
        self.buf >>= drop;
        self.count -= drop;
    }
}

/// A Huffman code, as a lookup table: peek `max` bits, look them up, and get the symbol
/// and how many bits its code really used.
struct Huffman {
    /// (symbol << 4) | code length; 0 = no code here
    table: Vec<u32>,
    max: u32,
}

impl Huffman {
    /// Build the code from the length of each symbol's code (0 = symbol not used).
    /// DEFLATE codes are "canonical": shorter codes come first, and codes of the same
    /// length go in symbol order, so the lengths alone are enough to rebuild them.
    fn new(lengths: &[u8]) -> Result<Self, String> {
        let max = lengths.iter().copied().max().unwrap_or(0) as u32;
        if max == 0 { return Ok(Huffman { table: vec![0; 1], max: 0 }); }
        let mut count = [0u32; 16];
        for &l in lengths { count[l as usize] += 1; }
        count[0] = 0;
        // the first code of each length
        let mut next = [0u32; 16];
        let mut code = 0u32;
        let mut left = 1i32; // how many codes are still free (to catch broken tables)
        for len in 1..16 {
            code = (code + count[len - 1]) << 1;
            next[len] = code;
            left = (left << 1) - count[len] as i32;
            if left < 0 { return Err("deflate: Huffman table has too many codes".into()); }
        }
        let size = 1usize << max;
        let mut table = vec![0u32; size];
        for (sym, &l) in lengths.iter().enumerate() {
            if l == 0 { continue; }
            let l = l as u32;
            let c = next[l as usize];
            next[l as usize] += 1;
            // the stream gives us the code's first bit in the lowest position, so flip it
            let rev = c.reverse_bits() >> (32 - l);
            let mut i = rev as usize;
            while i < size {
                table[i] = ((sym as u32) << 4) | l;
                i += 1 << l;
            }
        }
        Ok(Huffman { table, max })
    }

    fn decode(&self, b: &mut Bits) -> Result<u32, String> {
        let e = self.table[b.peek(self.max) as usize];
        if e & 15 == 0 { return Err("deflate: bad Huffman code".into()); }
        b.skip(e & 15)?;
        Ok(e >> 4)
    }
}

// Length codes 257..285: base length and how many extra bits follow
const LEN_BASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
// Distance codes 0..29
const DIST_BASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DIST_EXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

/// Unsqueeze raw DEFLATE data (no zlib/gzip wrapper). `max_out` is the most bytes we
/// expect; more than that is treated as broken data. Returns the bytes and how many
/// input bytes the compressed data really used.
pub fn inflate(input: &[u8], max_out: usize) -> Result<(Vec<u8>, usize), String> {
    let mut out: Vec<u8> = Vec::with_capacity(max_out.min(1 << 24));
    let mut b = Bits::new(input);
    loop {
        let last = b.get(1)? == 1;
        match b.get(2)? {
            0 => {
                // stored: length, its complement, then that many plain bytes
                b.align();
                let len = b.get(16)?;
                let nlen = b.get(16)?;
                if len != !nlen & 0xffff { return Err("deflate: stored block length check failed".into()); }
                // the bit reader may have bytes waiting; take whole bytes from it first
                for _ in 0..len {
                    let v = b.get(8)? as u8;
                    out.push(v);
                }
                if out.len() > max_out { return Err("deflate: more data than expected".into()); }
            }
            1 => {
                let mut lens = [0u8; 288];
                lens[..144].fill(8);
                lens[144..256].fill(9);
                lens[256..280].fill(7);
                lens[280..].fill(8);
                let lit = Huffman::new(&lens)?;
                let dist = Huffman::new(&[5u8; 30])?;
                codes(&mut b, &mut out, &lit, &dist, max_out)?;
            }
            2 => {
                let (lit, dist) = dynamic_tables(&mut b)?;
                codes(&mut b, &mut out, &lit, &dist, max_out)?;
            }
            _ => return Err("deflate: unknown block type 3".into()),
        }
        if last { break; }
    }
    Ok((out, b.used_bits().div_ceil(8)))
}

/// A dynamic block starts with its own Huffman codes, themselves squeezed with a third,
/// small Huffman code.
fn dynamic_tables(b: &mut Bits) -> Result<(Huffman, Huffman), String> {
    let hlit = b.get(5)? as usize + 257;
    let hdist = b.get(5)? as usize + 1;
    let hclen = b.get(4)? as usize + 4;
    if hlit > 286 || hdist > 30 { return Err("deflate: too many codes".into()); }
    const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let mut cl = [0u8; 19];
    for &i in ORDER.iter().take(hclen) { cl[i] = b.get(3)? as u8; }
    let clh = Huffman::new(&cl)?;
    let mut lens = vec![0u8; hlit + hdist];
    let mut i = 0;
    while i < lens.len() {
        let sym = clh.decode(b)?;
        let (val, rep) = match sym {
            0..=15 => (sym as u8, 1),
            16 => {
                if i == 0 { return Err("deflate: repeat with nothing before it".into()); }
                (lens[i - 1], 3 + b.get(2)? as usize)
            }
            17 => (0, 3 + b.get(3)? as usize),
            _ => (0, 11 + b.get(7)? as usize),
        };
        if i + rep > lens.len() { return Err("deflate: code lengths run past the end".into()); }
        lens[i..i + rep].fill(val);
        i += rep;
    }
    if lens[256] == 0 { return Err("deflate: block has no end code".into()); }
    Ok((Huffman::new(&lens[..hlit])?, Huffman::new(&lens[hlit..])?))
}

/// Decode literals and copies until the end-of-block code (256).
fn codes(b: &mut Bits, out: &mut Vec<u8>, lit: &Huffman, dist: &Huffman, max_out: usize) -> Result<(), String> {
    loop {
        let sym = lit.decode(b)? as usize;
        if sym < 256 {
            out.push(sym as u8);
        } else if sym == 256 {
            return Ok(());
        } else {
            let s = sym - 257;
            if s >= 29 { return Err("deflate: bad length code".into()); }
            let len = LEN_BASE[s] as usize + b.get(LEN_EXTRA[s] as u32)? as usize;
            let d = dist.decode(b)? as usize;
            if d >= 30 { return Err("deflate: bad distance code".into()); }
            let back = DIST_BASE[d] as usize + b.get(DIST_EXTRA[d] as u32)? as usize;
            if back > out.len() { return Err("deflate: copy from before the start".into()); }
            // copy one byte at a time: the copy may overlap what it's writing ("abcabcabc")
            let from = out.len() - back;
            for k in 0..len { let v = out[from + k]; out.push(v); }
        }
        if out.len() > max_out { return Err("deflate: more data than expected".into()); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn empty_input() {
        // fixed-Huffman block with just the end code
        assert_eq!(inflate(&[0x03, 0x00], 10).unwrap(), (vec![], 2));
        // stored block of length 0
        assert_eq!(inflate(&[0x01, 0x00, 0x00, 0xff, 0xff], 10).unwrap().0, Vec::<u8>::new());
        // no data at all is an error, not a crash
        assert!(inflate(&[], 10).is_err());
    }

    #[test]
    fn stored_block() {
        let mut d = vec![0x01, 0x05, 0x00, 0xfa, 0xff];
        d.extend_from_slice(b"hello");
        assert_eq!(inflate(&d, 100).unwrap(), (b"hello".to_vec(), 10));
        // broken length check
        d[3] = 0;
        assert!(inflate(&d, 100).is_err());
    }

    #[test]
    fn fixed_huffman() {
        // python: zlib.compressobj(9, zlib.DEFLATED, -15).compress(b"hello hello hello hello") + flush()
        let d = hex("cb48cdc9c957c8402701");
        assert_eq!(inflate(&d, 100).unwrap(), (b"hello hello hello hello".to_vec(), 10));
    }

    #[test]
    fn dynamic_huffman() {
        // python: raw deflate (level 9) of b"The quick brown fox jumps over the lazy dog. " * 20
        // + bytes(range(256)) + 3000 random letters a-h (see tests/vectors/make_vectors.py);
        // the letters make it pick dynamic Huffman codes
        let d = hex(include_str!("../../tests/vectors/deflate_dynamic.hex"));
        let mut want = b"The quick brown fox jumps over the lazy dog. ".repeat(20);
        want.extend((0..=255u8).collect::<Vec<_>>());
        let mut x = 99u32;
        for _ in 0..3000 { x = x.wrapping_mul(1103515245).wrapping_add(12345); want.push(97 + ((x >> 16) as u8 & 7)); }
        let (got, used) = inflate(&d, 10_000).unwrap();
        assert_eq!(got, want);
        assert_eq!(used, d.len());
        // check the block really is dynamic (type bits 10)
        assert_eq!((d[0] >> 1) & 3, 2);
        // cutting it short is an error
        assert!(inflate(&d[..d.len() - 3], 10_000).is_err());
        // a limit smaller than the data is an error
        assert!(inflate(&d, 100).is_err());
    }
}
