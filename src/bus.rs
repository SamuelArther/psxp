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
    /// The clock: CPU cycles since power-on (33.8688 million a second).
    pub now: u64,
    /// When the CPU's write queue will have finished sending its stores to memory.
    pub write_queue_free: u64,
    /// After a write, main RAM needs a moment before it can be read again (see queue_write).
    pub ram_read_ready: u64,
    /// DMA channels that are part-way through a transfer: when each one moves its next
    /// piece (u64::MAX = not running), and the soonest of those.
    dma_due: [u64; 7],
    dma_next: u64,
    /// Where a running DMA is up to in RAM, and how many words it still has to move.
    dma_pos: [(u32, u32); 7],
    /// Leftover 1/16ths of a cycle from DMA timing, and "a DMA piece is running right now".
    dma_frac: u32,
    in_dma: bool,
}

impl Bus {
    pub fn new(bios: Vec<u8>) -> Self {
        assert_eq!(bios.len(), BIOS_SIZE, "a PS1 BIOS is exactly 512KB");
        let mut b = Bus {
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
            now: 0,
            write_queue_free: 0,
            ram_read_ready: 0,
            dma_due: [u64::MAX; 7],
            dma_next: u64::MAX,
            dma_pos: [(0, 0); 7],
            dma_frac: 0,
            in_dma: false,
        };
        // the BIOS ROM's timing register starts out like this (and the BIOS writes the same)
        b.io[0x10..0x14].copy_from_slice(&0x0013_243fu32.to_le_bytes());
        b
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

    // ---------- how long the CPU waits for memory ----------
    /// Extra cycles the CPU waits when it reads `size` bytes at physical address `p`
    /// (on top of the 1 cycle every instruction takes). These are the real console's numbers,
    /// measured by the ps1-tests program cpu/access-time.
    pub fn read_cost(&self, p: u32, size: u32) -> u32 {
        match p {
            0x0000_0000..=0x007f_ffff => 4,                      // main RAM
            0x1f80_0000..=0x1f80_03ff => 0,                      // scratchpad: inside the CPU
            0x1fc0_0000..=0x1fc7_ffff => self.slow_bus_cost(0x10, size), // BIOS ROM
            0x1f00_0000..=0x1f7f_ffff => self.slow_bus_cost(0x08, size), // expansion 1
            0x1f80_2000..=0x1f80_2fff => self.slow_bus_cost(0x1c, size), // expansion 2
            0x1fa0_0000..=0x1fbf_ffff => self.slow_bus_cost(0x0c, size), // expansion 3
            0x1f80_1800..=0x1f80_180f => self.slow_bus_cost(0x18, size), // CD-ROM chip
            0x1f80_1c00..=0x1f80_1fff => self.slow_bus_cost(0x14, size), // sound chip
            0x1f80_1000..=0x1f80_1bff => 2,                      // the CPU's own I/O (DMA, IRQ, timers, GPU, MDEC...)
            _ => 0,                                              // cache control
        }
    }

    /// A CPU store: it goes into the CPU's 4-entry write queue, so the CPU doesn't wait for
    /// it, but the queue keeps the bus busy while it writes (a following read has to wait,
    /// see Cpu::load_wait). If the queue is full the CPU waits for room.
    pub fn queue_write(&mut self, addr: u32, size: u32) {
        let p = physical(addr);
        let cost = match p {
            0x1f80_0000..=0x1f80_03ff => return, // scratchpad: inside the CPU, no queue
            0xfffe_0000..=0xffff_ffff => return, // cache control
            // A RAM write keeps the bus busy for 4 cycles, like a read, and RAM itself can't be
            // read again until 8 cycles after the write started. Both measured on the real
            // console: the timers test's sampling loop (store to RAM, then read a timer) must
            // take 19 cycles to see every counter value equally often like the real one does,
            // and dma/chain-looping's loop (store to RAM, read it right back) takes 16.
            0x0000_0000..=0x007f_ffff => {
                let start = self.write_queue_free.max(self.now);
                self.ram_read_ready = start + 8;
                4
            }
            0x1f80_1000..=0x1f80_17ff | 0x1f80_1810..=0x1f80_1bff => 2,
            _ => self.slow_bus_write_cost(p, size),
        };
        let start = self.write_queue_free.max(self.now);
        self.write_queue_free = start + cost;
        // 4 entries: if the queue holds more than that, wait until one is written
        let backlog = self.write_queue_free - self.now;
        if backlog > 4 * cost { self.add_cycles((backlog - 4 * cost) as u32); }
    }

    fn slow_bus_write_cost(&self, p: u32, size: u32) -> u64 {
        let reg = match p {
            0x1f00_0000..=0x1f7f_ffff => 0x08,
            0x1fa0_0000..=0x1fbf_ffff => 0x0c,
            0x1fc0_0000..=0x1fc7_ffff => 0x10,
            0x1f80_1c00..=0x1f80_1fff => 0x14,
            0x1f80_1800..=0x1f80_180f => 0x18,
            _ => 0x1c,
        };
        let d = le32(&self.io, reg);
        let com = le32(&self.io, 0x20);
        let write = d & 0xf;
        let width = if d & (1 << 12) != 0 { 2 } else { 1 };
        let pieces = (size + width - 1) / width;
        let mut more = write + 2;
        if d & (1 << 8) != 0 { more += com & 0xf; }
        if d & (1 << 10) != 0 { more += (com >> 8) & 0xf; }
        (write + 3 + (pieces - 1) * more) as u64
    }

    /// When a read from physical address `p` can start: after the write queue is empty, and
    /// for main RAM also after it has recovered from the last write.
    #[inline(always)]
    pub fn read_ready(&self, p: u32) -> u64 {
        if p < 0x0080_0000 { self.write_queue_free.max(self.ram_read_ready) } else { self.write_queue_free }
    }

    /// The chips on the slow external bus (BIOS ROM, CD-ROM, sound chip, expansion ports) are
    /// read through the "bus interface unit", which waits as long as the memory control
    /// registers 1F801008-1F801020 say. Each register has a read delay (bits 4-7), a bus
    /// width (bit 12: 8 or 16 bits) and switches to add the shared delays in 1F801020.
    /// A read wider than the bus is done in several pieces. Fitted to the real console:
    ///   first piece:  read delay + 3
    ///   each more:    read delay + 2, + COM0 if bit 8 ("recovery") + COM2 if bit 10 ("floating")
    /// e.g. a 32-bit read from the 8-bit BIOS ROM (delay 3, floating, COM2=1) = 6+6+6+6 = 24.
    fn slow_bus_cost(&self, reg: usize, size: u32) -> u32 {
        let d = le32(&self.io, reg);
        let com = le32(&self.io, 0x20);
        let read = (d >> 4) & 0xf;
        let width = if d & (1 << 12) != 0 { 2 } else { 1 };
        let pieces = (size + width - 1) / width;
        let mut more = read + 2;
        if d & (1 << 8) != 0 { more += com & 0xf; }
        if d & (1 << 10) != 0 { more += (com >> 8) & 0xf; }
        read + 3 + (pieces - 1) * more
    }

    // ---------- time ----------
    #[inline(always)]
    pub fn add_cycles(&mut self, n: u32) {
        self.now += n as u64;
        self.pending += n;
        if self.pending >= 64 { self.catch_up(); }
        if self.now >= self.dma_next && !self.in_dma { self.dma_continue(); }
    }
    pub fn catch_up(&mut self) {
        if self.pending > 0 { let n = self.pending; self.pending = 0; self.tick(n); }
    }

    /// Advance every chip by some CPU cycles and collect their interrupts.
    pub fn tick(&mut self, cycles: u32) {
        // The GPU's TV timing and the timers are stepped together, stopping exactly at each
        // blank, because timers can pause or restart at a blank.
        let mut left = cycles;
        while left > 0 {
            let n = left.min(self.gpu.cycles_to_edge());
            left -= n;
            let (hb, vb) = (self.gpu.in_hblank, self.gpu.in_vblank);
            let (dots, e) = self.gpu.advance(n);
            let mut t = self.timers.tick(n, dots, hb, vb);
            if e.hblank_start { t |= self.timers.hblank(true, self.gpu.in_vblank); }
            if e.hblank_end { self.timers.hblank(false, self.gpu.in_vblank); }
            if e.vblank_start { self.timers.vblank(true); }
            if e.vblank_end { self.timers.vblank(false); }
            for k in 0..3 { if t & (1 << k) != 0 { self.irq(4 + k); } }
        }
        if self.gpu.vblank_irq { self.gpu.vblank_irq = false; self.irq(0); }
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
            // a byte or halfword read from the middle of a DMA register gets those bytes of it
            // (GTA 1 reads DICR's enable bits with a byte load from 1F8010F6h)
            0x1f80_1080..=0x1f80_10ff if p & 3 != 0 => {
                return (self.io_read(p & !3, 4) >> (8 * (p & 3))) & all;
            }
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
            // the DMA registers take all 32 wires even from a byte or halfword store that
            // isn't at the start of a register: the CPU's register lands shifted to where
            // the address points (psx-spx, "Unpredictable Things": DPCR/DICR are "w32,
            // left-shifted if the address isn't word-aligned"). GTA 1's movie player turns
            // the CD-ROM's DMA interrupt on and off with a byte store to 1F8010F6h.
            0x1f80_1080..=0x1f80_10ff => {
                let shift = 8 * (p & 3);
                return self.io_write(p & !3, v << shift, 4);
            }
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
        // In sync mode 0 the "start" bit 28 is only needed by channels that have no device
        // asking for data (the ordering-table clearer). The GPU, CD-ROM and SPU ask by
        // themselves: the real console runs dma/chopping's mode-0 GPU transfer and
        // spu/memory-transfer's mode-0 SPU transfers with only bit 24 set.
        let started = c & (1 << 24) != 0 && (sync != 0 || c & (1 << 28) != 0 || matches!(ch, 2..=4));
        if !enabled || !started {
            self.dma_due[ch] = u64::MAX;
            self.update_dma_next();
            return;
        }
        if ch < 2 {
            // MDEC DMAs wait on the MDEC, so they may stay running (see mdec_dma)
            if self.mdec_dma_step(ch) { self.dma_done(ch); }
            return;
        }
        // the "start" bit 28 lets go as soon as the transfer begins
        self.dma_chcr[ch] &= !(1 << 28);
        let bcr = self.dma_bcr[ch];
        let words = match sync {
            0 => if bcr & 0xffff == 0 { 0x10000 } else { bcr & 0xffff },
            _ => 0,
        };
        self.dma_pos[ch] = (self.dma_madr[ch] & 0x1f_fffc, words);
        self.dma_due[ch] = self.now;
        if !self.in_dma { self.dma_continue(); } else { self.update_dma_next(); }
    }

    /// Is the GPU still drawing, or still being sent things to draw?
    pub fn gpu_working(&self) -> bool {
        self.gpu.busy > 0 || self.dma_due[2] != u64::MAX
    }

    fn update_dma_next(&mut self) {
        self.dma_next = *self.dma_due.iter().min().unwrap();
    }

    /// Run every DMA piece that's due. Each piece holds the bus, so the CPU waits for it.
    fn dma_continue(&mut self) {
        self.in_dma = true;
        loop {
            self.update_dma_next();
            if self.dma_next > self.now { break; }
            let ch = (0..7).find(|&c| self.dma_due[c] <= self.now).unwrap();
            self.dma_piece(ch);
        }
        self.in_dma = false;
    }

    /// How long one word takes, in 1/16ths of a cycle (psx-spx "DMA Channels": 110h cycles
    /// per 100h words for most, 420h for the SPU; the CD-ROM chip is as slow as reading its
    /// 8-bit bus 4 times). Reading pixels back from the GPU is slower: 25/16 (measured,
    /// vramToCpu in gpu/bandwidth).
    fn dma_word_cost(&self, ch: usize) -> u32 {
        match ch {
            2 if self.dma_chcr[2] & 1 == 0 => 25,
            3 => self.slow_bus_cost(0x18, 4) * 16,
            4 => 0x42,
            _ => 17,
        }
    }

    /// The CPU waits while the DMA has the bus.
    fn dma_stall(&mut self, sixteenths: u32) {
        let t = self.dma_frac + sixteenths;
        self.dma_frac = t & 15;
        self.add_cycles(t >> 4);
    }

    /// Move one piece of a DMA transfer. How big a piece is depends on the sync mode:
    ///  - mode 0 all at once, or with "chopping" on, a few words at a time with gaps in
    ///    between for the CPU (sizes in CHCR bits 16-18 and 20-22, as powers of 2)
    ///  - mode 1 one block (BCR's low half = words per block, high half = blocks)
    ///  - mode 2 one packet of a linked list
    /// The setup times are measured from the real console's dma/chopping log: about 10
    /// cycles per mode-1 block and 6 per chopped piece; and from dma/chain-looping: a list
    /// that never ends slows the CPU to 63% of its speed (10 cycles per packet, then 18 for
    /// the CPU).
    fn dma_piece(&mut self, ch: usize) {
        let c = self.dma_chcr[ch];
        let to_ram = c & 1 == 0;
        let w = self.dma_word_cost(ch);
        match (c >> 9) & 3 {
            0 => {
                let (addr, left) = self.dma_pos[ch];
                let chop = c & (1 << 8) != 0;
                let n = if chop { left.min(1 << ((c >> 16) & 7)) } else { left };
                let addr = self.dma_words(ch, addr, n, left, to_ram);
                self.dma_pos[ch] = (addr, left - n);
                self.dma_due[ch] = u64::MAX;
                self.dma_stall(n * w + if chop { 6 * 16 } else { 5 * 16 });
                if left == n { self.dma_done(ch); } else { self.dma_due[ch] = self.now + (1 << ((c >> 20) & 7)); }
            }
            1 => {
                let bcr = self.dma_bcr[ch];
                let size = if bcr & 0xffff == 0 { 0x10000 } else { bcr & 0xffff };
                let addr = self.dma_words(ch, self.dma_madr[ch] & 0x1f_fffc, size, u32::MAX, to_ram);
                self.dma_madr[ch] = addr & 0xff_ffff;
                let blocks = (bcr >> 16).wrapping_sub(1) & 0xffff;
                self.dma_bcr[ch] = (blocks << 16) | (bcr & 0xffff);
                self.dma_due[ch] = u64::MAX;
                // The SPU takes each word off the bus as fast as any chip, then has to store
                // the block in its own RAM, one halfword at a time in the gaps between reading
                // its 24 voices, before it asks for the next block. We count 16 cycles per
                // halfword. Meanwhile the CPU runs. (spu/memory-transfer checks both: the CPU
                // gets to run between blocks, and 1KB takes over 1638 cycles; it expects ~16
                // cycles per byte.)
                let (bus_w, spu_wait) = if ch == 4 { (17, size as u64 * 32) } else { (w, 0) };
                self.dma_stall(10 * 16 + size * bus_w);
                if blocks == 0 { self.dma_done(ch); } else { self.dma_due[ch] = self.now + spu_wait + self.device_wait(ch); }
            }
            2 => {
                let addr = self.dma_madr[ch] & 0x1f_fffc;
                let header = le32(&self.ram, addr as usize);
                let n = header >> 24;
                for i in 1..=n {
                    let v = le32(&self.ram, ((addr + i * 4) & 0x1f_fffc) as usize);
                    if ch == 2 { self.gpu.gp0(v); }
                }
                self.dma_due[ch] = u64::MAX;
                self.dma_stall(10 * 16 + (1 + n) * w);
                if header & 0x80_0000 != 0 {
                    self.dma_madr[ch] = 0xff_ffff;
                    self.dma_done(ch);
                } else {
                    self.dma_madr[ch] = header & 0xff_ffff;
                    self.dma_due[ch] = self.now + 18 + self.device_wait(ch);
                }
            }
            _ => { self.dma_due[ch] = u64::MAX; self.dma_done(ch); }
        }
    }

    /// How long until the device can take the next block: the GPU only asks for more
    /// while it isn't busy drawing.
    fn device_wait(&self, ch: usize) -> u64 {
        if ch == 2 && self.dma_chcr[2] & 1 != 0 { self.gpu.busy_cpu_cycles() } else { 0 }
    }

    /// The transfer is over: the busy bit lets go and the "done" interrupt can fire.
    fn dma_done(&mut self, ch: usize) {
        self.dma_due[ch] = u64::MAX;
        self.dma_chcr[ch] &= !((1 << 24) | (1 << 28));
        // the "done" flag is only set if both this channel's enable and the master enable are on
        if self.dicr & (1 << (16 + ch)) != 0 && self.dicr & (1 << 23) != 0 {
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

    /// Bit 31, the "some DMA is done" flag: on when bit 15 is set, or when the master enable
    /// (bit 23) is on and ANY channel's done flag is set. The per-channel enables don't count
    /// here, only when a flag gets set (psx-spx, DICR). That matters: GTA 1 turns the master
    /// enable off and on again with old "done" flags still set; the interrupt that comes then
    /// lets its DMA handler clear them before it starts its movie. (When we also asked for the
    /// channel's enable, the old CD flag hung around until the movie code switched the CD
    /// channel on, and then looked like the first movie frame had arrived: black screen.)
    fn update_dicr_master(&mut self) {
        let was = self.dicr & (1 << 31) != 0;
        let fl = (self.dicr >> 24) & 0x7f;
        let on = self.dicr & (1 << 15) != 0 || (self.dicr & (1 << 23) != 0 && fl != 0);
        if on { self.dicr |= 1 << 31; } else { self.dicr &= !(1 << 31); }
        if on && !was { self.irq(3); }
    }

    /// Move `n` words between RAM (from `addr`) and a channel's device. `left` is how many
    /// words the whole transfer still has (the ordering-table clearer ends with a marker).
    /// Returns the next RAM address.
    fn dma_words(&mut self, ch: usize, mut addr: u32, n: u32, left: u32, to_ram: bool) -> u32 {
        let step: u32 = if self.dma_chcr[ch] & 2 != 0 { 4u32.wrapping_neg() } else { 4 };
        for i in 0..n {
            let a = addr & 0x1f_fffc;
            if to_ram {
                let v = match ch {
                    6 => if left - i == 1 { 0xff_ffff } else { addr.wrapping_sub(4) & 0x1f_ffff }, // clear the ordering table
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
        addr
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

// ---------------- save states (see state.rs: every field is listed, saved or skipped) ----------------
crate::snap!(Bus { ram, scratch, irq_stat, irq_mask, cache_control, io, gpu, timers, cdrom, pad, spu, mdec,
    dma_madr, dma_bcr, dma_chcr, dpcr, dicr, pending, now, write_queue_free, ram_read_ready, dma_due, dma_next,
    dma_pos, dma_frac, in_dma }
    // the BIOS chip never changes (it's whatever BIOS you start with); debug switches and text
    skip { bios, log_unknown, tty });
