//! The kernel: threads, events, the interrupt chains and the exception handler's brain.
//!
//! How it fits together (all of this is documented PS1 BIOS behaviour):
//! - Every exception (interrupt or syscall) first saves all CPU registers into the
//!   current thread's TCB (asm.rs), then comes to `exc_main` here.
//! - Syscalls 1/2 switch interrupts off/on for the code that made the syscall,
//!   syscall 3 switches to another thread.
//! - Interrupts walk 4 "chains" of handlers (priority 0 first). Games and libraries can
//!   add their own handlers to the chains (SysEnqIntRP).
//! - After the chains, a game library can take over with a "custom exit"
//!   (SetCustomExitFromException); otherwise we go straight back to the interrupted code.
//! - Events are little mailboxes: a driver "delivers" an event (class + spec) and a game
//!   either polls it (TestEvent / WaitEvent) or gets a callback.

use crate::asm;
use crate::heap::Heap;
use crate::hw::*;
use crate::kprintf;

/// One thread's saved CPU state (a "Thread Control Block"), 0xC0 bytes.
#[repr(C)]
pub struct Tcb {
    pub status: u32, // 0x1000 = free, 0x4000 = in use
    pub unused: u32,
    pub regs: [u32; 32],
    pub epc: u32,
    pub hi: u32,
    pub lo: u32,
    pub sr: u32,
    pub cause: u32,
    pub spare: [u32; 9],
}

/// One event ("Event Control Block"), 0x1C bytes.
#[repr(C)]
pub struct EvCb {
    pub class: u32,
    pub status: u32, // 0 = free, 0x1000 = disabled, 0x2000 = enabled/waiting, 0x4000 = ready
    pub spec: u32,
    pub mode: u32, // 0x1000 = call func when delivered, 0x2000 = just mark ready
    pub func: u32,
    pub spare: [u32; 2],
}

/// A handler in an interrupt chain. The game owns this memory; we only link it in.
#[repr(C)]
pub struct IntRp {
    pub next: u32,
    pub func2: u32, // called second, with what func1 returned (only if that wasn't 0)
    pub func1: u32, // called first
    pub spare: u32,
}

pub const EV_FREE: u32 = 0;
pub const EV_DISABLED: u32 = 0x1000;
pub const EV_ENABLED: u32 = 0x2000;
pub const EV_READY: u32 = 0x4000;
pub const EV_MODE_CALLBACK: u32 = 0x1000;
pub const TCB_FREE: u32 = 0x1000;
pub const TCB_USED: u32 = 0x4000;

/// Where everything is. These addresses are what games see in the "table of tables" at 0x100.
pub struct Kernel {
    pub tcb: *mut Tcb,
    pub n_tcb: u32,
    pub evcb: *mut EvCb,
    pub n_evcb: u32,
    pub stack_top: u32,
    /// SetCustomExitFromException: a save_state buffer to jump to after interrupts (0 = none)
    pub custom_exit: u32,
    /// should the kernel acknowledge timer 0-2 / vblank interrupts itself? (ChangeClearRCnt)
    pub clear_rcnt: [u32; 4],
    /// SetIrqAutoAck: interrupts the default handler acknowledges
    pub auto_ack: u32,
    pub kheap: Heap,
}

pub static mut K: Kernel = Kernel {
    tcb: core::ptr::null_mut(),
    n_tcb: 0,
    evcb: core::ptr::null_mut(),
    n_evcb: 0,
    stack_top: 0x801f_ff00,
    custom_exit: 0,
    clear_rcnt: [1, 1, 1, 1],
    auto_ack: 0,
    kheap: Heap::empty(),
};

#[inline(always)]
pub fn k() -> &'static mut Kernel { unsafe { &mut *core::ptr::addr_of_mut!(K) } }

/// The 4 interrupt chains: [head, unused] x 4 (pointed to by the table of tables).
#[unsafe(no_mangle)]
pub static mut EXCB: [u32; 8] = [0; 8];
/// The "process control block": just a pointer to the current thread's TCB.
#[unsafe(no_mangle)]
pub static mut PCB: [u32; 1] = [0];

/// Table of tables, at 0x100: address + size of each kernel structure.
pub const TOT: u32 = 0x8000_0100;

pub fn current_tcb() -> *mut Tcb { unsafe { PCB[0] as *mut Tcb } }

// ======================================================================================
// Setting things up
// ======================================================================================

/// C(08h) SysInitMemory(addr, size): where the kernel keeps threads and events.
pub extern "C" fn sys_init_memory(addr: u32, size: u32) {
    k().kheap.init(addr, size);
}

/// B(00h) alloc_kernel_memory(size)
pub extern "C" fn alloc_kernel_memory(size: u32) -> u32 { k().kheap.alloc(size) }
/// B(01h) free_kernel_memory(buf)
pub extern "C" fn free_kernel_memory(buf: u32) { k().kheap.free(buf) }

/// Make room for `n_ev` events and `n_tcb` threads, and make thread 0 the running one.
pub fn setup_threads_and_events(n_ev: u32, n_tcb: u32, stack_top: u32) {
    let kk = k();
    kk.kheap.init(0x8000_e000, 0x2000);
    let n_ev = n_ev.clamp(1, 0x100);
    let n_tcb = n_tcb.clamp(1, 0x40);
    // threads first, then events (each array is cleared to "free")
    let tcb = kk.kheap.alloc(n_tcb * 0xc0) as *mut Tcb;
    let evcb = kk.kheap.alloc(n_ev * 0x1c) as *mut EvCb;
    unsafe {
        crate::libc::zero(tcb as u32, n_tcb * 0xc0);
        crate::libc::zero(evcb as u32, n_ev * 0x1c);
        for i in 0..n_tcb { (*tcb.add(i as usize)).status = TCB_FREE; }
        for i in 0..n_ev { (*evcb.add(i as usize)).status = EV_FREE; }
        // thread 0 is whatever is running right now (the boot code, then the game)
        (*tcb).status = TCB_USED;
        PCB[0] = tcb as u32;
    }
    kk.tcb = tcb;
    kk.n_tcb = n_tcb;
    kk.evcb = evcb;
    kk.n_evcb = n_ev;
    kk.stack_top = stack_top;
    write_table_of_tables();
}

pub fn write_table_of_tables() {
    let kk = k();
    let tot = TOT as *mut u32;
    unsafe {
        for i in 0..0x18 { tot.add(i).write_volatile(0); }
        let put = |i: usize, addr: u32, size: u32| { tot.add(i * 2).write_volatile(addr); tot.add(i * 2 + 1).write_volatile(size); };
        put(0, core::ptr::addr_of!(EXCB) as u32, 0x20);      // 0x100 exception chains
        put(1, core::ptr::addr_of!(PCB) as u32, 4);          // 0x108 process control block
        put(2, kk.tcb as u32, kk.n_tcb * 0xc0);              // 0x110 threads
        put(4, kk.evcb as u32, kk.n_evcb * 0x1c);            // 0x120 events
        put(8, crate::fs::fcb_table(), crate::fs::FCB_TABLE_SIZE); // 0x140 open files
        put(10, crate::fs::dcb_table(), crate::fs::DCB_TABLE_SIZE); // 0x150 devices
    }
}

/// A(9Ch) SetConf(num_EvCB, num_TCB, stacktop): rebuild the kernel with new sizes.
pub extern "C" fn set_conf(n_ev: u32, n_tcb: u32, stack_top: u32) {
    setup_threads_and_events(n_ev, n_tcb, stack_top);
}
/// A(9Dh) GetConf(num_EvCB_dst, num_TCB_dst, stacktop_dst)
pub extern "C" fn get_conf(ev: *mut u32, tcb: *mut u32, stack: *mut u32) {
    let kk = k();
    unsafe {
        if !ev.is_null() { *ev = kk.n_evcb; }
        if !tcb.is_null() { *tcb = kk.n_tcb; }
        if !stack.is_null() { *stack = kk.stack_top; }
    }
}

/// Write the 4-instruction "doors" at 0x80 (exceptions) and 0xA0/0xB0/0xC0 (BIOS calls).
pub fn install_doors() {
    unsafe {
        let t = core::ptr::addr_of!(asm::door_templates) as *const u32;
        for (i, at) in [0x80u32, 0xa0, 0xb0, 0xc0].iter().enumerate() {
            for w in 0..4 { ((0x8000_0000 | at) as *mut u32).add(w).write_volatile(*t.add(i * 4 + w)); }
        }
    }
    crate::libc::flush_cache();
}
/// C(07h) InstallExceptionHandlers
pub extern "C" fn install_exception_handlers() { install_doors(); }

// ======================================================================================
// The exception handler (called from asm.rs with the saved registers)
// ======================================================================================

#[unsafe(no_mangle)]
pub extern "C" fn exc_main(t: *mut Tcb) -> ! {
    let tcb = unsafe { &mut *t };
    match (tcb.cause >> 2) & 0x1f {
        8 => syscall(tcb),
        // interrupts, and errors too: the handlers in the chains get a look at every
        // exception (a program can catch its own errors that way)
        code => interrupt(tcb, code),
    }
}

fn syscall(tcb: &mut Tcb) -> ! {
    // come back to the instruction after the syscall
    tcb.epc = tcb.epc.wrapping_add(4);
    match tcb.regs[4] {
        0 => {}
        1 => {
            // EnterCriticalSection: interrupts off for the caller. Returns 1 if they were on.
            tcb.regs[2] = (tcb.sr & 0x404 == 0x404) as u32;
            tcb.sr &= !0x404;
        }
        2 => tcb.sr |= 0x404, // ExitCriticalSection: interrupts back on
        3 => {
            // ChangeThreadSubFunction(a1 = new TCB): the old thread will see 1 when it resumes
            tcb.regs[2] = 1;
            unsafe { PCB[0] = tcb.regs[5]; }
        }
        _ => deliver_event(0xf000_0010, 0x4000), // unknown syscall
    }
    unsafe { asm::return_from_exception() }
}

fn interrupt(tcb: &mut Tcb, code: u32) -> ! {
    // If a GTE command was interrupted, the GTE has already done it: don't run it twice.
    if code == 0 && tcb.cause & 0x8000_0000 == 0 {
        let ins = unsafe { (tcb.epc as *const u32).read_volatile() };
        if ins >> 25 == 0x25 { tcb.epc = tcb.epc.wrapping_add(4); }
    }
    // the 4 chains, priority 0 first
    for prio in 0..4 {
        let mut e = unsafe { EXCB[prio * 2] };
        let mut guard = 0;
        while e != 0 && guard < 64 {
            let rp = e as *const IntRp;
            let (next, f1, f2) = unsafe { ((*rp).next, (*rp).func1, (*rp).func2) };
            let v = if f1 != 0 { call0(f1) } else { 0 };
            if v != 0 && f2 != 0 { call1(f2, v); }
            e = next;
            guard += 1;
        }
    }
    // An error (not an interrupt) that nobody dealt with goes to A(40h),
    // SystemErrorUnresolvedException. It's called through the A0 table, so a program
    // can put its own handler there (it fixes things up in the TCB and returns).
    if code != 0 {
        let f = unsafe { ((crate::tables::A0_TABLE + 0x40 * 4) as *const u32).read_volatile() };
        call0(f);
        unsafe { asm::return_from_exception() }
    }
    // a library that took over interrupts (SetCustomExitFromException) goes next
    let exit = k().custom_exit;
    if exit != 0 {
        unsafe { asm::restore_state(exit as *const u32, 1) }
    }
    unsafe { asm::return_from_exception() }
}

/// A(40h) SystemErrorUnresolvedException, the standard one: stop and say what happened.
pub extern "C" fn unresolved_exception() -> u32 {
    let tcb = unsafe { &mut *(PCB[0] as *mut Tcb) };
    crash(tcb, (tcb.cause >> 2) & 0x1f)
}

fn crash(tcb: &mut Tcb, code: u32) -> ! {
    let name: &[u8] = match code {
        4 => b"load from a bad address\0",
        5 => b"store to a bad address\0",
        6 | 7 => b"bus error\0",
        9 => b"break instruction\0",
        10 => b"unknown instruction\0",
        11 => b"coprocessor unusable\0",
        12 => b"arithmetic overflow\0",
        _ => b"unexpected exception\0",
    };
    deliver_event(0xf000_0010, 0x1000);
    kprintf!("\nPSXP BIOS: %s (cause %08x) at %08x, ra=%08x sp=%08x\n",
        name.as_ptr() as u32, tcb.cause, tcb.epc, tcb.regs[31], tcb.regs[29]);
    crate::libc::system_halt()
}

#[inline(always)]
pub fn call0(f: u32) -> u32 {
    let f: extern "C" fn() -> u32 = unsafe { core::mem::transmute(f as usize) };
    f()
}
#[inline(always)]
pub fn call1(f: u32, a: u32) -> u32 {
    let f: extern "C" fn(u32) -> u32 = unsafe { core::mem::transmute(f as usize) };
    f(a)
}

/// B(17h) ReturnFromException is `asm::ret_from_exc`.
/// B(18h) SetDefaultExitFromException
pub extern "C" fn set_default_exit() { k().custom_exit = 0; }
/// B(19h) SetCustomExitFromException(addr)
pub extern "C" fn set_custom_exit(buf: u32) { k().custom_exit = buf; }

// ======================================================================================
// Interrupt chains
// ======================================================================================

/// C(02h) SysEnqIntRP(priority, struc): add a handler to the front of a chain.
pub extern "C" fn sys_enq_int_rp(prio: u32, rp: *mut IntRp) -> u32 {
    if rp.is_null() || prio > 3 { return 0; }
    unsafe {
        // don't link the same handler twice (that would make a loop)
        sys_deq_int_rp(prio, rp);
        (*rp).next = EXCB[prio as usize * 2];
        EXCB[prio as usize * 2] = rp as u32;
    }
    1
}

/// C(03h) SysDeqIntRP(priority, struc): take a handler out of a chain.
pub extern "C" fn sys_deq_int_rp(prio: u32, rp: *mut IntRp) -> u32 {
    if prio > 3 { return 0; }
    unsafe {
        let mut link = core::ptr::addr_of_mut!(EXCB[prio as usize * 2]);
        let mut guard = 0;
        while *link != 0 && guard < 64 {
            if *link == rp as u32 {
                *link = (*rp).next;
                return 1;
            }
            link = *link as *mut u32; // `next` is the first field
            guard += 1;
        }
    }
    0
}

// The kernel's own chain handlers.
static mut RCNT_RP: IntRp = IntRp { next: 0, func2: 0, func1: 0, spare: 0 };
static mut DEFAULT_RP: IntRp = IntRp { next: 0, func2: 0, func1: 0, spare: 0 };

/// Timers 0-2 and vertical blank: deliver the "root counter" events.
extern "C" fn rcnt_irq() -> u32 {
    let pend = r32(I_STAT) & r32(I_MASK);
    let kk = k();
    for t in 0..3 {
        let bit = 0x10 << t;
        if pend & bit != 0 {
            if kk.clear_rcnt[t] != 0 { irq_ack(bit); }
            deliver_event(0xf200_0000 + t as u32, 0x0002);
        }
    }
    if pend & IRQ_VBLANK != 0 { deliver_event(0xf200_0003, 0x0002); }
    0
}

/// The last handler: acknowledge vblank (unless a library asked us not to) and anything
/// that was set to auto-acknowledge.
extern "C" fn default_irq() -> u32 {
    let pend = r32(I_STAT) & r32(I_MASK);
    let kk = k();
    let mut ack = pend & kk.auto_ack;
    if pend & IRQ_VBLANK != 0 && (kk.clear_rcnt[3] != 0 || crate::sio::wants_vblank_ack()) {
        ack |= IRQ_VBLANK;
    }
    if ack != 0 { irq_ack(ack); }
    0
}

/// C(00h) EnqueueTimerAndVblankIrqs(priority)
pub extern "C" fn enqueue_timer_and_vblank(prio: u32) {
    unsafe {
        RCNT_RP.func1 = rcnt_irq as usize as u32;
        sys_enq_int_rp(prio, core::ptr::addr_of_mut!(RCNT_RP));
    }
}
/// C(0Ch) InitDefInt(priority)
pub extern "C" fn init_def_int(prio: u32) {
    unsafe {
        DEFAULT_RP.func1 = default_irq as usize as u32;
        sys_enq_int_rp(prio, core::ptr::addr_of_mut!(DEFAULT_RP));
    }
}
/// C(01h) EnqueueSyscallHandler(priority): our syscalls are handled directly, nothing to add.
pub extern "C" fn enqueue_syscall_handler(_prio: u32) {}

/// C(0Ah) ChangeClearRCnt(t, flag): returns the old flag.
pub extern "C" fn change_clear_rcnt(t: u32, flag: u32) -> u32 {
    if t > 3 { return 0; }
    let old = k().clear_rcnt[t as usize];
    k().clear_rcnt[t as usize] = flag;
    old
}
/// C(0Dh) SetIrqAutoAck(irq, flag)
pub extern "C" fn set_irq_auto_ack(irq: u32, flag: u32) -> u32 {
    if irq > 10 { return 0; }
    let kk = k();
    let old = (kk.auto_ack >> irq) & 1;
    if flag != 0 { kk.auto_ack |= 1 << irq; } else { kk.auto_ack &= !(1 << irq); }
    old
}

// ======================================================================================
// Events
// ======================================================================================

fn event(handle: u32) -> Option<&'static mut EvCb> {
    let kk = k();
    let i = handle & 0xffff;
    if handle >> 24 != 0xf1 || i >= kk.n_evcb { return None; }
    unsafe { Some(&mut *kk.evcb.add(i as usize)) }
}

/// B(08h) OpenEvent(class, spec, mode, func): returns a handle (F1000000h + n) or -1.
pub extern "C" fn open_event(class: u32, spec: u32, mode: u32, func: u32) -> u32 {
    let i = get_free_evcb_slot();
    if i == u32::MAX { return u32::MAX; }
    let e = unsafe { &mut *k().evcb.add(i as usize) };
    e.class = class;
    e.spec = spec;
    e.mode = mode;
    e.func = func;
    e.status = EV_DISABLED;
    0xf100_0000 | i
}

/// B(09h) CloseEvent(event)
pub extern "C" fn close_event(h: u32) -> u32 {
    match event(h) { Some(e) => { e.status = EV_FREE; 1 } None => 0 }
}

/// B(0Ah) WaitEvent(event): wait until it's delivered, then re-arm it. 0 if it's switched off.
pub extern "C" fn wait_event(h: u32) -> u32 {
    let Some(e) = event(h) else { return 0 };
    let status = &mut e.status as *mut u32;
    loop {
        let s = unsafe { status.read_volatile() };
        if s == EV_READY { unsafe { status.write_volatile(EV_ENABLED) }; return 1; }
        if s != EV_ENABLED { return 0; }
    }
}

/// B(0Bh) TestEvent(event): 1 if it was delivered (and re-arm it), else 0.
pub extern "C" fn test_event(h: u32) -> u32 {
    let Some(e) = event(h) else { return 0 };
    if e.status == EV_READY { e.status = EV_ENABLED; 1 } else { 0 }
}

/// B(0Ch) EnableEvent(event)
pub extern "C" fn enable_event(h: u32) -> u32 {
    match event(h) { Some(e) => { if e.status != EV_FREE { e.status = EV_ENABLED; } 1 } None => 0 }
}

/// B(0Dh) DisableEvent(event)
pub extern "C" fn disable_event(h: u32) -> u32 {
    match event(h) { Some(e) => { if e.status != EV_FREE { e.status = EV_DISABLED; } 1 } None => 0 }
}

/// B(07h) DeliverEvent(class, spec): wake up every enabled event that matches.
pub extern "C" fn deliver_event(class: u32, spec: u32) {
    let kk = k();
    for i in 0..kk.n_evcb {
        let e = unsafe { &mut *kk.evcb.add(i as usize) };
        if e.status != EV_ENABLED || e.class != class || e.spec != spec { continue; }
        if e.mode == EV_MODE_CALLBACK {
            if e.func != 0 { call0(e.func); }
        } else {
            e.status = EV_READY;
        }
    }
}

/// B(20h) UnDeliverEvent(class, spec): take back a delivered event.
pub extern "C" fn undeliver_event(class: u32, spec: u32) {
    let kk = k();
    for i in 0..kk.n_evcb {
        let e = unsafe { &mut *kk.evcb.add(i as usize) };
        if e.status == EV_READY && e.class == class && e.spec == spec && e.mode != EV_MODE_CALLBACK {
            e.status = EV_ENABLED;
        }
    }
}

/// C(04h) get_free_EvCB_slot()
pub extern "C" fn get_free_evcb_slot() -> u32 {
    let kk = k();
    for i in 0..kk.n_evcb {
        if unsafe { (*kk.evcb.add(i as usize)).status } == EV_FREE { return i; }
    }
    u32::MAX
}

// ======================================================================================
// Threads
// ======================================================================================

/// C(05h) get_free_TCB_slot()
pub extern "C" fn get_free_tcb_slot() -> u32 {
    let kk = k();
    for i in 0..kk.n_tcb {
        if unsafe { (*kk.tcb.add(i as usize)).status } == TCB_FREE { return i; }
    }
    u32::MAX
}

/// B(0Eh) OpenThread(pc, sp, gp): returns a handle (FF000000h + n) or -1.
pub extern "C" fn open_thread(pc: u32, sp: u32, gp: u32) -> u32 {
    let i = get_free_tcb_slot();
    if i == u32::MAX { return u32::MAX; }
    let t = unsafe { &mut *k().tcb.add(i as usize) };
    t.status = TCB_USED;
    t.regs = [0; 32];
    t.regs[28] = gp;
    t.regs[29] = sp;
    t.regs[30] = sp;
    t.epc = pc;
    // it starts with interrupts on, and the GTE usable like the thread that made it
    let sr = unsafe { asm::get_sr() };
    t.sr = (sr & 0xf000_0000) | 0x404;
    t.cause = 0;
    0xff00_0000 | i
}

/// B(0Fh) CloseThread(handle)
pub extern "C" fn close_thread(h: u32) -> u32 {
    let kk = k();
    let i = h & 0xffff;
    if i >= kk.n_tcb { return 0; }
    unsafe { (*kk.tcb.add(i as usize)).status = TCB_FREE; }
    1
}

/// B(10h) ChangeThread(handle): run another thread. Returns 1 when we get switched back.
pub extern "C" fn change_thread(h: u32) -> u32 {
    let kk = k();
    let i = h & 0xffff;
    if i >= kk.n_tcb { return u32::MAX; }
    let t = unsafe { kk.tcb.add(i as usize) };
    if unsafe { (*t).status } != TCB_USED { return u32::MAX; }
    unsafe { asm::sys_call(3, t as u32) };
    1
}

/// A small table of what each B0 function number does, for the log of unknown calls.
#[unsafe(no_mangle)]
pub extern "C" fn unimplemented(table: u32, n: u32, ra: u32) -> u32 {
    kprintf!("PSXP BIOS: %X(%02Xh) isn't built yet (called from %08x)\n", table >> 4, n, ra);
    0
}
