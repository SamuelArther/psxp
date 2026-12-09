//! Running programs: SYSTEM.CNF, PS-EXE files, LoadExeFile / DoExecute / LoadAndExecute.
//!
//! A PS-EXE file starts with a 2 KB header ("PS-X EXE", where to load it, where it
//! starts, ...), followed by the program itself.

use crate::fs;

/// The part of the PS-EXE header that games and the BIOS pass around (header + 0x10).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ExecHeader {
    pub pc0: u32,
    pub gp0: u32,
    pub t_addr: u32,
    pub t_size: u32,
    pub d_addr: u32,
    pub d_size: u32,
    pub b_addr: u32,
    pub b_size: u32,
    pub s_addr: u32,
    pub s_size: u32,
    pub sp: u32,
    pub fp: u32,
    pub gp: u32,
    pub ret: u32,
    pub base: u32,
}

static mut HEADER_BUF: [u32; 0x200] = [0; 0x200];

/// A(41h) LoadExeHeader(filename, headerbuf): 1 = OK, 0 = failed
pub extern "C" fn load_exe_header(name: u32, hdr: *mut ExecHeader) -> u32 {
    let fd = fs::open(name, 1);
    if fd < 0 { return 0; }
    let ok = read_header(fd as u32, hdr);
    fs::close(fd as u32);
    ok as u32
}

fn read_header(fd: u32, hdr: *mut ExecHeader) -> bool {
    let buf = core::ptr::addr_of_mut!(HEADER_BUF) as u32;
    if fs::read(fd, buf, 0x800) != 0x800 { return false; }
    let b = unsafe { core::slice::from_raw_parts(buf as *const u8, 0x800) };
    if &b[0..8] != b"PS-X EXE" { return false; }
    if !hdr.is_null() { crate::libc::copy(hdr as u32, buf + 0x10, 0x3c); }
    true
}

/// A(42h) LoadExeFile(filename, headerbuf): load the whole program into RAM.
pub extern "C" fn load_exe_file(name: u32, hdr: *mut ExecHeader) -> u32 {
    let fd = fs::open(name, 1);
    if fd < 0 { return 0; }
    let mut h = ExecHeader::default();
    let mut ok = read_header(fd as u32, &mut h);
    if ok {
        ok = fs::read(fd as u32, h.t_addr, h.t_size) == h.t_size as i32;
        if !hdr.is_null() { unsafe { *hdr = h; } }
    }
    fs::close(fd as u32);
    crate::libc::flush_cache();
    ok as u32
}

/// A(43h) DoExecute(headerbuf, param1, param2): clear the program's zeroed memory,
/// set its stack, and jump to it.
pub extern "C" fn do_execute(hdr: *mut ExecHeader, a0: u32, _a1: u32) -> u32 {
    let h = unsafe { &mut *hdr };
    if h.b_addr != 0 && h.b_size != 0 { crate::libc::zero(h.b_addr, h.b_size); }
    let sp = if h.s_addr != 0 { h.s_addr.wrapping_add(h.s_size) } else { crate::kernel::k().stack_top };
    unsafe { crate::asm::enter_program(h.pc0, h.gp0, sp, a0) }
}

/// A(51h) LoadAndExecute(filename, stackbase, stackoffset)
pub extern "C" fn load_and_execute(name: u32, stack: u32, offset: u32) -> u32 {
    let mut h = ExecHeader::default();
    if load_exe_file(name, &mut h) == 0 { return 0; }
    h.s_addr = stack;
    h.s_size = offset;
    unsafe { crate::asm::sys_call(1, 0); } // EnterCriticalSection
    do_execute(&mut h, 1, 0)
}

/// What the program finished with, if it ever returns to us.
#[unsafe(no_mangle)]
pub extern "C" fn program_done(v0: u32) -> ! { crate::libc::exit(v0) }

// ======================================================================================
// SYSTEM.CNF
// ======================================================================================

pub struct SystemCnf {
    pub boot: [u8; 128],
    pub tcb: u32,
    pub event: u32,
    pub stack: u32,
}

/// Read "KEY = value" lines. Numbers are hexadecimal.
pub fn parse_system_cnf(text: &[u8], cnf: &mut SystemCnf) {
    for line in text.split(|&c| c == b'\n' || c == b'\r') {
        let Some(eq) = line.iter().position(|&c| c == b'=') else { continue };
        let key = trim(&line[..eq]);
        let val = trim(&line[eq + 1..]);
        // the value ends at the first space or tab (anything after is a program argument)
        let val = &val[..val.iter().position(|&c| c == b' ' || c == b'\t').unwrap_or(val.len())];
        if key.eq_ignore_ascii_case(b"BOOT") {
            let n = val.len().min(127);
            cnf.boot = [0; 128];
            cnf.boot[..n].copy_from_slice(&val[..n]);
        } else if key.eq_ignore_ascii_case(b"TCB") {
            cnf.tcb = hex(val);
        } else if key.eq_ignore_ascii_case(b"EVENT") {
            cnf.event = hex(val);
        } else if key.eq_ignore_ascii_case(b"STACK") {
            cnf.stack = hex(val);
        }
    }
}

fn trim(s: &[u8]) -> &[u8] {
    let a = s.iter().position(|&c| c != b' ' && c != b'\t').unwrap_or(s.len());
    let b = s.iter().rposition(|&c| c != b' ' && c != b'\t').map(|p| p + 1).unwrap_or(a);
    &s[a..b.max(a)]
}

fn hex(s: &[u8]) -> u32 {
    let mut v = 0u32;
    for &c in s {
        let d = match c { b'0'..=b'9' => c - b'0', b'a'..=b'f' => c - b'a' + 10, b'A'..=b'F' => c - b'A' + 10, _ => break };
        v = v.wrapping_mul(16).wrapping_add(d as u32);
    }
    v
}
