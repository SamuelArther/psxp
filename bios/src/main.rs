//! PSXP BIOS: PSXperience's own PlayStation BIOS, written from scratch.
//!
//! It's a real 512 KB ROM that runs on the PS1's CPU, just like Sony's: it sets up the
//! hardware, provides the kernel functions games call (the A0/B0/C0 tables), shows our
//! own boot screen, and loads the game from the disc.
//!
//! Clean-room: everything here was written from public descriptions of how a PS1 BIOS
//! behaves (which functions exist, what they do, where things are in memory). No code
//! or data from any other BIOS was looked at or copied.
//!
//! Build it with:  cargo run --release --manifest-path bios/mkrom/Cargo.toml
//! (that builds this crate for the PS1 and writes psxp-bios.bin)

#![no_std]
#![no_main]
#![feature(asm_experimental_arch)]
#![allow(static_mut_refs)]
#![allow(clippy::missing_safety_doc)]

mod asm;
mod boot;
mod card;
mod cdrom;
mod exec;
mod bootscreen;
mod fs;
mod gpu;
mod heap;
mod hw;
mod kernel;
mod libc;
mod printf;
mod sio;
mod tables;
mod timers;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    kprintf!("\nPSXP BIOS: internal error (panic)\n");
    libc::system_halt()
}
