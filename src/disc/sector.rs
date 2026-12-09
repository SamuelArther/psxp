//! Building whole 2352-byte CD sectors out of just their data.
//!
//! Some disc image formats (.iso, and some tracks inside .chd files) only keep the 2048
//! bytes of data in each sector and throw away the rest. The CD-ROM chip wants the whole
//! raw sector, so we rebuild it the way a CD factory would:
//!
//! ```text
//!   0..12     sync pattern: 00 FF FF FF FF FF FF FF FF FF FF 00
//!   12..16    header: minute, second, frame (in BCD), mode (1 or 2)
//!   Mode 1:   16..2064 data, 2064..2068 EDC, 2068..2076 zero, 2076..2352 ECC
//!   Mode 2:   16..24 subheader (4 bytes, twice), then
//!             Form 1: 24..2072 data, 2072..2076 EDC, 2076..2352 ECC
//!             Form 2: 24..2348 data, 2348..2352 EDC (no ECC: used for video/audio)
//! ```
//!
//! EDC ("error detection code") is a 32-bit checksum. ECC ("error correction code") is
//! 276 bytes of extra parity that let a CD player rebuild scratched bytes. Both follow the
//! CD-ROM standard (ECMA-130, Annex A and B).

pub const SYNC: [u8; 12] = [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0];

/// One raw sector.
pub type Raw = [u8; 2352];

// ----- EDC: a CRC with the polynomial x^32 + x^31 + x^16 + x^15 + x^4 + x^3 + x + 1 -----

const EDC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut e = i as u32;
        let mut k = 0;
        while k < 8 {
            e = (e >> 1) ^ if e & 1 != 0 { 0xd801_8001 } else { 0 };
            k += 1;
        }
        t[i] = e;
        i += 1;
    }
    t
};

/// The EDC checksum of some bytes.
pub fn edc(data: &[u8]) -> u32 {
    let mut e = 0u32;
    for &b in data {
        e = (e >> 8) ^ EDC_TABLE[((e ^ b as u32) & 0xff) as usize];
    }
    e
}

// ----- ECC: Reed-Solomon parity over GF(2^8) -----

/// ECC_F[x] = x times 2 in the Galois field (shift left, and fold the 9th bit back in).
const ECC_F: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = ((i << 1) ^ if i & 0x80 != 0 { 0x11d } else { 0 }) as u8;
        i += 1;
    }
    t
};
/// ECC_B undoes "x xor 2x" (so it divides by 3 in the field).
const ECC_B: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i ^ ECC_F[i] as usize] = i as u8;
        i += 1;
    }
    t
};

/// Work out one set of parity bytes (P or Q). The sector's bytes from offset 12 on are seen
/// as a grid; each parity pair covers one diagonal/column of it.
fn ecc_block(s: &mut Raw, majors: usize, minors: usize, major_mult: usize, minor_inc: usize, dest: usize) {
    let size = majors * minors;
    for major in 0..majors {
        let mut index = (major >> 1) * major_mult + (major & 1);
        let (mut a, mut b) = (0u8, 0u8);
        for _ in 0..minors {
            let v = s[12 + index];
            index += minor_inc;
            if index >= size { index -= size; }
            a ^= v;
            b ^= v;
            a = ECC_F[a as usize];
        }
        a = ECC_B[(ECC_F[a as usize] ^ b) as usize];
        s[dest + major] = a;
        s[dest + major + majors] = a ^ b;
    }
}

/// Fill in a sector's ECC (bytes 2076..2352). Mode 2 Form 1 sectors work it out as if the
/// 4 header bytes were zero (`zero_address`), so the same data gives the same parity
/// wherever it sits on the disc. Mode 1 uses the real header.
pub fn ecc_generate(s: &mut Raw, zero_address: bool) {
    let saved = [s[12], s[13], s[14], s[15]];
    if zero_address { s[12..16].fill(0); }
    ecc_block(s, 86, 24, 2, 86, 0x81c); // P parity: 86 columns of 24 bytes
    ecc_block(s, 52, 43, 86, 88, 0x8c8); // Q parity: 52 diagonals of 43 bytes
    s[12..16].copy_from_slice(&saved);
}

/// Does the stored ECC match what we'd compute?
#[allow(dead_code)] // (used by the tests)
pub fn ecc_ok(s: &Raw, zero_address: bool) -> bool {
    let mut copy = *s;
    ecc_generate(&mut copy, zero_address);
    copy[0x81c..] == s[0x81c..]
}

fn to_bcd(v: u32) -> u8 { (((v / 10) << 4) | (v % 10)) as u8 }

/// Sync bytes and the header (minute, second, frame, mode). LBA 0 is 00:02:00.
pub fn header(s: &mut Raw, lba: u32, mode: u8) {
    s[0..12].copy_from_slice(&SYNC);
    let t = lba + 150;
    s[12] = to_bcd(t / 75 / 60);
    s[13] = to_bcd(t / 75 % 60);
    s[14] = to_bcd(t % 75);
    s[15] = mode;
}

/// A Mode 1 sector (plain computer CD-ROM) around 2048 bytes of data.
pub fn mode1(lba: u32, data: &[u8]) -> Box<Raw> {
    let mut s = Box::new([0u8; 2352]);
    header(&mut s, lba, 1);
    s[16..2064].copy_from_slice(&data[..2048]);
    let e = edc(&s[0..2064]);
    s[2064..2068].copy_from_slice(&e.to_le_bytes());
    ecc_generate(&mut s, false);
    s
}

/// A Mode 2 Form 1 sector (what PlayStation discs use for files) around 2048 bytes of data.
pub fn mode2_form1(lba: u32, subheader: [u8; 4], data: &[u8]) -> Box<Raw> {
    let mut s = Box::new([0u8; 2352]);
    header(&mut s, lba, 2);
    s[16..20].copy_from_slice(&subheader);
    s[20..24].copy_from_slice(&subheader);
    s[24..2072].copy_from_slice(&data[..2048]);
    let e = edc(&s[16..2072]);
    s[2072..2076].copy_from_slice(&e.to_le_bytes());
    ecc_generate(&mut s, true);
    s
}

/// A Mode 2 Form 2 sector (video/XA audio) around 2324 bytes of data.
pub fn mode2_form2(lba: u32, subheader: [u8; 4], data: &[u8]) -> Box<Raw> {
    let mut s = Box::new([0u8; 2352]);
    header(&mut s, lba, 2);
    s[16..20].copy_from_slice(&subheader);
    s[20..24].copy_from_slice(&subheader);
    s[24..2348].copy_from_slice(&data[..2324]);
    let e = edc(&s[16..2348]);
    s[2348..2352].copy_from_slice(&e.to_le_bytes());
    s
}

/// A Mode 2 sector where we have everything after the header (2336 bytes: subheader, data,
/// EDC and ECC already there). Just put the sync and header back on.
pub fn mode2_body(lba: u32, body: &[u8]) -> Box<Raw> {
    let mut s = Box::new([0u8; 2352]);
    header(&mut s, lba, 2);
    s[16..2352].copy_from_slice(&body[..2336]);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edc_known_value() {
        // the standard "check" input for CRCs; this CRC (reflected 0xD8018001, start 0,
        // no final xor) gives 0x6EC2EDC4 for it
        assert_eq!(edc(b"123456789"), 0x6ec2_edc4);
        assert_eq!(edc(&[]), 0);
    }

    #[test]
    fn ecc_round_trip_and_detects_damage() {
        let data: Vec<u8> = (0..2048u32).map(|i| (i * 7 + 3) as u8).collect();
        let s = mode1(1234, &data);
        assert!(ecc_ok(&s, false));
        let mut bad = *s;
        bad[100] ^= 1;
        assert!(!ecc_ok(&bad, false));
        let f1 = mode2_form1(16, [0, 0, 8, 0], &data);
        assert!(ecc_ok(&f1, true));
        // form 1 ECC ignores the address, so it isn't the same as Mode-1 style ECC
        assert!(!ecc_ok(&f1, false));
        assert_eq!(&f1[12..16], &[0x00, 0x02, 0x16, 0x02]);
    }
}
