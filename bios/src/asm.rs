//! The few bits of the BIOS that have to be written in raw MIPS assembly:
//! power-on, the exception handler's "save everything / restore everything",
//! the A0/B0/C0 doors games call through, and syscalls.
//!
//! Everything else is plain Rust.

use core::arch::global_asm;

// ------------------------------------------------------------------------------------
// Power-on. The CPU starts running at 0xBFC00000, the first byte of the ROM.
// ------------------------------------------------------------------------------------
global_asm!(
    r#"
    .set noreorder
    .set noat
    .section .reset, "ax"
    .globl _reset
_reset:
    # First set the BIOS ROM's own speed/size (memory control 0x1F801010 = 0x0013243F),
    # then jump to the rest of the start-up code after the ROM's ID card below.
    lui   $t0, 0x0013
    ori   $t0, $t0, 0x243f
    lui   $t1, 0x1f80
    sw    $t0, 0x1010($t1)
    la    $t0, reset_main
    jr    $t0
    nop

    # The ROM's ID card (0xBFC00100): date (BCD) and name, like a real BIOS has.
    .org 0x100
    .word 0x20261208
    .org 0x108
    .asciz "PSXperience (PSXP) Native Kernel Ver.1.0 - original clean-room BIOS"

    # Exceptions while BEV is on (only possible during early boot): stop here.
    .org 0x180
5:  b     5b
    nop

reset_main:
    # 1. Memory control: tell the chips how fast each part of the address space is
    #    (these are the usual values documented for the PS1).
    lui   $t0, 0x1f80
    li    $t1, 0x0013243f
    sw    $t1, 0x1010($t0)       # BIOS ROM speed/size
    li    $t1, 0x1f000000
    sw    $t1, 0x1000($t0)       # expansion 1 address
    li    $t1, 0x1f802000
    sw    $t1, 0x1004($t0)       # expansion 2 address
    li    $t1, 0x0013243f
    sw    $t1, 0x1008($t0)       # expansion 1 speed/size
    li    $t1, 0x00003022
    sw    $t1, 0x100c($t0)       # expansion 3 speed/size
    li    $t1, 0x200931e1
    sw    $t1, 0x1014($t0)       # sound chip speed
    li    $t1, 0x00020843
    sw    $t1, 0x1018($t0)       # CD-ROM speed
    li    $t1, 0x00070777
    sw    $t1, 0x101c($t0)       # expansion 2 speed/size
    li    $t1, 0x00031125
    sw    $t1, 0x1020($t0)       # common delay
    li    $t1, 0x00000b88
    sw    $t1, 0x1060($t0)       # RAM: 2 MB
    li    $t1, 0x0001e988
    lui   $t2, 0xfffe
    sw    $t1, 0x0130($t2)       # cache control: normal
    # 2. Interrupts off, exceptions go to the ROM (BEV) until our RAM vectors exist.
    lui   $t1, 0x0040
    mtc0  $t1, $12
    mtc0  $zero, $13
    # 3. Copy the RAM part of the kernel out of ROM, and clear its variables.
    la    $t0, __kdata_load
    la    $t1, __kdata_start
    la    $t2, __kdata_end
1:  beq   $t1, $t2, 2f
    nop
    lw    $t3, 0($t0)
    addiu $t0, $t0, 4
    sw    $t3, 0($t1)
    b     1b
    addiu $t1, $t1, 4
2:  la    $t1, __bss_start
    la    $t2, __bss_end
3:  beq   $t1, $t2, 4f
    nop
    sw    $zero, 0($t1)
    b     3b
    addiu $t1, $t1, 4
4:  # 4. A stack, then on to Rust (boot.rs).
    la    $sp, BOOT_STACK
    addiu $sp, $sp, 0x1ff0
    la    $t0, kmain
    jr    $t0
    nop
"#
);

// ------------------------------------------------------------------------------------
// Exception handler: save every register of whatever was running into the current
// thread's TCB, switch to the kernel's own stack, and let Rust (kernel.rs) decide.
// Lives in RAM (it's copied there at power-on) because it runs very often.
// ------------------------------------------------------------------------------------
global_asm!(
    r#"
    .set noreorder
    .set noat
    .section .ramtext, "ax"

    # Some games (Spyro, for one) rewrite the first 14 words of this handler with their
    # own copy of a standard start: "k0 = current TCB + 8 (its registers), save at, v0,
    # v1 and ra there, v0 = CAUSE". So our handler starts with exactly that, and the
    # rest of it carries on from there: a game's rewrite then changes nothing.
    .globl exc_entry
exc_entry:
    nop
    nop
    addiu $k0, $zero, 0x100      # table of tables
    lw    $k0, 8($k0)            # -> PCB
    nop
    lw    $k0, 0($k0)            # PCB -> current thread's TCB
    nop
    addiu $k0, $k0, 8            # the TCB's saved registers start at +8
    sw    $1,  0x04($k0)
    sw    $2,  0x08($k0)
    sw    $3,  0x0c($k0)
    sw    $31, 0x7c($k0)
    mfc0  $2, $13                # CAUSE
    nop
    # (+0x38: games never touch anything from here on)
    sw    $4,  0x10($k0)
    sw    $5,  0x14($k0)
    sw    $6,  0x18($k0)
    sw    $7,  0x1c($k0)
    sw    $8,  0x20($k0)
    sw    $9,  0x24($k0)
    sw    $10, 0x28($k0)
    sw    $11, 0x2c($k0)
    sw    $12, 0x30($k0)
    sw    $13, 0x34($k0)
    sw    $14, 0x38($k0)
    sw    $15, 0x3c($k0)
    sw    $16, 0x40($k0)
    sw    $17, 0x44($k0)
    sw    $18, 0x48($k0)
    sw    $19, 0x4c($k0)
    sw    $20, 0x50($k0)
    sw    $21, 0x54($k0)
    sw    $22, 0x58($k0)
    sw    $23, 0x5c($k0)
    sw    $24, 0x60($k0)
    sw    $25, 0x64($k0)
    sw    $28, 0x70($k0)
    sw    $29, 0x74($k0)
    sw    $30, 0x78($k0)
    sw    $2,  0x90($k0)             # CAUSE
    mfhi  $t0
    mflo  $t1
    sw    $t0, 0x84($k0)
    sw    $t1, 0x88($k0)
    mfc0  $t0, $12               # SR
    mfc0  $t2, $14               # EPC
    sw    $t0, 0x8c($k0)
    sw    $t2, 0x80($k0)
    addiu $a0, $k0, -8           # the TCB itself
    la    $sp, EXC_STACK
    addiu $sp, $sp, 0xff0
    la    $t0, exc_main
    jr    $t0                    # exc_main never comes back here
    nop

    # B(17h) ReturnFromException: put back every register from the current TCB and
    # return to where the exception happened.
    .globl ret_from_exc
ret_from_exc:
    lw    $k0, 0x108($zero)
    nop
    lw    $k0, 0($k0)
    nop
    lw    $t0, 0x8c($k0)
    lw    $t1, 0x90($k0)
    mthi  $t0
    mtlo  $t1
    lw    $t0, 0x94($k0)
    nop
    mtc0  $t0, $12
    lw    $1,  0x0c($k0)
    lw    $2,  0x10($k0)
    lw    $3,  0x14($k0)
    lw    $4,  0x18($k0)
    lw    $5,  0x1c($k0)
    lw    $6,  0x20($k0)
    lw    $7,  0x24($k0)
    lw    $8,  0x28($k0)
    lw    $9,  0x2c($k0)
    lw    $10, 0x30($k0)
    lw    $11, 0x34($k0)
    lw    $12, 0x38($k0)
    lw    $13, 0x3c($k0)
    lw    $14, 0x40($k0)
    lw    $15, 0x44($k0)
    lw    $16, 0x48($k0)
    lw    $17, 0x4c($k0)
    lw    $18, 0x50($k0)
    lw    $19, 0x54($k0)
    lw    $20, 0x58($k0)
    lw    $21, 0x5c($k0)
    lw    $22, 0x60($k0)
    lw    $23, 0x64($k0)
    lw    $24, 0x68($k0)
    lw    $25, 0x6c($k0)
    lw    $28, 0x78($k0)
    lw    $29, 0x7c($k0)
    lw    $30, 0x80($k0)
    lw    $31, 0x84($k0)
    lw    $k1, 0x88($k0)         # EPC
    nop
    jr    $k1
    .word 0x42000010            # rfe (return from exception; the assembler has no name for it)

    # The A0/B0/C0 doors (0xA0/0xB0/0xC0) jump here. t1 = function number.
    .globl a0_dispatch
a0_dispatch:
    sltiu $t2, $t1, 0xc0
    beqz  $t2, unimpl_a0
    sll   $t2, $t1, 2
    lw    $t0, 0x200($t2)        # the A0 table lives at 0x200
    nop
    jr    $t0
    nop
    .globl b0_dispatch
b0_dispatch:
    sltiu $t2, $t1, 0x60
    beqz  $t2, unimpl_b0
    sll   $t2, $t1, 2
    la    $t0, B0_TABLE
    addu  $t0, $t0, $t2
    lw    $t0, 0($t0)
    nop
    jr    $t0
    nop
    .globl c0_dispatch
c0_dispatch:
    sltiu $t2, $t1, 0x20
    beqz  $t2, unimpl_c0
    sll   $t2, $t1, 2
    la    $t0, C0_TABLE
    addu  $t0, $t0, $t2
    lw    $t0, 0($t0)
    nop
    jr    $t0
    nop

    # A table entry nobody has written yet: report it on the TTY and return 0.
    .globl unimpl_a0
unimpl_a0:
    li    $a0, 0xa0
    b     unimpl_common
    move  $a1, $t1
    .globl unimpl_b0
unimpl_b0:
    li    $a0, 0xb0
    b     unimpl_common
    move  $a1, $t1
    .globl unimpl_c0
unimpl_c0:
    li    $a0, 0xc0
    move  $a1, $t1
unimpl_common:
    move  $a2, $ra
    la    $t0, unimplemented
    jr    $t0
    nop
"#
);

// ------------------------------------------------------------------------------------
// Small helpers in ROM.
// ------------------------------------------------------------------------------------
global_asm!(
    r#"
    .set noreorder
    .set noat
    .text

    # Templates for the 4-instruction doors copied to 0x80, 0xA0, 0xB0, 0xC0.
    .globl door_templates
door_templates:
    lui   $k0, %hi(exc_entry)
    addiu $k0, $k0, %lo(exc_entry)
    jr    $k0
    nop
    lui   $t0, %hi(a0_dispatch)
    addiu $t0, $t0, %lo(a0_dispatch)
    jr    $t0
    nop
    lui   $t0, %hi(b0_dispatch)
    addiu $t0, $t0, %lo(b0_dispatch)
    jr    $t0
    nop
    lui   $t0, %hi(c0_dispatch)
    addiu $t0, $t0, %lo(c0_dispatch)
    jr    $t0
    nop

    # syscall(n): EnterCriticalSection = 1, ExitCriticalSection = 2, ChangeThread = 3
    .globl sys_call
sys_call:
    syscall
    jr    $ra
    nop

    # Rust code lives in ROM and can't "jal" into RAM (too far), so it comes through here.
    .globl return_from_exception
return_from_exception:
    la    $t0, ret_from_exc
    jr    $t0
    nop

    # A(13h) SaveState / setjmp: remember ra, sp, fp, s0-s7, gp. Returns 0.
    .globl save_state
save_state:
    sw    $ra, 0x00($a0)
    sw    $sp, 0x04($a0)
    sw    $fp, 0x08($a0)
    sw    $s0, 0x0c($a0)
    sw    $s1, 0x10($a0)
    sw    $s2, 0x14($a0)
    sw    $s3, 0x18($a0)
    sw    $s4, 0x1c($a0)
    sw    $s5, 0x20($a0)
    sw    $s6, 0x24($a0)
    sw    $s7, 0x28($a0)
    sw    $gp, 0x2c($a0)
    jr    $ra
    move  $v0, $zero

    # A(14h) RestoreState / longjmp(buf, value): go back to a save_state, returning value.
    .globl restore_state
restore_state:
    lw    $ra, 0x00($a0)
    lw    $sp, 0x04($a0)
    lw    $fp, 0x08($a0)
    lw    $s0, 0x0c($a0)
    lw    $s1, 0x10($a0)
    lw    $s2, 0x14($a0)
    lw    $s3, 0x18($a0)
    lw    $s4, 0x1c($a0)
    lw    $s5, 0x20($a0)
    lw    $s6, 0x24($a0)
    lw    $s7, 0x28($a0)
    lw    $gp, 0x2c($a0)
    jr    $ra
    move  $v0, $a1

    # A(3Fh) printf(fmt, ...): the caller left room for a1-a3 right above its stack
    # pointer, so park them there and the rest of the arguments follow in order.
    .globl printf_entry
printf_entry:
    sw    $a1, 4($sp)
    sw    $a2, 8($sp)
    sw    $a3, 12($sp)
    la    $t0, printf_impl
    jr    $t0
    addiu $a1, $sp, 4

    # Print a character through the official A(3Ch) door at 0xA0, so anything watching
    # the BIOS's TTY (like PSXP's debug console) sees it.
    .globl tty_putchar
tty_putchar:
    li    $t2, 0xa0
    jr    $t2
    li    $t1, 0x3c

    # Jump to a game: a0 = pc, a1 = gp, a2 = sp, a3 = argument for the game's a0.
    .globl enter_program
enter_program:
    move  $gp, $a1
    move  $sp, $a2
    move  $fp, $a2
    move  $t0, $a0
    move  $a0, $a3
    move  $a1, $zero
    la    $ra, program_done      # if the program ever returns
    jr    $t0
    nop

    # call_with_stack(fn, arg, sp): run fn(arg) on another stack.
    .globl call_on_stack
call_on_stack:
    addiu $a2, $a2, -16
    sw    $ra, 0($a2)
    sw    $sp, 4($a2)
    move  $sp, $a2
    move  $t0, $a0
    jalr  $t0
    move  $a0, $a1
    lw    $ra, 0($sp)
    lw    $sp, 4($sp)
    jr    $ra
    nop

    # A(44h) FlushCache: throw away everything in the CPU's instruction cache (needed after
    # loading new code into RAM). The cache is "isolated" so the stores below write the
    # cache's tags instead of RAM. Must run from uncached memory (the ROM is).
    .globl flush_cache
flush_cache:
    mfc0  $t0, $12               # remember SR
    lui   $t3, 0xfffe
    lw    $t4, 0x130($t3)        # remember cache control
    li    $t1, -2
    and   $t1, $t0, $t1          # interrupts off
    mtc0  $t1, $12
    li    $t2, 0x804
    sw    $t2, 0x130($t3)        # code cache on + tag test mode
    lui   $t2, 1
    or    $t2, $t1, $t2
    mtc0  $t2, $12               # isolate the cache
    nop
    nop
    move  $t5, $zero
    li    $t6, 0x1000
1:  sw    $zero, 0($t5)          # each 16-byte cache line: mark it empty
    addiu $t5, $t5, 16
    bne   $t5, $t6, 1b
    nop
    mtc0  $t1, $12               # cache back to normal
    nop
    nop
    sw    $t4, 0x130($t3)
    mtc0  $t0, $12               # SR back
    jr    $ra
    nop

    # read/write COP0 registers
    .globl get_sr
get_sr:
    mfc0  $v0, $12
    jr    $ra
    nop
    .globl set_sr
set_sr:
    mtc0  $a0, $12
    jr    $ra
    nop
    .globl get_prid
get_prid:
    mfc0  $v0, $15
    jr    $ra
    nop
"#
);

unsafe extern "C" {
    pub fn exc_entry();
    pub fn ret_from_exc() -> !;
    pub fn return_from_exception() -> !;
    pub fn a0_dispatch();
    pub fn b0_dispatch();
    pub fn c0_dispatch();
    pub fn unimpl_a0();
    pub fn unimpl_b0();
    pub fn unimpl_c0();
    pub static door_templates: [u32; 16];
    pub fn sys_call(n: u32, arg: u32) -> u32;
    pub fn save_state(buf: *mut u32) -> u32;
    pub fn restore_state(buf: *const u32, value: u32) -> !;
    pub fn printf_entry();
    pub fn tty_putchar(c: u32) -> u32;
    pub fn enter_program(pc: u32, gp: u32, sp: u32, arg: u32) -> !;
    pub fn call_on_stack(f: extern "C" fn(u32), arg: u32, sp: u32);
    pub fn get_sr() -> u32;
    pub fn set_sr(v: u32);
    pub fn get_prid() -> u32;
    pub fn flush_cache();
}

/// The kernel stacks: one for exceptions, one for power-on.
#[unsafe(no_mangle)]
pub static mut EXC_STACK: [u8; 0x1000] = [0; 0x1000];
#[unsafe(no_mangle)]
pub static mut BOOT_STACK: [u8; 0x2000] = [0; 0x2000];
