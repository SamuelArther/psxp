//! The GPU: sending commands, and the few GPU helper functions in the A0 table.
//! (The boot screens are in bootscreen.rs.)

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

/// Reset the GPU, picture off (the boot screen sets up the picture it wants).
pub fn init() {
    gp1(0x0000_0000);              // reset
    gp1(0x0300_0001);              // picture off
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
