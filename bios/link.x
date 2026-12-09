/* PSXP BIOS memory map.
 *
 * ROM  : the 512 KB chip at 0xBFC00000. The CPU starts at its very first byte.
 *        All the BIOS code runs straight out of ROM.
 * KRAM : the kernel's own corner of RAM (0x80000500 - 0x8000DFFF). The first 0x500
 *        bytes hold the fixed things games know about (exception vector at 0x80,
 *        the A0/B0/C0 doors, the "table of tables" at 0x100, the A0 table at 0x200).
 *        0x8000E000 - 0x8000FFFF is the kernel's heap (threads + events live there).
 *        Games start at 0x80010000.
 */
ENTRY(_reset)

MEMORY {
    ROM  (rx)  : ORIGIN = 0xBFC00000, LENGTH = 0x80000
    KRAM (rwx) : ORIGIN = 0x80000500, LENGTH = 0xDB00
}

SECTIONS {
    .text : {
        KEEP(*(.reset))
        *(.text .text.*)
    } > ROM

    .rodata : {
        *(.rodata .rodata.*)
        . = ALIGN(4);
    } > ROM

    /* code + variables that get copied from ROM into RAM at power-on */
    .kdata : {
        __kdata_start = .;
        KEEP(*(.ramtext))
        *(.data .data.* .sdata .sdata.* .got .got.*)
        . = ALIGN(4);
        __kdata_end = .;
    } > KRAM AT > ROM
    __kdata_load = LOADADDR(.kdata);

    .bss (NOLOAD) : {
        __bss_start = .;
        *(.bss .bss.* .sbss .sbss.* COMMON)
        . = ALIGN(8);
        __bss_end = .;
    } > KRAM

    /DISCARD/ : { *(.MIPS.abiflags) *(.reginfo) *(.pdr) *(.comment) *(.gnu.attributes) }
}
