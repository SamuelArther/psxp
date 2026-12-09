//! SHA-1, written from the standard (FIPS 180-4, section 6.1).
//!
//! A CHD file stores the SHA-1 "fingerprint" of everything it holds, so we can check that
//! we unpacked every byte right. SHA-1 chops the data into 64-byte blocks and stirs each one
//! into five 32-bit numbers; at the end those 20 bytes are the fingerprint. Change any bit
//! of the data and the fingerprint comes out completely different.

pub struct Sha1 {
    h: [u32; 5],
    /// bytes waiting for a full 64-byte block
    block: [u8; 64],
    used: usize,
    /// how many bytes went in so far
    total: u64,
}

impl Sha1 {
    pub fn new() -> Sha1 {
        // the starting values from the standard (section 5.3.1)
        Sha1 { h: [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476, 0xc3d2_e1f0], block: [0; 64], used: 0, total: 0 }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        while !data.is_empty() {
            let n = (64 - self.used).min(data.len());
            self.block[self.used..self.used + n].copy_from_slice(&data[..n]);
            self.used += n;
            data = &data[n..];
            if self.used == 64 {
                let b = self.block;
                self.compress(&b);
                self.used = 0;
            }
        }
    }

    pub fn finish(mut self) -> [u8; 20] {
        // padding: a 1 bit, zeros, then the length in bits as a 64-bit number, so the
        // whole thing is a multiple of 64 bytes (section 5.1.1)
        let bits = self.total * 8;
        self.update(&[0x80]);
        while self.used != 56 { self.update(&[0]); }
        self.update(&bits.to_be_bytes());
        let mut out = [0u8; 20];
        for (i, v) in self.h.iter().enumerate() { out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes()); }
        out
    }

    /// Stir one 64-byte block in (section 6.1.2).
    fn compress(&mut self, b: &[u8; 64]) {
        let mut w = [0u32; 80];
        for t in 0..16 { w[t] = u32::from_be_bytes([b[t * 4], b[t * 4 + 1], b[t * 4 + 2], b[t * 4 + 3]]); }
        for t in 16..80 { w[t] = (w[t - 3] ^ w[t - 8] ^ w[t - 14] ^ w[t - 16]).rotate_left(1); }
        let [mut a, mut bb, mut c, mut d, mut e] = self.h;
        for (t, &wt) in w.iter().enumerate() {
            // four kinds of rounds, 20 each, with their own mixing function and constant
            let (f, k) = match t {
                0..=19 => ((bb & c) | (!bb & d), 0x5a82_7999),
                20..=39 => (bb ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((bb & c) | (bb & d) | (c & d), 0x8f1b_bcdc),
                _ => (bb ^ c ^ d, 0xca62_c1d6),
            };
            let tmp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wt);
            e = d;
            d = c;
            c = bb.rotate_left(30);
            bb = a;
            a = tmp;
        }
        for (h, v) in self.h.iter_mut().zip([a, bb, c, d, e]) { *h = h.wrapping_add(v); }
    }
}

/// The fingerprint of one piece of data.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut s = Sha1::new();
    s.update(data);
    s.finish()
}

pub fn hex(d: &[u8]) -> String { d.iter().map(|b| format!("{b:02x}")).collect() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_answers() {
        // the examples that come with the standard
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(&sha1(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
        // a million "a"s, fed in uneven pieces
        let mut s = Sha1::new();
        let a = [b'a'; 1000];
        for i in 0..2000 { s.update(&a[..if i % 2 == 0 { 333 } else { 667 }]); s.update(&a[..0]); }
        assert_eq!(hex(&s.finish()), "34aa973cd4c4daa4f61eeb2bdbad27316534016f");
    }
}
