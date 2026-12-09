//! The controller ports ("SIO0", the joypad serial port) and the things plugged into them.
//!
//! The PS1 talks to controllers and memory cards one byte at a time over a tiny serial
//! cable. Every byte the console sends, the device sends one back AT THE SAME TIME
//! (like two people swapping notes). The console picks a port by pulling that port's
//! "select" wire low (we call it DTR, CTRL bit 1; CTRL bit 13 says which port).
//! The first byte after selecting says who should answer:
//!   01h = the controller,  81h = the memory card
//! After each byte, if the device wants MORE bytes, it pulls its "/ACK" wire low for a
//! moment. That wire can raise interrupt 7, which is how the BIOS knows to send the next
//! byte. On the LAST byte the device stays quiet, and that's how the console knows
//! the message is over.
//!
//! Registers (each port block is 16 bytes; 1F801040 = SIO0, 1F801050 = SIO1):
//!   +0 DATA  write = send a byte, read = take a received byte out of the 8-byte RX FIFO
//!   +4 STAT  status flags (read only)
//!   +8 MODE  bit speed multiplier, bits per byte (always 8 for pads)
//!   +A CTRL  enable bits, port select, interrupt enables, acknowledge/reset
//!   +E BAUD  how many CPU cycles each bit takes (the BIOS uses 88h = about 250,000 bits/sec)
//! SIO1 (the link-cable serial port on the back of old PS1s) is just a harmless stand-in here.

// Parts of the API below are for the frontend (window/input) and aren't called by it yet.
#![allow(dead_code, unused_imports)]

mod memcard;
pub use memcard::{CARD_SIZE, MemCard, formatted_card, save_card_file};

/// Button bits for `set_buttons`. 1 = held down. (On the real wire it's the other way
/// around, 0 = pressed; we flip it when sending.) The order is the PS1's own order.
pub mod button {
    pub const SELECT: u16 = 1 << 0;
    pub const L3: u16 = 1 << 1; // pushing the left stick in (analog mode only)
    pub const R3: u16 = 1 << 2; // pushing the right stick in (analog mode only)
    pub const START: u16 = 1 << 3;
    pub const UP: u16 = 1 << 4;
    pub const RIGHT: u16 = 1 << 5;
    pub const DOWN: u16 = 1 << 6;
    pub const LEFT: u16 = 1 << 7;
    pub const L2: u16 = 1 << 8;
    pub const R2: u16 = 1 << 9;
    pub const L1: u16 = 1 << 10;
    pub const R1: u16 = 1 << 11;
    pub const TRIANGLE: u16 = 1 << 12;
    pub const CIRCLE: u16 = 1 << 13;
    pub const CROSS: u16 = 1 << 14;
    pub const SQUARE: u16 = 1 << 15;

    /// Turns "start", "cross", "up"... into its bit (for the PSXP_PAD test variable).
    pub fn from_name(name: &str) -> Option<u16> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "select" => SELECT, "l3" => L3, "r3" => R3, "start" => START,
            "up" => UP, "right" => RIGHT, "down" => DOWN, "left" => LEFT,
            "l2" => L2, "r2" => R2, "l1" => L1, "r1" => R1,
            "triangle" => TRIANGLE, "circle" => CIRCLE, "cross" | "x" => CROSS, "square" => SQUARE,
            _ => return None,
        })
    }

    /// "start,cross" or "start+cross" -> both bits together.
    pub fn parse_list(list: &str) -> u16 {
        list.split([',', '+', ' ']).filter(|s| !s.is_empty()).filter_map(from_name).fold(0, |a, b| a | b)
    }
}

/// What's plugged into a controller port.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PadKind {
    /// Nothing plugged in: the port never answers.
    None,
    /// The original digital pad (ID 5A41h). No sticks, no rumble.
    Digital,
    /// DualShock (SCPH-1200): starts in digital mode like a normal pad; the ANALOG
    /// button or the game can switch on the sticks (ID 5A73h). Has two rumble motors.
    DualShock,
}

// ---- timing (in CPU cycles; the CPU runs at 33,868,800 cycles per second) ----
/// How long after a byte finishes a controller pulls /ACK low (roughly 10 microseconds).
const PAD_ACK_DELAY: u32 = 340;
/// Memory cards answer a bit slower: their interrupt shows up about 1500 cycles after the
/// byte STARTED, and a byte at normal speed takes 1088, so about 410 after it ends.
const CARD_ACK_DELAY: u32 = 410;
/// How long /ACK stays low once it goes low: about 2 microseconds. (psx-spx says "at least
/// 2 us, around 100 cycles". We use the short end because of a race we saw with Sony's own
/// BIOS: while /ACK is low the interrupt flag can't be cleared, and when another interrupt
/// (say the CD-ROM's) already has the CPU inside the BIOS's interrupt code, the BIOS gets to
/// the memory card's "got it" only ~80 cycles after /ACK went low. With a 100-cycle pulse that
/// "got it" was lost, the next byte never interrupted, and Spyro's memory card reads timed out
/// every few dozen sectors. Real consoles don't do that, so the real pulse must be shorter
/// than ~80 cycles.)
const ACK_LOW_TIME: u32 = 68;

/// Who is answering the console's bytes on the selected port right now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Talking {
    /// Port just selected: waiting for the address byte (01h or 81h).
    Nobody,
    Pad,
    Card,
    /// The address byte didn't match anything plugged in, so everyone stays quiet.
    Ignoring,
}

/// One controller (digital pad or DualShock). Plain fields so save states can copy it.
#[derive(Clone, Debug)]
pub struct Controller {
    pub kind: PadKind,
    /// Buttons held right now (see `button`), 1 = held.
    pub buttons: u16,
    /// The sticks: right X, right Y, left X, left Y. 00h = left/up, 80h = middle, FFh = right/down.
    pub sticks: [u8; 4],
    /// Analog mode on (the red ANALOG light). DualShocks start with it off.
    pub analog: bool,
    /// The game locked the ANALOG button so the player can't flip modes.
    pub analog_locked: bool,
    /// "Config mode": the special mode games use to set up rumble and analog mode.
    pub config: bool,
    /// Once a game has used config mode, the old one-motor rumble trick stops working.
    pub config_used: bool,
    /// Which bytes of the read command drive which motor (set by command 4Dh).
    /// 00h = small motor, 01h = big motor, FFh = nothing. Starts as all FFh.
    pub rumble_map: [u8; 6],
    /// Rumble right now: small (right) motor is only on/off (0 or FFh), big (left) is 00h..FFh.
    pub motor_small: u8,
    pub motor_large: u8,
    // ---- where we are in the current message ----
    step: u8,      // how many bytes after the address byte we've swapped
    cmd: u8,       // the command byte (42h = read buttons, 43h = config, ...)
    len: u8,       // how many bytes our answer has (after the address byte)
    reply: [u8; 8],
    old_xx: u8,    // remembered byte for the old rumble method
}

impl Controller {
    pub fn new(kind: PadKind) -> Self {
        Controller {
            kind,
            buttons: 0,
            sticks: [0x80; 4],
            analog: false,
            analog_locked: false,
            config: false,
            config_used: false,
            rumble_map: [0xff; 6],
            motor_small: 0,
            motor_large: 0,
            step: 0,
            cmd: 0,
            len: 0,
            reply: [0; 8],
            old_xx: 0,
        }
    }

    /// The pad was just addressed with 01h: get ready for a new command.
    fn start(&mut self) { self.step = 0; self.len = 0; }

    /// Swap one byte. Returns (our answer, do we want another byte?).
    fn exchange(&mut self, tx: u8) -> (u8, bool) {
        self.step = self.step.saturating_add(1);
        let i = self.step;
        if i == 1 { self.begin_command(tx); }
        if i > self.len { return (0xff, false); }
        let out = self.reply[(i - 1) as usize];
        self.parameter(i, tx);
        (out, i < self.len)
    }

    /// The buttons as they go over the wire (0 = pressed). In digital mode the L3/R3
    /// bits always say "not pressed", because a digital pad doesn't have them.
    fn wire_buttons(&self, with_sticks: bool) -> [u8; 2] {
        let mut held = self.buttons;
        if !with_sticks { held &= !(button::L3 | button::R3); }
        let w = !held;
        [w as u8, (w >> 8) as u8]
    }

    /// Fill in our whole answer as soon as we know the command.
    fn begin_command(&mut self, cmd: u8) {
        self.cmd = cmd;
        self.reply = [0; 8];
        self.len = 0;
        match (self.kind, self.config) {
            (PadKind::None, _) => {}
            (PadKind::Digital, _) => {
                // 42h = read buttons. (43h is a DualShock thing; a digital pad just answers
                // it like a normal read, which is how games tell the two apart.)
                if cmd == 0x42 || cmd == 0x43 {
                    let b = self.wire_buttons(false);
                    self.reply[..4].copy_from_slice(&[0x41, 0x5a, b[0], b[1]]);
                    self.len = 4;
                }
            }
            (PadKind::DualShock, false) => {
                // Normal mode only knows 42h (read) and 43h (read + maybe enter config mode).
                if cmd == 0x42 || cmd == 0x43 {
                    let b = self.wire_buttons(self.analog);
                    if self.analog {
                        let s = self.sticks;
                        self.reply = [0x73, 0x5a, b[0], b[1], s[0], s[1], s[2], s[3]];
                        self.len = 8;
                    } else {
                        self.reply[..4].copy_from_slice(&[0x41, 0x5a, b[0], b[1]]);
                        self.len = 4;
                    }
                }
            }
            (PadKind::DualShock, true) => {
                // In config mode every answer is 9 bytes long and starts with F3h 5Ah.
                self.reply[0] = 0xf3;
                self.reply[1] = 0x5a;
                self.len = 8;
                match cmd {
                    // read buttons AND sticks, even in digital mode
                    0x42 => {
                        let b = self.wire_buttons(true);
                        let s = self.sticks;
                        self.reply[2..8].copy_from_slice(&[b[0], b[1], s[0], s[1], s[2], s[3]]);
                    }
                    // "what are you?": type 01h = PS1 analog pad, then the LED (analog) state
                    0x45 => self.reply[2..8].copy_from_slice(&[0x01, 0x02, self.analog as u8, 0x02, 0x01, 0x00]),
                    0x47 => self.reply[2..8].copy_from_slice(&[0x00, 0x00, 0x02, 0x00, 0x01, 0x00]),
                    // rumble setup: answer with the OLD settings while the new ones arrive
                    0x4d => self.reply[2..8].copy_from_slice(&self.rumble_map),
                    // 43h, 44h and the unused commands answer with zeros;
                    // 46h, 48h and 4Ch fill theirs in once the parameter byte arrives
                    _ => {}
                }
            }
        }
    }

    /// Handle the bytes the console sends AFTER the command byte (step 2 onward).
    fn parameter(&mut self, i: u8, tx: u8) {
        if self.kind != PadKind::DualShock { return; }
        match (self.config, self.cmd) {
            // reading buttons also carries the rumble motor speeds
            (_, 0x42) if i >= 3 => self.motor_byte(i, tx),
            (false, 0x43) if i == 3 => {
                if tx == 1 { self.config = true; self.config_used = true; }
            }
            (true, 0x43) if i == 3 => {
                if tx == 0 { self.config = false; }
            }
            // 44h: set analog mode (00h = off, 01h = on), then lock/unlock the ANALOG button
            (true, 0x44) if i == 3 => {
                if tx == 0 { self.analog = false; }
                if tx == 1 { self.analog = true; }
            }
            (true, 0x44) if i == 4 => self.analog_locked = tx & 3 == 3,
            (true, 0x46) if i == 3 => {
                let v = match tx { 0 => [1, 2, 0, 0x0a], 1 => [1, 1, 1, 0x14], _ => [0; 4] };
                self.reply[4..8].copy_from_slice(&v);
            }
            (true, 0x48) if i == 3 => self.reply[6] = (tx <= 1) as u8,
            (true, 0x4c) if i == 3 => self.reply[5] = match tx { 0 => 4, 1 => 7, _ => 0 },
            (true, 0x4d) if (3..=8).contains(&i) => self.rumble_map[(i - 3) as usize] = tx,
            _ => {}
        }
    }

    /// One of the bytes 4..9 of a read command, which can control the rumble motors.
    fn motor_byte(&mut self, i: u8, tx: u8) {
        let slot = (i - 3) as usize;
        if slot >= 6 { return; }
        if !self.config_used && self.rumble_map == [0xff; 6] {
            // The old way (one motor): byte 4 must be 40h..7Fh AND byte 5 must be odd.
            if i == 3 { self.old_xx = tx; }
            if i == 4 { self.motor_small = if self.old_xx & 0xc0 == 0x40 && tx & 1 == 1 { 0xff } else { 0 }; }
            return;
        }
        match self.rumble_map[slot] {
            0x00 => self.motor_small = if tx & 1 != 0 { 0xff } else { 0 },
            0x01 => self.motor_large = tx,
            _ => {}
        }
    }

    /// The player pressed the ANALOG button: flip analog mode (unless the game locked it).
    /// Like the real pad, this also stops and re-locks the rumble motors.
    pub fn press_analog_button(&mut self) {
        if self.kind != PadKind::DualShock || self.analog_locked { return; }
        self.analog = !self.analog;
        self.motor_small = 0;
        self.motor_large = 0;
        self.rumble_map = [0xff; 6];
    }
}

/// The joypad serial port (SIO0) plus SIO1's harmless stand-in.
#[derive(Clone, Debug)]
pub struct Sio0 {
    // ---- registers ----
    mode: u16,
    ctrl: u16,
    baud: u16,
    baud_timer: u32,   // counts down at CPU speed (shown in STAT bits 11-31)
    // ---- sending ----
    tx_data: u8,       // a byte waiting in DATA to be sent
    tx_full: bool,     // DATA is holding a byte that hasn't started yet
    txen_latch: bool,  // TX enable as it was when DATA was written (the chip remembers it)
    transferring: bool,
    shift: u8,         // the byte being sent right now
    transfer_left: u32,// cycles until it's done
    // ---- receiving: an 8-byte FIFO (first in, first out) ----
    rx: [u8; 8],
    rx_pos: u8,
    rx_count: u8,
    // ---- /ACK wire and the interrupt ----
    ack_waiting: bool, // a device will pull /ACK low soon
    ack_wait: u32,
    ack_low: bool,     // /ACK is low right now (STAT bit 7)
    ack_low_left: u32,
    irq_flag: bool,    // STAT bit 9
    irq_out: bool,     // tell the bus to raise interrupt 7
    // ---- devices ----
    talking: Talking,
    pub pads: [Controller; 2],
    pub cards: [MemCard; 2],
    /// Print every byte swapped (set PSXP_PADLOG=1).
    pub log: bool,
    /// Also print every register write (PSXP_PADLOG=2).
    pub log_regs: bool,
    // ---- SIO1 (serial port on the back): nothing is ever plugged in ----
    sio1: [u16; 8],
}

impl Default for Sio0 {
    fn default() -> Self { Self::new() }
}

impl Sio0 {
    /// Power on: a DualShock in port 1, nothing in port 2, no memory cards.
    /// Test helpers (environment variables):
    ///   PSXP_PAD=start,cross   hold these buttons on pad 1   (PSXP_PAD2 for pad 2)
    ///   PSXP_MCD1=path.mcd     put this memory card file in slot 1 (PSXP_MCD2 for slot 2)
    ///   PSXP_PADLOG=1          print every byte that goes over the wire
    pub fn new() -> Self {
        let mut s = Sio0 {
            mode: 0,
            ctrl: 0,
            baud: 0,
            baud_timer: 0,
            tx_data: 0,
            tx_full: false,
            txen_latch: false,
            transferring: false,
            shift: 0,
            transfer_left: 0,
            rx: [0; 8],
            rx_pos: 0,
            rx_count: 0,
            ack_waiting: false,
            ack_wait: 0,
            ack_low: false,
            ack_low_left: 0,
            irq_flag: false,
            irq_out: false,
            talking: Talking::Nobody,
            pads: [Controller::new(PadKind::DualShock), Controller::new(PadKind::None)],
            cards: [MemCard::empty_slot(), MemCard::empty_slot()],
            log: false,
            log_regs: false,
            sio1: [0; 8],
        };
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        if let Some(b) = env("PSXP_PAD") { s.pads[0].buttons = button::parse_list(&b); }
        if let Some(b) = env("PSXP_PAD2") {
            s.pads[1] = Controller::new(PadKind::DualShock);
            s.pads[1].buttons = button::parse_list(&b);
        }
        for (slot, var) in [(0, "PSXP_MCD1"), (1, "PSXP_MCD2")] {
            if let Some(path) = env(var) {
                // a missing file gets a freshly formatted card (only kept in memory)
                let data = std::fs::read(&path).unwrap_or_else(|_| formatted_card());
                if let Err(e) = s.attach_memcard(slot, &data) { eprintln!("[pad] {var}: {e}"); }
            }
        }
        s.log = env("PSXP_PADLOG").is_some();
        s.log_regs = env("PSXP_PADLOG").as_deref() == Some("2");
        s
    }

    // =====================  the frontend's controls  =====================

    /// Plug a controller into port 0 or 1 (or unplug it with `PadKind::None`).
    pub fn set_controller(&mut self, port: usize, kind: PadKind) { self.pads[port] = Controller::new(kind); }
    /// Which buttons are held on a port (bits from `button`, 1 = held).
    pub fn set_buttons(&mut self, port: usize, held: u16) { self.pads[port].buttons = held; }
    /// Stick positions: 00h = left/up, 80h = middle, FFh = right/down.
    pub fn set_analog(&mut self, port: usize, lx: u8, ly: u8, rx: u8, ry: u8) { self.pads[port].sticks = [rx, ry, lx, ly]; }
    /// The player pressed the ANALOG button on a DualShock.
    pub fn press_analog_button(&mut self, port: usize) { self.pads[port].press_analog_button(); }
    /// Is a DualShock in analog mode (red light on)?
    pub fn analog_mode(&self, port: usize) -> bool { self.pads[port].analog }
    /// Rumble right now as (small motor, big motor): small is 0 or FFh, big is 00h..FFh.
    pub fn rumble(&self, port: usize) -> (u8, u8) { (self.pads[port].motor_small, self.pads[port].motor_large) }

    /// Put a memory card into slot 0 or 1. Takes a raw 128KB card image (.mcd/.mcr).
    pub fn attach_memcard(&mut self, slot: usize, bytes: &[u8]) -> Result<(), String> {
        self.cards[slot] = MemCard::from_bytes(bytes)?;
        Ok(())
    }
    /// Take the memory card out of a slot.
    pub fn eject_memcard(&mut self, slot: usize) { self.cards[slot] = MemCard::empty_slot(); }
    /// Has the game written to this card since the last `memcard_saved`?
    pub fn memcard_dirty(&self, slot: usize) -> bool { self.cards[slot].dirty }
    /// Is the card in the middle of a write right now? (Better to save the file between writes.)
    pub fn memcard_busy(&self, slot: usize) -> bool { self.cards[slot].busy() }
    /// The card's 128KB, ready to save to a file (see `save_card_file`).
    pub fn memcard_data(&self, slot: usize) -> &[u8] { &self.cards[slot].data }
    /// The frontend saved the card to disk: clear the dirty flag.
    pub fn memcard_saved(&mut self, slot: usize) { self.cards[slot].dirty = false; }

    // =====================  registers  =====================

    /// Read a register. `o` is the offset from 1F801040 (0..1F), `size` is 1, 2 or 4 bytes.
    pub fn read(&mut self, o: u32, size: u32) -> u32 {
        if o >= 0x10 { return self.sio1_read(o - 0x10, size); }
        if o < 4 {
            // DATA: take bytes out of the RX FIFO. A 16-bit read peeks at the 2nd byte but
            // only removes one; a 32-bit read removes four.
            if o != 0 { return self.rx[((self.rx_pos as u32 + o) & 7) as usize] as u32; }
            return match size {
                1 => self.pop_rx() as u32,
                2 => {
                    let next = self.rx[((self.rx_pos + 1) & 7) as usize] as u32;
                    self.pop_rx() as u32 | next << 8
                }
                _ => (0..4).fold(0, |v, k| v | (self.pop_rx() as u32) << (8 * k)),
            };
        }
        let regs = self.reg_bytes();
        let mut v = 0;
        for k in 0..size { v |= (regs[((o + k) & 0xf) as usize] as u32) << (8 * k); }
        v
    }

    /// Write a register (same offsets as `read`).
    pub fn write(&mut self, o: u32, v: u32, size: u32) {
        if self.log_regs { eprintln!("[pad] write {:08x} = {v:x} ({size} bytes)", 0x1f80_1040 + o); }
        if o >= 0x10 { return self.sio1_write(o - 0x10, v, size); }
        if o < 4 { if o == 0 { self.write_data(v as u8); } return; }
        // split the write into 16-bit registers (a byte write changes just half of one)
        let mut k = 0;
        while k < size {
            let at = (o + k) & 0xe;
            let half = if size == 1 {
                let cur = self.half_reg(at);
                if (o & 1) == 0 { (cur & 0xff00) | (v & 0xff) as u16 } else { (cur & 0x00ff) | ((v & 0xff) as u16) << 8 }
            } else {
                (v >> (8 * k)) as u16
            };
            match at {
                0x8 => self.mode = half & 0x013f,
                0xa => self.write_ctrl(half),
                0xe => { self.baud = half; self.baud_timer = self.baud_period(); }
                _ => {} // STAT is read-only, 1F80104C is nothing
            }
            k += 2;
        }
    }

    fn half_reg(&self, at: u32) -> u16 {
        let r = self.reg_bytes();
        u16::from_le_bytes([r[at as usize], r[at as usize + 1]])
    }

    /// All 16 bytes of the register block (except DATA) as the CPU would see them.
    fn reg_bytes(&self) -> [u8; 16] {
        let mut r = [0u8; 16];
        r[4..8].copy_from_slice(&self.stat().to_le_bytes());
        r[8..10].copy_from_slice(&self.mode.to_le_bytes());
        r[10..12].copy_from_slice(&self.ctrl.to_le_bytes());
        r[14..16].copy_from_slice(&self.baud.to_le_bytes());
        r
    }

    /// STAT: what's going on right now.
    pub fn stat(&self) -> u32 {
        let mut s = 0;
        if !self.tx_full { s |= 1 << 0; }                        // ready for a new byte
        if self.rx_count > 0 { s |= 1 << 1; }                    // a received byte is waiting
        if !self.tx_full && !self.transferring { s |= 1 << 2; }  // all sending finished
        if self.ack_low { s |= 1 << 7; }                         // /ACK wire is low
        if self.irq_flag { s |= 1 << 9; }                        // interrupt requested
        s | (self.baud_timer & 0x1f_ffff) << 11
    }

    fn write_data(&mut self, v: u8) {
        // A new byte replaces any byte that was waiting but hadn't started yet.
        self.tx_data = v;
        self.tx_full = true;
        self.txen_latch = self.ctrl & 1 != 0;
        self.try_start();
        self.update_irq();
    }

    fn write_ctrl(&mut self, v: u16) {
        if v & 0x40 != 0 {
            // bit 6: reset the port (the BIOS does this first)
            self.mode = 0;
            self.ctrl = 0;
            self.tx_full = false;
            self.txen_latch = false;
            self.transferring = false;
            self.rx = [0; 8];
            self.rx_pos = 0;
            self.rx_count = 0;
            self.irq_flag = false;
            self.ack_waiting = false;
            self.ack_low = false;
            self.deselect();
            return;
        }
        if v & 0x10 != 0 {
            // bit 4: "got it" for the interrupt. Hardware quirk: while /ACK is still low
            // (and its interrupt is enabled) the flag refuses to clear.
            self.irq_flag = v & (1 << 12) != 0 && self.ack_low;
        }
        let old = self.ctrl;
        self.ctrl = v & 0x3f2f; // bits 4 and 6 are buttons, not settings: they don't stick
        // Letting go of the select wire, or switching ports, ends the conversation:
        // every device forgets what it was doing and waits for a new address byte.
        let selected = self.ctrl & 2 != 0;
        if !selected || (old & 2 != 0 && (old ^ self.ctrl) & 0x2000 != 0) { self.deselect(); }
        self.try_start();
        self.update_irq();
    }

    fn deselect(&mut self) {
        self.talking = Talking::Nobody;
        for p in &mut self.pads { p.start(); }
        for c in &mut self.cards { c.start(); }
    }

    /// Cycles for one bit: BAUD x the MODE multiplier (1, 16 or 64), rounded down to even.
    fn bit_cycles(&self) -> u32 {
        let factor = match self.mode & 3 { 2 => 16, 3 => 64, _ => 1 };
        ((self.baud as u32 * factor) & !1).max(1)
    }
    /// The baud timer counts down half a bit at a time (the clock goes high, then low).
    fn baud_period(&self) -> u32 { (self.bit_cycles() / 2).max(1) }

    /// Start sending the waiting byte if we can.
    fn try_start(&mut self) {
        if self.transferring || !self.tx_full { return; }
        if self.ctrl & 1 == 0 && !self.txen_latch { return; } // TX not enabled
        self.shift = self.tx_data;
        self.tx_full = false;
        self.transferring = true;
        self.transfer_left = 8 * self.bit_cycles();
    }

    /// Put a received byte in the FIFO. The chip writes it into EVERY empty slot, which
    /// is why reading an empty FIFO can give you the last byte again.
    fn push_rx(&mut self, b: u8) {
        if self.rx_count == 8 {
            self.rx[((self.rx_pos + 7) & 7) as usize] = b; // full: the newest byte gets overwritten
            return;
        }
        for k in self.rx_count..8 { self.rx[((self.rx_pos + k) & 7) as usize] = b; }
        self.rx_count += 1;
    }

    fn pop_rx(&mut self) -> u8 {
        let i = self.rx_pos as usize;
        let b = self.rx[i];
        self.rx[i] = 0;
        self.rx_pos = (self.rx_pos + 1) & 7;
        self.rx_count = self.rx_count.saturating_sub(1);
        b
    }

    /// Should interrupt 7 be asking for attention?
    fn irq_condition(&self) -> bool {
        let dsr = self.ctrl & (1 << 12) != 0 && self.ack_low;
        let need = [1, 2, 4, 8][((self.ctrl >> 8) & 3) as usize];
        let rx = self.ctrl & (1 << 11) != 0 && self.rx_count >= need;
        let tx = self.ctrl & (1 << 10) != 0 && self.stat() & 5 != 0;
        dsr || rx || tx
    }

    fn update_irq(&mut self) {
        if !self.irq_flag && self.irq_condition() {
            self.irq_flag = true;
            self.irq_out = true;
        }
    }

    /// A byte finished sending: swap it with the device and see if it wants more.
    fn finish_byte(&mut self) {
        self.transferring = false;
        let (rx, ack) = self.exchange(self.shift);
        if self.log {
            eprintln!("[pad] port {} sent {:02x} got {:02x}{}", ((self.ctrl >> 13) & 1) + 1, self.shift, rx,
                if ack.is_some() { "" } else { "  (no ack)" });
        }
        // We only keep the answer if the port is selected (or bit 2 says "receive anyway",
        // which only lasts for one byte).
        if self.ctrl & 6 != 0 {
            self.push_rx(rx);
            self.ctrl &= !4;
        }
        if let Some(delay) = ack {
            self.ack_waiting = true;
            self.ack_wait = delay.max(1);
        }
        self.try_start();
        self.update_irq();
    }

    /// Hand a byte to whichever device is listening. Returns (answer, Some(ack delay) if
    /// the device wants another byte).
    fn exchange(&mut self, tx: u8) -> (u8, Option<u32>) {
        if self.ctrl & 2 == 0 { return (0xff, None); } // no port selected: the wire just floats high
        let port = ((self.ctrl >> 13) & 1) as usize;
        match self.talking {
            Talking::Nobody => {
                // the address byte picks who answers; nobody drives the data wire yet (FFh)
                if tx == 0x01 && self.pads[port].kind != PadKind::None {
                    self.talking = Talking::Pad;
                    self.pads[port].start();
                    (0xff, Some(PAD_ACK_DELAY))
                } else if tx == 0x81 && self.cards[port].inserted {
                    self.talking = Talking::Card;
                    self.cards[port].start();
                    (0xff, Some(CARD_ACK_DELAY))
                } else {
                    self.talking = Talking::Ignoring;
                    (0xff, None)
                }
            }
            Talking::Pad => {
                let (b, more) = self.pads[port].exchange(tx);
                (b, more.then_some(PAD_ACK_DELAY))
            }
            Talking::Card => {
                let (b, extra) = self.cards[port].exchange(tx);
                (b, extra.map(|e| CARD_ACK_DELAY + e))
            }
            Talking::Ignoring => (0xff, None),
        }
    }

    /// Let time pass. Returns true if interrupt 7 should fire.
    pub fn tick(&mut self, cycles: u32) -> bool {
        // the baud timer just counts down and reloads, over and over
        let period = self.baud_period();
        if cycles >= self.baud_timer {
            let over = cycles - self.baud_timer;
            self.baud_timer = period - (over % period);
        } else {
            self.baud_timer -= cycles;
        }
        // Step through the events in order: a byte finishing, /ACK going low, /ACK going high.
        let mut left = cycles;
        while left > 0 {
            let mut step = left;
            if self.transferring { step = step.min(self.transfer_left); }
            if self.ack_waiting { step = step.min(self.ack_wait); }
            if self.ack_low { step = step.min(self.ack_low_left); }
            if step == 0 { step = 1; }
            left -= step.min(left);
            if self.ack_low {
                self.ack_low_left = self.ack_low_left.saturating_sub(step);
                if self.ack_low_left == 0 { self.ack_low = false; }
            }
            if self.ack_waiting {
                self.ack_wait = self.ack_wait.saturating_sub(step);
                if self.ack_wait == 0 {
                    self.ack_waiting = false;
                    self.ack_low = true;
                    self.ack_low_left = ACK_LOW_TIME;
                    self.update_irq();
                }
            }
            if self.transferring {
                self.transfer_left = self.transfer_left.saturating_sub(step);
                if self.transfer_left == 0 { self.finish_byte(); }
            }
        }
        std::mem::take(&mut self.irq_out)
    }

    // =====================  SIO1 stand-in  =====================
    // Nothing is plugged into the serial port, so: nothing received, always ready to send,
    // and sent bytes just disappear. The other registers remember what was written.
    fn sio1_read(&mut self, o: u32, size: u32) -> u32 {
        let mut r = [0u8; 16];
        for i in 0..8 { r[2 * i..2 * i + 2].copy_from_slice(&self.sio1[i].to_le_bytes()); }
        r[0..4].fill(0);          // DATA: empty
        r[4..8].copy_from_slice(&5u32.to_le_bytes()); // STAT: ready to send, finished sending
        let mut v = 0;
        for k in 0..size { v |= (r[((o + k) & 0xf) as usize] as u32) << (8 * k); }
        v
    }
    fn sio1_write(&mut self, o: u32, v: u32, size: u32) {
        for k in 0..size {
            let a = ((o + k) & 0xf) as usize;
            if a < 8 { continue; } // DATA and STAT
            let h = &mut self.sio1[a / 2];
            let b = (v >> (8 * k)) as u8 as u16;
            *h = if a & 1 == 0 { (*h & 0xff00) | b } else { (*h & 0x00ff) | b << 8 };
        }
        // SIO_MODE only has 8 bits. In SIO_CTRL, bit 4 (acknowledge) and bit 6 (reset) are
        // buttons, not settings: they never stay set, and reset clears the whole register.
        self.sio1[4] &= 0x00ff;
        if self.sio1[5] & 0x40 != 0 { self.sio1[5] = 0; }
        self.sio1[5] &= !0x0010;
    }
}


// ---------------- save states (see state.rs: every field is listed, saved or skipped) ----------------
crate::snap_enum!(PadKind { None, Digital, DualShock });
crate::snap_enum!(Talking { Nobody, Pad, Card, Ignoring });
crate::snap!(Controller { kind, buttons, sticks, analog, analog_locked, config, config_used, rumble_map,
    motor_small, motor_large, step, cmd, len, reply, old_xx });
crate::snap_list!(Controller; [Controller; 2]);
crate::snap_list!(MemCard; [MemCard; 2]);
crate::snap!(Sio0 { mode, ctrl, baud, baud_timer, tx_data, tx_full, txen_latch, transferring, shift, transfer_left,
    rx, rx_pos, rx_count, ack_waiting, ack_wait, ack_low, ack_low_left, irq_flag, irq_out, talking, pads, cards,
    sio1 } skip { log, log_regs });

#[cfg(test)]
mod tests {
    use super::*;

    /// Drive the real registers like the BIOS does: select a port, send bytes one by one,
    /// and for each byte record (answer, did an /ACK interrupt come?).
    fn talk(s: &mut Sio0, port: u32, bytes: &[u8]) -> Vec<(u8, bool)> {
        s.write(0xa, 0x40, 2); // reset
        s.write(0x8, 0x000d, 2); // 8 bits, MUL1
        s.write(0xe, 0x0088, 2); // ~250kHz
        s.write(0xa, 0x1003 | port << 13, 2); // TX on, select, /ACK interrupt on
        let mut out = vec![];
        for &b in bytes {
            s.write(0x0, b as u32, 1);
            // wait for the byte to finish
            let mut guard = 0;
            while s.stat() & 4 == 0 { s.tick(8); guard += 1; assert!(guard < 10_000); }
            assert!(s.stat() & 2 != 0, "a byte should have been received");
            let rx = s.read(0, 1) as u8;
            // wait long enough for any /ACK (the long memory card one is ~31000 cycles)
            let mut irq = false;
            for _ in 0..40_000 / 16 { if s.tick(16) { irq = true; break; } }
            if irq {
                assert!(s.stat() & (1 << 9) != 0);
                for _ in 0..20 { s.tick(16); } // let /ACK go back high
                s.write(0xa, 0x1013 | port << 13, 2); // acknowledge
                assert!(s.stat() & (1 << 9) == 0);
            }
            out.push((rx, irq));
        }
        s.write(0xa, 0, 2); // deselect
        out
    }

    fn answers(r: &[(u8, bool)]) -> Vec<u8> { r.iter().map(|x| x.0).collect() }
    fn acks(r: &[(u8, bool)]) -> Vec<bool> { r.iter().map(|x| x.1).collect() }

    /// Spyro regression (see ACK_LOW_TIME): Sony's BIOS can be ~80 cycles late with its
    /// "got it" when another interrupt already has it busy. That must still clear the
    /// interrupt flag, so the next byte's /ACK interrupts again. (With a 100-cycle /ACK pulse
    /// the flag stayed stuck, and Spyro's memory card reads timed out.)
    #[test]
    fn got_it_80_cycles_after_ack_still_counts() {
        let mut s = sio_with_card();
        s.write(0xa, 0x40, 2);
        s.write(0x8, 0x000d, 2);
        s.write(0xe, 0x0088, 2);
        s.write(0xa, 0x1003, 2); // port 1, TX on, select, /ACK interrupt on
        for (n, &b) in [0x81u8, 0x52, 0x00].iter().enumerate() {
            s.write(0x0, b as u32, 1);
            // run until /ACK goes low and interrupts, one cycle at a time
            let mut t = 0;
            while !s.tick(1) { t += 1; assert!(t < 60_000, "byte {n} ({b:02x}) never got its /ACK interrupt"); }
            s.read(0, 1);
            for _ in 0..80 { s.tick(1); } // the BIOS is busy with another interrupt
            s.write(0xa, 0x1013, 2); // "got it"
            assert!(s.stat() & (1 << 9) == 0, "byte {n}: the interrupt flag didn't clear");
        }
    }

    fn sio_with_card() -> Sio0 {
        let mut s = Sio0::new();
        s.log = false;
        s.attach_memcard(0, &formatted_card()).unwrap();
        s
    }

    #[test]
    fn digital_read_buttons() {
        let mut s = Sio0::new();
        s.set_controller(0, PadKind::Digital);
        s.set_buttons(0, button::START | button::CROSS | button::L3);
        let r = talk(&mut s, 0, &[0x01, 0x42, 0, 0, 0]);
        // START = bit 3, CROSS = bit 14 (0 = pressed); L3 doesn't exist on a digital pad
        assert_eq!(answers(&r), vec![0xff, 0x41, 0x5a, 0xf7, 0xbf]);
        assert_eq!(acks(&r), vec![true, true, true, true, false]);
    }

    #[test]
    fn empty_port_never_acks() {
        let mut s = Sio0::new();
        let r = talk(&mut s, 1, &[0x01, 0x42]);
        assert_eq!(r, vec![(0xff, false), (0xff, false)]);
    }

    #[test]
    fn dualshock_analog_via_config() {
        let mut s = Sio0::new();
        s.set_analog(0, 0x10, 0x20, 0x30, 0x40);
        // starts in digital mode
        assert_eq!(answers(&talk(&mut s, 0, &[1, 0x42, 0, 0, 0]))[1], 0x41);
        // enter config mode (43h with 01h) - answer is a normal read
        let r = talk(&mut s, 0, &[1, 0x43, 0, 1, 0]);
        assert_eq!(answers(&r)[1..3], [0x41, 0x5a]);
        assert!(s.pads[0].config);
        // 44h: analog on + lock the button
        let r = talk(&mut s, 0, &[1, 0x44, 0, 1, 3, 0, 0, 0, 0]);
        assert_eq!(answers(&r), vec![0xff, 0xf3, 0x5a, 0, 0, 0, 0, 0, 0]);
        assert_eq!(acks(&r), vec![true, true, true, true, true, true, true, true, false]);
        // 45h: type 01h, LED on
        let r = talk(&mut s, 0, &[1, 0x45, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(answers(&r)[1..], [0xf3, 0x5a, 0x01, 0x02, 0x01, 0x02, 0x01, 0x00]);
        // 46h with 01h
        let r = talk(&mut s, 0, &[1, 0x46, 0, 1, 0, 0, 0, 0, 0]);
        assert_eq!(answers(&r)[5..], [0x01, 0x01, 0x01, 0x14]);
        // 4Ch with 00h
        let r = talk(&mut s, 0, &[1, 0x4c, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(answers(&r)[6], 0x04);
        // 4Dh: map byte 4 -> small motor, byte 5 -> big motor; answers the old map (all FF)
        let r = talk(&mut s, 0, &[1, 0x4d, 0, 0, 1, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(answers(&r)[3..], [0xff; 6]);
        // leave config mode
        let r = talk(&mut s, 0, &[1, 0x43, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(answers(&r)[1..], [0xf3, 0x5a, 0, 0, 0, 0, 0, 0]);
        assert!(!s.pads[0].config);
        // now a read is 9 bytes with ID 73h and the sticks (right X, right Y, left X, left Y),
        // and the motor bytes drive rumble
        let r = talk(&mut s, 0, &[1, 0x42, 0, 1, 0xc0, 0, 0, 0, 0]);
        assert_eq!(answers(&r), vec![0xff, 0x73, 0x5a, 0xff, 0xff, 0x30, 0x40, 0x10, 0x20]);
        assert_eq!(*acks(&r).last().unwrap(), false);
        assert_eq!(s.rumble(0), (0xff, 0xc0));
        // locked: the ANALOG button does nothing
        s.press_analog_button(0);
        assert!(s.analog_mode(0));
    }

    #[test]
    fn analog_button_and_old_rumble() {
        let mut s = Sio0::new();
        // old one-motor method: 40h..7Fh then an odd byte
        talk(&mut s, 0, &[1, 0x42, 0, 0x40, 0x01]);
        assert_eq!(s.rumble(0), (0xff, 0));
        talk(&mut s, 0, &[1, 0x42, 0, 0, 0]);
        assert_eq!(s.rumble(0), (0, 0));
        s.press_analog_button(0);
        let r = talk(&mut s, 0, &[1, 0x42, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(answers(&r)[1], 0x73);
        assert_eq!(r.len(), 9);
    }

    #[test]
    fn config_mode_read_forces_sticks() {
        let mut s = Sio0::new();
        talk(&mut s, 0, &[1, 0x43, 0, 1, 0]);
        let r = talk(&mut s, 0, &[1, 0x42, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(answers(&r), vec![0xff, 0xf3, 0x5a, 0xff, 0xff, 0x80, 0x80, 0x80, 0x80]);
    }

    fn read_cmd(sector: u16) -> Vec<u8> {
        let mut v = vec![0x81, b'R', 0, 0, (sector >> 8) as u8, sector as u8, 0, 0, 0, 0];
        v.extend(std::iter::repeat_n(0, 128 + 2));
        v
    }

    fn write_cmd(sector: u16, data: &[u8; 128], bad_sum: bool) -> Vec<u8> {
        let (hi, lo) = ((sector >> 8) as u8, sector as u8);
        let mut v = vec![0x81, b'W', 0, 0, hi, lo];
        v.extend_from_slice(data);
        let sum = data.iter().fold(hi ^ lo, |a, b| a ^ b) ^ bad_sum as u8;
        v.extend_from_slice(&[sum, 0, 0, 0]);
        v
    }

    #[test]
    fn memcard_write_read_round_trip() {
        let mut s = sio_with_card();
        let mut data = [0u8; 128];
        for (i, b) in data.iter_mut().enumerate() { *b = (i * 7 + 3) as u8; }
        let r = talk(&mut s, 0, &write_cmd(0x123, &data, false));
        let a = answers(&r);
        assert_eq!(a[1], 0x08, "a freshly inserted card says 'new card' (FLAG bit 3)");
        assert_eq!(a[2..4], [0x5a, 0x5d]);
        assert_eq!(a[5], 0x01, "answer to LSB is the previous byte (MSB)");
        assert_eq!(a[6], 0x23);
        assert_eq!(a[a.len() - 3..], [0x5c, 0x5d, 0x47]);
        assert_eq!(acks(&r).iter().filter(|&&x| !x).count(), 1, "only the last byte has no ack");
        assert!(s.memcard_dirty(0));
        assert_eq!(&s.memcard_data(0)[0x123 * 128..0x124 * 128], &data);

        let r = talk(&mut s, 0, &read_cmd(0x123));
        let a = answers(&r);
        assert_eq!(a[1], 0x00, "writing cleared the 'new card' flag");
        assert_eq!(a[2..4], [0x5a, 0x5d]);
        assert_eq!(a[6..10], [0x5c, 0x5d, 0x01, 0x23]);
        assert_eq!(a[10..138], data);
        let sum = data.iter().fold(0x01 ^ 0x23, |x, y| x ^ y);
        assert_eq!(a[138], sum);
        assert_eq!(a[139], 0x47);
        let k = acks(&r);
        assert!(k[..139].iter().all(|&x| x) && !k[139]);
    }

    #[test]
    fn memcard_bad_checksum_and_bad_sector() {
        let mut s = sio_with_card();
        let before = s.memcard_data(0).to_vec();
        let r = talk(&mut s, 0, &write_cmd(5, &[0xaa; 128], true));
        assert_eq!(*answers(&r).last().unwrap(), 0x4e, "bad checksum");
        let r = talk(&mut s, 0, &write_cmd(0x400, &[0xaa; 128], false));
        assert_eq!(*answers(&r).last().unwrap(), 0xff, "bad sector");
        assert_eq!(s.memcard_data(0), &before[..], "nothing was written");
        assert!(!s.memcard_dirty(0));
        // reading a bad sector: confirmed address FFFFh, then the card stops answering
        let r = talk(&mut s, 0, &read_cmd(0x400));
        assert_eq!(answers(&r)[6..10], [0x5c, 0x5d, 0xff, 0xff]);
        assert!(acks(&r)[..9].iter().all(|&x| x));
        assert!(!acks(&r)[9]);
    }

    #[test]
    fn memcard_get_id_and_bad_command() {
        let mut s = sio_with_card();
        let r = talk(&mut s, 0, &[0x81, b'S', 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(answers(&r)[1..], [0x08, 0x5a, 0x5d, 0x5c, 0x5d, 0x04, 0x00, 0x00, 0x80]);
        assert_eq!(acks(&r), [true; 9].iter().copied().chain([false]).collect::<Vec<_>>());
        let r = talk(&mut s, 0, &[0x81, b'Q', 0]);
        assert_eq!(acks(&r), vec![true, false, false]);
        // the card sits in slot 1 only: slot 2 is empty
        let r = talk(&mut s, 1, &[0x81, b'S']);
        assert_eq!(acks(&r), vec![false, false]);
    }

    #[test]
    fn memcard_read_has_long_delay() {
        let mut s = sio_with_card();
        s.write(0xa, 0x40, 2);
        s.write(0xe, 0x88, 2);
        s.write(0xa, 0x1003, 2);
        let mut waits = vec![];
        for b in [0x81u8, b'R', 0, 0, 0, 0, 0] {
            s.write(0, b as u32, 1);
            let mut n = 0;
            while !s.tick(1) { n += 1; assert!(n < 100_000); }
            s.read(0, 1);
            for _ in 0..200 { s.tick(1); }
            s.write(0xa, 0x1013, 2);
            waits.push(n);
        }
        // normal bytes: ~1088 (sending) + ~410; the 7th byte: ~31000 more
        assert!((1400..1600).contains(&waits[1]), "{waits:?}");
        assert!(waits[6] > 30_000, "{waits:?}");
    }

    #[test]
    fn rx_fifo_quirks() {
        let mut s = Sio0::new();
        s.push_rx(1);
        s.push_rx(2);
        assert_eq!(s.read(0, 2), 0x0201); // 16-bit read peeks at the 2nd byte but removes one
        assert_eq!(s.read(0, 1), 2);
        assert_eq!(s.stat() & 2, 0);
        // the last byte was copied into the empty slots, so it can be read again
        assert_eq!(s.read(0, 1), 2);
    }
}
