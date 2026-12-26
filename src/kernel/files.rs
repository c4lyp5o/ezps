//! Files on the disc and on memory cards.

use super::*;

const FCB: u32 = 0x2c;
// Fields of a file's control block.
const STATUS: u32 = 0;
const PORT: u32 = 4;
const POSITION: u32 = 16;
const FLAGS: u32 = 20;
const ERROR: u32 = 24;
const DEVICE: u32 = 28;
const SIZE: u32 = 32;
const START: u32 = 36;

const NO_FILE: u32 = 2;
const BAD_HANDLE: u32 = 9;
const GENERAL: u32 = 0x10;
const EXISTS: u32 = 0x11;
const NO_DEVICE: u32 = 0x13;
const BAD_ARGUMENT: u32 = 0x16;
const NO_HANDLE: u32 = 0x18;
const NO_ROOM: u32 = 0x1c;

pub fn install(bus: &mut Bus) {
    let texts = DEVICES + 0x340;
    for (i, (name, flags, size, long)) in
        [("tty", 1, 1, "CONSOLE"), ("cdrom", 0x14, 0x800, "CD-ROM"), ("bu", 0x14, 0x80, "MEMORY CARD")]
            .into_iter()
            .enumerate()
    {
        let i = i as u32;
        let at = DEVICES + i * 0x50;
        bus.poke_bytes(texts + i * 32, format!("{name}\0").as_bytes());
        bus.poke_bytes(texts + i * 32 + 8, format!("{long}\0").as_bytes());
        for (k, v) in [texts + i * 32, flags, size, texts + i * 32 + 8].into_iter().enumerate() {
            bus.poke(at + k as u32 * 4, v);
        }
    }
    for fd in 0..16 {
        bus.poke(FILES + fd * FCB + 40, fd);
    }
    // The two that are always open print.
    for fd in 0..2 {
        bus.poke(FILES + fd * FCB, fd + 1);
        bus.poke(FILES + fd * FCB + FLAGS, 1);
        bus.poke(FILES + fd * FCB + DEVICE, DEVICES);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Device {
    Tty,
    Disc,
    /// A card, by its slot.
    Card(u32),
}

/// `bu00:NAME` as the device and the rest.
fn split(name: &[u8]) -> Option<(Device, &[u8])> {
    let colon = name.iter().position(|&c| c == b':')?;
    let (device, rest) = (&name[..colon], &name[colon + 1..]);
    let digits = device.iter().position(u8::is_ascii_digit).unwrap_or(device.len());
    let (device, port) = (device[..digits].to_ascii_lowercase(), &device[digits..]);
    match &device[..] {
        b"tty" => Some((Device::Tty, rest)),
        b"cdrom" => Some((Device::Disc, rest)),
        b"bu" => Some((Device::Card((port.first() == Some(&b'1')) as u32), rest)),
        _ => None,
    }
}

impl Bus {
    /// A path on the disc, from the folder the program is in.
    fn disc_path(&self, path: &[u8]) -> String {
        let path = String::from_utf8_lossy(path).into_owned();
        let folder = String::from_utf8_lossy(&self.text(Var::Folder.at())).into_owned();
        if path.starts_with(['\\', '/']) || folder.is_empty() { path } else { format!("{folder}\\{path}") }
    }

    fn disc_file(&self, path: &[u8]) -> Option<crate::disc::Entry> {
        self.cd.disc.as_ref()?.find(&self.disc_path(path)).filter(|e| !e.folder)
    }

    fn whole_file(&self, name: &[u8]) -> Option<Vec<u8>> {
        match split(name) {
            Some((Device::Disc, path)) => {
                let e = self.disc_file(path)?;
                Some(self.cd.disc.as_ref()?.file(&e))
            }
            _ => None,
        }
    }

    fn error(&mut self, why: u32) -> u32 {
        self.set_var(Var::Errno, why);
        NONE
    }

    fn file_error(&mut self, f: u32, why: u32) -> u32 {
        self.poke(f + ERROR, why);
        self.error(why)
    }

    /// The control block of an open file.
    fn file(&self, fd: u32) -> Option<u32> {
        let f = FILES + fd * FCB;
        (fd < 16 && self.peek(f) != 0).then_some(f)
    }

    fn open(&mut self, name: &[u8], mode: u32) -> u32 {
        let Some((device, path)) = split(name) else { return self.error(NO_DEVICE) };
        let Some(fd) = (2..16).find(|&fd| self.file(fd).is_none()) else { return self.error(NO_HANDLE) };
        let (start, size, flags, port, n) = match device {
            Device::Tty => (0, 0, 1, 0, 0),
            Device::Disc => {
                let Some(e) = self.disc_file(path) else { return self.error(NO_FILE) };
                (e.lba, e.size, 0x14, 0, 1)
            }
            Device::Card(slot) => {
                if !card::formatted(self, slot) {
                    return self.error(GENERAL);
                }
                let old = card::find(self, slot, path, 1, false);
                let f = if mode & 0x200 != 0 {
                    if old.is_some() {
                        return self.error(EXISTS);
                    }
                    let Some(f) = card::create(self, slot, path, mode >> 16) else { return self.error(NO_ROOM) };
                    f
                } else {
                    let Some(f) = old else { return self.error(NO_FILE) };
                    f
                };
                (f.block, f.size, 0x14, slot << 4, 2)
            }
        };
        let f = FILES + fd * FCB;
        for (field, v) in [
            (STATUS, mode.max(1)),
            (PORT, port),
            (POSITION, 0),
            (FLAGS, flags),
            (ERROR, 0),
            (DEVICE, DEVICES + n * 0x50),
            (SIZE, size),
            (START, start),
        ] {
            self.poke(f + field, v);
        }
        fd
    }

    /// Read or write. The answer, and how long it takes.
    fn transfer(&mut self, fd: u32, memory: u32, len: u32, write: bool) -> (u32, u64) {
        let Some(f) = self.file(fd) else { return (self.error(BAD_HANDLE), 0) };
        let device = (self.peek(f + DEVICE) - DEVICES) / 0x50;
        let (pos, size) = (self.peek(f + POSITION), self.peek(f + SIZE));
        let start = self.peek(f + START);
        match device {
            0 => {
                if write {
                    for i in 0..len.min(0x1_0000) {
                        self.print(self.peek8(memory + i));
                    }
                }
                (if write { len } else { 0 }, 0)
            }
            1 => {
                if write {
                    return (0, 0);
                }
                if pos >= size || len & 0x7ff != 0 && len > size {
                    return (self.file_error(f, BAD_ARGUMENT), 0);
                }
                // Whole sectors, and no further than the file's last one.
                let len = len.min((size - pos).next_multiple_of(2048));
                for i in 0..len.div_ceil(2048) {
                    let Some(disc) = &self.cd.disc else { break };
                    let data = disc.data(start + pos / 2048 + i);
                    let n = (len - i * 2048).min(2048) as usize;
                    self.poke_bytes(memory + i * 2048, &data[..n]);
                }
                self.poke(f + POSITION, pos + len);
                (len, reading_time(len))
            }
            _ => {
                let slot = self.peek(f + PORT) >> 4 & 1;
                if len & 0x7f != 0 || pos & 0x7f != 0 || pos >= size {
                    return (self.file_error(f, BAD_ARGUMENT), 0);
                }
                if !card::formatted(self, slot) {
                    return (self.file_error(f, GENERAL), 0);
                }
                let len = len.min(size - pos);
                card::transfer(self, slot, start, pos, len, memory, write);
                self.poke(f + POSITION, pos + len);
                if self.peek(f + STATUS) & 0x8000 != 0 {
                    card::finish_file(self, slot, fd, true);
                    return (0, 0);
                }
                (len, len as u64 / 128 * 60_000)
            }
        }
    }

    /// Describe a file the way `firstfile` does.
    fn put_dirent(&mut self, at: u32, name: &[u8], attribute: u32, size: u32, start: u32) {
        let mut text = [0; 20];
        let n = name.len().min(20);
        text[..n].copy_from_slice(&name[..n]);
        self.poke_bytes(at, &text);
        for (field, v) in [(20, attribute), (24, size), (28, 0), (32, start)] {
            self.poke(at + field, v);
        }
    }

    /// The next file that fits, for `firstfile` and `nextfile`.
    fn find_next(&mut self, entry: u32) -> u32 {
        let (slot, from) = (self.var(Var::FindSlot), self.var(Var::FindNext));
        let pattern = self.text(Var::Pattern.at());
        if slot < 2 {
            let deleted = self.var(Var::FindFlags) != 0;
            let Some(f) = card::find(self, slot, &pattern, from, deleted) else { return 0 };
            self.set_var(Var::FindNext, f.block + 1);
            self.put_dirent(entry, &f.name, if f.deleted { 0xa0 } else { 0x50 }, f.size, f.block * 64);
            return entry;
        }
        let path = self.disc_path(&pattern);
        let (folder, pattern) = path.rsplit_once('\\').unwrap_or(("", &path));
        let Some(disc) = &self.cd.disc else { return 0 };
        let Some(here) = disc.find(folder) else { return 0 };
        let fits = |name: &str| {
            let end = pattern.find('*').unwrap_or(pattern.len());
            pattern[..end].bytes().zip(name.bytes()).all(|(p, c)| p == b'?' || p.eq_ignore_ascii_case(&c))
                && name.len() >= end
        };
        let files = disc.folder(here.lba, here.size);
        let Some((i, e)) = files.into_iter().enumerate().skip(from as usize).find(|(_, e)| fits(&e.name)) else {
            return 0;
        };
        self.set_var(Var::FindNext, i as u32 + 1);
        self.put_dirent(entry, e.name.as_bytes(), 0, e.size, e.lba);
        entry
    }
}

pub fn call(bus: &mut Bus, cpu: &mut Cpu, n: u32) {
    let [a, b, c] = [0, 1, 2].map(|i| cpu.r[A0 + i]);
    let name = |bus: &Bus| bus.text(a);
    cpu.r[V0] = match n {
        0x00 => {
            let name = name(bus);
            let fd = bus.open(&name, b);
            if split(&name).is_some_and(|(d, _)| d == Device::Disc) {
                return bus.answer_later(cpu, fd, CLOCK / 10);
            }
            fd
        }
        0x01 => match bus.file(a) {
            None => bus.error(BAD_HANDLE),
            Some(f) => {
                let base = match c {
                    0 => 0,
                    1 => bus.peek(f + POSITION),
                    2 => bus.peek(f + SIZE),
                    _ => {
                        cpu.r[V0] = bus.file_error(f, BAD_ARGUMENT);
                        return;
                    }
                };
                bus.poke(f + POSITION, base.wrapping_add(b));
                base.wrapping_add(b)
            }
        },
        0x02 | 0x03 => {
            let (v, time) = bus.transfer(a, b, c, n == 3);
            if time > 0 {
                return bus.answer_later(cpu, v, time);
            }
            v
        }
        0x04 => match bus.file(a) {
            None => bus.error(BAD_HANDLE),
            Some(f) => {
                if a > 1 {
                    bus.poke(f, 0);
                }
                a
            }
        },
        0x05 => 0,
        0x06 => {
            bus.print_line("ezps: the program ended");
            return cpu.jump(ret(extra::EXIT));
        }
        0x07 => bus.file(a).map_or(0, |f| bus.peek(f + FLAGS) >> 1 & 1),
        0x08 => {
            let at = Var::Temp.at();
            match bus.transfer(a, at, 1, false).0 {
                1 => bus.peek8(at) as i8 as i32 as u32,
                _ => NONE,
            }
        }
        0x09 => {
            let at = Var::Temp.at();
            bus.poke8(at, a as u8);
            bus.transfer(b, at, 1, true).0
        }
        // LoadTest, Load, LoadExec.
        0x41 | 0x42 | 0x51 => {
            let mut path = name(bus);
            if !path.contains(&b':') {
                path.splice(..0, *b"cdrom:");
            }
            let Some(exe) = bus.whole_file(&path).filter(|f| f.starts_with(b"PS-X EXE") && f.len() >= 0x800) else {
                bus.error(NO_FILE);
                cpu.r[V0] = 0;
                return;
            };
            let head = if n == 0x51 { Var::Temp.at() } else { b };
            bus.poke_bytes(head, &exe[0x10..0x4c]);
            let size = if n == 0x41 { 2048 } else { exe.len() as u32 };
            if n != 0x41 {
                load_body(bus, &exe, head);
            }
            if n == 0x51 {
                let (base, offset) = (b, c);
                if base != 0 {
                    cpu.r[SP] = base.wrapping_add(offset);
                    cpu.r[FP] = cpu.r[SP];
                }
                cpu.r[GP] = bus.peek(head + 4);
                cpu.r[A0] = 1;
                cpu.r[A0 + 1] = 0;
                cpu.r[RA] = ret(extra::EXIT);
                cpu.sr |= 0x401;
                return cpu.jump(bus.peek(head));
            }
            return bus.answer_later(cpu, 1, reading_time(size));
        }
        0xa4 => {
            let name = name(bus);
            let path = split(&name).map_or(&name[..], |(_, p)| p);
            bus.disc_file(path).map_or(NONE, |e| e.lba)
        }
        // CdReadSector
        0xa5 => {
            read_sectors(bus, a, b, c);
            return bus.answer_later(cpu, a, reading_time(a.min(1024) * 2048));
        }
        0xa6 => {
            if bus.cd.disc.is_some() {
                2
            } else {
                0x10
            }
        }
        // The same without waiting. It is done before it returns.
        0x78 => {
            let [m, s, f] = [0, 1, 2].map(|i| bus.peek8(a + i)).map(|v| (v >> 4) as u32 * 10 + (v & 15) as u32);
            bus.set_var(Var::CdSector, (m * 60 + s) * 75 + f);
            deliver(bus, 0xf000_0003, 0x20);
            1
        }
        0x7c => {
            bus.poke8(a, if bus.cd.disc.is_some() { 2 } else { 0x10 });
            deliver(bus, 0xf000_0003, 0x20);
            1
        }
        0x7e => {
            let at = bus.var(Var::CdSector).saturating_sub(crate::disc::LEAD);
            read_sectors(bus, a, at, b);
            bus.set_var(Var::CdSector, at + a + crate::disc::LEAD);
            deliver(bus, 0xf000_0003, 0x20);
            1
        }
        0x81 => {
            deliver(bus, 0xf000_0003, 0x20);
            1
        }

        0x140 => {
            let name = name(bus);
            match split(&name) {
                Some((Device::Disc, path)) => {
                    let mut path = bus.disc_path(path).into_bytes();
                    path.truncate(63);
                    path.push(0);
                    bus.poke_bytes(Var::Folder.at(), &path);
                    1
                }
                _ => 0,
            }
        }
        0x141 => match split(&name(bus)) {
            Some((Device::Card(slot), _)) => card::format(bus, slot) as u32,
            _ => 0,
        },
        0x142 => {
            let name = name(bus);
            let Some((device, pattern)) = split(&name) else {
                cpu.r[V0] = 0;
                return;
            };
            // Nothing after the colon is everything.
            let mut pattern = if pattern.is_empty() { b"*".to_vec() } else { pattern.to_vec() };
            pattern.truncate(63);
            pattern.push(0);
            bus.poke_bytes(Var::Pattern.at(), &pattern);
            bus.set_var(Var::FindSlot, if let Device::Card(slot) = device { slot } else { 2 });
            bus.set_var(Var::FindNext, 0);
            bus.find_next(b)
        }
        0x143 => bus.find_next(a),
        0x144 => {
            let (from, to) = (name(bus), bus.text(b));
            match (split(&from), split(&to)) {
                (Some((Device::Card(x), old)), Some((Device::Card(y), new))) if x == y => {
                    match card::find(bus, x, old, 1, false) {
                        Some(f) if card::find(bus, x, new, 1, false).is_none() => {
                            card::rename(bus, x, &f, new);
                            1
                        }
                        Some(_) => {
                            bus.error(EXISTS);
                            0
                        }
                        None => {
                            bus.error(NO_FILE);
                            0
                        }
                    }
                }
                _ => 0,
            }
        }
        0x145 | 0x146 => match split(&name(bus)) {
            Some((Device::Card(slot), path)) => match card::find(bus, slot, path, 1, n == 0x146) {
                Some(f) => {
                    card::set_deleted(bus, slot, &f, n == 0x145);
                    1
                }
                None => {
                    bus.error(NO_FILE);
                    0
                }
            },
            _ => 0,
        },
        0x154 => bus.var(Var::Errno),
        0x155 => bus.file(a).map_or(NONE, |f| bus.peek(f + ERROR)),
        0x159 => split(&name(bus)).is_some() as u32,
        _ => 0,
    };
}

fn read_sectors(bus: &mut Bus, count: u32, from: u32, to: u32) {
    for i in 0..count.min(1024) {
        let Some(disc) = &bus.cd.disc else { return };
        let data = disc.data(from + i);
        bus.poke_bytes(to + i * 2048, &data);
    }
}
