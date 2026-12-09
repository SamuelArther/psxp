//! mkrom: build the PSXP BIOS and make the ROM file.
//!
//!   cargo run --release --manifest-path bios/mkrom/Cargo.toml
//!
//! 1. builds the BIOS crate (bios/) for the PS1's CPU with Rust nightly
//! 2. takes every piece of the result that belongs in the ROM (0xBFC00000..) and puts
//!    it at the right spot in a 512 KB image
//! 3. stores a CRC32 of the image in its last 4 bytes (the BIOS checks it at boot)
//! 4. writes bios/psxp-bios.bin (PSXP builds that file into the emulator)

use std::path::PathBuf;
use std::process::Command;

const ROM_BASE: u32 = 0xbfc0_0000;
const ROM_SIZE: usize = 512 * 1024;

fn main() {
    let bios_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let skip_build = std::env::args().any(|a| a == "--no-build");
    if !skip_build {
        println!("building the BIOS for the PS1 (mipsel-sony-psx, Rust nightly)...");
        let mut cmd = Command::new("cargo");
        cmd.current_dir(&bios_dir)
            .args(["+nightly", "build", "--release", "--target", "mipsel-sony-psx",
                "-Zbuild-std=core,compiler_builtins", "-Zbuild-std-features=compiler-builtins-mem"]);
        // don't let the settings of this program's own build leak into that one
        for v in ["RUSTUP_TOOLCHAIN", "RUSTC", "RUSTDOC", "CARGO", "CARGO_TARGET_DIR", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_MANIFEST_DIR", "CARGO_PKG_NAME"] {
            cmd.env_remove(v);
        }
        let ok = cmd.status().map(|s| s.success()).unwrap_or(false);
        if !ok { eprintln!("the BIOS didn't build"); std::process::exit(1); }
    }
    let elf_path = bios_dir.join("target/mipsel-sony-psx/release/psxp-bios.exe");
    let elf = std::fs::read(&elf_path).unwrap_or_else(|e| { eprintln!("can't read {}: {e}", elf_path.display()); std::process::exit(1) });
    let rom = make_rom(&elf);
    let out = bios_dir.join("psxp-bios.bin");
    std::fs::write(&out, &rom).expect("couldn't write psxp-bios.bin");
    let used = rom[..ROM_SIZE - 4].iter().rposition(|&b| b != 0).map(|p| p + 1).unwrap_or(0);
    println!("wrote {} ({} KB used of 512 KB, CRC32 {:08X})", out.display(), used.div_ceil(1024),
        u32::from_le_bytes(rom[ROM_SIZE - 4..].try_into().unwrap()));
}

fn make_rom(elf: &[u8]) -> Vec<u8> {
    let r16 = |o: usize| u16::from_le_bytes([elf[o], elf[o + 1]]) as usize;
    let r32 = |o: usize| u32::from_le_bytes([elf[o], elf[o + 1], elf[o + 2], elf[o + 3]]);
    assert!(&elf[0..4] == b"\x7fELF" && elf[4] == 1 && elf[5] == 1, "not a 32-bit little-endian ELF file");
    let (phoff, phentsize, phnum) = (r32(0x1c) as usize, r16(0x2a), r16(0x2c));
    let mut rom = vec![0u8; ROM_SIZE];
    for i in 0..phnum {
        let ph = phoff + i * phentsize;
        let (kind, offset, paddr, filesz) = (r32(ph), r32(ph + 4) as usize, r32(ph + 12), r32(ph + 16) as usize);
        // only loadable pieces whose home ("physical address") is the ROM
        if kind != 1 || filesz == 0 || paddr < ROM_BASE || paddr >= ROM_BASE + ROM_SIZE as u32 { continue; }
        let at = (paddr - ROM_BASE) as usize;
        assert!(at + filesz <= ROM_SIZE - 4, "the BIOS is too big for the ROM");
        rom[at..at + filesz].copy_from_slice(&elf[offset..offset + filesz]);
    }
    let crc = crc32(&rom);
    rom[ROM_SIZE - 4..].copy_from_slice(&crc.to_le_bytes());
    rom
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 { crc = if crc & 1 != 0 { 0xedb8_8320 ^ (crc >> 1) } else { crc >> 1 }; }
    }
    !crc
}
