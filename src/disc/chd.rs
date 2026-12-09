//! CHD disc images ("Compressed Hunks of Data", from the MAME project; made by `chdman`).
//!
//! A CHD cuts the disc into "hunks" (for CDs: 8 sectors of 2448 bytes = 2352 sector bytes
//! + 96 subcode bytes each) and squeezes every hunk with whichever compressor did best.
//! A "map" says where each hunk lives in the file and how it was squeezed, and "metadata"
//! entries describe the CD's tracks.
//!
//! File layout (version 5, all numbers big-endian):
//! ```text
//!   0   "MComprHD"          8   header length (124)   12  version (5)
//!   16  4 compressors, as four-letter codes ("cdlz", "cdzl", "cdfl", ...; 0 = none)
//!   32  logical size (bytes of the uncompressed disc)
//!   40  where the map is     48  where the metadata starts
//!   56  bytes per hunk       60  bytes per "unit" (one CD frame: 2448)
//!   64  SHA-1 of the data    84  SHA-1 of data + metadata   104 parent's SHA-1
//! ```
//! Versions 3 and 4 (older chdman) have a simpler header and an uncompressed map; they
//! are read too.
//!
//! A "child" CHD can store only the hunks that differ from a "parent" CHD; for the rest
//! it points into the parent. We look for the parent next to the child.

use super::{flac, inflate, lzma, sector, sha1, zstd, Disc, Track, RAW_SECTOR};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

type R<T> = Result<T, String>;

/// One CD frame inside a CHD: the 2352-byte sector plus 96 bytes of subcode.
const FRAME: usize = 2448;
const SUBCODE: usize = 96;

// codec four-letter codes
const fn tag(s: &[u8; 4]) -> u32 { u32::from_be_bytes(*s) }
const ZLIB: u32 = tag(b"zlib");
const LZMA: u32 = tag(b"lzma");
const ZSTD: u32 = tag(b"zstd");
const FLAC: u32 = tag(b"flac");
const CDZL: u32 = tag(b"cdzl");
const CDLZ: u32 = tag(b"cdlz");
const CDZS: u32 = tag(b"cdzs");
const CDFL: u32 = tag(b"cdfl");

fn codec_name(c: u32) -> String {
    if c == 0 { return "none".into(); }
    String::from_utf8_lossy(&c.to_be_bytes()).into_owned()
}

/// How one hunk is stored.
#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    /// squeezed with compressor 0..3 (from the header's list)
    Codec(u8),
    /// stored as-is
    Plain,
    /// same as another hunk in this file (`offset` = that hunk's number)
    SameAs,
    /// in the parent CHD (`offset` = where, in units (v5) or hunks (v3/v4))
    Parent,
    /// (v3/v4) the whole hunk is one 8-byte value repeated (`offset` = the value)
    Mini,
    /// (v3/v4) squeezed with raw DEFLATE
    OldZlib,
    /// nothing written: all zeros
    Zero,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    how: How,
    length: u32,
    offset: u64,
    /// v5: CRC-16 of the unpacked hunk; v3/v4: CRC-32 (None = not checked)
    crc: Option<u32>,
}

/// The general CHD reader: header, map, and unpacking hunks. Knows nothing about CDs.
pub struct ChdFile {
    file: File,
    version: u32,
    hunk_bytes: u32,
    unit_bytes: u32,
    logical: u64,
    codecs: [u32; 4],
    meta_offset: u64,
    map: Vec<Entry>,
    sha1: [u8; 20],
    /// fingerprint of just the unpacked data (v4/v5 have it; zero if not)
    raw_sha1: [u8; 20],
    parent_sha1: [u8; 20],
    parent: Option<Box<ChdFile>>,
    /// the last few unpacked hunks, newest first
    cache: Vec<(u32, Vec<u8>)>,
}

fn be32(b: &[u8], o: usize) -> u32 { u32::from_be_bytes(b[o..o + 4].try_into().unwrap()) }
fn be64(b: &[u8], o: usize) -> u64 { u64::from_be_bytes(b[o..o + 8].try_into().unwrap()) }

impl ChdFile {
    pub fn open(path: &Path) -> R<ChdFile> {
        let mut file = File::open(path).map_err(|e| format!("couldn't open {}: {e}", path.display()))?;
        let mut h = [0u8; 124];
        let n = file.read(&mut h).map_err(|e| e.to_string())?;
        if n < 16 || &h[0..8] != b"MComprHD" { return Err("not a CHD file (no MComprHD tag)".into()); }
        let version = be32(&h, 12);
        let hlen = be32(&h, 8) as usize;
        if n < hlen.min(124) { return Err("CHD header is cut short".into()); }
        let mut c = ChdFile {
            file, version, hunk_bytes: 0, unit_bytes: 0, logical: 0, codecs: [0; 4],
            meta_offset: 0, map: vec![], sha1: [0; 20], raw_sha1: [0; 20], parent_sha1: [0; 20], parent: None, cache: vec![],
        };
        match version {
            5 => {
                for i in 0..4 { c.codecs[i] = be32(&h, 16 + i * 4); }
                c.logical = be64(&h, 32);
                let map_offset = be64(&h, 40);
                c.meta_offset = be64(&h, 48);
                c.hunk_bytes = be32(&h, 56);
                c.unit_bytes = be32(&h, 60);
                c.raw_sha1.copy_from_slice(&h[64..84]);
                c.sha1.copy_from_slice(&h[84..104]);
                c.parent_sha1.copy_from_slice(&h[104..124]);
                if c.hunk_bytes == 0 || c.unit_bytes == 0 { return Err("CHD header has a zero hunk size".into()); }
                let hunks = c.logical.div_ceil(c.hunk_bytes as u64) as u32;
                c.map = if c.codecs[0] == 0 { c.read_plain_map_v5(map_offset, hunks)? } else { c.read_map_v5(map_offset, hunks)? };
            }
            3 | 4 => {
                let flags = be32(&h, 16);
                let compression = be32(&h, 20);
                let hunks = be32(&h, 24);
                c.logical = be64(&h, 28);
                c.meta_offset = be64(&h, 36);
                if version == 3 {
                    c.hunk_bytes = be32(&h, 76);
                    c.sha1.copy_from_slice(&h[80..100]);
                    c.parent_sha1.copy_from_slice(&h[100..120]);
                } else {
                    c.hunk_bytes = be32(&h, 44);
                    c.sha1.copy_from_slice(&h[48..68]);
                    c.parent_sha1.copy_from_slice(&h[68..88]);
                    c.raw_sha1.copy_from_slice(&h[88..108]);
                }
                if flags & 1 == 0 { c.parent_sha1 = [0; 20]; }
                // (v3/v4 have no unit size; CD images are always 2448-byte frames)
                c.unit_bytes = if c.hunk_bytes as usize % FRAME == 0 { FRAME as u32 } else { c.hunk_bytes };
                if compression > 2 { return Err(format!("this CHD v{version} uses compression type {compression} (A/V), which isn't for discs")); }
                c.codecs[0] = if compression == 0 { 0 } else { ZLIB };
                c.map = c.read_map_v3(hlen as u64, hunks)?;
            }
            1 | 2 => return Err(format!("CHD version {version} is very old; convert it with a newer chdman (chdman copy)")),
            v => return Err(format!("unknown CHD version {v}")),
        }
        // a "child" CHD needs its parent for some hunks
        let needs_parent = c.map.iter().any(|e| e.how == How::Parent);
        if needs_parent || c.parent_sha1 != [0; 20] {
            match find_parent(path, &c.parent_sha1) {
                Some(p) => c.parent = Some(Box::new(p)),
                None if needs_parent => return Err(format!(
                    "this CHD only stores the differences from a \"parent\" CHD (SHA-1 {}), and the parent isn't in the same folder. Put the parent .chd next to it.",
                    c.parent_sha1.iter().map(|b| format!("{b:02x}")).collect::<String>())),
                None => {}
            }
        }
        Ok(c)
    }

    fn read_at(&mut self, offset: u64, len: usize) -> R<Vec<u8>> {
        let mut buf = vec![0u8; len];
        self.file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
        self.file.read_exact(&mut buf).map_err(|e| format!("CHD file is cut short ({e})"))?;
        Ok(buf)
    }

    /// v5 with no compressors: the map is just one 4-byte number per hunk (where it is,
    /// counted in hunks; 0 = not written).
    fn read_plain_map_v5(&mut self, at: u64, hunks: u32) -> R<Vec<Entry>> {
        let raw = self.read_at(at, hunks as usize * 4)?;
        Ok((0..hunks as usize).map(|i| {
            let v = be32(&raw, i * 4) as u64;
            if v == 0 { Entry { how: How::Zero, length: 0, offset: 0, crc: None } }
            else { Entry { how: How::Plain, length: self.hunk_bytes, offset: v * self.hunk_bytes as u64, crc: None } }
        }).collect())
    }

    /// v3/v4: 16 bytes per hunk: offset(8) crc32(4) length(2+1) flags(1)
    fn read_map_v3(&mut self, at: u64, hunks: u32) -> R<Vec<Entry>> {
        let raw = self.read_at(at, hunks as usize * 16)?;
        let mut map = Vec::with_capacity(hunks as usize);
        for i in 0..hunks as usize {
            let e = &raw[i * 16..i * 16 + 16];
            let offset = be64(e, 0);
            let crc = be32(e, 8);
            let length = u16::from_be_bytes([e[12], e[13]]) as u32 | (e[14] as u32) << 16;
            let flags = e[15];
            let how = match flags & 15 {
                1 => How::OldZlib,
                2 => How::Plain,
                3 => How::Mini,
                4 => How::SameAs,
                5 => How::Parent,
                0 => How::Zero,
                t => return Err(format!("CHD map entry type {t} isn't supported")),
            };
            let crc = if flags & 0x10 != 0 || matches!(how, How::SameAs | How::Parent | How::Zero) { None } else { Some(crc) };
            map.push(Entry { how, length, offset, crc });
        }
        Ok(map)
    }

    /// v5 compressed map. Layout:
    ///   16-byte header: compressed size(4), first hunk's file offset(6), CRC-16 of the
    ///   unpacked map(2), bit widths for lengths / self refs / parent refs (1 each), 0
    ///   then a bit stream (highest bit first):
    ///   1. a 16-symbol Huffman code
    ///   2. each hunk's storage type, Huffman coded, with run-length shortcuts
    ///   3. each hunk's length+CRC or reference number, in fixed bit widths
    fn read_map_v5(&mut self, at: u64, hunks: u32) -> R<Vec<Entry>> {
        let h = self.read_at(at, 16)?;
        let map_bytes = be32(&h, 0) as usize;
        let mut first = 0u64;
        for &b in &h[4..10] { first = (first << 8) | b as u64; }
        let map_crc = u16::from_be_bytes([h[10], h[11]]);
        let (len_bits, self_bits, parent_bits) = (h[12] as u32, h[13] as u32, h[14] as u32);
        let data = self.read_at(at + 16, map_bytes)?;
        let mut b = MsbBits { d: &data, pos: 0 };
        let huff = MapHuffman::read(&mut b)?;

        // pass 1: storage types
        let mut kinds = vec![0u8; hunks as usize];
        let mut last = 0u8;
        let mut repeat = 0u32;
        for k in kinds.iter_mut() {
            if repeat > 0 { *k = last; repeat -= 1; continue; }
            let v = huff.decode(&mut b)?;
            match v {
                RLE_SMALL => { *k = last; repeat = 2 + huff.decode(&mut b)? as u32; }
                RLE_LARGE => {
                    *k = last;
                    repeat = 2 + 16 + ((huff.decode(&mut b)? as u32) << 4);
                    repeat += huff.decode(&mut b)? as u32;
                }
                _ => { *k = v; last = v; }
            }
        }

        // pass 2: where each hunk is
        let mut map = Vec::with_capacity(hunks as usize);
        let mut cur = first;
        let mut last_self = 0u64;
        let mut last_parent = 0u64;
        let units_per_hunk = (self.hunk_bytes / self.unit_bytes) as u64;
        let mut raw = Vec::with_capacity(hunks as usize * 12); // for the CRC check
        for (n, &k) in kinds.iter().enumerate() {
            let mut e = Entry { how: How::Zero, length: 0, offset: cur, crc: None };
            let mut kind = k;
            match k {
                0..=3 => {
                    e.how = How::Codec(k);
                    e.length = b.get(len_bits)?;
                    cur += e.length as u64;
                    e.crc = Some(b.get(16)?);
                }
                NONE => {
                    e.how = How::Plain;
                    e.length = self.hunk_bytes;
                    cur += e.length as u64;
                    e.crc = Some(b.get(16)?);
                }
                SELF => { e.how = How::SameAs; e.offset = b.get(self_bits)? as u64; last_self = e.offset; }
                PARENT => { e.how = How::Parent; e.offset = b.get(parent_bits)? as u64; last_parent = e.offset; }
                // shortcuts for common references
                SELF_1 | SELF_0 => {
                    if k == SELF_1 { last_self += 1; }
                    kind = SELF;
                    e.how = How::SameAs; e.offset = last_self;
                }
                PARENT_SELF => {
                    kind = PARENT;
                    e.how = How::Parent;
                    e.offset = n as u64 * units_per_hunk;
                    last_parent = e.offset;
                }
                PARENT_1 | PARENT_0 => {
                    if k == PARENT_1 { last_parent += units_per_hunk; }
                    kind = PARENT;
                    e.how = How::Parent; e.offset = last_parent;
                }
                _ => return Err(format!("CHD map has unknown hunk type {k}")),
            }
            // the map's CRC is over 12 bytes per hunk: type, length(3), offset(6), crc(2)
            raw.push(kind);
            raw.extend_from_slice(&e.length.to_be_bytes()[1..]);
            raw.extend_from_slice(&e.offset.to_be_bytes()[2..]);
            raw.extend_from_slice(&(e.crc.unwrap_or(0) as u16).to_be_bytes());
            map.push(e);
        }
        if crc16(&raw) != map_crc { return Err("CHD map is damaged (checksum mismatch)".into()); }
        Ok(map)
    }

    /// Get hunk `n`, unpacked.
    pub fn hunk(&mut self, n: u32) -> R<&[u8]> {
        if let Some(i) = self.cache.iter().position(|(h, _)| *h == n) {
            let item = self.cache.remove(i);
            self.cache.insert(0, item);
            return Ok(&self.cache[0].1);
        }
        let data = self.unpack(n)?;
        if self.cache.len() >= 16 { self.cache.pop(); }
        self.cache.insert(0, (n, data));
        Ok(&self.cache[0].1)
    }

    fn unpack(&mut self, n: u32) -> R<Vec<u8>> {
        let e = *self.map.get(n as usize).ok_or_else(|| format!("hunk {n} is past the end of the CHD"))?;
        let hb = self.hunk_bytes as usize;
        let data = match e.how {
            How::Zero => match self.parent.as_mut() {
                // (an unwritten hunk in a child CHD means "same as the parent")
                Some(p) if self.version == 5 && self.codecs[0] == 0 => p.read_bytes(n as u64 * hb as u64, hb)?,
                _ => vec![0; hb],
            },
            How::Plain => self.read_at(e.offset, hb)?,
            How::Mini => e.offset.to_be_bytes().iter().copied().cycle().take(hb).collect(),
            How::SameAs => {
                if e.offset >= n as u64 { return Err("CHD hunk points forward to itself".into()); }
                self.hunk(e.offset as u32)?.to_vec()
            }
            How::Parent => {
                let unit = self.unit_bytes as u64;
                let p = self.parent.as_mut().ok_or("CHD needs its parent")?;
                // v5 counts in units (CD frames); v3/v4 count whole hunks
                if self.version == 5 { p.read_bytes(e.offset * unit, hb)? } else { p.hunk(e.offset as u32)?.to_vec() }
            }
            How::OldZlib => {
                let src = self.read_at(e.offset, e.length as usize)?;
                exact(inflate::inflate(&src, hb).map(|x| x.0), hb)?
            }
            How::Codec(i) => {
                let src = self.read_at(e.offset, e.length as usize)?;
                decompress(self.codecs[i as usize], &src, hb)?
            }
        };
        // check it unpacked right
        match (e.crc, self.version) {
            (Some(c), 5) if crc16(&data) as u32 != c => return Err(format!("CHD hunk {n} is damaged (CRC-16 mismatch)")),
            (Some(c), 3 | 4) if crc32(&data) != c => return Err(format!("CHD hunk {n} is damaged (CRC-32 mismatch)")),
            _ => {}
        }
        Ok(data)
    }

    /// Read bytes from anywhere in the unpacked data (may cross hunks).
    pub fn read_bytes(&mut self, offset: u64, len: usize) -> R<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        let hb = self.hunk_bytes as u64;
        let mut at = offset;
        while out.len() < len {
            let h = (at / hb) as u32;
            let o = (at % hb) as usize;
            let want = (len - out.len()).min(hb as usize - o);
            let d = self.hunk(h)?;
            out.extend_from_slice(&d[o..o + want]);
            at += want as u64;
        }
        Ok(out)
    }

    /// All metadata entries: (four-letter tag, data).
    fn metadata(&mut self) -> R<Vec<(u32, Vec<u8>)>> {
        Ok(self.metadata_flagged()?.into_iter().map(|(t, _, d)| (t, d)).collect())
    }

    /// All metadata entries: (four-letter tag, flags, data). Flag bit 0 = "part of the
    /// CHD's fingerprint".
    fn metadata_flagged(&mut self) -> R<Vec<(u32, u8, Vec<u8>)>> {
        let mut out = Vec::new();
        let mut at = self.meta_offset;
        let mut guard = 0;
        while at != 0 && guard < 10_000 {
            let h = self.read_at(at, 16)?;
            let len = (be32(&h, 4) & 0x00ff_ffff) as usize;
            out.push((be32(&h, 0), h[4], self.read_at(at + 16, len)?));
            at = be64(&h, 8);
            guard += 1;
        }
        Ok(out)
    }

    /// Unpack EVERY hunk (each one checks its own CRC) and check the whole thing against
    /// the SHA-1 fingerprints in the header. Returns a short report, or what's wrong.
    /// Only for CHD v4/v5 (v3 has no fingerprint of the raw data).
    pub fn verify(&mut self) -> R<String> {
        if self.version < 4 { return Err(format!("CHD v{} has no fingerprint to check against", self.version)); }
        let hunks = self.map.len() as u32;
        let hb = self.hunk_bytes as u64;
        let mut raw = sha1::Sha1::new();
        for n in 0..hunks {
            // the last hunk can stick out past the end of the data: that part doesn't count
            let keep = (self.logical - n as u64 * hb).min(hb) as usize;
            let d = self.hunk(n)?;
            raw.update(&d[..keep]);
        }
        let raw = raw.finish();
        if raw != self.raw_sha1 {
            return Err(format!("data SHA-1 is {}, the header says {}", sha1::hex(&raw), sha1::hex(&self.raw_sha1)));
        }
        // The overall fingerprint covers the data AND the metadata (the track list): it's
        // the SHA-1 of the data's SHA-1, followed by (tag, SHA-1 of the entry) for each
        // metadata entry flagged as part of it, sorted.
        let mut entries: Vec<[u8; 24]> = Vec::new();
        for (tag, flags, data) in self.metadata_flagged()? {
            if flags & 1 == 0 { continue; }
            let mut e = [0u8; 24];
            e[..4].copy_from_slice(&tag.to_be_bytes());
            e[4..].copy_from_slice(&sha1::sha1(&data));
            entries.push(e);
        }
        entries.sort();
        let mut all = sha1::Sha1::new();
        all.update(&raw);
        for e in &entries { all.update(e); }
        let all = all.finish();
        if all != self.sha1 {
            return Err(format!("overall SHA-1 is {}, the header says {}", sha1::hex(&all), sha1::hex(&self.sha1)));
        }
        Ok(format!("all {hunks} hunks unpack right: data SHA-1 {}, overall SHA-1 {} (both match the header)", sha1::hex(&raw), sha1::hex(&all)))
    }
}

/// A decompressor must give back exactly one hunk.
fn exact(r: R<Vec<u8>>, n: usize) -> R<Vec<u8>> {
    let v = r?;
    if v.len() != n { return Err(format!("hunk unpacked to {} bytes, expected {n}", v.len())); }
    Ok(v)
}

/// Unpack one hunk with one of the v5 codecs.
fn decompress(codec: u32, src: &[u8], hb: usize) -> R<Vec<u8>> {
    match codec {
        ZLIB => exact(inflate::inflate(src, hb).map(|x| x.0), hb),
        LZMA => exact(lzma::decompress(src, 3, 0, 2, Some(hb)), hb),
        ZSTD => exact(zstd::decompress(src, hb), hb),
        FLAC => {
            // first byte says which byte order the 16-bit samples were in
            let little = match src.first() { Some(b'L') => true, Some(b'B') => false, _ => return Err("flac hunk has no byte-order mark".into()) };
            let (pcm, _) = flac::decode(&src[1..], 2, hb / 4)?;
            Ok(pcm.iter().flat_map(|s| if little { s.to_le_bytes() } else { s.to_be_bytes() }).collect())
        }
        CDZL | CDLZ | CDZS => cd_codec(codec, src, hb),
        CDFL => {
            // CD audio: the 2352-byte parts as FLAC (big-endian samples), then the subcode
            // parts squeezed with DEFLATE
            let frames = hb / FRAME;
            let (pcm, used) = flac::decode(src, 2, frames * RAW_SECTOR / 4)?;
            let main: Vec<u8> = pcm.iter().flat_map(|s| s.to_be_bytes()).collect();
            let sub = exact(inflate::inflate(&src[used..], frames * SUBCODE).map(|x| x.0), frames * SUBCODE)?;
            Ok(interleave(&main, &sub, frames))
        }
        0 => Err("hunk says it's compressed, but the CHD has no compressor there".into()),
        c => Err(format!("CHD codec \"{}\" isn't supported (PSXP reads zlib, lzma, zstd, flac and their CD versions)", codec_name(c))),
    }
}

/// The cdzl / cdlz / cdzs codecs. They squeeze the 2352-byte sector parts and the 96-byte
/// subcode parts of all the frames separately:
/// ```text
///   1 bit per frame: "ECC was removed, rebuild it" (rounded up to whole bytes)
///   2 bytes (3 if the hunk is 64 KB or more): size of the squeezed sector part
///   squeezed sector parts, then squeezed subcode parts
/// ```
fn cd_codec(codec: u32, src: &[u8], hb: usize) -> R<Vec<u8>> {
    let frames = hb / FRAME;
    let len_bytes = if hb < 65536 { 2 } else { 3 };
    let ecc_bytes = frames.div_ceil(8);
    let head = ecc_bytes + len_bytes;
    if src.len() < head { return Err("CD hunk is cut short".into()); }
    let mut base_len = 0usize;
    for &b in &src[ecc_bytes..head] { base_len = (base_len << 8) | b as usize; }
    let base_src = src.get(head..head + base_len).ok_or("CD hunk is cut short")?;
    let sub_src = &src[head + base_len..];
    let (main_n, sub_n) = (frames * RAW_SECTOR, frames * SUBCODE);
    let (main, sub) = match codec {
        CDZL => (exact(inflate::inflate(base_src, main_n).map(|x| x.0), main_n)?, exact(inflate::inflate(sub_src, sub_n).map(|x| x.0), sub_n)?),
        CDLZ => (exact(lzma::decompress(base_src, 3, 0, 2, Some(main_n)), main_n)?, exact(inflate::inflate(sub_src, sub_n).map(|x| x.0), sub_n)?),
        _ => (exact(zstd::decompress(base_src, main_n), main_n)?, exact(zstd::decompress(sub_src, sub_n), sub_n)?),
    };
    let mut out = interleave(&main, &sub, frames);
    // chdman takes out the sync bytes and ECC of sectors where it can rebuild them exactly
    for f in 0..frames {
        if src[f / 8] & (1 << (f % 8)) != 0 {
            let s: &mut [u8; RAW_SECTOR] = (&mut out[f * FRAME..f * FRAME + RAW_SECTOR]).try_into().unwrap();
            s[..12].copy_from_slice(&sector::SYNC);
            // Mode 2 sectors (all PS1 data) work out their ECC as if the 4 address bytes
            // were zero (CD-ROM XA); Mode 1 sectors include them
            let mode2 = s[15] == 2;
            sector::ecc_generate(s, mode2);
        }
    }
    Ok(out)
}

/// sector parts + subcode parts -> frames of 2352 + 96
fn interleave(main: &[u8], sub: &[u8], frames: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(frames * FRAME);
    for f in 0..frames {
        out.extend_from_slice(&main[f * RAW_SECTOR..(f + 1) * RAW_SECTOR]);
        out.extend_from_slice(&sub[f * SUBCODE..(f + 1) * SUBCODE]);
    }
    out
}

/// Look in the CHD's folder for the parent: a .chd whose SHA-1 matches.
fn find_parent(child: &Path, sha1: &[u8; 20]) -> Option<ChdFile> {
    if *sha1 == [0; 20] { return None; }
    let dir = child.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p == child || !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("chd")) { continue; }
        if let Ok(c) = ChdFile::open(&p) {
            if c.sha1 == *sha1 { return Some(c); }
        }
    }
    None
}

// ---------------------------------------------------------------------------------------
// The v5 map's Huffman code
// ---------------------------------------------------------------------------------------

// hunk storage types in the v5 map
const NONE: u8 = 4;
const SELF: u8 = 5;
const PARENT: u8 = 6;
const RLE_SMALL: u8 = 7;
const RLE_LARGE: u8 = 8;
const SELF_0: u8 = 9;
const SELF_1: u8 = 10;
const PARENT_SELF: u8 = 11;
const PARENT_0: u8 = 12;
const PARENT_1: u8 = 13;

/// Bits, highest first; reading past the end gives zeros (and is caught later by the CRC).
struct MsbBits<'a> { d: &'a [u8], pos: usize }

impl MsbBits<'_> {
    fn peek(&self, n: u32) -> u32 {
        let mut v = 0u32;
        for k in 0..n as usize {
            let p = self.pos + k;
            let bit = self.d.get(p >> 3).map(|b| (b >> (7 - (p & 7))) & 1).unwrap_or(0);
            v = (v << 1) | bit as u32;
        }
        v
    }
    fn get(&mut self, n: u32) -> R<u32> {
        let v = self.peek(n);
        self.pos += n as usize;
        if self.pos > self.d.len() * 8 + 32 { return Err("CHD map is cut short".into()); }
        Ok(v)
    }
}

/// The map's Huffman code: 16 symbols, codes up to 8 bits.
struct MapHuffman { table: [(u8, u8); 256] }

impl MapHuffman {
    /// The code lengths are stored 4 bits each, with a run-length trick: a 1 means "escape":
    /// a following 1 is a real length of 1; anything else is a length to repeat
    /// (count + 3) times.
    fn read(b: &mut MsbBits) -> R<MapHuffman> {
        let mut lens = [0u8; 16];
        let mut i = 0;
        while i < 16 {
            let v = b.get(4)? as u8;
            if v != 1 { lens[i] = v; i += 1; continue; }
            let v = b.get(4)? as u8;
            if v == 1 { lens[i] = 1; i += 1; continue; }
            let n = b.get(4)? as usize + 3;
            if i + n > 16 { return Err("CHD map's Huffman table is broken".into()); }
            lens[i..i + n].fill(v);
            i += n;
        }
        if lens.iter().any(|&l| l > 8) { return Err("CHD map's Huffman code is too long".into()); }
        // MAME's canonical codes: the LONGEST codes get the lowest numbers
        let mut count = [0u32; 33];
        for &l in &lens { count[l as usize] += 1; }
        let mut start = [0u32; 33];
        let mut cur = 0u32;
        for len in (1..=32).rev() {
            let next = (cur + count[len]) >> 1;
            if len != 1 && next * 2 != cur + count[len] { return Err("CHD map's Huffman code doesn't add up".into()); }
            start[len] = cur;
            cur = next;
        }
        let mut table = [(0u8, 0u8); 256];
        for (sym, &l) in lens.iter().enumerate() {
            if l == 0 { continue; }
            let code = start[l as usize];
            start[l as usize] += 1;
            let shift = 8 - l as u32;
            for k in 0..(1u32 << shift) {
                table[((code << shift) | k) as usize] = (sym as u8, l);
            }
        }
        Ok(MapHuffman { table })
    }

    fn decode(&self, b: &mut MsbBits) -> R<u8> {
        let (sym, len) = self.table[b.peek(8) as usize];
        if len == 0 { return Err("CHD map has a bad Huffman code".into()); }
        b.get(len as u32)?;
        Ok(sym)
    }
}

/// CRC-16 (CCITT: polynomial 0x1021, start 0xFFFF), what CHD v5 uses.
pub fn crc16(d: &[u8]) -> u16 {
    let mut c = 0xffffu16;
    for &b in d {
        c ^= (b as u16) << 8;
        for _ in 0..8 { c = if c & 0x8000 != 0 { (c << 1) ^ 0x1021 } else { c << 1 }; }
    }
    c
}

/// CRC-32 (the zip/PNG one), what CHD v3/v4 use.
pub fn crc32(d: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in d {
        c ^= b as u32;
        for _ in 0..8 { c = if c & 1 != 0 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 }; }
    }
    !c
}

// ---------------------------------------------------------------------------------------
// The CD on top: tracks, pregaps, sector formats
// ---------------------------------------------------------------------------------------

/// How each sector of a track is stored inside the CHD's frames.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// whole 2352-byte sectors (MODE1_RAW, MODE2_RAW)
    Raw,
    /// CD audio: 2352 bytes, but with each 16-bit sample byte-swapped (big-endian)
    Audio,
    /// only the 2048 data bytes (MODE1)
    Mode1,
    /// only the 2048 data bytes of Mode 2 Form 1 (MODE2_FORM1)
    Form1,
    /// only the 2324 data bytes of Mode 2 Form 2 (MODE2_FORM2)
    Form2,
    /// everything after the header: 2336 bytes (MODE2, MODE2_FORM_MIX)
    Mode2,
}

#[derive(Clone, Debug)]
struct CdTrack {
    kind: Kind,
    /// first LBA whose sector is stored in the CHD (includes a stored pregap)
    disc_start: u32,
    /// how many frames the CHD stores for this track
    frames: u32,
    /// first frame of this track inside the CHD
    chd_start: u32,
}

pub struct ChdDisc {
    chd: ChdFile,
    layout: Vec<CdTrack>,
    tracks: Vec<Track>,
    length: u32,
    info: String,
}

impl ChdDisc {
    pub fn open(path: &Path) -> R<ChdDisc> {
        let mut chd = ChdFile::open(path)?;
        let meta = chd.metadata()?;
        // track descriptions: CHT2 (newer) / CHTR (older) are text; CHCD is the oldest, binary
        struct T { num: u32, kind: Kind, frames: u32, pregap: u32, pregap_stored: bool, postgap: u32 }
        let mut ts: Vec<T> = Vec::new();
        for (tag_, data) in &meta {
            if *tag_ == tag(b"CHT2") || *tag_ == tag(b"CHTR") {
                let text = String::from_utf8_lossy(data).trim_end_matches('\0').to_string();
                let field = |name: &str| text.split_whitespace().find_map(|w| w.strip_prefix(name)).map(str::to_string);
                let num: u32 = field("TRACK:").and_then(|v| v.parse().ok()).ok_or("CHD track info has no TRACK number")?;
                let kind = kind_of(&field("TYPE:").unwrap_or_default())?;
                let frames = field("FRAMES:").and_then(|v| v.parse().ok()).ok_or("CHD track info has no FRAMES")?;
                let pregap = field("PREGAP:").and_then(|v| v.parse().ok()).unwrap_or(0);
                // "PGTYPE:V..." means the pregap's sectors are stored in the CHD
                let pregap_stored = field("PGTYPE:").is_some_and(|v| v.starts_with('V'));
                let postgap = field("POSTGAP:").and_then(|v| v.parse().ok()).unwrap_or(0);
                ts.push(T { num, kind, frames, pregap, pregap_stored, postgap });
            } else if *tag_ == tag(b"CHCD") && data.len() >= 4 {
                // number of tracks, then 24 bytes per track: type, subtype, data size, subcode size, frames, extra
                let n = be32(data, 0) as usize;
                for i in 0..n.min((data.len() - 4) / 24) {
                    let o = 4 + i * 24;
                    let kind = match be32(data, o) { 0 => Kind::Mode1, 1 => Kind::Raw, 2 => Kind::Mode2, 3 => Kind::Form1, 4 => Kind::Form2, 5 => Kind::Mode2, 6 => Kind::Raw, _ => Kind::Audio };
                    ts.push(T { num: i as u32 + 1, kind, frames: be32(data, o + 16), pregap: 0, pregap_stored: false, postgap: 0 });
                }
            } else if *tag_ == tag(b"CHGD") {
                return Err("this CHD is a Dreamcast GD-ROM, not a PlayStation disc".into());
            }
        }
        ts.sort_by_key(|t| t.num);
        if ts.is_empty() {
            // no CD track info (a DVD or hard disk CHD): treat it as 2048-byte data sectors
            if chd.unit_bytes == 2048 || chd.logical % 2048 == 0 && chd.hunk_bytes % 2048 == 0 && chd.hunk_bytes % FRAME as u32 != 0 {
                ts.push(T { num: 1, kind: Kind::Mode1, frames: (chd.logical / 2048) as u32, pregap: 0, pregap_stored: false, postgap: 0 });
            } else {
                return Err("this CHD has no CD track information (is it a hard disk image?)".into());
            }
        }
        // lay the tracks out on the disc. In the CHD, each track's frames are padded to a
        // multiple of 4. On the disc, a pregap that isn't stored is silence before the track,
        // and a postgap is silence after it.
        let mut layout = Vec::new();
        let mut tracks = Vec::new();
        let (mut disc, mut chd_at) = (0u32, 0u32);
        for (i, t) in ts.iter().enumerate() {
            // (track 1's pregap is the standard 2 seconds before sector 0, never on the disc map)
            if !t.pregap_stored && i > 0 { disc += t.pregap; }
            let index1 = disc + if t.pregap_stored { t.pregap } else { 0 };
            layout.push(CdTrack { kind: t.kind, disc_start: disc, frames: t.frames, chd_start: chd_at });
            tracks.push(Track { number: t.num as u8, audio: t.kind == Kind::Audio, start: index1 });
            disc += t.frames + t.postgap;
            chd_at += t.frames.div_ceil(4) * 4;
        }
        let codecs: Vec<String> = chd.codecs.iter().filter(|&&c| c != 0).map(|&c| codec_name(c)).collect();
        let info = format!("CHD v{}, {}, {} KB hunks, {} tracks{}", chd.version,
            if codecs.is_empty() { "uncompressed".to_string() } else { codecs.join("/") },
            chd.hunk_bytes / 1024, tracks.len(), if chd.parent.is_some() { ", with parent" } else { "" });
        if chd.unit_bytes as usize != FRAME && ts.iter().any(|t| t.kind != Kind::Mode1) {
            return Err(format!("CHD CD image with {}-byte units (expected 2448)", chd.unit_bytes));
        }
        Ok(ChdDisc { chd, layout, tracks, length: disc, info })
    }
}

fn kind_of(t: &str) -> R<Kind> {
    Ok(match t {
        "MODE1_RAW" | "MODE2_RAW" => Kind::Raw,
        "AUDIO" => Kind::Audio,
        "MODE1" => Kind::Mode1,
        "MODE2_FORM1" => Kind::Form1,
        "MODE2_FORM2" => Kind::Form2,
        "MODE2" | "MODE2_FORM_MIX" => Kind::Mode2,
        _ => return Err(format!("unknown CHD track type \"{t}\"")),
    })
}

impl Disc for ChdDisc {
    fn tracks(&self) -> &[Track] { &self.tracks }
    fn length(&self) -> u32 { self.length }
    fn info(&self) -> String { self.info.clone() }

    fn read_raw(&mut self, lba: u32, out: &mut [u8; RAW_SECTOR]) -> std::io::Result<()> {
        let Some(t) = self.layout.iter().find(|t| lba >= t.disc_start && lba < t.disc_start + t.frames).cloned() else {
            // pregaps/postgaps that aren't stored: silence
            out.fill(0);
            return Ok(());
        };
        let frame = (t.chd_start + lba - t.disc_start) as u64;
        // tracks with 2048-byte units (DVD-style CHDs) have no subcode
        let unit = if t.kind == Kind::Mode1 && self.chd.unit_bytes == 2048 { 2048 } else { FRAME as u64 };
        let want = match t.kind { Kind::Mode1 | Kind::Form1 => 2048, Kind::Form2 => 2324, Kind::Mode2 => 2336, _ => RAW_SECTOR };
        let d = self.chd.read_bytes(frame * unit, want).map_err(std::io::Error::other)?;
        match t.kind {
            Kind::Raw => out.copy_from_slice(&d),
            Kind::Audio => {
                // CHD keeps CD audio big-endian; the CD-ROM chip (like a .bin) expects little-endian
                for i in (0..RAW_SECTOR).step_by(2) { out[i] = d[i + 1]; out[i + 1] = d[i]; }
            }
            Kind::Mode1 => out.copy_from_slice(&sector::mode1(lba, &d)[..]),
            Kind::Form1 => out.copy_from_slice(&sector::mode2_form1(lba, [0, 0, 8, 0], &d)[..]),
            Kind::Form2 => out.copy_from_slice(&sector::mode2_form2(lba, [0, 0, 0x20, 0], &d)[..]),
            Kind::Mode2 => out.copy_from_slice(&sector::mode2_body(lba, &d)[..]),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crcs() {
        assert_eq!(crc16(b"123456789"), 0x29b1); // CRC-16/CCITT-FALSE check value
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn map_huffman_all_4_bit_codes() {
        // 16 symbols all with 4-bit codes: "1, 4, 13" = escape, length 4, repeat 13+3 times
        let d = [0x14, 0xd0];
        let mut b = MsbBits { d: &d, pos: 0 };
        let h = MapHuffman::read(&mut b).unwrap();
        assert_eq!(b.pos, 12);
        // longest-first canonical order: symbol 0 = 0000, symbol 15 = 1111
        let codes = [0x0fu8, 0x30];
        let mut b = MsbBits { d: &codes, pos: 0 };
        assert_eq!(h.decode(&mut b).unwrap(), 0);
        assert_eq!(h.decode(&mut b).unwrap(), 15);
        assert_eq!(h.decode(&mut b).unwrap(), 3);
    }
}
