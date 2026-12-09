//! The controller/memory-card port (SIO0), and the pad reading the BIOS does every frame.
//!
//! Every byte sent to a controller or card comes back with an answer byte at the same
//! time. After each byte, a device that wants more pulls the /ACK wire low, which
//! shows up as interrupt 7 - that's how we know someone is listening.

use crate::hw::*;

const ACK_WAIT: u32 = 600;

pub fn init() {
    w16(JOY_CTRL, 0x40); // reset
    w16(JOY_BAUD, 0x88); // 250 kHz
    w16(JOY_MODE, 0x0d); // 8 bits, no parity
    w16(JOY_CTRL, 0);
}

/// Pick port 0 or 1 (the plug on the left or right).
pub fn select(port: u32) {
    w16(JOY_CTRL, 0x1003 | ((port as u16 & 1) << 13));
    for _ in 0..40 { unsafe { core::arch::asm!("nop") } } // give the device a moment
}

pub fn deselect() {
    w16(JOY_CTRL, 0);
    for _ in 0..40 { unsafe { core::arch::asm!("nop") } }
}

/// Send one byte, get one back. Also says whether the device acknowledged it.
pub fn xfer(b: u8) -> (u8, bool) {
    irq_ack(IRQ_SIO0);
    w16(JOY_CTRL, r16(JOY_CTRL) | 0x10);
    let mut n = 0;
    while r16(JOY_STAT) & 1 == 0 && n < 10_000 { n += 1; }
    w8(JOY_DATA, b);
    n = 0;
    while r16(JOY_STAT) & 2 == 0 && n < 10_000 { n += 1; }
    let v = r8(JOY_DATA);
    let mut ack = false;
    for _ in 0..ACK_WAIT {
        if r32(I_STAT) & IRQ_SIO0 != 0 { ack = true; break; }
    }
    if ack {
        w16(JOY_CTRL, r16(JOY_CTRL) | 0x10);
        irq_ack(IRQ_SIO0);
    }
    (v, ack)
}

/// Read one controller into `buf` in the BIOS's pad-buffer format:
/// [0] = 00 ok / FF nothing there, [1] = controller type, [2..] = buttons and sticks.
pub fn read_pad(port: u32, buf: u32, size: u32) {
    if buf == 0 || size < 2 { return; }
    let out = |i: u32, v: u8| if i < size { w8(buf + i, v) };
    // nothing plugged in: status FF and no buttons pressed (all bits 1)
    let none = || { for i in 0..size { w8(buf + i, 0xff); } };
    select(port);
    let (_, ack) = xfer(0x01);
    if !ack { deselect(); none(); return; }
    let (id, ack) = xfer(0x42);
    if !ack { deselect(); none(); return; }
    let (_, mut ack) = xfer(0x00);
    let halfwords = if id & 0x0f == 0 { 16 } else { (id & 0x0f) as u32 };
    let mut i = 0;
    while i < halfwords * 2 && ack {
        let (v, a) = xfer(0x00);
        out(2 + i, v);
        ack = a;
        i += 1;
    }
    deselect();
    out(0, 0x00);
    out(1, id);
}

// ======================================================================================
// B(12h) InitPad / B(13h) StartPad / B(14h) StopPad: the BIOS reads both controllers
// once per frame (at vertical blank) into the game's two buffers.
// ======================================================================================

struct PadState { buf: [u32; 2], size: [u32; 2], on: bool, clear_vblank: u32, outdated_dest: u32 }
static mut PAD: PadState = PadState { buf: [0; 2], size: [0; 2], on: false, clear_vblank: 1, outdated_dest: 0 };
fn pad() -> &'static mut PadState { unsafe { &mut *core::ptr::addr_of_mut!(PAD) } }

static mut PAD_RP: crate::kernel::IntRp = crate::kernel::IntRp { next: 0, func2: 0, func1: 0, spare: 0 };

extern "C" fn pad_irq() -> u32 {
    let p = pad();
    if p.on && r32(I_STAT) & r32(I_MASK) & IRQ_VBLANK != 0 {
        read_pad(0, p.buf[0], p.size[0]);
        read_pad(1, p.buf[1], p.size[1]);
        if p.outdated_dest != 0 && p.buf[0] != 0 {
            // OutdatedPadInitAndStart: buttons of both pads packed into one word
            let a = r16(p.buf[0] + 2) as u32;
            let b = if p.buf[1] != 0 { r16(p.buf[1] + 2) as u32 } else { 0xffff };
            w32(p.outdated_dest, !(a | b << 16));
        }
    }
    0
}

/// Should the kernel acknowledge vblank because the pad driver is running? (ChangeClearPad)
pub fn wants_vblank_ack() -> bool { let p = pad(); p.on && p.clear_vblank != 0 }

/// B(12h) InitPad(buf1, siz1, buf2, siz2)
pub extern "C" fn init_pad(b1: u32, s1: u32, b2: u32, s2: u32) -> u32 {
    let p = pad();
    p.buf = [b1, b2];
    p.size = [s1, s2];
    for (b, s) in [(b1, s1), (b2, s2)] { if b != 0 && s >= 2 { w8(b, 0xff); w8(b + 1, 0); } }
    init();
    1
}
/// B(13h) StartPad: start reading every frame (and switch vblank + interrupts on).
pub extern "C" fn start_pad() -> u32 {
    let p = pad();
    p.on = true;
    p.clear_vblank = 1;
    unsafe {
        PAD_RP.func1 = pad_irq as usize as u32;
        crate::kernel::sys_enq_int_rp(2, core::ptr::addr_of_mut!(PAD_RP));
    }
    w32(I_MASK, r32(I_MASK) | IRQ_VBLANK);
    unsafe { crate::asm::set_sr(crate::asm::get_sr() | 0x401); }
    1
}
/// B(14h) StopPad
pub extern "C" fn stop_pad() {
    pad().on = false;
    unsafe { crate::kernel::sys_deq_int_rp(2, core::ptr::addr_of_mut!(PAD_RP)); }
}
/// B(5Bh) ChangeClearPad(int): 0 = a library acknowledges vblank itself
pub extern "C" fn change_clear_pad(v: u32) -> u32 {
    let old = pad().clear_vblank;
    pad().clear_vblank = v;
    old
}

static mut OUTDATED_BUFS: [[u8; 0x22]; 2] = [[0; 0x22]; 2];
/// B(15h) OutdatedPadInitAndStart(type, button_dest, unused, unused)
pub extern "C" fn outdated_pad_init_and_start(_t: u32, dest: u32) -> u32 {
    unsafe {
        let a = core::ptr::addr_of_mut!(OUTDATED_BUFS) as u32;
        init_pad(a, 0x22, a + 0x22, 0x22);
    }
    pad().outdated_dest = dest;
    start_pad();
    change_clear_pad(0);
    2
}
/// B(16h) OutdatedPadGetButtons
pub extern "C" fn outdated_pad_get_buttons() -> u32 {
    let d = pad().outdated_dest;
    if d != 0 { r32(d) } else { 0 }
}
