//! The software renderer: draws triangles, rectangles and lines into VRAM pixel by pixel,
//! following the PS1's own rules (fill rules, dithering, semi-transparency, texture lookup,
//! mask bit). This is the "exactly like the console" renderer. The native-4K renderer
//! will run on the graphics card and use the same inputs.

use crate::gpu::{VRAM_H, VRAM_W};

#[derive(Clone, Copy, Default, Debug)]
pub struct Vertex {
    pub x: i32,
    pub y: i32,
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub u: u8,
    pub v: u8,
}

#[derive(Clone, Copy)]
pub struct DrawState {
    pub texpage: u16,
    pub tex_window: u32,
    pub clip: (i32, i32, i32, i32),
    pub mask_set: bool,
    pub mask_check: bool,
    pub dither: bool,
    /// In 480-line (interlaced) mode the TV only shows every other VRAM line at a time.
    /// Unless the game allows "drawing to the display area" (GP0(E1h) bit 10), the GPU
    /// leaves the lines that are on screen right now alone: this is 0 or 1 for "skip the
    /// even / odd lines", and 2 when every line may be drawn.
    pub skip_lines: u8,
}

// the PS1's 4x4 dither pattern, added to 8-bit colors before they're cut down to 5 bits
const DITHER: [[i32; 4]; 4] = [[-4, 0, -3, 1], [2, -2, 3, -1], [-3, 1, -4, 0], [3, -1, 2, -2]];

#[derive(Clone)]
pub struct Raster {
    pub vram: Vec<u16>,
    /// The GPU keeps a copy of the current color table (CLUT) inside the chip. It only reloads
    /// it when a draw uses a different table, so changing the table in VRAM without switching
    /// tables keeps the old colors. Some games rely on that.
    clut_cache: [u16; 256],
    clut_key: Option<(u16, u16)>,
    /// The GPU's 2KB texture cache: 256 lines of 8 bytes. Only which piece of the texture
    /// each line holds is kept (the colors are read from VRAM anyway). A miss makes the GPU
    /// stop and fetch 8 bytes from VRAM, which is why some textures draw slower than others.
    tex_tags: [u32; 256],
    /// How long the GPU has been busy drawing, in 1/32ths of a GPU cycle. The GPU front end
    /// (gpu.rs) takes it after each command to know when the GPU is free again.
    pub work: u64,
}

/// Drawing speeds, in 1/32ths of a GPU cycle. Measured from the real console's gpu/bandwidth
/// log (how many TV lines it takes to draw a full 320x240 shape 400 times):
///  - a plain pixel takes 27/32 of a cycle (a flat rectangle: 7603 TV lines)
///  - a pixel that's mixed with what's already there (semi-transparent) has to read it first:
///    14/32 more (11455 TV lines)
///  - a texture cache miss: about 13 cycles to fetch 8 bytes of texture (a textured
///    rectangle: 15138 TV lines), 18 for 16-bit textures (a stretched 16-bit textured quad,
///    39938 TV lines: every 4 texels is a new cache line)
pub const PIXEL_COST: u64 = 27;
pub const BLEND_COST: u64 = 14;
const MISS_COST: [u64; 4] = [430, 470, 575, 575];

impl Raster {
    pub fn new() -> Self { Raster { vram: vec![0; VRAM_W * VRAM_H], clut_cache: [0; 256], clut_key: None, tex_tags: [u32::MAX; 256], work: 0 } }

    /// GP0(01h) "clear cache"
    pub fn invalidate_clut(&mut self) { self.clut_key = None; self.tex_tags = [u32::MAX; 256]; }

    /// The texture cache (psx-spx "Texture Cache"): it holds a 64x64 texel square of a 4-bit
    /// texture, 32x64 of an 8-bit one or 32x32 of a 16-bit one, as 256 lines of 8 bytes
    /// (16, 8 or 4 texels). Texel (u, v) can only go in one line; if that line holds another
    /// part of the texture, it's a miss and costs time.
    #[inline(always)]
    fn cache_touch(&mut self, page: u16, u: usize, v: usize) {
        let depth = ((page >> 7) & 3) as usize;
        let (per_line, lines_per_row, rows) = match depth { 0 => (16, 4, 64), 1 => (8, 4, 64), _ => (4, 8, 32) };
        let col = u / per_line;
        let slot = (v % rows) * lines_per_row + col % lines_per_row;
        let tag = ((page as u32 & 0x19f) << 16) | ((v as u32) << 8) | col as u32;
        if self.tex_tags[slot] != tag {
            self.tex_tags[slot] = tag;
            self.work += MISS_COST[depth];
        }
    }

    fn load_clut(&mut self, page: u16, clut: u16) {
        let depth = (page >> 7) & 3;
        if depth >= 2 { return; }
        let n: u16 = if depth == 0 { 16 } else { 256 };
        // same table, and the cache already holds enough entries (a 256-color load also
        // covers a later 16-color draw): keep using the cached colors
        if let Some((c, loaded)) = self.clut_key { if c == clut && loaded >= n { return; } }
        let cx = (clut as usize & 0x3f) * 16;
        let cy = (clut as usize >> 6) & 0x1ff;
        for i in 0..n as usize { self.clut_cache[i] = self.vram_get(cx + i, cy); }
        self.clut_key = Some((clut, n));
    }

    #[inline(always)]
    pub fn vram_get(&self, x: usize, y: usize) -> u16 { self.vram[(y & 511) * VRAM_W + (x & 1023)] }

    #[inline(always)]
    pub fn vram_write_masked(&mut self, x: usize, y: usize, v: u16, set: bool, check: bool) {
        let i = (y & 511) * VRAM_W + (x & 1023);
        if check && self.vram[i] & 0x8000 != 0 { return; }
        self.vram[i] = v | if set { 0x8000 } else { 0 };
    }

    pub fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, c: u16) {
        // fills write 8 pixels a cycle, plus a little time to start each row
        // (FillScreen on the real console: 1216 TV lines for 400 fills of 320x240)
        self.work += (h * (w / 8 + 3)) as u64 * 32;
        for yy in 0..h { for xx in 0..w { self.vram[((y + yy) & 511) * VRAM_W + ((x + xx) & 1023)] = c; } }
    }

    pub fn copy(&mut self, sx: usize, sy: usize, dx: usize, dy: usize, w: usize, h: usize, set: bool, check: bool) {
        // the GPU reads a whole line before writing it, so overlapping copies don't smear sideways
        let mut line = vec![0u16; w];
        // a copy reads then writes every pixel: 2 cycles each, plus ~40 to switch rows
        // (vramToVram on the real console: 19132 TV lines for 400 copies of 320x240)
        self.work += (h * (2 * w + 40)) as u64 * 32;
        for yy in 0..h {
            for xx in 0..w { line[xx] = self.vram_get(sx + xx, sy + yy); }
            for xx in 0..w { self.vram_write_masked(dx + xx, dy + yy, line[xx], set, check); }
        }
    }

    /// Look up one texel through the texture page, color table (CLUT) and texture window.
    #[inline(always)]
    fn texel(&mut self, page: u16, clut: u16, u: u8, v: u8, win: u32) -> u16 {
        let (mx, my, ox, oy) = (win & 0x1f, (win >> 5) & 0x1f, (win >> 10) & 0x1f, (win >> 15) & 0x1f);
        let u = ((u as u32 & !(mx * 8)) | ((ox & mx) * 8)) as usize;
        let v = ((v as u32 & !(my * 8)) | ((oy & my) * 8)) as usize;
        let bx = (page as usize & 0xf) * 64;
        let by = ((page as usize >> 4) & 1) * 256;
        let _ = clut;
        self.cache_touch(page, u, v);
        match (page >> 7) & 3 {
            0 => {
                let w = self.vram_get(bx + u / 4, by + v);
                self.clut_cache[((w >> ((u & 3) * 4)) & 0xf) as usize]
            }
            1 => {
                let w = self.vram_get(bx + u / 2, by + v);
                self.clut_cache[((w >> ((u & 1) * 8)) & 0xff) as usize]
            }
            _ => self.vram_get(bx + u, by + v),
        }
    }

    /// Final step for one pixel: shading, dither, semi-transparency, mask, write.
    #[inline(always)]
    fn plot(&mut self, st: &DrawState, x: i32, y: i32, rgb: (i32, i32, i32), texel: Option<u16>, semi: bool, raw: bool, dither: bool) {
        if (y & 1) as u8 == st.skip_lines { return; }
        let i = (y as usize & 511) * VRAM_W + (x as usize & 1023);
        self.work += PIXEL_COST;
        if st.mask_check { self.work += BLEND_COST; }
        let dest = self.vram[i];
        if st.mask_check && dest & 0x8000 != 0 { return; }
        let (mut r, mut g, mut b);
        let mut blend = semi;
        let mut mask = st.mask_set;
        match texel {
            Some(t) => {
                if t == 0 { return; } // fully black texel = see-through
                blend = semi && t & 0x8000 != 0;
                mask |= t & 0x8000 != 0;
                let (tr, tg, tb) = ((t & 0x1f) as i32, ((t >> 5) & 0x1f) as i32, ((t >> 10) & 0x1f) as i32);
                if raw {
                    r = tr << 3; g = tg << 3; b = tb << 3;
                } else {
                    // texture color x vertex color, where 128 = "no change"
                    r = (tr << 3) * rgb.0 >> 7; g = (tg << 3) * rgb.1 >> 7; b = (tb << 3) * rgb.2 >> 7;
                }
            }
            None => { r = rgb.0; g = rgb.1; b = rgb.2; }
        }
        if dither {
            let d = DITHER[(y & 3) as usize][(x & 3) as usize];
            r += d; g += d; b += d;
        }
        let (mut r, mut g, mut b) = ((r.clamp(0, 255) >> 3), (g.clamp(0, 255) >> 3), (b.clamp(0, 255) >> 3));
        if blend {
            if !st.mask_check { self.work += BLEND_COST; }
            let (br, bg, bb) = ((dest & 0x1f) as i32, ((dest >> 5) & 0x1f) as i32, ((dest >> 10) & 0x1f) as i32);
            let mix = |bk: i32, f: i32| -> i32 {
                match (st.texpage >> 5) & 3 {
                    0 => (bk + f) >> 1,
                    1 => (bk + f).min(31),
                    2 => (bk - f).max(0),
                    _ => (bk + (f >> 2)).min(31),
                }
            };
            r = mix(br, r); g = mix(bg, g); b = mix(bb, b);
        }
        self.vram[i] = (r | g << 5 | b << 10) as u16 | if mask { 0x8000 } else { 0 };
    }

    pub fn triangle(&mut self, st: &DrawState, v: [Vertex; 3], tex: Option<u16>, shaded: bool, semi: bool, raw: bool) {
        let [a, mut b, mut c] = v;
        // the GPU skips triangles that are too big
        let xs = [a.x, b.x, c.x];
        let ys = [a.y, b.y, c.y];
        if xs.iter().max().unwrap() - xs.iter().min().unwrap() >= 1024 { return; }
        if ys.iter().max().unwrap() - ys.iter().min().unwrap() >= 512 { return; }
        let mut area = (b.x - a.x) as i64 * (c.y - a.y) as i64 - (b.y - a.y) as i64 * (c.x - a.x) as i64;
        if area == 0 { return; }
        if area < 0 { std::mem::swap(&mut b, &mut c); area = -area; }

        if let Some(clut) = tex { self.load_clut(st.texpage, clut); }
        let (cx1, cy1, cx2, cy2) = st.clip;
        let minx = xs.iter().copied().min().unwrap().max(cx1);
        let maxx = xs.iter().copied().max().unwrap().min(cx2);
        let miny = ys.iter().copied().min().unwrap().max(cy1);
        let maxy = ys.iter().copied().max().unwrap().min(cy2);
        if minx > maxx || miny > maxy { return; }

        // edge functions: >0 inside. Top-left rule: pixels exactly on a right/bottom edge aren't drawn
        let edge = |p: &Vertex, q: &Vertex, x: i64, y: i64| (q.x - p.x) as i64 * (y - p.y as i64) - (q.y - p.y) as i64 * (x - p.x as i64);
        let top_left = |p: &Vertex, q: &Vertex| (q.y < p.y) || (q.y == p.y && q.x > p.x);
        let bias = [
            if top_left(&b, &c) { 0 } else { -1 },
            if top_left(&c, &a) { 0 } else { -1 },
            if top_left(&a, &b) { 0 } else { -1 },
        ];
        let flat = (a.r as i32, a.g as i32, a.b as i32);

        // Colors and texture coordinates change by a fixed amount per pixel step (a plane),
        // like the GPU's own step-by-step interpolation. Worked out once per triangle in
        // fixed point, then just added up while walking the pixels. The real GPU keeps only
        // 12 fraction bits and chops the step DOWN (it never rounds it up), then starts half a
        // step in. That's measured, not guessed: gpu/uv-interpolation draws a quad for every
        // width 1-255 with U going 0 -> 1, and the place where the texture switches over
        // only lands on the real console's pixel for every width with exactly these numbers.
        const FB: i64 = 12;
        let plane = |pa: u8, pb: u8, pc: u8| -> (i64, i64) {
            let (da, db) = (pb as i64 - pa as i64, pc as i64 - pa as i64);
            let dx = (da * (c.y - a.y) as i64 - db * (b.y - a.y) as i64) << FB;
            let dy = (db * (b.x - a.x) as i64 - da * (c.x - a.x) as i64) << FB;
            (dx / area, dy / area)
        };
        let attrs: [(u8, u8, u8); 5] = [(a.r, b.r, c.r), (a.g, b.g, c.g), (a.b, b.b, c.b), (a.u, b.u, c.u), (a.v, b.v, c.v)];
        let mut dx = [0i64; 5];
        let mut dy = [0i64; 5];
        let mut base = [0i64; 5];
        let n = if tex.is_some() { 5 } else if shaded { 3 } else { 0 };
        for k in 0..n {
            if k < 3 && !shaded { continue; }
            let (pa, pb, pc) = attrs[k];
            let (gx, gy) = plane(pa, pb, pc);
            dx[k] = gx; dy[k] = gy;
            // value at (minx, y) for the first row, with +0.5 for rounding
            base[k] = ((pa as i64) << FB) + gx * (minx - a.x) as i64 + gy * (miny - a.y) as i64 + (1 << (FB - 1));
        }

        // edge function values at the start of the row, and how they change per step
        let e = [edge(&b, &c, minx as i64, miny as i64), edge(&c, &a, minx as i64, miny as i64), edge(&a, &b, minx as i64, miny as i64)];
        let ex = [-(c.y - b.y) as i64, -(a.y - c.y) as i64, -(b.y - a.y) as i64];
        let ey = [(c.x - b.x) as i64, (a.x - c.x) as i64, (b.x - a.x) as i64];
        let mut row_e = e;
        let mut row_attr = base;
        for y in miny..=maxy {
            let mut w = row_e;
            let mut at = row_attr;
            for x in minx..=maxx {
                if w[0] + bias[0] >= 0 && w[1] + bias[1] >= 0 && w[2] + bias[2] >= 0 {
                    let rgb = if shaded { ((at[0] >> FB) as i32, (at[1] >> FB) as i32, (at[2] >> FB) as i32) } else { flat };
                    let texel = tex.map(|clut| self.texel(st.texpage, clut, (at[3] >> FB) as u8, (at[4] >> FB) as u8, st.tex_window));
                    self.plot(st, x, y, rgb, texel, semi, raw, st.dither);
                }
                for k in 0..3 { w[k] += ex[k]; }
                for k in 0..n { at[k] += dx[k]; }
            }
            for k in 0..3 { row_e[k] += ey[k]; }
            for k in 0..n { row_attr[k] += dy[k]; }
        }
    }

    pub fn rect(&mut self, st: &DrawState, x: i32, y: i32, w: i32, h: i32, rgb: (u8, u8, u8), tex: Option<(u8, u8, u16)>, semi: bool, raw: bool, flip_x: bool, flip_y: bool) {
        let (cx1, cy1, cx2, cy2) = st.clip;
        let color = (rgb.0 as i32, rgb.1 as i32, rgb.2 as i32);
        if let Some((_, _, clut)) = tex { self.load_clut(st.texpage, clut); }
        for yy in 0..h {
            let py = y + yy;
            if py < cy1 || py > cy2 { continue; }
            for xx in 0..w {
                let px = x + xx;
                if px < cx1 || px > cx2 { continue; }
                let texel = tex.map(|(u, v, clut)| {
                    // real hardware quirk: X-flipped rectangles read their texture one texel to the right
                    let tu = if flip_x { u.wrapping_sub(xx as u8).wrapping_add(1) } else { u.wrapping_add(xx as u8) };
                    let tv = if flip_y { v.wrapping_sub(yy as u8) } else { v.wrapping_add(yy as u8) };
                    self.texel(st.texpage, clut, tu, tv, st.tex_window)
                });
                self.plot(st, px, py, color, texel, semi, raw, false); // rectangles are never dithered
            }
        }
    }

    pub fn line(&mut self, st: &DrawState, a: Vertex, b: Vertex, shaded: bool, semi: bool) {
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        // the GPU skips lines that are too long
        if dx.abs() >= 1024 || dy.abs() >= 512 { return; }
        // One pixel per step along the longer direction (the "major" axis). The position is
        // kept as a fixed-point number with 32 fraction bits, starting in the middle of the
        // first pixel; each step adds the slope, rounded AWAY from zero so it never falls
        // short. X starts a hair (1024/2^32) left of the middle. Together that decides which
        // pixel a line picks when it is exactly halfway between two: a mostly-flat line moves
        // to the next row as soon as it can, a mostly-upright line moves sideways as late as
        // it can. That's what the real GPU draws (tested on every line of gpu/lines).
        let steps = dx.abs().max(dy.abs()) as i64;
        let slope = |d: i32| -> i64 {
            if steps == 0 { return 0; }
            let v = (d as i64) << 32;
            if v >= 0 { (v + steps - 1) / steps } else { (v - (steps - 1)) / steps }
        };
        let (sx, sy) = (slope(dx), slope(dy));
        let mut x = ((a.x as i64) << 32) + (1 << 31) - 1024;
        let mut y = ((a.y as i64) << 32) + (1 << 31);
        let (cx1, cy1, cx2, cy2) = st.clip;
        for i in 0..=steps {
            let (px, py) = ((x >> 32) as i32, (y >> 32) as i32);
            x += sx;
            y += sy;
            if px < cx1 || px > cx2 || py < cy1 || py > cy2 { continue; }
            let t = |p: u8, q: u8| -> i32 {
                let (p, q) = (p as i64, q as i64);
                if steps == 0 { p as i32 } else { (p + ((q - p) * i as i64 + if q >= p { steps / 2 } else { -(steps / 2) }) / steps) as i32 }
            };
            let rgb = if shaded { (t(a.r, b.r), t(a.g, b.g), t(a.b, b.b)) } else { (a.r as i32, a.g as i32, a.b as i32) };
            self.plot(st, px, py, rgb, None, semi, false, st.dither && shaded);
        }
    }
}


// ---------------- save states (see state.rs: every field is listed, saved or skipped) ----------------
crate::snap!(Raster { vram, clut_cache, clut_key, tex_tags, work });

#[cfg(test)]
mod tests {
    use super::*;

    fn st() -> DrawState {
        DrawState { texpage: 0, tex_window: 0, clip: (0, 0, 1023, 511), mask_set: false, mask_check: false, dither: false, skip_lines: 2 }
    }
    fn v(x: i32, y: i32) -> Vertex { Vertex { x, y, ..Default::default() } }

    /// Lines exactly halfway between two pixels: these spots come from the real console's
    /// picture of gpu/lines (a mostly-upright line stays left, a mostly-flat one moves down).
    #[test]
    fn line_halfway_pixels_match_the_console() {
        let mut r = Raster::new();
        r.fill(0, 0, 1024, 512, 0x7fff);
        r.line(&st(), v(174, 16), v(182, 96), false, false);
        assert_eq!(r.vram_get(174, 21), 0, "upright line: x stays at 174 on row 21");
        assert_eq!(r.vram_get(175, 21), 0x7fff);
        r.line(&st(), v(16, 24), v(96, 25), false, false);
        assert_eq!(r.vram_get(56, 25), 0, "flat line: moves down to row 25 at the halfway x");
        assert_eq!(r.vram_get(56, 24), 0x7fff);
    }

    /// U interpolation with 12 fraction bits: a 241-wide quad with U 0->1 switches texel at
    /// x=128 on the real console (a perfect calculation would switch at 121).
    #[test]
    fn uv_steps_have_12_fraction_bits() {
        let mut r = Raster::new();
        r.vram[512] = 0x001f; // texel u=0: red
        r.vram[513] = 0x03e0; // texel u=1: green
        let mut s = st();
        s.texpage = 0x108; // page at x=512, 15-bit color
        let t = |x, y, u| Vertex { x, y, u, r: 128, g: 128, b: 128, ..Default::default() };
        let w = 241;
        r.triangle(&s, [t(0, 10, 0), t(w, 10, 1), t(0, 11, 0)], Some(0), false, false, true);
        r.triangle(&s, [t(w, 10, 1), t(0, 11, 0), t(w, 11, 1)], Some(0), false, false, true);
        assert_eq!(r.vram_get(127, 10), 0x001f);
        assert_eq!(r.vram_get(128, 10), 0x03e0);
    }
}
