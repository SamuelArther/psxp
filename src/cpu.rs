//! The PS1's CPU: a MIPS R3000A at 33.8688 MHz.
//!
//! MIPS quirks that real games depend on, all handled here:
//! - Branch delay slot: the instruction right after a jump/branch always runs.
//! - Load delay slot: a value loaded from memory isn't in the register until one
//!   instruction later. The instruction right after a load still sees the OLD value.
//! - LWL/LWR (unaligned loads) can merge with a load that's still in flight.
//! - Exceptions (syscalls, errors, interrupts) jump to a handler and remember where to come back.

use crate::bus::Bus;
use crate::gte::Gte;

/// Why an exception happened (goes in COP0 Cause bits 2-6).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Exception {
    Interrupt = 0x0,
    LoadAddressError = 0x4,
    StoreAddressError = 0x5,
    /// The CPU tried to fetch an instruction from somewhere that can't give it one.
    BusErrorInstruction = 0x6,
    /// A load or store to somewhere with nothing behind it.
    BusErrorData = 0x7,
    Syscall = 0x8,
    Break = 0x9,
    ReservedInstruction = 0xa,
    CoprocessorUnusable = 0xb,
    Overflow = 0xc,
}

pub struct Cpu {
    pub regs: [u32; 32],
    pub hi: u32,
    pub lo: u32,
    /// Address of the instruction that runs next, and the one after it (the delay slot trick).
    pub pc: u32,
    pub next_pc: u32,
    /// Address of the instruction running right now (for exceptions).
    pub current_pc: u32,
    /// The load that lands after this instruction: (register, value).
    load: (usize, u32),
    /// The load from the previous instruction, landing at the end of this one.
    pending: (usize, u32),
    /// Register written by the current instruction (beats a pending load to the same one).
    written: usize,
    /// This instruction is a branch/jump, so the next one is in its delay slot.
    branch: bool,
    delay_slot: bool,
    branch_taken: bool,
    taken_slot: bool,

    // ---- COP0: the system control coprocessor ----
    pub sr: u32,       // status: interrupt enable, kernel/user mode, cache isolation, BEV
    pub cause: u32,    // why the last exception happened
    pub epc: u32,      // where to return to after an exception
    pub badvaddr: u32, // the bad address of the last address error
    pub cop0_misc: [u32; 16], // breakpoint registers: 3 BPC, 5 BDA, 6 TAR, 7 DCIC, 9 BDAM, 11 BPCM
    /// The last instruction wrote SR. On the real chip a new SR is only looked at one
    /// instruction later, so the instruction right after "MTC0 SR" still runs before an
    /// interrupt that the write switched on. (amidog's psxtest_cpx "INTR" test, which has
    /// the answers from a real PS1: switching interrupts on with SR returns to 4 bytes after
    /// the next instruction; setting a software interrupt in CAUSE stops right at it.)
    irq_wait: bool,
    /// Bits 26-27 of the instruction being run. The real chip copies them into CAUSE bits
    /// 28-29 ("CE") on every exception an instruction causes: the coprocessor number for
    /// a COP instruction, but also 3 for LW, 1 for LH, 2 for LWC2... (amidog's psxtest_cpx
    /// "BREAK" and "SLOT" tests, answers from a real PS1). Exceptions that happen before an
    /// instruction runs (interrupts, bad fetches) and data bus errors leave 0 there.
    ce: u32,

    // ---- COP2: the GTE (3D math), see gte.rs ----
    pub gte: Gte,

    /// How many instructions have run (the test runner stops after a given number).
    pub cycles: u64,

    // ---- timing ----
    /// The instruction cache: 256 lines of 4 instructions (4KB). For each line we remember
    /// which 16 bytes of memory it holds and which of its 4 words have been loaded (bits 0-3).
    /// (Only the timing is modelled: instructions are still read from memory, so programs
    /// that forget to flush the cache after changing code still work.)
    icache: Vec<u32>,
    /// When the multiply/divide unit will have its answer ready (in bus.now cycles).
    muldiv_ready: u64,
    /// When the GTE will have finished its current command.
    gte_ready: u64,
    /// Optional hook: called before each instruction with (pc, bus). Used for TTY output.
    pub trace: bool,
}

impl Cpu {
    pub fn new() -> Self {
        Cpu {
            regs: [0; 32],
            hi: 0,
            lo: 0,
            pc: 0xbfc0_0000, // the BIOS starts here
            next_pc: 0xbfc0_0004,
            current_pc: 0,
            load: (0, 0),
            pending: (0, 0),
            written: 0,
            branch: false,
            delay_slot: false,
            branch_taken: false,
            taken_slot: false,
            irq_wait: false,
            ce: 0,
            sr: 0,
            cause: 0,
            epc: 0,
            badvaddr: 0,
            cop0_misc: [0; 16],
            gte: Gte::new(),
            cycles: 0,
            icache: vec![0; 256],
            muldiv_ready: 0,
            gte_ready: 0,
            trace: false,
        }
    }

    #[inline(always)]
    fn reg(&self, i: u32) -> u32 { self.regs[i as usize] }

    #[inline(always)]
    fn set(&mut self, i: u32, v: u32) {
        self.regs[i as usize] = v;
        self.written = i as usize;
        self.regs[0] = 0;
    }

    /// Start a delayed load into register i.
    #[inline(always)]
    fn delayed_load(&mut self, i: u32, v: u32) {
        // two loads in a row into the same register: the first one never shows up
        if self.pending.0 == i as usize { self.pending = (0, 0); }
        self.load = (i as usize, v);
    }

    /// Run one instruction.
    pub fn step(&mut self, bus: &mut Bus) {
        self.current_pc = self.pc;
        self.delay_slot = self.branch;
        self.taken_slot = self.branch_taken;
        self.branch = false;
        self.branch_taken = false;
        self.cycles += 1;
        self.ce = 0;

        // hardware interrupt line = any enabled interrupt in I_STAT/I_MASK
        if bus.irq_stat & bus.irq_mask != 0 { self.cause |= 1 << 10; } else { self.cause &= !(1 << 10); }

        // the hardware breakpoint on running an address (see DCIC below)
        let pc_break = self.dcic() & (1 << 24) != 0 && self.debug_on(self.current_pc) && break_match(self.current_pc, self.cop0_misc[3], self.cop0_misc[11]);
        if pc_break { self.cop0_misc[7] |= 0b11; } // "a break happened", "it was the BPC one"
        if self.current_pc & 3 != 0 {
            // (a misaligned address wins over the breakpoint, which only sets its status bits)
            self.badvaddr = self.current_pc;
            self.finish_loads();
            self.exception(Exception::LoadAddressError);
            return;
        }
        // Running code from the scratchpad is a bus error: it sits on the CPU's data side
        // only, the instruction side can't reach it. A real console also refuses to run code
        // from the interrupt controller and the MDEC, but happily runs code stored in the
        // sound chip's or the DMA controller's registers (measured by the ps1-tests program
        // cpu/code-in-io, which stores "jr ra; nop" in each and jumps there).
        // Addresses with nothing behind them at all are a bus error too (nothing_there).
        // A breakpoint on the address comes first (psxtest_cpx: a breakpoint at 4003CFD0
        // goes to the debug handler, not to the bus error).
        if pc_break && self.dcic() & (1 << 31) != 0 {
            self.finish_loads();
            self.exception_at(Exception::Break, 0x8000_0040, 0xbfc0_0140);
            return;
        }
        let p = crate::bus::physical(self.current_pc);
        if (0x1f80_0000..=0x1f80_03ff).contains(&p) || (0x1f80_1070..=0x1f80_107f).contains(&p) || (0x1f80_1820..=0x1f80_182f).contains(&p)
            || nothing_there(p) {
            self.finish_loads();
            self.exception(Exception::BusErrorInstruction);
            return;
        }
        let ins = bus.read32(self.current_pc);
        // every instruction takes 1 cycle, plus however long fetching it took
        let fetch = self.fetch_cost(bus, p);
        if fetch != 0 { Self::wait_until(bus, bus.read_ready(p)); }
        bus.add_cycles(1 + fetch);
        self.pc = self.next_pc;
        self.next_pc = self.pc.wrapping_add(4);

        // interrupts are taken before the instruction runs (but not right after an MTC0 to
        // SR: that write lands one instruction late)
        let irq_wait = std::mem::take(&mut self.irq_wait);
        if !irq_wait && self.sr & 1 != 0 && (self.sr & self.cause & 0xff00) != 0 {
            // ...except a GTE command: the real chip finishes it anyway, and the BIOS's
            // exception handler skips over it when it returns (so it doesn't run twice)
            if ins >> 25 == 0x25 && !self.delay_slot && self.cop_usable(2) { self.gte_command(ins, bus); }
            self.finish_loads();
            self.exception(Exception::Interrupt);
            return;
        }

        self.pending = self.load;
        self.load = (0, 0);
        self.written = 0;
        self.ce = (ins >> 26) & 3;
        self.execute(ins, bus);
        // the previous instruction's load lands now, unless this instruction wrote that register
        let (r, v) = self.pending;
        if r != 0 && r != self.written { self.regs[r] = v; }
        self.pending = (0, 0);
        self.regs[0] = 0;
    }

    /// Extra cycles to fetch the instruction at physical address p.
    /// KUSEG/KSEG0 code goes through the instruction cache (when it's switched on, bit 11 of
    /// the cache control register at FFFE0130): already in the cache = free. A miss loads the
    /// rest of that 16-byte line from memory (the missed word first, then one more per cycle).
    /// KSEG1 code (0xA0000000 up), like the BIOS ROM at reset, is read from memory every time.
    #[inline(always)]
    fn fetch_cost(&mut self, bus: &Bus, p: u32) -> u32 {
        if self.current_pc < 0xa000_0000 && bus.cache_control & (1 << 11) != 0 {
            let line = ((p >> 4) & 0xff) as usize;
            let word = (p >> 2) & 3;
            let tag = p & !0xf;
            let e = self.icache[line];
            let same = e & !0xf == tag;
            if same && e & (1 << word) != 0 { return 0; }
            let fill = (0xf << word) & 0xf;
            self.icache[line] = tag | if same { (e & 0xf) | fill } else { fill };
            bus.read_cost(p, 4) + (3 - word)
        } else {
            bus.read_cost(p, 4)
        }
    }

    /// A load from memory: the CPU waits for the data to arrive.
    #[inline(always)]
    fn load_wait(&self, bus: &mut Bus, addr: u32, size: u32) {
        let p = crate::bus::physical(addr);
        let n = bus.read_cost(p, size);
        if n != 0 {
            // reads go out on the bus after any stores still waiting in the write queue
            Self::wait_until(bus, bus.read_ready(p));
            bus.add_cycles(n);
        }
    }

    /// Wait (if needed) until bus.now reaches `ready`.
    #[inline(always)]
    fn wait_until(bus: &mut Bus, ready: u64) {
        if ready > bus.now { bus.add_cycles((ready - bus.now) as u32); }
    }

    /// Wait for the GTE to finish its command. When the CPU really has to stop and wait,
    /// starting again costs one more cycle. (amidog's psxtest_gte "TIMING" test, answers
    /// from a real PS1: SQR (5 cycles) then MFC2 right after it takes 13 cycles around its
    /// loop, not 12; MFC2 5 instructions later doesn't wait at all and takes 12.)
    fn wait_for_gte(bus: &mut Bus, ready: u64) {
        if ready > bus.now { bus.add_cycles((ready - bus.now) as u32 + 1); }
    }

    fn finish_loads(&mut self) {
        let (r, v) = self.load;
        if r != 0 { self.regs[r] = v; }
        self.load = (0, 0);
    }

    pub fn exception(&mut self, e: Exception) {
        self.exception_at(e, 0x8000_0080, 0xbfc0_0180);
    }

    /// DCIC (COP0 register 7) controls the debug breakpoints. Bit 23 switches bits 24-31 on
    /// at all, bit 29 allows breaks at kernel addresses (80000000 up) and bit 30 at user
    /// addresses (below 80000000). That's about the address, not the CPU's mode: the CPU
    /// runs in kernel mode all through psxtest_cpx "BREAK", and with only bit 29 set a real
    /// PS1 ignores matches at 001F0001, 401F0001 and 601F0001. Bit 24 is the
    /// "break when running the address in BPC" one (only the address bits set in BPCM are
    /// compared), and bit 31 says whether a break jumps to the debug handler at 80000040
    /// or only sets the status bits 0-5. (psx-spx "COP0 Debug Registers")
    fn dcic(&self) -> u32 { self.cop0_misc[7] }
    fn debug_on(&self, addr: u32) -> bool {
        let d = self.dcic();
        d & (1 << 23) != 0 && d & (if addr & 0x8000_0000 == 0 { 1 << 30 } else { 1 << 29 }) != 0
    }

    /// Everything that can stop a load or store before it happens. True = an exception
    /// was started and the load/store must not happen. align is 1 for halfwords, 3 for
    /// words, 0 for bytes and LWL/LWR/SWL/SWR (those never complain about alignment).
    ///
    /// The order and the details come from amidog's psxtest_cpx "BREAK" test, which has the
    /// answers from a real PS1:
    /// - The data breakpoint (DCIC bit 25, plus bit 26 for reads / 27 for writes) compares
    ///   the address with BDA, only the bits that are set in BDAM. LWL and SWL compare the address without its low 2 bits (the
    ///   word they start at); LWR and SWR the address as it is.
    /// - A misaligned address is an address error first, but a breakpoint match still
    ///   sets DCIC's "it happened" bits.
    /// - Then the breakpoint: with DCIC bit 31 it jumps to the debug handler at 80000040,
    ///   without it only the status bits are set.
    /// - Then a bus error for addresses with nothing behind them.
    fn mem_check(&mut self, addr: u32, align: u32, write: bool, lr: bool) -> bool {
        let d = self.dcic();
        let cmp = if lr { addr & !3 } else { addr };
        let hit = d & (1 << 25) != 0 && d & (if write { 1 << 27 } else { 1 << 26 }) != 0 && self.debug_on(cmp)
            && break_match(cmp, self.cop0_misc[5], self.cop0_misc[9]);
        let status = 0b101 | if write { 0b10000 } else { 0b1000 }; // any break, data break, read/write
        if addr & align != 0 {
            if hit { self.cop0_misc[7] |= status; }
            self.badvaddr = addr;
            self.exception(if write { Exception::StoreAddressError } else { Exception::LoadAddressError });
            return true;
        }
        if hit {
            self.cop0_misc[7] |= status;
            if d & (1 << 31) != 0 {
                self.ce = 0;
                self.exception_at(Exception::Break, 0x8000_0040, 0xbfc0_0140);
                return true;
            }
        }
        if nothing_there(crate::bus::physical(addr)) {
            self.exception(Exception::BusErrorData);
            return true;
        }
        false
    }

    /// Start an exception: handler is where it goes normally, rom_handler while the BEV bit
    /// says exceptions go to the BIOS ROM (during boot).
    fn exception_at(&mut self, e: Exception, handler: u32, rom_handler: u32) {
        let handler = if self.sr & (1 << 22) != 0 { rom_handler } else { handler };
        // push the kernel/user + interrupt-enable stack (3 levels, 2 bits each)
        let mode = self.sr & 0x3f;
        self.sr = (self.sr & !0x3f) | ((mode << 2) & 0x3f);
        // (a data bus error comes from outside the CPU, after the instruction: CE stays 0)
        let ce = if e == Exception::BusErrorData { 0 } else { self.ce };
        self.cause = (self.cause & !0x3000_007c) | ((e as u32) << 2) | (ce << 28);
        if self.delay_slot {
            // the exception hit a delay slot: return to the branch itself, so it re-runs.
            // TAR (COP0 register 6) remembers where the branch was going: its target, or
            // the instruction after the delay slot when it wasn't taken (psxtest_cpx "SLOT").
            self.cop0_misc[6] = self.pc;
            self.epc = self.current_pc.wrapping_sub(4);
            self.cause |= 1 << 31;
            if self.taken_slot { self.cause |= 1 << 30; } else { self.cause &= !(1 << 30); }
        } else {
            self.epc = self.current_pc;
            self.cause &= !(3 << 30);
        }
        self.pc = handler;
        self.next_pc = handler.wrapping_add(4);
    }

    #[inline(always)]
    fn branch_to(&mut self, offset: u32) {
        // offset is relative to the delay slot (which is self.pc right now)
        self.next_pc = self.pc.wrapping_add(offset << 2);
        self.branch = true;
        self.branch_taken = true;
    }

    fn execute(&mut self, ins: u32, bus: &mut Bus) {
        let op = ins >> 26;
        let rs = (ins >> 21) & 31;
        let rt = (ins >> 16) & 31;
        let rd = (ins >> 11) & 31;
        let shamt = (ins >> 6) & 31;
        let imm = ins & 0xffff;
        let imm_se = (ins as i16) as i32 as u32;

        match op {
            0x00 => match ins & 0x3f {
                0x00 => self.set(rd, self.reg(rt) << shamt), // SLL
                0x02 => self.set(rd, self.reg(rt) >> shamt), // SRL
                0x03 => self.set(rd, ((self.reg(rt) as i32) >> shamt) as u32), // SRA
                0x04 => self.set(rd, self.reg(rt) << (self.reg(rs) & 31)), // SLLV
                0x06 => self.set(rd, self.reg(rt) >> (self.reg(rs) & 31)), // SRLV
                0x07 => self.set(rd, ((self.reg(rt) as i32) >> (self.reg(rs) & 31)) as u32), // SRAV
                0x08 => { self.next_pc = self.reg(rs); self.branch = true; self.branch_taken = true; } // JR
                0x09 => { // JALR
                    let target = self.reg(rs);
                    self.set(rd, self.next_pc);
                    self.next_pc = target;
                    self.branch = true;
                    self.branch_taken = true;
                }
                0x0c => self.exception(Exception::Syscall),
                0x0d => self.exception(Exception::Break),
                0x10 => { Self::wait_until(bus, self.muldiv_ready); self.set(rd, self.hi) } // MFHI
                0x11 => self.hi = self.reg(rs), // MTHI
                0x12 => { Self::wait_until(bus, self.muldiv_ready); self.set(rd, self.lo) } // MFLO
                0x13 => self.lo = self.reg(rs), // MTLO
                0x18 => { // MULT
                    self.muldiv_ready = bus.now + mult_cycles(self.reg(rs), true);
                    let r = (self.reg(rs) as i32 as i64) * (self.reg(rt) as i32 as i64);
                    self.hi = (r >> 32) as u32; self.lo = r as u32;
                }
                0x19 => { // MULTU
                    self.muldiv_ready = bus.now + mult_cycles(self.reg(rs), false);
                    let r = (self.reg(rs) as u64) * (self.reg(rt) as u64);
                    self.hi = (r >> 32) as u32; self.lo = r as u32;
                }
                0x1a => { // DIV (dividing by zero doesn't crash a PS1, it gives these exact answers)
                    self.muldiv_ready = bus.now + 36; // dividing always takes 36 cycles
                    let n = self.reg(rs) as i32;
                    let d = self.reg(rt) as i32;
                    if d == 0 {
                        self.hi = n as u32;
                        self.lo = if n >= 0 { 0xffff_ffff } else { 1 };
                    } else if n as u32 == 0x8000_0000 && d == -1 {
                        self.hi = 0; self.lo = 0x8000_0000;
                    } else {
                        self.hi = (n % d) as u32; self.lo = (n / d) as u32;
                    }
                }
                0x1b => { // DIVU
                    self.muldiv_ready = bus.now + 36;
                    let n = self.reg(rs);
                    let d = self.reg(rt);
                    if d == 0 { self.hi = n; self.lo = 0xffff_ffff; } else { self.hi = n % d; self.lo = n / d; }
                }
                0x20 => match (self.reg(rs) as i32).checked_add(self.reg(rt) as i32) { // ADD
                    Some(v) => self.set(rd, v as u32),
                    None => self.exception(Exception::Overflow),
                },
                0x21 => self.set(rd, self.reg(rs).wrapping_add(self.reg(rt))), // ADDU
                0x22 => match (self.reg(rs) as i32).checked_sub(self.reg(rt) as i32) { // SUB
                    Some(v) => self.set(rd, v as u32),
                    None => self.exception(Exception::Overflow),
                },
                0x23 => self.set(rd, self.reg(rs).wrapping_sub(self.reg(rt))), // SUBU
                0x24 => self.set(rd, self.reg(rs) & self.reg(rt)), // AND
                0x25 => self.set(rd, self.reg(rs) | self.reg(rt)), // OR
                0x26 => self.set(rd, self.reg(rs) ^ self.reg(rt)), // XOR
                0x27 => self.set(rd, !(self.reg(rs) | self.reg(rt))), // NOR
                0x2a => self.set(rd, ((self.reg(rs) as i32) < (self.reg(rt) as i32)) as u32), // SLT
                0x2b => self.set(rd, (self.reg(rs) < self.reg(rt)) as u32), // SLTU
                _ => self.exception(Exception::ReservedInstruction),
            },
            0x01 => { // BLTZ / BGEZ / BLTZAL / BGEZAL
                let ge = rt & 1 != 0;
                let link = rt & 0x1e == 0x10;
                let v = self.reg(rs) as i32;
                let take = if ge { v >= 0 } else { v < 0 };
                self.branch = true;
                // the link register is written even if the branch isn't taken
                if link { self.set(31, self.next_pc); }
                if take { self.branch_to(imm_se); }
            }
            0x02 => { self.next_pc = (self.pc & 0xf000_0000) | ((ins & 0x3ff_ffff) << 2); self.branch = true; self.branch_taken = true; } // J
            0x03 => { // JAL
                self.set(31, self.next_pc);
                self.next_pc = (self.pc & 0xf000_0000) | ((ins & 0x3ff_ffff) << 2);
                self.branch = true;
                self.branch_taken = true;
            }
            0x04 => { self.branch = true; if self.reg(rs) == self.reg(rt) { self.branch_to(imm_se); } } // BEQ
            0x05 => { self.branch = true; if self.reg(rs) != self.reg(rt) { self.branch_to(imm_se); } } // BNE
            0x06 => { self.branch = true; if (self.reg(rs) as i32) <= 0 { self.branch_to(imm_se); } } // BLEZ
            0x07 => { self.branch = true; if (self.reg(rs) as i32) > 0 { self.branch_to(imm_se); } } // BGTZ
            0x08 => match (self.reg(rs) as i32).checked_add(imm_se as i32) { // ADDI
                Some(v) => self.set(rt, v as u32),
                None => self.exception(Exception::Overflow),
            },
            0x09 => self.set(rt, self.reg(rs).wrapping_add(imm_se)), // ADDIU
            0x0a => self.set(rt, ((self.reg(rs) as i32) < (imm_se as i32)) as u32), // SLTI
            0x0b => self.set(rt, (self.reg(rs) < imm_se) as u32), // SLTIU
            0x0c => self.set(rt, self.reg(rs) & imm), // ANDI
            0x0d => self.set(rt, self.reg(rs) | imm), // ORI
            0x0e => self.set(rt, self.reg(rs) ^ imm), // XORI
            0x0f => self.set(rt, imm << 16), // LUI
            0x10 => self.cop0(ins, rs, rt, rd),
            0x12 => self.cop2(ins, rs, rt, rd, bus),
            // COP1 and COP3 don't exist, but if a program enables them they quietly do nothing
            0x11 | 0x13 => { if !self.cop_usable(op & 3) { self.exception(Exception::CoprocessorUnusable); } }
            // ---- loads ----
            0x20 | 0x21 | 0x23 | 0x24 | 0x25 => {
                let addr = self.reg(rs).wrapping_add(imm_se);
                let align = match op { 0x21 | 0x25 => 1, 0x23 => 3, _ => 0 };
                if self.mem_check(addr, align, false, false) { return; }
                let size = match op { 0x21 | 0x25 => 2, 0x23 => 4, _ => 1 };
                self.load_wait(bus, addr, size);
                let v = match op {
                    0x20 => bus.read8(addr) as i8 as i32 as u32, // LB
                    0x21 => bus.read16(addr) as i16 as i32 as u32, // LH
                    0x23 => bus.read32(addr), // LW
                    0x24 => bus.read8(addr) as u32, // LBU
                    _ => bus.read16(addr) as u32, // LHU
                };
                self.delayed_load(rt, v);
            }
            0x22 | 0x26 => { // LWL / LWR: load the left/right part of an unaligned word
                let addr = self.reg(rs).wrapping_add(imm_se);
                if self.mem_check(addr, 0, false, op == 0x22) { return; }
                // these see a load that's still in flight to the same register
                let cur = if self.pending.0 == rt as usize { self.pending.1 } else { self.reg(rt) };
                // only the bytes it needs are read (that matters on a slow 8/16-bit chip)
                if op == 0x22 { self.load_wait(bus, addr & !3, (addr & 3) + 1); } else { self.load_wait(bus, addr, 4 - (addr & 3)); }
                let word = bus.read32(addr & !3);
                let v = if op == 0x22 {
                    match addr & 3 {
                        0 => (cur & 0x00ff_ffff) | (word << 24),
                        1 => (cur & 0x0000_ffff) | (word << 16),
                        2 => (cur & 0x0000_00ff) | (word << 8),
                        _ => word,
                    }
                } else {
                    match addr & 3 {
                        0 => word,
                        1 => (cur & 0xff00_0000) | (word >> 8),
                        2 => (cur & 0xffff_0000) | (word >> 16),
                        _ => (cur & 0xffff_ff00) | (word >> 24),
                    }
                };
                self.pending = if self.pending.0 == rt as usize { (0, 0) } else { self.pending };
                self.load = (rt as usize, v);
            }
            // ---- stores ----
            0x28 | 0x29 | 0x2b => {
                let addr = self.reg(rs).wrapping_add(imm_se);
                let align = match op { 0x29 => 1, 0x2b => 3, _ => 0 };
                if self.mem_check(addr, align, true, false) { return; }
                if self.sr & (1 << 16) != 0 {
                    // cache isolated: writes go to the cache, not memory. The BIOS does this to
                    // empty the instruction cache, so that line is forgotten.
                    self.icache[((addr >> 4) & 0xff) as usize] = 0;
                    return;
                }
                let v = self.reg(rt);
                match op {
                    // SB/SH hand over the whole register: the CPU puts all 32 bits on the
                    // data bus, and some I/O chips take more than the 8 or 16 bits asked for
                    0x28 => { bus.queue_write(addr, 1); bus.store(addr, v, 1) }
                    0x29 => { bus.queue_write(addr, 2); bus.store(addr, v, 2) }
                    _ => { bus.queue_write(addr, 4); bus.write32(addr, v) }
                }
            }
            0x2a | 0x2e => { // SWL / SWR
                let addr = self.reg(rs).wrapping_add(imm_se);
                if self.mem_check(addr, 0, true, op == 0x2a) { return; }
                if self.sr & (1 << 16) != 0 { return; }
                let v = self.reg(rt);
                let a = addr & !3;
                let mem = bus.read32(a);
                let w = if op == 0x2a {
                    match addr & 3 {
                        0 => (mem & 0xffff_ff00) | (v >> 24),
                        1 => (mem & 0xffff_0000) | (v >> 16),
                        2 => (mem & 0xff00_0000) | (v >> 8),
                        _ => v,
                    }
                } else {
                    match addr & 3 {
                        0 => v,
                        1 => (mem & 0x0000_00ff) | (v << 8),
                        2 => (mem & 0x0000_ffff) | (v << 16),
                        _ => (mem & 0x00ff_ffff) | (v << 24),
                    }
                };
                bus.queue_write(a, 4);
                bus.write32(a, w);
            }
            0x32 => { // LWC2: load a GTE data register
                if !self.cop_usable(2) { return self.exception(Exception::CoprocessorUnusable); }
                let addr = self.reg(rs).wrapping_add(imm_se);
                if self.mem_check(addr, 3, false, false) { return; }
                self.load_wait(bus, addr, 4);
                let v = bus.read32(addr);
                self.gte.write_data(rt, v);
            }
            0x3a => { // SWC2: store a GTE data register
                if !self.cop_usable(2) { return self.exception(Exception::CoprocessorUnusable); }
                let addr = self.reg(rs).wrapping_add(imm_se);
                if self.mem_check(addr, 3, true, false) { return; }
                if self.sr & (1 << 16) != 0 { return; }
                Self::wait_for_gte(bus, self.gte_ready);
                bus.queue_write(addr, 4);
                bus.write32(addr, self.gte.read_data(rt));
            }
            // LWC0/1/3, SWC0/1/3: nothing to load into, but allowed when that coprocessor is
            // enabled. The address is still checked like a real load/store's (psxtest_cpx).
            0x30 | 0x31 | 0x33 | 0x38 | 0x39 | 0x3b => {
                if !self.cop_usable(op & 3) { return self.exception(Exception::CoprocessorUnusable); }
                let addr = self.reg(rs).wrapping_add(imm_se);
                self.mem_check(addr, 3, op >= 0x38, false);
            }
            _ => self.exception(Exception::ReservedInstruction),
        }
    }

    fn cop0(&mut self, ins: u32, rs: u32, rt: u32, rd: u32) {
        match rs {
            0x00 => { // MFC0 (has a load delay like a memory load)
                let v = match rd {
                    8 => self.badvaddr,
                    12 => self.sr,
                    13 => self.cause,
                    14 => self.epc,
                    15 => 0x0000_0002, // processor ID
                    3 | 5 | 6 | 7 | 9 | 11 => self.cop0_misc[rd as usize],
                    _ => return self.exception(Exception::ReservedInstruction),
                };
                self.delayed_load(rt, v);
            }
            0x04 => { // MTC0
                let v = self.reg(rt);
                match rd {
                    12 => { self.sr = v; self.irq_wait = true; }
                    13 => self.cause = (self.cause & !0x300) | (v & 0x300), // only the 2 software interrupt bits
                    3 | 5 | 6 | 7 | 9 | 11 => self.cop0_misc[rd as usize] = v,
                    _ => {}
                }
            }
            0x10 if ins & 0x3f == 0x10 => { // RFE: pop the mode stack (return from exception)
                let mode = self.sr & 0x3f;
                self.sr = (self.sr & !0xf) | (mode >> 2);
            }
            _ => {} // unknown COP0 operations do nothing on real hardware
        }
    }

    /// Is coprocessor n switched on (Status register CU bits)?
    /// (COP0's own instructions always work in kernel mode; that's handled in cop0, not here.)
    fn cop_usable(&self, n: u32) -> bool {
        self.sr & (1 << (28 + n)) != 0
    }

    /// Start a GTE command. A new command waits for the last one to finish.
    fn gte_command(&mut self, ins: u32, bus: &mut Bus) {
        Self::wait_for_gte(bus, self.gte_ready);
        self.gte.command(ins);
        self.gte_ready = bus.now + gte_cycles(ins & 0x3f);
    }

    fn cop2(&mut self, ins: u32, rs: u32, rt: u32, rd: u32, bus: &mut Bus) {
        if !self.cop_usable(2) { return self.exception(Exception::CoprocessorUnusable); }
        if ins & (1 << 25) != 0 {
            // a GTE command: the 3D math
            return self.gte_command(ins, bus);
        }
        match rs {
            // reading a GTE register while it's still busy waits for the answer
            0x00 => { Self::wait_for_gte(bus, self.gte_ready); let v = self.gte.read_data(rd); self.delayed_load(rt, v); } // MFC2
            0x02 => { Self::wait_for_gte(bus, self.gte_ready); let v = self.gte.read_ctrl(rd); self.delayed_load(rt, v); } // CFC2
            0x04 => self.gte.write_data(rd, self.reg(rt)), // MTC2
            0x06 => self.gte.write_ctrl(rd, self.reg(rt)), // CTC2
            _ => self.exception(Exception::ReservedInstruction),
        }
    }
}

/// How long a multiply takes: the hardware stops early when the first number is small.
/// (psx-spx: 6 cycles if it fits in 12 bits, 9 if it fits in 21 bits, otherwise 13.)
fn mult_cycles(rs: u32, signed: bool) -> u64 {
    // for a signed number, "small" means close to zero on either side
    let v = if signed && (rs as i32) < 0 { !rs } else { rs };
    if v < 0x800 { 6 } else if v < 0x10_0000 { 9 } else { 13 }
}

/// How many cycles each GTE command takes (the numbers in psx-spx's GTE command list).
fn gte_cycles(op: u32) -> u64 {
    match op {
        0x01 => 15, // RTPS
        0x06 => 8,  // NCLIP
        0x0c => 6,  // OP
        0x10 => 8,  // DPCS
        0x11 => 8,  // INTPL
        0x12 => 8,  // MVMVA
        0x13 => 19, // NCDS
        0x14 => 13, // CDP
        0x16 => 44, // NCDT
        0x1b => 17, // NCCS
        0x1c => 11, // CC
        0x1e => 14, // NCS
        0x20 => 30, // NCT
        0x28 => 5,  // SQR
        0x29 => 8,  // DCPL
        0x2a => 17, // DPCT
        0x2d => 5,  // AVSZ3
        0x2e => 6,  // AVSZ4
        0x30 => 23, // RTPT
        0x3d => 5,  // GPF
        0x3e => 5,  // GPL
        0x3f => 39, // NCCT
        _ => 1,
    }
}

/// Does a breakpoint address match? Only the bits set in the mask are compared (psx-spx).
fn break_match(addr: u32, at: u32, mask: u32) -> bool { (addr ^ at) & mask == 0 }

/// Physical addresses with no chip wired to them at all: past the first 512MB
/// (0x20000000-0x7FFFFFFF, and 0xC0000000 up apart from the cache control register at
/// FFFE0130). Reading, writing or running code there is a bus error on a real PS1
/// (amidog's psxtest_cpx: jumps to 0x4004AAA0, loads/stores at 0x4..., 0x6... and 0xC...).
fn nothing_there(p: u32) -> bool { p >= 0x2000_0000 && p & 0xffff_fe00 != 0xfffe_0000 }

// ---------------- save states (see state.rs: every field is listed, saved or skipped) ----------------
crate::snap!(Cpu { regs, hi, lo, pc, next_pc, current_pc, load, pending, written, branch, delay_slot,
    branch_taken, taken_slot, sr, cause, irq_wait, epc, badvaddr, cop0_misc, gte, cycles, icache, muldiv_ready, gte_ready }
    skip { trace, ce });
