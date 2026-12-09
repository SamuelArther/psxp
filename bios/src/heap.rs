//! A simple memory allocator, used for both the game's heap (malloc/free, A(33h)/A(34h))
//! and the kernel's own little heap (where threads and events live).
//!
//! The heap is one run of blocks. Each block starts with a 4-byte header:
//! its size in bytes (not counting the header), with bit 0 set when it's in use.
//! Neighbouring free blocks get merged whenever we walk past them.

pub struct Heap {
    start: u32,
    end: u32,
}

const USED: u32 = 1;

impl Heap {
    pub const fn empty() -> Self { Heap { start: 0, end: 0 } }

    pub fn init(&mut self, addr: u32, size: u32) {
        let start = (addr + 3) & !3;
        let end = (addr + size) & !3;
        if end <= start + 8 { self.start = 0; self.end = 0; return; }
        self.start = start;
        self.end = end;
        set(start, end - start - 4);
    }

    pub fn alloc(&mut self, size: u32) -> u32 {
        if self.start == 0 { return 0; }
        let size = ((size.max(1)) + 7) & !7;
        let mut p = self.start;
        while p < self.end {
            let mut h = get(p);
            if h & USED == 0 {
                // merge the free blocks that follow
                loop {
                    let next = p + 4 + h;
                    if next >= self.end { break; }
                    let nh = get(next);
                    if nh & USED != 0 { break; }
                    h += 4 + nh;
                }
                set(p, h);
                if h >= size {
                    if h - size >= 16 {
                        set(p + 4 + size, h - size - 4);
                        set(p, size | USED);
                    } else {
                        set(p, h | USED);
                    }
                    return p + 4;
                }
            }
            p += 4 + (h & !USED);
        }
        0
    }

    pub fn free(&mut self, ptr: u32) {
        if ptr < self.start + 4 || ptr >= self.end { return; }
        let h = get(ptr - 4);
        set(ptr - 4, h & !USED);
    }

    /// How big the block at `ptr` is (for realloc).
    pub fn size_of(&self, ptr: u32) -> u32 {
        if ptr < self.start + 4 || ptr >= self.end { return 0; }
        get(ptr - 4) & !USED
    }
}

fn get(a: u32) -> u32 { unsafe { (a as *const u32).read_volatile() } }
fn set(a: u32, v: u32) { unsafe { (a as *mut u32).write_volatile(v) } }
