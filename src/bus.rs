//! The memory map: where the CPU's addresses actually lead.
//!
//! The PS1 has 2MB of main RAM, a 1KB "scratchpad" of fast RAM, the 512KB BIOS ROM,
//! and a block of I/O registers for every other chip (GPU, sound, CD drive...).
//! The same memory shows up at three addresses (KUSEG, KSEG0, KSEG1): the top bits
//! only change caching, so we strip them off first.

use crate::cdrom::CdRom;
use crate::gpu::Gpu;
use crate::timers::Timers;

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
    pub gpu: Gpu,
    pub timers: Timers,
    pub cdrom: CdRom,
    /// Controller + memory card ports (SIO0). Frontend: bus.pad.set_buttons(...) etc.
    pub pad: crate::pad::Sio0,
    /// The sound chip. Frontend: bus.spu.take_samples() for 44.1kHz stereo audio.
    pub spu: crate::spu::Spu,
    /// The video decoder (FMVs). Fed by DMA0, emptied by DMA1.
    pub mdec: crate::mdec::Mdec,
    // ---- DMA: moves blocks of memory between RAM and the other chips without the CPU ----
    pub dma_madr: [u32; 7],
    pub dma_bcr: [u32; 7],
    pub dma_chcr: [u32; 7],
    pub dpcr: u32,
    pub dicr: u32,
    /// CPU cycles that happened but haven't been given to the other chips yet.
    /// Chips get updated in batches (much faster), and always right before the CPU talks to them.
    pending: u32,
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
            gpu: Gpu::new(),
            timers: Timers::default(),
            cdrom: CdRom::new(),
            pad: crate::pad::Sio0::new(),
            spu: crate::spu::Spu::new(),
            mdec: crate::mdec::Mdec::new(),
            dma_madr: [0; 7],
            dma_bcr: [0; 7],
            dma_chcr: [0; 7],
            dpcr: 0x0765_4321,
            dicr: 0,
            pending: 0,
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

    /// A CPU store of 1 or 2 bytes, given the WHOLE 32-bit register. Memory only keeps the
    /// bytes being stored, but I/O chips see the whole data bus (see io_write).
    pub fn store(&mut self, addr: u32, v: u32, size: u32) {
        let p = physical(addr);
        if (0x1f80_1000..=0x1f80_2fff).contains(&p) { return self.io_write(p, v, size); }
        if size == 1 { self.write8(addr, v as u8) } else { self.write16(addr, v as u16) }
    }

    // ---------- time ----------
    #[inline(always)]
    pub fn add_cycles(&mut self, n: u32) {
        self.pending += n;
        if self.pending >= 64 { self.catch_up(); }
    }
    pub fn catch_up(&mut self) {
        if self.pending > 0 { let n = self.pending; self.pending = 0; self.tick(n); }
    }

    /// Advance every chip by some CPU cycles and collect their interrupts.
    pub fn tick(&mut self, cycles: u32) {
        let lines_before = self.gpu.hblanks;
        self.gpu.tick(cycles);
        if self.gpu.vblank_irq { self.gpu.vblank_irq = false; self.irq(0); }
        let hblanks = self.gpu.hblanks - lines_before;
        // dot clock: GPU clock / divider that depends on the horizontal resolution
        let div = match (self.gpu.display_mode >> 6 & 1, self.gpu.display_mode & 3) { (1, _) => 7, (_, 0) => 10, (_, 1) => 8, (_, 2) => 5, _ => 4 };
        let dots = cycles * 11 / 7 / div;
        let t = self.timers.tick(cycles, dots, hblanks);
        for n in 0..3 { if t & (1 << n) != 0 { self.irq(4 + n); } }
        if self.cdrom.tick(cycles) { self.irq(2); }
        if self.pad.tick(cycles) { self.irq(7); }
        // CD audio goes from the CD-ROM chip into the SPU's mixer (which applies the CD enable bit)
        while let Some((l, r)) = self.cdrom.audio.pop_front() { self.spu.push_cd_audio(l, r); }
        if self.spu.tick(cycles) { self.irq(9); }
    }

    pub fn irq(&mut self, n: u32) { self.irq_stat |= 1 << n; }

    // ---------- I/O registers ----------
    fn io_read(&mut self, p: u32, size: u32) -> u32 {
        self.catch_up();
        let all = if size == 4 { 0xffff_ffff } else { (1u32 << (8 * size)) - 1 };
        match p {
            // The CD-ROM chip only has 8 data wires. A 16- or 32-bit read reads the SAME
            // register 2 or 4 times, so the byte shows up in every lane (real-console test:
            // cpu/io-access-bitwidth reads 0x18181818 from CDROM_STAT).
            0x1f80_1800..=0x1f80_1803 => {
                let mut v = 0;
                for i in 0..size { v |= (self.cdrom.read(p & 3) as u32) << (8 * i); }
                return v;
            }
            // JOY_MODE/JOY_CTRL and the serial port's MODE/CTRL/BAUD are 16-bit registers:
            // a 32-bit read only gets the 16 bits of the one it points at
            0x1f80_1048..=0x1f80_104f | 0x1f80_1058..=0x1f80_105f if size == 4 => {
                return self.pad.read(p - 0x1f80_1040, 2);
            }
            // expansion region 2: nothing answers, so the data wires float high
            0x1f80_2000..=0x1f80_2fff => return all,
            _ => {}
        }
        match p {
            0x1f80_1070 => self.irq_stat,
            0x1f80_1074 => self.irq_mask,
            0x1f80_1080..=0x1f80_10ef => {
                let ch = ((p >> 4) & 7) as usize;
                match p & 0xf { 0 => self.dma_madr[ch], 4 => self.dma_bcr[ch], 8 => self.dma_chcr[ch], _ => 0 }
            }
            0x1f80_10f0 => self.dpcr,
            0x1f80_10f4 => self.dicr,
            0x1f80_1100..=0x1f80_112f => self.timers.read(((p >> 4) & 3) as usize, p & 0xc),
            0x1f80_1040..=0x1f80_105f => self.pad.read(p - 0x1f80_1040, size),
            0x1f80_1c00..=0x1f80_1fff => self.spu.read(p, size),
            0x1f80_1820..=0x1f80_1827 => { let v = self.mdec.read(p & 4); self.mdec_dma(); v >> (8 * (p & 3)) }
            0x1f80_1810 => self.gpu.read(),
            0x1f80_1814 => self.gpu.status(),
            _ => {
                let o = (p - 0x1f80_1000) as usize;
                let mut v = 0;
                for i in 0..size as usize { v |= (self.io[o + i] as u32) << (8 * i); }
                v
            }
        }
    }
    fn io_write(&mut self, p: u32, v: u32, size: u32) {
        self.catch_up();
        // How wide is the chip being written to? The CPU always drives all 32 data wires
        // (an 8- or 16-bit store just copies the register onto them), and each chip takes
        // as many wires as it has. All of this is measured on a real console by the
        // ps1-tests program cpu/io-access-bitwidth.
        let (v, size) = match p {
            // 8-bit chip (CD-ROM): a wider store becomes several byte writes, all to the SAME
            // register (so a 16-bit store of 0x5678 writes 0x78, then 0x56)
            0x1f80_1800..=0x1f80_1803 => {
                for i in 0..size { self.cdrom.write(p & 3, (v >> (8 * i)) as u8); }
                return;
            }
            // 16-bit registers of the pad and serial ports: a byte store still writes 16 bits,
            // a 32-bit store only reaches the register it points at
            0x1f80_1048..=0x1f80_104f | 0x1f80_1058..=0x1f80_105f if p & 1 == 0 => (v & 0xffff, 2),
            // the sound chip has 16 data wires: a byte store writes the whole 16 bits
            0x1f80_1c00..=0x1f80_1fff if size == 1 && p & 1 == 0 => (v & 0xffff, 2),
            // 32-bit chips (memory control, DMA, interrupts, timers, GPU, MDEC): a byte or
            // halfword store to the start of a register writes all 32 bits
            0x1f80_1000..=0x1f80_103f | 0x1f80_1060..=0x1f80_112f | 0x1f80_1810..=0x1f80_1827 if p & 3 == 0 => (v, 4),
            // anywhere else only the bytes being stored count
            _ => (if size == 4 { v } else { v & ((1 << (8 * size)) - 1) }, size),
        };
        match p {
            0x1f80_1070 => self.irq_stat &= v, // writing 0 bits acknowledges those interrupts
            0x1f80_1074 => self.irq_mask = v & 0x7ff,
            0x1f80_1080..=0x1f80_10ef => {
                let ch = ((p >> 4) & 7) as usize;
                match p & 0xf {
                    0 => self.dma_madr[ch] = v & 0xff_ffff,
                    4 => self.dma_bcr[ch] = v,
                    8 => {
                        // unused bits always read 0. The ordering-table clearer (channel 6) is
                        // wired even tighter: it only ever goes backwards into RAM, so only
                        // its start/trigger bits (24, 28, 30) can be changed
                        self.dma_chcr[ch] = if ch == 6 { (v & 0x5100_0000) | 2 } else { v & 0x7177_0703 };
                        if ch < 2 { self.mdec_dma(); } else { self.dma_maybe_run(ch); }
                    }
                    _ => {}
                }
            }
            0x1f80_10f0 => self.dpcr = v,
            0x1f80_10f4 => {
                // bits 24-30 are "done" flags: writing 1 clears them
                let flags = (self.dicr & !(v & 0x7f00_0000)) & 0x7f00_0000;
                // keep the master flag (bit 31) as it was so update_dicr_master only fires the
                // interrupt when it really goes from off to on (the IRQ is edge-triggered)
                self.dicr = (v & 0x00ff_803f) | flags | (self.dicr & 0x8000_0000);
                self.update_dicr_master();
            }
            0x1f80_1100..=0x1f80_112f => self.timers.write(((p >> 4) & 3) as usize, p & 0xc, v),
            0x1f80_1040..=0x1f80_105f => self.pad.write(p - 0x1f80_1040, v, size),
            0x1f80_1c00..=0x1f80_1fff => self.spu.write(p, v, size),
            0x1f80_1820..=0x1f80_1827 => { self.mdec.write(p & 4, v); self.mdec_dma(); }
            0x1f80_1810 => self.gpu.gp0(v),
            0x1f80_1814 => self.gpu.gp1(v),
            // expansion region 2: nothing there to keep what's written (the BIOS writes
            // boot progress codes, "POST", to 1F802041)
            0x1f80_2000..=0x1f80_2fff => {}
            _ => {
                let o = (p - 0x1f80_1000) as usize;
                for i in 0..size as usize { self.io[o + i] = (v >> (8 * i)) as u8; }
            }
        }
    }

    // ---------- DMA ----------
    fn dma_maybe_run(&mut self, ch: usize) {
        let c = self.dma_chcr[ch];
        let sync = (c >> 9) & 3;
        let enabled = self.dpcr & (1 << (ch * 4 + 3)) != 0;
        let started = c & (1 << 24) != 0 && (sync != 0 || c & (1 << 28) != 0);
        if !enabled || !started { return; }
        // transfers happen instantly (faster than the real console, which games don't mind)
        match sync {
            // MDEC DMAs wait on the MDEC, so they may stay running (see mdec_dma)
            _ if ch < 2 => if !self.mdec_dma_step(ch) { return; },
            2 => self.dma_linked_list(ch),
            _ => self.dma_block(ch),
        }
        self.dma_chcr[ch] &= !((1 << 24) | (1 << 28));
        // "transfer done" interrupt
        if self.dicr & (1 << (16 + ch)) != 0 {
            self.dicr |= 1 << (24 + ch);
            self.update_dicr_master();
        }
    }

    /// The MDEC's two DMAs wait on each other (squashed data in, pixels out): keep both
    /// going until neither can move another word.
    fn mdec_dma(&mut self) {
        loop {
            let before = self.mdec.moved;
            self.dma_maybe_run(0);
            self.dma_maybe_run(1);
            if self.mdec.moved == before { break; }
        }
    }

    fn update_dicr_master(&mut self) {
        let was = self.dicr & (1 << 31) != 0;
        let en = (self.dicr >> 16) & 0x7f;
        let fl = (self.dicr >> 24) & 0x7f;
        let on = self.dicr & (1 << 15) != 0 || (self.dicr & (1 << 23) != 0 && en & fl != 0);
        if on { self.dicr |= 1 << 31; } else { self.dicr &= !(1 << 31); }
        if on && !was { self.irq(3); }
    }

    fn dma_block(&mut self, ch: usize) {
        let c = self.dma_chcr[ch];
        let to_ram = c & 1 == 0;
        let step: u32 = if c & 2 != 0 { 4u32.wrapping_neg() } else { 4 };
        let bcr = self.dma_bcr[ch];
        let words = if (c >> 9) & 3 == 0 {
            if bcr & 0xffff == 0 { 0x10000 } else { bcr & 0xffff }
        } else {
            (bcr & 0xffff) * (bcr >> 16)
        };
        let mut addr = self.dma_madr[ch] & 0x1f_fffc;
        for i in 0..words {
            let a = addr & 0x1f_fffc;
            if to_ram {
                let v = match ch {
                    6 => if i == words - 1 { 0xff_ffff } else { addr.wrapping_sub(4) & 0x1f_ffff }, // clear the ordering table
                    2 => self.gpu.read(),
                    3 => self.cdrom.dma_word(),
                    4 => self.spu.dma_read(),
                    _ => 0,
                };
                set32(&mut self.ram, a as usize, v);
            } else {
                let v = le32(&self.ram, a as usize);
                if ch == 2 { self.gpu.gp0(v); }
                if ch == 4 { self.spu.dma_write(v); }
            }
            addr = addr.wrapping_add(step);
        }
        if (c >> 9) & 3 == 1 { self.dma_madr[ch] = addr & 0xff_ffff; self.dma_bcr[ch] &= 0xffff; }
    }

    /// GPU command lists: each packet says how many words follow and where the next packet is.
    fn dma_linked_list(&mut self, ch: usize) {
        let mut addr = self.dma_madr[ch] & 0x1f_fffc;
        for _ in 0..0x10_0000 { // safety net against a list that loops forever
            let header = le32(&self.ram, addr as usize);
            for i in 1..=(header >> 24) {
                let v = le32(&self.ram, ((addr + i * 4) & 0x1f_fffc) as usize);
                if ch == 2 { self.gpu.gp0(v); }
            }
            if header & 0x80_0000 != 0 { break; }
            addr = header & 0x1f_fffc;
        }
        self.dma_madr[ch] = 0xff_ffff;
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
