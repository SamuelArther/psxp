//! The GPU: setting up the TV picture, the PSXP boot screen, and the few GPU helper
//! functions in the A0 table.

use crate::font;
use crate::hw::*;

pub fn status() -> u32 { r32(GP1) }

fn wait_cmd_ready() {
    let mut n = 0;
    while r32(GP1) & (1 << 26) == 0 && n < 100_000 { n += 1; }
}

/// Send one GP0 (drawing) command: wait until the GPU can take a new command, then
/// send the command word and its parameters.
pub fn gp0(words: &[u32]) {
    wait_cmd_ready();
    for &w in words { w32(GP0, w); }
}
/// Send one GP1 (display control) word.
pub fn gp1(w: u32) { w32(GP1, w); }

/// Reset the GPU and set up a 320x240 NTSC picture showing VRAM (0,0).
pub fn init() {
    gp1(0x0000_0000);              // reset
    gp1(0x0300_0001);              // picture off while we set up
    gp1(0x0800_0001);              // 320x240, NTSC, 15-bit colour
    gp1(0x0500_0000);              // show VRAM from (0,0)
    gp1(0x06c6_0260);              // horizontal picture range (the usual one)
    gp1(0x0704_0010);              // vertical picture range: lines 16..256
    gp0(&[0xe100_0600]);           // draw mode: dithering on, drawing to the shown area allowed
    gp0(&[0xe300_0000]);           // drawing area top-left (0,0)
    gp0(&[0xe400_0000 | (239 << 10) | 319]); // bottom-right (319,239)
    gp0(&[0xe500_0000]);           // no drawing offset
    gp0(&[0xe600_0000]);           // no mask bits
}

pub fn picture_on() { gp1(0x0300_0000); }

pub fn rgb(r: u32, g: u32, b: u32) -> u32 { (b.min(255) << 16) | (g.min(255) << 8) | r.min(255) }
fn dim(c: u32, f: u32) -> u32 {
    let ch = |s: u32| ((c >> s) & 0xff) * f / 256;
    ch(0) | ch(8) << 8 | ch(16) << 16
}

/// Fill a rectangle of VRAM with one colour (ignores the drawing area).
pub fn fill(x: u32, y: u32, w: u32, h: u32, c: u32) {
    gp0(&[0x0200_0000 | c, (y << 16) | x, (h << 16) | w]);
}

/// A solid rectangle.
pub fn rect(x: i32, y: i32, w: u32, h: u32, c: u32) {
    gp0(&[0x6000_0000 | c, ((y as u32 & 0xffff) << 16) | (x as u32 & 0xffff), (h << 16) | w]);
}

/// A rectangle with a different colour in each corner (blended across).
pub fn shaded_rect(x: i32, y: i32, w: i32, h: i32, c: [u32; 4]) {
    let v = |x: i32, y: i32| ((y as u32 & 0xffff) << 16) | (x as u32 & 0xffff);
    gp0(&[0x3800_0000 | c[0], v(x, y), c[1], v(x + w, y), c[2], v(x, y + h), c[3], v(x + w, y + h)]);
}

/// Draw text with the PSXP font. Each font dot becomes a `scale` x `scale` square.
pub fn text(x: i32, y: i32, scale: i32, c: u32, s: &[u8]) {
    let mut cx = x;
    for &ch in s {
        if ch == 0 { break; }
        let g = font::rows(ch);
        for (row, bits) in g.iter().enumerate() {
            for col in 0..5 {
                if bits & (0x10 >> col) != 0 {
                    rect(cx + col * scale, y + row as i32 * scale, scale as u32, scale as u32, c);
                }
            }
        }
        cx += 6 * scale;
    }
}

pub fn text_width(s: &[u8], scale: i32) -> i32 {
    let n = s.iter().take_while(|&&c| c != 0).count() as i32;
    n * 6 * scale - scale
}

pub fn text_centered(y: i32, scale: i32, c: u32, s: &[u8]) {
    text((320 - text_width(s, scale)) / 2, y, scale, c, s);
}

/// The PSXP boot screen. `fade` goes 0 (black) .. 256 (full brightness).
/// `status` is the little line of text near the bottom.
pub fn draw_boot_screen(fade: u32, status_text: &[u8]) {
    // night-sky background: deep blue at the top fading to black
    let top = dim(rgb(18, 12, 58), fade);
    let bottom = dim(rgb(0, 0, 8), fade);
    shaded_rect(0, 0, 320, 240, [top, top, bottom, bottom]);

    // the big "PSXP" logo: every dot is a little tile, coloured cyan at the top
    // through violet at the bottom, with a soft shadow underneath
    let logo = b"PSXP";
    let s = 9;
    let w = text_width(logo, s);
    let x0 = (320 - w) / 2;
    let y0 = 34;
    for (i, &ch) in logo.iter().enumerate() {
        let g = font::rows(ch);
        let cx = x0 + i as i32 * 6 * s;
        for (row, bits) in g.iter().enumerate() {
            for col in 0..5 {
                if bits & (0x10 >> col) == 0 { continue; }
                let (px, py) = (cx + col * s, y0 + row as i32 * s);
                rect(px + 3, py + 3, s as u32, s as u32, dim(rgb(4, 2, 16), fade)); // shadow
                let t = row as u32 * 40;
                let c1 = dim(rgb(40 + t / 2, 230 - t, 255), fade);
                let c2 = dim(rgb(60 + t / 2, 200 - t * 3 / 4, 255), fade);
                let r = row as u32 * 40 + 40;
                let c3 = dim(rgb(40 + r / 2, 230 - r.min(230), 255), fade);
                shaded_rect(px, py, s - 1, s - 1, [c1, c2, c3, c3]);
            }
        }
    }

    // the name, a colourful stripe, and the version
    text_centered(112, 2, dim(rgb(240, 240, 255), fade), b"PSXperience");
    let a = dim(rgb(0, 220, 255), fade);
    let b = dim(rgb(200, 60, 255), fade);
    shaded_rect(70, 134, 180, 3, [a, b, a, b]);
    text_centered(144, 1, dim(rgb(150, 160, 210), fade), b"Native Kernel Ver.1.0");

    text_centered(196, 1, dim(rgb(255, 255, 255), fade), status_text);
    text_centered(224, 1, dim(rgb(90, 90, 130), fade), b"(c) 2026 Samuel Arther");
}

// ======================================================================================
// A0 GPU functions
// ======================================================================================

/// A(48h) SendGP1Command(cmd)
pub extern "C" fn send_gp1(cmd: u32) { gp1(cmd); }
/// A(49h) GPU_cw(cmd): send one GP0 word
pub extern "C" fn gpu_cw(cmd: u32) -> u32 { gpu_sync(); w32(GP0, cmd); 0 }
/// A(4Ah) GPU_cwp(src, num): send several GP0 words
pub extern "C" fn gpu_cwp(src: *const u32, num: u32) {
    gpu_sync();
    for i in 0..num { w32(GP0, unsafe { src.add(i as usize).read_volatile() }); }
}
/// A(4Dh) GetGPUStatus
pub extern "C" fn get_gpu_status() -> u32 { status() }
/// A(4Eh) gpu_sync: wait until the GPU is idle
pub extern "C" fn gpu_sync() -> u32 {
    let mut n = 0u32;
    while r32(DMA2_CHCR) & (1 << 24) != 0 && n < 1_000_000 { n += 1; }
    while r32(GP1) & (1 << 26) == 0 && n < 2_000_000 { n += 1; }
    0
}
/// A(46h) GPU_dw(x, y, w, h, src): copy a picture from RAM into VRAM
pub extern "C" fn gpu_dw(x: u32, y: u32, w: u32, h: u32, src: *const u32) {
    gpu_sync();
    gp0(&[0xa000_0000, (y << 16) | (x & 0xffff), (h << 16) | (w & 0xffff)]);
    let words = (w * h + 1) / 2;
    for i in 0..words { w32(GP0, unsafe { src.add(i as usize).read_volatile() }); }
}
/// A(47h) gpu_send_dma(x, y, w, h, src): same as GPU_dw but using DMA
pub extern "C" fn gpu_send_dma(x: u32, y: u32, w: u32, h: u32, src: u32) {
    gpu_sync();
    gp1(0x0400_0002);              // DMA direction: CPU -> GPU
    gp0(&[0xa000_0000, (y << 16) | (x & 0xffff), (h << 16) | (w & 0xffff)]);
    let words = (w * h + 1) / 2;
    w32(DPCR, r32(DPCR) | 0x800);
    w32(DMA2_MADR, src & 0x00ff_fffc);
    let bs = words.min(16).max(1);
    w32(DMA2_BCR, ((words / bs) << 16) | bs);
    w32(DMA2_CHCR, 0x0100_0201);
    gpu_sync();
}
/// A(4Bh) send_gpu_linked_list(src)
pub extern "C" fn send_gpu_linked_list(src: u32) {
    gpu_sync();
    gp1(0x0400_0002);
    w32(DPCR, r32(DPCR) | 0x800);
    w32(DMA2_MADR, src & 0x00ff_fffc);
    w32(DMA2_BCR, 0);
    w32(DMA2_CHCR, 0x0100_0401);
    gpu_sync();
}
/// A(4Ch) gpu_abort_dma
pub extern "C" fn gpu_abort_dma() {
    w32(DMA2_CHCR, 0x0000_0401);
    gp1(0x0400_0000);
    gp1(0x0200_0000);
    gp1(0x0100_0000);
}
