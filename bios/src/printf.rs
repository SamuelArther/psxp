//! printf: turn "%d apples" + 5 into "5 apples".
//! Used by games (A(3Fh) printf) and by the BIOS itself (the kprintf! macro).

use crate::asm::tty_putchar;

pub trait Sink { fn put(&mut self, c: u8); }

/// Sends characters to the TTY (the debug console), through the official A(3Ch) door.
pub struct TtySink;
impl Sink for TtySink {
    fn put(&mut self, c: u8) { unsafe { tty_putchar(c as u32) }; }
}

/// Collects characters into a little buffer (used for the boot screen text).
pub struct BufSink<'a> { pub buf: &'a mut [u8], pub len: usize }
impl Sink for BufSink<'_> {
    fn put(&mut self, c: u8) {
        if self.len + 1 < self.buf.len() { self.buf[self.len] = c; self.len += 1; self.buf[self.len] = 0; }
    }
}

/// kprintf!("x = %d\n", x): BIOS-internal printf to the TTY. Arguments are 32-bit values
/// (strings are passed as addresses of zero-terminated text).
#[macro_export]
macro_rules! kprintf {
    ($fmt:expr $(, $a:expr)* $(,)?) => {
        $crate::printf::format(concat!($fmt, "\0").as_ptr() as u32,
            [0u32 $(, ($a) as u32)*][1..].as_ptr() as u32, &mut $crate::printf::TtySink)
    };
}

/// The A(3Fh) printf: asm.rs lines the arguments up in memory and passes their address.
#[unsafe(no_mangle)]
pub extern "C" fn printf_impl(fmt: u32, args: u32) -> u32 {
    format(fmt, args, &mut TtySink)
}

fn byte(a: u32) -> u8 { unsafe { (a as *const u8).read_volatile() } }

/// The formatter. `fmt` = address of the zero-terminated format text, `args` = address
/// of the arguments (one 32-bit word each). Returns how many characters came out.
pub fn format(fmt: u32, mut args: u32, out: &mut dyn Sink) -> u32 {
    let mut count = 0u32;
    let mut emit = |c: u8, out: &mut dyn Sink| { out.put(c); count += 1; };
    let mut next_arg = || { let v = unsafe { (args as *const u32).read_volatile() }; args += 4; v };
    let mut p = fmt;
    loop {
        let c = byte(p);
        p += 1;
        if c == 0 { break; }
        if c != b'%' { emit(c, out); continue; }
        // %[flags][width][.precision][length]type - flags are also accepted after the
        // width (some programs write "%2-d"), like the PS1's own printf does
        let (mut left, mut zero, mut plus, mut space, mut alt) = (false, false, false, false, false);
        let mut width = 0u32;
        let mut prec: Option<u32> = None;
        loop {
            match byte(p) {
                b'-' => left = true,
                b'+' => plus = true,
                b' ' => space = true,
                b'#' => alt = true,
                b'0' if width == 0 && prec.is_none() => zero = true,
                d @ b'0'..=b'9' => match prec.as_mut() {
                    Some(pr) => *pr = *pr * 10 + (d - b'0') as u32,
                    None => width = width * 10 + (d - b'0') as u32,
                },
                b'.' => prec = Some(0),
                b'*' => { let v = next_arg(); match prec.as_mut() { Some(pr) => *pr = v, None => width = v } }
                b'l' | b'h' | b'L' => {}
                _ => break,
            }
            p += 1;
        }
        let conv = byte(p);
        if conv == 0 { break; }
        p += 1;
        // build the text for this one value
        let mut tmp = [0u8; 16];
        let mut n = 0usize; // digits in tmp, stored backwards
        let mut prefix: &[u8] = b"";
        let mut text_ptr = 0u32;
        let mut text_len = 0u32;
        match conv {
            b'd' | b'i' | b'u' | b'x' | b'X' | b'o' | b'p' => {
                let v = next_arg();
                let (mut mag, neg) = if matches!(conv, b'd' | b'i') && (v as i32) < 0 {
                    ((v as i32).unsigned_abs(), true)
                } else { (v, false) };
                let base = match conv { b'x' | b'X' | b'p' => 16, b'o' => 8, _ => 10 };
                let digits: &[u8] = if conv == b'X' { b"0123456789ABCDEF" } else { b"0123456789abcdef" };
                if mag == 0 && prec != Some(0) { tmp[0] = b'0'; n = 1; }
                while mag != 0 { tmp[n] = digits[(mag % base) as usize]; mag /= base; n += 1; }
                if let Some(pr) = prec { while (n as u32) < pr && n < 16 { tmp[n] = b'0'; n += 1; } zero = false; }
                if neg { prefix = b"-"; } else if plus && matches!(conv, b'd' | b'i') { prefix = b"+"; }
                else if space && matches!(conv, b'd' | b'i') { prefix = b" "; }
                if alt && v != 0 { if conv == b'x' { prefix = b"0x"; } else if conv == b'X' { prefix = b"0X"; } else if conv == b'o' { prefix = b"0"; } }
            }
            b'c' => { tmp[0] = next_arg() as u8; n = 1; zero = false; }
            b's' => {
                text_ptr = next_arg();
                if text_ptr == 0 { text_ptr = b"(null)\0".as_ptr() as u32; }
                while byte(text_ptr + text_len) != 0 && prec.map_or(true, |pr| text_len < pr) { text_len += 1; }
                zero = false;
            }
            b'%' => { emit(b'%', out); continue; }
            other => { emit(b'%', out); emit(other, out); continue; }
        }
        let body = if text_ptr != 0 { text_len } else { n as u32 } + prefix.len() as u32;
        let pad = width.saturating_sub(body);
        if !left && !zero { for _ in 0..pad { emit(b' ', out); } }
        for &c in prefix { emit(c, out); }
        if !left && zero { for _ in 0..pad { emit(b'0', out); } }
        if text_ptr != 0 { for i in 0..text_len { emit(byte(text_ptr + i), out); } }
        else { for i in (0..n).rev() { emit(tmp[i], out); } }
        if left { for _ in 0..pad { emit(b' ', out); } }
    }
    count
}
