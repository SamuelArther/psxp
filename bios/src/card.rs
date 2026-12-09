//! Memory cards: reading/writing 128-byte sectors over the controller port, the card's
//! "directory" (its list of saves), and the "bu00:" / "bu10:" file device.
//!
//! A card is 128 KB = 16 blocks of 8 KB = 1024 sectors of 128 bytes.
//! Block 0 is the directory: sector 0 is the "MC" header, sectors 1..15 describe
//! blocks 1..15 (which save uses them, its name, its size, the next block of the save).
//!
//! The work is done right away, inside the call (interrupts off), and the finish
//! "events" games wait for are delivered before returning.

use crate::hw::*;
use crate::kernel::deliver_event;
use crate::sio::{deselect, select, xfer};

// events
pub const HW_CARD: u32 = 0xf000_0011;
pub const SW_CARD: u32 = 0xf400_0001;
pub const EV_IOE: u32 = 0x0004; // done
pub const EV_ERROR: u32 = 0x8000; // bad card
pub const EV_TIMEOUT: u32 = 0x0100; // no card
pub const EV_NEW: u32 = 0x2000; // a different card was put in

#[derive(PartialEq, Clone, Copy)]
pub enum CardResult { Ok(u8), NoCard, Error }

/// Read sector `sector` of the card in `slot` (0/1) into dst (128 bytes).
pub fn read_sector(slot: u32, sector: u32, dst: u32) -> CardResult {
    let sr = irq_off();
    select(slot);
    let r = (|| {
        let (_, ack) = xfer(0x81);
        if !ack { return CardResult::NoCard; }
        let (flag, _) = xfer(0x52); // 'R'
        let (a, _) = xfer(0);
        let (b, _) = xfer(0);
        if a != 0x5a || b != 0x5d { return CardResult::Error; }
        xfer((sector >> 8) as u8);
        xfer(sector as u8);
        let (c, _) = xfer(0);
        let (d, _) = xfer(0);
        if c != 0x5c || d != 0x5d { return CardResult::Error; }
        let (m, _) = xfer(0);
        let (l, _) = xfer(0);
        if ((m as u32) << 8 | l as u32) != sector { return CardResult::Error; }
        let mut sum = m ^ l;
        for i in 0..128 {
            let (v, _) = xfer(0);
            w8(dst + i, v);
            sum ^= v;
        }
        let (chk, _) = xfer(0);
        let (end, _) = xfer(0);
        if chk != sum || end != 0x47 { return CardResult::Error; }
        CardResult::Ok(flag)
    })();
    deselect();
    irq_restore(sr);
    r
}

/// Write 128 bytes from src to sector `sector` of the card in `slot`.
pub fn write_sector(slot: u32, sector: u32, src: u32) -> CardResult {
    let sr = irq_off();
    select(slot);
    let r = (|| {
        let (_, ack) = xfer(0x81);
        if !ack { return CardResult::NoCard; }
        let (flag, _) = xfer(0x57); // 'W'
        let (a, _) = xfer(0);
        let (b, _) = xfer(0);
        if a != 0x5a || b != 0x5d { return CardResult::Error; }
        let (m, l) = ((sector >> 8) as u8, sector as u8);
        xfer(m);
        xfer(l);
        let mut sum = m ^ l;
        for i in 0..128 {
            let v = r8(src + i);
            xfer(v);
            sum ^= v;
        }
        xfer(sum);
        let (c, _) = xfer(0);
        let (d, _) = xfer(0);
        let (end, _) = xfer(0);
        if c != 0x5c || d != 0x5d || end != 0x47 { return CardResult::Error; }
        CardResult::Ok(flag)
    })();
    deselect();
    irq_restore(sr);
    r
}

fn finish(r: CardResult) -> u32 {
    let spec = match r { CardResult::Ok(_) => EV_IOE, CardResult::NoCard => EV_TIMEOUT, CardResult::Error => EV_ERROR };
    unsafe { LAST_CARD_EVENT = spec; }
    deliver_event(HW_CARD, spec);
    deliver_event(SW_CARD, spec);
    1
}
static mut LAST_CARD_EVENT: u32 = 0;

fn slot_of(port: u32) -> u32 { (port >> 4) & 1 }

/// B(4Fh) read_card_sector(port, sector, dst)
/// (address 0 is fine: it's ordinary RAM, and games do pass it)
pub extern "C" fn read_card_sector(port: u32, sector: u32, dst: u32) -> u32 {
    if sector >= 1024 { return 0; }
    let r = read_sector(slot_of(port), sector, dst);
    if sector < 16 { dir(slot_of(port)).valid = false; }
    finish(r)
}
/// B(4Eh) write_card_sector(port, sector, src)
/// (Spyro writes the card's test sector 3Fh straight from address 0, whatever is there:
/// the data doesn't matter, the write just tells the card "I've seen you")
pub extern "C" fn write_card_sector(port: u32, sector: u32, src: u32) -> u32 {
    if sector >= 1024 { return 0; }
    let r = write_sector(slot_of(port), sector, src);
    if sector < 16 { dir(slot_of(port)).valid = false; }
    finish(r)
}

static mut SCRATCH: [u8; 128] = [0; 128];
fn scratch() -> u32 { core::ptr::addr_of_mut!(SCRATCH) as u32 }

/// A(ABh) _card_info(port): is there a card, and is it the same one as before?
pub extern "C" fn card_info(port: u32) -> u32 {
    let slot = slot_of(port);
    let r = read_sector(slot, 0, scratch());
    let spec = match r {
        CardResult::NoCard => { dir(slot).valid = false; EV_TIMEOUT }
        CardResult::Error => EV_ERROR,
        CardResult::Ok(flag) if flag & 0x08 != 0 && unsafe { ALLOW_NEW } == 0 => { dir(slot).valid = false; EV_NEW }
        CardResult::Ok(_) => EV_IOE,
    };
    deliver_event(HW_CARD, spec);
    deliver_event(SW_CARD, spec);
    1
}
/// B(4Dh) _card_info_subfunc(port)
pub extern "C" fn card_info_subfunc(port: u32) -> u32 { card_info(port) }

/// A(ACh) _card_load(port): read the card's directory.
pub extern "C" fn card_load(port: u32) -> u32 {
    let slot = slot_of(port);
    let ok = load_dir(slot);
    let spec = if ok { EV_IOE } else if dir(slot).nocard { EV_TIMEOUT } else { EV_ERROR };
    deliver_event(HW_CARD, spec);
    deliver_event(SW_CARD, spec);
    1
}

/// A(AFh) card_write_test(port): write the test sector (this also tells the card
/// "I've seen you", clearing its new-card flag).
pub extern "C" fn card_write_test(port: u32) -> u32 {
    crate::libc::zero(scratch(), 128);
    let r = write_sector(slot_of(port), 63, scratch());
    finish(r)
}

static mut ALLOW_NEW: u32 = 0;
/// B(50h) allow_new_card
pub extern "C" fn allow_new_card() { unsafe { ALLOW_NEW = 1; } }
/// A(ADh) _card_auto(flag)
pub extern "C" fn card_auto(_flag: u32) -> u32 { 1 }
/// B(4Ah) InitCard(pad_enable)
pub extern "C" fn init_card(_pad_enable: u32) { crate::sio::init(); }
/// B(4Bh) StartCard
pub extern "C" fn start_card() -> u32 { 1 }
/// B(4Ch) StopCard
pub extern "C" fn stop_card() -> u32 { 1 }
/// B(5Ch) get_card_status(slot): 1 = ready
pub extern "C" fn get_card_status(_slot: u32) -> u32 { 1 }
/// B(5Dh) wait_card_status(slot)
pub extern "C" fn wait_card_status(_slot: u32) -> u32 { 1 }
/// B(58h) get_bu_callback_port
pub extern "C" fn get_bu_callback_port() -> u32 { 0 }
/// A(55h)/A(70h) _bu_init
pub extern "C" fn bu_init() -> u32 {
    crate::sio::init();
    dir(0).valid = false;
    dir(1).valid = false;
    1
}
static mut FIND_MODE: u32 = 0;
/// C(1Ah) set_card_find_mode(mode)
pub extern "C" fn set_card_find_mode(m: u32) { unsafe { FIND_MODE = m; } }
/// C(1Dh) get_card_find_mode
pub extern "C" fn get_card_find_mode() -> u32 { unsafe { FIND_MODE } }

// ======================================================================================
// The directory
// ======================================================================================

pub struct Dir { pub valid: bool, pub nocard: bool, pub frames: [[u8; 128]; 15] }
static mut DIRS: [Dir; 2] = [
    Dir { valid: false, nocard: false, frames: [[0; 128]; 15] },
    Dir { valid: false, nocard: false, frames: [[0; 128]; 15] },
];
pub fn dir(slot: u32) -> &'static mut Dir { unsafe { &mut (*core::ptr::addr_of_mut!(DIRS))[slot as usize & 1] } }

pub fn load_dir(slot: u32) -> bool {
    let d = dir(slot);
    d.nocard = false;
    if d.valid { return true; }
    match read_sector(slot, 0, scratch()) {
        CardResult::Ok(_) => {}
        CardResult::NoCard => { d.nocard = true; return false; }
        CardResult::Error => return false,
    }
    // an unformatted card: no "MC" at the start
    if r8(scratch()) != b'M' || r8(scratch() + 1) != b'C' { return false; }
    for i in 0..15 {
        let at = d.frames[i].as_mut_ptr() as u32;
        if !matches!(read_sector(slot, 1 + i as u32, at), CardResult::Ok(_)) { return false; }
    }
    d.valid = true;
    true
}

fn checksum(f: &mut [u8; 128]) { let mut x = 0; for i in 0..127 { x ^= f[i]; } f[127] = x; }

fn write_frame(slot: u32, i: usize) -> bool {
    let d = dir(slot);
    checksum(&mut d.frames[i]);
    let at = d.frames[i].as_ptr() as u32;
    matches!(write_sector(slot, 1 + i as u32, at), CardResult::Ok(_))
}

fn frame_name(f: &[u8; 128]) -> &[u8] {
    let n = f[0x0a..0x1f].iter().position(|&c| c == 0).unwrap_or(21);
    &f[0x0a..0x0a + n]
}
fn u32_at(f: &[u8; 128], o: usize) -> u32 { u32::from_le_bytes([f[o], f[o + 1], f[o + 2], f[o + 3]]) }
fn set_u32(f: &mut [u8; 128], o: usize, v: u32) { f[o..o + 4].copy_from_slice(&v.to_le_bytes()); }

/// Find the first block of a save by name. Returns its directory index (0..14).
pub fn find_file(slot: u32, name: &[u8]) -> Option<usize> {
    let d = dir(slot);
    (0..15).find(|&i| (d.frames[i][0] == 0x51) && frame_name(&d.frames[i]) == name)
}

/// The directory index of the n-th block of a save.
pub fn block_of(slot: u32, first: usize, n: u32) -> Option<usize> {
    let d = dir(slot);
    let mut b = first;
    for _ in 0..n {
        let next = u16::from_le_bytes([d.frames[b][8], d.frames[b][9]]);
        if next as usize >= 15 { return None; }
        b = next as usize;
    }
    Some(b)
}

pub fn file_size(slot: u32, first: usize) -> u32 { u32_at(&dir(slot).frames[first], 4) }

/// Make a new save of `blocks` blocks. Returns its first directory index.
pub fn create_file(slot: u32, name: &[u8], blocks: u32) -> Option<usize> {
    let d = dir(slot);
    let blocks = blocks.clamp(1, 15) as usize;
    let mut free = [0usize; 15];
    let mut n = 0;
    for i in 0..15 {
        if n < blocks && matches!(d.frames[i][0], 0xa0 | 0xa1 | 0xa2 | 0xa3) { free[n] = i; n += 1; }
    }
    if n < blocks { return None; }
    for k in 0..blocks {
        let i = free[k];
        let f = &mut d.frames[i];
        *f = [0; 128];
        f[0] = if k == 0 { 0x51 } else if k == blocks - 1 { 0x53 } else { 0x52 };
        if blocks == 1 { f[0] = 0x51; }
        if k == 0 {
            set_u32(f, 4, blocks as u32 * 8192);
            let nl = name.len().min(20);
            f[0x0a..0x0a + nl].copy_from_slice(&name[..nl]);
        }
        let next: u16 = if k + 1 < blocks { free[k + 1] as u16 } else { 0xffff };
        f[8..10].copy_from_slice(&next.to_le_bytes());
    }
    for k in 0..blocks { if !write_frame(slot, free[k]) { return None; } }
    Some(free[0])
}

/// Delete (or undelete) a save: flip its blocks between "used" and "deleted".
pub fn set_deleted(slot: u32, first: usize, deleted: bool) -> bool {
    let d = dir(slot);
    let mut b = first;
    for _ in 0..15 {
        let s = d.frames[b][0];
        d.frames[b][0] = if deleted { (s & 0x0f) | 0xa0 } else { (s & 0x0f) | 0x50 };
        if !write_frame(slot, b) { return false; }
        let next = u16::from_le_bytes([d.frames[b][8], d.frames[b][9]]);
        if next as usize >= 15 { break; }
        b = next as usize;
    }
    true
}

pub fn rename(slot: u32, first: usize, name: &[u8]) -> bool {
    let d = dir(slot);
    let f = &mut d.frames[first];
    for i in 0x0a..0x1f { f[i] = 0; }
    let nl = name.len().min(20);
    f[0x0a..0x0a + nl].copy_from_slice(&name[..nl]);
    write_frame(slot, first)
}

/// Format the card: empty directory, every block free.
pub fn format(slot: u32) -> bool {
    let buf = scratch();
    let mut f = [0u8; 128];
    f[0] = b'M';
    f[1] = b'C';
    checksum(&mut f);
    let ok = |r: CardResult| matches!(r, CardResult::Ok(_));
    if !ok(write_sector(slot, 0, f.as_ptr() as u32)) { return false; }
    for i in 1..16 {
        let mut e = [0u8; 128];
        e[0] = 0xa0;
        e[8] = 0xff;
        e[9] = 0xff;
        checksum(&mut e);
        if !ok(write_sector(slot, i, e.as_ptr() as u32)) { return false; }
    }
    // the "broken sector" list: nothing broken
    for i in 16..36 {
        let mut e = [0u8; 128];
        set_u32(&mut e, 0, 0xffff_ffff);
        e[8] = 0xff;
        e[9] = 0xff;
        checksum(&mut e);
        if !ok(write_sector(slot, i, e.as_ptr() as u32)) { return false; }
    }
    crate::libc::zero(buf, 128);
    for i in 36..63 { if !ok(write_sector(slot, i, buf)) { return false; } }
    if !ok(write_sector(slot, 63, f.as_ptr() as u32)) { return false; }
    dir(slot).valid = false;
    true
}

/// For firstfile/nextfile: the save at directory index i, if it matches the pattern.
pub fn dir_entry(slot: u32, i: usize, pattern: &[u8], deleted: bool) -> Option<(usize, u32)> {
    let d = dir(slot);
    let want = if deleted { 0xa1 } else { 0x51 };
    let f = &d.frames[i];
    if f[0] != want { return None; }
    if !crate::fs::wildcard(pattern, frame_name(f)) { return None; }
    Some((i, u32_at(f, 4)))
}
pub fn entry_name(slot: u32, i: usize) -> &'static [u8] { frame_name(&dir(slot).frames[i]) }
