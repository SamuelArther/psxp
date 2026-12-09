//! The PSXP boot screens: Samuel's design, made by bios/art/bootscreen.py.
//!
//! Screen 1 (every boot): light grey, the red/orange/yellow chip turned like a diamond
//! with gold pins, navy "PSXP" above and "(c) SAMUEL ARTHER 2026" below, and the boot sound.
//! Screen 2 (only with a PlayStation game disc in): the black chip with silver pins and
//! its laser engraving, "PSXP" in four colours and "PSXperience", and the chime.
//!
//! The picture isn't stored frame by frame (that wouldn't fit in the ROM). bootscreen.py
//! stores each screen once, as GPU commands at full brightness, and marks which words are
//! colours. Every frame we send those commands again with the colours scaled by the fade
//! amount. The letters are stored 1 bit per pixel and turned into a 15-bit texture here.

use crate::gpu;
use crate::hw::*;

#[repr(C, align(4))]
struct Blob<const N: usize>([u8; N]);
static BLOB: Blob<{ include_bytes!("../art/bootscreen.bin").len() }> = Blob(*include_bytes!("../art/bootscreen.bin"));

/// Word n of the header (see export_rom in bootscreen.py).
fn hdr(n: usize) -> u32 { word_at(4 * n) }
fn word_at(off: usize) -> u32 { unsafe { (BLOB.0.as_ptr().add(off) as *const u32).read_volatile() } }

// the header, word by word
const TEX_W: usize = 1;
const TEX_H: usize = 2;
const TEX_X: usize = 3;
const TEX_Y: usize = 4;
const SCENE1: usize = 5; // offset, then length in words
const SCENE2: usize = 7;
const TEX: usize = 9;
const SOUND: usize = 10; // offset, length, where the chime starts
const SOUND_LEN: usize = 11;
const CHIME_AT: usize = 12;

// spare RAM to stage things in (DMA can only read from RAM, not from the ROM).
// The game isn't loaded yet, so this is free.
const TEX_BUF: u32 = 0x8010_0000;
const SOUND_BUF: u32 = 0x8012_0000;

const SPU_ADDR: u32 = 0x1000; // where the sound goes in SPU RAM (after the capture buffers)
const SPU_ON: u16 = 0xc001;   // SPU on, not muted, CD audio in (what spu_init left)
const DMA2: u32 = 0x1f80_10a0;
const DMA4: u32 = 0x1f80_10c0;

fn xy(x: u32, y: u32) -> u32 { (x & 0xffff) | (y << 16) }

/// Wait for a DMA channel to finish (CHCR bit 24 goes back to 0).
fn dma_wait(ch: u32) {
    let mut n = 0u32;
    while r32(ch + 8) & (1 << 24) != 0 && n < 5_000_000 { n += 1; }
}

/// Start a RAM -> device DMA in blocks (the length must be a whole number of words).
fn dma_to_device(ch: u32, src: u32, words: u32) {
    let bs = [16u32, 8, 4, 2, 1].into_iter().find(|b| words % b == 0).unwrap_or(1);
    let chan = (ch - 0x1f80_1080) / 0x10;
    w32(DPCR, r32(DPCR) | (8 << (chan * 4))); // switch the channel on
    w32(ch, src & 0x00ff_fffc);
    w32(ch + 4, ((words / bs) << 16) | bs);
    w32(ch + 8, 0x0100_0201); // RAM -> device, block mode, start
    dma_wait(ch);
}

/// Wait until the SPU has taken a new mode (SPUSTAT bits 0-5 copy SPUCNT bits 0-5).
fn spu_mode(v: u16) {
    w16(SPU_CTRL, v);
    let mut n = 0u32;
    while r16(SPU_STAT) & 0x3f != v & 0x3f && n < 100_000 { n += 1; }
}

/// Wait until the GPU can take a new command.
fn gpu_ready() {
    let mut n = 0u32;
    while gpu::status() & (1 << 26) == 0 && n < 1_000_000 { n += 1; }
}

/// 640x480 interlaced NTSC picture, the letters in VRAM, the sounds in SPU RAM.
fn setup() {
    gpu::gp1(0x0000_0000);                           // reset the GPU
    gpu::gp1(0x0800_0027);                           // 640x480 interlaced, NTSC, 15-bit
    gpu::gp1(0x0500_0000);                           // show VRAM from (0,0)
    gpu::gp1(0x0600_0000 | 0x260 | (0xc60 << 12));   // horizontal picture range
    gpu::gp1(0x0700_0000 | 0x10 | (0x100 << 10));    // vertical picture range

    // the letters: 1 bit per pixel -> white (0x7FFF) or see-through (0)
    let (tw, th) = (hdr(TEX_W), hdr(TEX_H));
    let bits = unsafe { BLOB.0.as_ptr().add(hdr(TEX) as usize) };
    for n in 0..tw * th {
        let on = unsafe { bits.add((n >> 3) as usize).read_volatile() } & (1 << (n & 7)) != 0;
        w16(TEX_BUF + n * 2, if on { 0x7fff } else { 0 });
    }
    gpu_ready();
    gpu::gp1(0x0400_0002);                           // DMA direction: CPU -> GP0
    gpu::gp0(&[0xa000_0000, xy(hdr(TEX_X), hdr(TEX_Y)), xy(tw, th)]);
    dma_to_device(DMA2, TEX_BUF, tw * th / 2);
    gpu_ready();
    gpu::gp1(0x0400_0000);                           // DMA direction: off

    draw(SCENE1, 0, 1);                              // a black frame first,
    gpu::gp1(0x0300_0000);                           // then switch the picture on

    // both sounds into SPU RAM with DMA
    let len = hdr(SOUND_LEN);
    let src = unsafe { BLOB.0.as_ptr().add(hdr(SOUND) as usize) } as u32;
    for i in (0..len).step_by(4) { w32(SOUND_BUF + i, r32(src + i)); }
    w16(0x1f80_1dac, 0x0004);                        // transfer type: normal
    w16(0x1f80_1da6, (SPU_ADDR / 8) as u16);         // where the transfer goes
    spu_mode(SPU_ON | (2 << 4));                     // transfer mode: DMA write
    dma_to_device(DMA4, SOUND_BUF, len / 4);
    spu_mode(SPU_ON);                                // transfer mode back to "stop"
}

/// Play a sound on two voices (one left, one right) from SPU RAM address `at`.
fn play(first_voice: u32, at: u32) {
    for (i, (l, r)) in [(0x3fffu16, 0u16), (0, 0x3fff)].into_iter().enumerate() {
        let b = 0x1f80_1c00 + (first_voice + i as u32) * 16;
        w16(b, l);
        w16(b + 2, r);
        w16(b + 4, 0x0800);                          // pitch: 22050 Hz
        w16(b + 6, (at / 8) as u16);                 // where the sample starts
        w16(b + 8, 0x000f);                          // envelope: instant attack,
        w16(b + 10, 0x1fc0);                         // hold at full volume
    }
    w16(0x1f80_1d88, (3 << first_voice) as u16);     // key on
}

/// Draw one frame of a screen, brightness num/den.
fn draw(scene: usize, num: u32, den: u32) {
    let (mut off, len) = (hdr(scene) as usize, hdr(scene + 1) as usize);
    let end = off + len * 4;
    let mut buf = [0u32; 16];
    while off < end {
        let h = word_at(off);
        let (n, mask) = ((h & 0xff) as usize, h >> 8);
        for j in 0..n {
            let mut w = word_at(off + 4 + j * 4);
            if mask & (1 << j) != 0 {
                let ch = |s: u32| ((w >> s) & 0xff) * num / den;
                w = (w & 0xff00_0000) | ch(0) | (ch(8) << 8) | (ch(16) << 16);
            }
            buf[j] = w;
        }
        gpu::gp0(&buf[..n]);
        off += 4 + n * 4;
    }
}

/// Fade in over `fade` frames, hold, fade out (the frame counts bootscreen.py uses).
fn show(scene: usize, fade: u32, hold: u32) {
    for i in 0..=fade { draw(scene, i, fade); wait_vblank_polled(); }
    for _ in 0..hold { draw(scene, 1, 1); wait_vblank_polled(); }
    for i in (0..=fade).rev() { draw(scene, i, fade); wait_vblank_polled(); }
}

/// Screen 1, with the boot sound (5.3 seconds).
pub fn screen1() {
    setup();
    play(0, SPU_ADDR);
    show(SCENE1, 40, 318 - 80);
}

/// Screen 2, with the chime: only when there's a game disc in.
pub fn screen2() {
    draw(SCENE2, 0, 1);
    for _ in 0..20 { wait_vblank_polled(); }
    play(2, SPU_ADDR + hdr(CHIME_AT));
    show(SCENE2, 30, 150);
}

/// Silence our voices again before a game (or the shell) takes over.
pub fn quiet() {
    w16(SPU_KEY_OFF, 0x000f);
    for v in 0..4u32 { w16(0x1f80_1c00 + v * 16, 0); w16(0x1f80_1c02 + v * 16, 0); }
}
