//! Talking to the PS1's chips: every chip is a set of "registers" at fixed addresses.

#[inline(always)]
pub fn w32(a: u32, v: u32) { unsafe { (a as *mut u32).write_volatile(v) } }
#[inline(always)]
pub fn r32(a: u32) -> u32 { unsafe { (a as *const u32).read_volatile() } }
#[inline(always)]
pub fn w16(a: u32, v: u16) { unsafe { (a as *mut u16).write_volatile(v) } }
#[inline(always)]
pub fn r16(a: u32) -> u16 { unsafe { (a as *const u16).read_volatile() } }
#[inline(always)]
pub fn w8(a: u32, v: u8) { unsafe { (a as *mut u8).write_volatile(v) } }
#[inline(always)]
pub fn r8(a: u32) -> u8 { unsafe { (a as *const u8).read_volatile() } }

// interrupt controller
pub const I_STAT: u32 = 0x1f80_1070;
pub const I_MASK: u32 = 0x1f80_1074;
pub const IRQ_VBLANK: u32 = 1 << 0;
pub const IRQ_CDROM: u32 = 1 << 2;
pub const IRQ_SIO0: u32 = 1 << 7;

// DMA
pub const DPCR: u32 = 0x1f80_10f0;
pub const DICR: u32 = 0x1f80_10f4;
pub const DMA2_MADR: u32 = 0x1f80_10a0;
pub const DMA2_BCR: u32 = 0x1f80_10a4;
pub const DMA2_CHCR: u32 = 0x1f80_10a8;

// timers (root counters): count, mode, target, 16 bytes apart
pub const fn timer(t: u32, reg: u32) -> u32 { 0x1f80_1100 + t * 0x10 + reg }

// GPU
pub const GP0: u32 = 0x1f80_1810;
pub const GP1: u32 = 0x1f80_1814;

// controller / memory card port (SIO0)
pub const JOY_DATA: u32 = 0x1f80_1040;
pub const JOY_STAT: u32 = 0x1f80_1044;
pub const JOY_MODE: u32 = 0x1f80_1048;
pub const JOY_CTRL: u32 = 0x1f80_104a;
pub const JOY_BAUD: u32 = 0x1f80_104e;

// CD-ROM drive
pub const CD_INDEX: u32 = 0x1f80_1800;
pub const CD_REG1: u32 = 0x1f80_1801;
pub const CD_REG2: u32 = 0x1f80_1802;
pub const CD_REG3: u32 = 0x1f80_1803;

// sound chip
pub const SPU_MAIN_VOL_L: u32 = 0x1f80_1d80;
pub const SPU_MAIN_VOL_R: u32 = 0x1f80_1d82;
pub const SPU_REVERB_VOL_L: u32 = 0x1f80_1d84;
pub const SPU_REVERB_VOL_R: u32 = 0x1f80_1d86;
pub const SPU_KEY_OFF: u32 = 0x1f80_1d8c;
pub const SPU_CD_VOL_L: u32 = 0x1f80_1db0;
pub const SPU_CD_VOL_R: u32 = 0x1f80_1db2;
pub const SPU_CTRL: u32 = 0x1f80_1daa;
pub const SPU_STAT: u32 = 0x1f80_1dae;

/// Acknowledge (clear) interrupts in I_STAT. Writing a 0 bit clears it.
#[inline(always)]
pub fn irq_ack(bits: u32) { w32(I_STAT, !bits) }

/// Turn interrupts off (returns the old SR so it can be put back).
pub fn irq_off() -> u32 {
    let sr = unsafe { crate::asm::get_sr() };
    unsafe { crate::asm::set_sr(sr & !0x401) };
    sr
}
pub fn irq_restore(sr: u32) { unsafe { crate::asm::set_sr(sr) } }

/// Wait for the TV's vertical blank by watching the interrupt flag (even when the
/// interrupt itself is switched off). Used during boot, before any game runs.
pub fn wait_vblank_polled() {
    irq_ack(IRQ_VBLANK);
    let mut n = 0u32;
    while r32(I_STAT) & IRQ_VBLANK == 0 {
        n += 1;
        if n > 2_000_000 { break; } // no GPU clock? don't hang forever
    }
    irq_ack(IRQ_VBLANK);
}
