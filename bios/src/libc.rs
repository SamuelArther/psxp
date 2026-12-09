//! The "C library" part of the BIOS: text, memory, numbers, sorting, malloc.
//! Games call these through the A0 table. Each one does what the C standard says.

use crate::heap::Heap;

#[inline(always)]
fn rb(a: u32) -> u8 { unsafe { (a as *const u8).read_volatile() } }
#[inline(always)]
fn wb(a: u32, v: u8) { unsafe { (a as *mut u8).write_volatile(v) } }

pub fn zero(dst: u32, len: u32) { for i in 0..len { wb(dst + i, 0); } }
pub fn copy(dst: u32, src: u32, len: u32) { for i in 0..len { wb(dst + i, rb(src + i)); } }

/// Stop for good (after a crash or exit). Interrupts off, wait forever.
pub fn system_halt() -> ! {
    crate::hw::irq_off();
    loop {}
}

pub fn flush_cache() { unsafe { crate::asm::flush_cache() } }
/// A(44h) FlushCache
pub extern "C" fn flush_cache_entry() { flush_cache(); }

// ---------------- characters ----------------

/// A(25h) toupper
pub extern "C" fn toupper(c: u32) -> u32 { let c = c as u8; c.to_ascii_uppercase() as u32 }
/// A(26h) tolower
pub extern "C" fn tolower(c: u32) -> u32 { let c = c as u8; c.to_ascii_lowercase() as u32 }
/// A(0Ah) todigit: '0'-'9' and 'a'-'z' become 0-35; anything else 9999999.
pub extern "C" fn todigit(c: u32) -> u32 {
    let c = c as u8;
    match c {
        b'0'..=b'9' => (c - b'0') as u32,
        b'a'..=b'z' => (c - b'a' + 10) as u32,
        b'A'..=b'Z' => (c - b'A' + 10) as u32,
        _ => 9_999_999,
    }
}

// ---------------- numbers ----------------

/// A(0Eh) abs / A(0Fh) labs
pub extern "C" fn abs(v: i32) -> i32 { v.wrapping_abs() }

/// A(0Dh) strtol(src, src_end, base)
pub extern "C" fn strtol(src: u32, end: *mut u32, base: u32) -> i32 {
    if src == 0 { return 0; }
    let mut p = src;
    while matches!(rb(p), b' ' | b'\t' | b'\n' | b'\r') { p += 1; }
    let mut neg = false;
    if rb(p) == b'-' { neg = true; p += 1; } else if rb(p) == b'+' { p += 1; }
    let v = parse_digits(&mut p, base);
    if !end.is_null() { unsafe { *end = p; } }
    if neg { (v as i32).wrapping_neg() } else { v as i32 }
}

/// A(0Ch) strtoul(src, src_end, base)
pub extern "C" fn strtoul(src: u32, end: *mut u32, base: u32) -> u32 {
    if src == 0 { return 0; }
    let mut p = src;
    while matches!(rb(p), b' ' | b'\t' | b'\n' | b'\r') { p += 1; }
    let v = parse_digits(&mut p, base);
    if !end.is_null() { unsafe { *end = p; } }
    v
}

fn parse_digits(p: &mut u32, base: u32) -> u32 {
    let mut base = base;
    if (base == 0 || base == 16) && rb(*p) == b'0' && matches!(rb(*p + 1), b'x' | b'X') { *p += 2; base = 16; }
    else if base == 0 && rb(*p) == b'0' { base = 8; }
    else if base == 0 { base = 10; }
    let mut v = 0u32;
    loop {
        let d = todigit(rb(*p) as u32);
        if d >= base { break; }
        v = v.wrapping_mul(base).wrapping_add(d);
        *p += 1;
    }
    v
}

/// A(10h) atoi / A(11h) atol
pub extern "C" fn atoi(src: u32) -> i32 { strtol(src, core::ptr::null_mut(), 10) }

/// A(12h) atob(src, num_dst): read a number (any base prefix), returns where it stopped.
pub extern "C" fn atob(src: u32, dst: *mut i32) -> u32 {
    let mut end = src;
    let v = strtol(src, &mut end, 0);
    if !dst.is_null() { unsafe { *dst = v; } }
    end
}

static mut RAND_STATE: u32 = 1;
/// A(2Fh) rand: 0..32767
pub extern "C" fn rand() -> u32 {
    unsafe {
        RAND_STATE = RAND_STATE.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (RAND_STATE >> 16) & 0x7fff
    }
}
/// A(30h) srand(seed)
pub extern "C" fn srand(seed: u32) { unsafe { RAND_STATE = seed; } }

// ---------------- text ----------------

/// A(1Bh) strlen
pub extern "C" fn strlen(s: u32) -> u32 {
    if s == 0 { return 0; }
    let mut n = 0;
    while rb(s + n) != 0 { n += 1; }
    n
}
/// A(15h) strcat(dst, src)
pub extern "C" fn strcat(dst: u32, src: u32) -> u32 {
    if dst == 0 || src == 0 { return 0; }
    strcpy(dst + strlen(dst), src);
    dst
}
/// A(16h) strncat(dst, src, maxlen)
pub extern "C" fn strncat(dst: u32, src: u32, n: u32) -> u32 {
    if dst == 0 || src == 0 { return 0; }
    let d = dst + strlen(dst);
    let mut i = 0;
    while i < n && rb(src + i) != 0 { wb(d + i, rb(src + i)); i += 1; }
    wb(d + i, 0);
    dst
}
/// A(17h) strcmp
pub extern "C" fn strcmp(a: u32, b: u32) -> i32 { strncmp(a, b, u32::MAX) }
/// A(18h) strncmp
pub extern "C" fn strncmp(a: u32, b: u32, n: u32) -> i32 {
    if a == 0 || b == 0 { return if a == b { 0 } else if a == 0 { -1 } else { 1 }; }
    let mut i = 0;
    while i < n {
        let (x, y) = (rb(a + i), rb(b + i));
        if x != y { return x as i32 - y as i32; }
        if x == 0 { break; }
        i += 1;
    }
    0
}
/// A(19h) strcpy
pub extern "C" fn strcpy(dst: u32, src: u32) -> u32 {
    if dst == 0 || src == 0 { return 0; }
    let mut i = 0;
    loop { let c = rb(src + i); wb(dst + i, c); if c == 0 { break; } i += 1; }
    dst
}
/// A(1Ah) strncpy
pub extern "C" fn strncpy(dst: u32, src: u32, n: u32) -> u32 {
    if dst == 0 || src == 0 { return 0; }
    let mut i = 0;
    while i < n && rb(src + i) != 0 { wb(dst + i, rb(src + i)); i += 1; }
    while i < n { wb(dst + i, 0); i += 1; }
    dst
}
/// A(1Ch) index / A(1Eh) strchr
pub extern "C" fn strchr(s: u32, c: u32) -> u32 {
    if s == 0 { return 0; }
    let c = c as u8;
    let mut p = s;
    loop { let x = rb(p); if x == c { return p; } if x == 0 { return 0; } p += 1; }
}
/// A(1Dh) rindex / A(1Fh) strrchr
pub extern "C" fn strrchr(s: u32, c: u32) -> u32 {
    if s == 0 { return 0; }
    let c = c as u8;
    let mut found = 0;
    let mut p = s;
    loop { let x = rb(p); if x == c { found = p; } if x == 0 { return found; } p += 1; }
}
fn in_list(list: u32, c: u8) -> bool { let mut p = list; while rb(p) != 0 { if rb(p) == c { return true; } p += 1; } false }
/// A(20h) strpbrk(src, list)
pub extern "C" fn strpbrk(s: u32, list: u32) -> u32 {
    if s == 0 || list == 0 { return 0; }
    let mut p = s;
    while rb(p) != 0 { if in_list(list, rb(p)) { return p; } p += 1; }
    0
}
/// A(21h) strspn(src, list)
pub extern "C" fn strspn(s: u32, list: u32) -> u32 {
    if s == 0 || list == 0 { return 0; }
    let mut n = 0; while rb(s + n) != 0 && in_list(list, rb(s + n)) { n += 1; } n
}
/// A(22h) strcspn(src, list)
pub extern "C" fn strcspn(s: u32, list: u32) -> u32 {
    if s == 0 || list == 0 { return 0; }
    let mut n = 0; while rb(s + n) != 0 && !in_list(list, rb(s + n)) { n += 1; } n
}
static mut STRTOK_NEXT: u32 = 0;
/// A(23h) strtok(src, list); strtok(0, list) continues
pub extern "C" fn strtok(s: u32, list: u32) -> u32 {
    let mut p = if s != 0 { s } else { unsafe { STRTOK_NEXT } };
    if p == 0 || list == 0 { return 0; }
    while rb(p) != 0 && in_list(list, rb(p)) { p += 1; }
    if rb(p) == 0 { unsafe { STRTOK_NEXT = 0; } return 0; }
    let start = p;
    while rb(p) != 0 && !in_list(list, rb(p)) { p += 1; }
    if rb(p) != 0 { wb(p, 0); unsafe { STRTOK_NEXT = p + 1; } } else { unsafe { STRTOK_NEXT = 0; } }
    start
}
/// A(24h) strstr(str, substr)
pub extern "C" fn strstr(s: u32, sub: u32) -> u32 {
    if s == 0 || sub == 0 { return 0; }
    let n = strlen(sub);
    let mut p = s;
    loop {
        if strncmp(p, sub, n) == 0 { return p; }
        if rb(p) == 0 { return 0; }
        p += 1;
    }
}

// ---------------- memory ----------------

/// A(27h) bcopy(src, dst, len)
pub extern "C" fn bcopy(src: u32, dst: u32, len: u32) { if src != 0 && dst != 0 { memmove(dst, src, len); } }
/// A(28h) bzero(dst, len)
pub extern "C" fn bzero(dst: u32, len: u32) { if dst != 0 { zero(dst, len); } }
/// A(29h) bcmp(a, b, len): 0 if equal
pub extern "C" fn bcmp(a: u32, b: u32, len: u32) -> i32 { memcmp(a, b, len) }
/// A(2Ah) memcpy(dst, src, len)
pub extern "C" fn memcpy(dst: u32, src: u32, len: u32) -> u32 {
    if dst == 0 || src == 0 { return 0; }
    if (dst | src | len) & 3 == 0 {
        let mut i = 0;
        while i < len { unsafe { ((dst + i) as *mut u32).write_volatile(((src + i) as *const u32).read_volatile()); } i += 4; }
    } else { copy(dst, src, len); }
    dst
}
/// A(2Bh) memset(dst, fillbyte, len)
pub extern "C" fn memset(dst: u32, fill: u32, len: u32) -> u32 {
    if dst == 0 { return 0; }
    for i in 0..len { wb(dst + i, fill as u8); }
    dst
}
/// A(2Ch) memmove(dst, src, len): copies correctly even when they overlap
pub extern "C" fn memmove(dst: u32, src: u32, len: u32) -> u32 {
    if dst == 0 || src == 0 { return 0; }
    if dst > src && dst < src + len {
        let mut i = len;
        while i > 0 { i -= 1; wb(dst + i, rb(src + i)); }
    } else { copy(dst, src, len); }
    dst
}
/// A(2Dh) memcmp(a, b, len)
pub extern "C" fn memcmp(a: u32, b: u32, len: u32) -> i32 {
    if a == 0 || b == 0 { return 0; }
    for i in 0..len { let (x, y) = (rb(a + i), rb(b + i)); if x != y { return x as i32 - y as i32; } }
    0
}
/// A(2Eh) memchr(src, byte, len)
pub extern "C" fn memchr(s: u32, c: u32, len: u32) -> u32 {
    if s == 0 { return 0; }
    for i in 0..len { if rb(s + i) == c as u8 { return s + i; } }
    0
}

// ---------------- searching and sorting (with the game's compare function) ----------------

fn cmp(f: u32, a: u32, b: u32) -> i32 {
    let f: extern "C" fn(u32, u32) -> i32 = unsafe { core::mem::transmute(f as usize) };
    f(a, b)
}
fn swap(a: u32, b: u32, w: u32) { for i in 0..w { let t = rb(a + i); wb(a + i, rb(b + i)); wb(b + i, t); } }

/// A(31h) qsort(base, nel, width, callback) - a heap sort: never slow, no extra memory.
pub extern "C" fn qsort(base: u32, nel: u32, width: u32, f: u32) {
    if base == 0 || nel < 2 || width == 0 || f == 0 { return; }
    let at = |i: u32| base + i * width;
    let sift = |mut root: u32, end: u32| {
        loop {
            let mut child = root * 2 + 1;
            if child >= end { break; }
            if child + 1 < end && cmp(f, at(child), at(child + 1)) < 0 { child += 1; }
            if cmp(f, at(root), at(child)) >= 0 { break; }
            swap(at(root), at(child), width);
            root = child;
        }
    };
    let mut i = nel / 2;
    while i > 0 { i -= 1; sift(i, nel); }
    let mut end = nel;
    while end > 1 { end -= 1; swap(at(0), at(end), width); sift(0, end); }
}
/// A(36h) bsearch(key, base, nel, width, callback)
pub extern "C" fn bsearch(key: u32, base: u32, nel: u32, width: u32, f: u32) -> u32 {
    let (mut lo, mut hi) = (0u32, nel);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let p = base + mid * width;
        let c = cmp(f, key, p);
        if c == 0 { return p; }
        if c < 0 { hi = mid; } else { lo = mid + 1; }
    }
    0
}
/// A(35h) lsearch(key, base, nel, width, callback)
pub extern "C" fn lsearch(key: u32, base: u32, nel: u32, width: u32, f: u32) -> u32 {
    for i in 0..nel { let p = base + i * width; if cmp(f, key, p) == 0 { return p; } }
    0
}

// ---------------- the game's heap ----------------

static mut UHEAP: Heap = Heap::empty();
fn uheap() -> &'static mut Heap { unsafe { &mut *core::ptr::addr_of_mut!(UHEAP) } }

/// A(39h) InitHeap(addr, size)
pub extern "C" fn init_heap(addr: u32, size: u32) { uheap().init(addr, size); }
/// A(33h) malloc(size)
pub extern "C" fn malloc(size: u32) -> u32 { uheap().alloc(size) }
/// A(34h) free(buf)
pub extern "C" fn free(buf: u32) { uheap().free(buf); }
/// A(37h) calloc(sizx, sizy)
pub extern "C" fn calloc(a: u32, b: u32) -> u32 {
    let n = a.wrapping_mul(b);
    let p = malloc(n);
    if p != 0 { zero(p, n); }
    p
}
/// A(38h) realloc(old, newsize)
pub extern "C" fn realloc(old: u32, size: u32) -> u32 {
    if old == 0 { return malloc(size); }
    if size == 0 { free(old); return 0; }
    let have = uheap().size_of(old);
    if have >= size { return old; }
    let p = malloc(size);
    if p != 0 { copy(p, old, have); free(old); }
    p
}

// ---------------- TTY ----------------

/// A(3Ch)/B(3Dh) std_out_putchar(char). This is where every printed character ends up.
/// (On a real console nothing is attached; emulators and dev kits watch this call.)
pub extern "C" fn putchar(c: u32) -> u32 { c & 0xff }
/// A(3Eh)/B(3Fh) std_out_puts(src)
pub extern "C" fn puts(s: u32) -> u32 {
    if s == 0 { return 0; }
    let mut p = s;
    while rb(p) != 0 { unsafe { crate::asm::tty_putchar(rb(p) as u32) }; p += 1; }
    unsafe { crate::asm::tty_putchar(b'\n' as u32) };
    1
}
/// A(3Bh)/B(3Ch) std_in_getchar: waits for a key on the debug serial port (the DUART in
/// expansion 2, only on dev kits). A normal PS1 has none, so this waits forever, like the
/// real thing.
pub extern "C" fn getchar() -> u32 {
    loop {
        if crate::hw::r8(0x1f80_2021) & 1 != 0 { return (crate::hw::r8(0x1f80_2023) & 0x7f) as u32; }
    }
}
/// A(3Dh)/B(3Eh) std_in_gets(dst)
pub extern "C" fn gets(dst: u32) -> u32 {
    let mut i = 0;
    loop {
        let c = getchar() as u8;
        if c == 13 || c == 10 { break; } // Enter (CR or LF) ends the line
        if dst != 0 { wb(dst + i, c); }
        i += 1;
    }
    if dst != 0 { wb(dst + i, 0); }
    dst
}

/// A(06h)/B(38h) exit(code), A(3Ah) _exit
pub extern "C" fn exit(code: u32) -> ! {
    crate::kprintf!("\nPSXP BIOS: the program finished (exit code %d)\n", code);
    system_halt()
}
