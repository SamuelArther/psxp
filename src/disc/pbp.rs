//! .pbp files ("EBOOT.PBP"): how the PSP runs PlayStation games. Homebrew tools
//! (popstation and friends) pack a .bin into one.
//!
//! ```text
//! PBP header: "\0PBP", version, then 8 offsets: PARAM.SFO (title etc.), ICON0.PNG,
//!             ICON1.PMF, PIC0.PNG, PIC1.PNG, SND0.AT3, DATA.PSP, DATA.PSAR
//! DATA.PSAR:  "PSISOIMG0000"       one disc
//!             "PSTITLEIMG000000"   several discs; at +0x200, up to 5 offsets of
//!                                  PSISOIMG0000 blocks (one per disc)
//! each disc (offsets from its PSISOIMG0000):
//!   +0x800     the table of contents, 10 bytes per entry, like the CD's own TOC:
//!              control/adr, 0, point, (3 bytes), 0, minute, second, frame (BCD)
//!              point A0 = first track, A1 = last track, A2 = where the disc ends
//!   +0x4000    the block index: 32 bytes per block: offset(4), size(2), (26 unused)
//!   +0x100000  the blocks: 16 raw 2352-byte sectors each, squeezed with raw DEFLATE
//!              (a block whose size is exactly 0x9300 = 16 x 2352 is stored as-is)
//! ```
//! PBPs sold on the PlayStation Store are encrypted (with the PSP's "KIRK" chip). PSXP
//! can't read those; it says so instead of failing in a confusing way.

use super::{inflate, Disc, Track, RAW_SECTOR};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

type R<T> = Result<T, String>;

const BLOCK: usize = 16 * RAW_SECTOR; // 0x9300

pub struct Pbp {
    file: File,
    /// where this disc's blocks start in the file
    data_start: u64,
    /// (offset from data_start, squeezed size) of every 16-sector block
    index: Vec<(u32, u32)>,
    tracks: Vec<Track>,
    length: u32,
    /// the last block we unpacked
    cache: Option<(usize, Vec<u8>)>,
    info: String,
}

fn le32(b: &[u8], o: usize) -> u32 { u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) }
fn bcd(v: u8) -> u32 { (v >> 4) as u32 * 10 + (v & 15) as u32 }

fn read_at(f: &mut File, at: u64, len: usize) -> R<Vec<u8>> {
    let mut b = vec![0u8; len];
    f.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
    f.read_exact(&mut b).map_err(|_| "the .pbp file is cut short".to_string())?;
    Ok(b)
}

/// Find the discs inside: returns the file offsets of each disc's PSISOIMG0000 block.
fn discs(f: &mut File) -> R<Vec<u64>> {
    let h = read_at(f, 0, 0x28)?;
    if &h[0..4] != b"\0PBP" { return Err("not a .pbp file".into()); }
    let psar = le32(&h, 0x24) as u64;
    let magic = read_at(f, psar, 16)?;
    if magic.starts_with(b"PSISOIMG0000") { return Ok(vec![psar]); }
    if magic.starts_with(b"PSTITLEIMG000000") {
        let t = read_at(f, psar + 0x200, 20)?;
        let list: Vec<u64> = (0..5).map(|i| le32(&t, i * 4) as u64).take_while(|&o| o != 0).map(|o| psar + o).collect();
        if list.is_empty() { return Err("this multi-disc .pbp lists no discs".into()); }
        return Ok(list);
    }
    if magic.starts_with(b"NPUMDIMG") { return Err("this .pbp is a PSP game, not a PlayStation one".into()); }
    if magic.starts_with(b"\0PGD") {
        return Err("this .pbp is encrypted (a PlayStation Store download protected by the PSP's KIRK chip); PSXP can't read encrypted PBPs".into());
    }
    Err("this .pbp's DATA.PSAR is in an unknown format (maybe encrypted); PSXP can't read it".into())
}

/// How many discs a .pbp holds (1 for a plain one).
pub fn disc_count(path: &Path) -> usize {
    File::open(path).ok().and_then(|mut f| discs(&mut f).ok()).map(|d| d.len()).unwrap_or(1)
}

/// The game's name from PARAM.SFO, if we can find it.
fn title(f: &mut File) -> Option<String> {
    let h = read_at(f, 0, 0x28).ok()?;
    let (start, end) = (le32(&h, 8) as u64, le32(&h, 12) as u64);
    let sfo = read_at(f, start, end.checked_sub(start)?.min(64 * 1024) as usize).ok()?;
    if !sfo.starts_with(b"\0PSF") { return None; }
    let (keys, data, n) = (le32(&sfo, 8) as usize, le32(&sfo, 12) as usize, le32(&sfo, 16) as usize);
    for i in 0..n {
        let e = sfo.get(20 + i * 16..36 + i * 16)?;
        let key_at = keys + u16::from_le_bytes([e[0], e[1]]) as usize;
        let key: Vec<u8> = sfo.get(key_at..)?.iter().copied().take_while(|&c| c != 0).collect();
        if key == b"TITLE" {
            let (len, off) = (le32(e, 4) as usize, le32(e, 12) as usize);
            let v = sfo.get(data + off..data + off + len)?;
            return Some(String::from_utf8_lossy(v).trim_end_matches('\0').to_string());
        }
    }
    None
}

impl Pbp {
    /// Open disc `number` (1 = the first) of a .pbp.
    pub fn open(path: &Path, number: usize) -> R<Pbp> {
        let mut f = File::open(path).map_err(|e| format!("couldn't open {}: {e}", path.display()))?;
        let list = discs(&mut f)?;
        let count = list.len();
        let at = *list.get(number.max(1) - 1).ok_or_else(|| format!("this .pbp only has {count} disc(s)"))?;
        let head = read_at(&mut f, at, 0x4000)?;
        if !head.starts_with(b"PSISOIMG0000") { return Err("this .pbp's disc header is missing".into()); }
        if &head[0x400..0x404] == b"\0PGD" {
            return Err("this .pbp is encrypted (a PlayStation Store download protected by the PSP's KIRK chip); PSXP can't read encrypted PBPs".into());
        }

        // ----- the table of contents -----
        let mut tracks = Vec::new();
        let mut length = 0u32;
        let mut last_track = 99;
        for e in head[0x800..0x800 + 102 * 10].chunks(10) {
            if e.iter().all(|&b| b == 0) { break; } // end of the list
            let msf = (bcd(e[7]) * 60 + bcd(e[8])) * 75 + bcd(e[9]);
            match e[2] {
                0xa1 => last_track = bcd(e[7]),
                0xa2 => length = msf.saturating_sub(150),
                p @ 0x01..=0x99 => tracks.push(Track { number: bcd(p) as u8, audio: e[0] & 0x40 == 0, start: msf.saturating_sub(150) }),
                _ => {}
            }
        }
        tracks.retain(|t| t.number as u32 <= last_track);
        tracks.sort_by_key(|t| t.number);

        // ----- the block index -----
        let idx_raw = read_at(&mut f, at + 0x4000, 0x100000 - 0x4000)?;
        let mut index = Vec::new();
        for e in idx_raw.chunks(32) {
            let (off, size) = (le32(e, 0), u16::from_le_bytes([e[4], e[5]]) as u32);
            if size == 0 { break; }
            index.push((off, size));
        }
        if index.is_empty() || index[0].0 != 0 || index.iter().any(|&(_, s)| s as usize > BLOCK) {
            return Err("this .pbp's block index doesn't make sense (it may be encrypted); PSXP can't read it".into());
        }
        let blocks_len = index.len() as u32 * 16;
        if length == 0 || length > blocks_len { length = blocks_len; }
        if tracks.is_empty() { tracks.push(Track { number: 1, audio: false, start: 0 }); }
        let name = title(&mut f).unwrap_or_else(|| "?".into());
        let info = format!("PBP \"{name}\", disc {} of {count}, {} blocks of 16 sectors", number.max(1), index.len());
        Ok(Pbp { file: f, data_start: at + 0x100000, index, tracks, length, cache: None, info })
    }

    fn block(&mut self, b: usize) -> R<&[u8]> {
        if self.cache.as_ref().map(|c| c.0) != Some(b) {
            let (off, size) = *self.index.get(b).ok_or("read past the end of the .pbp")?;
            let src = read_at(&mut self.file, self.data_start + off as u64, size as usize)?;
            let data = if size as usize == BLOCK { src } else { inflate::inflate(&src, BLOCK)?.0 };
            self.cache = Some((b, data));
        }
        Ok(&self.cache.as_ref().unwrap().1)
    }
}

impl Disc for Pbp {
    fn tracks(&self) -> &[Track] { &self.tracks }
    fn length(&self) -> u32 { self.length }
    fn info(&self) -> String { self.info.clone() }
    fn read_raw(&mut self, lba: u32, out: &mut [u8; RAW_SECTOR]) -> std::io::Result<()> {
        let (b, i) = (lba as usize / 16, lba as usize % 16);
        if b >= self.index.len() { out.fill(0); return Ok(()); }
        let d = self.block(b).map_err(std::io::Error::other)?;
        // (the last block may be shorter than 16 sectors)
        match d.get(i * RAW_SECTOR..(i + 1) * RAW_SECTOR) {
            Some(s) => out.copy_from_slice(s),
            None => out.fill(0),
        }
        Ok(())
    }
}
