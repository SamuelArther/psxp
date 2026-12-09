//! The A0, B0 and C0 function tables: which function number does what.
//! The numbers are the documented PS1 BIOS ones, so games find what they expect.

use crate::asm;
use crate::{card, cdrom, exec, fs, gpu, kernel, libc, sio};

pub const A0_TABLE: u32 = 0x8000_0200;
#[unsafe(no_mangle)]
pub static mut B0_TABLE: [u32; 0x60] = [0; 0x60];
#[unsafe(no_mangle)]
pub static mut C0_TABLE: [u32; 0x20] = [0; 0x20];

/// A function that does nothing and returns 0 (several numbers are documented that way).
extern "C" fn ret0() -> u32 { 0 }
/// A function that does nothing and says OK.
extern "C" fn ret1() -> u32 { 1 }
/// B(11h) etc: "jump to 0" - here, restart the BIOS.
extern "C" fn restart() -> ! { unsafe { core::arch::asm!("lui $t0, 0xbfc0", "jr $t0", "nop", options(noreturn)) } }
/// A(A0h) WarmBoot
extern "C" fn warm_boot() -> ! { restart() }
/// A(40h) SystemErrorUnresolvedException, A(A1h) SystemErrorBootOrDiskFailure, B(1Ah) SystemError
extern "C" fn system_error(a: u32, b: u32) -> ! {
    crate::kprintf!("\nPSXP BIOS: system error (%x, %x)\n", a, b);
    libc::system_halt()
}
/// B(56h) GetC0Table / B(57h) GetB0Table
extern "C" fn get_c0_table() -> u32 { core::ptr::addr_of!(C0_TABLE) as u32 }
extern "C" fn get_b0_table() -> u32 { core::ptr::addr_of!(B0_TABLE) as u32 }
/// A(9Fh) SetMemSize(megabytes)
extern "C" fn set_mem_size(mb: u32) -> u32 {
    match mb {
        2 => { crate::hw::w32(0x1f80_1060, 0xb88); unsafe { MEM_SIZE = 2 }; 1 }
        8 => { crate::hw::w32(0x1f80_1060, 0x888); unsafe { MEM_SIZE = 8 }; 1 }
        _ => 0,
    }
}
static mut MEM_SIZE: u32 = 2;
/// A(B4h) GetSystemInfo(index)
extern "C" fn get_system_info(i: u32) -> u32 {
    match i {
        0 => 0x2026_1208,
        2 => b"PSXperience (PSXP) Native Kernel Ver.1.0\0".as_ptr() as u32,
        5 => (unsafe { MEM_SIZE }) * 1024,
        _ => 0,
    }
}

macro_rules! f { ($e:expr) => { $e as *const () as usize as u32 }; }

pub fn install() {
    let a0 = A0_TABLE as *mut u32;
    let b0 = unsafe { &mut *core::ptr::addr_of_mut!(B0_TABLE) };
    let c0 = unsafe { &mut *core::ptr::addr_of_mut!(C0_TABLE) };
    let ua = f!(asm::unimpl_a0);
    let ub = f!(asm::unimpl_b0);
    let uc = f!(asm::unimpl_c0);
    for i in 0..0xc0 { unsafe { a0.add(i).write_volatile(ua) } }
    for e in b0.iter_mut() { *e = ub; }
    for e in c0.iter_mut() { *e = uc; }
    let mut a = |n: usize, v: u32| unsafe { a0.add(n).write_volatile(v) };

    // ---- A0: files ----
    a(0x00, f!(fs::open)); a(0x01, f!(fs::seek)); a(0x02, f!(fs::read)); a(0x03, f!(fs::write));
    a(0x04, f!(fs::close)); a(0x05, f!(fs::ioctl)); a(0x06, f!(libc::exit)); a(0x07, f!(fs::get_device_flag));
    a(0x08, f!(fs::getc)); a(0x09, f!(fs::putc));
    // ---- A0: C library ----
    a(0x0a, f!(libc::todigit)); a(0x0c, f!(libc::strtoul)); a(0x0d, f!(libc::strtol));
    a(0x0e, f!(libc::abs)); a(0x0f, f!(libc::abs)); a(0x10, f!(libc::atoi)); a(0x11, f!(libc::atoi));
    a(0x12, f!(libc::atob)); a(0x13, f!(asm::save_state)); a(0x14, f!(asm::restore_state));
    a(0x15, f!(libc::strcat)); a(0x16, f!(libc::strncat)); a(0x17, f!(libc::strcmp)); a(0x18, f!(libc::strncmp));
    a(0x19, f!(libc::strcpy)); a(0x1a, f!(libc::strncpy)); a(0x1b, f!(libc::strlen)); a(0x1c, f!(libc::strchr));
    a(0x1d, f!(libc::strrchr)); a(0x1e, f!(libc::strchr)); a(0x1f, f!(libc::strrchr)); a(0x20, f!(libc::strpbrk));
    a(0x21, f!(libc::strspn)); a(0x22, f!(libc::strcspn)); a(0x23, f!(libc::strtok)); a(0x24, f!(libc::strstr));
    a(0x25, f!(libc::toupper)); a(0x26, f!(libc::tolower)); a(0x27, f!(libc::bcopy)); a(0x28, f!(libc::bzero));
    a(0x29, f!(libc::bcmp)); a(0x2a, f!(libc::memcpy)); a(0x2b, f!(libc::memset)); a(0x2c, f!(libc::memmove));
    a(0x2d, f!(libc::memcmp)); a(0x2e, f!(libc::memchr)); a(0x2f, f!(libc::rand)); a(0x30, f!(libc::srand));
    a(0x31, f!(libc::qsort)); a(0x33, f!(libc::malloc)); a(0x34, f!(libc::free)); a(0x35, f!(libc::lsearch));
    a(0x36, f!(libc::bsearch)); a(0x37, f!(libc::calloc)); a(0x38, f!(libc::realloc)); a(0x39, f!(libc::init_heap));
    a(0x3a, f!(libc::exit)); a(0x3b, f!(libc::getchar)); a(0x3c, f!(libc::putchar)); a(0x3d, f!(libc::gets));
    a(0x3e, f!(libc::puts)); a(0x3f, f!(asm::printf_entry));
    // ---- A0: programs, cache, GPU ----
    a(0x40, f!(kernel::unresolved_exception)); a(0x41, f!(exec::load_exe_header)); a(0x42, f!(exec::load_exe_file));
    a(0x43, f!(exec::do_execute)); a(0x44, f!(libc::flush_cache_entry)); a(0x45, f!(ret0));
    a(0x46, f!(gpu::gpu_dw)); a(0x47, f!(gpu::gpu_send_dma)); a(0x48, f!(gpu::send_gp1)); a(0x49, f!(gpu::gpu_cw));
    a(0x4a, f!(gpu::gpu_cwp)); a(0x4b, f!(gpu::send_gpu_linked_list)); a(0x4c, f!(gpu::gpu_abort_dma));
    a(0x4d, f!(gpu::get_gpu_status)); a(0x4e, f!(gpu::gpu_sync)); a(0x51, f!(exec::load_and_execute));
    // ---- A0: CD-ROM and memory card setup ----
    a(0x54, f!(cdrom::cd_init)); a(0x55, f!(card::bu_init)); a(0x56, f!(cdrom::cd_remove));
    for n in 0x57..=0x5a { a(n, f!(ret0)); }
    for n in 0x5b..=0x6f { a(n, f!(ret0)); } // device driver internals (our devices are built in)
    a(0x70, f!(card::bu_init)); a(0x71, f!(cdrom::cd_init)); a(0x72, f!(cdrom::cd_remove));
    for n in 0x73..=0x77 { a(n, f!(ret0)); }
    a(0x78, f!(cdrom::cd_async_seek_l)); for n in 0x79..=0x7b { a(n, f!(ret0)); }
    a(0x7c, f!(cdrom::cd_async_get_status)); a(0x7d, f!(ret0)); a(0x7e, f!(cdrom::cd_async_read_sector));
    a(0x7f, f!(ret0)); a(0x80, f!(ret0)); a(0x81, f!(cdrom::cd_async_set_mode));
    for n in 0x82..=0x9b { a(n, f!(ret0)); } // CD interrupt internals, device installers
    a(0x9c, f!(kernel::set_conf)); a(0x9d, f!(kernel::get_conf)); a(0x9e, f!(ret0)); a(0x9f, f!(set_mem_size));
    a(0xa0, f!(warm_boot)); a(0xa1, f!(system_error)); a(0xa2, f!(ret0)); a(0xa3, f!(ret0));
    a(0xa4, f!(cdrom::cd_get_lbn)); a(0xa5, f!(cdrom::cd_read_sector)); a(0xa6, f!(cdrom::cd_get_status));
    for n in 0xa7..=0xaa { a(n, f!(ret0)); }
    a(0xab, f!(card::card_info)); a(0xac, f!(card::card_load)); a(0xad, f!(card::card_auto)); a(0xae, f!(ret0));
    a(0xaf, f!(card::card_write_test)); a(0xb0, f!(ret0)); a(0xb1, f!(ret0)); a(0xb2, f!(ret0)); a(0xb3, f!(ret0));
    a(0xb4, f!(get_system_info));

    // ---- B0 ----
    let b = b0;
    b[0x00] = f!(kernel::alloc_kernel_memory); b[0x01] = f!(kernel::free_kernel_memory);
    b[0x02] = f!(crate::timers::init_timer); b[0x03] = f!(crate::timers::get_timer);
    b[0x04] = f!(crate::timers::enable_timer_irq); b[0x05] = f!(crate::timers::disable_timer_irq);
    b[0x06] = f!(crate::timers::restart_timer);
    b[0x07] = f!(kernel::deliver_event); b[0x08] = f!(kernel::open_event); b[0x09] = f!(kernel::close_event);
    b[0x0a] = f!(kernel::wait_event); b[0x0b] = f!(kernel::test_event); b[0x0c] = f!(kernel::enable_event);
    b[0x0d] = f!(kernel::disable_event); b[0x0e] = f!(kernel::open_thread); b[0x0f] = f!(kernel::close_thread);
    b[0x10] = f!(kernel::change_thread); b[0x11] = f!(restart);
    b[0x12] = f!(sio::init_pad); b[0x13] = f!(sio::start_pad); b[0x14] = f!(sio::stop_pad);
    b[0x15] = f!(sio::outdated_pad_init_and_start); b[0x16] = f!(sio::outdated_pad_get_buttons);
    b[0x17] = f!(asm::ret_from_exc); b[0x18] = f!(kernel::set_default_exit); b[0x19] = f!(kernel::set_custom_exit);
    for n in 0x1a..=0x1f { b[n] = f!(system_error); }
    b[0x20] = f!(kernel::undeliver_event);
    for n in 0x21..=0x23 { b[n] = f!(system_error); }
    for n in 0x24..=0x31 { b[n] = f!(restart); }
    b[0x32] = f!(fs::open); b[0x33] = f!(fs::seek); b[0x34] = f!(fs::read); b[0x35] = f!(fs::write);
    b[0x36] = f!(fs::close); b[0x37] = f!(fs::ioctl); b[0x38] = f!(libc::exit); b[0x39] = f!(fs::get_device_flag);
    b[0x3a] = f!(fs::getc); b[0x3b] = f!(fs::putc); b[0x3c] = f!(libc::getchar); b[0x3d] = f!(libc::putchar);
    b[0x3e] = f!(libc::gets); b[0x3f] = f!(libc::puts); b[0x40] = f!(fs::chdir); b[0x41] = f!(fs::format);
    b[0x42] = f!(fs::firstfile); b[0x43] = f!(fs::nextfile); b[0x44] = f!(fs::rename); b[0x45] = f!(fs::delete);
    b[0x46] = f!(fs::undelete); b[0x47] = f!(fs::device_ok); b[0x48] = f!(fs::device_ok); b[0x49] = f!(fs::device_ok);
    b[0x4a] = f!(card::init_card); b[0x4b] = f!(card::start_card); b[0x4c] = f!(card::stop_card);
    b[0x4d] = f!(card::card_info_subfunc); b[0x4e] = f!(card::write_card_sector); b[0x4f] = f!(card::read_card_sector);
    b[0x50] = f!(card::allow_new_card); b[0x51] = f!(ret0); b[0x52] = f!(system_error); b[0x53] = f!(ret0);
    b[0x54] = f!(fs::get_last_error); b[0x55] = f!(fs::get_last_file_error); b[0x56] = f!(get_c0_table);
    b[0x57] = f!(get_b0_table); b[0x58] = f!(card::get_bu_callback_port); b[0x59] = f!(fs::testdevice);
    b[0x5a] = f!(system_error); b[0x5b] = f!(sio::change_clear_pad); b[0x5c] = f!(card::get_card_status);
    b[0x5d] = f!(card::wait_card_status);

    // ---- C0 ----
    let c = c0;
    c[0x00] = f!(kernel::enqueue_timer_and_vblank); c[0x01] = f!(kernel::enqueue_syscall_handler);
    c[0x02] = f!(kernel::sys_enq_int_rp); c[0x03] = f!(kernel::sys_deq_int_rp);
    c[0x04] = f!(kernel::get_free_evcb_slot); c[0x05] = f!(kernel::get_free_tcb_slot);
    c[0x06] = f!(asm::exc_entry); c[0x07] = f!(kernel::install_exception_handlers);
    c[0x08] = f!(kernel::sys_init_memory); c[0x09] = f!(ret0); c[0x0a] = f!(kernel::change_clear_rcnt);
    c[0x0b] = f!(system_error); c[0x0c] = f!(kernel::init_def_int); c[0x0d] = f!(kernel::set_irq_auto_ack);
    for n in 0x0e..=0x11 { c[n] = f!(ret0); }
    c[0x12] = f!(ret1); c[0x13] = f!(ret1); c[0x14] = f!(ret0);
    for n in 0x15..=0x19 { c[n] = f!(ret0); } // serial console internals
    c[0x1a] = f!(card::set_card_find_mode); c[0x1b] = f!(ret0); c[0x1c] = f!(ret0);
    c[0x1d] = f!(card::get_card_find_mode);
}
