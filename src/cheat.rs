//! Cheat codes as lists print them for the PlayStation GameShark and Action
//! Replay: `800A1234 0063`. [`Cheats`] is one game's list, kept as a text
//! file, one per line:
//!
//! ```text
//! [x] 800A1234:0063 Infinite lives
//! [ ] D00B0000:0001+800A1234:0063 Only on the map
//! ```
//!
//! Eight hex digits, `ttaaaaaa`, and four, `vvvv`. The type `tt` is 80 or 30
//! (write a halfword or a byte), 10, 11, 20 or 21 (add to or take from one), D0
//! to D3 or E0 to E3 (the next code only when memory is equal, different, less
//! or more), D4 (only while these buttons are held) or 50 (the next code many
//! times over). They work before every picture. Codes that change how the cheat
//! cartridge itself starts are not read.

/// One code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Code {
    pub kind: u8,
    pub addr: u32,
    pub value: u16,
}

/// Memory, as codes see it.
pub trait Memory {
    fn get(&self, addr: u32) -> u16;
    fn put(&mut self, addr: u32, value: u16);
    fn put_byte(&mut self, addr: u32, value: u8);
    /// The buttons held on the first controller, [`crate::sio::button`] bits.
    fn held(&self) -> u16;
}

/// Do what the codes say, once.
pub fn apply(codes: &[Code], m: &mut impl Memory) {
    let mut i = 0;
    while let Some(&c) = codes.get(i) {
        i += 1;
        let v = c.value;
        // A repeat has counts there, not an address.
        let now = if c.kind == 0x50 { 0 } else { m.get(c.addr & !1) };
        let byte = (now >> ((c.addr & 1) * 8)) as u8;
        let pass = match c.kind {
            0xd0 => now == v,
            0xd1 => now != v,
            0xd2 => now < v,
            0xd3 => now > v,
            0xd4 => m.held() == v,
            0xe0 => byte == v as u8,
            0xe1 => byte != v as u8,
            0xe2 => byte < v as u8,
            0xe3 => byte > v as u8,
            0x50 => {
                // 5000nnss vvvv: the next code n times, s bytes and v further on.
                if let Some(&next) = codes.get(i) {
                    for k in 0..c.addr >> 8 & 0xff {
                        let addr = next.addr.wrapping_add(k * (c.addr & 0xff));
                        write(Code { addr, value: next.value.wrapping_add(v.wrapping_mul(k as u16)), ..next }, m);
                    }
                }
                false
            }
            _ => {
                write(c, m);
                true
            }
        };
        if !pass {
            i += 1;
        }
    }
}

fn write(c: Code, m: &mut impl Memory) {
    let half = m.get(c.addr & !1);
    let byte = (half >> ((c.addr & 1) * 8)) as u8;
    match c.kind {
        0x80 => m.put(c.addr & !1, c.value),
        0x30 => m.put_byte(c.addr, c.value as u8),
        0x10 => m.put(c.addr & !1, half.wrapping_add(c.value)),
        0x11 => m.put(c.addr & !1, half.wrapping_sub(c.value)),
        0x20 => m.put_byte(c.addr, byte.wrapping_add(c.value as u8)),
        0x21 => m.put_byte(c.addr, byte.wrapping_sub(c.value as u8)),
        _ => {}
    }
}

/// What a line of the cheat file is: either a real cheat or a remark/typo
/// that stays in the file as-is.
#[derive(Clone, Debug, PartialEq)]
struct Cheat {
    on: bool,
    code: String,
    name: String,
    codes: Vec<Code>,
}

impl Cheat {
    fn read(line: &str) -> Cheat {
        let line = line.trim();
        let (on, text) = match line.strip_prefix("[ ]") {
            Some(text) => (false, text),
            None => (true, line.strip_prefix("[x]").unwrap_or(line)),
        };
        let (code, name) = split(text);
        match read_codes(code) {
            Some((code, codes)) => Cheat { on, code, name: name.trim().into(), codes },
            None => Cheat { on: false, code: String::new(), name: line.into(), codes: Vec::new() },
        }
    }

    fn line(&self) -> String {
        if self.codes.is_empty() {
            return self.name.clone();
        }
        format!("[{}] {} {}", if self.on { 'x' } else { ' ' }, self.code, self.name).trim_end().into()
    }

    fn label(&self) -> String {
        match (self.codes.is_empty(), self.name.is_empty()) {
            (false, true) => format!("[{}] {}", if self.on { 'x' } else { ' ' }, self.code),
            (false, false) => format!("[{}] {}", if self.on { 'x' } else { ' ' }, self.name),
            (true, _) => format!("    {}", self.name),
        }
    }
}

/// What a text that is no code gets told.
pub const NOT_A_CODE: &str = "Not a code. They look like 800A1234 0063";

/// The code a line starts with, and its name after that.
fn split(line: &str) -> (&str, &str) {
    let line = line.trim();
    let hex = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit());
    let mut end = line.find(char::is_whitespace).unwrap_or(line.len());
    // Lists print a code as two words.
    if hex(&line[..end], 8) {
        let word = line[end..].trim_start();
        let n = word.find(char::is_whitespace).unwrap_or(word.len());
        if hex(&word[..n], 4) {
            end = line.len() - word.len() + n;
        }
    }
    (&line[..end], line[end..].trim())
}

/// What choosing an item of the cheat menu did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// The list changed: write it, and give the machine its codes.
    Changed,
    /// Ask for a new code.
    Add,
    Nothing,
}

/// The cheats of one game, and the menu that shows them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cheats {
    list: Vec<Cheat>,
    /// The menu asks which one to remove.
    removing: bool,
}

impl Cheats {
    /// Read a cheat file: one per line, `[x] 800A1234:0063 Infinite lives`, with
    /// `[ ]` for one that is off.
    pub fn from_text(text: &str) -> Cheats {
        let lines = text.lines().filter(|l| !l.trim().is_empty());
        Cheats { list: lines.map(Cheat::read).collect(), removing: false }
    }

    pub fn to_text(&self) -> String {
        self.list.iter().map(|c| c.line() + "\n").collect()
    }

    /// The codes that are on.
    pub fn codes(&self) -> Vec<Code> {
        self.list.iter().filter(|c| c.on).flat_map(|c| c.codes.iter().copied()).collect()
    }

    /// Add what was typed on one line: a code, then its name if it has one.
    pub fn add_line(&mut self, line: &str) -> Result<(), String> {
        let (code, name) = split(line);
        self.add(code, name)
    }

    /// Add one, switched on.
    pub fn add(&mut self, code: &str, name: &str) -> Result<(), String> {
        let (code, codes) = read_codes(code).ok_or(NOT_A_CODE)?;
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        self.list.push(Cheat { on: true, code, name, codes });
        Ok(())
    }

    /// Open the menu: its cheats, then what can be done.
    pub fn open(&mut self) {
        self.removing = false;
    }

    pub fn title(&self) -> &'static str {
        if self.removing { "Remove which?" } else { "Cheats" }
    }

    pub fn items(&self) -> Vec<String> {
        let mut items: Vec<String> = self.list.iter().map(Cheat::label).collect();
        if !self.removing {
            items.push("Add a code...".into());
            if !self.list.is_empty() {
                items.push("Remove a code...".into());
            }
        }
        items
    }

    /// Item `i` of [`Cheats::items`] was chosen.
    pub fn choose(&mut self, i: usize) -> Choice {
        let n = self.list.len();
        if self.removing {
            self.removing = false;
            if i < n {
                self.list.remove(i);
                return Choice::Changed;
            }
        } else if let Some(c) = self.list.get_mut(i) {
            if !c.codes.is_empty() {
                c.on = !c.on;
                return Choice::Changed;
            }
        } else if i == n {
            return Choice::Add;
        } else {
            self.removing = true;
        }
        Choice::Nothing
    }

    /// Back: true when it only left the question which one to remove.
    pub fn back(&mut self) -> bool {
        std::mem::take(&mut self.removing)
    }
}

/// Read one or more codes with `+`, `,` or spaces between them: the one word
/// that the file keeps, and what they do.
fn read_codes(text: &str) -> Option<(String, Vec<Code>)> {
    let packed: String = text.chars().filter(|c| !c.is_whitespace() && !"+,:-".contains(*c)).collect();
    if !packed.bytes().all(|b| b.is_ascii_hexdigit()) || !packed.len().is_multiple_of(12) {
        return None;
    }
    let packed = packed.to_ascii_uppercase();
    let (mut words, mut codes) = (Vec::new(), Vec::new());
    for code in packed.as_bytes().chunks(12) {
        let code = std::str::from_utf8(code).ok()?;
        let n = u32::from_str_radix(&code[..8], 16).ok()?;
        let (kind, addr) = ((n >> 24) as u8, n & 0xff_ffff);
        let known = matches!(kind, 0x10 | 0x11 | 0x20 | 0x21 | 0x30 | 0x50 | 0x80 | 0xd0..=0xd4 | 0xe0..=0xe3);
        if !known || kind != 0x50 && addr >= 0x20_0000 {
            return None;
        }
        words.push(format!("{}:{}", &code[..8], &code[8..]));
        codes.push(Code { kind, addr, value: u16::from_str_radix(&code[8..], 16).ok()? });
    }
    // The last one must not wait for another.
    let last = codes.last()?.kind;
    (last < 0xd0 && last != 0x50).then(|| (words.join("+"), codes))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram([u8; 64], u16);
    impl Memory for Ram {
        fn get(&self, a: u32) -> u16 {
            u16::from_le_bytes([self.0[a as usize], self.0[a as usize + 1]])
        }
        fn put(&mut self, a: u32, v: u16) {
            self.0[a as usize..][..2].copy_from_slice(&v.to_le_bytes());
        }
        fn put_byte(&mut self, a: u32, v: u8) {
            self.0[a as usize] = v;
        }
        fn held(&self) -> u16 {
            self.1
        }
    }

    fn run(text: &str, held: u16) -> [u8; 64] {
        let mut ram = Ram(std::array::from_fn(|i| i as u8), held);
        apply(&read_codes(text).expect(text).1, &mut ram);
        ram.0
    }

    #[test]
    fn codes_write_add_and_repeat() {
        assert_eq!(run("80000004 1234", 0)[3..7], [3, 0x34, 0x12, 6]);
        assert_eq!(run("30000005 0077", 0)[4..7], [4, 0x77, 6]);
        assert_eq!(run("10000004 0001", 0)[4], 5);
        assert_eq!(run("21000005 0006", 0)[5], 0xff);
        assert_eq!(run("50000304 0001 80000010 00AA", 0)[16..26], [0xaa, 0, 18, 19, 0xab, 0, 22, 23, 0xac, 0]);
    }

    #[test]
    fn conditions_guard_the_next_code_only() {
        for (condition, holds) in [
            ("D0000002 0302", true), ("D0000002 0303", false), ("D1000002 0302", false), ("D2000002 0303", true),
            ("D3000002 0302", false), ("E0000003 0003", true), ("E1000003 0003", false), ("E2000003 0004", true),
            ("E3000003 0003", false), ("D4000000 0008", true), ("D4000000 0009", false),
        ] {
            let ram = run(&format!("{condition} 30000008 00FF 30000009 00EE"), 8);
            assert_eq!(ram[8..10], [if holds { 0xff } else { 8 }, 0xee], "{condition}");
        }
    }

    #[test]
    fn bad_codes_are_rejected() {
        for bad in ["", "800A1234", "800A1234 00", "800A1234 00XX", "D0001234 0001", "90001234 0001", "80201234 0001", "Lives"] {
            assert!(read_codes(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_file_keeps_every_line() {
        let text = "# from a magazine\n[x] 800A1234:0063 Infinite lives\n[ ] D00B0000:0001+800A1234:0063\n0102 12 typo\n";
        let list = Cheats::from_text(text);
        assert_eq!(list.to_text(), text);
        assert_eq!(list.codes(), [Code { kind: 0x80, addr: 0xa1234, value: 0x63 }]);
        assert_eq!(Cheats::from_text("\n800a1234 0063\tLives\r\n").to_text(), "[x] 800A1234:0063 Lives\n");
    }

    #[test]
    fn the_menu_switches_adds_and_removes() {
        let mut c = Cheats::default();
        assert_eq!(c.items(), ["Add a code..."]);
        assert_eq!(c.choose(0), Choice::Add);
        assert!(c.add_line("800A123").is_err());
        c.add_line("800A1234 0063  Always\n99").unwrap();
        c.add_line("300A1234:0001").unwrap();
        assert_eq!(c.items(), ["[x] Always 99", "[x] 300A1234:0001", "Add a code...", "Remove a code..."]);
        assert_eq!(c.choose(0), Choice::Changed);
        assert_eq!(c.codes(), [Code { kind: 0x30, addr: 0xa1234, value: 1 }]);
        assert_eq!(c.choose(3), Choice::Nothing);
        assert_eq!((c.title(), c.items().len()), ("Remove which?", 2));
        assert!(c.back() && !c.back());
        c.choose(3);
        assert_eq!(c.choose(1), Choice::Changed);
        assert_eq!(c.to_text(), "[ ] 800A1234:0063 Always 99\n");
    }
}
