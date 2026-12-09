//! .iso disc images: just the 2048 data bytes of every sector, one after another.
//!
//! That's fine for computer CDs (Mode 1), but PlayStation discs are Mode 2: each sector
//! also has a "subheader" saying what kind of sector it is, and some sectors (XA audio,
//! FMV video) hold 2324 bytes instead of 2048. A 2048-byte .iso throws all that away, so
//! those games lose their music and movies. We still serve what's there, rebuilt as
//! Mode 2 Form 1 sectors with a blank subheader, and warn that a .bin/.cue or .chd copy
//! is better.

use super::{sector, Disc, Track, RAW_SECTOR};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub struct Iso {
    file: File,
    sectors: u32,
    /// a PlayStation disc: rebuild Mode 2 Form 1 sectors instead of Mode 1
    ps1: bool,
    tracks: Vec<Track>,
}

impl Iso {
    pub fn open(path: &Path) -> std::io::Result<Iso> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        if size % 2048 != 0 {
            return Err(std::io::Error::other(format!("{} isn't a 2048-byte-sector ISO ({size} bytes)", path.display())));
        }
        let sectors = (size / 2048) as u32;
        let mut iso = Iso { file, sectors, ps1: false, tracks: vec![Track { number: 1, audio: false, start: 0 }] };
        if matches!(super::read_root_file(&mut iso, "SYSTEM.CNF"), Ok(Some(_))) {
            iso.ps1 = true;
            println!("[psxp] warning: {} is a PlayStation disc saved as a 2048-byte .iso. That format throws away the", path.display());
            println!("[psxp]          XA audio/video sectors and sector subheaders, so music and movies may be missing.");
            println!("[psxp]          A .bin/.cue or .chd copy of the disc works better.");
        }
        Ok(iso)
    }

    fn data(&mut self, lba: u32) -> std::io::Result<Vec<u8>> {
        let mut d = vec![0u8; 2048];
        if lba < self.sectors {
            self.file.seek(SeekFrom::Start(lba as u64 * 2048))?;
            self.file.read_exact(&mut d)?;
        }
        Ok(d)
    }
}

impl Disc for Iso {
    fn tracks(&self) -> &[Track] { &self.tracks }
    fn length(&self) -> u32 { self.sectors }
    fn info(&self) -> String {
        if self.ps1 { "2048-byte ISO of a PlayStation disc (served as Mode 2 Form 1, blank subheaders)".into() }
        else { "2048-byte ISO (served as Mode 1)".into() }
    }
    fn read_raw(&mut self, lba: u32, out: &mut [u8; RAW_SECTOR]) -> std::io::Result<()> {
        let d = self.data(lba)?;
        let s = if self.ps1 { sector::mode2_form1(lba, [0; 4], &d) } else { sector::mode1(lba, &d) };
        out.copy_from_slice(&s[..]);
        Ok(())
    }
    // the data is right there: no need to build a whole sector to read a file
    fn read_data(&mut self, lba: u32) -> std::io::Result<Vec<u8>> { self.data(lba) }
}
