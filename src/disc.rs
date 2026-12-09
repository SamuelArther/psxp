//! Discs: where the CD-ROM chip gets its sectors from.
//!
//! A PS1 disc is a list of 2352-byte raw sectors (sync, header, data, error correction).
//! PSXP reads them from:
//!   - a real disc in a real drive, live, sector by sector (like the console does)
//!   - disc images:
//!       .cue + .bin   raw sectors, exactly as on the disc (the best kind of copy)
//!       .bin / .img   raw sectors without a cue sheet (one data track)
//!       .iso          only the 2048 data bytes of each sector (iso.rs rebuilds the rest)
//!       .chd          MAME's compressed format (chd.rs)
//!       .pbp          the PSP's format for PlayStation games (pbp.rs)
//!       .m3u          a list of discs, for games on more than one disc
//!
//! Only reading. PSXP never writes to, ejects, or changes a drive.

// rebuilding whole sectors (sync, header, EDC/ECC) from just their data
pub mod sector;
// the decompressors that compressed disc images need, written from their specs
pub mod inflate;
pub mod lzma;
pub mod flac;
pub mod zstd;
// checking we unpacked a CHD exactly right
pub mod sha1;
// the disc image formats
pub mod chd;
pub mod iso;
pub mod pbp;

pub const RAW_SECTOR: usize = 2352;

#[derive(Clone, Debug)]
pub struct Track {
    pub number: u8,
    pub audio: bool,
    /// first sector of the track (LBA, 0 = the start of the disc's data area)
    pub start: u32,
}

pub trait Disc {
    fn tracks(&self) -> &[Track];
    /// total sectors on the disc
    fn length(&self) -> u32;
    /// read one raw 2352-byte sector
    fn read_raw(&mut self, lba: u32, out: &mut [u8; RAW_SECTOR]) -> std::io::Result<()>;

    /// "the laser is about to go here": a chance to start fetching early
    fn hint(&mut self, _lba: u32) {}

    /// the 2048 data bytes of a sector (what filesystems use). PlayStation discs are
    /// Mode 2 (data after the 8-byte subheader, at 24); computer CDs are Mode 1 (at 16).
    fn read_data(&mut self, lba: u32) -> std::io::Result<Vec<u8>> {
        let mut raw = [0u8; RAW_SECTOR];
        self.read_raw(lba, &mut raw)?;
        let at = if raw[15] == 1 { 16 } else { 24 };
        Ok(raw[at..at + 2048].to_vec())
    }

    /// a line about what kind of disc/image this is (for `psxp --disc`)
    fn info(&self) -> String { String::new() }
}

// ---------------------------------------------------------------------------------
// Real drives on Windows: talk to the drive with DeviceIoControl, no extra libraries.
// ---------------------------------------------------------------------------------
#[cfg(windows)]
pub mod windows_drive {
    use super::*;
    use std::ffi::c_void;

    type Handle = *mut c_void;
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    const OPEN_EXISTING: u32 = 3;
    const INVALID: Handle = -1isize as Handle;
    const IOCTL_CDROM_READ_TOC: u32 = 0x0002_4000;
    const IOCTL_CDROM_RAW_READ: u32 = 0x0002_403e;
    const IOCTL_STORAGE_CHECK_VERIFY: u32 = 0x002d_4800;
    const IOCTL_CDROM_SET_SPEED: u32 = 0x0002_4060;
    /// How fast we ask the drive to spin: 4x (706 KB/s). The PS1 itself reads at 2x, so this
    /// is plenty, and a drive at 4x is much quieter than one spinning flat out at 48x.
    const GENTLE_SPEED_KB: u16 = 4 * 176;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn CreateFileW(name: *const u16, access: u32, share: u32, sec: *mut c_void, disp: u32, flags: u32, tmpl: Handle) -> Handle;
        fn DeviceIoControl(h: Handle, code: u32, inb: *const c_void, insz: u32, outb: *mut c_void, outsz: u32, ret: *mut u32, ov: *mut c_void) -> i32;
        fn CloseHandle(h: Handle) -> i32;
    }

    pub struct WindowsDrive {
        h: Handle,
        tracks: Vec<Track>,
        length: u32,
        /// read-ahead: asking the drive for one sector at a time is slow, so grab a chunk
        /// and hand the next sectors out of memory (cache_start = first LBA in `cache`)
        cache: Vec<u8>,
        cache_start: u32,
    }

    /// how many sectors to read from the drive at once
    const CHUNK: u32 = 16;

    // the handle is only ever used from one thread at a time
    unsafe impl Send for WindowsDrive {}

    impl Drop for WindowsDrive {
        fn drop(&mut self) { unsafe { CloseHandle(self.h); } }
    }

    fn ioctl(h: Handle, code: u32, inb: &[u8], out: &mut [u8]) -> std::io::Result<u32> {
        let mut ret = 0u32;
        let ok = unsafe {
            DeviceIoControl(h, code, inb.as_ptr() as _, inb.len() as u32, out.as_mut_ptr() as _, out.len() as u32, &mut ret, std::ptr::null_mut())
        };
        if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(ret) }
    }

    /// Drive letters of every CD/DVD drive on this PC ("D:", ...)
    pub fn optical_drives() -> Vec<String> {
        const DRIVE_CDROM: u32 = 5;
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8).filter(|i| mask & (1 << i) != 0).filter_map(|i| {
            let root: Vec<u16> = format!("{}:\\", (b'A' + i) as char).encode_utf16().chain([0]).collect();
            (unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_CDROM).then(|| format!("{}:", (b'A' + i) as char))
        }).collect()
    }

    impl WindowsDrive {
        /// `letter` like "D:"
        pub fn open(letter: &str) -> std::io::Result<Self> {
            let path: Vec<u16> = format!("\\\\.\\{}", letter.trim_end_matches('\\')).encode_utf16().chain([0]).collect();
            // read-only access
            let h = unsafe { CreateFileW(path.as_ptr(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null_mut(), OPEN_EXISTING, 0, std::ptr::null_mut()) };
            if h == INVALID { return Err(std::io::Error::last_os_error()); }
            let mut d = WindowsDrive { h, tracks: vec![], length: 0, cache: vec![], cache_start: 0 };
            // is there a disc in it?
            ioctl(h, IOCTL_STORAGE_CHECK_VERIFY, &[], &mut [])?;
            // ask it to spin gently (CDROM_SET_SPEED: request 0 = set speed, read speed in KB/s,
            // write speed, rotation 0 = default). Some drives ignore this; that's fine.
            let mut speed = [0u8; 12];
            speed[4..6].copy_from_slice(&GENTLE_SPEED_KB.to_le_bytes());
            speed[6..8].copy_from_slice(&0xffffu16.to_le_bytes());
            let _ = ioctl(h, IOCTL_CDROM_SET_SPEED, &speed, &mut []);
            d.read_toc()?;
            Ok(d)
        }

        fn read_toc(&mut self) -> std::io::Result<()> {
            // CDROM_TOC: length(2) first(1) last(1) then 100 x TRACK_DATA(8)
            let mut toc = vec![0u8; 4 + 100 * 8];
            ioctl(self.h, IOCTL_CDROM_READ_TOC, &[], &mut toc)?;
            let (first, last) = (toc[2], toc[3]);
            let msf = |t: &[u8]| -> u32 { (t[5] as u32 * 60 + t[6] as u32) * 75 + t[7] as u32 - 150 };
            for i in 0..=(last - first) as usize {
                let t = &toc[4 + i * 8..4 + i * 8 + 8];
                self.tracks.push(Track { number: t[2], audio: t[1] & 0x04 == 0, start: msf(t) });
            }
            // the entry after the last track is the "lead-out": where the disc ends
            let lo = &toc[4 + (last - first + 1) as usize * 8..][..8];
            self.length = msf(lo);
            Ok(())
        }
    }

    impl Disc for WindowsDrive {
        fn tracks(&self) -> &[Track] { &self.tracks }
        fn length(&self) -> u32 { self.length }
        fn read_raw(&mut self, lba: u32, out: &mut [u8; RAW_SECTOR]) -> std::io::Result<()> {
            let n = self.cache.len() / RAW_SECTOR;
            if !(lba >= self.cache_start && ((lba - self.cache_start) as usize) < n) {
                self.fill_cache(lba)?;
            }
            let o = (lba - self.cache_start) as usize * RAW_SECTOR;
            out.copy_from_slice(&self.cache[o..o + RAW_SECTOR]);
            Ok(())
        }
    }

    impl WindowsDrive {
        fn fill_cache(&mut self, lba: u32) -> std::io::Result<()> {
            // don't read past the end of the disc or across a data/audio track change
            let track = self.tracks.iter().rev().find(|t| t.start <= lba).cloned();
            let audio = track.as_ref().map(|t| t.audio).unwrap_or(false);
            let track_end = self.tracks.iter().find(|t| t.start > lba).map(|t| t.start).unwrap_or(self.length);
            let count = CHUNK.min(track_end.saturating_sub(lba)).max(1);
            // RAW_READ_INFO: DiskOffset (bytes, as if sectors were 2048), SectorCount, TrackMode
            // TrackMode: 0 = YellowMode2 for data (on drives tested this returns the full 2352-byte
            // sector with sync + header), 2 = CDDA for audio. PSXP_RAWMODE overrides it for odd drives.
            let mode = std::env::var("PSXP_RAWMODE").ok().and_then(|v| v.parse().ok()).unwrap_or(if audio { 2u32 } else { 0u32 });
            let mut info = [0u8; 16];
            info[0..8].copy_from_slice(&(lba as u64 * 2048).to_le_bytes());
            info[8..12].copy_from_slice(&count.to_le_bytes());
            info[12..16].copy_from_slice(&mode.to_le_bytes());
            self.cache.resize(count as usize * RAW_SECTOR, 0);
            let got = match ioctl(self.h, IOCTL_CDROM_RAW_READ, &info, &mut self.cache) {
                Ok(n) => n as usize,
                Err(_) if count > 1 => {
                    // some drives refuse big reads near damaged spots: fall back to one sector
                    info[8..12].copy_from_slice(&1u32.to_le_bytes());
                    self.cache.resize(RAW_SECTOR, 0);
                    ioctl(self.h, IOCTL_CDROM_RAW_READ, &info, &mut self.cache)? as usize
                }
                Err(e) => { self.cache.clear(); return Err(e); }
            };
            self.cache.truncate(got / RAW_SECTOR * RAW_SECTOR);
            self.cache_start = lba;
            if self.cache.is_empty() {
                return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "short sector read"));
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------
// Disc images: .cue sheets pointing at one or more .bin files (raw 2352-byte sectors),
// or a lone .bin / .img with a single data track.
// ---------------------------------------------------------------------------------
pub struct Image {
    tracks: Vec<Track>,
    length: u32,
    /// (first LBA, file, sector offset inside that file) for each piece of the disc
    parts: Vec<(u32, std::fs::File, u32)>,
    kind: &'static str,
}

impl Image {
    pub fn open(path: &std::path::Path) -> std::io::Result<Self> {
        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if ext == "cue" { Self::open_cue(path) } else {
            let f = std::fs::File::open(path)?;
            let len = (f.metadata()?.len() / RAW_SECTOR as u64) as u32;
            Ok(Image { tracks: vec![Track { number: 1, audio: false, start: 0 }], length: len, parts: vec![(0, f, 0)], kind: "raw 2352-byte sectors, no cue sheet (one data track)" })
        }
    }

    fn open_cue(path: &std::path::Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let dir = path.parent().unwrap_or(std::path::Path::new("."));
        let mut img = Image { tracks: vec![], length: 0, parts: vec![], kind: "cue sheet + raw .bin" };
        // where the current FILE starts on the disc, and how many sectors it has
        let mut file_start = 0u32;
        let mut file_len = 0u32;
        let mut cur: Option<(u8, bool)> = None;
        let mut pregap = 0u32;
        for line in text.lines() {
            let w: Vec<&str> = line.split_whitespace().collect();
            match w.first().map(|s| s.to_ascii_uppercase()).as_deref() {
                Some("FILE") => {
                    // the name is in quotes and may contain spaces
                    let name = line.split('"').nth(1).map(str::to_string).unwrap_or_else(|| w.get(1).unwrap_or(&"").to_string());
                    let f = std::fs::File::open(dir.join(&name))?;
                    file_start += file_len;
                    file_start += pregap; pregap = 0;
                    file_len = (f.metadata()?.len() / RAW_SECTOR as u64) as u32;
                    img.parts.push((file_start, f, 0));
                }
                Some("TRACK") => {
                    let n = w.get(1).and_then(|s| s.parse().ok()).unwrap_or(1);
                    let audio = w.get(2).map(|m| m.eq_ignore_ascii_case("AUDIO")).unwrap_or(false);
                    cur = Some((n, audio));
                }
                Some("PREGAP") => { pregap += w.get(1).map(|t| msf_text(t)).unwrap_or(0); }
                Some("INDEX") => {
                    let idx: u32 = w.get(1).and_then(|s| s.parse().ok()).unwrap_or(1);
                    let at = w.get(2).map(|t| msf_text(t)).unwrap_or(0);
                    if idx == 1 { if let Some((n, audio)) = cur.take() {
                        img.tracks.push(Track { number: n, audio, start: file_start + at + pregap });
                    } }
                }
                _ => {}
            }
        }
        img.length = file_start + file_len + pregap;
        if img.tracks.is_empty() { return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "cue sheet has no tracks")); }
        Ok(img)
    }
}

/// "mm:ss:ff" -> sectors
fn msf_text(t: &str) -> u32 {
    let v: Vec<u32> = t.split(':').map(|x| x.parse().unwrap_or(0)).collect();
    if v.len() == 3 { (v[0] * 60 + v[1]) * 75 + v[2] } else { 0 }
}

impl Disc for Image {
    fn tracks(&self) -> &[Track] { &self.tracks }
    fn info(&self) -> String { self.kind.into() }
    fn length(&self) -> u32 { self.length }
    fn read_raw(&mut self, lba: u32, out: &mut [u8; RAW_SECTOR]) -> std::io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        let Some(p) = self.parts.iter_mut().rev().find(|p| p.0 <= lba) else {
            out.fill(0); return Ok(());
        };
        let off = (lba - p.0 + p.2) as u64 * RAW_SECTOR as u64;
        p.1.seek(SeekFrom::Start(off))?;
        // reading inside a pregap or past the end of a file just gives silence/zeros
        let mut got = 0;
        while got < RAW_SECTOR {
            let n = p.1.read(&mut out[got..])?;
            if n == 0 { break; }
            got += n;
        }
        out[got..].fill(0);
        Ok(())
    }
}

/// "blank:mm:ss:ff": a made-up data disc for the CD-ROM tests, whose lead-out (the end of the
/// data) is at mm:ss:ff. Every sector is a Mode 2 sector with real sync bytes and its own
/// address in the header, and zeros for data. Nothing is stored: each sector is made when it's
/// read, so a 70-minute disc costs nothing (as a .bin it would be 745 MB).
pub struct BlankDisc { tracks: Vec<Track>, length: u32 }

impl BlankDisc {
    pub fn new(leadout: &str) -> std::io::Result<Self> {
        let end = msf_text(leadout);
        if end <= 150 { return Err(std::io::Error::other("blank disc: give the lead-out as mm:ss:ff, after 00:02:00")); }
        Ok(BlankDisc { tracks: vec![Track { number: 1, audio: false, start: 0 }], length: end - 150 })
    }
}

impl Disc for BlankDisc {
    fn tracks(&self) -> &[Track] { &self.tracks }
    fn info(&self) -> String { "made-up blank data disc (for tests)".into() }
    fn length(&self) -> u32 { self.length }
    fn read_raw(&mut self, lba: u32, out: &mut [u8; RAW_SECTOR]) -> std::io::Result<()> {
        out.fill(0);
        let a = lba + 150; // the data area starts at 00:02:00
        let bcd = |v: u32| ((v / 10) << 4 | v % 10) as u8;
        out[1..11].fill(0xff); // sync: 00, ten FFs, 00
        out[12..16].copy_from_slice(&[bcd(a / 4500), bcd(a / 75 % 60), bcd(a % 75), 2]);
        Ok(())
    }
}

/// The kinds of disc image we can open.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Format { Cue, Bin, Iso, Chd, Pbp, M3u }

/// Work out what kind of image a file is: by its first bytes where the format has a
/// "magic" signature, otherwise by its extension.
fn format_of(path: &std::path::Path) -> std::io::Result<Format> {
    use std::io::Read;
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut head = [0u8; 16];
    let mut f = std::fs::File::open(path)?;
    let n = f.read(&mut head)?;
    let size = f.metadata()?.len();
    if n >= 8 && &head[..8] == b"MComprHD" { return Ok(Format::Chd); }
    if n >= 4 && &head[..4] == b"\0PBP" { return Ok(Format::Pbp); }
    match ext.as_str() {
        "cue" => return Ok(Format::Cue),
        "m3u" | "m3u8" => return Ok(Format::M3u),
        _ => {}
    }
    // raw sectors start with the sync pattern (also catches 2352-byte ".iso" files)
    if n >= 12 && head[..12] == sector::SYNC && size % RAW_SECTOR as u64 == 0 { return Ok(Format::Bin); }
    if ext == "iso" || size % 2048 == 0 && is_iso9660(&mut f) { return Ok(Format::Iso); }
    if matches!(ext.as_str(), "bin" | "img") { return Ok(Format::Bin); }
    Err(std::io::Error::other(format!("{}: not a disc image PSXP knows (.cue .bin .img .iso .chd .pbp .m3u)", path.display())))
}

/// Does a 2048-byte-sector file have the ISO 9660 "CD001" mark in sector 16?
fn is_iso9660(f: &mut std::fs::File) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let mut b = [0u8; 6];
    f.seek(SeekFrom::Start(16 * 2048)).is_ok() && f.read_exact(&mut b).is_ok() && &b[1..6] == b"CD001"
}

/// Split "game.pbp?disc=2" into ("game.pbp", 2). ('?' can't be in a Windows file name,
/// so it's safe to use for picking a disc inside a multi-disc .pbp.)
fn split_disc_number(arg: &str) -> (&str, usize) {
    match arg.rsplit_once("?disc=") {
        Some((p, n)) => (p, n.parse().unwrap_or(1)),
        None => (arg, 1),
    }
}

/// Is this argument a disc (a drive letter or a disc image file)? A 512 KB .bin is a BIOS.
pub fn looks_like_disc(arg: &str) -> bool {
    let a = arg.trim_end_matches(['\\', '/']);
    if a.len() == 2 && a.ends_with(':') { return true; }
    let path = std::path::Path::new(split_disc_number(arg).0);
    if !path.is_file() { return false; }
    if std::fs::metadata(path).map(|m| m.len() == 512 * 1024).unwrap_or(false) { return false; }
    format_of(path).is_ok()
}

/// Every disc a game has, in order. An .m3u lists them (one per line, relative to the
/// .m3u's folder, # starts a comment); a multi-disc .pbp has them inside; anything else
/// is just one disc.
pub fn playlist(arg: &str) -> std::io::Result<Vec<String>> {
    let (p, _) = split_disc_number(arg);
    let path = std::path::Path::new(p);
    if !path.is_file() { return Ok(vec![arg.to_string()]); }
    match format_of(path)? {
        Format::M3u => {
            let dir = path.parent().unwrap_or(std::path::Path::new(""));
            let text = std::fs::read_to_string(path)?;
            let list: Vec<String> = text.lines()
                .map(|l| l.trim().trim_start_matches('\u{feff}'))
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(|l| {
                    let entry = std::path::Path::new(l);
                    if entry.is_absolute() { l.to_string() } else { dir.join(entry).to_string_lossy().into_owned() }
                })
                .collect();
            if list.is_empty() { return Err(std::io::Error::other(format!("{} lists no discs", path.display()))); }
            Ok(list)
        }
        Format::Pbp if !arg.contains("?disc=") => {
            let n = pbp::disc_count(path);
            Ok(if n <= 1 { vec![arg.to_string()] } else { (1..=n).map(|i| format!("{arg}?disc={i}")).collect() })
        }
        _ => Ok(vec![arg.to_string()]),
    }
}

/// Open whatever the player gave us: a drive letter ("D:") or any disc image
/// (.cue .bin .img .iso .chd .pbp, or an .m3u list, which opens its first disc).
pub fn open(arg: &str) -> std::io::Result<Box<dyn Disc + Send>> {
    let a = arg.trim_end_matches(['\\', '/']);
    #[cfg(windows)]
    if a.len() == 2 && a.ends_with(':') {
        let d = windows_drive::WindowsDrive::open(a)?;
        return Ok(Box::new(Background::new(Box::new(d))));
    }
    if let Some(msf) = arg.strip_prefix("blank:") { return Ok(Box::new(BlankDisc::new(msf)?)); }
    let (p, number) = split_disc_number(arg);
    let path = std::path::Path::new(p);
    let err = |e: String| std::io::Error::other(e);
    Ok(match format_of(path)? {
        Format::Cue | Format::Bin => Box::new(Image::open(path)?),
        Format::Iso => Box::new(iso::Iso::open(path)?),
        Format::Chd => Box::new(chd::ChdDisc::open(path).map_err(err)?),
        Format::Pbp => Box::new(pbp::Pbp::open(path, number).map_err(err)?),
        Format::M3u => return open(&playlist(arg)?[0]),
    })
}

/// Read two discs sector by sector and check they're the same: same tracks, same length,
/// same 2352 bytes in every sector. Returns how many sectors matched, or what differs.
pub fn compare(a: &mut dyn Disc, b: &mut dyn Disc) -> Result<u32, String> {
    let ta: Vec<(u8, bool, u32)> = a.tracks().iter().map(|t| (t.number, t.audio, t.start)).collect();
    let tb: Vec<(u8, bool, u32)> = b.tracks().iter().map(|t| (t.number, t.audio, t.start)).collect();
    if ta != tb { return Err(format!("tracks differ: {ta:?} vs {tb:?}")); }
    if a.length() != b.length() { return Err(format!("lengths differ: {} vs {} sectors", a.length(), b.length())); }
    let (mut x, mut y) = ([0u8; RAW_SECTOR], [0u8; RAW_SECTOR]);
    for lba in 0..a.length() {
        a.read_raw(lba, &mut x).map_err(|e| format!("sector {lba}: {e}"))?;
        b.read_raw(lba, &mut y).map_err(|e| format!("sector {lba}: {e}"))?;
        if x != y {
            let at = x.iter().zip(&y).position(|(p, q)| p != q).unwrap();
            return Err(format!("sector {lba} differs (first at byte {at}: {:02x} vs {:02x})", x[at], y[at]));
        }
    }
    Ok(a.length())
}

/// The disc's name from its ISO 9660 volume descriptor (sector 16), if it has one.
pub fn volume_id(d: &mut dyn Disc) -> Option<String> {
    let pvd = d.read_data(16).ok()?;
    if &pvd[1..6] != b"CD001" { return None; }
    Some(String::from_utf8_lossy(&pvd[40..72]).trim().to_string())
}

/// Find a file in the disc's root folder (ISO 9660) and return its contents.
pub fn read_root_file(d: &mut dyn Disc, name: &str) -> std::io::Result<Option<Vec<u8>>> {
    let pvd = d.read_data(16)?;
    if &pvd[1..6] != b"CD001" { return Ok(None); }
    let le = |b: &[u8], o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let root_lba = le(&pvd, 156 + 2);
    let root_len = le(&pvd, 156 + 10);
    let mut dir = Vec::new();
    for i in 0..(root_len + 2047) / 2048 { dir.extend(d.read_data(root_lba + i)?); }
    let mut o = 0;
    while o < dir.len() {
        let len = dir[o] as usize;
        if len == 0 { o = (o / 2048 + 1) * 2048; continue; }
        let n = dir[o + 32] as usize;
        let fname = String::from_utf8_lossy(&dir[o + 33..o + 33 + n]).to_string();
        if fname.split(';').next().unwrap_or("").eq_ignore_ascii_case(name) {
            let (lba, size) = (le(&dir, o + 2), le(&dir, o + 10));
            let mut data = Vec::new();
            for i in 0..(size + 2047) / 2048 { data.extend(d.read_data(lba + i)?); }
            data.truncate(size as usize);
            return Ok(Some(data));
        }
        o += len;
    }
    Ok(None)
}

// ---------------------------------------------------------------------------------
// Real drives are slow (a seek can take 1/5 of a second). A helper thread owns the drive
// and reads ahead of the laser, so the sector the CD-ROM chip wants is almost always in
// memory already. When it isn't, the emulator waits for it: the game must see exactly the
// same timing every run, whatever the PC's drive is doing.
// ---------------------------------------------------------------------------------
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};

/// how far ahead of the laser the helper reads
const AHEAD: u32 = 96;

struct Shared {
    cache: HashMap<u32, Result<Box<[u8; RAW_SECTOR]>, String>>,
    /// where the laser is (the helper reads from here forward)
    want: u32,
    quit: bool,
}

pub struct Background {
    tracks: Vec<Track>,
    length: u32,
    shared: Arc<(Mutex<Shared>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Background {
    pub fn new(mut d: Box<dyn Disc + Send>) -> Self {
        let tracks = d.tracks().to_vec();
        let length = d.length();
        let shared = Arc::new((Mutex::new(Shared { cache: HashMap::new(), want: 0, quit: false }), Condvar::new()));
        let sh = shared.clone();
        let thread = std::thread::spawn(move || {
            let (lock, cv) = &*sh;
            loop {
                // find the next sector in the read-ahead window that we don't have yet
                let next = {
                    let mut g = lock.lock().unwrap();
                    loop {
                        if g.quit { return; }
                        let want = g.want;
                        // forget sectors far behind or far ahead of the laser
                        g.cache.retain(|&l, _| l + 32 >= want && l < want + AHEAD * 2);
                        let end = (want + AHEAD).min(length);
                        if let Some(l) = (want..end).find(|l| !g.cache.contains_key(l)) { break l; }
                        g = cv.wait(g).unwrap();
                    }
                };
                let mut buf = Box::new([0u8; RAW_SECTOR]);
                let r = d.read_raw(next, &mut buf).map(|_| buf).map_err(|e| e.to_string());
                let mut g = lock.lock().unwrap();
                g.cache.insert(next, r);
                cv.notify_all();
            }
        });
        Background { tracks, length, shared, thread: Some(thread) }
    }

    fn take(&self, lba: u32, out: &mut [u8; RAW_SECTOR]) -> std::io::Result<()> {
        let (lock, cv) = &*self.shared;
        let mut g = lock.lock().unwrap();
        // move the read-ahead window if the laser is outside it
        if lba < g.want || lba >= g.want + AHEAD / 2 { g.want = lba; cv.notify_all(); }
        loop {
            if let Some(r) = g.cache.get(&lba) {
                let res = match r {
                    Ok(b) => { out.copy_from_slice(&b[..]); Ok(()) }
                    Err(e) => Err(std::io::Error::other(e.clone())),
                };
                // reading this one moves the window forward
                if g.want < lba { g.want = lba; cv.notify_all(); }
                return res;
            }
            g = cv.wait(g).unwrap();
        }
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        { let (lock, cv) = &*self.shared; lock.lock().unwrap().quit = true; cv.notify_all(); }
        if let Some(t) = self.thread.take() { let _ = t.join(); }
    }
}

impl Disc for Background {
    fn tracks(&self) -> &[Track] { &self.tracks }
    fn info(&self) -> String { "real CD drive".into() }
    fn length(&self) -> u32 { self.length }
    fn read_raw(&mut self, lba: u32, out: &mut [u8; RAW_SECTOR]) -> std::io::Result<()> {
        self.take(lba, out)
    }
    fn hint(&mut self, lba: u32) {
        let (lock, cv) = &*self.shared;
        let mut g = lock.lock().unwrap();
        if lba < g.want || lba >= g.want + AHEAD / 2 { g.want = lba; cv.notify_all(); }
    }
}

/// Look in every CD/DVD drive for a PlayStation disc (one with a SYSTEM.CNF) and return its drive letter.
pub fn find_ps1_disc() -> Option<String> {
    #[cfg(windows)]
    for letter in windows_drive::optical_drives() {
        if let Ok(mut d) = windows_drive::WindowsDrive::open(&letter) {
            if matches!(read_root_file(&mut d, "SYSTEM.CNF"), Ok(Some(_))) { return Some(letter); }
        }
    }
    None
}

#[cfg(test)]
mod tests;
