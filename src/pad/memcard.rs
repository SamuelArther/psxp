//! A PS1 memory card: 128KB, split into 1024 "sectors" (also called frames) of 128 bytes.
//!
//! The console talks to it through the controller port (address byte 81h), and it knows
//! three commands:
//!   'R' (52h) read one sector,  'W' (57h) write one sector,  'S' (53h) "who are you?"
//! Every answer starts with the FLAG byte. FLAG bit 3 means "this card was just plugged in
//! and nobody has written to it yet", so games can notice when you swap cards.
//! Each sector travels with a checksum: the two address bytes and all 128 data bytes
//! XORed together. If it doesn't match, the card refuses the write.
//!
//! The card image on disk is the plain raw format (.mcd / .mcr): exactly 131072 bytes,
//! sector 0 first.

use std::io::Write;
use std::path::Path;

/// 128KB: 1024 sectors x 128 bytes.
pub const CARD_SIZE: usize = 128 * 1024;
const SECTORS: u16 = 1024;

/// Real Sony cards take a long breather (about 31000 cycles) before the 7th byte of a
/// read gets its /ACK: that's when they fetch the sector.
const READ_FETCH_DELAY: u32 = 31_000;

/// One memory card slot. Plain fields so save states can copy it.
#[derive(Clone, Debug)]
pub struct MemCard {
    /// Is there a card in the slot at all?
    pub inserted: bool,
    /// The card's whole contents (128KB).
    pub data: Vec<u8>,
    /// FLAG byte: 08h when just plugged in, 00h once the game has written something.
    pub flag: u8,
    /// The game changed the card since the frontend last saved it to disk.
    pub dirty: bool,
    // ---- where we are in the current command ----
    step: u16,        // bytes swapped since the address byte
    done: bool,       // we stopped answering (end of the command, or something was wrong)
    cmd: u8,
    addr_hi: u8,
    sector: u16,
    sum: u8,          // running checksum
    prev: u8,         // the last byte the console sent (some answers just echo it)
    sum_ok: bool,
    buf: Vec<u8>,     // the sector being written (128 bytes)
}

impl MemCard {
    /// An empty slot (no card).
    pub fn empty_slot() -> Self {
        MemCard {
            inserted: false,
            data: Vec::new(),
            flag: 0x08,
            dirty: false,
            step: 0,
            done: false,
            cmd: 0,
            addr_hi: 0,
            sector: 0,
            sum: 0,
            prev: 0,
            sum_ok: false,
            buf: vec![0; 128],
        }
    }

    /// A card made from a raw 128KB image.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() != CARD_SIZE {
            return Err(format!("a memory card image must be exactly {CARD_SIZE} bytes, this one is {}", bytes.len()));
        }
        let mut c = Self::empty_slot();
        c.inserted = true;
        c.data = bytes.to_vec();
        c.flag = 0x08; // "just plugged in"
        Ok(c)
    }

    /// In the middle of a write command (so saving the file now could catch half a save)?
    pub fn busy(&self) -> bool { self.inserted && self.cmd == b'W' && self.step > 0 && !self.done }

    /// The console just said 81h ("memory card, listen up").
    pub(super) fn start(&mut self) { self.step = 0; self.cmd = 0; self.done = false; }

    /// Swap one byte. Returns (our answer, Some(extra /ACK delay) if we want another byte).
    pub(super) fn exchange(&mut self, tx: u8) -> (u8, Option<u32>) {
        // once a card stops answering, it stays quiet until it's selected again
        if self.done { return (0xff, None); }
        self.step = self.step.saturating_add(1);
        let s = self.step;
        let (out, ack) = if s == 1 {
            self.cmd = tx;
            // any other command gets the FLAG byte and then silence
            (self.flag, matches!(tx, b'R' | b'W' | b'S').then_some(0))
        } else {
            match self.cmd {
                b'R' => self.read_step(s, tx),
                b'W' => self.write_step(s, tx),
                b'S' => Self::id_step(s),
                _ => (0xff, None),
            }
        };
        self.prev = tx;
        if ack.is_none() { self.done = true; }
        (out, ack)
    }

    /// Read: 81 52 00 00 MSB LSB 00 00 00 00 [128 x 00] 00 00
    ///  ->   -- FL 5A 5D 00  pre 5C 5D MSB LSB [128 data] CHK 47
    fn read_step(&mut self, s: u16, tx: u8) -> (u8, Option<u32>) {
        let valid = self.sector < SECTORS;
        match s {
            2 => (0x5a, Some(0)),
            3 => (0x5d, Some(0)),
            4 => { self.addr_hi = tx; (0x00, Some(0)) }
            5 => { self.sector = (self.addr_hi as u16) << 8 | tx as u16; (self.prev, Some(0)) }
            6 => (0x5c, Some(READ_FETCH_DELAY)),
            7 => (0x5d, Some(0)),
            // the card repeats the sector number back, or FFFFh if it doesn't exist
            8 => if valid { ((self.sector >> 8) as u8, Some(0)) } else { (0xff, Some(0)) },
            9 => {
                if !valid { return (0xff, None); } // bad sector: stop right here
                self.sum = (self.sector >> 8) as u8 ^ self.sector as u8;
                (self.sector as u8, Some(0))
            }
            10..=137 => {
                let b = self.data[self.sector as usize * 128 + (s - 10) as usize];
                self.sum ^= b;
                (b, Some(0))
            }
            138 => (self.sum, Some(0)),
            139 => (0x47, None), // 'G' = good, and that's the end
            _ => (0xff, None),
        }
    }

    /// Write: 81 57 00 00 MSB LSB [128 data] CHK 00 00 00
    ///  ->    -- FL 5A 5D 00  pre [128 x pre]  pre 5C 5D end
    /// end = 47h good, 4Eh bad checksum, FFh bad sector.
    fn write_step(&mut self, s: u16, tx: u8) -> (u8, Option<u32>) {
        match s {
            2 => (0x5a, Some(0)),
            3 => (0x5d, Some(0)),
            4 => { self.addr_hi = tx; (0x00, Some(0)) }
            5 => {
                self.sector = (self.addr_hi as u16) << 8 | tx as u16;
                self.sum = self.addr_hi ^ tx;
                (self.prev, Some(0))
            }
            6..=133 => {
                self.buf[(s - 6) as usize] = tx;
                self.sum ^= tx;
                (self.prev, Some(0))
            }
            134 => {
                // the checksum byte: if everything checks out, store the sector
                self.sum_ok = tx == self.sum;
                if self.sum_ok && self.sector < SECTORS {
                    let at = self.sector as usize * 128;
                    self.data[at..at + 128].copy_from_slice(&self.buf);
                    self.flag &= !0x08; // no longer a "new card"
                    self.dirty = true;
                }
                (self.prev, Some(0))
            }
            135 => (0x5c, Some(0)),
            136 => (0x5d, Some(0)),
            137 => {
                let end = if self.sector >= SECTORS { 0xff } else if !self.sum_ok { 0x4e } else { 0x47 };
                (end, None)
            }
            _ => (0xff, None),
        }
    }

    /// Get ID: 81 53 00 00 00 00 00 00 00 00 -> -- FL 5A 5D 5C 5D 04 00 00 80
    fn id_step(s: u16) -> (u8, Option<u32>) {
        match s {
            2 => (0x5a, Some(0)),
            3 => (0x5d, Some(0)),
            4 => (0x5c, Some(0)),
            5 => (0x5d, Some(0)),
            6 => (0x04, Some(0)),
            7 => (0x00, Some(0)),
            8 => (0x00, Some(0)),
            9 => (0x80, None),
            _ => (0xff, None),
        }
    }
}

/// A brand-new, freshly formatted card, the way Sony's own formatter lays it out:
/// a header sector ("MC"), 15 empty directory entries, an empty broken-sector list.
pub fn formatted_card() -> Vec<u8> {
    let mut d = vec![0u8; CARD_SIZE];
    // every sector in block 0 ends with a checksum: all its other bytes XORed together
    let seal = |d: &mut Vec<u8>, frame: usize| {
        let f = &mut d[frame * 128..frame * 128 + 128];
        f[127] = f[..127].iter().fold(0, |a, b| a ^ b);
    };
    // sector 0: the header
    d[0] = b'M';
    d[1] = b'C';
    seal(&mut d, 0);
    // sectors 1..15: one directory entry per save block, all "free"
    for f in 1..16 {
        let o = f * 128;
        d[o] = 0xa0;                       // A0h = free (never used)
        d[o + 8] = 0xff;                   // no next block
        d[o + 9] = 0xff;
        seal(&mut d, f);
    }
    // sectors 16..35: list of broken sectors (FFFFFFFFh = none)
    for f in 16..36 {
        let o = f * 128;
        d[o..o + 4].fill(0xff);
        seal(&mut d, f);
    }
    // sectors 36..62: spare sectors for broken ones, plus unused, all FFh
    d[36 * 128..63 * 128].fill(0xff);
    // sector 63: the "write test" sector, a copy of the header
    d.copy_within(0..128, 63 * 128);
    d
}

/// Save a card image without risk: write a temporary file next to it first, then swap
/// it in. If the computer crashes halfway, the old file is still fine.
pub fn save_card_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}


// ---------------- save states (see state.rs: every field is listed, saved or skipped) ----------------
crate::snap!(MemCard { flag, step, done, cmd, addr_hi, sector, sum, prev, sum_ok, buf }
    // what's ON the card is your memory card file, not part of the moment in time: loading a
    // state never rolls back your game saves
    skip { inserted, data, dirty });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatted_card_layout() {
        let d = formatted_card();
        assert_eq!(&d[0..2], b"MC");
        assert_eq!(d[127], 0x0e); // the well-known header checksum
        assert_eq!(d[128], 0xa0);
        assert_eq!(d[255], 0xa0); // A0 ^ FF ^ FF
        assert_eq!(&d[63 * 128..64 * 128], &d[0..128]);
    }

    #[test]
    fn save_file_round_trip() {
        let dir = std::env::temp_dir().join(format!("psxp-mcd-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("card.mcd");
        save_card_file(&p, &formatted_card()).unwrap();
        save_card_file(&p, &formatted_card()).unwrap(); // replacing an existing file works too
        assert_eq!(std::fs::read(&p).unwrap(), formatted_card());
        assert!(MemCard::from_bytes(&[0; 100]).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
