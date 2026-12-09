//! Our own CD-ROM driver, plus a reader for the disc's file system (ISO9660).
//!
//! The drive is driven by "polling": we send it a command and keep checking its
//! interrupt flag until it answers. Simple and reliable, and the BIOS only needs the
//! drive at boot (and for the rare game that loads files through the BIOS).

use crate::hw::*;

const ACK_WAIT: u32 = 2_000_000;
const LONG_WAIT: u32 = 60_000_000;

pub struct Drive {
    pub stat: u8,
    pub version: [u8; 4],
    pub version_ok: bool,
    pub disc: bool,
    /// The ISO9660 volume name, zero-terminated (empty if no disc).
    pub volume: [u8; 33],
    pub root_lba: u32,
    pub root_size: u32,
    /// one sector kept in memory, so small reads in a row don't hit the drive again
    pub cache_lba: u32,
}

pub static mut DRIVE: Drive = Drive {
    stat: 0, version: [0; 4], version_ok: false, disc: false, volume: [0; 33],
    root_lba: 0, root_size: 0, cache_lba: u32::MAX,
};
pub static mut SECTOR: [u8; 2048] = [0; 2048];

pub fn drive() -> &'static mut Drive { unsafe { &mut *core::ptr::addr_of_mut!(DRIVE) } }
pub fn sector() -> &'static mut [u8; 2048] { unsafe { &mut *core::ptr::addr_of_mut!(SECTOR) } }

// ---------------- talking to the drive ----------------

fn index(i: u8) { w8(CD_INDEX, i); }
fn int_flags() -> u8 { index(1); r8(CD_REG3) & 7 }
fn ack_all() { index(1); w8(CD_REG3, 0x1f); irq_ack(IRQ_CDROM); }

fn wait_int(limit: u32) -> u8 {
    let mut n = 0;
    while n < limit {
        let f = int_flags();
        if f != 0 { return f; }
        n += 1;
    }
    0
}

fn read_response(resp: &mut [u8; 16]) -> usize {
    let mut n = 0;
    while r8(CD_INDEX) & 0x20 != 0 && n < 16 { resp[n] = r8(CD_REG1); n += 1; }
    n
}

/// Send a command, wait for its first answer. Returns the interrupt number (3 = OK,
/// 5 = error, 0 = no answer at all).
pub fn command(cmd: u8, params: &[u8], resp: &mut [u8; 16]) -> u8 {
    let mut n = 0;
    while r8(CD_INDEX) & 0x80 != 0 && n < ACK_WAIT { n += 1; }
    ack_all();
    index(1);
    w8(CD_REG3, 0x40); // empty the parameter queue
    index(0);
    for &p in params { w8(CD_REG2, p); }
    w8(CD_REG1, cmd);
    let i = wait_int(ACK_WAIT);
    read_response(resp);
    ack_all();
    if i != 0 { drive().stat = resp[0]; }
    i
}

/// Some commands answer twice (e.g. "done seeking"). Wait for the second answer.
pub fn second_answer(resp: &mut [u8; 16]) -> u8 {
    let i = wait_int(LONG_WAIT);
    read_response(resp);
    ack_all();
    i
}

fn bcd(v: u32) -> u8 { ((v / 10) << 4 | (v % 10)) as u8 }

/// Reset the drive and ask it who it is.
pub fn init() -> bool {
    let mut r = [0u8; 16];
    index(1);
    w8(CD_REG2, 0x1f); // let it signal every kind of interrupt
    ack_all();
    let ok = command(0x0a, &[], &mut r) == 3 && second_answer(&mut r) == 2; // Init
    command(0x0c, &[], &mut r); // Demute
    // Test(20h): the drive's firmware date and version
    let d = drive();
    if command(0x19, &[0x20], &mut r) == 3 {
        d.version = [r[0], r[1], r[2], r[3]];
        d.version_ok = true;
    }
    command(0x01, &[], &mut r); // Getstat (also clears "the lid was opened")
    ok
}

/// Is there a PlayStation disc in the drive? (GetID). Reads the volume name too.
pub fn check_disc() -> bool {
    let mut r = [0u8; 16];
    let d = drive();
    d.disc = false;
    d.cache_lba = u32::MAX;
    d.volume = [0; 33];
    command(0x01, &[], &mut r);
    if r[0] & 0x10 != 0 { command(0x01, &[], &mut r); } // the lid-open flag sticks once
    if command(0x1a, &[], &mut r) != 3 { return false; }
    let i = second_answer(&mut r);
    if i != 2 { return false; }
    d.disc = true;
    // the volume descriptor (sector 16) names the disc and points at the root folder
    if !read_sectors(16, 1, sector().as_mut_ptr() as u32) { d.disc = false; return false; }
    let s = sector();
    if &s[1..6] != b"CD001" { d.disc = false; return false; }
    let mut n = 0;
    for i in 0..32 { d.volume[i] = s[40 + i]; if s[40 + i] != b' ' && s[40 + i] != 0 { n = i + 1; } }
    d.volume[n] = 0;
    d.root_lba = le32(&s[156 + 2..]);
    d.root_size = le32(&s[156 + 10..]);
    d.cache_lba = 16;
    true
}

pub fn le32(b: &[u8]) -> u32 { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) }

/// Read `count` 2048-byte sectors starting at `lba` into memory at `dst`.
pub fn read_sectors(lba: u32, count: u32, dst: u32) -> bool {
    let mut r = [0u8; 16];
    for _attempt in 0..4 {
        if command(0x0e, &[0x80], &mut r) != 3 { continue; } // Setmode: double speed, 2048-byte sectors
        let pos = lba + 150; // sector numbers on the disc start 2 seconds in
        let (m, s, f) = (pos / (75 * 60), (pos / 75) % 60, pos % 75);
        if command(0x02, &[bcd(m), bcd(s), bcd(f)], &mut r) != 3 { continue; } // Setloc
        if command(0x06, &[], &mut r) != 3 { continue; } // ReadN
        let mut got = 0;
        let mut failed = false;
        while got < count {
            let i = wait_int(LONG_WAIT);
            read_response(&mut r);
            if i == 1 {
                index(0);
                w8(CD_REG3, 0x80); // "I want the data"
                let out = dst + got * 2048;
                if out & 3 == 0 {
                    for k in 0..512 {
                        let w = r8(CD_REG2) as u32 | (r8(CD_REG2) as u32) << 8 | (r8(CD_REG2) as u32) << 16 | (r8(CD_REG2) as u32) << 24;
                        w32(out + k * 4, w);
                    }
                } else {
                    for k in 0..2048 { w8(out + k, r8(CD_REG2)); }
                }
                ack_all();
                got += 1;
            } else {
                ack_all();
                if i == 5 || i == 0 { failed = true; break; }
            }
        }
        // stop reading
        if command(0x09, &[], &mut r) == 3 { second_answer(&mut r); }
        if !failed && got == count { return true; }
    }
    false
}

/// Read one sector into the shared sector buffer (cached).
pub fn read_cached(lba: u32) -> bool {
    let d = drive();
    if d.cache_lba == lba { return true; }
    d.cache_lba = u32::MAX;
    if !read_sectors(lba, 1, sector().as_mut_ptr() as u32) { return false; }
    d.cache_lba = lba;
    true
}

// ---------------- the file system (ISO9660) ----------------

/// What we know about a file or folder on the disc.
#[derive(Clone, Copy)]
pub struct Entry { pub lba: u32, pub size: u32, pub dir: bool }

fn upper(c: u8) -> u8 { c.to_ascii_uppercase() }

/// Does the name in a folder entry match what was asked for? "FILE.EXE" matches
/// "FILE.EXE;1"; letters can be any case.
fn name_matches(rec: &[u8], want: &[u8]) -> bool {
    let want_has_version = want.contains(&b';');
    let mut rec_len = rec.len();
    if !want_has_version { if let Some(p) = rec.iter().position(|&c| c == b';') { rec_len = p; } }
    let rec = &rec[..rec_len];
    // "NAME.;1" style: a dot with no extension
    let strip = |s: &[u8]| -> usize {
        let mut n = s.len();
        if let Some(p) = s.iter().position(|&c| c == b';') { if p > 0 && s[p - 1] == b'.' { return n; } }
        if n > 0 && s[n - 1] == b'.' { n -= 1; }
        n
    };
    let (a, b) = (&rec[..strip(rec)], &want[..strip(want)]);
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| upper(*x) == upper(*y))
}

/// Walk through the entries of a folder. `f` gets (name, entry) and returns true to stop.
pub fn scan_dir(dir: Entry, mut f: impl FnMut(&[u8], Entry) -> bool) -> bool {
    let sectors = (dir.size + 2047) / 2048;
    for s in 0..sectors {
        if !read_cached(dir.lba + s) { return false; }
        let mut name = [0u8; 64];
        let mut o = 0usize;
        while o < 2048 {
            let buf = sector();
            let len = buf[o] as usize;
            if len == 0 || o + len > 2048 { break; }
            let nlen = (buf[o + 32] as usize).min(64);
            name[..nlen].copy_from_slice(&buf[o + 33..o + 33 + nlen]);
            let e = Entry { lba: le32(&buf[o + 2..]), size: le32(&buf[o + 10..]), dir: buf[o + 25] & 2 != 0 };
            o += len;
            // skip the "." and ".." entries (names 0x00 and 0x01)
            if nlen == 1 && name[0] <= 1 { continue; }
            if f(&name[..nlen], e) { return true; }
            if drive().cache_lba != dir.lba + s && !read_cached(dir.lba + s) { return false; }
        }
    }
    false
}

/// Find a file like "\SCUS_942.28;1" or "DATA\LEVEL1.BIN".
pub fn find(path: &[u8]) -> Option<Entry> {
    let d = drive();
    if !d.disc { return None; }
    let mut cur = Entry { lba: d.root_lba, size: d.root_size, dir: true };
    let mut rest = path;
    loop {
        while let [b'\\' | b'/', tail @ ..] = rest { rest = tail; }
        if rest.is_empty() || rest[0] == 0 { return Some(cur); }
        let end = rest.iter().position(|&c| c == b'\\' || c == b'/' || c == 0).unwrap_or(rest.len());
        let part = &rest[..end];
        rest = &rest[end..];
        if !cur.dir { return None; }
        let mut found = None;
        scan_dir(cur, |name, e| { if name_matches(name, part) { found = Some(e); true } else { false } });
        cur = found?;
    }
}

// ---------------- A0 CD functions ----------------

/// A(54h)/A(71h) CdInit
pub extern "C" fn cd_init() -> u32 { init(); check_disc() as u32 }
/// A(56h)/A(72h) CdRemove: stop the BIOS using the drive (games' own CD code takes over).
/// Our driver only runs when called, so there's nothing to switch off.
pub extern "C" fn cd_remove() -> u32 { drive().cache_lba = u32::MAX; 1 }
/// A(A4h) CdGetLbn(filename): the sector a file starts at, or -1
pub extern "C" fn cd_get_lbn(name: u32) -> i32 {
    let s = crate::fs::cstr(name);
    let path = match s.iter().position(|&c| c == b':') { Some(p) => &s[p + 1..], None => s };
    if !drive().disc { check_disc(); }
    match find(path) { Some(e) => e.lba as i32, None => -1 }
}
/// A(A5h) CdReadSector(count, sector, buffer): returns count, or -1
pub extern "C" fn cd_read_sector(count: u32, lba: u32, buf: u32) -> i32 {
    drive().cache_lba = u32::MAX;
    if read_sectors(lba, count, buf) { count as i32 } else { -1 }
}
/// A(A6h) CdGetStatus
pub extern "C" fn cd_get_status() -> u32 {
    let mut r = [0u8; 16];
    command(0x01, &[], &mut r);
    r[0] as u32
}
/// A(7Eh) CdAsyncReadSector(count, dst, mode): done right away here.
pub extern "C" fn cd_async_read_sector(count: u32, dst: u32, _mode: u32) -> u32 {
    let lba = unsafe { ASYNC_LBA };
    if read_sectors(lba, count, dst) { 1 } else { 0 }
}
static mut ASYNC_LBA: u32 = 0;
/// A(78h) CdAsyncSeekL(src): src = minute, second, sector (BCD)
pub extern "C" fn cd_async_seek_l(src: *const u8) -> u32 {
    let b = |i: usize| { let v = unsafe { *src.add(i) } as u32; (v >> 4) * 10 + (v & 15) };
    unsafe { ASYNC_LBA = (b(0) * 60 + b(1)) * 75 + b(2) - 150; }
    1
}
/// A(7Ch) CdAsyncGetStatus(dst)
pub extern "C" fn cd_async_get_status(dst: *mut u32) -> u32 {
    let s = cd_get_status();
    if !dst.is_null() { unsafe { *dst = s; } }
    1
}
/// A(81h) CdAsyncSetMode(mode)
pub extern "C" fn cd_async_set_mode(mode: u32) -> u32 {
    let mut r = [0u8; 16];
    (command(0x0e, &[mode as u8], &mut r) == 3) as u32
}
