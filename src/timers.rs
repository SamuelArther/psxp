//! The 3 hardware timers. Games use them to measure time and for sound/animation timing.
//!   timer 0: CPU clock or GPU dot clock;     can sync to the horizontal blank (Hblank)
//!   timer 1: CPU clock or Hblanks (lines);  can sync to the vertical blank (Vblank)
//!   timer 2: CPU clock or CPU clock / 8;    can be stopped
//!
//! Each timer has 3 registers: the counter, a mode register and a target.
//! Mode register bits (psx-spx "Timers"):
//!    0    sync on (1) or free running (0)
//!    1-2  sync mode (what the blank does, see `tick`)
//!    3    go back to 0 after reaching the target (1) or after 0xFFFF (0)
//!    4    interrupt when the counter reaches the target
//!    5    interrupt when the counter reaches 0xFFFF
//!    6    interrupt every time (1) or only once (0)
//!    7    interrupt line toggles (1) or gives a short pulse (0)
//!    8-9  which clock it counts
//!    10   interrupt line, active low: 0 = interrupting
//!    11   reached the target since the mode was last read
//!    12   reached 0xFFFF since the mode was last read
//!
//! The behaviour of every sync mode and of "reset at target" is checked against the
//! real-console log of the ps1-tests program timers (see tests/ps1tests.py).

#[derive(Clone, Default)]
pub struct Timer {
    pub counter: u32,
    pub mode: u32,
    pub target: u32,
    frac: u32,          // leftover CPU cycles for the divided-by-8 clock (timer 2)
    irq_done: bool,     // one-shot mode: already fired since the last mode write
    hold_zero: bool,    // just went back to 0 at the target: stays at 0 for one more tick
    blank_seen: bool,   // sync mode 3: the blank has happened, now running freely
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
            0 => { t.counter = v & 0xffff; t.hold_zero = false; }
            4 => {
                // writing the mode restarts the timer from 0 (the "reached" flags stay)
                t.mode = (v & 0x3ff) | (1 << 10) | (t.mode & (3 << 11)); // bit 10 = "no IRQ" (active low)
                t.counter = 0;
                t.irq_done = false;
                t.hold_zero = false;
                t.blank_seen = false;
            }
            _ => t.target = v & 0xffff,
        }
    }

    /// Run for `cycles` CPU cycles, during which the GPU made `dots` dot-clock ticks and the
    /// blanks didn't change (in_hblank / in_vblank say whether we're inside one).
    /// Returns a bitmask of timers that want an interrupt.
    pub fn tick(&mut self, cycles: u32, dots: u32, in_hblank: bool, in_vblank: bool) -> u32 {
        let mut irqs = 0;
        for n in 0..3 {
            let t = &mut self.t[n];
            let src = (t.mode >> 8) & 3;
            let ticks = match (n, src) {
                (0, 1) | (0, 3) => dots,
                (1, 1) | (1, 3) => 0, // counts Hblanks: see `hblank`
                (2, 2) | (2, 3) => { t.frac += cycles; let k = t.frac / 8; t.frac %= 8; k }
                _ => cycles,
            };
            if ticks == 0 || !t.running(n, in_hblank, in_vblank) { continue; }
            if t.count(ticks) { irqs |= 1 << n; }
        }
        irqs
    }

    /// A blank started (or ended). Timer 0 syncs to Hblanks, timer 1 to Vblanks, and timer 1
    /// can also count Hblanks. Returns timers that want an interrupt.
    pub fn hblank(&mut self, start: bool, in_vblank: bool) -> u32 {
        let mut irqs = 0;
        if start {
            self.t[0].blank_started(0);
            let t1 = &mut self.t[1];
            if (t1.mode >> 8) & 1 == 1 && t1.running(1, true, in_vblank) && t1.count(1) { irqs |= 2; }
        } else {
            self.t[0].blank_ended();
        }
        irqs
    }
    pub fn vblank(&mut self, start: bool) {
        if start { self.t[1].blank_started(1); } else { self.t[1].blank_ended(); }
    }
}

impl Timer {
    /// Is this timer counting right now? (`n` = which timer, for what its sync means)
    fn running(&self, n: usize, in_hblank: bool, in_vblank: bool) -> bool {
        if self.mode & 1 == 0 { return true; } // sync off: free running
        let sync = (self.mode >> 1) & 3;
        if n == 2 {
            // timer 2 has no blank to sync to: modes 0 and 3 stop it, 1 and 2 let it run
            return sync == 1 || sync == 2;
        }
        let blank = if n == 0 { in_hblank } else { in_vblank };
        match sync {
            0 => !blank,           // 0: pause during the blank
            1 => true,             // 1: reset to 0 when the blank starts (see blank_started)
            2 => blank,            // 2: only count inside the blank (0 outside it, see blank_ended)
            _ => self.blank_seen,  // 3: wait for the first blank, then run freely
        }
    }

    fn blank_started(&mut self, _n: usize) {
        if self.mode & 1 == 0 { return; }
        match (self.mode >> 1) & 3 {
            1 | 2 => { self.counter = 0; self.hold_zero = false; }
            3 => self.blank_seen = true,
            _ => {}
        }
    }

    /// Sync mode 2 goes back to 0 when the blank ends, so outside the blank it reads 0.
    /// (The real console's timers log: in mode 2 the counter climbs 79, 202, 325, 448 during
    /// the Hblank and then reads 0, 0 right after it, not 448.)
    fn blank_ended(&mut self) {
        if self.mode & 1 != 0 && (self.mode >> 1) & 3 == 2 { self.counter = 0; self.hold_zero = false; }
    }

    /// Count `ticks` ticks of this timer's clock. Returns true if it wants an interrupt.
    fn count(&mut self, mut ticks: u32) -> bool {
        let reset_at_target = self.mode & (1 << 3) != 0 && self.target != 0;
        let mut fire = false;
        while ticks > 0 {
            if self.hold_zero {
                // after going back to 0 at the target the counter shows 0 for 2 ticks
                // (measured: with target 10 it counts 0,0,1,2..10, 0,0,1.. on a real PS1)
                self.hold_zero = false;
                ticks -= 1;
                continue;
            }
            if reset_at_target && self.counter == self.target {
                self.counter = 0;
                self.hold_zero = true;
                ticks -= 1;
                continue;
            }
            if self.counter >= 0xffff {
                self.counter = 0; // past 0xFFFF it wraps around to 0
                ticks -= 1;
                continue;
            }
            // jump straight to the next interesting value: the target, 0xFFFF, or the end
            let to_target = if self.counter < self.target { self.target - self.counter } else { u32::MAX };
            let step = ticks.min(to_target).min(0xffff - self.counter);
            self.counter += step;
            ticks -= step;
            if self.counter == self.target && step == to_target {
                self.mode |= 1 << 11;
                if self.mode & (1 << 4) != 0 { fire |= self.irq(); }
            }
            if self.counter == 0xffff {
                self.mode |= 1 << 12;
                if self.mode & (1 << 5) != 0 { fire |= self.irq(); }
            }
        }
        fire
    }

    /// The timer's interrupt condition happened: does the CPU get an interrupt?
    fn irq(&mut self) -> bool {
        let repeat = self.mode & (1 << 6) != 0;
        if !repeat && self.irq_done { return false; }
        self.irq_done = true;
        if self.mode & (1 << 7) != 0 {
            self.mode ^= 1 << 10; // toggle mode: the line flips each time...
            self.mode & (1 << 10) == 0 // ...and only going low is an interrupt
        } else {
            true // pulse mode: the line goes low for a moment (bit 10 reads back as 1)
        }
    }
}


// ---------------- save states (see state.rs: every field is listed, saved or skipped) ----------------
crate::snap!(Timer { counter, mode, target, frac, irq_done, hold_zero, blank_seen });
crate::snap_list!(Timer; [Timer; 3]);
crate::snap!(Timers { t });

#[cfg(test)]
mod tests {
    use super::*;

    /// Real console: with target 10 and "reset at target", each value 1..10 shows up for one
    /// tick and 0 for two (the counter period is 12 ticks).
    #[test]
    fn reset_at_target_holds_zero_for_two_ticks() {
        let mut ts = Timers::default();
        ts.write(2, 8, 10);
        ts.write(2, 4, 1 << 3);
        let mut seen = vec![];
        for _ in 0..24 { seen.push(ts.read(2, 0)); ts.tick(1, 0, false, false); }
        assert_eq!(&seen[..13], &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0, 0]);
        assert_eq!(seen[13], 1);
    }

    /// Sync mode 2 only counts inside the blank, starting from 0, and reads 0 outside it.
    #[test]
    fn sync_mode_2_counts_only_inside_hblank() {
        let mut ts = Timers::default();
        ts.write(0, 4, 1 | (2 << 1));
        ts.tick(100, 0, false, false);
        assert_eq!(ts.read(0, 0), 0);
        ts.hblank(true, false);
        ts.tick(50, 0, true, false);
        assert_eq!(ts.read(0, 0), 50);
        ts.hblank(false, false); // the blank ends: back to 0, and it stays there
        ts.tick(50, 0, false, false);
        assert_eq!(ts.read(0, 0), 0);
        ts.hblank(true, false);
        assert_eq!(ts.read(0, 0), 0);
    }
}
