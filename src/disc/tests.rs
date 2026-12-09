//! Checks every disc image format against the plain .cue/.bin it was made from.
//!
//! The images come from tests/mkdiscs.py (which squeezes them with OTHER programs'
//! compressors). They're too big to keep in git, so make them first and say where:
//!     python -I tests/mkdiscs.py make DIR tests/roms/gpu/quad/quad.exe
//!     PSXP_TEST_DISCS=DIR cargo test disc::tests
//! Without PSXP_TEST_DISCS these tests just skip.

use super::*;

fn dir() -> Option<std::path::PathBuf> {
    let d = std::env::var_os("PSXP_TEST_DISCS").map(std::path::PathBuf::from);
    if d.is_none() { eprintln!("(PSXP_TEST_DISCS not set: skipping the disc image tests)"); }
    d
}

fn p(d: &std::path::Path, name: &str) -> String { d.join(name).to_string_lossy().into_owned() }

fn same(d: &std::path::Path, reference: &str, other: &str) {
    let mut a = open(&p(d, reference)).unwrap_or_else(|e| panic!("{reference}: {e}"));
    let mut b = open(&p(d, other)).unwrap_or_else(|e| panic!("{other}: {e}"));
    match compare(&mut *a, &mut *b) {
        Ok(n) => eprintln!("{other}: {n} sectors match {reference} ({})", b.info()),
        Err(e) => panic!("{other} vs {reference}: {e}"),
    }
}

#[test]
fn chd_every_codec_matches_the_bin() {
    let Some(d) = dir() else { return };
    for f in ["test_cdlz.chd", "test_cdzl.chd", "test_cdzs.chd", "test_cdfl.chd", "test_cdlz_cdzl_cdfl.chd",
              "test_zlib.chd", "test_lzma.chd", "test_zstd.chd", "test_flac.chd", "test_cdzs_cdzl_zstd_flac.chd",
              "test_plain.chd", "test_v4.chd", "test_nopregap.chd", "disc2.chd"] {
        same(&d, if f == "disc2.chd" { "disc2.cue" } else { "test.cue" }, f);
    }
    // Mode 1 sectors: chdman strips their ECC and we rebuild it
    same(&d, "mode1.cue", "mode1_cdlz.chd");
    // a child CHD with its parent next to it
    same(&d, "child.cue", "family/child.chd");
}

#[test]
fn chd_v3_sectors_match() {
    // v3 track info (CHTR) has no pregap fields, so only the sectors are compared
    let Some(d) = dir() else { return };
    let mut a = open(&p(&d, "test.cue")).unwrap();
    let mut b = open(&p(&d, "test_v3.chd")).unwrap();
    assert_eq!(a.length(), b.length());
    let (mut x, mut y) = ([0u8; RAW_SECTOR], [0u8; RAW_SECTOR]);
    for lba in 0..a.length() {
        a.read_raw(lba, &mut x).unwrap();
        b.read_raw(lba, &mut y).unwrap();
        assert!(x == y, "sector {lba}");
    }
}

#[test]
fn chd_missing_parent_is_a_clear_error() {
    let Some(d) = dir() else { return };
    let e = open(&p(&d, "orphan/child.chd")).err().expect("should fail").to_string();
    assert!(e.contains("parent"), "{e}");
}

#[test]
fn iso_variants() {
    let Some(d) = dir() else { return };
    // a 2352-byte ".iso" is really a .bin: identical to the data track
    let mut bin = open(&p(&d, "test.cue")).unwrap();
    let mut raw = open(&p(&d, "raw2352.iso")).unwrap();
    let (mut x, mut y) = ([0u8; RAW_SECTOR], [0u8; RAW_SECTOR]);
    for lba in 0..raw.length() {
        bin.read_raw(lba, &mut x).unwrap();
        raw.read_raw(lba, &mut y).unwrap();
        assert!(x == y, "raw2352.iso sector {lba}");
    }
    // a computer (Mode 1) .iso comes back as exactly the Mode 1 sectors, ECC and all
    same(&d, "mode1.cue", "mode1.iso");
    // a PlayStation .iso: same data, rebuilt as Mode 2 Form 1 with blank subheaders and
    // correct EDC/ECC; the PS1 file system still reads
    let mut iso = open(&p(&d, "test.iso")).unwrap();
    assert!(iso.info().contains("PlayStation"));
    for lba in 0..iso.length() {
        bin.read_raw(lba, &mut x).unwrap();
        iso.read_raw(lba, &mut y).unwrap();
        assert_eq!(x[..16], y[..16], "sync/header of sector {lba}");
        assert_eq!(y[16..24], [0; 8]);
        if x[18] & 0x20 == 0 { assert_eq!(x[24..2072], y[24..2072], "data of sector {lba}"); } // (Form 2 sectors are lost in an .iso)
        assert!(sector::ecc_ok(&y, true), "ECC of sector {lba}");
        assert_eq!(u32::from_le_bytes(y[2072..2076].try_into().unwrap()), sector::edc(&y[16..2072]));
    }
    let cnf = read_root_file(&mut *iso, "SYSTEM.CNF").unwrap().unwrap();
    assert!(String::from_utf8_lossy(&cnf).contains("PSX.EXE"));
    assert_eq!(volume_id(&mut *iso).as_deref(), Some("PSXP_TEST"));
}

#[test]
fn the_bin_has_correct_ecc() {
    // our own EDC/ECC agrees with mkdiscs.py's (two separate implementations)
    let Some(d) = dir() else { return };
    let mut bin = open(&p(&d, "test.cue")).unwrap();
    let mut x = [0u8; RAW_SECTOR];
    for lba in 0..bin.tracks()[1].start - 150 {
        bin.read_raw(lba, &mut x).unwrap();
        if x[18] & 0x20 == 0 { assert!(sector::ecc_ok(&x, true), "sector {lba}"); }
    }
}

#[test]
fn pbp_single_and_multi_disc() {
    let Some(d) = dir() else { return };
    same(&d, "test.cue", "test.pbp");
    let list = playlist(&p(&d, "multi.pbp")).unwrap();
    assert_eq!(list.len(), 2);
    same(&d, "test.cue", "multi.pbp?disc=1");
    same(&d, "disc2.cue", "multi.pbp?disc=2");
    assert!(open(&p(&d, "test.pbp")).unwrap().info().contains("PSXP Test Disc"));
    let e = open(&p(&d, "encrypted.pbp")).err().unwrap().to_string();
    assert!(e.contains("encrypted"), "{e}");
    let e = open(&p(&d, "pspgame.pbp")).err().unwrap().to_string();
    assert!(e.contains("PSP game"), "{e}");
}

#[test]
fn m3u_lists_the_discs() {
    let Some(d) = dir() else { return };
    let list = playlist(&p(&d, "game.m3u")).unwrap();
    assert_eq!(list.len(), 2);
    assert!(list[0].ends_with("test.cue") && list[1].ends_with("disc2.chd"), "{list:?}");
    // opening the .m3u opens disc 1
    same(&d, "test.cue", "game.m3u");
    let mut d2 = open(&list[1]).unwrap();
    assert_eq!(volume_id(&mut *d2).as_deref(), Some("PSXP_TEST_DISC_2"));
    assert!(looks_like_disc(&p(&d, "game.m3u")) && looks_like_disc(&p(&d, "test_cdlz.chd")) && looks_like_disc(&p(&d, "test.iso")));
}

/// Rebuild the EDC/ECC of every sector of a real pressed disc's raw dump and check we get
/// exactly what the factory wrote:  PSXP_REAL_BIN=game.bin cargo test real_disc
#[test]
fn rebuilt_edc_ecc_match_a_real_disc() {
    let Some(path) = std::env::var_os("PSXP_REAL_BIN") else { eprintln!("(PSXP_REAL_BIN not set: skipping)"); return };
    use std::io::Read;
    let mut f = std::io::BufReader::new(std::fs::File::open(path).unwrap());
    let mut s = [0u8; RAW_SECTOR];
    let (mut lba, mut form1, mut form2, mut mode1) = (0u32, 0u32, 0u32, 0u32);
    let mut bad = Vec::new();
    while f.read_exact(&mut s).is_ok() {
        let sub = [s[16], s[17], s[18], s[19]];
        let rebuilt = match s[15] {
            1 => { mode1 += 1; Some(sector::mode1(lba, &s[16..2064])) }
            2 if sub[2] & 0x20 == 0 => { form1 += 1; Some(sector::mode2_form1(lba, sub, &s[24..2072])) }
            2 => {
                form2 += 1;
                // Form 2's EDC is optional (0 = none)
                let stored = u32::from_le_bytes(s[2348..2352].try_into().unwrap());
                let mine = sector::mode2_form2(lba, sub, &s[24..2348]);
                if stored != 0 && mine[..] != s[..] { bad.push(lba); }
                None
            }
            _ => None,
        };
        if let Some(r) = rebuilt { if r[..] != s[..] { bad.push(lba); } }
        lba += 1;
    }
    eprintln!("{lba} sectors: {mode1} Mode 1, {form1} Form 1, {form2} Form 2; {} differ {:?}", bad.len(), &bad[..bad.len().min(10)]);
    assert!(bad.is_empty());
}
