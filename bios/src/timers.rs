//! The root counters (timers 0-2), and vertical blank as "counter 3".

use crate::hw::*;

/// B(02h) init_timer(t, reload, flags)
pub extern "C" fn init_timer(t: u32, reload: u32, flags: u32) -> u32 {
    if t > 2 { return 0; }
    w16(timer(t, 4), 0);
    w16(timer(t, 8), reload as u16);
    // count to the target and start again; interrupts repeat
    let mut mode: u16 = 0x0048;
    if flags & 0x1000 != 0 { mode |= 0x0010; } // interrupt when the target is reached
    if flags & 0x0010 != 0 { mode |= 0x0001; } // "gate": sync with the picture
    if flags & 0x0001 != 0 { mode |= if t == 2 { 0x0200 } else { 0x0100 }; } // other clock
    w16(timer(t, 4), mode);
    1
}
/// B(03h) get_timer(t)
pub extern "C" fn get_timer(t: u32) -> u32 { if t > 2 { 0 } else { r16(timer(t, 0)) as u32 } }
fn bit(t: u32) -> u32 { if t == 3 { IRQ_VBLANK } else { 0x10 << t } }
/// B(04h) enable_timer_irq(t)
pub extern "C" fn enable_timer_irq(t: u32) -> u32 { if t > 3 { return 0; } w32(I_MASK, r32(I_MASK) | bit(t)); 1 }
/// B(05h) disable_timer_irq(t)
pub extern "C" fn disable_timer_irq(t: u32) -> u32 { if t > 3 { return 0; } w32(I_MASK, r32(I_MASK) & !bit(t)); 1 }
/// B(06h) restart_timer(t)
pub extern "C" fn restart_timer(t: u32) -> u32 { if t > 2 { return 0; } w16(timer(t, 0), 0); 1 }

pub fn reset_all() {
    for t in 0..3 { w16(timer(t, 4), 0); w16(timer(t, 8), 0); w16(timer(t, 0), 0); }
}
