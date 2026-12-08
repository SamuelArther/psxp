//! The CD-ROM controller: the chip the CPU talks to for the disc drive.
//! The CPU sends commands (like "read from here" or "what disc is this?"), and the
//! drive answers later with an interrupt plus a few response bytes.
//!
//! Right now there's no disc support yet: it acts like a drive with no disc inside,
//! which is enough for the BIOS to boot to its menu. Discs (images AND real drives) come next.

use std::collections::VecDeque;

#[derive(Clone)]
pub struct CdRom {
    index: u8,
    params: VecDeque<u8>,
    response: VecDeque<u8>,
    irq_enable: u8,
    irq_flags: u8,
    /// Answers waiting to be delivered: (cycles to wait, interrupt type, response bytes).
    queue: VecDeque<(i32, u8, Vec<u8>)>,
    stat: u8,
}

impl CdRom {
    pub fn new() -> Self {
        CdRom {
            index: 0,
            params: VecDeque::new(),
            response: VecDeque::new(),
            irq_enable: 0,
            irq_flags: 0,
            queue: VecDeque::new(),
            stat: 0x10, // "shell open": no disc
        }
    }

    pub fn read(&mut self, reg: u32) -> u8 {
        match reg {
            0 => {
                let mut s = self.index;
                s |= (self.params.is_empty() as u8) << 3;
                s |= ((self.params.len() < 16) as u8) << 4;
                s |= (!self.response.is_empty() as u8) << 5;
                s
            }
            1 => self.response.pop_front().unwrap_or(0),
            2 => 0, // data FIFO (no disc data yet)
            _ => match self.index & 1 {
                0 => self.irq_enable | 0xe0,
                _ => self.irq_flags | 0xe0,
            },
        }
    }

    pub fn write(&mut self, reg: u32, v: u8) {
        match (reg, self.index) {
            (0, _) => self.index = v & 3,
            (1, 0) => self.command(v),
            (2, 0) => { if self.params.len() < 16 { self.params.push_back(v); } }
            (2, 1) => self.irq_enable = v & 0x1f,
            (3, 1) => {
                self.irq_flags &= !(v & 0x1f); // acknowledge
                if v & 0x40 != 0 { self.params.clear(); }
            }
            _ => {}
        }
    }

    fn command(&mut self, cmd: u8) {
        let s = self.stat;
        // the first answer comes ~50,000 CPU cycles later, a second one (if any) later still
        const ACK: i32 = 50_000;
        match cmd {
            0x01 => self.answer(ACK, 3, vec![s]),                     // Getstat
            0x19 => {                                                 // Test
                let sub = self.params.front().copied().unwrap_or(0);
                if sub == 0x20 { self.answer(ACK, 3, vec![0x94, 0x09, 0x19, 0xc0]); } // drive firmware date
                else { self.answer(ACK, 3, vec![s]); }
            }
            0x1a => {                                                 // GetID
                self.answer(ACK, 3, vec![s]);
                self.answer(ACK * 2, 5, vec![0x08, 0x40, 0, 0, 0, 0, 0, 0]); // "no disc"
            }
            0x0a | 0x08 | 0x09 => {                                   // Init, Stop, Pause
                self.answer(ACK, 3, vec![s]);
                self.answer(ACK * 4, 2, vec![s]);
            }
            _ => self.answer(ACK, 3, vec![s]),
        }
        self.params.clear();
    }

    fn answer(&mut self, delay: i32, int: u8, bytes: Vec<u8>) {
        self.queue.push_back((delay, int, bytes));
    }

    /// Advance time. Returns true when the drive raises its interrupt.
    pub fn tick(&mut self, cycles: u32) -> bool {
        let Some(front) = self.queue.front_mut() else { return false };
        front.0 -= cycles as i32;
        // the next answer only arrives once the CPU has acknowledged the previous one
        if front.0 > 0 || self.irq_flags & 7 != 0 { return false; }
        let (_, int, bytes) = self.queue.pop_front().unwrap();
        self.response = bytes.into();
        self.irq_flags = (self.irq_flags & !7) | int;
        self.irq_flags & self.irq_enable & 7 != 0
    }
}
