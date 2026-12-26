//! What the app keeps in its private storage: the discs it was given, memory
//! cards, save states and a few settings.

use std::path::{Path, PathBuf};

use ezps::accel::SCALES;
use ezps::ui::config::{card_name, write_file};
use ezps::video::Filter;

/// The app's files directory and the layout under it.
#[derive(Clone, Debug)]
pub struct Store {
    pub root: PathBuf,
}

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Store { root }
    }

    /// Games copied in from the file picker.
    pub fn roms(&self) -> PathBuf {
        self.root.join("roms")
    }

    fn named(&self, dir: &str, rom: &Path, ext: &str) -> PathBuf {
        let name = rom.file_name().map_or_else(|| "game".into(), |s| s.to_string_lossy());
        self.root.join(dir).join(format!("{name}.{ext}"))
    }

    /// The memory card, one for all discs of a game.
    pub fn card(&self, rom: &Path) -> PathBuf {
        self.root.join("cards").join(card_name(rom))
    }

    /// The cheat codes.
    pub fn cheats(&self, rom: &Path) -> PathBuf {
        self.named("cheats", rom, "txt")
    }

    /// The save-state slot.
    pub fn state(&self, rom: &Path) -> PathBuf {
        self.named("states", rom, "state")
    }

    /// Where play stopped when the app last went to the background.
    pub fn resume(&self, rom: &Path) -> PathBuf {
        self.named("states", rom, "resume")
    }

    fn settings_path(&self) -> PathBuf {
        self.root.join("ezps.conf")
    }

    /// The games in the library, most recently played first. A `.bin` that a
    /// cue sheet lists is part of that game.
    pub fn library(&self) -> Vec<PathBuf> {
        let Ok(dir) = std::fs::read_dir(self.roms()) else { return Vec::new() };
        let files: Vec<PathBuf> = dir.flatten().map(|e| e.path()).collect();
        let is = |p: &Path, kinds: &[&str]| p.extension().is_some_and(|e| kinds.iter().any(|k| e.eq_ignore_ascii_case(k)));
        let sheets: String = files
            .iter()
            .filter(|p| is(p, &["cue"]))
            .filter_map(|p| std::fs::read(p).ok())
            .map(|t| String::from_utf8_lossy(&t).to_lowercase())
            .collect();
        let listed = |p: &Path| p.file_name().is_some_and(|n| sheets.contains(&n.to_string_lossy().to_lowercase()));
        let mut roms: Vec<(std::time::SystemTime, PathBuf)> = files
            .iter()
            .filter(|p| is(p, &["cue", "iso", "img", "exe", "psexe"]) || is(p, &["bin"]) && !listed(p))
            .map(|p| (std::fs::metadata(p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p.clone()))
            .collect();
        roms.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        roms.into_iter().map(|(_, p)| p).collect()
    }

    /// Delete a game's files, the tracks of its cue sheet included. Its card
    /// and states stay.
    pub fn remove(&self, rom: &Path) -> std::io::Result<()> {
        if rom.extension().is_some_and(|e| e.eq_ignore_ascii_case("cue")) {
            let sheet = String::from_utf8_lossy(&std::fs::read(rom)?).to_lowercase();
            for f in std::fs::read_dir(self.roms())?.flatten() {
                let name = f.file_name().to_string_lossy().to_lowercase();
                if name.ends_with(".bin") && sheet.contains(&format!("\"{name}\"")) {
                    std::fs::remove_file(f.path())?;
                }
            }
        }
        std::fs::remove_file(rom)
    }

    /// Mark `rom` as just played (library order).
    pub fn touch(&self, rom: &Path) {
        if let Ok(f) = std::fs::File::options().append(true).open(rom) {
            let _ = f.set_modified(std::time::SystemTime::now());
        }
    }

    pub fn load_settings(&self) -> Settings {
        std::fs::read_to_string(self.settings_path()).map(|s| Settings::parse(&s)).unwrap_or_default()
    }

    pub fn save_settings(&self, s: &Settings) -> std::io::Result<()> {
        write_file(&self.settings_path(), s.to_text().as_bytes())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The game last played, started again on launch.
    pub rom: Option<PathBuf>,
    pub filter: Filter,
    /// Draw on the graphics chip, this many times finer. 0 is off.
    pub accel: u32,
    pub sound: bool,
    /// The "How to play" card has been shown once.
    pub tips_seen: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { rom: None, filter: Filter::Nearest, accel: 0, sound: true, tips_seen: false }
    }
}

impl Settings {
    fn parse(text: &str) -> Self {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k.trim() {
                "rom" if !v.trim().is_empty() => s.rom = Some(PathBuf::from(v.trim())),
                "filter" => s.filter = Filter::from_name(v.trim()).unwrap_or(s.filter),
                "acceleration" => s.accel = v.trim().parse().ok().filter(|n| SCALES.contains(n)).unwrap_or(0),
                "sound" => s.sound = v.trim() != "0",
                "tips_seen" => s.tips_seen = v.trim() == "1",
                _ => {}
            }
        }
        s
    }

    fn to_text(&self) -> String {
        let rom = self.rom.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        format!(
            "rom={rom}\nfilter={}\nacceleration={}\nsound={}\ntips_seen={}\n",
            self.filter.name(),
            self.accel,
            u8::from(self.sound),
            u8::from(self.tips_seen)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_ignore_junk() {
        let s = Settings { rom: Some("/data/roms/game.cue".into()), filter: Filter::Crt, accel: 2, sound: false, tips_seen: true };
        assert_eq!(Settings::parse(&s.to_text()), s);
        assert_eq!(Settings::parse("filter=nonsense\nwhat\n"), Settings::default());
    }

    #[test]
    fn files_are_named_after_the_game() {
        let store = Store::new("/data".into());
        let rom = Path::new("/data/roms/Super Game (USA) (Disc 1).cue");
        assert_eq!(store.card(rom), Path::new("/data/cards/Super Game (USA).mcr"));
        assert_eq!(store.resume(rom), Path::new("/data/states/Super Game (USA) (Disc 1).cue.resume"));
    }

    #[test]
    fn the_library_shows_games_and_removes_all_their_files() {
        let root = std::env::temp_dir().join(format!("ezps-store-test-{}", std::process::id()));
        let store = Store::new(root.clone());
        std::fs::create_dir_all(store.roms()).unwrap();
        for (name, text) in [
            ("A.cue", "FILE \"A (Track 1).bin\" BINARY\nFILE \"a (track 2).bin\" BINARY"), ("A (Track 1).bin", ""),
            ("A (Track 2).bin", ""), ("B.bin", ""), ("notes.txt", ""),
        ] {
            std::fs::write(store.roms().join(name), text).unwrap();
        }
        let names = || {
            let mut n: Vec<_> = store.library().iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
            n.sort();
            n
        };
        assert_eq!(names(), ["A.cue", "B.bin"]);
        store.remove(&store.roms().join("A.cue")).unwrap();
        assert_eq!(names(), ["B.bin"]);
        assert_eq!(std::fs::read_dir(store.roms()).unwrap().count(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }
}
