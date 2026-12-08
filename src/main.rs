//! PSXP: a from-scratch PlayStation emulator.
mod bus;
mod cpu;

use bus::Bus;
use cpu::Cpu;
use std::path::PathBuf;

fn bios_path() -> PathBuf {
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default();
    PathBuf::from(home).join(".psxp").join("bios").join("scph5501.bin")
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).map(PathBuf::from).unwrap_or_else(bios_path);
    let bios = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => { eprintln!("couldn't read the BIOS at {}: {e}", path.display()); std::process::exit(1); }
    };
    let mut bus = Bus::new(bios);
    // optional: a PS-EXE to run once the BIOS has booted (test programs, homebrew)
    let mut exe = args.get(3).map(|p| std::fs::read(p).expect("couldn't read the EXE"));
    let mut cpu = Cpu::new();

    // Boot the BIOS and show what it prints on its debug output (TTY), until it's
    // ready to run a game (the moment it jumps to the shell at 0x80030000).
    let limit: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(100_000_000);
    let start = std::time::Instant::now();
    while cpu.cycles < limit {
        let pc = cpu.pc & 0x1fff_ffff;
        // BIOS functions are called by jumping to 0xA0/0xB0/0xC0 with the function number in t1
        if pc == 0xa0 && cpu.regs[9] == 0x3c || pc == 0xb0 && cpu.regs[9] == 0x3d {
            let c = cpu.regs[4] as u8 as char;
            print!("{c}");
            bus.tty.push(c);
        }
        if pc == 0x0003_0000 {
            println!("\n[psxp] BIOS finished booting after {} instructions", cpu.cycles);
            match exe.take() {
                Some(e) => load_exe(&e, &mut cpu, &mut bus),
                None => break,
            }
        }
        cpu.step(&mut bus);
    }
    let secs = start.elapsed().as_secs_f64();
    println!(
        "\n[psxp] ran {} instructions in {:.2}s ({:.0} million/sec), pc = {:08x}",
        cpu.cycles, secs, cpu.cycles as f64 / secs / 1e6, cpu.pc
    );
}

/// Load a PS-EXE (the PS1's program format) into RAM and jump to it, like the BIOS does
/// after reading one off a disc.
fn load_exe(e: &[u8], cpu: &mut Cpu, bus: &mut Bus) {
    let w = |o: usize| u32::from_le_bytes([e[o], e[o + 1], e[o + 2], e[o + 3]]);
    assert!(&e[0..8] == b"PS-X EXE", "not a PS-EXE");
    let (pc, gp, dest, size, sp_base, sp_size) = (w(0x10), w(0x14), w(0x18), w(0x1c), w(0x30), w(0x34));
    for i in 0..size.min(e.len() as u32 - 0x800) {
        bus.write8(dest.wrapping_add(i), e[0x800 + i as usize]);
    }
    cpu.regs[28] = gp;
    if sp_base != 0 {
        cpu.regs[29] = sp_base.wrapping_add(sp_size);
        cpu.regs[30] = cpu.regs[29];
    }
    cpu.pc = pc;
    cpu.next_pc = pc.wrapping_add(4);
    println!("[psxp] running EXE at {pc:08x}");
}
