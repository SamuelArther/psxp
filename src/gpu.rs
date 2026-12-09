//! The PS1 GPU: takes drawing commands (triangles, rectangles, lines, copies) and draws
//! them into its 1MB of video memory (VRAM, 1024x512 pixels of 16-bit color).
//! Part of that VRAM is what's shown on the TV.
//!
//! This file is the GPU "front end": the command ports (GP0/GP1), the status register,
//! and all the settings. The actual pixel drawing is done by a renderer (see raster.rs),
//! so a high-resolution renderer can be swapped in later without touching this.

use crate::raster::{Raster, Vertex, DrawState};

pub const VRAM_W: usize = 1024;
pub const VRAM_H: usize = 512;

/// What the GPU is doing with words written to GP0.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Command,
    /// Receiving pixels from the CPU into a VRAM rectangle.
    ToVram { x: u16, y: u16, w: u16, h: u16, i: u32 },
}

#[derive(Clone)]
pub struct Gpu {
    pub raster: Raster,
    mode: Mode,
    cmd: Vec<u32>,     // words of the command being collected
    cmd_len: usize,    // how many words it needs
    polyline: bool,    // collecting a polyline (ends with a 0x5xxx5xxx word)
    read_mode: Option<(u16, u16, u16, u16, u32)>, // VRAM -> CPU transfer in progress
    pub gpuread: u32,

    // ---- draw settings ----
    pub texpage: u16,     // E1: texture page, semi-transparency mode, color depth, dither...
    pub tex_window: u32,  // E2
    pub area_x1: u16, pub area_y1: u16, pub area_x2: u16, pub area_y2: u16, // E3/E4
    pub off_x: i16, pub off_y: i16, // E5 drawing offset
    pub mask_set: bool, pub mask_check: bool, // E6
    pub rect_flip_x: bool, pub rect_flip_y: bool,

    // ---- display settings ----
    pub display_x: u16, pub display_y: u16,
    pub h_range: (u16, u16), pub v_range: (u16, u16),
    pub display_mode: u32,
    pub display_off: bool,
    pub dma_dir: u32,
    pub irq: bool,
    pub tex_disable_allowed: bool,

    // ---- timing ----
    /// Leftover fraction of a GPU cycle, counted in 1/CPU_HZ steps (exact, nothing drifts).
    gpu_clock: u64,
    pub line: u32,
    /// GPU cycles into the current line.
    line_clock: u32,
    /// Leftover GPU cycles towards the next dot (pixel clock tick).
    dot_frac: u32,
    pub in_hblank: bool,
    pub in_vblank: bool,
    pub odd_frame: bool,
    pub frame: u64,
    /// Set for one tick when vblank starts (the bus raises interrupt 0 from it).
    pub vblank_irq: bool,
    /// Hblanks since the last check (timer 1 can count them).
    pub hblanks: u32,
    /// How much drawing the GPU still has to do, in 1/32ths of a GPU cycle. While it's
    /// above 0 the GPU says it's busy (status bits 26 and 28 read 0).
    pub busy: u64,
}

/// The clocks (psx-spx): the CPU runs at 33.8688 MHz, the GPU at 53.693175 MHz on an NTSC
/// console (53.203425 MHz PAL). The GPU's clock is what makes the TV picture.
pub const CPU_HZ: u64 = 33_868_800;
const GPU_HZ_NTSC: u64 = 53_693_175;
const GPU_HZ_PAL: u64 = 53_203_425;
/// A TV line is 3413 GPU cycles (NTSC) or 3406 (PAL); a picture is 263 or 314 lines.
/// The first 240 (NTSC) / 288 (PAL) lines carry the picture, the rest are the vertical blank.
/// The last 853 cycles of every line are the horizontal blank (Hblank). (That length is
/// checked by the timers test: a timer that only counts during Hblank reaches ~530.)
const HBLANK_START: u32 = 2560;

/// What happened at the end of a GPU time step (see `advance`).
#[derive(Clone, Copy, Default)]
pub struct Edges { pub hblank_start: bool, pub hblank_end: bool, pub vblank_start: bool, pub vblank_end: bool }

impl Gpu {
    pub fn new() -> Self {
        let mut g = Gpu {
            raster: Raster::new(),
            mode: Mode::Command,
            cmd: Vec::with_capacity(16),
            cmd_len: 0,
            polyline: false,
            read_mode: None,
            gpuread: 0,
            texpage: 0, tex_window: 0,
            area_x1: 0, area_y1: 0, area_x2: 0, area_y2: 0,
            off_x: 0, off_y: 0,
            mask_set: false, mask_check: false,
            rect_flip_x: false, rect_flip_y: false,
            display_x: 0, display_y: 0,
            h_range: (0x200, 0xc00), v_range: (0x10, 0x100),
            display_mode: 0, display_off: true, dma_dir: 0, irq: false, tex_disable_allowed: false,
            gpu_clock: 0, line: 0, line_clock: 0, dot_frac: 0, in_hblank: false, in_vblank: false, odd_frame: false, frame: 0,
            vblank_irq: false, hblanks: 0, busy: 0,
        };
        g.reset();
        g
    }

    fn reset(&mut self) {
        self.mode = Mode::Command;
        self.cmd.clear();
        self.polyline = false;
        self.texpage = 0; self.tex_window = 0;
        self.area_x1 = 0; self.area_y1 = 0; self.area_x2 = 0; self.area_y2 = 0;
        self.off_x = 0; self.off_y = 0;
        self.mask_set = false; self.mask_check = false;
        self.rect_flip_x = false; self.rect_flip_y = false;
        self.display_x = 0; self.display_y = 0;
        self.h_range = (0x200, 0xc00); self.v_range = (0x10, 0x100);
        self.display_mode = 0; self.display_off = true; self.dma_dir = 0; self.irq = false;
    }

    // ---------------- status ----------------
    pub fn status(&self) -> u32 {
        let mut s = (self.texpage as u32) & 0x7ff;            // bits 0-10 mirror E1
        s |= (self.mask_set as u32) << 11;
        s |= (self.mask_check as u32) << 12;
        // bit 13: which field (half of the lines) is on screen; always 1 when not interlacing
        if self.display_mode & 0x20 == 0 || self.odd_frame { s |= 1 << 13; }
        s |= ((self.texpage as u32 >> 11) & 1) << 15;         // texture disable
        let dm = self.display_mode;
        s |= ((dm >> 6) & 1) << 16;                           // horizontal res 2 (368)
        s |= (dm & 3) << 17;                                  // horizontal res 1
        s |= ((dm >> 2) & 1) << 19;                           // vertical res (480 lines)
        s |= ((dm >> 3) & 1) << 20;                           // PAL
        s |= ((dm >> 4) & 1) << 21;                           // 24-bit color
        s |= ((dm >> 5) & 1) << 22;                           // interlaced
        s |= (self.display_off as u32) << 23;
        s |= (self.irq as u32) << 24;
        let idle = self.mode == Mode::Command && self.cmd.is_empty();
        let send_ready = self.read_mode.is_some();
        // ready for a command (bit 26) / a DMA block (bit 28): not while still drawing
        let drawing = self.busy > 0;
        if !drawing { s |= 1 << 28; }
        if idle && !drawing { s |= 1 << 26; }
        s |= (send_ready as u32) << 27;
        s |= (self.dma_dir & 3) << 29;
        let req = match self.dma_dir { 1 => 1, 2 => (s >> 28) & 1, 3 => (s >> 27) & 1, _ => 0 };
        s |= req << 25;
        // bit 31: is the line being sent to the TV right now an odd line of VRAM?
        // In 240-line mode it flips every line, and is 0 in vblank. In 480-line mode a whole
        // field is all odd or all even lines, and psx-spx says the bit "changes per frame":
        // once per field, so it doesn't drop to 0 in vblank there (that would be two changes
        // per frame). The BIOS's Sony logo waits for it to change before drawing each
        // picture; when it dropped in vblank, every other picture was started in vblank and
        // ended up split across both fields (combed stripes on the screen).
        if self.interlaced_480() {
            if self.odd_frame { s |= 1 << 31; }
        } else if !self.in_vblank && self.line & 1 == 1 {
            s |= 1 << 31;
        }
        s
    }

    // ---------------- timing ----------------
    /// 480-line mode: "vertical resolution 480" and "interlace" both set (GP1(08h) bits 2, 5).
    fn interlaced_480(&self) -> bool { self.display_mode & 0x24 == 0x24 }

    fn pal(&self) -> bool { self.display_mode & (1 << 3) != 0 }
    fn gpu_hz(&self) -> u64 { if self.pal() { GPU_HZ_PAL } else { GPU_HZ_NTSC } }
    fn line_len(&self) -> u32 { if self.pal() { 3406 } else { 3413 } }
    fn lines(&self) -> u32 { if self.pal() { 314 } else { 263 } }
    fn vblank_line(&self) -> u32 { if self.pal() { 288 } else { 240 } }
    /// GPU cycles per dot: depends on the horizontal resolution (256/320/368/512/640 wide).
    fn dot_div(&self) -> u32 {
        match (self.display_mode >> 6 & 1, self.display_mode & 3) { (1, _) => 7, (_, 0) => 10, (_, 1) => 8, (_, 2) => 5, _ => 4 }
    }

    /// How many CPU cycles until the GPU has finished drawing (0 = it's free now).
    pub fn busy_cpu_cycles(&self) -> u64 {
        (self.busy * CPU_HZ).div_ceil(32 * self.gpu_hz())
    }

    /// How many CPU cycles until the next blank starts or ends (at least 1).
    pub fn cycles_to_edge(&self) -> u32 {
        let g = if self.line_clock < HBLANK_START { HBLANK_START - self.line_clock } else { self.line_len() - self.line_clock } as u64;
        // CPU cycles n such that gpu_clock + n * GPU_HZ reaches g * CPU_HZ
        let need = g * CPU_HZ - self.gpu_clock;
        need.div_ceil(self.gpu_hz()).max(1) as u32
    }

    /// Move time on by `cpu_cycles` (never past the next edge: see cycles_to_edge).
    /// Returns how many dot-clock ticks happened, and which blanks started.
    pub fn advance(&mut self, cpu_cycles: u32) -> (u32, Edges) {
        self.gpu_clock += cpu_cycles as u64 * self.gpu_hz();
        let gpu_cycles = (self.gpu_clock / CPU_HZ) as u32;
        self.gpu_clock %= CPU_HZ;
        self.busy = self.busy.saturating_sub(gpu_cycles as u64 * 32);
        self.dot_frac += gpu_cycles;
        let div = self.dot_div();
        let dots = self.dot_frac / div;
        self.dot_frac %= div;
        let mut e = Edges::default();
        self.line_clock += gpu_cycles;
        if !self.in_hblank && self.line_clock >= HBLANK_START {
            self.in_hblank = true;
            e.hblank_start = true;
            self.hblanks += 1;
        }
        if self.line_clock >= self.line_len() {
            self.line_clock -= self.line_len();
            self.in_hblank = false;
            e.hblank_end = true;
            self.line += 1;
            if self.line == self.vblank_line() {
                self.in_vblank = true;
                self.vblank_irq = true;
                e.vblank_start = true;
                self.frame += 1;
            }
            if self.line >= self.lines() {
                self.line = 0;
                self.in_vblank = false;
                e.vblank_end = true;
                self.odd_frame = !self.odd_frame;
            }
        }
        (dots, e)
    }

    // ---------------- GP1: control ----------------
    pub fn gp1(&mut self, v: u32) {
        match v >> 24 {
            0x00 => { self.reset(); self.busy = 0; }
            0x01 => { self.mode = Mode::Command; self.cmd.clear(); self.polyline = false; }
            0x02 => self.irq = false,
            0x03 => self.display_off = v & 1 != 0,
            0x04 => self.dma_dir = v & 3,
            0x05 => { self.display_x = (v & 0x3fe) as u16; self.display_y = ((v >> 10) & 0x1ff) as u16; }
            0x06 => self.h_range = ((v & 0xfff) as u16, ((v >> 12) & 0xfff) as u16),
            0x07 => self.v_range = ((v & 0x3ff) as u16, ((v >> 10) & 0x3ff) as u16),
            0x08 => self.display_mode = v & 0xff,
            0x09 => self.tex_disable_allowed = v & 1 != 0,
            0x10..=0x1f => {
                // "get GPU info": answers come back through GPUREAD
                self.gpuread = match v & 0xf {
                    2 => self.tex_window,
                    3 => (self.area_x1 as u32) | (self.area_y1 as u32) << 10,
                    4 => (self.area_x2 as u32) | (self.area_y2 as u32) << 10,
                    5 => ((self.off_x as u32) & 0x7ff) | ((self.off_y as u32) & 0x7ff) << 11,
                    7 => 2, // GPU version
                    _ => self.gpuread,
                };
            }
            _ => {}
        }
    }

    // ---------------- GPUREAD ----------------
    pub fn read(&mut self) -> u32 {
        if let Some((x, y, w, h, i)) = self.read_mode {
            // VRAM -> CPU: two pixels per word
            let mut out = 0u32;
            let mut i = i;
            for half in 0..2 {
                let px = x as u32 + (i % w as u32);
                let py = y as u32 + (i / w as u32);
                let p = self.raster.vram_get((px & 0x3ff) as usize, (py & 0x1ff) as usize);
                out |= (p as u32) << (16 * half);
                i += 1;
            }
            self.read_mode = if i >= w as u32 * h as u32 { None } else { Some((x, y, w, h, i)) };
            self.gpuread = out;
        }
        self.gpuread
    }

    // ---------------- GP0: drawing commands ----------------
    pub fn gp0(&mut self, v: u32) {
        self.gp0_word(v);
        // whatever that drew keeps the GPU busy for a while
        self.busy += std::mem::take(&mut self.raster.work);
    }

    fn gp0_word(&mut self, v: u32) {
        if let Mode::ToVram { x, y, w, h, i } = self.mode {
            let mut i = i;
            for half in 0..2 {
                if i < w as u32 * h as u32 {
                    let px = (x as u32 + i % w as u32) & 0x3ff;
                    let py = (y as u32 + i / w as u32) & 0x1ff;
                    self.raster.vram_write_masked((px) as usize, py as usize, (v >> (16 * half)) as u16, self.mask_set, self.mask_check);
                    i += 1;
                }
            }
            self.mode = if i >= w as u32 * h as u32 { Mode::Command } else { Mode::ToVram { x, y, w, h, i } };
            return;
        }

        if self.cmd.is_empty() {
            let op = v >> 24;
            self.cmd_len = match op {
                0x02 => 3,
                0x20..=0x3f => {
                    let verts = if op & 0x08 != 0 { 4 } else { 3 };
                    let per = 1 + (op & 0x04 != 0) as usize + (op & 0x10 != 0) as usize;
                    // the first vertex's color is in the command word itself
                    verts * per + 1 - (op & 0x10 != 0) as usize
                }
                0x40..=0x5f => {
                    self.polyline = op & 0x08 != 0;
                    if op & 0x10 != 0 { 4 } else { 3 }
                }
                0x60..=0x7f => {
                    let mut n = 2;
                    if op & 0x04 != 0 { n += 1; }
                    if (op >> 3) & 3 == 0 { n += 1; }
                    n
                }
                0x80..=0x9f => 4,
                0xa0..=0xbf | 0xc0..=0xdf => 3,
                _ => 1,
            };
        }
        self.cmd.push(v);

        if self.polyline {
            // polylines keep going, one vertex at a time, until a 0x5xxx5xxx "end" word.
            // each new vertex draws a segment from the previous one.
            let op = self.cmd[0] >> 24;
            let shaded = op & 0x10 != 0;
            let idx = self.cmd.len() - 1;
            let end = (v & 0xf000_f000) == 0x5000_5000;
            let c = &self.cmd;
            let seg = if !shaded {
                if idx >= 3 && end { None } else if idx >= 2 { Some((c[0], c[idx - 1], c[0], c[idx])) } else { return; }
            } else if idx % 2 == 0 {
                if idx >= 4 && end { None } else { return; } // a color word: wait for its vertex
            } else if idx >= 3 {
                Some((c[idx - 3], c[idx - 2], c[idx - 1], c[idx]))
            } else { return; };
            match seg {
                None => { self.cmd.clear(); self.polyline = false; }
                Some((ca, pa, cb, pb)) => {
                    if std::env::var_os("PSXP_TRACE_GPU").is_some() { eprintln!("gp0 poly {:08x} [{ca:08x}, {pa:08x}, {cb:08x}, {pb:08x}]", c[0]); }
                    let (a, b) = (self.line_vertex(ca, pa), self.line_vertex(cb, pb));
                    let st = self.state();
                    self.raster.line(&st, a, b, shaded, op & 0x02 != 0);
                }
            }
            return;
        }

        if self.cmd.len() >= self.cmd_len {
            self.execute();
            self.cmd.clear();
        }
    }

    fn state(&self) -> DrawState {
        DrawState {
            texpage: self.texpage,
            tex_window: self.tex_window,
            clip: (self.area_x1 as i32, self.area_y1 as i32, self.area_x2 as i32, self.area_y2 as i32),
            mask_set: self.mask_set,
            mask_check: self.mask_check,
            dither: self.texpage & (1 << 9) != 0,
            // 480-line mode with "drawing to the display area" off (E1h bit 10 = 0): the
            // lines of the field on screen right now can't be drawn on. That's how a game
            // can draw its next picture into the same VRAM the TV is showing: it goes into
            // the other field's lines, which the TV shows next.
            skip_lines: if self.interlaced_480() && self.texpage & (1 << 10) == 0 { self.odd_frame as u8 } else { 2 },
        }
    }

    fn vertex(&self, word: u32) -> (i32, i32) {
        // 11-bit signed coordinates, plus the drawing offset
        let x = ((word as i32) << 21) >> 21;
        let y = (((word >> 16) as i32) << 21) >> 21;
        (x + self.off_x as i32, y + self.off_y as i32)
    }

    fn execute(&mut self) {
        let c = self.cmd.clone();
        let op = c[0] >> 24;
        if std::env::var_os("PSXP_TRACE_GPU").is_some() {
            eprintln!("gp0 {:08x?}", c);
        }
        match op {
            0x01 => self.raster.invalidate_clut(),
            0x00 | 0x03..=0x1e => {}
            0x1f => self.irq = true,
            0x02 => { // fill rectangle (ignores clip area and mask)
                let x = (c[1] & 0x3f0) as usize;
                let y = ((c[1] >> 16) & 0x1ff) as usize;
                let w = (((c[2] & 0x3ff) + 0xf) & !0xf) as usize;
                let h = ((c[2] >> 16) & 0x1ff) as usize;
                self.raster.fill(x, y, w, h, rgb24_to_15(c[0]));
            }
            0x20..=0x3f => self.draw_polygon(&c),
            0x40..=0x5f => self.draw_line_cmd(&c),
            0x60..=0x7f => self.draw_rect(&c),
            0x80..=0x9f => { // VRAM -> VRAM copy
                let (sx, sy) = ((c[1] & 0x3ff) as usize, ((c[1] >> 16) & 0x1ff) as usize);
                let (dx, dy) = ((c[2] & 0x3ff) as usize, ((c[2] >> 16) & 0x1ff) as usize);
                let w = (((c[3] & 0xffff).wrapping_sub(1)) & 0x3ff) as usize + 1;
                let h = ((((c[3] >> 16) & 0xffff).wrapping_sub(1)) & 0x1ff) as usize + 1;
                self.raster.copy(sx, sy, dx, dy, w, h, self.mask_set, self.mask_check);
            }
            0xa0..=0xbf => { // CPU -> VRAM: the pixels follow
                let x = (c[1] & 0x3ff) as u16;
                let y = ((c[1] >> 16) & 0x1ff) as u16;
                let w = (((c[2] & 0xffff).wrapping_sub(1)) & 0x3ff) as u16 + 1;
                let h = ((((c[2] >> 16) & 0xffff).wrapping_sub(1)) & 0x1ff) as u16 + 1;
                self.mode = Mode::ToVram { x, y, w, h, i: 0 };
            }
            0xc0..=0xdf => { // VRAM -> CPU
                let x = (c[1] & 0x3ff) as u16;
                let y = ((c[1] >> 16) & 0x1ff) as u16;
                let w = (((c[2] & 0xffff).wrapping_sub(1)) & 0x3ff) as u16 + 1;
                let h = ((((c[2] >> 16) & 0xffff).wrapping_sub(1)) & 0x1ff) as u16 + 1;
                self.read_mode = Some((x, y, w, h, 0));
            }
            0xe1 => {
                self.texpage = (c[0] & 0x3fff) as u16;
                // bit 11 (textures off) only sticks if GP1(09h) allowed it (gpu/gp0-e1 test)
                if !self.tex_disable_allowed { self.texpage &= !(1 << 11); }
                self.rect_flip_x = c[0] & (1 << 12) != 0;
                self.rect_flip_y = c[0] & (1 << 13) != 0;
            }
            0xe2 => self.tex_window = c[0] & 0xf_ffff,
            0xe3 => { self.area_x1 = (c[0] & 0x3ff) as u16; self.area_y1 = ((c[0] >> 10) & 0x1ff) as u16; }
            0xe4 => { self.area_x2 = (c[0] & 0x3ff) as u16; self.area_y2 = ((c[0] >> 10) & 0x1ff) as u16; }
            0xe5 => {
                self.off_x = (((c[0] as i32) << 21) >> 21) as i16;
                self.off_y = ((((c[0] >> 11) as i32) << 21) >> 21) as i16;
            }
            0xe6 => { self.mask_set = c[0] & 1 != 0; self.mask_check = c[0] & 2 != 0; }
            _ => {}
        }
    }

    fn draw_polygon(&mut self, c: &[u32]) {
        let op = c[0] >> 24;
        let quad = op & 0x08 != 0;
        let textured = op & 0x04 != 0;
        let shaded = op & 0x10 != 0;
        let semi = op & 0x02 != 0;
        let raw = op & 0x01 != 0;
        let n = if quad { 4 } else { 3 };
        let mut v = [Vertex::default(); 4];
        let mut i = 0;
        let mut clut = 0u16;
        let mut page = self.texpage;
        for k in 0..n {
            let color = if k == 0 || !shaded { c[0] } else { let w = c[i]; i += 1; w };
            if k == 0 { i = 1; }
            let (x, y) = self.vertex(c[i]); i += 1;
            let (mut u, mut tv) = (0u8, 0u8);
            if textured {
                let w = c[i]; i += 1;
                u = w as u8; tv = (w >> 8) as u8;
                if k == 0 { clut = (w >> 16) as u16; }
                if k == 1 {
                    page = (self.texpage & !0x9ff) | ((w >> 16) as u16 & 0x9ff);
                    if !self.tex_disable_allowed { page &= !(1 << 11); }
                }
            }
            v[k] = Vertex { x, y, r: color as u8, g: (color >> 8) as u8, b: (color >> 16) as u8, u, v: tv };
        }
        if textured {
            // a textured polygon also updates the global texture page (like an E1 command)
            self.texpage = (self.texpage & !0x9ff) | (page & 0x9ff);
        }
        let mut st = self.state();
        st.texpage = page;
        // dithering only applies to shaded or modulated-textured polygons
        st.dither = st.dither && (shaded || (textured && !raw));
        let tex = if textured && !(self.tex_disable_allowed && page & (1 << 11) != 0) { Some(clut) } else { None };
        self.raster.triangle(&st, [v[0], v[1], v[2]], tex, shaded, semi, raw);
        if quad { self.raster.triangle(&st, [v[1], v[2], v[3]], tex, shaded, semi, raw); }
    }

    fn draw_rect(&mut self, c: &[u32]) {
        let op = c[0] >> 24;
        let textured = op & 0x04 != 0;
        let semi = op & 0x02 != 0;
        let raw = op & 0x01 != 0;
        let (x, y) = self.vertex(c[1]);
        let mut i = 2;
        let (mut u, mut v, mut clut) = (0u8, 0u8, 0u16);
        if textured { let w = c[i]; i += 1; u = w as u8; v = (w >> 8) as u8; clut = (w >> 16) as u16; }
        let (w, h) = match (op >> 3) & 3 {
            0 => ((c[i] & 0x3ff) as i32, ((c[i] >> 16) & 0x1ff) as i32),
            1 => (1, 1),
            2 => (8, 8),
            _ => (16, 16),
        };
        let st = self.state();
        let color = (c[0] as u8, (c[0] >> 8) as u8, (c[0] >> 16) as u8);
        self.raster.rect(&st, x, y, w, h, color, if textured { Some((u, v, clut)) } else { None }, semi, raw, self.rect_flip_x, self.rect_flip_y);
    }

    fn line_vertex(&self, color: u32, pos: u32) -> Vertex {
        let (x, y) = self.vertex(pos);
        Vertex { x, y, r: color as u8, g: (color >> 8) as u8, b: (color >> 16) as u8, u: 0, v: 0 }
    }

    fn draw_line_cmd(&mut self, c: &[u32]) {
        let op = c[0] >> 24;
        let shaded = op & 0x10 != 0;
        let a = self.line_vertex(c[0], c[1]);
        let b = if shaded { self.line_vertex(c[2], c[3]) } else { self.line_vertex(c[0], c[2]) };
        let st = self.state();
        self.raster.line(&st, a, b, shaded, op & 0x02 != 0);
    }

}

pub fn rgb24_to_15(c: u32) -> u16 {
    let r = (c >> 3) & 0x1f;
    let g = (c >> 11) & 0x1f;
    let b = (c >> 19) & 0x1f;
    (r | g << 5 | b << 10) as u16
}

// ---------------- save states (see state.rs: every field is listed, saved or skipped) ----------------
crate::snap!(Gpu { raster, mode, cmd, cmd_len, polyline, read_mode, gpuread, texpage, tex_window,
    area_x1, area_y1, area_x2, area_y2, off_x, off_y, mask_set, mask_check, rect_flip_x, rect_flip_y,
    display_x, display_y, h_range, v_range, display_mode, display_off, dma_dir, irq, tex_disable_allowed,
    gpu_clock, line, line_clock, dot_frac, in_hblank, in_vblank, odd_frame, frame, vblank_irq, hblanks, busy });

impl crate::state::Snap for Mode {
    fn save(&self, out: &mut Vec<u8>) {
        match *self {
            Mode::Command => out.push(0),
            Mode::ToVram { x, y, w, h, i } => { out.push(1); (x, y, w, h, i).save(out); }
        }
    }
    fn load(&mut self, data: &[u8]) {
        match data.first() {
            Some(0) => *self = Mode::Command,
            Some(1) => {
                let mut t = (0u16, 0u16, 0u16, 0u16, 0u32);
                t.load(&data[1..]);
                *self = Mode::ToVram { x: t.0, y: t.1, w: t.2, h: t.3, i: t.4 };
            }
            _ => {}
        }
    }
}
