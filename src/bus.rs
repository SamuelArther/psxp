//! The memory map: where the CPU's addresses actually lead.
//!
//! The PS1 has 2MB of main RAM, a 1KB "scratchpad" of fast RAM, the 512KB BIOS ROM,
//! and a block of I/O registers for every other chip (GPU, sound, CD drive...).
//! The same memory shows up at three addresses (KUSEG, KSEG0, KSEG1): the top bits
//! only change caching, so we strip them off first.

pub const RAM_SIZE: usize = 2 * 1024 * 1024;
pub const BIOS_SIZE: usize = 512 * 1024;

/// Turns any CPU address into a physical one (KSEG0/KSEG1 are mirrors of KUSEG).
#[inline(always)]
pub fn physical(addr: u32) -> u32 {
    const MASKS: [u32; 8] = [
        0xffff_ffff, 0xffff_ffff, 0xffff_ffff, 0xffff_ffff, // KUSEG 0x00000000-0x7fffffff
        0x7fff_ffff, // KSEG0 0x80000000-0x9fffffff
        0x1fff_ffff, // KSEG1 0xa0000000-0xbfffffff
        0xffff_ffff, 0xffff_ffff, // KSEG2 0xc0000000-0xffffffff (cache control etc)
    ];
    addr & MASKS[(addr >> 29) as usize]
}

pub struct Bus {
    pub ram: Vec<u8>,
    pub scratch: [u8; 1024],
    pub bios: Vec<u8>,
    pub irq_stat: u32,
    pub irq_mask: u32,
    pub cache_control: u32,
    /// Writes we don't handle yet, so we can see what the BIOS pokes at.
    pub log_unknown: bool,
    /// Characters the BIOS/game printed to its debug output (TTY).
    pub tty: String,
    io: Vec<u8>, // plain storage for I/O registers we only need to remember for now
}

impl Bus {
    pub fn new(bios: Vec<u8>) -> Self {
        assert_eq!(bios.len(), BIOS_SIZE, "a PS1 BIOS is exactly 512KB");
        Bus {
            ram: vec![0; RAM_SIZE],
            scratch: [0; 1024],
            bios,
            irq_stat: 0,
            irq_mask: 0,
            cache_control: 0,
            log_unknown: false,
            tty: String::new(),
            io: vec![0; 0x2000],
        }
    }

    // ---------- reads ----------
    pub fn read32(&mut self, addr: u32) -> u32 {
        let p = physical(addr);
        match p {
            0x0000_0000..=0x007f_ffff => le32(&self.ram, (p as usize) & (RAM_SIZE - 1)),
            0x1f80_0000..=0x1f80_03ff => le32(&self.scratch, (p & 0x3ff) as usize),
            0x1fc0_0000..=0x1fc7_ffff => le32(&self.bios, (p & 0x7_ffff) as usize),
            0x1f80_1000..=0x1f80_2fff => self.io_read(p, 4),
            0x1f00_0000..=0x1f7f_ffff => 0xffff_ffff, // expansion 1: nothing plugged in
            0xfffe_0130 => self.cache_control,
            _ => { self.unknown("read32", p, 0); 0 }
        }
    }
    pub fn read16(&mut self, addr: u32) -> u16 {
        let p = physical(addr);
        match p {
            0x0000_0000..=0x007f_ffff => le16(&self.ram, (p as usize) & (RAM_SIZE - 1)),
            0x1f80_0000..=0x1f80_03ff => le16(&self.scratch, (p & 0x3ff) as usize),
            0x1fc0_0000..=0x1fc7_ffff => le16(&self.bios, (p & 0x7_ffff) as usize),
            0x1f80_1000..=0x1f80_2fff => self.io_read(p, 2) as u16,
            0x1f00_0000..=0x1f7f_ffff => 0xffff,
            _ => { self.unknown("read16", p, 0); 0 }
        }
    }
    pub fn read8(&mut self, addr: u32) -> u8 {
        let p = physical(addr);
        match p {
            0x0000_0000..=0x007f_ffff => self.ram[(p as usize) & (RAM_SIZE - 1)],
            0x1f80_0000..=0x1f80_03ff => self.scratch[(p & 0x3ff) as usize],
            0x1fc0_0000..=0x1fc7_ffff => self.bios[(p & 0x7_ffff) as usize],
            0x1f80_1000..=0x1f80_2fff => self.io_read(p, 1) as u8,
            0x1f00_0000..=0x1f7f_ffff => 0xff,
            _ => { self.unknown("read8", p, 0); 0 }
        }
    }

    // ---------- writes ----------
    pub fn write32(&mut self, addr: u32, v: u32) {
        let p = physical(addr);
        match p {
            0x0000_0000..=0x007f_ffff => set32(&mut self.ram, (p as usize) & (RAM_SIZE - 1), v),
            0x1f80_0000..=0x1f80_03ff => set32(&mut self.scratch, (p & 0x3ff) as usize, v),
            0x1f80_1000..=0x1f80_2fff => self.io_write(p, v, 4),
            0xfffe_0130 => self.cache_control = v,
            0x1fc0_0000..=0x1fc7_ffff => {} // ROM
            _ => self.unknown("write32", p, v),
        }
    }
    pub fn write16(&mut self, addr: u32, v: u16) {
        let p = physical(addr);
        match p {
            0x0000_0000..=0x007f_ffff => set16(&mut self.ram, (p as usize) & (RAM_SIZE - 1), v),
            0x1f80_0000..=0x1f80_03ff => set16(&mut self.scratch, (p & 0x3ff) as usize, v),
            0x1f80_1000..=0x1f80_2fff => self.io_write(p, v as u32, 2),
            0x1fc0_0000..=0x1fc7_ffff => {}
            _ => self.unknown("write16", p, v as u32),
        }
    }
    pub fn write8(&mut self, addr: u32, v: u8) {
        let p = physical(addr);
        match p {
            0x0000_0000..=0x007f_ffff => self.ram[(p as usize) & (RAM_SIZE - 1)] = v,
            0x1f80_0000..=0x1f80_03ff => self.scratch[(p & 0x3ff) as usize] = v,
            0x1f80_1000..=0x1f80_2fff => self.io_write(p, v as u32, 1),
            0x1fc0_0000..=0x1fc7_ffff => {}
            _ => self.unknown("write8", p, v as u32),
        }
    }

    // ---------- I/O registers (each chip gets its own module as it's built) ----------
    fn io_read(&mut self, p: u32, size: u32) -> u32 {
        match p {
            0x1f80_1070 => self.irq_stat,
            0x1f80_1074 => self.irq_mask,
            // GPUSTAT: until the GPU exists, say "ready for everything" so the BIOS keeps going
            0x1f80_1814 => 0x1c00_0000,
            _ => {
                let o = (p - 0x1f80_1000) as usize;
                let mut v = 0;
                for i in 0..size as usize { v |= (self.io[o + i] as u32) << (8 * i); }
                v
            }
        }
    }
    fn io_write(&mut self, p: u32, v: u32, size: u32) {
        match p {
            0x1f80_1070 => self.irq_stat &= v, // writing 0 bits acknowledges those interrupts
            0x1f80_1074 => self.irq_mask = v & 0x7ff,
            // expansion region 2: the BIOS writes boot progress codes ("POST") here
            0x1f80_2041 => {}
            _ => {
                let o = (p - 0x1f80_1000) as usize;
                for i in 0..size as usize { self.io[o + i] = (v >> (8 * i)) as u8; }
            }
        }
    }

    fn unknown(&mut self, what: &str, p: u32, v: u32) {
        if self.log_unknown { eprintln!("unhandled {what} {p:08x} = {v:08x}"); }
    }
}

#[inline(always)]
fn le32(m: &[u8], o: usize) -> u32 { u32::from_le_bytes([m[o], m[o + 1], m[o + 2], m[o + 3]]) }
#[inline(always)]
fn le16(m: &[u8], o: usize) -> u16 { u16::from_le_bytes([m[o], m[o + 1]]) }
#[inline(always)]
fn set32(m: &mut [u8], o: usize, v: u32) { m[o..o + 4].copy_from_slice(&v.to_le_bytes()); }
#[inline(always)]
fn set16(m: &mut [u8], o: usize, v: u16) { m[o..o + 2].copy_from_slice(&v.to_le_bytes()); }
