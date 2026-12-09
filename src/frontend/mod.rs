//! The playable frontend: a window to see the game, speakers to hear it, a keyboard or
//! controller to play it, and the clock that keeps it all running at real PS1 speed.
//!
//! This file doesn't know anything about Windows (or macOS, or Linux). It does the parts
//! that are the same everywhere:
//!   - running the emulator one TV frame at a time
//!   - cutting the picture the TV would show out of the GPU's video memory (VRAM)
//!   - deciding WHEN to run each frame (pacing)
//!   - keeping the sound queue at a steady level
//!   - turning keyboard keys / controller buttons into PS1 buttons
//!
//! Everything that needs the operating system goes through the small `Platform` trait
//! below. win32.rs is the Windows version of it. A macOS one (AppKit + Metal + CoreAudio)
//! or a Linux one (Wayland/X11 + PipeWire) only has to fill in the same few functions.

#[cfg(windows)]
mod win32;

use crate::bus::Bus;
use crate::cpu::Cpu;
use crate::gpu::{Gpu, VRAM_W};
use std::time::{Duration, Instant};

// ======================================================================================
// Numbers about the real console
// ======================================================================================

/// The CPU runs at 33.8688 MHz. The GPU's clock is 11/7 of that, and an NTSC frame is
/// 263 lines of 3413 GPU cycles each. That works out to about 59.29 frames a second.
pub const NTSC_FPS: f64 = 33_868_800.0 * 11.0 / 7.0 / (3413.0 * 263.0);
/// Sound comes out at CD quality: 44100 samples a second, left + right, 16-bit.
pub const AUDIO_RATE: u32 = 44_100;
/// How much sound we try to keep waiting in the queue (60 ms). Less = lower delay but
/// more risk of crackles; more = safer but you hear things a bit late.
const AUDIO_TARGET_SECS: f64 = 0.06;

// ======================================================================================
// What a platform (an OS backend) has to provide
// ======================================================================================

/// One picture, ready to show: `width * height` pixels, each 0x00RRGGBB.
/// `aspect` is how wide the picture should LOOK compared to its height (about 4:3 on a TV),
/// which isn't the same as width/height, because PS1 pixels aren't square.
pub struct Frame {
    pub pixels: Vec<u32>,
    pub width: usize,
    pub height: usize,
    pub aspect: f32,
}

/// Something that can put a Frame on screen. Right now that's plain GDI (StretchDIBits);
/// later a Direct3D/Vulkan/Metal renderer can implement this same trait and take over.
pub trait Presenter {
    fn present(&mut self, frame: &Frame);
}

/// Keys the frontend cares about, named the same on every OS.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up, Down, Left, Right,
    Enter, Escape, Backspace, Space, Tab, RShift,
    /// F1..F12
    F(u8),
    /// letters A-Z and digits 0-9 (always uppercase)
    Char(char),
}

/// Things that happened since we last asked.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Event {
    /// the window's close button (or Alt+F4)
    Quit,
    /// a key went down (auto-repeat already filtered out). `alt` = Alt was held.
    KeyDown { key: Key, alt: bool },
}

/// A controller, in "positions" rather than brand names: SOUTH is the bottom face button
/// (Xbox A / PlayStation Cross), EAST the right one, and so on. The bits happen to match
/// XInput's layout so the Windows backend can pass them straight through.
#[derive(Clone, Copy, Default, Debug)]
pub struct Gamepad {
    /// which controller this is (the OS's slot number), for rumble
    pub id: usize,
    pub buttons: u32,
    pub lx: i16, pub ly: i16, pub rx: i16, pub ry: i16, // sticks, up = positive
    pub lt: u8, pub rt: u8,                             // triggers, 0-255
}
pub mod gp {
    pub const UP: u32 = 0x0001;
    pub const DOWN: u32 = 0x0002;
    pub const LEFT: u32 = 0x0004;
    pub const RIGHT: u32 = 0x0008;
    pub const START: u32 = 0x0010;
    pub const BACK: u32 = 0x0020;
    pub const L_STICK: u32 = 0x0040;
    pub const R_STICK: u32 = 0x0080;
    pub const L_BUMPER: u32 = 0x0100;
    pub const R_BUMPER: u32 = 0x0200;
    pub const SOUTH: u32 = 0x1000;
    pub const EAST: u32 = 0x2000;
    pub const WEST: u32 = 0x4000;
    pub const NORTH: u32 = 0x8000;
}

/// Everything the frontend needs from the operating system. Small on purpose, so a new OS
/// is a day's work, not a rewrite.
pub trait Platform {
    /// Handle whatever the OS sent us (close button, key presses...).
    fn poll(&mut self, events: &mut Vec<Event>);
    /// Show a picture.
    fn present(&mut self, frame: &Frame);
    /// Wait for the screen's next refresh. Returns false if this OS/screen can't do that
    /// right now (then we pace with the clock instead).
    fn wait_vsync(&mut self) -> bool;
    /// How many times a second the screen the window is on refreshes, if the OS says.
    fn refresh_rate(&mut self) -> Option<f64>;
    fn toggle_fullscreen(&mut self);
    fn set_title(&mut self, title: &str);
    /// Is our window the one the player is using? (We ignore input when it isn't, so
    /// keys pressed in another program don't move things in the game.)
    fn focused(&self) -> bool;
    /// Is this key held down right now?
    fn key_held(&self, key: Key) -> bool;
    /// Connected controllers.
    fn gamepads(&mut self, out: &mut Vec<Gamepad>);
    /// Shake a controller: `small` = the small fast motor (0-255), `big` = the big slow one.
    fn set_rumble(&mut self, id: usize, small: u8, big: u8);
    /// Stereo sample PAIRS still waiting to be played, or None if there's no sound device.
    fn audio_queued(&mut self) -> Option<usize>;
    /// Queue interleaved stereo samples (L, R, L, R...) at AUDIO_RATE.
    fn audio_write(&mut self, samples: &[i16]);
}

// ======================================================================================
// Hooks into chips other people are building. Each is one small function so wiring a
// new chip in is a one-line change.
// ======================================================================================

/// Put a disc in the drive. `arg` is a drive letter like "D:" or a disc image
/// (.cue .bin .iso .chd .pbp .m3u).
fn insert_disc(bus: &mut Bus, arg: &str) -> Result<(), String> {
    crate::cdrom::insert(&mut bus.cdrom, arg).map_err(|e| format!("couldn't put \"{arg}\" in the drive: {e}"))
}

/// Which game this is, for naming its save states: the program the disc boots (like
/// SCUS_942.28 for Spyro, the same on every copy and every image of the game), or else the
/// file's name.
fn game_key(target: Option<&str>) -> String {
    let Some(t) = target else { return "no-disc".into() };
    let from_disc = (|| {
        let first = crate::disc::playlist(t).ok()?.into_iter().next()?;
        let mut d = crate::disc::open(&first).ok()?;
        let cnf = crate::disc::read_root_file(&mut *d, "SYSTEM.CNF").ok()??;
        let text = String::from_utf8_lossy(&cnf).into_owned();
        let boot = text.lines().find(|l| l.trim_start().to_ascii_uppercase().starts_with("BOOT"))?;
        let name = boot.rsplit(['\\', ':', '/']).next()?.split(';').next()?.trim().to_string();
        (!name.is_empty()).then_some(name)
    })();
    let key = from_disc.unwrap_or_else(|| std::path::Path::new(t).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| t.to_string()));
    key.chars().map(|c| if c.is_ascii_alphanumeric() || "._- ()".contains(c) { c } else { '_' }).collect()
}

/// ~/.psxp/states/<game>.state: one save state per game (F5 saves, F9 loads).
fn state_path(key: &str) -> std::path::PathBuf {
    let dir = crate::bios_path().parent().and_then(|p| p.parent()).map(|p| p.join("states")).unwrap_or_default();
    dir.join(format!("{key}.state"))
}

/// A short name for a disc in messages ("Game (Disc 2).chd").
fn disc_name(arg: &str) -> String {
    std::path::Path::new(arg).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| arg.to_string())
}

/// Take the sound the SPU made since last time (interleaved stereo, 44.1 kHz).
fn take_audio(bus: &mut Bus, out: &mut Vec<i16>) {
    bus.spu.drain_samples_into(out);
}

/// Tell a controller port which PS1 buttons are held (1 = held) and where the sticks are.
fn send_pad(bus: &mut Bus, port: usize, buttons: u16, [lx, ly, rx, ry]: [u8; 4]) {
    bus.pad.set_buttons(port, buttons);
    bus.pad.set_analog(port, lx, ly, rx, ry);
}

/// PS1 controller buttons (the same bits pad.rs uses).
use crate::pad::button as ps;

// ======================================================================================
// Memory cards: kept as files in ~/.psxp/memcards, like a real card you leave plugged in
// ======================================================================================

/// Where slot 1 and slot 2's cards live. PSXP_MCD1 / PSXP_MCD2 can point somewhere else.
fn memcard_paths() -> [std::path::PathBuf; 2] {
    let mut dir = crate::bios_path().parent().and_then(|p| p.parent()).map(|p| p.join("memcards")).unwrap_or_default();
    // tests never touch the real cards
    if cfg!(test) { dir = std::env::temp_dir().join("psxp-test-memcards"); let _ = std::fs::create_dir_all(&dir); }
    let pick = |var: &str, name: &str| std::env::var(var).ok().filter(|v| !v.is_empty()).map(Into::into).unwrap_or_else(|| dir.join(name));
    [pick("PSXP_MCD1", "card1.mcd"), pick("PSXP_MCD2", "card2.mcd")]
}

/// Plug both cards in. A card that doesn't exist yet is made fresh (formatted, empty),
/// saved right away, and plugged in.
fn attach_memcards(bus: &mut Bus, cards: &mut CardSaver) {
    for (slot, path) in cards.paths.iter().enumerate() {
        let data = match std::fs::read(path) {
            Ok(d) => d,
            Err(_) => {
                let d = crate::pad::formatted_card();
                if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
                match crate::pad::save_card_file(path, &d) {
                    Ok(()) => println!("[psxp] made a new memory card: {}", path.display()),
                    Err(e) => eprintln!("[psxp] couldn't create {}: {e}", path.display()),
                }
                d
            }
        };
        if let Err(e) = bus.pad.attach_memcard(slot, &data) { eprintln!("[psxp] memory card {}: {e}", path.display()); }
        cards.on_disk[slot] = data;
    }
}

/// Saves a card to its file once the game has finished writing to it: when it's changed,
/// isn't in the middle of a write, and nothing has been written for about a second
/// (games write a save as many small pieces, so this waits for the whole thing).
struct CardSaver {
    /// the file each slot is using right now
    paths: [std::path::PathBuf; 2],
    /// the normal card files in ~/.psxp/memcards (used whenever no SD card is plugged in)
    home: [std::path::PathBuf; 2],
    /// when we last looked for SD cards
    last_scan: Option<Instant>,
    last_busy: [Option<Instant>; 2],
    /// what's in each file right now (the BIOS "test writes" a card when it first sees it,
    /// with the same bytes, so we skip saving when nothing really changed)
    on_disk: [Vec<u8>; 2],
}

impl CardSaver {
    fn update(&mut self, bus: &mut Bus, force: bool) {
        for slot in 0..2 {
            if bus.pad.memcard_busy(slot) { self.last_busy[slot] = Some(Instant::now()); continue; }
            if !bus.pad.memcard_dirty(slot) { continue; }
            let settled = self.last_busy[slot].is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
            if !(settled || force) { continue; }
            if bus.pad.memcard_data(slot) == &self.on_disk[slot][..] { bus.pad.memcard_saved(slot); continue; }
            match crate::pad::save_card_file(&self.paths[slot], bus.pad.memcard_data(slot)) {
                Ok(()) => {
                    self.on_disk[slot] = bus.pad.memcard_data(slot).to_vec();
                    bus.pad.memcard_saved(slot);
                    println!("[psxp] saved memory card {}", slot + 1);
                }
                Err(e) => eprintln!("[psxp] couldn't save {}: {e}", self.paths[slot].display()),
            }
        }
    }
}

// --------------------------------------------------------------------------------------
// SD cards (or USB sticks) as memory cards: put a folder called PSXP on one and plug it in.
// Its PSXP\card1.mcd becomes the card in slot 1 (made fresh if it isn't there), and a
// PSXP\card2.mcd, if there is one, goes in slot 2. Pull the SD card out and that memory
// card is pulled out of the PS1 too; the home card in ~/.psxp/memcards goes back in.
// PSXP only ever looks inside that PSXP folder and never touches anything else on the card.
// --------------------------------------------------------------------------------------

impl CardSaver {
    fn scan_sd(&mut self, bus: &mut Bus) {
        // looking once a second is plenty (and cheap)
        if self.last_scan.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) { return; }
        self.last_scan = Some(Instant::now());
        // PSXP_SD_ROOT pretends a folder is a plugged-in SD card (for testing)
        let roots = match std::env::var_os("PSXP_SD_ROOT") { Some(r) => vec![r.into()], None => removable_roots() };
        let folder = roots.into_iter().map(|r| r.join("PSXP")).find(|f| f.is_dir());
        for slot in 0..2 {
            let want = match &folder {
                Some(f) if slot == 0 => f.join("card1.mcd"),
                Some(f) if f.join("card2.mcd").is_file() => f.join("card2.mcd"),
                _ => self.home[slot].clone(),
            };
            if want == self.paths[slot] { continue; }
            let pulled_out = !self.paths[slot].starts_with(self.home[slot].parent().unwrap_or(std::path::Path::new("")))
                && !self.paths[slot].exists();
            if pulled_out {
                // the SD card is gone: anything the game hadn't finished writing is lost,
                // same as yanking a real memory card mid-save
                println!("[psxp] SD memory card pulled out of slot {}", slot + 1);
                bus.pad.eject_memcard(slot);
            } else {
                // save the card that's in there now before swapping it out
                self.update(bus, true);
            }
            let data = match std::fs::read(&want) {
                Ok(d) => d,
                Err(_) => {
                    let d = crate::pad::formatted_card();
                    match crate::pad::save_card_file(&want, &d) {
                        Ok(()) => println!("[psxp] made a new memory card: {}", want.display()),
                        Err(e) => { eprintln!("[psxp] couldn't create {}: {e}", want.display()); continue; }
                    }
                    d
                }
            };
            match bus.pad.attach_memcard(slot, &data) {
                Ok(()) => {
                    println!("[psxp] memory card in slot {}: {}", slot + 1, want.display());
                    self.paths[slot] = want;
                    self.on_disk[slot] = data;
                    self.last_busy[slot] = None;
                }
                Err(e) => eprintln!("[psxp] memory card {}: {e}", want.display()),
            }
        }
    }
}

/// The top folders of removable drives (SD cards, USB sticks) that are plugged in right now.
#[cfg(windows)]
fn removable_roots() -> Vec<std::path::PathBuf> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const DRIVE_REMOVABLE: u32 = 2;
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8).filter(|i| mask & (1 << i) != 0).filter_map(|i| {
        let root = format!("{}:\\", (b'A' + i) as char);
        let w: Vec<u16> = root.encode_utf16().chain([0]).collect();
        (unsafe { GetDriveTypeW(w.as_ptr()) } == DRIVE_REMOVABLE).then(|| root.into())
    }).collect()
}

#[cfg(target_os = "macos")]
fn removable_roots() -> Vec<std::path::PathBuf> {
    std::fs::read_dir("/Volumes").map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn removable_roots() -> Vec<std::path::PathBuf> {
    let mut v = vec![];
    for base in ["/media", "/run/media"] {
        // /media/<user>/<card> and /run/media/<user>/<card>
        for user in std::fs::read_dir(base).into_iter().flatten().flatten() {
            v.extend(std::fs::read_dir(user.path()).into_iter().flatten().flatten().map(|e| e.path()));
        }
    }
    v
}

// ======================================================================================
// Input mapping
// ======================================================================================

/// Keyboard: arrows = d-pad, and the face buttons sit in a little diamond on the left
/// hand:   S = Triangle,  Z = Square,  X = Cross,  C = Circle.
/// Q/E = L1/R1, 1/3 = L2/R2, Enter = Start, Right Shift or Backspace = Select.
const KEYMAP: &[(Key, u16)] = &[
    (Key::Up, ps::UP), (Key::Down, ps::DOWN), (Key::Left, ps::LEFT), (Key::Right, ps::RIGHT),
    (Key::Char('X'), ps::CROSS), (Key::Char('C'), ps::CIRCLE), (Key::Char('Z'), ps::SQUARE), (Key::Char('S'), ps::TRIANGLE),
    (Key::Char('Q'), ps::L1), (Key::Char('E'), ps::R1), (Key::Char('1'), ps::L2), (Key::Char('3'), ps::R2),
    (Key::Enter, ps::START), (Key::RShift, ps::SELECT), (Key::Backspace, ps::SELECT),
];

/// Controller: same spots as a PlayStation pad (Xbox A is where Cross is, and so on).
const PADMAP: &[(u32, u16)] = &[
    (gp::SOUTH, ps::CROSS), (gp::EAST, ps::CIRCLE), (gp::WEST, ps::SQUARE), (gp::NORTH, ps::TRIANGLE),
    (gp::L_BUMPER, ps::L1), (gp::R_BUMPER, ps::R1), (gp::START, ps::START), (gp::BACK, ps::SELECT),
    (gp::L_STICK, ps::L3), (gp::R_STICK, ps::R3),
    (gp::UP, ps::UP), (gp::DOWN, ps::DOWN), (gp::LEFT, ps::LEFT), (gp::RIGHT, ps::RIGHT),
];

/// Read the keyboard + controllers and work out what each PS1 port is holding.
/// Port 1 gets the keyboard and the first controller; port 2 gets the second controller.
fn read_input(p: &mut dyn Platform, pads: &mut Vec<Gamepad>) -> [(u16, [u8; 4]); 2] {
    let mut out = [(0u16, [0x80u8; 4]); 2]; // sticks rest in the middle (0x80)
    pads.clear();
    if !p.focused() { return out; } // the player is in another program
    for &(k, b) in KEYMAP { if p.key_held(k) { out[0].0 |= b; } }
    p.gamepads(pads);
    for (i, pad) in pads.iter().take(2).enumerate() {
        for &(g, b) in PADMAP { if pad.buttons & g != 0 { out[i].0 |= b; } }
        if pad.lt > 64 { out[i].0 |= ps::L2; }
        if pad.rt > 64 { out[i].0 |= ps::R2; }
        // PS1 sticks: 0 = left/up, 0xFF = right/down
        let axis = |v: i16, flip: bool| { let v = if flip { -(v as i32) - 1 } else { v as i32 }; ((v + 32768) >> 8) as u8 };
        out[i].1 = [axis(pad.lx, false), axis(pad.ly, true), axis(pad.rx, false), axis(pad.ry, true)];
    }
    for (b, _) in out.iter_mut() {
        // a real d-pad can't press opposite directions at once; some games break if you do
        if *b & (ps::LEFT | ps::RIGHT) == ps::LEFT | ps::RIGHT { *b &= !(ps::LEFT | ps::RIGHT); }
        if *b & (ps::UP | ps::DOWN) == ps::UP | ps::DOWN { *b &= !(ps::UP | ps::DOWN); }
    }
    out
}

// ======================================================================================
// The picture: cut what the TV shows out of VRAM
// ======================================================================================

/// The visible lines of a TV field, and how many GPU clocks wide a full TV line is.
const NTSC_LINES: u32 = 240;
const PAL_LINES: u32 = 288;
const FULL_LINE_CLOCKS: f32 = 2560.0;

/// Build the picture the PS1 is sending to the TV right now.
///
/// The GPU's settings say where in VRAM the picture starts (display start x/y), how wide
/// each pixel is (the horizontal resolution, from GP1(08)), which part of each TV line
/// has picture in it (h_range) and which lines (v_range). We use those to cut the picture
/// out. Anything outside the game's normal picture size is cropped off: that's junk
/// a TV hid in its border.
pub fn display_frame(gpu: &Gpu, f: &mut Frame) {
    let dm = gpu.display_mode;
    // how many GPU clocks each pixel lasts, and the normal width for that resolution
    let (div, nominal) = match (dm >> 6 & 1, dm & 3) {
        (1, _) => (7, 368), (_, 0) => (10, 256), (_, 1) => (8, 320), (_, 2) => (5, 512), _ => (4, 640),
    };
    let pal = dm & 8 != 0;
    let field_lines_max = if pal { PAL_LINES } else { NTSC_LINES };
    let interlaced_480 = dm & 0x24 == 0x24; // 480-line mode: both fields make one tall picture

    let (x1, x2) = (gpu.h_range.0 as u32, gpu.h_range.1 as u32);
    let clocks = x2.saturating_sub(x1);
    let mut w = (((clocks / div) + 2) & !3) as usize;
    if clocks < 16 * div { w = nominal; } // nonsense range: use the normal width
    let w = w.min(nominal).max(16);

    let (y1, y2) = (gpu.v_range.0 as u32, gpu.v_range.1 as u32);
    let mut lines = y2.saturating_sub(y1);
    if lines < 16 { lines = field_lines_max; }
    let lines = lines.min(field_lines_max);
    let h = if interlaced_480 { lines * 2 } else { lines } as usize;

    // aspect: a full TV line (2560 clocks) by all its visible lines looks 4:3
    let shown_width = (w as u32 * div) as f32 / FULL_LINE_CLOCKS;
    let shown_height = lines as f32 / field_lines_max as f32;
    f.aspect = 4.0 / 3.0 * shown_width / shown_height;
    f.width = w;
    f.height = h;
    f.pixels.clear();
    f.pixels.resize(w * h, 0);
    if gpu.display_off { return; } // the screen is black

    let vram = &gpu.raster.vram;
    let (sx, sy) = (gpu.display_x as usize, gpu.display_y as usize);
    let c5 = |v: u16| { let v = (v & 31) as u32; (v << 3) | (v >> 2) }; // 5-bit color -> 8-bit
    for y in 0..h {
        let row = &vram[((sy + y) & 511) * VRAM_W..][..VRAM_W];
        let out = &mut f.pixels[y * w..][..w];
        if dm & 0x10 == 0 {
            // 15-bit color: one VRAM pixel = one screen pixel
            for (x, o) in out.iter_mut().enumerate() {
                let p = row[(sx + x) & 1023];
                *o = c5(p) << 16 | c5(p >> 5) << 8 | c5(p >> 10);
            }
        } else {
            // 24-bit color (movies): VRAM is read as plain bytes, 3 per pixel (R, G, B)
            let byte = |i: usize| (row[(i >> 1) & 1023] >> ((i & 1) * 8)) as u8 as u32;
            for (x, o) in out.iter_mut().enumerate() {
                let i = sx * 2 + x * 3;
                *o = byte(i) << 16 | byte(i + 1) << 8 | byte(i + 2);
            }
        }
    }
}

// ======================================================================================
// The emulated console
// ======================================================================================

struct Machine {
    cpu: Cpu,
    bus: Bus,
    bios: Vec<u8>,
    /// a PS-EXE to start once the BIOS is ready (homebrew / test programs)
    exe_file: Option<Vec<u8>>,
    exe: Option<Vec<u8>>,
    disc: Option<String>,
    /// every disc of the game (an .m3u or multi-disc .pbp has several), and which one is in
    discs: Vec<String>,
    disc_now: usize,
    tty_line: String,
    cards: CardSaver,
}

impl Machine {
    fn new(bios: Vec<u8>, exe_file: Option<Vec<u8>>, disc: Option<String>) -> Self {
        Self::with_disc(bios, exe_file, disc, 0)
    }

    /// `disc_now`: which of the game's discs is in the drive (0 = the first)
    fn with_disc(bios: Vec<u8>, exe_file: Option<Vec<u8>>, disc: Option<String>, disc_now: usize) -> Self {
        let discs = match &disc {
            Some(d) => crate::disc::playlist(d).unwrap_or_else(|e| { eprintln!("[psxp] {e}"); vec![d.clone()] }),
            None => vec![],
        };
        let disc_now = disc_now.min(discs.len().saturating_sub(1));
        let mut m = Machine {
            cpu: Cpu::new(), bus: Bus::new(bios.clone()), bios,
            exe: exe_file.clone(), exe_file, disc, discs, disc_now, tty_line: String::new(),
            cards: CardSaver { paths: memcard_paths(), home: memcard_paths(), last_scan: None, last_busy: [None; 2], on_disk: [Vec::new(), Vec::new()] },
        };
        attach_memcards(&mut m.bus, &mut m.cards);
        if m.exe.is_some() { crate::note_fast_boot(&mut m.bus, &m.bios); }
        if let Some(d) = m.discs.get(m.disc_now).cloned() {
            if let Err(e) = insert_disc(&mut m.bus, &d) { eprintln!("[psxp] {e}"); }
            else if m.discs.len() > 1 { println!("[psxp] disc {} of {} is in: {} (F6 = swap discs)", m.disc_now + 1, m.discs.len(), disc_name(&d)); }
        }
        m
    }

    /// A save state of the whole console right now (see state.rs for the file format).
    fn save_state(&self) -> Vec<u8> {
        use crate::state::{piece, Snap};
        let mut body = Vec::new();
        piece(&mut body, "cpu", |o| self.cpu.save(o));
        piece(&mut body, "bus", |o| self.bus.save(o));
        // which of the game's discs is in, and whether a PS-EXE is still waiting to start
        piece(&mut body, "disc_now", |o| (self.disc_now as u32).save(o));
        piece(&mut body, "exe_waiting", |o| self.exe.is_some().save(o));
        crate::state::to_file(&body)
    }

    /// Go back to a save state. The disc stays the game you're playing (if the state was
    /// made with another of its discs in, that one goes in).
    fn load_state(&mut self, file: &[u8]) -> Result<(), String> {
        use crate::state::{find, pieces, Snap};
        let body = crate::state::from_file(file)?;
        let list = pieces(&body);
        let (Some(cpu), Some(bus)) = (find(&list, "cpu"), find(&list, "bus")) else {
            return Err("that save state has no console in it".into());
        };
        self.cards.update(&mut self.bus, true); // a save that's still waiting goes to the card first
        // start from a freshly switched-on console, then put every saved value in
        let mut cpu_now = Cpu::new();
        let mut bus_now = Bus::new(self.bios.clone());
        std::mem::swap(&mut bus_now.cdrom.disc, &mut self.bus.cdrom.disc);
        std::mem::swap(&mut bus_now.pad, &mut self.bus.pad); // keeps the memory cards plugged in
        cpu_now.load(cpu);
        bus_now.load(bus);
        self.cpu = cpu_now;
        self.bus = bus_now;
        let mut disc_now = self.disc_now as u32;
        if let Some(d) = find(&list, "disc_now") { disc_now.load(d); }
        if disc_now as usize != self.disc_now && (disc_now as usize) < self.discs.len() {
            self.disc_now = disc_now as usize;
            let d = self.discs[self.disc_now].clone();
            if let Err(e) = insert_disc(&mut self.bus, &d) { eprintln!("[psxp] {e}"); }
        }
        let mut waiting = false;
        if let Some(d) = find(&list, "exe_waiting") { waiting.load(d); }
        self.exe = if waiting { self.exe_file.clone() } else { None };
        self.tty_line.clear();
        Ok(())
    }

    /// Like pressing the console's reset button (F2). The disc that's in stays in.
    fn reset(&mut self) {
        self.cards.update(&mut self.bus, true); // don't lose a save that's still waiting
        *self = Machine::with_disc(std::mem::take(&mut self.bios), self.exe_file.take(), self.disc.take(), self.disc_now);
    }

    /// F6: open the lid, take the disc out, put the game's next disc in, shut the lid
    /// (the drive does the waiting: about a second with the lid open).
    fn swap_disc(&mut self) {
        if self.bus.cdrom.lid_is_open() { println!("[psxp] the lid is already open (a swap is in progress)"); return; }
        if self.discs.is_empty() {
            println!("[psxp] lid opened and closed (no disc)");
            self.bus.cdrom.swap_disc(None);
            return;
        }
        self.disc_now = (self.disc_now + 1) % self.discs.len();
        let next = self.discs[self.disc_now].clone();
        match crate::disc::open(&next) {
            Ok(d) => {
                println!("[psxp] lid open; putting in disc {} of {}: {}", self.disc_now + 1, self.discs.len(), disc_name(&next));
                self.bus.cdrom.swap_disc(Some(d));
            }
            Err(e) => {
                eprintln!("[psxp] couldn't open disc {} ({}): {e}; the lid is left open with no disc", self.disc_now + 1, disc_name(&next));
                self.bus.cdrom.open_lid();
            }
        }
    }

    /// Run until the GPU starts its next vertical blank: one TV frame.
    fn run_frame(&mut self) {
        let start = self.bus.gpu.frame;
        // PSXP_BIOS_TRACE=1: list every BIOS function call (like the test runner does)
        static TRACE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("PSXP_BIOS_TRACE").is_some());
        let trace = *TRACE;
        // safety net: a frame is ~286,000 instructions, so this is way more than enough
        for _ in 0..4_000_000 {
            if self.bus.gpu.frame != start { break; }
            let pc = self.cpu.pc & 0x1fff_ffff;
            // BIOS putchar (A(3Ch) / B(3Dh)): show what it prints, a line at a time
            if trace && (pc == 0xa0 || pc == 0xb0 || pc == 0xc0) && !(self.cpu.regs[9] == 0x3c || self.cpu.regs[9] == 0x3d) {
                let r = &self.cpu.regs;
                eprintln!("[bios] {:X}({:02X}h) a0={:08x} a1={:08x} a2={:08x} a3={:08x} ra={:08x} frame {}", pc >> 4, r[9], r[4], r[5], r[6], r[7], r[31], self.bus.gpu.frame);
            }
            let putchar = (pc == 0xa0 && self.cpu.regs[9] == 0x3c || pc == 0xb0 && self.cpu.regs[9] == 0x3d).then(|| self.cpu.regs[4] as u8 as char);
            // the BIOS jumps to its shell here when it's ready: that's when an EXE can start
            if pc == 0x0003_0000 {
                if let Some(e) = self.exe.take() { crate::load_exe(&e, &mut self.cpu, &mut self.bus); }
            }
            // (the CPU tells the bus how many cycles each instruction took)
            self.cpu.step(&mut self.bus);
            // (only if an interrupt didn't cut in first: see main.rs interrupted_at)
            if let Some(c) = putchar.filter(|_| !crate::interrupted_at(&self.cpu, pc)) {
                if c == '\n' { println!("[tty] {}", self.tty_line); self.tty_line.clear(); }
                else if self.tty_line.len() < 200 { self.tty_line.push(c); }
            }
        }
    }
}

// ======================================================================================
// Sound: keep the queue steady
// ======================================================================================

/// The game makes sound at its own speed and the speakers play it at theirs. Normally the
/// game runs at exactly the real PS1's 59.29 frames a second, so the two only differ by the
/// tiny error between the PC's clock and the sound card's clock. We stretch or squeeze the
/// sound by at most `max_bend` to keep about 60 ms waiting in the queue: never empty
/// (crackles) and never piling up (delay). Stretching sound also bends its pitch, so the
/// normal limit is 0.3% (about 5 cents, too little to hear). If the queue still runs low
/// (the PC fell behind, or the window was busy opening), we play a moment of silence instead
/// of bending the pitch. Only --vsync-lock (which runs the game ~1.2% fast on a 60 Hz screen)
/// allows more bend, because it has to.
struct AudioSync {
    pos: f64,       // where we are between input samples
    prev: [f32; 2], // the last input sample, for blending into the next batch
    drift: f64,     // slow correction that learns the long-term speed difference
    buf: Vec<i16>,
}

impl AudioSync {
    fn new() -> Self { AudioSync { pos: -1.0, prev: [0.0; 2], drift: 0.0, buf: Vec::new() } }

    /// Decide how much to stretch, based on how full the queue is. Never more than
    /// `max_bend` either way (0.003 = 0.3%, about 5 cents of pitch).
    fn ratio(&mut self, queued: usize, max_bend: f64) -> f64 {
        let target = AUDIO_RATE as f64 * AUDIO_TARGET_SECS;
        let err = ((target - queued as f64) / target).clamp(-1.0, 1.0);
        self.drift = (self.drift + err * 0.0002).clamp(-max_bend, max_bend);
        (1.0 + err * 0.005 + self.drift).clamp(1.0 - max_bend, 1.0 + max_bend)
    }

    /// Stretch `input` (stereo) by `ratio` (output samples per input sample).
    fn resample(&mut self, input: &[i16], ratio: f64) -> &[i16] {
        self.buf.clear();
        let n = input.len() / 2;
        if n == 0 { return &self.buf; }
        let step = 1.0 / ratio;
        let at = |i: isize, ch: usize, prev: &[f32; 2]| if i < 0 { prev[ch] } else { input[i as usize * 2 + ch] as f32 };
        let mut p = self.pos;
        while p < (n - 1) as f64 {
            let i = p.floor() as isize;
            let t = (p - i as f64) as f32;
            for ch in 0..2 {
                let (a, b) = (at(i, ch, &self.prev), at(i + 1, ch, &self.prev));
                self.buf.push((a + (b - a) * t).round() as i16);
            }
            p += step;
        }
        self.pos = p - n as f64;
        self.prev = [input[(n - 1) * 2] as f32, input[(n - 1) * 2 + 1] as f32];
        &self.buf
    }
}

// ======================================================================================
// Options
// ======================================================================================

struct Options {
    target: Option<String>,
    /// "builtin" (PSXP's own BIOS), a BIOS file, or None = the usual choice (see load_bios)
    bios: Option<String>,
    /// keep the window invisible (testing / headless). Also means no speakers.
    hidden: bool,
    /// stop after this many frames
    frames: Option<u64>,
    /// save these frame numbers as pictures
    dump: Vec<u64>,
    dump_dir: std::path::PathBuf,
    /// save all the sound to this .wav file
    wav: Option<std::path::PathBuf>,
    /// run as fast as possible (for measuring speed)
    uncapped: bool,
    /// show exactly one game frame per screen refresh on a ~60 Hz screen: smoother motion,
    /// but the game runs ~1.2% fast (60 vs 59.29 fps) and its sound ~20 cents sharp. Off by
    /// default: normally the game runs at exactly the real PS1's speed.
    vsync_lock: bool,
    mute: bool,
    /// print the speed every second
    stats: bool,
    /// press F6 (swap discs) at these frame numbers (for testing without a keyboard)
    swap_at: Vec<u64>,
    /// picture shape: false = like a real TV (4:3, the default), true = "native": every PS1
    /// pixel square, so a 512x240 game looks twice as wide as it is tall. F7 flips it.
    native_aspect: bool,
    /// the game's name for save states (see game_key)
    game: String,
    /// scripted presses for testing without a keyboard: at frame N, hold these buttons for
    /// 6 frames, or press an F key ("600:start,900:cross+up,1500:F5")
    press: Vec<(u64, String)>,
}

/// `--aspect 4:3` or `--aspect native` (also "tv" / "square" / "1:1")
fn parse_aspect(v: &str) -> Result<bool, String> {
    match v.to_ascii_lowercase().as_str() {
        "4:3" | "tv" | "4/3" => Ok(false),
        "native" | "square" | "1:1" | "pixel" | "pixels" => Ok(true),
        _ => Err(format!("--aspect is 4:3 or native, not {v}")),
    }
}

fn env_on(name: &str) -> bool { std::env::var(name).map(|v| !v.is_empty() && v != "0").unwrap_or(false) }

impl Options {
    /// Settings come from flags (`--hidden`) or the same names as environment variables
    /// (`PSXP_HIDDEN=1`), whichever is easier.
    fn parse(args: &[String]) -> Result<Options, String> {
        let env = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
        let mut o = Options {
            target: None,
            bios: env("PSXP_BIOS"),
            hidden: env_on("PSXP_HIDDEN"),
            frames: env("PSXP_FRAMES").and_then(|v| v.parse().ok()),
            dump: env("PSXP_DUMP").map(|v| parse_list(&v)).unwrap_or_default(),
            dump_dir: env("PSXP_DUMP_DIR").map(Into::into).unwrap_or_else(|| ".".into()),
            wav: env("PSXP_PLAY_WAV").map(Into::into), // (PSXP_WAV is the SPU's own dump)
            uncapped: env_on("PSXP_UNCAPPED"),
            vsync_lock: env_on("PSXP_VSYNC_LOCK"),
            mute: env_on("PSXP_MUTE"),
            stats: env_on("PSXP_STATS"),
            swap_at: env("PSXP_SWAP_DISC").map(|v| parse_list(&v)).unwrap_or_default(),
            native_aspect: match env("PSXP_ASPECT") { Some(v) => parse_aspect(&v)?, None => false },
            game: String::new(),
            press: env("PSXP_PRESS").map(|v| parse_presses(&v)).unwrap_or_default(),
        };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
            match a.as_str() {
                "--hidden" => o.hidden = true,
                "--uncapped" => o.uncapped = true,
                "--vsync-lock" => o.vsync_lock = true,
                "--mute" => o.mute = true,
                "--stats" => o.stats = true,
                "--bios" => o.bios = Some(val()?),
                "--builtin" | "--psxp-bios" => o.bios = Some("builtin".into()),   // shortcut for --bios builtin
                "--frames" => o.frames = Some(val()?.parse().map_err(|_| "--frames needs a number")?),
                "--dump" => o.dump = parse_list(&val()?),
                "--dump-dir" => o.dump_dir = val()?.into(),
                "--wav" => o.wav = Some(val()?.into()),
                "--swap-disc" => o.swap_at = parse_list(&val()?),
                "--aspect" => o.native_aspect = parse_aspect(&val()?)?,
                "--press" => o.press = parse_presses(&val()?),
                s if s.starts_with("--") => return Err(format!("unknown option {s}")),
                s => o.target = Some(s.to_string()),
            }
        }
        o.game = game_key(o.target.as_deref());
        Ok(o)
    }
}

fn parse_presses(s: &str) -> Vec<(u64, String)> {
    s.split(',').filter_map(|e| { let (f, w) = e.split_once(':')?; Some((f.trim().parse().ok()?, w.trim().to_string())) }).collect()
}

fn parse_list(s: &str) -> Vec<u64> { s.split(',').filter_map(|x| x.trim().parse().ok()).collect() }

// ======================================================================================
// psxp play [disc-or-exe]
// ======================================================================================

pub fn play(args: &[String]) {
    let o = match Options::parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}\nusage: psxp play [D: | game.cue/.bin/.iso/.chd/.pbp/.m3u | game.exe] [--hidden] [--frames N] [--dump N,N,...] [--dump-dir DIR] [--wav FILE] [--uncapped] [--vsync-lock] [--mute] [--stats] [--bios builtin|FILE] [--aspect 4:3|native] [--press N:buttons|Fn,...]");
            std::process::exit(2);
        }
    };
    let bios = match crate::load_bios(o.bios.as_deref()) {
        Ok((b, name)) => { println!("[psxp] BIOS: {name}"); println!("[psxp] save state (F5 save, F9 load): {}", state_path(&o.game).display()); b }
        Err(e) => { eprintln!("{e}"); std::process::exit(1); }
    };

    // a PS-EXE starts after the BIOS boots; anything else is treated as a disc
    let (mut exe, mut disc) = (None, None);
    let mut title = "PSXP".to_string();
    if let Some(t) = &o.target {
        let bytes = if std::path::Path::new(t).is_file() { std::fs::read(t).ok() } else { None };
        match bytes {
            Some(b) if b.starts_with(b"PS-X EXE") => exe = Some(b),
            _ => disc = Some(t.clone()),
        }
        let name = std::path::Path::new(t).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| t.clone());
        title = format!("PSXP - {name}");
    }

    let platform = new_platform(&title, o.hidden);
    let mut p = match platform {
        Ok(p) => p,
        Err(e) => { eprintln!("couldn't open a window: {e}"); std::process::exit(1); }
    };
    run(&mut *p, Machine::new(bios, exe, disc), &o, &title);
}

#[cfg(windows)]
fn new_platform(title: &str, hidden: bool) -> Result<Box<dyn Platform>, String> {
    Ok(Box::new(win32::Win32::new(title, hidden)?))
}
#[cfg(not(windows))]
fn new_platform(_title: &str, _hidden: bool) -> Result<Box<dyn Platform>, String> {
    Err("there's no window/sound backend for this OS yet (macOS and Linux are planned)".into())
}

/// The main loop.
///
/// Pacing (when to run the next frame):
///   - Normally we run frames by the real PS1 clock (exactly 59.29 a second, like the real
///     console) and show the newest one at each screen refresh. On a 60 Hz screen that means
///     one frame is shown twice about every 1.4 seconds, but the game's speed and sound
///     pitch are exactly right.
///   - With --vsync-lock, on a ~60 Hz screen we run exactly one PS1 frame per screen refresh
///     instead: perfectly smooth motion, but the game runs ~1.2% fast and sounds ~20 cents
///     sharp (the sound is stretched to keep up).
fn run(p: &mut dyn Platform, mut m: Machine, o: &Options, title: &str) {
    let mut frame = Frame { pixels: Vec::new(), width: 0, height: 0, aspect: 4.0 / 3.0 };
    let mut events = Vec::new();
    let mut pads = Vec::new();
    let mut audio = AudioSync::new();
    let mut samples: Vec<i16> = Vec::new();
    let mut wav: Vec<i16> = Vec::new();
    let mut sample_debt = 0.0f64; // for making exactly the right amount of silence
    let has_audio = p.audio_queued().is_some();
    if has_audio {
        // a little silence up front so the speakers never start out empty
        p.audio_write(&vec![0i16; (AUDIO_RATE as f64 * AUDIO_TARGET_SECS) as usize * 2]);
    }

    let frame_secs = 1.0 / NTSC_FPS;
    // time between screen refreshes: what the OS says, or else measured (smoothed)
    let mut refresh = p.refresh_rate().map_or(1.0 / 60.0, |hz| 1.0 / hz);
    let mut os_refresh = p.refresh_rate().is_some();
    let mut slow_frames = 0u64; // times we fell so far behind that we skipped ahead
    let mut last_vsync = Instant::now();
    let mut clock_start = Instant::now();
    let mut by_clock: u64 = 0;
    let start = Instant::now();
    let (mut emulated, mut shown, mut locked_frames) = (0u64, 0u64, 0u64);
    let mut title_timer = Instant::now();
    let mut title_frames = 0u64;
    let (mut busy, mut worst) = (Duration::ZERO, Duration::ZERO); // time spent emulating (for --stats)
    // picture shape (F7 flips it), and a note shown in the title bar for a moment after
    let mut native = o.native_aspect;
    let mut note: Option<(&str, Instant)> = None;

    'main: loop {
        events.clear();
        p.poll(&mut events);
        // scripted F keys (--press 1500:F5)
        for (f, w) in &o.press {
            if *f == emulated {
                if let Some(n) = w.strip_prefix(['F', 'f']).and_then(|n| n.parse().ok()) { events.push(Event::KeyDown { key: Key::F(n), alt: false }); }
            }
        }
        for e in &events {
            match *e {
                Event::Quit | Event::KeyDown { key: Key::Escape, .. } => break 'main,
                Event::KeyDown { key: Key::F(11), .. } | Event::KeyDown { key: Key::Enter, alt: true } => p.toggle_fullscreen(),
                Event::KeyDown { key: Key::F(2), .. } => { m.reset(); println!("[psxp] reset"); }
                // F3: the DualShock's ANALOG button (switches the red light / analog sticks on and off)
                Event::KeyDown { key: Key::F(3), .. } => m.bus.pad.press_analog_button(0),
                // F6: swap to the game's next disc (open the lid, change discs, close it)
                Event::KeyDown { key: Key::F(6), .. } => m.swap_disc(),
                // F7: TV-shaped picture (4:3) <-> native square pixels
                Event::KeyDown { key: Key::F(7), .. } => {
                    native = !native;
                    let what = if native { "picture: native pixels (F7 = 4:3 TV shape)" } else { "picture: 4:3 TV shape (F7 = native pixels)" };
                    println!("[psxp] {what}");
                    p.set_title(&format!("{title}  - {what}"));
                    note = Some((what, Instant::now()));
                }
                // F5: save the moment; F9: go back to it (one save state per game)
                Event::KeyDown { key: Key::F(5), .. } => {
                    let path = state_path(&o.game);
                    let res = std::fs::create_dir_all(path.parent().unwrap()).and_then(|_| std::fs::write(&path, m.save_state()));
                    let what = match res { Ok(()) => "state saved (F9 = load it)", Err(_) => "couldn't save the state" };
                    println!("[psxp] {what}: {}", path.display());
                    p.set_title(&format!("{title}  - {what}"));
                    note = Some((what, Instant::now()));
                }
                Event::KeyDown { key: Key::F(9), .. } => {
                    let path = state_path(&o.game);
                    let what = match std::fs::read(&path).map_err(|_| "there's no saved state for this game yet (F5 saves one)".to_string()).and_then(|f| m.load_state(&f)) {
                        Ok(()) => { samples.clear(); "state loaded" }
                        Err(e) => { println!("[psxp] {e}"); "couldn't load the state" }
                    };
                    println!("[psxp] {what}: {}", path.display());
                    p.set_title(&format!("{title}  - {what}"));
                    note = Some((what, Instant::now()));
                }
                _ => {}
            }
        }

        // how many frames to run this time around
        let locked = o.vsync_lock && !o.uncapped && (refresh - frame_secs).abs() < 0.0004;
        let due = if o.uncapped { 1 } else if locked {
            clock_start = Instant::now(); by_clock = 0;
            1
        } else {
            let want = (clock_start.elapsed().as_secs_f64() * NTSC_FPS) as u64;
            if want > by_clock + 3 { by_clock = want - 1; slow_frames += 1; } // fell way behind (window dragged? disc busy?): don't fast-forward
            let n = want - by_clock.min(want);
            by_clock += n;
            n
        };

        for _ in 0..due {
            let mut input = read_input(p, &mut pads);
            // scripted buttons (--press 600:start): held for 6 frames
            for (f, w) in &o.press {
                if (*f..f + 6).contains(&emulated) { input[0].0 |= crate::pad::button::parse_list(w); }
            }
            for (port, (b, s)) in input.iter().enumerate() { send_pad(&mut m.bus, port, *b, *s); }
            let t = Instant::now();
            m.run_frame();
            let took = t.elapsed();
            busy += took;
            worst = worst.max(took);
            emulated += 1;
            for (port, pad) in pads.iter().take(2).enumerate() {
                let (small, big) = m.bus.pad.rumble(port);
                p.set_rumble(pad.id, small, big);
            }
            if locked { locked_frames += 1; }

            // sound for this frame (if the SPU made none, play silence so the timing stays right)
            samples.clear();
            take_audio(&mut m.bus, &mut samples);
            sample_debt += AUDIO_RATE as f64 / NTSC_FPS;
            if samples.is_empty() { samples.resize(sample_debt as usize * 2, 0); }
            sample_debt -= (samples.len() / 2) as f64;
            if o.wav.is_some() { wav.extend_from_slice(&samples); }
            if o.mute { samples.iter_mut().for_each(|s| *s = 0); }
            if let Some(q) = p.audio_queued() {
                // running low (fell behind, or the window was busy): a moment of silence
                // rather than stretching the sound (which would lower its pitch)
                let low = (AUDIO_RATE as f64 * AUDIO_TARGET_SECS * 0.25) as usize;
                if q < low { p.audio_write(&vec![0i16; (low * 2 - q) * 2]); }
                let r = audio.ratio(q.max(low * 2), if locked { 0.02 } else { 0.003 });
                let out = audio.resample(&samples, r);
                p.audio_write(out);
            }

            if o.swap_at.contains(&emulated) { m.swap_disc(); }
            if o.dump.contains(&emulated) {
                display_frame(&m.bus.gpu, &mut frame);
                let path = o.dump_dir.join(format!("frame_{emulated:05}.png"));
                match write_png(&path, &frame) {
                    Ok(()) => println!("[psxp] saved frame {emulated} ({}x{}) to {}", frame.width, frame.height, path.display()),
                    Err(e) => eprintln!("[psxp] couldn't save {}: {e}", path.display()),
                }
            }
            if o.frames.is_some_and(|n| emulated >= n) { break 'main; }
        }

        m.cards.update(&mut m.bus, false);
        m.cards.scan_sd(&mut m.bus);
        if due > 0 {
            display_frame(&m.bus.gpu, &mut frame);
            // native: every PS1 pixel square (screenshots are always raw pixels either way)
            if native && frame.height > 0 { frame.aspect = frame.width as f32 / frame.height as f32; }
            p.present(&frame);
            shown += 1;
        }

        title_frames += due;
        if title_timer.elapsed() >= Duration::from_secs(1) {
            let fps = title_frames as f64 / title_timer.elapsed().as_secs_f64();
            match note {
                Some((what, t)) if t.elapsed() < Duration::from_secs(3) => p.set_title(&format!("{title}  ({fps:.1} fps) - {what}")),
                _ => { note = None; p.set_title(&format!("{title}  ({fps:.1} fps)")); }
            }
            if o.stats {
                let pct = busy.as_secs_f64() / title_timer.elapsed().as_secs_f64() * 100.0;
                println!("[psxp] frame {emulated}: {fps:.1} fps, emulating {pct:.0}% of the time, slowest frame {:.1} ms", worst.as_secs_f64() * 1000.0);
            }
            (busy, worst) = (Duration::ZERO, Duration::ZERO);
            // the window may have moved to another screen
            if let Some(hz) = p.refresh_rate() { refresh = 1.0 / hz; os_refresh = true; }
            title_timer = Instant::now();
            title_frames = 0;
        }

        if o.uncapped { continue; }
        if p.wait_vsync() {
            let now = Instant::now();
            let gap = (now - last_vsync).as_secs_f64();
            last_vsync = now;
            if gap < 0.001 { std::thread::sleep(Duration::from_millis(2)); } // minimized: no refresh to wait for
            else if !os_refresh { refresh = refresh * 0.95 + gap.min(0.05) * 0.05; }
        } else {
            // no vsync available: sleep until the next frame is due
            refresh = 0.0;
            os_refresh = false;
            let next = (by_clock + 1) as f64 / NTSC_FPS;
            let wait = next - clock_start.elapsed().as_secs_f64();
            if wait > 0.0 { std::thread::sleep(Duration::from_secs_f64(wait.min(0.05))); }
        }
    }

    m.cards.update(&mut m.bus, true); // save anything still waiting before we go
    for pad in &pads { p.set_rumble(pad.id, 0, 0); }
    let secs = start.elapsed().as_secs_f64();
    println!(
        "[psxp] {emulated} frames in {secs:.2}s = {:.2} fps (real PS1: {NTSC_FPS:.2}), {shown} shown, screen refresh {:.1} Hz, {}",
        emulated as f64 / secs,
        if refresh > 0.0 { 1.0 / refresh } else { 0.0 },
        if o.uncapped { "uncapped".to_string() } else if locked_frames * 2 > emulated { "vsync-locked".to_string() } else { "clock-paced".to_string() },
    );
    if slow_frames > 0 { println!("[psxp] fell behind real time {slow_frames} times (skipped ahead instead of fast-forwarding)"); }
    if !has_audio { println!("[psxp] no sound device opened{}", if o.hidden { " (hidden mode)" } else { "" }); }
    if let Some(path) = &o.wav {
        match write_wav(path, &wav) {
            Ok(()) => println!("[psxp] saved {:.1}s of sound to {}", wav.len() as f64 / 2.0 / AUDIO_RATE as f64, path.display()),
            Err(e) => eprintln!("[psxp] couldn't save {}: {e}", path.display()),
        }
    }
}

// ======================================================================================
// Saving pictures (PNG) and sound (WAV) without any libraries
// ======================================================================================

/// A PNG with "stored" (uncompressed) zlib blocks: bigger than a normal PNG, but every
/// image viewer opens it and it's only a few lines to write.
pub fn write_png(path: &std::path::Path, f: &Frame) -> std::io::Result<()> {
    let mut raw = Vec::with_capacity((f.width * 3 + 1) * f.height);
    for row in f.pixels.chunks(f.width.max(1)) {
        raw.push(0); // filter: none
        for &p in row { raw.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]); }
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push((i + 1 == blocks.len()) as u8);
        let n = b.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw { a = (a + x as u32) % 65521; b = (b + a) % 65521; }
    z.extend_from_slice(&(b << 16 | a).to_be_bytes());

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let chunk = |png: &mut Vec<u8>, kind: &[u8], data: &[u8]| {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = png.len();
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        let crc = crc32(&png[start..]);
        png.extend_from_slice(&crc.to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(f.width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(f.height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &z);
    chunk(&mut png, b"IEND", &[]);
    std::fs::write(path, png)
}

fn crc32(d: &[u8]) -> u32 {
    let mut c = !0u32;
    for &x in d {
        c ^= x as u32;
        for _ in 0..8 { c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 }; }
    }
    !c
}

/// A standard 44.1 kHz stereo 16-bit .wav file.
pub fn write_wav(path: &std::path::Path, s: &[i16]) -> std::io::Result<()> {
    let bytes = (s.len() * 2) as u32;
    let mut w = Vec::with_capacity(44 + bytes as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + bytes).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // plain PCM
    w.extend_from_slice(&2u16.to_le_bytes()); // stereo
    w.extend_from_slice(&AUDIO_RATE.to_le_bytes());
    w.extend_from_slice(&(AUDIO_RATE * 4).to_le_bytes());
    w.extend_from_slice(&4u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&bytes.to_le_bytes());
    for x in s { w.extend_from_slice(&x.to_le_bytes()); }
    std::fs::write(path, w)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Our own BIOS and a test program (memory cards: see memcard_paths, tests use a temp
    /// folder, never the real cards).
    fn machine(exe: &str) -> Machine {
        let (bios, _) = crate::load_bios(Some("builtin")).unwrap();
        let exe = std::fs::read(exe).unwrap();
        Machine::new(bios, Some(exe), None)
    }

    fn picture(m: &Machine) -> Frame {
        let mut f = Frame { pixels: Vec::new(), width: 0, height: 0, aspect: 0.0 };
        display_frame(&m.bus.gpu, &mut f);
        f
    }

    /// Save in the middle of a running program, keep going, then load the state into a
    /// brand-new console and run the same frames: every frame, all of RAM, VRAM and sound RAM
    /// must come out identical. gpu/animated-triangle spins a shaded triangle (the picture
    /// changes every frame); gpu/bandwidth keeps DMA, timers and GPU drawing timing busy.
    #[test]
    fn save_state_replays_pixel_for_pixel() {
        // (our BIOS's boot screen takes about 420 frames, then the program starts)
        replay("tests/roms/gpu/animated-triangle/animated-triangle.exe", 600, true);
        replay("tests/roms/gpu/bandwidth/bandwidth.exe", 560, false); // drawing rectangles by then
    }

    fn replay(exe: &str, save_at: u32, moving: bool) {
        let mut a = machine(exe);
        for _ in 0..save_at { a.run_frame(); }
        let state = a.save_state();
        let mut b = machine(exe);
        b.load_state(&state).unwrap();
        let first = picture(&a);
        let mut changed = false;
        for f in 0..90 {
            a.run_frame();
            b.run_frame();
            let (pa, pb) = (picture(&a), picture(&b));
            assert!(pa.width == pb.width && pa.pixels == pb.pixels, "{exe}: frame {f} after loading differs");
            changed |= pa.pixels != first.pixels;
        }
        assert!(changed || !moving, "{exe}: the picture should be moving");
        assert!(a.bus.ram == b.bus.ram, "RAM differs");
        assert!(a.bus.gpu.raster.vram == b.bus.gpu.raster.vram, "VRAM differs");
        assert!(a.bus.spu.ram == b.bus.spu.ram, "sound RAM differs");
        assert_eq!(a.bus.now, b.bus.now);
        assert_eq!(a.cpu.pc, b.cpu.pc);
        // and saving again gives the very same file
        assert!(a.save_state() == b.save_state(), "the two consoles' states differ");
    }

    /// THE PROMISE (see state.rs): a version-1 state, kept in the repo forever, still loads
    /// and puts back exactly the picture it was saved with.
    #[test]
    fn version_1_states_still_load() {
        let file = std::fs::read("tests/states/v1.state").unwrap();
        let mut m = machine("tests/roms/gpu/animated-triangle/animated-triangle.exe");
        m.load_state(&file).unwrap();
        let sum = m.bus.gpu.raster.vram.iter().fold(0u64, |h, &p| h.wrapping_mul(31).wrapping_add(p as u64));
        assert_eq!(sum, V1_VRAM_SUM, "VRAM after loading the v1 state");
        for _ in 0..30 { m.run_frame(); }
    }
    const V1_VRAM_SUM: u64 = 14106373345537654799;

    /// How tests/states/v1.state was made (run by hand with --ignored, never again: that
    /// file must stay exactly as version 1 wrote it).
    #[test]
    #[ignore]
    fn make_v1_state() {
        let mut m = machine("tests/roms/gpu/animated-triangle/animated-triangle.exe");
        for _ in 0..600 { m.run_frame(); }
        std::fs::create_dir_all("tests/states").unwrap();
        std::fs::write("tests/states/v1.state", m.save_state()).unwrap();
        let sum = m.bus.gpu.raster.vram.iter().fold(0u64, |h, &p| h.wrapping_mul(31).wrapping_add(p as u64));
        println!("V1_VRAM_SUM = {sum}");
    }
}
