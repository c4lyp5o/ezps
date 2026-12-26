//! Strings, memory, numbers and what programs print.

use super::*;

pub fn call(bus: &mut Bus, cpu: &mut Cpu, n: u32) -> u32 {
    let [a, b, c, _] = [0, 1, 2, 3].map(|i| cpu.r[A0 + i]);
    // The original goes byte by byte, from uncached memory.
    let slow = |bus: &mut Bus, bytes: u32| bus.now += (bytes as u64 * 6).min(200_000);
    let small = |v: u8| v as i8 as i32 as u32;
    match n {
        0x0a => (b as u8 as char).to_digit(36).unwrap_or(9_999_999),
        0x0b | 0x32 => 0,
        0x0c | 0x0d => {
            let (v, end) = number(bus, a, c);
            if b != 0 {
                bus.poke(b, end);
            }
            v
        }
        0x0e | 0x0f => (a as i32).unsigned_abs(),
        0x10 | 0x11 => number(bus, a, 10).0,
        0x12 => {
            let (v, end) = number(bus, a, 10);
            bus.poke(b, v);
            end
        }
        0x13 => {
            for (i, reg) in [RA, SP, FP, 16, 17, 18, 19, 20, 21, 22, 23, GP].into_iter().enumerate() {
                bus.poke(a + i as u32 * 4, cpu.r[reg]);
            }
            0
        }
        0x14 => {
            long_jump(bus, cpu, a, b);
            b
        }
        0x15 | 0x16 if a != 0 && b != 0 => {
            let at = a + bus.text(a).len() as u32;
            let mut s = bus.text(b);
            if n == 0x16 {
                s.truncate(c as usize);
            }
            s.push(0);
            bus.poke_bytes(at, &s);
            a
        }
        0x17 | 0x18 => {
            let max = if n == 0x18 { c } else { u32::MAX };
            if a == 0 || b == 0 {
                return if a == b { 0 } else if a == 0 { u32::MAX } else { 1 };
            }
            for i in 0..max {
                let (x, y) = (bus.peek8(a.wrapping_add(i)), bus.peek8(b.wrapping_add(i)));
                if x != y {
                    return small(x).wrapping_sub(small(y));
                }
                if x == 0 || i > RAM_SIZE as u32 {
                    break;
                }
            }
            0
        }
        0x19 if a != 0 && b != 0 => {
            let mut s = bus.text(b);
            s.push(0);
            bus.poke_bytes(a, &s);
            a
        }
        0x1a if a != 0 && b != 0 => {
            let mut s = bus.text(b);
            s.resize((c as usize).min(RAM_SIZE), 0);
            bus.poke_bytes(a, &s);
            a
        }
        0x1b if a != 0 => bus.text(a).len() as u32,
        0x1c..=0x1f if a != 0 => {
            let mut s = bus.text(a);
            s.push(0);
            let find = |&x: &u8| x == b as u8;
            let i = if n & 1 == 0 { s.iter().position(find) } else { s.iter().rposition(find) };
            i.map_or(0, |i| a + i as u32)
        }
        0x20 if a != 0 => {
            let list = bus.text(b);
            bus.text(a).iter().position(|x| list.contains(x)).map_or(0, |i| a + i as u32)
        }
        0x21 | 0x22 if a != 0 => {
            let list = bus.text(b);
            bus.text(a).iter().take_while(|x| list.contains(x) == (n == 0x21)).count() as u32
        }
        0x23 => {
            let list = bus.text(b);
            let mut at = if a != 0 { a } else { bus.var(Var::StrtokAt) };
            while at != 0 && bus.peek8(at) != 0 && list.contains(&bus.peek8(at)) {
                at += 1;
            }
            if at == 0 || bus.peek8(at) == 0 {
                bus.set_var(Var::StrtokAt, 0);
                return 0;
            }
            let end = at + bus.text(at).iter().take_while(|x| !list.contains(x)).count() as u32;
            let more = bus.peek8(end) != 0;
            bus.poke8(end, 0);
            bus.set_var(Var::StrtokAt, if more { end + 1 } else { 0 });
            at
        }
        0x24 if a != 0 => {
            let (s, what) = (bus.text(a), bus.text(b));
            if what.is_empty() {
                return a;
            }
            s.windows(what.len()).position(|w| w == what).map_or(0, |i| a + i as u32)
        }
        0x25 => small((a as u8).to_ascii_uppercase()),
        0x26 => small((a as u8).to_ascii_lowercase()),
        // bcopy, memcpy and memmove; bzero and memset.
        0x27 | 0x2a | 0x2c => {
            let (to, from) = if n == 0x27 { (b, a) } else { (a, b) };
            let len = copy_len(c);
            if to == 0 || len == 0 {
                return 0;
            }
            if n == 0x2c {
                let bytes: Vec<u8> = (0..len).map(|i| bus.peek8(from.wrapping_add(i))).collect();
                bus.poke_bytes(to, &bytes);
            } else {
                for i in 0..len {
                    bus.poke8(to.wrapping_add(i), bus.peek8(from.wrapping_add(i)));
                }
            }
            slow(bus, len);
            a
        }
        0x28 | 0x2b => {
            let (v, len) = if n == 0x28 { (0, copy_len(b)) } else { (b as u8, copy_len(c)) };
            if a == 0 || len == 0 {
                return 0;
            }
            for i in 0..len {
                bus.poke8(a.wrapping_add(i), v);
            }
            slow(bus, len);
            a
        }
        0x29 | 0x2d if a != 0 && b != 0 => {
            for i in 0..copy_len(c) {
                let (x, y) = (bus.peek8(a.wrapping_add(i)), bus.peek8(b.wrapping_add(i)));
                if x != y {
                    return small(x).wrapping_sub(small(y));
                }
            }
            0
        }
        0x2e if a != 0 => (0..copy_len(c)).find(|&i| bus.peek8(a.wrapping_add(i)) == b as u8).map_or(0, |i| a + i),
        0x3b => u32::MAX,
        0x3c => {
            bus.print(a as u8);
            a
        }
        0x3d => {
            bus.poke8(a, 0);
            a
        }
        0x3e => {
            let s = if a != 0 { bus.text(a) } else { b"<NULL>".to_vec() };
            for c in s {
                bus.print(c);
            }
            0
        }
        0x3f => {
            let sp = cpu.r[SP];
            let regs = [b, c, cpu.r[7]];
            let mut i = 0;
            let out = format(bus, a, &mut |bus: &Bus| {
                i += 1;
                regs.get(i - 1).copied().unwrap_or_else(|| bus.peek(sp + i as u32 * 4))
            });
            bus.now += out.len() as u64 * 50;
            for c in out {
                bus.print(c);
            }
            0
        }
        _ => 0,
    }
}

/// Lengths are signed: less than nothing is nothing.
fn copy_len(v: u32) -> u32 {
    if v as i32 <= 0 { 0 } else { v.min(RAM_SIZE as u32) }
}

/// The number at `a` and where it ends.
fn number(bus: &Bus, a: u32, base: u32) -> (u32, u32) {
    let mut at = a;
    while bus.peek8(at).is_ascii_whitespace() {
        at += 1;
    }
    let minus = bus.peek8(at) == b'-';
    if minus || bus.peek8(at) == b'+' {
        at += 1;
    }
    let mut base = if base > 36 { 10 } else { base };
    if bus.peek8(at) == b'0' && bus.peek8(at + 1) | 0x20 == b'x' && matches!(base, 0 | 10 | 16) {
        base = 16;
        at += 2;
    } else if base == 0 {
        base = if bus.peek8(at) == b'0' { 8 } else { 10 };
    }
    let mut v = 0u32;
    while let Some(d) = (bus.peek8(at) as char).to_digit(base.max(2)) {
        v = v.wrapping_mul(base).wrapping_add(d);
        at += 1;
    }
    (if minus { v.wrapping_neg() } else { v }, at)
}

/// What `printf` makes of the text at `a`, taking its values from `next`.
fn format(bus: &mut Bus, a: u32, next: &mut dyn FnMut(&Bus) -> u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut text = bus.text(a).into_iter().peekable();
    while let Some(c) = text.next() {
        if c != b'%' {
            out.push(c);
            continue;
        }
        let (mut left, mut zero, mut plus, mut hash, mut short) = (false, false, None, false, false);
        while let Some(&c) = text.peek() {
            match c {
                b'-' => left = true,
                b'0' => zero = true,
                b'+' | b' ' => plus = Some(c),
                b'#' => hash = true,
                _ => break,
            }
            text.next();
        }
        let mut size = |bus: &Bus, text: &mut std::iter::Peekable<std::vec::IntoIter<u8>>| {
            if text.next_if_eq(&b'*').is_some() {
                return Some(next(bus) as i32);
            }
            let mut v = None;
            while let Some(d) = text.next_if(u8::is_ascii_digit) {
                v = Some((v.unwrap_or(0) * 10 + (d - b'0') as i32).min(1000));
            }
            v
        };
        let mut width = size(bus, &mut text).unwrap_or(0);
        // "%2-d" is taken too.
        left |= text.next_if_eq(&b'-').is_some();
        if width < 0 {
            (left, width) = (true, width.saturating_neg());
        }
        let exact = if text.next_if_eq(&b'.').is_some() { Some(size(bus, &mut text).unwrap_or(0).max(0)) } else { None };
        while let Some(c) = text.next_if(|c| matches!(c, b'h' | b'l' | b'L')) {
            short = c == b'h';
        }
        let Some(kind) = text.next() else { break };
        let digits = |s: String| format!("{s:0>w$}", w = exact.unwrap_or(0) as usize);
        let mut sign = String::new();
        let body: Vec<u8> = match kind {
            b'%' => b"%".to_vec(),
            b'c' => vec![next(bus) as u8],
            b's' => {
                let at = next(bus);
                let mut s = if at != 0 { bus.text(at) } else { b"<NULL>".to_vec() };
                s.truncate(exact.unwrap_or(i32::MAX) as usize);
                s
            }
            b'd' | b'i' | b'D' => {
                let v = next(bus) as i32;
                let v = if short { v as i16 as i32 } else { v };
                if v < 0 {
                    sign.push('-');
                } else if let Some(p) = plus {
                    sign.push(p as char);
                }
                digits(v.unsigned_abs().to_string()).into_bytes()
            }
            b'u' | b'U' | b'x' | b'X' | b'p' | b'o' | b'O' => {
                let v = next(bus);
                let v = if short { v as i16 as i32 as u32 } else { v };
                if hash && kind | 0x20 == b'x' {
                    sign = format!("0{}", kind as char);
                }
                digits(match kind {
                    b'u' | b'U' => v.to_string(),
                    b'X' => format!("{v:X}"),
                    b'o' | b'O' => format!("{}{v:o}", if hash { "0" } else { "" }),
                    _ => format!("{v:x}"),
                })
                .into_bytes()
            }
            b'n' => {
                let at = next(bus);
                bus.poke(at, out.len() as u32);
                continue;
            }
            other => vec![b'%', other],
        };
        let space = (width as usize).min(4096).saturating_sub(sign.len() + body.len());
        let zero = zero && !left && exact.is_none();
        if !left && !zero {
            out.resize(out.len() + space, b' ');
        }
        out.extend(sign.bytes());
        if zero {
            out.resize(out.len() + space, b'0');
        }
        out.extend(body);
        if left {
            out.resize(out.len() + space, b' ');
        }
    }
    out
}
