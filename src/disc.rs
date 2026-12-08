//! Discs: where the CD-ROM chip gets its sectors from.
//!
//! A PS1 disc is a list of 2352-byte raw sectors (sync, header, data, error correction).
//! PSXP reads them from:
//!   - a real disc in a real drive, live, sector by sector (like the console does)
//!   - disc images (.bin/.cue) [coming next]
//!
//! Only reading. PSXP never writes to, ejects, or changes a drive.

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

    /// the 2048 data bytes of a Mode 2 Form 1 sector (what filesystems use)
    fn read_data(&mut self, lba: u32) -> std::io::Result<Vec<u8>> {
        let mut raw = [0u8; RAW_SECTOR];
        self.read_raw(lba, &mut raw)?;
        Ok(raw[24..24 + 2048].to_vec())
    }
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

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(name: *const u16, access: u32, share: u32, sec: *mut c_void, disp: u32, flags: u32, tmpl: Handle) -> Handle;
        fn DeviceIoControl(h: Handle, code: u32, inb: *const c_void, insz: u32, outb: *mut c_void, outsz: u32, ret: *mut u32, ov: *mut c_void) -> i32;
        fn CloseHandle(h: Handle) -> i32;
    }

    pub struct WindowsDrive {
        h: Handle,
        tracks: Vec<Track>,
        length: u32,
    }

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

    impl WindowsDrive {
        /// `letter` like "D:"
        pub fn open(letter: &str) -> std::io::Result<Self> {
            let path: Vec<u16> = format!("\\\\.\\{}", letter.trim_end_matches('\\')).encode_utf16().chain([0]).collect();
            // read-only access
            let h = unsafe { CreateFileW(path.as_ptr(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null_mut(), OPEN_EXISTING, 0, std::ptr::null_mut()) };
            if h == INVALID { return Err(std::io::Error::last_os_error()); }
            let mut d = WindowsDrive { h, tracks: vec![], length: 0 };
            // is there a disc in it?
            ioctl(h, IOCTL_STORAGE_CHECK_VERIFY, &[], &mut [])?;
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
            // RAW_READ_INFO: DiskOffset (bytes, as if sectors were 2048), SectorCount, TrackMode
            // TrackMode: 0 = YellowMode2 for data (on drives tested this returns the full 2352-byte
            // sector with sync + header), 2 = CDDA for audio. PSXP_RAWMODE overrides it for odd drives.
            let audio = self.tracks.iter().rev().find(|t| t.start <= lba).map(|t| t.audio).unwrap_or(false);
            let mut info = [0u8; 16];
            info[0..8].copy_from_slice(&(lba as u64 * 2048).to_le_bytes());
            info[8..12].copy_from_slice(&1u32.to_le_bytes());
            let mode = std::env::var("PSXP_RAWMODE").ok().and_then(|v| v.parse().ok()).unwrap_or(if audio { 2u32 } else { 0u32 });
            info[12..16].copy_from_slice(&mode.to_le_bytes());
            let n = ioctl(self.h, IOCTL_CDROM_RAW_READ, &info, out)?;
            if n as usize != RAW_SECTOR {
                return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "short sector read"));
            }
            Ok(())
        }
    }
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
