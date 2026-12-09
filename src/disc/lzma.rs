//! LZMA decompression, written from Igor Pavlov's LZMA specification (lzma-specification.txt
//! in the LZMA SDK). Used by the "lzma" and "cdlz" codecs in CHD files.
//!
//! LZMA is LZ77 ("copy N bytes from D bytes back") plus a "range coder": instead of fixed
//! bit patterns it keeps guessing how likely each next bit is (the `probs`), and a bit that
//! was guessed well costs much less than one bit of input. Every choice (is this a literal
//! byte or a copy? which distance?) has its own guess that learns as the data goes by.

/// The range decoder: reads bits whose cost depends on how likely they were.
struct Range<'a> {
    data: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
}

const TOP: u32 = 1 << 24;
/// probabilities are 11-bit numbers; 1024 = "50/50"
const PROB_INIT: u16 = 1024;

impl<'a> Range<'a> {
    fn new(data: &'a [u8]) -> Result<Self, String> {
        if data.len() < 5 { return Err("lzma: data too short".into()); }
        if data[0] != 0 { return Err("lzma: bad first byte".into()); }
        let code = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
        Ok(Range { data, pos: 5, range: 0xffff_ffff, code })
    }

    fn byte(&mut self) -> u8 {
        // past the end: zeros (the caller notices because the output comes out wrong/short)
        let b = self.data.get(self.pos).copied().unwrap_or(0);
        self.pos += 1;
        b
    }

    fn normalize(&mut self) {
        if self.range < TOP {
            self.range <<= 8;
            self.code = (self.code << 8) | self.byte() as u32;
        }
    }

    /// one bit, using (and updating) the guess `p`
    fn bit(&mut self, p: &mut u16) -> u32 {
        let bound = (self.range >> 11) * *p as u32;
        let b = if self.code < bound {
            self.range = bound;
            *p += (2048 - *p) >> 5;
            0
        } else {
            self.range -= bound;
            self.code -= bound;
            *p -= *p >> 5;
            1
        };
        self.normalize();
        b
    }

    /// bits that are 50/50 (no guess)
    fn direct(&mut self, n: u32) -> u32 {
        let mut res = 0u32;
        for _ in 0..n {
            self.range >>= 1;
            let bit = if self.code >= self.range { self.code -= self.range; 1 } else { 0 };
            res = (res << 1) | bit;
            self.normalize();
        }
        res
    }

    /// an n-bit number, highest bit first, with a guess for every spot in the bit tree
    fn tree(&mut self, probs: &mut [u16], n: u32) -> u32 {
        let mut m = 1usize;
        for _ in 0..n { m = (m << 1) | self.bit(&mut probs[m]) as usize; }
        (m - (1 << n)) as u32
    }

    /// same, but lowest bit first
    fn tree_rev(&mut self, probs: &mut [u16], n: u32) -> u32 {
        let mut m = 1usize;
        let mut sym = 0u32;
        for i in 0..n {
            let b = self.bit(&mut probs[m]);
            m = (m << 1) | b as usize;
            sym |= b << i;
        }
        sym
    }
}

/// Decodes match lengths (2..273): a short, medium or long table.
struct LenDecoder {
    choice: u16,
    choice2: u16,
    low: Vec<[u16; 8]>,
    mid: Vec<[u16; 8]>,
    high: [u16; 256],
}

impl LenDecoder {
    fn new(pb: u32) -> Self {
        LenDecoder {
            choice: PROB_INIT, choice2: PROB_INIT,
            low: vec![[PROB_INIT; 8]; 1 << pb], mid: vec![[PROB_INIT; 8]; 1 << pb],
            high: [PROB_INIT; 256],
        }
    }
    /// 0-based length (add 2 for the real length)
    fn decode(&mut self, rc: &mut Range, pos_state: usize) -> u32 {
        if rc.bit(&mut self.choice) == 0 { return rc.tree(&mut self.low[pos_state], 3); }
        if rc.bit(&mut self.choice2) == 0 { return 8 + rc.tree(&mut self.mid[pos_state], 3); }
        16 + rc.tree(&mut self.high, 8)
    }
}

const STATES: usize = 12;
const END_POS_MODEL: u32 = 14;
const FULL_DISTANCES: usize = 128;

/// Decompress raw LZMA data (no header) with the given settings:
///   lc = how many high bits of the previous byte help guess the next literal (0-8)
///   lp, pb = how many low bits of the position help guess literals / everything else
/// Stops after `out_size` bytes, or at an end marker if `out_size` is None.
pub fn decompress(input: &[u8], lc: u32, lp: u32, pb: u32, out_size: Option<usize>) -> Result<Vec<u8>, String> {
    if lc > 8 || lp > 4 || pb > 4 { return Err("lzma: bad lc/lp/pb settings".into()); }
    let mut out: Vec<u8> = Vec::with_capacity(out_size.unwrap_or(0).min(1 << 26));
    if out_size == Some(0) { return Ok(out); }
    let mut rc = Range::new(input)?;

    let mut literal = vec![PROB_INIT; 0x300 << (lc + lp)];
    let mut is_match = [PROB_INIT; STATES << 4];
    let mut is_rep = [PROB_INIT; STATES];
    let mut is_rep_g0 = [PROB_INIT; STATES];
    let mut is_rep_g1 = [PROB_INIT; STATES];
    let mut is_rep_g2 = [PROB_INIT; STATES];
    let mut is_rep0_long = [PROB_INIT; STATES << 4];
    let mut pos_slot = [[PROB_INIT; 64]; 4];
    let mut pos_special = [PROB_INIT; 1 + FULL_DISTANCES - END_POS_MODEL as usize];
    let mut align = [PROB_INIT; 16];
    let mut len_dec = LenDecoder::new(pb);
    let mut rep_len_dec = LenDecoder::new(pb);

    // the last four copy distances (copies often reuse one of them)
    let (mut rep0, mut rep1, mut rep2, mut rep3) = (0u32, 0u32, 0u32, 0u32);
    // "what happened lately" (literal / match / repeat...), 0..11
    let mut state = 0usize;
    let pb_mask = (1usize << pb) - 1;
    let lp_mask = (1usize << lp) - 1;

    loop {
        if Some(out.len()) == out_size { break; }
        let pos = out.len();
        let pos_state = pos & pb_mask;
        if rc.bit(&mut is_match[(state << 4) + pos_state]) == 0 {
            // ----- a literal byte -----
            let prev = out.last().copied().unwrap_or(0) as usize;
            let base = 0x300 * (((pos & lp_mask) << lc) + (prev >> (8 - lc)));
            let probs = &mut literal[base..base + 0x300];
            let mut sym = 1usize;
            if state >= 7 {
                // right after a copy: the byte that came after the copied bytes is a good hint
                let mut match_byte = out[pos - rep0 as usize - 1] as usize;
                while sym < 0x100 {
                    let match_bit = (match_byte >> 7) & 1;
                    match_byte <<= 1;
                    let b = rc.bit(&mut probs[((1 + match_bit) << 8) + sym]) as usize;
                    sym = (sym << 1) | b;
                    if match_bit != b { break; }
                }
            }
            while sym < 0x100 { sym = (sym << 1) | rc.bit(&mut probs[sym]) as usize; }
            out.push(sym as u8);
            state = if state < 4 { 0 } else if state < 10 { state - 3 } else { state - 6 };
            continue;
        }
        let len;
        if rc.bit(&mut is_rep[state]) != 0 {
            // ----- a copy from one of the last four distances -----
            if pos == 0 { return Err("lzma: repeat before any data".into()); }
            if rc.bit(&mut is_rep_g0[state]) == 0 {
                if rc.bit(&mut is_rep0_long[(state << 4) + pos_state]) == 0 {
                    // "short rep": just one byte from rep0 back
                    state = if state < 7 { 9 } else { 11 };
                    out.push(out[pos - rep0 as usize - 1]);
                    continue;
                }
            } else {
                let dist;
                if rc.bit(&mut is_rep_g1[state]) == 0 {
                    dist = rep1;
                } else {
                    if rc.bit(&mut is_rep_g2[state]) == 0 {
                        dist = rep2;
                    } else {
                        dist = rep3;
                        rep3 = rep2;
                    }
                    rep2 = rep1;
                }
                rep1 = rep0;
                rep0 = dist;
            }
            len = rep_len_dec.decode(&mut rc, pos_state);
            state = if state < 7 { 8 } else { 11 };
        } else {
            // ----- a copy with a new distance -----
            rep3 = rep2; rep2 = rep1; rep1 = rep0;
            len = len_dec.decode(&mut rc, pos_state);
            state = if state < 7 { 7 } else { 10 };
            // distance: a 6-bit "slot" says roughly how far, then extra bits say exactly
            let slot = rc.tree(&mut pos_slot[(len as usize).min(3)], 6);
            rep0 = if slot < 4 { slot } else {
                let direct = (slot >> 1) - 1;
                let mut dist = (2 | (slot & 1)) << direct;
                if slot < END_POS_MODEL {
                    let off = (dist - slot) as usize;
                    dist += rc.tree_rev(&mut pos_special[off..], direct);
                } else {
                    dist += rc.direct(direct - 4) << 4;
                    dist += rc.tree_rev(&mut align, 4);
                }
                dist
            };
            if rep0 == 0xffff_ffff {
                // the end marker
                if out_size.is_some_and(|n| n != out.len()) { return Err("lzma: ended early".into()); }
                break;
            }
            if rep0 as usize >= out.len() { return Err("lzma: copy from before the start".into()); }
        }
        let n = len as usize + 2;
        let from = out.len() - rep0 as usize - 1;
        for k in 0..n {
            if Some(out.len()) == out_size { break; }
            let v = out[from + k];
            out.push(v);
        }
        if rc.pos > input.len() + 4 { return Err("lzma: compressed data ended too soon".into()); }
    }
    if rc.pos > input.len() { return Err("lzma: compressed data ended too soon".into()); }
    Ok(out)
}

/// The ".lzma" file format (also called LZMA-alone): 1 byte of lc/lp/pb, 4 bytes of
/// dictionary size, 8 bytes of uncompressed size (all ones = "unknown, look for the end
/// marker"), then the data.
#[allow(dead_code)]
pub fn decompress_alone(input: &[u8]) -> Result<Vec<u8>, String> {
    if input.len() < 13 { return Err("lzma: header too short".into()); }
    let mut p = input[0] as u32;
    if p >= 9 * 5 * 5 { return Err("lzma: bad properties byte".into()); }
    let lc = p % 9; p /= 9;
    let lp = p % 5; let pb = p / 5;
    let size = u64::from_le_bytes(input[5..13].try_into().unwrap());
    let size = if size == u64::MAX { None } else { Some(size as usize) };
    decompress(&input[13..], lc, lp, pb, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn empty() {
        // python: lzma.compress(b"", format=lzma.FORMAT_ALONE)
        let d = hex("5d00008000ffffffffffffffff0083ff fbffffc0000000");
        assert_eq!(decompress_alone(&d).unwrap(), Vec::<u8>::new());
        assert_eq!(decompress(&[], 3, 0, 2, Some(0)).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn text_with_end_marker_and_known_size() {
        // python: lzma.compress(TEXT, format=lzma.FORMAT_ALONE), TEXT as below
        let d = hex(include_str!("../../tests/vectors/lzma_text.hex"));
        let mut want = Vec::new();
        for i in 0..200u32 { want.extend(format!("line {i}: the quick brown fox {}\n", i * i % 97).bytes()); }
        assert_eq!(decompress_alone(&d).unwrap(), want);
        // the same data told its size up front stops before the end marker
        let size_known = decompress(&d[13..], 3, 0, 2, Some(want.len())).unwrap();
        assert_eq!(size_known, want);
        // truncated data is an error
        assert!(decompress_alone(&d[..d.len() / 2]).is_err());
    }

    #[test]
    fn binary_with_long_distances() {
        // python: raw LZMA1 (lc=3 lp=0 pb=2) of 3000 pseudo-random bytes repeated twice,
        // so there are copies 3000 bytes back (uses the "direct bits" + align path)
        let d = hex(include_str!("../../tests/vectors/lzma_binary.hex"));
        let mut x = 12345u32;
        let mut want: Vec<u8> = (0..3000).map(|_| { x = x.wrapping_mul(1103515245).wrapping_add(12345); (x >> 16) as u8 }).collect();
        want.extend_from_within(..);
        assert_eq!(decompress(&d, 3, 0, 2, Some(want.len())).unwrap(), want);
    }
}
