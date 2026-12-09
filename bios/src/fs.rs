//! Files: open/read/write/seek/close on "cdrom:", "bu00:"/"bu10:" (memory cards) and
//! "tty:" (the debug console), plus firstfile/nextfile/erase/rename/format.
//!
//! Each open file has a "File Control Block" (FCB); games get its number (the "fd").
//! fd 0 and 1 are the console (stdin/stdout), opened at boot like on a real PS1.

use crate::card;
use crate::cdrom;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Fcb {
    pub mode: u32,   // open mode (0 = free)
    pub slot: u32,   // memory card slot
    pub dev: u32,    // which device
    pub unused: u32,
    pub pos: u32,    // where the next read/write happens
    pub flags: u32,
    pub err: u32,    // last error on this file
    pub unused2: u32,
    pub size: u32,   // file size in bytes
    pub start: u32,  // CD: first sector; card: first directory block
    pub fd: u32,
}
const EMPTY: Fcb = Fcb { mode: 0, slot: 0, dev: 0, unused: 0, pos: 0, flags: 0, err: 0, unused2: 0, size: 0, start: 0, fd: 0 };
pub const N_FCB: usize = 16;
pub const FCB_TABLE_SIZE: u32 = (N_FCB * 0x2c) as u32;
pub const DCB_TABLE_SIZE: u32 = 0x140;
static mut FCBS: [Fcb; N_FCB] = [EMPTY; N_FCB];
static mut DCBS: [u32; 0x50] = [0; 0x50];
pub fn fcb_table() -> u32 { core::ptr::addr_of!(FCBS) as u32 }
pub fn dcb_table() -> u32 { core::ptr::addr_of!(DCBS) as u32 }

const DEV_TTY: u32 = 1;
const DEV_CD: u32 = 2;
const DEV_CARD: u32 = 3;

// open modes
const FREAD: u32 = 0x1;
const FWRITE: u32 = 0x2;
const FCREAT: u32 = 0x200;

// error numbers (GetLastError)
const ENOENT: u32 = 2;
const EBADF: u32 = 9;
const EEXIST: u32 = 17;
const ENODEV: u32 = 19;
const EINVAL: u32 = 22;
const ENOSPC: u32 = 28;
const EIO: u32 = 5;

static mut LAST_ERROR: u32 = 0;
fn fail(e: u32) -> i32 { unsafe { LAST_ERROR = e; } -1 }

fn fcbs() -> &'static mut [Fcb; N_FCB] { unsafe { &mut *core::ptr::addr_of_mut!(FCBS) } }
fn fcb(fd: u32) -> Option<&'static mut Fcb> {
    let f = fcbs().get_mut(fd as usize)?;
    if f.mode == 0 { None } else { Some(f) }
}

/// A zero-terminated string in memory, as a slice (max 255 bytes).
pub fn cstr(p: u32) -> &'static [u8] {
    if p == 0 { return &[]; }
    let mut n = 0;
    while n < 255 && unsafe { *((p + n) as *const u8) } != 0 { n += 1; }
    unsafe { core::slice::from_raw_parts(p as *const u8, n as usize) }
}

/// "*" matches anything after it, "?" matches any one letter.
pub fn wildcard(pat: &[u8], name: &[u8]) -> bool {
    let mut i = 0;
    for &p in pat {
        if p == b'*' { return true; }
        if i >= name.len() { return false; }
        if p != b'?' && p.to_ascii_uppercase() != name[i].to_ascii_uppercase() { return false; }
        i += 1;
    }
    i == name.len()
}

/// Split "bu10:NAME" into (device, slot, "NAME").
fn parse(name: &[u8]) -> Option<(u32, u32, &[u8])> {
    let colon = name.iter().position(|&c| c == b':')?;
    let dev = &name[..colon];
    let path = &name[colon + 1..];
    let low = |s: &[u8], w: &[u8]| s.len() >= w.len() && s[..w.len()].eq_ignore_ascii_case(w);
    if low(dev, b"cdrom") { return Some((DEV_CD, 0, path)); }
    if low(dev, b"bu") {
        let slot = match dev.get(2) { Some(b'1') => 1, _ => 0 };
        return Some((DEV_CARD, slot, path));
    }
    if low(dev, b"tty") { return Some((DEV_TTY, 0, path)); }
    None
}

/// Card file names have no folders: drop a leading "\" if a game adds one.
fn card_name(path: &[u8]) -> &[u8] {
    let mut p = path;
    while let [b'\\' | b'/', rest @ ..] = p { p = rest; }
    &p[..p.len().min(20)]
}

/// Open stdin/stdout on the console at boot.
pub fn init() {
    for f in fcbs().iter_mut() { *f = EMPTY; }
    for fd in 0..2 {
        let f = &mut fcbs()[fd];
        f.mode = FREAD | FWRITE;
        f.dev = DEV_TTY;
        f.fd = fd as u32;
    }
}

/// A(00h)/B(32h) FileOpen(filename, accessmode): returns fd or -1
pub extern "C" fn open(name: u32, mode: u32) -> i32 {
    let Some((dev, slot, path)) = parse(cstr(name)) else { return fail(ENODEV) };
    let Some(fd) = (2..N_FCB).find(|&i| fcbs()[i].mode == 0) else { return fail(EINVAL) };
    let mut f = EMPTY;
    f.mode = if mode & 0xffff == 0 { FREAD } else { mode & 0xffff };
    f.dev = dev;
    f.slot = slot;
    f.fd = fd as u32;
    match dev {
        DEV_TTY => {}
        DEV_CD => {
            if !cdrom::drive().disc { cdrom::check_disc(); }
            let Some(e) = cdrom::find(path) else { return fail(ENOENT) };
            if e.dir { return fail(ENOENT); }
            f.start = e.lba;
            f.size = e.size;
        }
        _ => {
            if !card::load_dir(slot) { return fail(if card::dir(slot).nocard { ENODEV } else { EIO }); }
            let nm = card_name(path);
            match card::find_file(slot, nm) {
                Some(i) => {
                    if mode & FCREAT != 0 { return fail(EEXIST); }
                    f.start = i as u32;
                    f.size = card::file_size(slot, i);
                }
                None => {
                    if mode & FCREAT == 0 { return fail(ENOENT); }
                    let blocks = (mode >> 16).max(1);
                    let Some(i) = card::create_file(slot, nm, blocks) else { return fail(ENOSPC) };
                    f.start = i as u32;
                    f.size = blocks * 8192;
                }
            }
        }
    }
    fcbs()[fd] = f;
    unsafe { LAST_ERROR = 0; }
    fd as i32
}

/// A(04h)/B(36h) FileClose(fd)
pub extern "C" fn close(fd: u32) -> i32 {
    match fcb(fd) { Some(f) => { if fd >= 2 { f.mode = 0; } fd as i32 } None => fail(EBADF) }
}

/// A(01h)/B(33h) FileSeek(fd, offset, seektype): 0 = from the start, 1 = from here
pub extern "C" fn seek(fd: u32, offset: i32, whence: u32) -> i32 {
    let Some(f) = fcb(fd) else { return fail(EBADF) };
    let p = match whence { 0 => offset, 1 => f.pos as i32 + offset, 2 => f.size as i32 + offset, _ => return fail(EINVAL) };
    if p < 0 { return fail(EINVAL); }
    f.pos = p as u32;
    p
}

/// A(02h)/B(34h) FileRead(fd, dst, length): returns bytes read or -1
pub extern "C" fn read(fd: u32, dst: u32, len: u32) -> i32 {
    let Some(f) = fcb(fd) else { return fail(EBADF) };
    match f.dev {
        DEV_TTY => { for i in 0..len { unsafe { *((dst + i) as *mut u8) = 0; } } len as i32 }
        DEV_CD => cd_read(f, dst, len),
        _ => card_io(f, dst, len, false),
    }
}

/// A(03h)/B(35h) FileWrite(fd, src, length)
pub extern "C" fn write(fd: u32, src: u32, len: u32) -> i32 {
    let Some(f) = fcb(fd) else { return fail(EBADF) };
    match f.dev {
        DEV_TTY => {
            for i in 0..len { unsafe { crate::asm::tty_putchar(*((src + i) as *const u8) as u32) }; }
            len as i32
        }
        DEV_CD => fail(EINVAL),
        _ => card_io(f, src, len, true),
    }
}

fn cd_read(f: &mut Fcb, dst: u32, len: u32) -> i32 {
    let len = len.min(f.size.saturating_sub(f.pos));
    let mut done = 0;
    while done < len {
        let lba = f.start + (f.pos >> 11);
        let off = f.pos & 2047;
        let out = dst + done;
        if off == 0 && len - done >= 2048 {
            // whole sectors go straight to the game's memory
            let n = (len - done) / 2048;
            if !cdrom::read_sectors(lba, n, out) { return fail(EIO); }
            cdrom::drive().cache_lba = u32::MAX;
            f.pos += n * 2048;
            done += n * 2048;
        } else {
            if !cdrom::read_cached(lba) { return fail(EIO); }
            let n = (2048 - off).min(len - done);
            crate::libc::copy(out, cdrom::sector().as_ptr() as u32 + off, n);
            f.pos += n;
            done += n;
        }
    }
    done as i32
}

/// Read or write a save, 128 bytes (one card sector) at a time.
fn card_io(f: &mut Fcb, buf: u32, len: u32, writing: bool) -> i32 {
    let len = len.min(f.size.saturating_sub(f.pos)) & !127;
    let mut done = 0;
    let mut result = card::CardResult::Ok(0);
    while done < len {
        let Some(block) = card::block_of(f.slot, f.start as usize, f.pos / 8192) else { break };
        let sector = (block as u32 + 1) * 64 + (f.pos % 8192) / 128;
        result = if writing { card::write_sector(f.slot, sector, buf + done) } else { card::read_sector(f.slot, sector, buf + done) };
        if !matches!(result, card::CardResult::Ok(_)) { break; }
        f.pos += 128;
        done += 128;
    }
    // games that opened the file "asynchronously" wait for the card event
    let spec = match result { card::CardResult::Ok(_) => card::EV_IOE, card::CardResult::NoCard => card::EV_TIMEOUT, _ => card::EV_ERROR };
    crate::kernel::deliver_event(card::HW_CARD, spec);
    crate::kernel::deliver_event(card::SW_CARD, spec);
    if spec != card::EV_IOE { f.err = EIO; return fail(EIO); }
    done as i32
}

/// A(05h)/B(37h) FileIoctl(fd, cmd, arg)
pub extern "C" fn ioctl(fd: u32, _cmd: u32, _arg: u32) -> i32 { if fcb(fd).is_some() { 1 } else { fail(EBADF) } }
/// A(07h)/B(39h) FileGetDeviceFlag(fd)
pub extern "C" fn get_device_flag(fd: u32) -> u32 {
    match fcb(fd) { Some(f) if f.dev == DEV_TTY => 1, Some(_) => 0x14, None => 0 }
}
/// A(08h)/B(3Ah) FileGetc(fd)
pub extern "C" fn getc(fd: u32) -> i32 {
    let mut c = 0u8;
    if read(fd, &mut c as *mut u8 as u32, 1) == 1 { c as i32 } else { -1 }
}
/// A(09h)/B(3Bh) FilePutc(char, fd)
pub extern "C" fn putc(c: u32, fd: u32) -> i32 {
    let b = c as u8;
    if write(fd, &b as *const u8 as u32, 1) == 1 { c as i32 } else { -1 }
}
/// B(54h) GetLastError
pub extern "C" fn get_last_error() -> u32 { unsafe { LAST_ERROR } }
/// B(55h) GetLastFileError(fd)
pub extern "C" fn get_last_file_error(fd: u32) -> u32 { fcbs().get(fd as usize).map(|f| f.err).unwrap_or(EBADF) }

// ---------------- folders and saves ----------------

/// What firstfile/nextfile fill in (0x28 bytes).
#[repr(C)]
pub struct DirEntry { pub name: [u8; 20], pub attr: u32, pub size: u32, pub next: u32, pub head: u32, pub system: [u8; 4] }

struct Search { dev: u32, slot: u32, next: usize, pattern: [u8; 64], plen: usize, dir: cdrom::Entry }
static mut SEARCH: Search = Search { dev: 0, slot: 0, next: 0, pattern: [0; 64], plen: 0, dir: cdrom::Entry { lba: 0, size: 0, dir: true } };
fn search() -> &'static mut Search { unsafe { &mut *core::ptr::addr_of_mut!(SEARCH) } }

fn fill(de: *mut DirEntry, name: &[u8], attr: u32, size: u32, head: u32) {
    let d = unsafe { &mut *de };
    d.name = [0; 20];
    let n = name.len().min(19);
    d.name[..n].copy_from_slice(&name[..n]);
    d.attr = attr;
    d.size = size;
    d.next = 0;
    d.head = head;
    d.system = [0; 4];
}

/// B(42h) firstfile(filename, direntry): first save/file matching a pattern like "bu00:*"
pub extern "C" fn firstfile(name: u32, de: *mut DirEntry) -> u32 {
    let Some((dev, slot, path)) = parse(cstr(name)) else { fail(ENODEV); return 0 };
    let s = search();
    s.dev = dev;
    s.slot = slot;
    s.next = 0;
    match dev {
        DEV_CARD => {
            if !card::load_dir(slot) { fail(ENODEV); return 0; }
            let p = card_name(path);
            s.plen = p.len().min(64);
            s.pattern[..s.plen].copy_from_slice(&p[..s.plen]);
            if s.plen == 0 { s.pattern[0] = b'*'; s.plen = 1; }
        }
        DEV_CD => {
            if !cdrom::drive().disc { cdrom::check_disc(); }
            // split "\FOLDER\PAT*" into the folder and the pattern
            let cut = path.iter().rposition(|&c| c == b'\\' || c == b'/').map(|p| p + 1).unwrap_or(0);
            let Some(dir) = cdrom::find(&path[..cut]) else { fail(ENOENT); return 0 };
            s.dir = dir;
            let p = &path[cut..];
            s.plen = p.len().min(64);
            s.pattern[..s.plen].copy_from_slice(&p[..s.plen]);
        }
        _ => { fail(EINVAL); return 0; }
    }
    nextfile(de)
}

/// B(43h) nextfile(direntry)
pub extern "C" fn nextfile(de: *mut DirEntry) -> u32 {
    let s = search();
    let pat = &s.pattern[..s.plen];
    match s.dev {
        DEV_CARD => {
            let deleted = card::get_card_find_mode() == 1;
            while s.next < 15 {
                let i = s.next;
                s.next += 1;
                if let Some((i, size)) = card::dir_entry(s.slot, i, pat, deleted) {
                    fill(de, card::entry_name(s.slot, i), 0x50, size, i as u32 + 1);
                    return de as u32;
                }
            }
            0
        }
        DEV_CD => {
            let mut index = 0usize;
            let want = s.next;
            let mut found = false;
            let dir = s.dir;
            cdrom::scan_dir(dir, |name, e| {
                let plain = match name.iter().position(|&c| c == b';') { Some(p) => &name[..p], None => name };
                if wildcard(pat, name) || wildcard(pat, plain) {
                    if index == want { fill(de, name, if e.dir { 0x10 } else { 0 }, e.size, e.lba); found = true; return true; }
                    index += 1;
                }
                false
            });
            if found { s.next += 1; de as u32 } else { 0 }
        }
        _ => 0,
    }
}

/// B(45h) FileDelete(filename)
pub extern "C" fn delete(name: u32) -> u32 {
    let Some((DEV_CARD, slot, path)) = parse(cstr(name)) else { fail(EINVAL); return 0 };
    if !card::load_dir(slot) { fail(ENODEV); return 0; }
    match card::find_file(slot, card_name(path)) {
        Some(i) => card::set_deleted(slot, i, true) as u32,
        None => { fail(ENOENT); 0 }
    }
}

/// B(46h) FileUndelete(filename)
pub extern "C" fn undelete(name: u32) -> u32 {
    let Some((DEV_CARD, slot, path)) = parse(cstr(name)) else { fail(EINVAL); return 0 };
    if !card::load_dir(slot) { fail(ENODEV); return 0; }
    let nm = card_name(path);
    for i in 0..15 {
        if card::dir_entry(slot, i, nm, true).is_some() { return card::set_deleted(slot, i, false) as u32; }
    }
    fail(ENOENT);
    0
}

/// B(44h) FileRename(old, new)
pub extern "C" fn rename(old: u32, new: u32) -> u32 {
    let (Some((DEV_CARD, slot, a)), Some((DEV_CARD, _, b))) = (parse(cstr(old)), parse(cstr(new))) else { fail(EINVAL); return 0 };
    if !card::load_dir(slot) { fail(ENODEV); return 0; }
    if card::find_file(slot, card_name(b)).is_some() { fail(EEXIST); return 0; }
    match card::find_file(slot, card_name(a)) {
        Some(i) => card::rename(slot, i, card_name(b)) as u32,
        None => { fail(ENOENT); 0 }
    }
}

/// B(41h) FormatDevice(devicename)
pub extern "C" fn format(name: u32) -> u32 {
    let Some((DEV_CARD, slot, _)) = parse(cstr(name)) else { fail(EINVAL); return 0 };
    card::format(slot) as u32
}

/// B(40h) chdir(name): only the CD has folders; we always work from the root.
pub extern "C" fn chdir(_name: u32) -> u32 { 1 }
/// B(59h) testdevice(devicename)
pub extern "C" fn testdevice(name: u32) -> u32 { parse(cstr(name)).is_some() as u32 }
/// B(47h) AddDevice / B(48h) RemoveDevice / B(49h) PrintInstalledDevices: our devices are built in.
pub extern "C" fn device_ok() -> u32 { 1 }
