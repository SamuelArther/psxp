//! PSXP: a from-scratch PlayStation emulator.
mod bus;
mod cdrom;
mod cpu;
mod disc;
mod frontend;
mod gte;
mod gpu;
mod mdec;
mod pad;
mod raster;
mod spu;
mod state;
mod timers;

use bus::Bus;
use cpu::Cpu;
use std::path::PathBuf;

fn bios_path() -> PathBuf {
    bios_dir().join("scph5501.bin")
}

/// PSXP's own BIOS folder, ~/.psxp/bios/: BIOS files kept here are found with no --bios.
fn bios_dir() -> PathBuf {
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default();
    PathBuf::from(home).join(".psxp").join("bios")
}

/// PSXP's own BIOS (built from bios/ in this repo), inside the emulator. Sony's BIOS
/// can't be shared, so this is what runs when no real BIOS has been set up.
pub const BUILTIN_BIOS: &[u8] = include_bytes!("../bios/psxp-bios.bin");

/// MD5 fingerprints of genuine PS1 BIOS dumps (just the fingerprints, no BIOS data).
const KNOWN_BIOSES: &[(&str, &str)] = &[
    ("490f666e1afb15b7362b406ed1cea246", "SCPH-5501/7003 (USA)"),
    ("924e392ed05558ffdb115408c263dccf", "SCPH-1001 (USA)"),
    ("1e68c231d0896b7eadcad1d7d8e76129", "SCPH-7001 (USA)"),
    ("8dd7d5296a650fac7319bce665a6a53c", "SCPH-5500 (Japan)"),
    ("32736f17079d0b2b7024407c39bd3050", "SCPH-5502 (Europe)"),
    ("239665b1a3dade1b5a52c06338011044", "SCPH-1000 (Japan)"),
    ("6e3735ff4c7dc899ee98981385f6f3d0", "SCPH-101 (USA)"),
    ("b9d9a0286c33dc6b7237bb13cd46fdee", "SCPH-7502 (Europe)"),
];

/// Which genuine BIOS is this, if we know it?
pub fn identify_bios(rom: &[u8]) -> Option<&'static str> {
    let h = md5_hex(rom);
    KNOWN_BIOSES.iter().find(|(m, _)| *m == h).map(|(_, n)| *n)
}

/// Does this look like a real PS1 BIOS dump? Either its fingerprint is one we know, or (for
/// dumps we haven't listed, like other regions or revisions) it's exactly 512 KB and has
/// Sony's name in it, the way every PS1 BIOS does. PSXP's own BIOS doesn't count: it's
/// already built in.
pub fn is_real_bios(rom: &[u8]) -> bool {
    if rom.len() != bus::BIOS_SIZE || rom == BUILTIN_BIOS { return false; }
    identify_bios(rom).is_some() || rom.windows(27).any(|w| w == b"Sony Computer Entertainment")
}

/// What happened when we tried to keep a copy of a BIOS.
#[derive(Debug, PartialEq)]
pub enum Import {
    /// copied into the BIOS folder under this name
    Saved(PathBuf),
    /// the folder already has the very same BIOS (maybe under another name)
    AlreadyThere(PathBuf),
    /// not a real BIOS (or PSXP's own), so it wasn't copied; the reason
    NotABios(String),
}

/// Keep a copy of a BIOS the user gave us (from Downloads or anywhere) in `dir`, so it keeps
/// working even if they delete the original. The original is only read, never moved or
/// deleted. If `dir` already has the same BIOS, nothing is copied. A file with the same name
/// but different contents is never overwritten: the copy gets "-2", "-3", ... added.
pub fn import_bios(original: &std::path::Path, rom: &[u8], dir: &std::path::Path) -> Result<Import, String> {
    if rom.len() != bus::BIOS_SIZE {
        return Ok(Import::NotABios(format!("it's {} bytes, a PS1 BIOS is exactly 512 KB", rom.len())));
    }
    if !is_real_bios(rom) {
        return Ok(Import::NotABios("it doesn't look like a PlayStation BIOS dump".into()));
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() && std::fs::metadata(&p).map(|m| m.len() as usize == rom.len()).unwrap_or(false)
                && std::fs::read(&p).map(|b| b == rom).unwrap_or(false) {
                return Ok(Import::AlreadyThere(p));
            }
        }
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("couldn't make {}: {e}", dir.display()))?;
    let name = original.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "bios.bin".into());
    let (stem, ext) = match name.rsplit_once('.') { Some((s, e)) => (s.to_string(), format!(".{e}")), None => (name.clone(), String::new()) };
    let mut dest = dir.join(&name);
    let mut n = 2;
    while dest.exists() { dest = dir.join(format!("{stem}-{n}{ext}")); n += 1; }
    std::fs::write(&dest, rom).map_err(|e| format!("couldn't save the BIOS to {}: {e}", dest.display()))?;
    Ok(Import::Saved(dest))
}

/// Pick the BIOS. A real (Sony) BIOS is preferred:
/// - "builtin" = always PSXP's own
/// - a file path = that BIOS
/// - nothing (or "default") = the real one at ~/.psxp/bios/scph5501.bin, or any genuine
///   dump in ~/.psxp/bios/; only if there's none, PSXP's own (with a note saying so).
///   A BIOS given as a file gets copied into ~/.psxp/bios/ (see import_bios), so this
///   finds it from then on.
/// Returns the ROM and a name for it.
pub fn load_bios(choice: Option<&str>) -> Result<(Vec<u8>, String), String> {
    let builtin = || (BUILTIN_BIOS.to_vec(), "PSXP BIOS (built in)".to_string());
    let read = |path: &std::path::Path| -> Result<Vec<u8>, String> {
        match std::fs::read(path) {
            Ok(b) if b.len() == bus::BIOS_SIZE => Ok(b),
            Ok(_) => Err(format!("{} isn't a PS1 BIOS (it should be exactly 512 KB)", path.display())),
            Err(e) => Err(format!("couldn't read the BIOS at {}: {e}", path.display())),
        }
    };
    let named = |b: Vec<u8>, path: &std::path::Path| {
        let what = identify_bios(&b).map(|n| format!(" [{n}]")).unwrap_or_else(|| " [not a known BIOS dump]".into());
        (b, format!("{}{what}", path.display()))
    };
    match choice {
        Some("builtin") | Some("psxp") => Ok(builtin()),
        None | Some("") | Some("default") => {
            let usual = bios_path();
            if let Ok(b) = read(&usual) { return Ok(named(b, &usual)); }
            // any genuine dump in the BIOS folder will do
            if let Some(dir) = usual.parent() {
                if let Ok(entries) = std::fs::read_dir(dir) {
                    for e in entries.flatten() {
                        if let Ok(b) = read(&e.path()) {
                            if is_real_bios(&b) { return Ok(named(b, &e.path())); }
                        }
                    }
                }
            }
            println!("[psxp] no PS1 BIOS found, using the built-in PSXP BIOS (less accurate)");
            Ok(builtin())
        }
        Some(p) => {
            let path = PathBuf::from(p);
            let b = read(&path)?;
            // keep a copy in ~/.psxp/bios/, so next time it's found with no --bios
            match import_bios(&path, &b, &bios_dir()) {
                Ok(Import::Saved(to)) => println!("Saved your BIOS to ~/.psxp/bios/{}, so it keeps working even if you delete the original",
                    to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
                Ok(Import::NotABios(why)) => println!("[psxp] not keeping a copy of {}: {why}", path.display()),
                Ok(Import::AlreadyThere(_)) => {}
                Err(e) => println!("[psxp] {e}"),
            }
            Ok(named(b, &path))
        }
    }
}

/// PSXP's own BIOS skips its boot screen when a program is about to be dropped in:
/// it looks for "FAST" at 0x8000FFF0 when it starts. Real BIOSes are left alone.
pub fn note_fast_boot(bus: &mut Bus, bios: &[u8]) {
    if bios == BUILTIN_BIOS { bus.write32(0x8000_fff0, 0x5453_4146); }
}

/// MD5 (RFC 1321), only used to recognise BIOS dumps.
fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21];
    let k: Vec<u32> = (0..64).map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32).collect();
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 { msg.push(0); }
    msg.extend_from_slice(&bits.to_le_bytes());
    let mut h = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    for chunk in msg.chunks(64) {
        let m: Vec<u32> = chunk.chunks(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let t = d;
            d = c;
            c = b;
            b = b.wrapping_add(a.wrapping_add(f).wrapping_add(k[i]).wrapping_add(m[g]).rotate_left(S[i]));
            a = t;
        }
        h = [h[0].wrapping_add(a), h[1].wrapping_add(b), h[2].wrapping_add(c), h[3].wrapping_add(d)];
    }
    h.iter().flat_map(|v| v.to_le_bytes()).map(|b| format!("{b:02x}")).collect()
}

fn main() {
    let mut args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("--disc") && args.get(3).map(|s| s.as_str()) == Some("--verify") { return chd_verify(&args[2]); }
    if args.get(1).map(|s| s.as_str()) == Some("--disc") { return disc_info(args.get(2).map(|s| s.as_str()).unwrap_or("D:"), args.get(3).filter(|a| *a == "--compare").and(args.get(4)).map(|s| s.as_str())); }
    if args.get(1).map(|s| s.as_str()) == Some("play") { return frontend::play(&args[2..]); }
    // just "psxp" (nothing else): open the window and boot, like turning a PS1 on
    // (if there's a PS1 game in a CD drive, it goes in too)
    // (also "psxp --builtin", "psxp --mute" ...: only options, no game named = same thing)
    // (but "psxp --bios X <instructions> <exe> ..." is the old test-runner mode: a plain number
    // in the arguments means that, and it must never open a window)
    // "psxp game.chd ..." (any disc image, .m3u, or a drive letter first): play it in the window
    // (the test runner's first argument is always a BIOS, never a disc)
    if args.len() >= 2 && disc::looks_like_disc(&args[1]) { return frontend::play(&args[1..]); }
    // (a number right after --frames/--dump/... is that option's value, not a test-runner number)
    let takes_value = |o: &str| matches!(o, "--frames" | "--dump" | "--dump-dir" | "--bios" | "--wav" | "--swap-disc" | "--aspect" | "--press");
    let test_runner = args.iter().enumerate().skip(1).any(|(i, a)|
        !a.is_empty() && a.bytes().all(|b| b.is_ascii_digit()) && !takes_value(&args[i - 1]));
    if args.len() == 1 || (args[1].starts_with("--") && !test_runner) {
        let mut play_args = args[1..].to_vec();
        let names_a_game = {
            let mut i = 0; let mut named = false;
            while i < play_args.len() {
                let a = play_args[i].as_str();
                if matches!(a, "--bios" | "--frames" | "--dump" | "--dump-dir" | "--wav" | "--swap-disc" | "--aspect" | "--press") { i += 2; continue; }
                if !a.starts_with("--") { named = true; }
                i += 1;
            }
            named
        };
        if !names_a_game {
            if let Some(d) = disc::find_ps1_disc() {
                println!("[psxp] found a PlayStation disc in {d}");
                play_args.push(d);
            }
        }
        return frontend::play(&play_args);
    }
    // psxp --bios builtin|FILE <n> ...  is the same as  psxp builtin|FILE <n> ...
    if let Some(i) = args.iter().position(|a| a == "--bios") {
        let choice = args.get(i + 1).cloned().unwrap_or_default();
        args.drain(i..(i + 2).min(args.len()));
        args.insert(1, choice);
    }
    let bios = match load_bios(args.get(1).map(|s| s.as_str())) {
        Ok((b, name)) => { println!("[psxp] BIOS: {name}"); b }
        Err(e) => { eprintln!("{e}"); std::process::exit(1); }
    };
    let mut bus = Bus::new(bios.clone());
    // optional: a PS-EXE to run once the BIOS has booted (test programs, homebrew)
    // optional 3rd argument: a PS-EXE to sideload, OR a disc (drive letter like D:, .cue, .bin)
    let third = args.get(3).filter(|s| !s.is_empty()).cloned();
    let is_disc = third.as_deref().map(disc::looks_like_disc).unwrap_or(false);
    if is_disc {
        let a = third.as_deref().unwrap();
        if let Err(e) = cdrom::insert(&mut bus.cdrom, a) { eprintln!("couldn't open the disc {a}: {e}"); std::process::exit(1); }
        println!("[psxp] disc inserted: {a}");
    }
    // PSXP_DISC: a disc to have in the drive while a test program runs (cdrom tests). It
    // goes in when the program starts, already spinning, like a test started from a serial
    // cable with a disc sitting in the drive: the BIOS hasn't read anything from it (some
    // tests check exactly that, e.g. cdrom/getloc's "GetlocL fails after the first reset").
    let test_disc = std::env::var("PSXP_DISC").ok().filter(|d| !d.is_empty() && !is_disc);
    if let Some(d) = &test_disc {
        if let Err(e) = disc::open(d) { eprintln!("couldn't open the disc {d}: {e}"); std::process::exit(1); }
    }
    let mut exe = third.filter(|_| !is_disc).map(|p| std::fs::read(p).expect("couldn't read the EXE"));
    if exe.is_some() { note_fast_boot(&mut bus, &bios); }
    let mut cpu = Cpu::new();

    // Boot the BIOS and show what it prints on its debug output (TTY), until it's
    // ready to run a game (the moment it jumps to the shell at 0x80030000).
    let limit: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(100_000_000);
    let start = std::time::Instant::now();
    // PSXP_BIOS_TRACE=1: list every BIOS function call (A0/B0/C0) on stderr
    let bios_trace = std::env::var_os("PSXP_BIOS_TRACE").is_some();
    // PSXP_STOP_TEXT=text and PSXP_STOP_COUNT=n: stop as soon as the program has printed
    // that text n times (for tests whose real-hardware picture was taken at one moment, like
    // "right after the 65th movie frame", which comes sooner or later depending on the BIOS)
    let stop_text = std::env::var("PSXP_STOP_TEXT").unwrap_or_default();
    let stop_count: usize = std::env::var("PSXP_STOP_COUNT").ok().and_then(|n| n.parse().ok()).unwrap_or(1);
    let mut seen = 0;
    // PSXP_LID_PROMPTS=1: act like the person sitting at the console when a test asks them to
    // open or close the lid ("*** Open the shell now ***"): open it 1 second after the
    // request, and close it (with the same disc, PSXP_DISC) 2 seconds after that request.
    let lid_prompts = std::env::var_os("PSXP_LID_PROMPTS").is_some();
    let mut lid_due: Option<(u64, bool)> = None; // (when, open?)
    const SECOND: u64 = 33_868_800;
    while cpu.cycles < limit {
        if let Some((_, open)) = lid_due.filter(|(t, _)| cpu.cycles >= *t) {
            lid_due = None;
            if open { bus.cdrom.open_lid(); } else {
                let d = std::env::var("PSXP_DISC").ok().and_then(|d| disc::open(&d).ok());
                bus.cdrom.close_lid(d);
            }
            println!("\n[psxp] {} the lid", if open { "opened" } else { "closed" });
        }
        let pc = cpu.pc & 0x1fff_ffff;
        // BIOS functions are called by jumping to 0xA0/0xB0/0xC0 with the function number in t1
        if bios_trace && (pc == 0xa0 || pc == 0xb0 || pc == 0xc0) && !(cpu.regs[9] == 0x3c || cpu.regs[9] == 0x3d) {
            let r = &cpu.regs;
            eprintln!("[bios] {:X}({:02X}h) a0={:08x} a1={:08x} a2={:08x} a3={:08x} ra={:08x} @{}", pc >> 4, r[9], r[4], r[5], r[6], r[7], r[31], cpu.cycles);
        }
        let putchar = (pc == 0xa0 && cpu.regs[9] == 0x3c || pc == 0xb0 && cpu.regs[9] == 0x3d).then(|| cpu.regs[4] as u8 as char);
        if pc == 0x0003_0000 {
            println!("\n[psxp] BIOS finished booting after {} instructions", cpu.cycles);
            if let Some(d) = &test_disc {
                cdrom::insert(&mut bus.cdrom, d).expect("couldn't open the disc");
                println!("[psxp] disc inserted: {d}");
            }
            if let Some(e) = exe.take() { load_exe(&e, &mut cpu, &mut bus); }
        }
        // (the CPU tells the bus how many cycles each instruction took)
        cpu.step(&mut bus);
        // Only count the character if the BIOS really got it: if an interrupt arrived just
        // then, the CPU went to the interrupt handler instead and will come back to 0xA0
        // later, and we'd see the same character twice.
        if let Some(c) = putchar.filter(|_| !interrupted_at(&cpu, pc)) {
            print!("{c}");
            bus.tty.push(c);
            if lid_prompts && bus.tty.ends_with("Open the shell now") { lid_due = Some((cpu.cycles + SECOND, true)); }
            if lid_prompts && bus.tty.ends_with("Close the shell now") { lid_due = Some((cpu.cycles + 2 * SECOND, false)); }
            if !stop_text.is_empty() && bus.tty.ends_with(&stop_text) {
                seen += 1;
                if seen == stop_count { break; }
            }
        }
    }
    if let Some(out) = args.get(4) {
        // Save the picture at the next vertical blank, once the GPU has finished what it was
        // given. Drawing takes time, so stopping just anywhere could save half a picture;
        // at the vblank a program has normally finished its frame and is waiting.
        let frame = bus.gpu.frame;
        for _ in 0..2_000_000 {
            if bus.gpu.frame != frame && !bus.gpu_working() { break; }
            cpu.step(&mut bus);
        }
        dump_vram(&bus, out);
    }
    if std::env::var_os("PSXP_DEBUG_END").is_some() {
        eprintln!("irq_stat={:03x} irq_mask={:03x} sr={:08x} cause={:08x}", bus.irq_stat, bus.irq_mask, cpu.sr, cpu.cause);
        eprintln!("{}", bus.cdrom.debug());
    }
    let secs = start.elapsed().as_secs_f64();
    println!(
        "\n[psxp] ran {} instructions in {:.2}s ({:.0} million/sec), pc = {:08x}",
        cpu.cycles, secs, cpu.cycles as f64 / secs / 1e6, cpu.pc
    );
}

/// Load a PS-EXE (the PS1's program format) into RAM and jump to it, like the BIOS does
/// after reading one off a disc.
/// Did the instruction at `pc` get cut off by an exception (the CPU is at the exception
/// handler now, and will return to `pc` afterwards)?
pub fn interrupted_at(cpu: &Cpu, pc: u32) -> bool {
    cpu.pc & 0x0fff_ffff == 0x80 && cpu.epc & 0x1fff_ffff == pc
}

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

/// Save all of VRAM as a picture (for checking the GPU without a window).
fn dump_vram(bus: &Bus, path: &str) {
    let v = &bus.gpu.raster.vram;
    let mut rgb = Vec::with_capacity(1024 * 512 * 3);
    for p in v.iter() {
        let c = |x: u16| ((x & 31) << 3) as u8; // same 5->8 bit scaling as the reference captures
        rgb.extend_from_slice(&[c(*p), c(*p >> 5), c(*p >> 10)]);
    }
    let mut f = std::fs::File::create(path).unwrap();
    use std::io::Write;
    write!(f, "P6 1024 512 255
").unwrap();
    f.write_all(&rgb).unwrap();
}

/// psxp --disc X.chd --verify  -> unpack every hunk of a CHD and check its SHA-1 fingerprints
fn chd_verify(path: &str) {
    let r = disc::chd::ChdFile::open(std::path::Path::new(path)).and_then(|mut c| c.verify());
    match r {
        Ok(msg) => println!("OK  {msg}"),
        Err(e) => { println!("BAD  {e}"); std::process::exit(1); }
    }
}

/// psxp --disc D: (or a disc image)  -> what's on the disc: format, tracks, name, SYSTEM.CNF
/// psxp --disc A --compare B         -> check two discs/images have exactly the same sectors
fn disc_info(arg: &str, compare_with: Option<&str>) {
    let mut d = match disc::open(arg) {
        Ok(d) => d,
        Err(e) => { println!("can't read a disc in {arg}: {e}"); return; }
    };
    if let Some(other) = compare_with {
        let mut b = match disc::open(other) { Ok(b) => b, Err(e) => { println!("can't read {other}: {e}"); return; } };
        match disc::compare(&mut *d, &mut *b) {
            Ok(n) => println!("same: all {n} sectors and the track list match"),
            Err(e) => println!("DIFFERENT: {e}"),
        }
        return;
    }
    println!("{arg}: {}", d.info());
    println!("{} sectors ({:.1} MB)", d.length(), d.length() as f64 * 2352.0 / 1e6);
    for t in d.tracks() { println!("  track {:2}  {}  starts at sector {}", t.number, if t.audio { "audio" } else { "data " }, t.start); }
    let mut raw = [0u8; disc::RAW_SECTOR];
    match d.read_raw(16, &mut raw) {
        Ok(()) => println!("sector 16 raw: sync {:02x?} header {:02x?} mode {}", &raw[0..12], &raw[12..15], raw[15]),
        Err(e) => println!("raw read failed: {e}"),
    }
    if let Some(v) = disc::volume_id(&mut *d) { println!("volume: {v}"); }
    match disc::read_root_file(&mut *d, "SYSTEM.CNF") {
        Ok(Some(cnf)) => println!("SYSTEM.CNF:\n{}", String::from_utf8_lossy(&cnf)),
        Ok(None) => println!("no SYSTEM.CNF (not a PS1 game disc?)"),
        Err(e) => println!("couldn't read the file system: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up 512 KB "BIOS" with Sony's name in it (no real BIOS data, so the test runs
    /// anywhere), plus a fresh folder pair: "downloads" (where the user's file is) and "bios"
    /// (stands in for ~/.psxp/bios/).
    fn setup(name: &str) -> (Vec<u8>, PathBuf, PathBuf) {
        let mut rom = vec![0u8; bus::BIOS_SIZE];
        rom[0x108..0x108 + 32].copy_from_slice(b"Sony Computer Entertainment Inc.");
        rom[0x40000] = 0x5a; // something unique-ish
        let base = std::env::temp_dir().join(format!("psxp-import-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dl, dir) = (base.join("downloads"), base.join("bios"));
        std::fs::create_dir_all(&dl).unwrap();
        (rom, dl, dir)
    }

    #[test]
    fn importing_a_bios_copies_it_once() {
        let (rom, dl, dir) = setup("once");
        let original = dl.join("my bios.bin");
        std::fs::write(&original, &rom).unwrap();
        // first time: copied, with the same name, and the original is still there
        let first = import_bios(&original, &rom, &dir).unwrap();
        assert_eq!(first, Import::Saved(dir.join("my bios.bin")));
        assert_eq!(std::fs::read(dir.join("my bios.bin")).unwrap(), rom);
        assert!(original.exists());
        // again: nothing new
        assert_eq!(import_bios(&original, &rom, &dir).unwrap(), Import::AlreadyThere(dir.join("my bios.bin")));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // the same BIOS under another name: still nothing new
        let renamed = dl.join("scph.bin");
        std::fs::write(&renamed, &rom).unwrap();
        assert!(matches!(import_bios(&renamed, &rom, &dir).unwrap(), Import::AlreadyThere(_)));
        // a different BIOS with the same file name doesn't overwrite the first one
        let mut other = rom.clone();
        other[0x40001] = 1;
        assert_eq!(import_bios(&original, &other, &dir).unwrap(), Import::Saved(dir.join("my bios-2.bin")));
        assert_eq!(std::fs::read(dir.join("my bios.bin")).unwrap(), rom);
        // the original is left alone the whole time
        assert_eq!(std::fs::read(&original).unwrap(), rom);
        let _ = std::fs::remove_dir_all(dl.parent().unwrap());
    }

    #[test]
    fn importing_rejects_things_that_arent_a_bios() {
        let (rom, dl, dir) = setup("reject");
        let f = dl.join("not a bios.bin");
        // wrong size
        assert!(matches!(import_bios(&f, &rom[..1000], &dir).unwrap(), Import::NotABios(_)));
        assert!(matches!(import_bios(&f, &vec![0u8; bus::BIOS_SIZE + 1], &dir).unwrap(), Import::NotABios(_)));
        // right size, but not a PS1 BIOS
        assert!(matches!(import_bios(&f, &vec![0u8; bus::BIOS_SIZE], &dir).unwrap(), Import::NotABios(_)));
        // PSXP's own BIOS is built in already
        assert!(matches!(import_bios(&f, BUILTIN_BIOS, &dir).unwrap(), Import::NotABios(_)));
        // nothing was copied (the folder wasn't even made)
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(dl.parent().unwrap());
    }
}
