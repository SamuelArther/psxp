//! FLAC decompression, written from the FLAC format specification (RFC 9639).
//! Used by the "cdfl" / "flac" codecs in CHD files, which squeeze CD audio with it.
//!
//! FLAC cuts the sound into blocks ("frames"). For each channel of each block it picks a
//! simple formula that predicts every sample from the ones just before it, and stores only
//! how wrong the guesses were (the "residual"). Good guesses mean small numbers, and small
//! numbers are stored in few bits with "Rice codes".
//!
//! CHD files store just the frames, without the "fLaC" file header, so the decoder starts
//! right at a frame. (A full .flac file works too: the header is skipped.)

/// Reads bits, highest bit first.
struct Bits<'a> {
    data: &'a [u8],
    /// position in bits
    pos: usize,
}

impl<'a> Bits<'a> {
    fn get(&mut self, n: u32) -> Result<u32, String> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.pos >> 3).ok_or("flac: data ended too soon")?;
            v = (v << 1) | ((byte >> (7 - (self.pos & 7))) & 1) as u32;
            self.pos += 1;
        }
        Ok(v)
    }
    fn signed(&mut self, n: u32) -> Result<i32, String> {
        if n == 0 { return Ok(0); }
        let v = self.get(n)?;
        Ok(((v << (32 - n)) as i32) >> (32 - n))
    }
    /// count zero bits until a one
    fn unary(&mut self) -> Result<u32, String> {
        let mut n = 0;
        while self.get(1)? == 0 { n += 1; }
        Ok(n)
    }
    fn byte_pos(&self) -> usize { self.pos >> 3 }
    fn align(&mut self) { self.pos = (self.pos + 7) & !7; }
}

fn crc8(d: &[u8]) -> u8 {
    let mut c = 0u8;
    for &b in d {
        c ^= b;
        for _ in 0..8 { c = if c & 0x80 != 0 { (c << 1) ^ 0x07 } else { c << 1 }; }
    }
    c
}

fn crc16(d: &[u8]) -> u16 {
    let mut c = 0u16;
    for &b in d {
        c ^= (b as u16) << 8;
        for _ in 0..8 { c = if c & 0x8000 != 0 { (c << 1) ^ 0x8005 } else { c << 1 }; }
    }
    c
}

/// Decode FLAC frames until we have `want` samples per channel. Returns the samples
/// (interleaved: left, right, left, right...) and how many input bytes were used.
/// `bits_default` is the sample size frames may leave out (CHD audio is 16-bit).
pub fn decode(input: &[u8], channels: usize, want: usize) -> Result<(Vec<i16>, usize), String> {
    let mut start = 0usize;
    if input.starts_with(b"fLaC") {
        // skip the metadata blocks: 1 bit "last block", 7 bits type, 24 bits length
        start = 4;
        loop {
            let h = input.get(start..start + 4).ok_or("flac: header ended too soon")?;
            let len = u32::from_be_bytes([0, h[1], h[2], h[3]]) as usize;
            start += 4 + len;
            if h[0] & 0x80 != 0 { break; }
        }
    }
    let mut out = Vec::with_capacity(want * channels);
    let mut pos = start;
    while out.len() < want * channels {
        pos = frame(input, pos, channels, &mut out)?;
    }
    out.truncate(want * channels);
    Ok((out, pos))
}

/// Decode one frame that starts at byte `at`; returns where the next one starts.
fn frame(input: &[u8], at: usize, channels: usize, out: &mut Vec<i16>) -> Result<usize, String> {
    let mut b = Bits { data: input, pos: at * 8 };
    if b.get(14)? != 0x3ffe { return Err("flac: lost track of the frames (no sync code)".into()); }
    b.get(1)?; // reserved
    b.get(1)?; // fixed or variable block sizes (doesn't matter for decoding)
    let bs_code = b.get(4)?;
    let sr_code = b.get(4)?;
    let ch_code = b.get(4)?;
    let size_code = b.get(3)?;
    b.get(1)?;
    // frame/sample number, stored like UTF-8 (1 to 7 bytes); we don't need its value
    let first = b.get(8)?;
    let extra = (first as u8).leading_ones();
    if extra == 1 || extra > 7 { return Err("flac: bad frame number".into()); }
    for _ in 1..extra.max(1) { if b.get(8)? & 0xc0 != 0x80 { return Err("flac: bad frame number".into()); } }
    let block = match bs_code {
        1 => 192,
        2..=5 => 576 << (bs_code - 2),
        6 => b.get(8)? as usize + 1,
        7 => b.get(16)? as usize + 1,
        8..=15 => 256 << (bs_code - 8),
        _ => return Err("flac: reserved block size".into()),
    };
    match sr_code { 12 => { b.get(8)?; } 13 | 14 => { b.get(16)?; } 15 => return Err("flac: bad sample rate".into()), _ => {} }
    let bps: u32 = match size_code { 0 => 16, 1 => 8, 2 => 12, 4 => 16, 5 => 20, 6 => 24, 7 => 32, _ => return Err("flac: reserved sample size".into()) };
    if bps != 16 { return Err(format!("flac: {bps}-bit audio (only 16-bit is used on CDs)")); }
    let n_ch = if ch_code < 8 { ch_code as usize + 1 } else if ch_code <= 10 { 2 } else { return Err("flac: reserved channel layout".into()) };
    if n_ch != channels { return Err(format!("flac: {n_ch} channels, expected {channels}")); }
    let hdr_end = b.byte_pos();
    if crc8(&input[at..hdr_end]) != b.get(8)? as u8 { return Err("flac: frame header checksum is wrong".into()); }

    // each channel's samples
    let mut chans: Vec<Vec<i32>> = Vec::with_capacity(n_ch);
    for c in 0..n_ch {
        // the "side" channel (difference of left and right) needs one more bit
        let side = matches!((ch_code, c), (8, 1) | (9, 0) | (10, 1));
        chans.push(subframe(&mut b, block, bps + side as u32)?);
    }
    b.align();
    let end = b.byte_pos();
    if crc16(&input[at..end]) != b.get(16)? as u16 { return Err("flac: frame checksum is wrong".into()); }

    // undo the stereo tricks
    if ch_code >= 8 {
        let (a, c) = chans.split_at_mut(1);
        let (x, y) = (&mut a[0], &mut c[0]);
        for i in 0..block {
            let (l, r) = match ch_code {
                8 => (x[i], x[i] - y[i]),             // left + side: right = left - side
                9 => (x[i] + y[i], y[i]),             // side + right: left = side + right
                _ => {                                 // mid + side
                    let mid = (x[i] << 1) | (y[i] & 1);
                    ((mid + y[i]) >> 1, (mid - y[i]) >> 1)
                }
            };
            x[i] = l;
            y[i] = r;
        }
    }
    for i in 0..block {
        for ch in &chans { out.push(ch[i].clamp(-32768, 32767) as i16); }
    }
    Ok(end + 2)
}

/// One channel of one frame.
fn subframe(b: &mut Bits, block: usize, mut bps: u32) -> Result<Vec<i32>, String> {
    if b.get(1)? != 0 { return Err("flac: bad subframe padding".into()); }
    let kind = b.get(6)?;
    // "wasted bits": every sample had this many zero bits at the bottom
    let wasted = if b.get(1)? == 1 { b.unary()? + 1 } else { 0 };
    if wasted >= bps { return Err("flac: too many wasted bits".into()); }
    bps -= wasted;
    let mut s: Vec<i32> = Vec::with_capacity(block);
    match kind {
        0 => { let v = b.signed(bps)?; s.resize(block, v); } // CONSTANT: one value for the whole block
        1 => { for _ in 0..block { s.push(b.signed(bps)?); } } // VERBATIM: just the samples
        8..=12 => {
            // FIXED: one of 5 built-in guessing formulas
            let order = (kind - 8) as usize;
            for _ in 0..order { s.push(b.signed(bps)?); }
            residual(b, block, order, &mut s)?;
            for i in order..block {
                let p: i64 = match order {
                    0 => 0,
                    1 => s[i - 1] as i64,
                    2 => 2 * s[i - 1] as i64 - s[i - 2] as i64,
                    3 => 3 * s[i - 1] as i64 - 3 * s[i - 2] as i64 + s[i - 3] as i64,
                    _ => 4 * s[i - 1] as i64 - 6 * s[i - 2] as i64 + 4 * s[i - 3] as i64 - s[i - 4] as i64,
                };
                s[i] = (s[i] as i64 + p) as i32;
            }
        }
        32..=63 => {
            // LPC: the encoder worked out its own guessing formula and stored it
            let order = (kind - 31) as usize;
            for _ in 0..order { s.push(b.signed(bps)?); }
            let precision = b.get(4)? + 1;
            if precision == 16 { return Err("flac: bad coefficient precision".into()); }
            let shift = b.signed(5)?;
            if shift < 0 { return Err("flac: negative LPC shift".into()); }
            let coefs: Vec<i64> = (0..order).map(|_| b.signed(precision).map(|v| v as i64)).collect::<Result<_, _>>()?;
            residual(b, block, order, &mut s)?;
            for i in order..block {
                let mut sum = 0i64;
                for (j, c) in coefs.iter().enumerate() { sum += c * s[i - 1 - j] as i64; }
                s[i] = (s[i] as i64 + (sum >> shift)) as i32;
            }
        }
        _ => return Err("flac: reserved subframe type".into()),
    }
    if wasted > 0 { for v in &mut s { *v <<= wasted; } }
    Ok(s)
}

/// The "how wrong was the guess" numbers, Rice coded, appended to `s`.
fn residual(b: &mut Bits, block: usize, order: usize, s: &mut Vec<i32>) -> Result<(), String> {
    let method = b.get(2)?;
    if method > 1 { return Err("flac: reserved residual coding".into()); }
    let (param_bits, escape) = if method == 0 { (4, 15) } else { (5, 31) };
    let porder = b.get(4)?;
    let parts = 1usize << porder;
    if block % parts != 0 || block / parts < order { return Err("flac: bad partition order".into()); }
    for p in 0..parts {
        let n = block / parts - if p == 0 { order } else { 0 };
        let k = b.get(param_bits)?;
        if k == escape {
            // this partition is stored as plain numbers of a fixed size
            let bits = b.get(5)?;
            for _ in 0..n { s.push(b.signed(bits)?); }
        } else {
            for _ in 0..n {
                let q = b.unary()?;
                let v = (q << k) | b.get(k)?;
                // "zigzag": 0, -1, 1, -2, 2 ... are stored as 0, 1, 2, 3, 4 ...
                s.push(((v >> 1) as i32) ^ -((v & 1) as i32));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// the same made-up stereo sound the test files were made from (tests/vectors/README)
    fn test_pcm(n: usize) -> Vec<i16> {
        let mut x = 1u32;
        let mut out = Vec::new();
        for i in 0..n as i32 {
            x = x.wrapping_mul(1103515245).wrapping_add(12345);
            let noise = ((x >> 16) & 0x3f) as i32 - 32;
            // a triangle wave plus a little noise on the left, a slower ramp on the right
            let tri = ((i * 3) % 2000 - 1000) * 20;
            out.push((tri + noise) as i16);
            out.push(((i * 11) % 30000 - 15000) as i16);
        }
        out
    }

    fn check(file: &[u8]) {
        let want = test_pcm(5000);
        let (got, used) = decode(file, 2, 5000).unwrap();
        assert_eq!(got.len(), want.len());
        let bad = got.iter().zip(&want).position(|(a, b)| a != b);
        assert_eq!(bad, None, "first difference at sample {bad:?}");
        assert_eq!(used, file.len());
    }

    #[test]
    fn ffmpeg_fixed_predictors() {
        // ffmpeg -compression_level 0 (fixed predictors, independent/mid-side stereo)
        check(include_bytes!("../../tests/vectors/flac_level0.flac"));
    }

    #[test]
    fn ffmpeg_lpc() {
        // ffmpeg -compression_level 8 (LPC up to order 12)
        check(include_bytes!("../../tests/vectors/flac_level8.flac"));
    }

    #[test]
    fn ffmpeg_stereo_modes() {
        // ffmpeg -ch_mode left_side / right_side / mid_side / indep
        check(include_bytes!("../../tests/vectors/flac_left_side.flac"));
        check(include_bytes!("../../tests/vectors/flac_right_side.flac"));
        check(include_bytes!("../../tests/vectors/flac_mid_side.flac"));
        check(include_bytes!("../../tests/vectors/flac_indep.flac"));
    }

    #[test]
    fn silence_and_damage() {
        // silence compresses to CONSTANT subframes
        let f = include_bytes!("../../tests/vectors/flac_silence.flac");
        let (got, _) = decode(f, 2, 4096).unwrap();
        assert!(got.iter().all(|&v| v == 0));
        // a flipped bit is caught by the checksums
        let mut bad = include_bytes!("../../tests/vectors/flac_level8.flac").to_vec();
        let n = bad.len();
        bad[n - 100] ^= 0x10;
        assert!(decode(&bad, 2, 5000).is_err());
        // asking for more than there is fails cleanly
        assert!(decode(f, 2, 1_000_000).is_err());
    }
}
