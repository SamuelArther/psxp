//! Power-on: set up the hardware and the kernel, print the boot log, show the PSXP
//! boot screens, then load the game from the disc (or wait for one).

use crate::hw::*;
use crate::{bootscreen, cdrom, exec, fs, gpu, kernel, kprintf, sio, tables, timers};

unsafe extern "C" { fn _reset(); }

/// The emulator's "skip the boot screen" note (in RAM the kernel doesn't use yet).
const FAST_BOOT: u32 = 0x8000_fff0;

/// Where Rust starts (asm.rs jumps here after copying the kernel into RAM).
#[unsafe(no_mangle)]
pub extern "C" fn kmain() -> ! {
    // PSXP (the emulator) leaves "FAST" here when it's about to drop a test program in:
    // then there's no boot screen to wait through.
    let fast = r32(FAST_BOOT) == 0x5453_4146;
    w32(FAST_BOOT, 0);

    // ---- quiet hardware: no interrupts, no DMA, timers stopped ----
    w32(I_MASK, 0);
    w32(I_STAT, 0);
    w32(DPCR, 0x0765_4321);
    w32(DICR, 0);
    timers::reset_all();

    // ---- the kernel: function tables, the doors at 0x80/0xA0/0xB0/0xC0, threads, events ----
    tables::install();
    kernel::install_doors();
    fs::init();
    kernel::setup_threads_and_events(0x10, 4, 0x801f_ff00);
    kernel::enqueue_timer_and_vblank(1);
    kernel::init_def_int(3);
    sio::init();

    // ---- the boot log (on the TTY) ----
    kprintf!("PSXperience (PSXP) Native Kernel Ver.1.0\n");
    kprintf!("(c) fROM0, Samuel Arther 2026\n");
    kprintf!("PSXP kernel: setting up\n\n");

    let prid = unsafe { crate::asm::get_prid() };
    kprintf!("CPU      : MIPS R3000A (PRId 0x%08x) | RAM: %d KB\n", prid, ram_kb());

    let gpu_ok = { gpu::init(); gpu::status() & (1 << 26) != 0 };
    let spu_ok = spu_init();
    let pal = gpu::status() & (1 << 20) != 0;
    let (crc, crc_ok) = rom_crc();
    kprintf!("Video    : %s | ROM CRC32: 0x%08X%s\n",
        if pal { b"PAL (50Hz)\0".as_ptr() } else { b"NTSC (60Hz)\0".as_ptr() } as u32,
        crc, if crc_ok { b"\0".as_ptr() } else { b" (doesn't match!)\0".as_ptr() } as u32);
    kprintf!("Vectors  : 0x%08X (Reset), 0x%08X (Syscall/Exception)\n", _reset as usize as u32, 0x8000_0080u32);
    print_config(true);

    let cd_ok = cdrom::init();
    let disc = cd_ok && cdrom::check_disc();
    let d = cdrom::drive();
    let state: &[u8] = if !cd_ok { b"No Drive\0" } else if disc { b"Ready\0" } else if d.stat & 0x10 != 0 { b"Lid Open\0" } else { b"No Disc\0" };
    if d.version_ok {
        kprintf!("CD-ROM   : Mechacon Ver. %02x/%02x/%02x %02x (%s)\n", d.version[0], d.version[1], d.version[2], d.version[3], state.as_ptr());
    } else {
        kprintf!("CD-ROM   : no answer from the drive (%s)\n", state.as_ptr());
    }
    kprintf!("GPU/SPU  : %s\n", if gpu_ok && spu_ok { b"Reset OK\0".as_ptr() } else if gpu_ok { b"GPU OK, SPU not answering\0".as_ptr() } else { b"GPU not answering\0".as_ptr() });

    // the boot screen (and screen 2 when there's a game in)
    if !fast {
        bootscreen::screen1();
        if disc && is_game_disc() { bootscreen::screen2(); }
        bootscreen::quiet();
    }

    kprintf!("\nPSXP: loading the disc\n");
    kprintf!("(c) fROM0, Samuel Arther 2026\n");
    if disc { boot_disc(); }
    kprintf!("Disc Vol : (no disc)\n");
    go_to_shell()
}

fn print_config(with_addresses: bool) {
    let k = kernel::k();
    if with_addresses {
        kprintf!("Config   : EvCB 0x%02x @ 0x%08x | TCB 0x%02x @ 0x%08x\n", k.n_evcb, k.evcb as u32, k.n_tcb, k.tcb as u32);
    } else {
        kprintf!("Config   : EvCB 0x%02x | TCB 0x%02x\n", k.n_evcb, k.n_tcb);
    }
}

/// Load SYSTEM.CNF and the game's program from the disc, and start it.
fn boot_disc() {
    let d = cdrom::drive();
    kprintf!("Disc Vol : %s\n", d.volume.as_ptr());
    let mut cnf = exec::SystemCnf { boot: [0; 128], tcb: 4, event: 0x10, stack: 0x801f_ff00 };
    let default_boot = b"cdrom:PSX.EXE;1";
    cnf.boot[..default_boot.len()].copy_from_slice(default_boot);

    static mut CNF_TEXT: [u8; 2049] = [0; 2049];
    let text = unsafe { &mut *core::ptr::addr_of_mut!(CNF_TEXT) };
    let fd = fs::open(b"cdrom:SYSTEM.CNF;1\0".as_ptr() as u32, 1);
    if fd >= 0 {
        let n = fs::read(fd as u32, text.as_mut_ptr() as u32, 2048).max(0) as usize;
        fs::close(fd as u32);
        text[n] = 0;
        exec::parse_system_cnf(&text[..n], &mut cnf);
        kprintf!("Setup    : cdrom:SYSTEM.CNF;1\n");
    } else {
        kprintf!("Setup    : no SYSTEM.CNF, using cdrom:PSX.EXE;1\n");
    }
    kprintf!("TCB      : %08x\n", cnf.tcb);
    kprintf!("EVENT    : %08x\n", cnf.event);
    kprintf!("STACK    : %08x\n", cnf.stack);
    kprintf!("BOOT     : %s\n", cnf.boot.as_ptr());

    // rebuild the kernel with the sizes the game asked for
    kernel::set_conf(cnf.event, cnf.tcb, cnf.stack);
    kprintf!("PSXP kernel: set up again for the game\n\n");
    print_config(false);

    let mut h = exec::ExecHeader::default();
    if exec::load_exe_file(cnf.boot.as_ptr() as u32, &mut h) == 0 {
        kprintf!("PSXP: couldn't load %s\n", cnf.boot.as_ptr());
        return;
    }
    kprintf!("Header   : PC0(%08x) GP0(%08x) T_ADDR(%08x) T_SIZE(%08x)\n", h.pc0, h.gp0, h.t_addr, h.t_size);
    if h.s_addr == 0 { h.s_addr = cnf.stack; h.s_size = 0; }
    kprintf!("Handoff  : %08x %08x\n", h.pc0, h.s_addr.wrapping_add(h.s_size));
    kprintf!("PSXP: starting the game\n");
    hand_over();
    exec::do_execute(&mut h, 1, 0);
}

/// Leave the hardware the way a game expects to find it.
fn hand_over() {
    w32(I_MASK, 0);
    w32(I_STAT, 0);
    // interrupts off (the game switches them on with ExitCriticalSection), GTE usable
    unsafe { crate::asm::set_sr(0x4000_0400); }
}

/// No disc: the "shell". Like a real PS1 the shell lives at 0x80030000 (and PSXP's
/// test runner drops homebrew programs in there).
fn go_to_shell() -> ! {
    let target = shell_main as usize as u32;
    let hi = (target >> 16) + ((target >> 15) & 1);
    let stub = [0x3c08_0000 | hi, 0x2508_0000 | (target & 0xffff), 0x0100_0008, 0];
    for (i, w) in stub.iter().enumerate() { w32(0x8003_0000 + i as u32 * 4, *w); }
    crate::libc::flush_cache();
    w32(I_MASK, 0);
    w32(I_STAT, 0);
    unsafe {
        crate::asm::set_sr(0); // (programs started from the shell find SR = 0)
        crate::asm::enter_program(0x8003_0000, 0, 0x801f_fde0, 0)
    }
}

extern "C" fn shell_main() -> ! {
    // the screen is black after the boot screen's fade-out: look for a disc every 2 seconds
    let mut frame = 0u32;
    loop {
        wait_vblank_polled();
        frame += 1;
        if frame % 120 == 0 && cdrom::check_disc() {
            if is_game_disc() { bootscreen::screen2(); bootscreen::quiet(); }
            kprintf!("\nPSXP: loading the disc\n");
            boot_disc();
        }
    }
}

/// Is it a PlayStation game disc (one we can start)?
fn is_game_disc() -> bool {
    cdrom::find(b"SYSTEM.CNF;1").is_some() || cdrom::find(b"PSX.EXE;1").is_some()
}

/// How much RAM is there? Write to the end of 2 MB and to where a 2 MB mirror would be.
fn ram_kb() -> u32 {
    let a = 0xa01f_fff0;
    let b = 0xa03f_fff0;
    let (old_a, old_b) = (r32(a), r32(b));
    w32(a, 0x5053_5850); // "PSXP"
    w32(b, 0x1234_5678);
    let mirrored = r32(a) == 0x1234_5678;
    w32(b, old_b);
    w32(a, old_a);
    if mirrored { 2048 } else { 8192 }
}

/// CRC32 of the whole ROM (with the 4 bytes where the answer is stored counted as 0),
/// and whether it matches the answer stored at the very end of the ROM when it was built.
fn rom_crc() -> (u32, bool) {
    const fn table() -> [u32; 256] {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 { c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 }; k += 1; }
            t[i] = c;
            i += 1;
        }
        t
    }
    static TABLE: [u32; 256] = table();
    let mut crc = 0xffff_ffffu32;
    for a in (0xbfc0_0000u32..0xbfc8_0000).step_by(4) {
        let w = if a == 0xbfc7_fffc { 0 } else { r32(a) };
        for k in 0..4 { crc = TABLE[((crc ^ (w >> (8 * k))) & 0xff) as usize] ^ (crc >> 8); }
    }
    let crc = !crc;
    (crc, crc == r32(0xbfc7_fffc))
}

/// Silence the sound chip and switch it on.
fn spu_init() -> bool {
    w16(SPU_CTRL, 0);
    let mut n = 0;
    while r16(SPU_STAT) & 0x3f != 0 && n < 100_000 { n += 1; }
    w16(SPU_MAIN_VOL_L, 0);
    w16(SPU_MAIN_VOL_R, 0);
    w16(SPU_REVERB_VOL_L, 0);
    w16(SPU_REVERB_VOL_R, 0);
    w16(SPU_KEY_OFF, 0xffff);
    w16(SPU_KEY_OFF + 2, 0x00ff);
    for r in [0x1f80_1d90u32, 0x1f80_1d92, 0x1f80_1d94, 0x1f80_1d96, 0x1f80_1d98, 0x1f80_1d9a] { w16(r, 0); }
    for v in 0..24 { w16(0x1f80_1c00 + v * 16, 0); w16(0x1f80_1c02 + v * 16, 0); }
    w16(SPU_CD_VOL_L, 0x7fff);
    w16(SPU_CD_VOL_R, 0x7fff);
    w16(SPU_CTRL, 0xc001); // on, not muted, CD audio in
    w16(SPU_MAIN_VOL_L, 0x3fff);
    w16(SPU_MAIN_VOL_R, 0x3fff);
    r16(SPU_CTRL) == 0xc001
}
