//! The 3 hardware timers. Games use them to measure time and for sound/animation timing.
//!   timer 0: CPU clock or GPU dot clock
//!   timer 1: CPU clock or horizontal blanks (one per TV line)
//!   timer 2: CPU clock or CPU clock / 8

#[derive(Clone, Default)]
pub struct Timer {
    pub counter: u32,
    pub mode: u32,
    pub target: u32,
    frac: u32,       // leftover for divided clocks
    irq_done: bool,  // one-shot mode: already fired since the last mode write
}

#[derive(Clone, Default)]
pub struct Timers {
    pub t: [Timer; 3],
}

impl Timers {
    pub fn read(&mut self, n: usize, reg: u32) -> u32 {
        let t = &mut self.t[n];
        match reg {
            0 => t.counter,
            4 => {
                let v = t.mode;
                t.mode &= !(3 << 11); // "reached target/0xFFFF" flags clear when read
                v
            }
            _ => t.target,
        }
    }

    pub fn write(&mut self, n: usize, reg: u32, v: u32) {
        let t = &mut self.t[n];
        match reg {
            0 => t.counter = v & 0xffff,
            4 => {
                t.mode = (v & 0x3ff) | (1 << 10); // bit 10 = "no IRQ" (active low)
                t.counter = 0;
                t.irq_done = false;
            }
            _ => t.target = v & 0xffff,
        }
    }

    /// Advance. `dots` = GPU dot clocks, `hblanks` = lines finished, `cycles` = CPU cycles.
    /// Returns a bitmask of timers that want an interrupt.
    pub fn tick(&mut self, cycles: u32, dots: u32, hblanks: u32) -> u32 {
        let mut irqs = 0;
        for n in 0..3 {
            let t = &mut self.t[n];
            let src = (t.mode >> 8) & 3;
            let sync = t.mode & 1 != 0;
            let sync_mode = (t.mode >> 1) & 3;
            if n == 2 && sync && (sync_mode == 0 || sync_mode == 3) { continue; } // stopped
            let ticks = match (n, src) {
                (0, 1) | (0, 3) => dots,
                (1, 1) | (1, 3) => hblanks,
                (2, 2) | (2, 3) => { t.frac += cycles; let k = t.frac / 8; t.frac %= 8; k }
                _ => cycles,
            };
            if ticks == 0 { continue; }
            let target = if t.target == 0 { 0x10000 } else { t.target };
            let mut c = t.counter + ticks;
            let mut fire = false;
            if t.counter < target && c >= target {
                t.mode |= 1 << 11;
                if t.mode & (1 << 4) != 0 { fire = true; }
                if t.mode & (1 << 3) != 0 { c = (c - target) % target.max(1); }
            }
            if c >= 0x10000 {
                t.mode |= 1 << 12;
                if t.mode & (1 << 5) != 0 { fire = true; }
                c &= 0xffff;
            }
            t.counter = c;
            if fire {
                let repeat = t.mode & (1 << 6) != 0;
                if repeat || !t.irq_done {
                    t.irq_done = true;
                    if t.mode & (1 << 7) != 0 {
                        t.mode ^= 1 << 10; // toggle mode
                        if t.mode & (1 << 10) == 0 { irqs |= 1 << n; }
                    } else {
                        t.mode &= !(1 << 10); // pulse: briefly low...
                        irqs |= 1 << n;
                        t.mode |= 1 << 10; // ...and back
                    }
                }
            }
        }
        irqs
    }
}
