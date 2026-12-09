//! The CD-ROM controller: the chip the CPU talks to for the disc drive.
//!
//! The CPU sends commands ("go to this spot", "start reading", "what disc is this?") and the
//! drive answers a little later with an interrupt plus a few response bytes. While reading,
//! the drive delivers one sector every 1/75 s (or 1/150 s at double speed) with an INT1, and
//! the CPU (usually with DMA channel 3) copies the sector's bytes out of the data FIFO.
//!
//! Audio: "XA-ADPCM" sectors (compressed music/voices mixed in with the data, used by tons
//! of games) are decoded here, and CD audio tracks ("CD-DA") are played straight off the disc.
//! The decoded sound goes to the SPU (sound chip) at 44,100 samples per second.
//!
//! Where the timing numbers come from: the delays are the averages measured on real hardware
//! (listed in the psx-spx / nocash PlayStation docs). Games can notice when a drive answers
//! way too fast, so we copy those.

use crate::disc::{self, Disc, RAW_SECTOR};
use std::collections::VecDeque;

/// CPU clock (33.8688 MHz)
const CPU_HZ: i64 = 33_868_800;
/// one sector at single speed (75 sectors per second)
const SECTOR_1X: i64 = CPU_HZ / 75;

// how long the first answer (INT3, the "acknowledge") takes
const ACK: i64 = 0xc4e1;
const ACK_STOPPED: i64 = 0x5cf4;
// These four come from the ps1-tests program cdrom/timing run on a real console
// (tests/roms/cdrom/timing/psx.log): the drive is slower to answer some commands.
/// Init: acknowledged after 69,456 to 93,696 cycles, 75,086 on average
const INIT_ACK: i64 = 74_970;
/// ReadN/ReadS: 34,000 to 131,000 cycles, about 75,000 on average
const READ_ACK: i64 = 75_000;
/// Pause while reading: 28,600 to 43,900 cycles, about 35,700 on average
const PAUSE_ACK: i64 = 35_500;
// second answers (INT2)
const GETID_DONE: i64 = 0x4a00;
const INIT_DONE: i64 = 0x13cce;
/// Init's second answer (measured like the ones above): 138,000 to 600,000 cycles after the
/// first, 476,300 on average.
const INIT_COMPLETE: i64 = 477_700;
/// Pause while reading, until the drive has really stopped (measured like the ones above):
/// about 1,012,000 cycles at normal speed and 1,037,000 at double speed.
const PAUSE_1X: i64 = 1_015_400;
const PAUSE_2X: i64 = 1_040_300;
const PAUSE_PAUSED: i64 = 0x1df2;
const STOP_1X: i64 = 0xd38aca;
const STOP_2X: i64 = 0x18a6076;
const STOP_STOPPED: i64 = 0x1d7b;

// stat bits (the byte most answers start with)
const STAT_ERROR: u8 = 0x01;
const STAT_MOTOR: u8 = 0x02;
/// "seek error": the laser couldn't find the spot it was sent to (the motor stops too)
const STAT_SEEK_ERROR: u8 = 0x04;
const STAT_SHELL_OPEN: u8 = 0x10;
const STAT_READING: u8 = 0x20;
const STAT_SEEKING: u8 = 0x40;
const STAT_PLAYING: u8 = 0x80;

/// How far past the end of the last track (into the "lead-out") the laser can still find its
/// way. In the real-hardware capture of ps1-tests cdrom/getloc, the disc's lead-out starts at
/// 70:25:16; a seek to 74:00:00 (3:35 later) still works and reads lead-out sectors, a seek to
/// 74:30:00 (4:05 later) fails. So: 4 minutes.
const LEADOUT_READABLE: i32 = 4 * 60 * 75;
/// Where Init leaves the laser: just before the first track, at 00:01:70. (The capture above
/// shows the drive sitting at 00:01:67..00:01:72 right after Init.)
const INIT_SPOT: i32 = -5;

// mode bits (set by the Setmode command)
const MODE_AUTOPAUSE: u8 = 0x02;
const MODE_REPORT: u8 = 0x04;
const MODE_XA_FILTER: u8 = 0x08;
const MODE_WHOLE_SECTOR: u8 = 0x20;
const MODE_XA_ADPCM: u8 = 0x40;
const MODE_DOUBLE_SPEED: u8 = 0x80;

/// what the drive mechanism is doing right now
#[derive(Clone, Copy, PartialEq, Debug)]
enum Drive {
    Idle,
    /// moving the laser; when it gets there it starts `then`
    Seeking { then: AfterSeek },
    Reading,
    Playing,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum AfterSeek { Read, Play, Stay }

/// One answer waiting to be delivered: interrupt type (1-5) and the response bytes.
#[derive(Clone, Debug, Default)]
struct Answer {
    int: u8,
    bytes: Vec<u8>,
}

pub struct CdRom {
    // ----- the registers the CPU sees -----
    index: u8,
    params: VecDeque<u8>,
    response: Vec<u8>,
    response_pos: usize,
    irq_enable: u8,
    irq_flags: u8,
    /// the sector the CPU can read out byte by byte (or by DMA)
    data: Vec<u8>,
    data_pos: usize,

    // ----- the command in progress -----
    /// a command was written and hasn't been acknowledged yet
    busy: bool,
    command: Option<(u8, Vec<u8>)>,
    command_timer: i64,
    /// second answer (INT2/INT5) a command still owes, with its countdown
    second: Option<(i64, Answer)>,
    /// answers that are ready but waiting for the CPU to acknowledge the previous interrupt
    ready: VecDeque<Answer>,

    // ----- drive state -----
    pub disc: Option<Box<dyn Disc + Send>>,
    stat: u8,
    mode: u8,
    drive: Drive,
    drive_timer: i64,
    /// where Setloc pointed (LBA), and whether the next read/play should go there first
    setloc: i32,
    setloc_pending: bool,
    /// the sector under the laser. LBA 0 is 00:02:00, where the first track starts; the
    /// 2-second gap before it (00:00:00 to 00:01:74) is -150..-1.
    lba: i32,
    /// sectors that have arrived but the CPU hasn't been told about yet (it was busy)
    sectors: VecDeque<Box<[u8; RAW_SECTOR]>>,
    /// the last sector that was handed to the CPU (what "want data" loads)
    current: Box<[u8; RAW_SECTOR]>,
    /// the last data sector's header + subheader (for GetlocL)
    last_header: [u8; 8],
    /// has the drive read a data sector's header since this disc went in? (until then GetlocL
    /// has nothing to give and fails)
    header_valid: bool,
    filter_file: u8,
    filter_channel: u8,
    muted: bool,
    /// region letters for GetID ("SCEA" etc.)
    region: [u8; 4],

    // ----- audio -----
    /// CD audio volume matrix: [left->left, left->right, right->left, right->right], 0x80 = 100%
    volume: [u8; 4],
    volume_next: [u8; 4],
    /// decoded audio at 44.1 kHz, stereo, waiting for the SPU to pick it up
    pub audio: VecDeque<(i16, i16)>,
    xa: XaDecoder,
    /// play position inside the current track, for "report" mode
    report_count: u32,

    // ----- the lid (for swapping discs) -----
    lid_open: bool,
    /// after the lid opens, the motor takes a moment to stop spinning
    spin_down: i64,
    /// after the lid closes on a disc, the drive spins up and reads the new table of
    /// contents; until then it can't read anything
    toc_timer: i64,
    /// a disc waiting to go in, and how long until the lid shuts on it (disc swap)
    swap: Option<(i64, Option<Box<dyn Disc + Send>>)>,
}

impl CdRom {
    pub fn new() -> Self {
        CdRom {
            index: 0,
            params: VecDeque::new(),
            response: vec![],
            response_pos: 0,
            irq_enable: 0,
            irq_flags: 0,
            data: vec![],
            data_pos: 0,
            busy: false,
            command: None,
            command_timer: 0,
            second: None,
            ready: VecDeque::new(),
            disc: None,
            stat: STAT_SHELL_OPEN,
            mode: 0,
            drive: Drive::Idle,
            drive_timer: 0,
            setloc: 0,
            setloc_pending: false,
            lba: 0,
            sectors: VecDeque::new(),
            current: Box::new([0; RAW_SECTOR]),
            last_header: [0; 8],
            header_valid: false,
            filter_file: 0,
            filter_channel: 0,
            muted: false,
            region: *b"SCEA",
            volume: [0x80, 0, 0, 0x80],
            volume_next: [0x80, 0, 0, 0x80],
            audio: VecDeque::new(),
            xa: XaDecoder::default(),
            report_count: 0,
            lid_open: false,
            spin_down: 0,
            toc_timer: 0,
            swap: None,
        }
    }

    /// Put a disc in the drive and close the lid.
    pub fn insert(&mut self, mut d: Box<dyn Disc + Send>) {
        // the license text in sector 4 says which region the disc is for
        // ("...Sony Computer Entertainment Amer ica" / "Euro pe" / "Inc." for Japan)
        let lic = d.read_data(4).unwrap_or_default();
        let text = String::from_utf8_lossy(&lic).to_string();
        self.region = if text.contains("Amer") { *b"SCEA" } else if text.contains("Euro") { *b"SCEE" } else { *b"SCEI" };
        self.disc = Some(d);
        self.header_valid = false;
        // the drive spins up on its own when the lid closes
        self.stat = STAT_MOTOR;
        self.drive = Drive::Idle;
    }

    /// Open the lid. Like on the real drive (psx-spx "CDROM Controller", Getstat bit 4):
    ///   - anything it was doing stops; if the motor was on, the CPU gets an INT5 error
    ///     (code 08h, "door opened")
    ///   - stat bit 4 ("shell open") turns on, and stays on until a Getstat command after
    ///     the lid is shut again (that's how games notice a disc was changed)
    ///   - the motor spins down
    pub fn open_lid(&mut self) {
        if self.lid_open { return; }
        self.lid_open = true;
        if self.stat & STAT_MOTOR != 0 {
            // (the first byte is what a real PS1 sends here: ps1-tests cdrom/disc-swap/psx.log)
            self.ready.push_back(Answer { int: 5, bytes: vec![STAT_ERROR, 0x08] });
            self.spin_down = CPU_HZ / 2;
        }
        self.halt();
        self.second = None;
        self.disc = None;
        self.header_valid = false;
        self.toc_timer = 0;
        self.stat = STAT_SHELL_OPEN | (self.stat & STAT_MOTOR);
    }

    /// Shut the lid, with a disc in it or not. With a disc, the drive spins up and reads its
    /// table of contents (about a second) before it can read again.
    pub fn close_lid(&mut self, d: Option<Box<dyn Disc + Send>>) {
        self.lid_open = false;
        self.spin_down = 0;
        if let Some(mut d) = d {
            let lic = d.read_data(4).unwrap_or_default();
            let text = String::from_utf8_lossy(&lic).to_string();
            self.region = if text.contains("Amer") { *b"SCEA" } else if text.contains("Euro") { *b"SCEE" } else { *b"SCEI" };
            self.disc = Some(d);
            // the motor only shows as on once the disc has spun up (the real-hardware log of
            // cdrom/disc-swap reads stat 00h right after the lid shuts on a disc)
            self.toc_timer = CPU_HZ;
            self.lba = 0;
        } else {
            self.stat &= !STAT_MOTOR;
        }
    }

    /// Swap discs the way a person would: open the lid, wait a second, put the new disc in
    /// (or none), and shut it.
    pub fn swap_disc(&mut self, d: Option<Box<dyn Disc + Send>>) {
        self.open_lid();
        self.swap = Some((CPU_HZ, d));
    }

    pub fn lid_is_open(&self) -> bool { self.lid_open }

    pub fn debug(&self) -> String {
        format!("cd: flags={:02x} enable={:02x} drive={:?} ready={} sectors={} busy={} second={}", self.irq_flags, self.irq_enable, self.drive, self.ready.len(), self.sectors.len(), self.busy, self.second.is_some())
    }

    fn double_speed(&self) -> bool { self.mode & MODE_DOUBLE_SPEED != 0 }
    fn sector_time(&self) -> i64 { if self.double_speed() { SECTOR_1X / 2 } else { SECTOR_1X } }

    // ================= registers =================

    pub fn read(&mut self, reg: u32) -> u8 {
        match reg {
            0 => {
                let mut s = self.index;
                s |= (self.params.is_empty() as u8) << 3;
                s |= ((self.params.len() < 16) as u8) << 4;
                s |= ((self.response_pos < self.response.len()) as u8) << 5;
                s |= ((self.data_pos < self.data.len()) as u8) << 6;
                s |= (self.busy as u8) << 7;
                s
            }
            1 => {
                // reading past the end of the answer gives zeros
                let v = self.response.get(self.response_pos).copied().unwrap_or(0);
                if self.response_pos < 16 { self.response_pos += 1; }
                v
            }
            2 => self.data_byte(),
            _ => match self.index & 1 {
                0 => self.irq_enable | 0xe0,
                _ => self.irq_flags | 0xe0,
            },
        }
    }

    pub fn write(&mut self, reg: u32, v: u8) {
        match (reg, self.index) {
            (0, _) => self.index = v & 3,
            (1, 0) => self.start_command(v),
            (1, 3) => self.volume_next[3] = v, // right -> right
            (2, 0) => { if self.params.len() < 16 { self.params.push_back(v); } }
            (2, 1) => self.irq_enable = v & 0x1f,
            (2, 2) => self.volume_next[0] = v, // left -> left
            (2, 3) => self.volume_next[2] = v, // right -> left
            (3, 0) => {
                // "request register": bit 7 = the CPU wants the sector's data
                if v & 0x80 != 0 {
                    if self.data_pos >= self.data.len() { self.load_data(); }
                } else {
                    self.data.clear();
                    self.data_pos = 0;
                }
            }
            (3, 1) => {
                self.irq_flags &= !(v & 0x1f); // acknowledge
                if v & 0x40 != 0 { self.params.clear(); }
            }
            (3, 2) => self.volume_next[1] = v, // left -> right
            (3, 3) => {
                // bit 5: apply the new volumes; bit 0: mute XA audio
                if v & 0x20 != 0 { self.volume = self.volume_next; }
            }
            _ => {}
        }
    }

    fn data_byte(&mut self) -> u8 {
        if self.data.is_empty() { return 0; }
        // reading past the end keeps returning the last byte of the sector
        let v = self.data[self.data_pos.min(self.data.len() - 1)];
        if self.data_pos < self.data.len() { self.data_pos += 1; }
        v
    }

    /// DMA channel 3 pulls 4 bytes at a time
    pub fn dma_word(&mut self) -> u32 {
        u32::from_le_bytes([self.data_byte(), self.data_byte(), self.data_byte(), self.data_byte()])
    }

    fn load_data(&mut self) {
        let raw = &self.current;
        self.data = if self.mode & MODE_WHOLE_SECTOR != 0 {
            raw[12..12 + 0x924].to_vec() // everything after the sync bytes
        } else {
            raw[24..24 + 0x800].to_vec() // just the 2048 data bytes
        };
        self.data_pos = 0;
    }

    // ================= commands =================

    fn start_command(&mut self, cmd: u8) {
        let params: Vec<u8> = self.params.drain(..).collect();
        // a new command cancels a second answer that hasn't arrived yet
        self.busy = true;
        let stopped = self.stat & STAT_MOTOR == 0;
        self.command_timer = if cmd == 0x01 && stopped { ACK_STOPPED } else { ACK };
        match cmd {
            0x0a => self.command_timer = INIT_ACK,
            0x06 | 0x1b => self.command_timer = READ_ACK,
            0x09 if self.drive != Drive::Idle => self.command_timer = PAUSE_ACK,
            _ => {}
        }
        self.command = Some((cmd, params));
    }

    fn stat_byte(&self) -> u8 {
        let mut s = self.stat & (STAT_MOTOR | STAT_SEEK_ERROR | STAT_SHELL_OPEN | STAT_ERROR);
        match self.drive {
            Drive::Seeking { .. } => s |= STAT_SEEKING,
            Drive::Reading => s |= STAT_READING,
            Drive::Playing => s |= STAT_PLAYING,
            Drive::Idle => {}
        }
        s
    }

    fn ok(&self) -> Answer { Answer { int: 3, bytes: vec![self.stat_byte()] } }
    fn error(&self, code: u8) -> Answer { Answer { int: 5, bytes: vec![self.stat_byte() | STAT_ERROR, code] } }

    /// The acknowledge time is over: do the command and give its first answer.
    fn run_command(&mut self, cmd: u8, p: Vec<u8>) {
        self.busy = false;
        if std::env::var_os("PSXP_TRACE_CD").is_some() { eprintln!("cd cmd {cmd:02x} {p:02x?} lba={}", self.lba); }
        // no disc, or a new disc that the drive is still spinning up / reading the TOC of
        let no_disc = self.disc.is_none() || self.toc_timer > 0;
        let first = match cmd {
            0x01 => { // Getstat: also clears the "lid was opened" flag once the lid is shut
                let a = self.ok();
                if !self.lid_open { self.stat &= !STAT_SHELL_OPEN; }
                a
            }
            0x02 => { // Setloc mm ss ff
                if p.len() < 3 { self.error(0x20) } else {
                    self.setloc = msf_to_lba(bcd(p[0]), bcd(p[1]), bcd(p[2]));
                    self.setloc_pending = true;
                    self.ok()
                }
            }
            0x03 => { // Play (CD audio), optional track number
                if no_disc { self.error(0x80) } else {
                    let a = self.ok();
                    if let Some(&t) = p.first().filter(|&&t| t != 0) {
                        if let Some(tr) = self.disc.as_ref().unwrap().tracks().iter().find(|x| x.number == bcd(t)) {
                            self.setloc = tr.start as i32; self.setloc_pending = true;
                        }
                    }
                    self.begin(AfterSeek::Play);
                    a
                }
            }
            0x04 | 0x05 => self.ok(), // Forward / Backward (fast-forward while playing)
            0x06 | 0x1b => { // ReadN / ReadS
                if no_disc { self.error(0x80) } else {
                    let a = self.ok();
                    self.begin(AfterSeek::Read);
                    a
                }
            }
            0x07 => { // MotorOn
                let a = self.ok();
                self.stat |= STAT_MOTOR;
                self.later(INIT_DONE, 2);
                a
            }
            0x08 => { // Stop: halt and spin down
                let a = self.ok();
                let t = if self.stat & STAT_MOTOR == 0 { STOP_STOPPED } else if self.double_speed() { STOP_2X } else { STOP_1X };
                self.halt();
                self.stat &= !STAT_MOTOR;
                self.later(t, 2);
                a
            }
            0x09 => { // Pause: stop reading/playing, keep spinning
                let a = self.ok();
                let t = if self.drive == Drive::Idle { PAUSE_PAUSED } else if self.double_speed() { PAUSE_2X } else { PAUSE_1X };
                self.halt();
                self.later(t, 2);
                a
            }
            0x0a => { // Init: reset the drive
                let a = self.ok();
                self.halt();
                self.mode = 0x20;
                self.stat = if self.lid_open || self.disc.is_none() { STAT_SHELL_OPEN } else { STAT_MOTOR };
                self.muted = false;
                // the laser goes back to the start of the disc. If it has read data headers
                // before, it reads the one there too (GetlocL works straight away); if not
                // (a disc nothing has read yet), GetlocL still fails afterwards.
                self.lba = INIT_SPOT;
                if self.header_valid && self.disc.is_some() {
                    let mut raw = [0u8; RAW_SECTOR];
                    if self.sector_at(INIT_SPOT, &mut raw).is_ok() { self.last_header.copy_from_slice(&raw[12..20]); }
                }
                self.later(INIT_COMPLETE, 2);
                a
            }
            0x0b => { self.muted = true; self.ok() }   // Mute
            0x0c => { self.muted = false; self.ok() }  // Demute
            0x0d => { // Setfilter file channel (which XA stream to play)
                self.filter_file = p.first().copied().unwrap_or(0);
                self.filter_channel = p.get(1).copied().unwrap_or(0);
                self.ok()
            }
            0x0e => { self.mode = p.first().copied().unwrap_or(0); self.ok() } // Setmode
            0x0f => Answer { int: 3, bytes: vec![self.stat_byte(), self.mode, 0, self.filter_file, self.filter_channel] }, // Getparam
            // GetlocL: the header + subheader of the last data sector the laser read. Fails
            // ("not ready", 80h) when it hasn't read one yet, while seeking, while playing
            // audio, and with the motor stopped. (These failures send the plain stat byte,
            // without the error bit: the real-hardware log of cdrom/getloc shows
            // "IRQ = 5, status = 0x02".)
            0x10 => {
                let seeking = matches!(self.drive, Drive::Seeking { .. });
                if no_disc || !self.header_valid || seeking || self.drive == Drive::Playing || self.stat & STAT_MOTOR == 0 {
                    Answer { int: 5, bytes: vec![self.stat_byte(), 0x80] }
                } else {
                    Answer { int: 3, bytes: self.last_header.to_vec() }
                }
            }
            // GetlocP: where the laser is (from the disc's "subchannel Q" timecode): track,
            // index, time inside the track, time on the disc. Needs a spinning disc.
            0x11 => {
                if no_disc || self.stat & STAT_MOTOR == 0 { Answer { int: 5, bytes: vec![self.stat_byte(), 0x80] } } else {
                    let (track, index, rel) = self.position();
                    let rel = lba_to_msf_raw(rel);
                    let abs = lba_to_msf(self.lba);
                    Answer { int: 3, bytes: vec![track, index, to_bcd(rel.0), to_bcd(rel.1), to_bcd(rel.2), to_bcd(abs.0), to_bcd(abs.1), to_bcd(abs.2)] }
                }
            }
            0x12 => { let a = self.ok(); self.later(INIT_DONE, 2); a } // SetSession
            0x13 => { // GetTN: first and last track numbers
                if let Some(d) = &self.disc {
                    let t = d.tracks();
                    Answer { int: 3, bytes: vec![self.stat_byte(), to_bcd(t[0].number), to_bcd(t[t.len() - 1].number)] }
                } else { self.error(0x80) }
            }
            0x14 => { // GetTD track: where a track starts (0 = where the disc ends)
                let n = bcd(p.first().copied().unwrap_or(0));
                match &self.disc {
                    None => self.error(0x80),
                    Some(d) => {
                        let lba = if n == 0 { Some(d.length()) } else { d.tracks().iter().find(|t| t.number == n).map(|t| t.start) };
                        match lba {
                            Some(l) => { let (m, s, _) = lba_to_msf(l as i32); Answer { int: 3, bytes: vec![self.stat_byte(), to_bcd(m), to_bcd(s)] } }
                            None => self.error(0x10),
                        }
                    }
                }
            }
            0x15 | 0x16 => { // SeekL / SeekP: move the laser to the Setloc spot without reading
                if no_disc { self.error(0x80) } else {
                    let a = self.ok();
                    self.setloc_pending = true;
                    self.begin(AfterSeek::Stay);
                    a
                }
            }
            0x19 => { // Test: a bunch of debug sub-commands; the BIOS only uses a couple
                match p.first().copied().unwrap_or(0xff) {
                    0x20 => Answer { int: 3, bytes: vec![0x94, 0x09, 0x19, 0xc0] }, // drive firmware date + version
                    0x04 | 0x05 => Answer { int: 3, bytes: vec![self.stat_byte(), 0, 0] },
                    _ => self.ok(),
                }
            }
            0x1a => { // GetID: is there a licensed PlayStation disc in here?
                if self.toc_timer > 0 && self.disc.is_some() {
                    self.error(0x80) // still reading the new disc's TOC: "not ready yet"
                } else if no_disc {
                    Answer { int: 5, bytes: vec![0x08, 0x40, 0, 0, 0, 0, 0, 0] }
                } else {
                    let a = self.ok();
                    let data_disc = self.disc.as_ref().unwrap().tracks().first().map(|t| !t.audio).unwrap_or(false);
                    let ans = if data_disc {
                        let r = self.region;
                        Answer { int: 2, bytes: vec![self.stat_byte(), 0x00, 0x20, 0x00, r[0], r[1], r[2], r[3]] }
                    } else {
                        // a music CD: "unlicensed, audio"
                        Answer { int: 5, bytes: vec![self.stat_byte() | STAT_ERROR, 0x90, 0, 0, 0, 0, 0, 0] }
                    };
                    self.second = Some((GETID_DONE, ans));
                    a
                }
            }
            0x1e => { // ReadTOC: re-read the table of contents (takes a while)
                if no_disc { self.error(0x80) } else { let a = self.ok(); self.later(CPU_HZ / 2, 2); a }
            }
            _ => self.error(0x40), // not a real command
        };
        self.ready.push_back(first);
    }

    /// schedule a plain "done" answer (INT2 with stat) after `t` cycles
    fn later(&mut self, t: i64, int: u8) {
        self.second = Some((t, Answer { int, bytes: vec![] }));
    }

    /// stop reading/playing/seeking
    fn halt(&mut self) {
        self.drive = Drive::Idle;
        self.sectors.clear();
    }

    /// start a read/play/seek, moving the laser first if Setloc asked for a new spot
    fn begin(&mut self, then: AfterSeek) {
        self.stat |= STAT_MOTOR;
        self.sectors.clear();
        if self.setloc_pending || then == AfterSeek::Stay {
            self.setloc_pending = false;
            let dist = (self.setloc as i64 - self.lba as i64).abs();
            // seeks on the real thing take roughly 1/10th of a second plus more for long jumps
            self.drive_timer = seek_time(dist);
            self.lba = self.setloc;
            if let Some(d) = self.disc.as_mut() { if self.lba >= 0 { d.hint(self.lba as u32); } }
            self.drive = Drive::Seeking { then };
        } else {
            self.drive = if then == AfterSeek::Play { Drive::Playing } else { Drive::Reading };
            self.drive_timer = self.sector_time();
        }
        self.report_count = 0;
    }

    /// Where the laser is, the way the disc's timecode says it: (track number in BCD, index,
    /// sectors into the track).
    ///   - in a track: index 1, counting up from the track's start
    ///   - in the gap before the first track: index 0, counting DOWN to the track's start
    ///     (00:01:68 is "00:00:06": 7 sectors before 00:02:00, and the last gap sector is 0)
    ///   - after the last track: the lead-out, track "AA", counting up from where it starts
    fn position(&self) -> (u8, u8, u32) {
        let Some(d) = self.disc.as_ref() else { return (1, 1, 0) };
        let len = d.length() as i32;
        if self.lba >= len { return (0xaa, 1, (self.lba - len) as u32); }
        if self.lba < 0 { return (to_bcd(d.tracks()[0].number), 0, (-self.lba - 1) as u32); }
        let lba = self.lba as u32;
        let (n, start) = d.tracks().iter().rev().find(|t| t.start <= lba).map(|t| (t.number, t.start)).unwrap_or((1, 0));
        (to_bcd(n), 1, lba - start)
    }

    /// Is the laser in an audio track?
    fn position_is_audio(&self) -> bool {
        let Some(d) = self.disc.as_ref() else { return false };
        if self.lba < 0 || self.lba >= d.length() as i32 { return d.tracks()[0].audio; }
        d.tracks().iter().rev().find(|t| t.start <= self.lba as u32).map(|t| t.audio).unwrap_or(false)
    }

    /// Read the raw sector at `lba`. The gap before the first track and the lead-out after the
    /// last one aren't in disc images, but on a real disc they are blank data sectors with their
    /// own address in the header (the real-hardware log of cdrom/getloc reads "[00:00:29] mode
    /// 2" in the gap and "[73:59:74] mode 2" in the lead-out), so those are made up here.
    /// Before 00:00:00 or too far into the lead-out there's nothing to find.
    fn sector_at(&mut self, lba: i32, raw: &mut [u8; RAW_SECTOR]) -> std::io::Result<()> {
        let Some(d) = self.disc.as_mut() else { return Err(std::io::Error::other("no disc")) };
        let len = d.length() as i32;
        if (0..len).contains(&lba) { return d.read_raw(lba as u32, raw); }
        if lba < -150 || lba >= len + LEADOUT_READABLE { return Err(std::io::Error::other("off the disc")); }
        raw.fill(0);
        raw[1..11].fill(0xff); // sync bytes
        let (m, s, f) = lba_to_msf(lba);
        raw[12..16].copy_from_slice(&[to_bcd(m), to_bcd(s), to_bcd(f), 2]);
        Ok(())
    }

    // ================= time =================

    /// Advance time. Returns true when the drive raises its interrupt.
    pub fn tick(&mut self, cycles: u32) -> bool {
        let c = cycles as i64;
        // 0) the lid: motor spinning down, a swap waiting to close the lid, a TOC being read
        if self.spin_down > 0 {
            self.spin_down -= c;
            if self.spin_down <= 0 && self.lid_open { self.stat &= !STAT_MOTOR; }
        }
        if let Some((t, _)) = &mut self.swap {
            *t -= c;
            if *t <= 0 {
                let (_, d) = self.swap.take().unwrap();
                self.close_lid(d);
            }
        }
        if self.toc_timer > 0 {
            self.toc_timer -= c;
            // spun up and read the new disc's table of contents
            if self.toc_timer <= 0 && self.disc.is_some() && !self.lid_open { self.stat |= STAT_MOTOR; }
        }
        // 1) the command being acknowledged
        if self.command.is_some() {
            self.command_timer -= c;
            if self.command_timer <= 0 {
                let (cmd, p) = self.command.take().unwrap();
                self.second = None;
                self.run_command(cmd, p);
            }
        }
        // 2) the command's second answer
        if let Some((t, _)) = &mut self.second {
            *t -= c;
            if *t <= 0 {
                let (_, mut a) = self.second.take().unwrap();
                if a.bytes.is_empty() { a.bytes = vec![self.stat_byte()]; }
                self.ready.push_back(a);
            }
        }
        // 3) the drive mechanism (seeking, reading sectors, playing audio)
        if self.drive != Drive::Idle {
            self.drive_timer -= c;
            while self.drive_timer <= 0 && self.drive != Drive::Idle {
                self.drive_step();
            }
        }
        // 4) hand the next answer to the CPU once it has acknowledged the last one
        if self.irq_flags & 7 == 0 {
            let next = if let Some(a) = self.ready.pop_front() {
                Some(a)
            } else if let Some(sec) = self.sectors.pop_front() {
                self.current = sec;
                Some(Answer { int: 1, bytes: vec![self.stat_byte()] })
            } else { None };
            if let Some(a) = next {
                if std::env::var_os("PSXP_TRACE_CD").is_some() && a.int != 1 { eprintln!("cd  -> INT{} {:02x?}", a.int, a.bytes); }
                self.response = a.bytes;
                self.response_pos = 0;
                self.irq_flags = (self.irq_flags & !7) | a.int;
                return self.irq_flags & self.irq_enable & 7 != 0;
            }
        }
        false
    }

    /// one "event" of the drive: the seek finished, or the next sector passed under the laser
    fn drive_step(&mut self) {
        match self.drive {
            Drive::Idle => {}
            Drive::Seeking { then } => {
                // a spot that isn't on the disc: the seek fails and the motor stops
                // (psx-spx: "error (stat+4,04h), and stop the drive motor")
                let len = self.disc.as_ref().map(|d| d.length() as i32).unwrap_or(0);
                if self.lba < -150 || self.lba >= len + LEADOUT_READABLE {
                    self.drive = Drive::Idle;
                    self.stat = (self.stat & !STAT_MOTOR) | STAT_SEEK_ERROR;
                    self.ready.push_back(Answer { int: 5, bytes: vec![self.stat_byte(), 0x04] });
                    return;
                }
                match then {
                    AfterSeek::Read => { self.drive = Drive::Reading; self.drive_timer += self.sector_time(); }
                    AfterSeek::Play => { self.drive = Drive::Playing; self.drive_timer += self.sector_time(); }
                    AfterSeek::Stay => {
                        // on a data track the drive reads the header of the sector it landed on
                        let mut raw = [0u8; RAW_SECTOR];
                        let data = !self.position_is_audio();
                        if data && self.sector_at(self.lba, &mut raw).is_ok() {
                            self.last_header.copy_from_slice(&raw[12..20]);
                            self.header_valid = true;
                        }
                        self.drive = Drive::Idle;
                        self.ready.push_back(Answer { int: 2, bytes: vec![self.stat_byte()] });
                    }
                }
            }
            Drive::Reading => { self.drive_timer += self.sector_time(); self.read_sector(); }
            Drive::Playing => { self.drive_timer += self.sector_time(); self.play_sector(); }
        }
    }

    fn read_sector(&mut self) {
        let mut raw = Box::new([0u8; RAW_SECTOR]);
        let lba = self.lba;
        if self.disc.is_none() { return; }
        // (a real CD drive may make us wait here for the sector: the game must see exactly the
        // same timing every time, so we wait rather than let the PC drive's speed leak in)
        let got = self.sector_at(lba, &mut raw);
        self.lba += 1;
        if got.is_err() {
            // reading off the end of the disc or a bad spot
            self.drive = Drive::Idle;
            let a = self.error(0x04);
            self.ready.push_back(a);
            return;
        }
        // data sector header: mm ss ff mode, then subheader: file channel submode coding
        self.last_header.copy_from_slice(&raw[12..20]);
        self.header_valid = true;
        let mode2 = raw[15] == 2;
        let (file, channel, submode, coding) = (raw[16], raw[17], raw[18], raw[19]);
        let realtime_audio = mode2 && submode & 0x44 == 0x44; // "real-time" + "audio" bits
        let wanted = self.mode & MODE_XA_FILTER == 0 || (file == self.filter_file && channel == self.filter_channel);
        if realtime_audio && self.mode & MODE_XA_ADPCM != 0 {
            // music/voice: decode it, the CPU never sees these sectors
            if wanted && !self.muted { self.xa.decode_sector(&raw, coding, &mut self.audio, self.volume); }
            return;
        }
        if realtime_audio && self.mode & MODE_XA_FILTER != 0 && !wanted { return; }
        // a normal data sector: tell the CPU. If it's still busy with an earlier one, keep a few waiting.
        if self.sectors.len() < 8 { self.sectors.push_back(raw); }
    }

    fn play_sector(&mut self) {
        // (the gap before the first track is silent)
        if self.lba < 0 { self.lba += 1; return; }
        let lba = self.lba as u32;
        let Some(d) = self.disc.as_mut() else { return };
        let (track, start) = d.tracks().iter().rev().find(|t| t.start <= lba).map(|t| (t.number, t.start)).unwrap_or((1, 0));
        let next_track = d.tracks().iter().find(|t| t.start > lba).map(|t| t.start).unwrap_or(d.length());
        if lba >= next_track || lba >= d.length() {
            // end of the track
            if self.mode & MODE_AUTOPAUSE != 0 || lba >= d.length() {
                self.drive = Drive::Idle;
                self.ready.push_back(Answer { int: 4, bytes: vec![self.stat & !STAT_ERROR] });
                return;
            }
        }
        let mut raw = [0u8; RAW_SECTOR];
        if d.read_raw(lba, &mut raw).is_ok() && !self.muted {
            // CD audio is already 44.1 kHz 16-bit stereo: 588 sample pairs per sector
            for i in 0..588 {
                let l = i16::from_le_bytes([raw[i * 4], raw[i * 4 + 1]]);
                let r = i16::from_le_bytes([raw[i * 4 + 2], raw[i * 4 + 3]]);
                push_mixed(&mut self.audio, l, r, self.volume);
            }
        }
        self.lba += 1;
        // "report" mode: every 10 sectors, tell the CPU where we are
        if self.mode & MODE_REPORT != 0 {
            self.report_count += 1;
            if self.report_count % 10 == 0 {
                let abs = lba_to_msf(lba as i32);
                let rel = lba_to_msf_raw(lba.saturating_sub(start));
                let a = Answer { int: 1, bytes: vec![self.stat_byte(), to_bcd(track), 1, to_bcd(abs.0), to_bcd(abs.1), to_bcd(abs.2), to_bcd(rel.0), to_bcd(rel.1)] };
                if self.ready.len() < 4 { self.ready.push_back(a); }
            }
        }
    }
}

/// Open a disc from a drive letter or image path and put it in the drive.
pub fn insert(cd: &mut CdRom, arg: &str) -> std::io::Result<()> {
    cd.insert(disc::open(arg)?);
    Ok(())
}

/// how long a seek of `dist` sectors takes, in CPU cycles
fn seek_time(dist: i64) -> i64 {
    // short hops are quick (~1/30 s), crossing the whole disc ~1/2 s
    let frac = (dist as f64 / 300_000.0).min(1.0);
    (CPU_HZ as f64 * (0.03 + 0.45 * frac.sqrt())) as i64
}

/// mix one stereo sample through the CD volume matrix into the queue for the SPU
fn push_mixed(q: &mut VecDeque<(i16, i16)>, l: i16, r: i16, v: [u8; 4]) {
    let (l, r) = (l as i32, r as i32);
    let ol = (l * v[0] as i32 + r * v[2] as i32) >> 7;
    let or = (l * v[1] as i32 + r * v[3] as i32) >> 7;
    // don't let it grow forever if nobody is listening (about 1 second max)
    if q.len() >= 44_100 { q.pop_front(); }
    q.push_back((ol.clamp(-32768, 32767) as i16, or.clamp(-32768, 32767) as i16));
}

// ================= XA-ADPCM =================

/// Decodes the compressed audio sectors. Each sector has 18 "sound groups" of 128 bytes,
/// each holding 8 (4-bit) or 4 (8-bit) runs of 28 samples, and each run says how to
/// predict the next sample from the last two (the "filter") and how loud it is (the "shift").
#[derive(Clone, Default)]
struct XaDecoder {
    /// last two decoded samples per channel (left, right)
    old: [[i32; 2]; 2],
    /// the zigzag resampler: the last 32 samples per channel, where the next one goes, and
    /// how many more samples until the next batch of 7 output samples
    ring: [[i32; 32]; 2],
    p: usize,
    sixstep: u32,
}

/// The 7 zigzag filters (psx-spx "CDROM XA Audio ADPCM Compression", 25-point Zigzag
/// Interpolation). Every 6 samples at 37800Hz become 7 samples at 44100Hz; output k is made
/// from the last 29 samples, each multiplied by ZIGZAG[k][i] / 0x8000.
const ZIGZAG: [[i32; 29]; 7] = [
    [0, 0, 0, 0, 0, -2, 10, -34, 65, -84, 52, 9, -266, 1024, -2680, 9036, 26516, -6016, 3021, -1571, 848, -365, 107, 10, -16, 17, -8, 3, -1],
    [0, 0, 0, -2, 0, 3, -19, 60, -75, 162, -227, 306, -67, -615, 3229, 29883, -4532, 2488, -1471, 882, -424, 166, -27, 5, 6, -8, 3, -1, 0],
    [0, 0, -1, 3, -2, -5, 31, -74, 179, -402, 689, -926, 1272, -1446, 31033, -1446, 1272, -926, 689, -402, 179, -74, 31, -5, -2, 3, -1, 0, 0],
    [0, -1, 3, -8, 6, 5, -27, 166, -424, 882, -1471, 2488, -4532, 29883, 3229, -615, -67, 306, -227, 162, -75, 60, -19, 3, 0, -2, 0, 0, 0],
    [-1, 3, -8, 17, -16, 10, 107, -365, 848, -1571, 3021, -6016, 26516, 9036, -2680, 1024, -266, 9, 52, -84, 65, -34, 10, -1, 0, 1, 0, 0, 0],
    [2, -8, 16, -35, 43, 26, -235, 635, -1352, 2810, -5882, 21472, 15367, -4681, 2062, -839, 347, -68, -23, 70, -35, 17, -5, 0, 0, 0, 0, 0, 0],
    [-5, 17, -35, 70, -23, -68, 347, -839, 2062, -4681, 15367, 21472, -5882, 2810, -1352, 635, -235, 26, 43, -35, 16, -8, 2, 0, 0, 0, 0, 0, 0],
];


const XA_POS: [i32; 4] = [0, 60, 115, 98];
const XA_NEG: [i32; 4] = [0, 0, -52, -55];

impl XaDecoder {
    fn decode_sector(&mut self, raw: &[u8; RAW_SECTOR], coding: u8, out: &mut VecDeque<(i16, i16)>, vol: [u8; 4]) {
        let stereo = coding & 3 == 1;
        let rate: u32 = if (coding >> 2) & 3 == 1 { 18_900 } else { 37_800 };
        let eight_bit = (coding >> 4) & 3 == 1;
        let mut left: Vec<i32> = Vec::with_capacity(4032);
        let mut right: Vec<i32> = Vec::with_capacity(2016);
        for g in 0..18 {
            let grp = &raw[24 + g * 128..24 + g * 128 + 128];
            let units = if eight_bit { 4 } else { 8 };
            for u in 0..units {
                let param = grp[4 + u];
                let shift = (param & 0x0f) as i32;
                let shift = if shift > 12 { 9 } else { shift }; // values above 12 act like 9 on hardware
                let filter = ((param >> 4) & 3) as usize;
                let ch = if stereo { u & 1 } else { 0 };
                for i in 0..28 {
                    let s = if eight_bit {
                        ((grp[16 + i * 4 + u] as i8 as i32) << 8) >> shift
                    } else {
                        let b = grp[16 + i * 4 + u / 2];
                        let nib = (b >> ((u & 1) * 4)) & 0xf;
                        (((nib as i32) << 28) >> 16) >> shift
                    };
                    let [o1, o2] = self.old[ch];
                    let v = (s + ((o1 * XA_POS[filter] + o2 * XA_NEG[filter] + 32) >> 6)).clamp(-32768, 32767);
                    self.old[ch] = [v, o1];
                    if ch == 0 { left.push(v) } else { right.push(v) }
                }
            }
        }
        if !stereo { right = left.clone(); }
        // turn 37.8k into 44.1k with the zigzag filters. At 18.9k every sample goes in
        // twice, making it 37.8k first. (psx-spx isn't sure exactly how the chip does 18.9k;
        // doubling keeps the pitch and length right.)
        let copies = if rate == 18_900 { 2 } else { 1 };
        for i in 0..left.len().min(right.len()) {
            for _ in 0..copies { self.zigzag_in(left[i], right[i], out, vol); }
        }
    }

    /// One 37800Hz sample pair in; every 6th one, 7 44100Hz sample pairs out.
    fn zigzag_in(&mut self, l: i32, r: i32, out: &mut VecDeque<(i16, i16)>, vol: [u8; 4]) {
        self.ring[0][self.p & 31] = l;
        self.ring[1][self.p & 31] = r;
        self.p = self.p.wrapping_add(1);
        if self.sixstep <= 1 {
            self.sixstep = 6;
            for table in &ZIGZAG {
                let mut sum = [0i32; 2];
                for (ch, s) in sum.iter_mut().enumerate() {
                    for i in 1..=29 {
                        *s += self.ring[ch][self.p.wrapping_sub(i) & 31] * table[i - 1] / 0x8000;
                    }
                }
                push_mixed(out, sum[0].clamp(-0x8000, 0x7fff) as i16, sum[1].clamp(-0x8000, 0x7fff) as i16, vol);
            }
        } else {
            self.sixstep -= 1;
        }
    }
}

// ================= little helpers =================

/// the disc's sector numbers start 2 seconds (150 sectors) in
fn msf_to_lba(m: u8, s: u8, f: u8) -> i32 { (m as i32 * 60 + s as i32) * 75 + f as i32 - 150 }
fn lba_to_msf(lba: i32) -> (u8, u8, u8) { lba_to_msf_raw((lba + 150).max(0) as u32) }
fn lba_to_msf_raw(x: u32) -> (u8, u8, u8) { ((x / 75 / 60) as u8, (x / 75 % 60) as u8, (x % 75) as u8) }
fn bcd(v: u8) -> u8 { (v >> 4) * 10 + (v & 0xf) }
fn to_bcd(v: u8) -> u8 { ((v / 10) << 4) | (v % 10) }


// ---------------- save states (see state.rs: every field is listed, saved or skipped) ----------------
crate::snap!(CdRom { index, params, response, response_pos, irq_enable, irq_flags, data, data_pos, busy,
    command, command_timer, second, ready, stat, mode, drive, drive_timer, setloc, setloc_pending, lba, sectors,
    current, last_header, header_valid, filter_file, filter_channel, muted, region, volume, volume_next, audio, xa,
    report_count, lid_open, spin_down, toc_timer }
    // the disc itself isn't saved: it's the game you load the state into
    skip { disc, swap });
crate::snap!(Answer { int, bytes });
crate::snap_list!(Answer; VecDeque<Answer>);
crate::snap!(XaDecoder { old, ring, p, sixstep });
crate::snap_enum!(AfterSeek { Read, Play, Stay });

impl crate::state::Snap for Drive {
    fn save(&self, out: &mut Vec<u8>) {
        match self {
            Drive::Idle => out.push(0),
            Drive::Seeking { then } => { out.push(1); then.save(out); }
            Drive::Reading => out.push(2),
            Drive::Playing => out.push(3),
        }
    }
    fn load(&mut self, data: &[u8]) {
        *self = match data.first() {
            Some(0) => Drive::Idle,
            Some(1) => { let mut then = AfterSeek::Stay; then.load(&data[1..]); Drive::Seeking { then } }
            Some(2) => Drive::Reading,
            Some(3) => Drive::Playing,
            _ => return,
        };
    }
}
impl crate::state::Snap for (u8, Vec<u8>) {
    fn save(&self, out: &mut Vec<u8>) { out.push(self.0); self.1.save(out); }
    fn load(&mut self, data: &[u8]) { if let Some(&c) = data.first() { self.0 = c; self.1.load(&data[1..]); } }
}
impl crate::state::Snap for (i64, Answer) {
    fn save(&self, out: &mut Vec<u8>) { out.extend_from_slice(&self.0.to_le_bytes()); self.1.save(out); }
    fn load(&mut self, data: &[u8]) {
        if data.len() < 8 { return; }
        self.0 = i64::from_le_bytes(data[..8].try_into().unwrap());
        self.1.load(&data[8..]);
    }
}
impl crate::state::Snap for Box<[u8; RAW_SECTOR]> {
    fn save(&self, out: &mut Vec<u8>) { (**self).save(out); }
    fn load(&mut self, data: &[u8]) { (**self).load(data); }
}
impl crate::state::Snap for VecDeque<Box<[u8; RAW_SECTOR]>> {
    fn save(&self, out: &mut Vec<u8>) { for s in self { out.extend_from_slice(&s[..]); } }
    fn load(&mut self, data: &[u8]) {
        if data.len() % RAW_SECTOR != 0 { return; }
        self.clear();
        for c in data.chunks(RAW_SECTOR) { self.push_back(Box::new(c.try_into().unwrap())); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// XA audio: every 6 samples at 37800Hz come out as 7 at 44100Hz, and a steady input
    /// comes out steady (the zigzag tables add up to about 0.906, so a bit quieter).
    #[test]
    fn xa_zigzag_makes_7_samples_from_6() {
        let mut x = XaDecoder::default();
        let mut out = VecDeque::new();
        let full = [0x80, 0, 0, 0x80]; // CD volume: left->left, right->right at 100%
        for _ in 0..600 { x.zigzag_in(10_000, -10_000, &mut out, full); }
        assert_eq!(out.len(), 700);
        let (l, r) = out[650];
        assert!((l as i32 - 9_060).abs() < 30 && (r as i32 + 9_060).abs() < 30, "steady input stays steady: {l} {r}");
        // the 7 filters add up to slightly different totals (29669..29725 out of 32768), so a
        // steady input comes out with a tiny zigzag (psx-spx: "inaudible 22050Hz noise")
        let batch: Vec<i16> = out.iter().skip(693).map(|s| s.0).collect();
        assert_eq!(batch, [9055, 9071, 9056, 9071, 9055, 9063, 9063]);
    }

    #[test]
    fn msf_round_trip() {
        assert_eq!(msf_to_lba(0, 2, 0), 0);
        assert_eq!(lba_to_msf(16), (0, 2, 16));
        assert_eq!(bcd(0x59), 59);
        assert_eq!(to_bcd(59), 0x59);
    }

    #[test]
    fn getstat_answers_after_ack_delay() {
        let mut cd = CdRom::new();
        cd.write(0, 1); cd.write(2, 0x1f); // enable all interrupts
        cd.write(0, 0); cd.write(1, 0x01); // Getstat
        assert!(cd.read(0) & 0x80 != 0, "busy while the drive thinks");
        assert!(!cd.tick(1000));
        let mut fired = false;
        for _ in 0..100 { if cd.tick(1000) { fired = true; break; } }
        assert!(fired);
        cd.write(0, 1);
        assert_eq!(cd.read(3) & 7, 3);
        assert_eq!(cd.read(1), STAT_SHELL_OPEN);
    }

    /// a tiny disc: one data track of 200 blank sectors
    struct Blank;
    impl Disc for Blank {
        fn tracks(&self) -> &[disc::Track] {
            static T: [disc::Track; 1] = [disc::Track { number: 1, audio: false, start: 0 }];
            &T
        }
        fn length(&self) -> u32 { 200 }
        fn read_raw(&mut self, _: u32, out: &mut [u8; RAW_SECTOR]) -> std::io::Result<()> { out.fill(0); Ok(()) }
    }

    /// send a command and collect the answers that arrive within `ms` milliseconds
    fn send(cd: &mut CdRom, cmd: u8, ms: i64) -> Vec<(u8, Vec<u8>)> {
        cd.write(0, 0); cd.write(1, cmd);
        wait(cd, ms)
    }
    fn wait(cd: &mut CdRom, ms: i64) -> Vec<(u8, Vec<u8>)> {
        let mut got = vec![];
        for _ in 0..ms * CPU_HZ / 1000 / 1000 {
            if cd.tick(1000) {
                cd.write(0, 1);
                let int = cd.read(3) & 7;
                let n = cd.response.len();
                let bytes = (0..n).map(|_| cd.read(1)).collect();
                got.push((int, bytes));
                cd.write(3, 0x1f); // acknowledge
            }
        }
        got
    }

    #[test]
    fn opening_and_closing_the_lid() {
        let mut cd = CdRom::new();
        cd.write(0, 1); cd.write(2, 0x1f);
        cd.insert(Box::new(Blank));
        assert_eq!(send(&mut cd, 0x01, 20), vec![(3, vec![STAT_MOTOR])]);
        // open: INT5 "door opened", then the shell bit stays on while it's open
        cd.open_lid();
        assert_eq!(wait(&mut cd, 5), vec![(5, vec![STAT_ERROR, 0x08])]);
        assert_eq!(send(&mut cd, 0x01, 20), vec![(3, vec![STAT_SHELL_OPEN | STAT_MOTOR])]);
        wait(&mut cd, 600); // motor stops
        assert_eq!(send(&mut cd, 0x01, 20), vec![(3, vec![STAT_SHELL_OPEN])]);
        assert_eq!(send(&mut cd, 0x06, 20)[0].0, 5, "can't read with the lid open");
        // close with a disc: the shell bit is still reported once, then cleared
        cd.close_lid(Some(Box::new(Blank)));
        // (the motor shows as on only once the disc has spun up)
        assert_eq!(send(&mut cd, 0x01, 20), vec![(3, vec![STAT_SHELL_OPEN])]);
        assert_eq!(send(&mut cd, 0x01, 20), vec![(3, vec![0])]);
        // while the TOC is being read: "not ready"; a second later it reads again
        assert_eq!(send(&mut cd, 0x1a, 20), vec![(5, vec![STAT_ERROR, 0x80])]);
        wait(&mut cd, 1000);
        assert_eq!(send(&mut cd, 0x01, 20), vec![(3, vec![STAT_MOTOR])]);
        let id = send(&mut cd, 0x1a, 50);
        assert_eq!(id[1].0, 2, "GetID works again: {id:?}");
    }

    #[test]
    fn swap_disc_closes_the_lid_a_second_later() {
        let mut cd = CdRom::new();
        cd.write(0, 1); cd.write(2, 0x1f);
        cd.insert(Box::new(Blank));
        cd.swap_disc(Some(Box::new(Blank)));
        assert!(cd.lid_is_open());
        wait(&mut cd, 900);
        assert!(cd.lid_is_open());
        wait(&mut cd, 200);
        assert!(!cd.lid_is_open() && cd.disc.is_some());
    }
}
