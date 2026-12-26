//! A disc: tracks and sectors from a `.cue` with its `.bin` files, a lone
//! `.bin` or an `.iso`, and the ISO 9660 files on it.

use std::cell::RefCell;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const RAW: usize = 2352;
/// Sectors in a second, and those before sector 0: the lead-in's two seconds.
pub const PER_SECOND: u32 = 75;
pub const LEAD: u32 = 2 * PER_SECOND;

pub type Sector = [u8; RAW];

enum Source {
    File(RefCell<File>, u64),
    Memory(Vec<u8>),
}

impl Source {
    fn len(&self) -> u64 {
        match self {
            Self::File(_, len) => *len,
            Self::Memory(v) => v.len() as u64,
        }
    }

    /// Fill `out` from byte `at`; what is not there is left as it is.
    fn read(&self, at: u64, out: &mut [u8]) {
        match self {
            Self::File(f, len) => {
                let n = len.saturating_sub(at).min(out.len() as u64) as usize;
                let mut f = f.borrow_mut();
                if f.seek(SeekFrom::Start(at)).is_ok() {
                    let _ = f.read_exact(&mut out[..n]);
                }
            }
            Self::Memory(v) => {
                if let Some(from) = v.get(at as usize..) {
                    let n = from.len().min(out.len());
                    out[..n].copy_from_slice(&from[..n]);
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub number: u8,
    pub audio: bool,
    /// Where index 0 (the pause before it) and index 1 (the track) start.
    pub pause: u32,
    pub start: u32,
    /// The first sector after it.
    pub end: u32,
    source: usize,
    /// Where `from` is in its file, and the size of a sector there.
    offset: u64,
    from: u32,
    size: u64,
}

pub struct Disc {
    pub tracks: Vec<Track>,
    sources: Vec<Source>,
}

fn bcd(v: u32) -> u8 {
    (((v / 10) << 4) | (v % 10)) as u8
}

/// Minute, second and frame of a position counted from the lead-in, in BCD.
pub fn msf(absolute: u32) -> [u8; 3] {
    [bcd(absolute / 4500), bcd(absolute / 75 % 60), bcd(absolute % 75)]
}

fn parse_time(t: &str) -> Option<u32> {
    let mut p = t.split(':').map(|p| p.parse::<u32>().ok());
    Some(p.next()?? * 4500 + p.next()?? * 75 + p.next()??)
}

/// A file named in a cue sheet, whatever case the disk has it in.
fn beside(cue: &Path, name: &str) -> Option<PathBuf> {
    // Only the name counts: a sheet must not reach into other folders.
    let name = name.rsplit(['/', '\\']).next()?;
    let dir = cue.parent()?;
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let exact = dir.join(name);
    if exact.is_file() {
        return Some(exact);
    }
    let found = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path());
    found.into_iter().find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name)))
}

fn open(path: &Path) -> Result<Source, String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let len = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?.len();
    Ok(Source::File(RefCell::new(file), len))
}

impl Disc {
    pub fn open(path: &Path) -> Result<Self, String> {
        let kind = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if kind == "cue" {
            let text = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            return Self::from_cue(&String::from_utf8_lossy(&text), |name| {
                let file = beside(path, name).ok_or(format!("the cue sheet needs {name}, which is not next to it"))?;
                open(&file)
            });
        }
        let source = open(path)?;
        Self::single(source)
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self, String> {
        Self::single(Source::Memory(data))
    }

    fn single(source: Source) -> Result<Self, String> {
        let mut head = [0; 16];
        source.read(0, &mut head);
        let raw = head[..12] == SYNC;
        let size = if raw { RAW as u64 } else { 2048 };
        let count = (source.len() / size) as u32;
        if count < 17 {
            return Err("this is not a disc image: it is too short".into());
        }
        let track =
            Track { number: 1, audio: false, pause: 0, start: 0, end: count, source: 0, offset: 0, from: 0, size };
        Ok(Self { tracks: vec![track], sources: vec![source] })
    }

    fn from_cue(text: &str, mut open: impl FnMut(&str) -> Result<Source, String>) -> Result<Self, String> {
        let mut disc = Self { tracks: Vec::new(), sources: Vec::new() };
        // Where the current file starts on the disc, and pauses that no file has.
        let mut base = 0;
        let mut pause = None;
        let close = |disc: &mut Self, base: &mut u32| {
            // The last track of a file runs to its end.
            if let Some(t) = disc.tracks.last_mut() {
                let len = disc.sources[t.source].len();
                t.end = t.from + (len.saturating_sub(t.offset) / t.size) as u32;
                *base = t.end;
            }
        };
        for line in text.lines().map(str::trim) {
            let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let rest = rest.trim();
            match word.to_ascii_uppercase().as_str() {
                "FILE" => {
                    close(&mut disc, &mut base);
                    let name = match rest.strip_prefix('"') {
                        Some(r) => r.split('"').next().unwrap_or(r),
                        None => rest.rsplit_once(' ').map_or(rest, |(n, _)| n),
                    };
                    if !rest.to_ascii_uppercase().ends_with("BINARY") {
                        return Err(format!("the cue sheet names {name}, which is not a BINARY file"));
                    }
                    disc.sources.push(open(name)?);
                }
                "TRACK" => {
                    let source = disc.sources.len().checked_sub(1).ok_or("the cue sheet has a track before any file")?;
                    let mut p = rest.split_whitespace();
                    let number = p.next().and_then(|n| n.parse().ok()).filter(|n| (1..=99).contains(n));
                    let number = number.ok_or("the cue sheet has a track without a number")?;
                    let kind = p.next().unwrap_or("").to_ascii_uppercase();
                    let size = match kind.as_str() {
                        "AUDIO" | "MODE1/2352" | "MODE2/2352" => RAW as u64,
                        "MODE1/2048" => 2048,
                        _ => return Err(format!("the cue sheet has a track of an unknown kind, {kind}")),
                    };
                    let audio = kind == "AUDIO";
                    let (offset, from) = (0, base);
                    disc.tracks.push(Track { number, audio, pause: u32::MAX, start: 0, end: 0, source, offset, from, size });
                    pause = None;
                }
                "PREGAP" => pause = parse_time(rest),
                "INDEX" => {
                    let mut p = rest.split_whitespace();
                    let index = p.next().and_then(|n| n.parse::<u32>().ok()).ok_or("the cue sheet has a bad index")?;
                    let time = p.next().and_then(parse_time).ok_or("the cue sheet has a bad time")?;
                    let n = disc.tracks.len();
                    let t = disc.tracks.last_mut().ok_or("the cue sheet has an index before any track")?;
                    let first = t.pause == u32::MAX;
                    if first {
                        // Its place: `time` into its file, after what is there already.
                        if let Some(gap) = pause {
                            base += gap;
                        }
                        t.from = base + time;
                        t.offset = time as u64 * t.size;
                        t.pause = t.from - pause.unwrap_or(0);
                    }
                    if index == 1 {
                        t.start = base + time;
                    }
                    let (at, source) = (t.pause, t.source);
                    if first && n > 1 && disc.tracks[n - 2].source == source {
                        disc.tracks[n - 2].end = at;
                    }
                }
                _ => {}
            }
        }
        close(&mut disc, &mut base);
        if disc.tracks.is_empty() {
            return Err("the cue sheet has no tracks".into());
        }
        if disc.tracks.iter().any(|t| t.pause == u32::MAX || t.start < t.pause) {
            return Err("the cue sheet has a track without an index 01".into());
        }
        Ok(disc)
    }

    /// The first sector after the last track.
    pub fn end(&self) -> u32 {
        self.tracks.last().map_or(0, |t| t.end)
    }

    /// The track that sector `lba` is in, its pause included.
    pub fn track_at(&self, lba: u32) -> Option<&Track> {
        self.tracks.iter().rev().find(|t| lba >= t.pause).filter(|t| lba < t.end)
    }

    /// A whole sector. Outside the disc it is empty.
    pub fn read(&self, lba: u32) -> Sector {
        let mut out = [0; RAW];
        let Some(t) = self.track_at(lba) else { return out };
        if lba < t.from {
            return out;
        }
        let at = t.offset + (lba - t.from) as u64 * t.size;
        if t.size == RAW as u64 {
            self.sources[t.source].read(at, &mut out);
        } else {
            out[..12].copy_from_slice(&SYNC);
            out[12..15].copy_from_slice(&msf(lba + LEAD));
            out[15] = 2;
            out[16..24].copy_from_slice(&[0, 0, 8, 0, 0, 0, 8, 0]);
            self.sources[t.source].read(at, &mut out[24..24 + 2048]);
        }
        out
    }

    /// The 2048 bytes of data in a sector.
    pub fn data(&self, lba: u32) -> [u8; 2048] {
        let s = self.read(lba);
        let from = if s[15] == 1 { 16 } else { 24 };
        s[from..from + 2048].try_into().unwrap()
    }

    /// The letter of the disc's region, from the licence text in sector 4:
    /// `A`, `E` or `I`. `None` when it has none.
    pub fn region(&self) -> Option<char> {
        let text: Vec<u8> = self.data(4).into_iter().filter(|c| !c.is_ascii_whitespace()).collect();
        let has = |what: &[u8]| text.windows(what.len()).any(|w| w == what);
        if has(b"EntertainmentEuro") {
            Some('E')
        } else if has(b"EntertainmentAmer") || has(b"ofAmerica") {
            Some('A')
        } else if has(b"EntertainmentInc") {
            Some('I')
        } else {
            None
        }
    }

    // ---- ISO 9660 ------------------------------------------------------------

    /// What is in the folder at `lba`.
    pub fn folder(&self, lba: u32, size: u32) -> Vec<Entry> {
        let mut out = Vec::new();
        for n in 0..size.div_ceil(2048).min(256) {
            let data = self.data(lba + n);
            let mut at = 0;
            while at < 2048 && data[at] >= 34 && at + data[at] as usize <= 2048 {
                let r = &data[at..at + data[at] as usize];
                let word = |i: usize| u32::from_le_bytes(r[i..i + 4].try_into().unwrap());
                let name = &r[33..(33 + r[32] as usize).min(r.len())];
                if !matches!(name, [0] | [1]) {
                    out.push(Entry {
                        name: String::from_utf8_lossy(name).into_owned(),
                        folder: r[25] & 2 != 0,
                        lba: word(2),
                        size: word(10),
                    });
                }
                at += r.len();
            }
        }
        out
    }

    pub fn root(&self) -> Option<Entry> {
        let data = self.data(16);
        if &data[1..6] != b"CD001" {
            return None;
        }
        let word = |i: usize| u32::from_le_bytes(data[156 + i..][..4].try_into().unwrap());
        Some(Entry { name: String::new(), folder: true, lba: word(2), size: word(10) })
    }

    /// Find a file, as games name it: `\DIR\FILE.EXT;1`. Case and the
    /// version do not count.
    pub fn find(&self, path: &str) -> Option<Entry> {
        let mut here = self.root()?;
        let plain = |n: &str| n.split(';').next().unwrap_or(n).trim_end_matches('.').to_ascii_uppercase();
        for part in path.split(['\\', '/']).filter(|p| !p.is_empty()) {
            here = self.folder(here.lba, here.size).into_iter().find(|e| plain(&e.name) == plain(part))?;
        }
        Some(here)
    }

    pub fn file(&self, e: &Entry) -> Vec<u8> {
        let sectors = e.size.div_ceil(2048).min(self.end().saturating_sub(e.lba));
        let mut out: Vec<u8> = (0..sectors).flat_map(|i| self.data(e.lba + i)).collect();
        out.truncate(e.size as usize);
        out
    }

    /// The program the disc starts, from SYSTEM.CNF: its path without the
    /// device, and the settings for events, threads and the stack.
    pub fn boot(&self) -> Option<Boot> {
        let mut boot = Boot { path: "PSX.EXE;1".into(), argument: String::new(), events: 16, threads: 4, stack: 0x801f_ff00 };
        let Some(cnf) = self.find("SYSTEM.CNF") else {
            return self.find("PSX.EXE").map(|_| boot);
        };
        let text = self.file(&cnf);
        for line in String::from_utf8_lossy(&text).lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim();
            let hex = u32::from_str_radix(value.split_whitespace().next().unwrap_or(""), 16);
            match (key.trim().to_ascii_uppercase().as_str(), hex) {
                ("BOOT", _) => {
                    let mut words = value.splitn(2, char::is_whitespace);
                    let path = words.next().unwrap_or("");
                    boot.path = path.split_once(':').map_or(path, |(_, p)| p).to_string();
                    boot.argument = words.next().unwrap_or("").trim().to_string();
                }
                ("TCB", Ok(n)) if n > 0 => boot.threads = n.min(32),
                ("EVENT", Ok(n)) if n > 0 => boot.events = n.min(128),
                ("STACK", Ok(n)) if n != 0 => boot.stack = n,
                _ => {}
            }
        }
        Some(boot)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
    pub lba: u32,
    pub size: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Boot {
    pub path: String,
    pub argument: String,
    pub events: u32,
    pub threads: u32,
    pub stack: u32,
}

const SYNC: [u8; 12] = [0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0];

/// Make a small disc image with these files in its root, for tests.
pub fn image(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = vec![0u8; 20 * 2048];
    let licence = b"          Licensed  by          Sony Computer Entertainment Amer  ica ";
    out[4 * 2048..][..licence.len()].copy_from_slice(licence);
    let record = |name: &[u8], lba: u32, size: u32, flags: u8| {
        let mut r = vec![0u8; 33];
        r[2..6].copy_from_slice(&lba.to_le_bytes());
        r[6..10].copy_from_slice(&lba.to_be_bytes());
        r[10..14].copy_from_slice(&size.to_le_bytes());
        r[14..18].copy_from_slice(&size.to_be_bytes());
        r[25] = flags;
        r[28] = 1;
        r[32] = name.len() as u8;
        r.extend(name);
        r.resize(r.len().next_multiple_of(2), 0);
        r[0] = r.len() as u8;
        r
    };
    let mut folder = record(&[0], 18, 2048, 2);
    folder.extend(record(&[1], 18, 2048, 2));
    for (name, data) in files {
        folder.extend(record(name.as_bytes(), (out.len() / 2048) as u32, data.len() as u32, 0));
        out.extend(*data);
        out.resize(out.len().next_multiple_of(2048), 0);
    }
    out[16 * 2048] = 1;
    out[16 * 2048 + 1..][..5].copy_from_slice(b"CD001");
    out[16 * 2048 + 156..][..34].copy_from_slice(&record(&[0], 18, 2048, 2));
    out[17 * 2048] = 255;
    out[17 * 2048 + 1..][..5].copy_from_slice(b"CD001");
    out[18 * 2048..][..folder.len()].copy_from_slice(&folder);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(text: &str, sectors: &[u32]) -> Result<Disc, String> {
        let mut sizes = sectors.iter();
        let mut n = 0;
        Disc::from_cue(text, |_| {
            n += 1;
            Ok(Source::Memory(vec![n; *sizes.next().unwrap() as usize * RAW]))
        })
    }

    #[test]
    fn finds_and_reads_files() {
        let long: Vec<u8> = (0..5000).map(|i| i as u8).collect();
        let cnf = b"BOOT = cdrom:\\SLUS_000.01;1 hello\r\nTCB = 5\r\nEVENT = 20\r\nSTACK = 801FFFF0\r\n";
        let disc = Disc::from_bytes(image(&[("SYSTEM.CNF;1", cnf), ("SLUS_000.01;1", &long)])).unwrap();
        let e = disc.find("\\slus_000.01").unwrap();
        assert_eq!(disc.file(&e), long);
        let boot = disc.boot().unwrap();
        assert_eq!((boot.path.as_str(), boot.argument.as_str()), ("\\SLUS_000.01;1", "hello"));
        assert_eq!((boot.threads, boot.events, boot.stack), (5, 0x20, 0x801f_fff0));
        assert_eq!(disc.region(), Some('A'));
        assert!(disc.find("NO.EXE").is_none());
    }

    #[test]
    fn a_cue_with_one_file() {
        let d = cue(
            "FILE \"a b.bin\" BINARY\n TRACK 01 MODE2/2352\n  INDEX 01 00:00:00\n TRACK 02 AUDIO\n  INDEX 00 00:04:00\n  INDEX 01 00:06:00\n",
            &[1000],
        )
        .unwrap();
        let t: Vec<_> = d.tracks.iter().map(|t| (t.pause, t.start, t.end, t.audio)).collect();
        assert_eq!(t, [(0, 0, 300, false), (300, 450, 1000, true)]);
        assert_eq!(d.track_at(299).unwrap().number, 1);
        assert_eq!(d.track_at(300).unwrap().number, 2);
        assert!(d.track_at(1000).is_none());
        assert_eq!(d.read(999)[0], 1);
    }

    #[test]
    fn a_cue_with_a_file_for_each_track() {
        let d = cue(
            "FILE \"1.bin\" BINARY\nTRACK 01 MODE2/2352\nINDEX 01 00:00:00\nFILE \"2.bin\" BINARY\nTRACK 02 AUDIO\nINDEX 00 00:00:00\nINDEX 01 00:02:00\nFILE \"3.bin\" BINARY\nTRACK 03 AUDIO\nPREGAP 00:02:00\nINDEX 01 00:00:00\n",
            &[500, 400, 300],
        )
        .unwrap();
        let t: Vec<_> = d.tracks.iter().map(|t| (t.pause, t.start, t.end)).collect();
        assert_eq!(t, [(0, 0, 500), (500, 650, 900), (900, 1050, 1350)]);
        assert_eq!([d.read(499)[0], d.read(500)[0], d.read(1000)[0], d.read(1050)[0]], [1, 2, 0, 3]);
    }

    #[test]
    fn broken_sheets_are_refused() {
        for text in ["", "TRACK 01 AUDIO", "FILE \"a\" MP3", "FILE \"a\" BINARY\nTRACK 01 AUDIO"] {
            assert!(cue(text, &[100]).is_err(), "{text:?}");
        }
        assert!(Disc::from_bytes(vec![0; 100]).is_err());
    }

    #[test]
    fn times_are_bcd() {
        assert_eq!(msf(LEAD), [0, 2, 0]);
        assert_eq!(msf(74 * 4500 + 59 * 75 + 74), [0x74, 0x59, 0x74]);
    }
}
