//! The windowed front end: launcher, ROM browser, the running game with a
//! status bar, and the pause menu.
//!
//! [`App`] is everything but the window: keys, mouse and pad state go in, a
//! 640x480 surface comes out, so it is tested without a display. The game
//! fills it, whatever size its picture has. [`run`] owns the window, the
//! gamepads and the sound. At window scale 2 and up the surface is shown at
//! twice the size, with the game's pixels replaced by the picture filter's
//! output (see [`compose`]); minifb does the rest.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use minifb::{Key, KeyRepeat, MouseButton, MouseMode, Scale, Window, WindowOptions};
use super::audio::Sound;
use super::gamepad::Gamepads;
use super::pad::{self, PadState};
use super::{config::{self, Config}, draw::{self, color}, widgets::{Browser, Event, Menu, Pick, UiKey}};
use crate::accel;
use crate::cheat::{Cheats, Choice};
use crate::console::Console;
use crate::disc::Disc;
use crate::fb::Framebuffer;
use crate::pace::{NTSC_FPS, Pacer, next_speed, speed_label};
use crate::picture::{Fit, write_png};
use crate::rewind::Rewind;
use crate::sio::{self, button};
use crate::video::Filter;

const W: usize = 640;
const H: usize = 480;
/// Save slots per game.
const SLOTS: usize = 4;
/// How far menus darken the game behind them.
const DIM: u32 = 110;
/// How long a message stays up.
const MESSAGE_TIME: Duration = Duration::from_secs(5);
/// How often a changed memory card is written while playing.
const CARD_EVERY: Duration = Duration::from_secs(2);

fn human_age(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn cap_label(cap: u32) -> String {
    match cap {
        0 => "off".into(),
        60 => "60 (real time)".into(),
        n => format!("{n} ({:.1}x)", n as f64 / NTSC_FPS),
    }
}

/// The window's size at `scale`.
fn size_label(scale: u32) -> String {
    format!("Window size: {}x{}", W * scale as usize, H * scale as usize)
}

fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Files that hold a game.
const GAMES: [&str; 7] = ["cue", "bin", "iso", "img", "exe", "psexe", "ps-exe"];

/// The buttons of both players.
type Pads = [sio::Input; 2];

/// What a launcher item does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Launch { Browse, Recent(PathBuf), LoadState, Size, Filter, Accel, Controls, Quit }

/// What a pause-menu item does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pause { Resume, Reset, Save, Load, Screenshot, Status, Sound, Speed, Cap, Size, Filter, Accel, Sticks, Disc, Cheats, Controls, Launcher, Quit }

/// The pause menu, in order.
const PAUSE: [Pause; 18] = [
    Pause::Resume, Pause::Save, Pause::Load, Pause::Disc, Pause::Sticks, Pause::Cheats, Pause::Screenshot, Pause::Speed, Pause::Accel, Pause::Filter, Pause::Size,
    Pause::Sound, Pause::Status, Pause::Cap, Pause::Controls, Pause::Reset, Pause::Launcher, Pause::Quit,
];

enum Screen { Launcher, Browser { browser: Box<Browser>, disc: bool }, Running, Paused, Slots { save: bool }, Help, Cheats, TypeCheat(String) }

/// One thing the player did in a menu.
#[derive(Clone, Copy)]
enum Input { Key(UiKey), Mouse { x: i32, y: i32, clicked: bool } }

impl Input {
    fn menu(self, menu: &mut Menu) -> Event {
        match self {
            Input::Key(k) => menu.key(k),
            Input::Mouse { x, y, clicked } => menu.mouse(x, y, clicked),
        }
    }
    fn browser(self, browser: &mut Browser) -> Pick {
        match self {
            Input::Key(k) => browser.key(k),
            Input::Mouse { x, y, clicked } => browser.mouse(x, y, clicked),
        }
    }
}

struct App {
    screen: Screen,
    machine: Option<Console>,
    rom_path: Option<PathBuf>,
    launcher: Menu,
    launch: Vec<Launch>,
    pause: Menu,
    slots: Menu,
    cheats: Cheats,
    cheat_menu: Menu,
    /// Where the browser starts.
    directory: PathBuf,
    cfg: Config,
    /// Where settings, saves, states, screenshots and cheat lists go.
    home: PathBuf,
    message: String,
    message_at: Instant,
    quit: bool,
    rewind: Rewind,
    /// Reused sample buffer for the audio of the last [`App::emulate`].
    sample_buf: Vec<i16>,
    /// Holds emulation to the frame-rate cap times the speed.
    pacer: Pacer,
    /// Speed multiplier chosen with F or the pause menu: 1, 2, 4 or 8.
    boost: u32,
    /// Tab and R (or the triggers) on the last tick.
    fast: bool,
    rewinding: bool,
    rewind_tick: u32,
    /// Writes to the memory card when it was last kept, and when that was.
    card_writes: u64,
    card_at: Instant,
    /// The game's picture, fitted to the surface.
    fit: Fit,
    /// Frames per second for the status bar, and its count so far.
    rate: f64,
    rate_at: Instant,
    rate_frames: u64,
}
impl App {
    #[cfg(test)]
    fn new(home: PathBuf) -> Self {
        Self::with_config(home.clone(), Config::default(), home)
    }
    fn with_config(directory: PathBuf, cfg: Config, home: PathBuf) -> Self {
        let now = Instant::now();
        let mut app = Self {
            screen: Screen::Launcher, machine: None, rom_path: None,
            launcher: Menu::new("Start", Vec::new()), launch: Vec::new(),
            pause: Menu::new("Paused", Vec::new()),
            slots: Menu::new("Save state", Vec::new()),
            cheats: Cheats::default(), cheat_menu: Menu::new("Cheats", Vec::new()),
            directory, home, message: String::new(), message_at: now, quit: false,
            rewind: Rewind::new(), sample_buf: Vec::new(),
            pacer: Pacer::new(cfg.fps(NTSC_FPS)), boost: 1, fast: false, rewinding: false, rewind_tick: 0,
            card_writes: 0, card_at: now, fit: Fit::default(),
            rate: 0.0, rate_at: now, rate_frames: 0, cfg,
        };
        app.pause.min_width = draw::text_width("Window size: 2560x1920", 2);
        app.refresh_launcher();
        app.refresh_pause();
        app
    }
    fn say(&mut self, message: impl Into<String>) {
        self.message = message.into();
        self.message_at = Instant::now();
    }
    /// Rebuild the launcher: the last game, browse, the games before it, settings.
    fn refresh_launcher(&mut self) {
        let mut items = Vec::new();
        let mut recent = self.cfg.recent.iter();
        match recent.next() {
            Some(last) => {
                items.push((format!("Play {}", name_of(last)), Launch::Recent(last.clone())));
                items.push(("Browse for a game...".into(), Launch::Browse));
            }
            None => items.push(("Choose a game...".into(), Launch::Browse)),
        }
        items.extend(recent.map(|p| (format!("  {}", name_of(p)), Launch::Recent(p.clone()))));
        if !self.cfg.recent.is_empty() {
            items.push(("Load state...".into(), Launch::LoadState));
        }
        items.extend([
            (size_label(self.cfg.scale), Launch::Size),
            (format!("Filter: {}", self.cfg.filter.label()), Launch::Filter),
            (accel::label(self.cfg.accel), Launch::Accel),
            ("Controls".into(), Launch::Controls),
            ("Quit".into(), Launch::Quit),
        ]);
        let (labels, actions) = items.into_iter().unzip();
        self.launcher.set_items(labels);
        self.launch = actions;
    }
    fn refresh_pause(&mut self) {
        let labels = PAUSE.iter().map(|item| match item {
            Pause::Resume => "Resume".into(),
            Pause::Reset => "Reset game".into(),
            Pause::Save => "Save state...".into(),
            Pause::Load => "Load state...".into(),
            Pause::Screenshot => "Screenshot".into(),
            Pause::Status => format!("Status bar: {}", on_off(self.cfg.status)),
            Pause::Sound => format!("Sound: {}", on_off(self.cfg.sound)),
            Pause::Speed => format!("Speed: {}", speed_label(self.boost)),
            Pause::Cap => format!("FPS cap: {}", cap_label(self.cfg.fps_cap)),
            Pause::Size => size_label(self.cfg.scale),
            Pause::Filter => format!("Filter: {}", self.cfg.filter.label()),
            Pause::Accel => accel::label(self.cfg.accel),
            Pause::Sticks => format!("Analog sticks: {}", on_off(self.sticks())),
            Pause::Disc => "Change disc...".into(),
            Pause::Cheats => "Cheats...".into(),
            Pause::Controls => "Controls".into(),
            Pause::Launcher => "Return to launcher".into(),
            Pause::Quit => "Quit".into(),
        }).collect();
        self.pause.set_items(labels);
    }
    fn persist(&self) -> Result<(), String> {
        let path = self.home.join("ui.conf");
        self.cfg.save_to(&path).map_err(|e| format!("{}: {e}", path.display()))
    }
    /// A setting changed: save it and show it in the menus.
    fn changed(&mut self) {
        if let Err(e) = self.persist() {
            self.say(format!("Settings not saved: {e}"));
        }
        self.refresh_launcher();
        self.refresh_pause();
    }
    fn next_size(&mut self) {
        // 8 is accepted from the settings file, but no screen shows it.
        self.cfg.scale = match self.cfg.scale { 1 => 2, 2 => 4, _ => 1 };
        self.changed();
    }
    fn next_filter(&mut self) {
        self.cfg.filter = self.cfg.filter.next();
        self.changed();
    }
    fn next_accel(&mut self) {
        self.cfg.accel = accel::next(self.cfg.accel);
        self.say(accel::label(self.cfg.accel));
        self.accelerate();
        self.changed();
    }
    /// Let the graphics chip do the drawing, or not, as the settings say.
    fn accelerate(&mut self) {
        if let Some(m) = &mut self.machine
            && let Err(e) = m.accelerate(self.cfg.accel)
        {
            self.cfg.accel = 0;
            self.say(format!("No acceleration: {e}"));
        }
    }
    /// The first controller's sticks are on.
    fn sticks(&self) -> bool {
        self.machine.as_ref().is_some_and(|m| m.bus.sio.pads[0].analog)
    }
    fn toggle_sticks(&mut self) {
        let was = self.sticks();
        if let Some(m) = &mut self.machine {
            for pad in &mut m.bus.sio.pads { pad.toggle_analog(); }
        }
        let now = self.sticks();
        self.say(if was == now { "This game decides about the sticks".into() } else { format!("Analog sticks: {}", on_off(now)) });
        self.refresh_pause();
    }
    /// Run at `boost` times the frame-rate cap (no cap stays no cap).
    fn set_boost(&mut self, boost: u32) {
        self.boost = boost;
        let own = self.machine.as_ref().map_or(NTSC_FPS, Console::fps);
        self.pacer.set_fps(self.cfg.fps(own) * boost as f64);
        self.refresh_pause();
    }
    /// Start the game at `path`. On failure the one running goes on.
    fn load(&mut self, path: &Path) -> Result<(), String> {
        // A real BIOS, for those who put one there. The built-in kernel starts
        // games without.
        let bios = read_kept(&self.home.join("bios.bin"))?;
        let mut machine = Console::open(path, bios)?;
        self.leave_game()?;
        // A card or list that cannot be read must not be replaced by an empty one.
        let file = card_file(&self.home, path);
        let card = match read_kept(&file)? {
            Some(data) if data.len() != sio::CARD_SIZE => {
                return Err(format!("{}: this is not a memory card", file.display()));
            }
            data => data.unwrap_or_else(sio::Card::blank),
        };
        machine.bus.sio.cards[0].insert(card);
        // The console was on with this card in it: it is not a new one.
        machine.bus.sio.cards[0].seen();
        let list = read_kept(&file_for(&self.home, "cheats", path, ".cheats"))?.unwrap_or_default();
        self.cheats = Cheats::from_text(&String::from_utf8_lossy(&list));
        machine.set_cheats(self.cheats.codes());
        self.rewind.clear();
        self.card_writes = 0;
        self.machine = Some(machine);
        self.rom_path = Some(path.to_path_buf());
        // Every game starts at normal speed.
        self.set_boost(1);
        // Store absolute paths so the list and the browser still find them
        // if the next launch starts in another directory.
        let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        self.cfg.remember(&abs);
        if let Some(dir) = abs.parent().filter(|d| !d.as_os_str().is_empty()) {
            self.directory = dir.to_path_buf();
            self.cfg.last_dir = Some(dir.to_path_buf());
        }
        self.launcher.selected = 0;
        self.message.clear();
        self.accelerate();
        self.screen = Screen::Running;
        self.changed();
        Ok(())
    }
    /// Write the memory card if the game wrote to it since the last time.
    fn flush_card(&mut self) -> Result<(), String> {
        self.card_at = Instant::now();
        if let (Some(m), Some(path)) = (&self.machine, &self.rom_path) {
            let card = &m.bus.sio.cards[0];
            if card.writes != self.card_writes {
                write(&card_file(&self.home, path), &card.data)?;
                self.card_writes = card.writes;
            }
        }
        Ok(())
    }
    /// The game is about to end: write what it must keep.
    fn leave_game(&mut self) -> Result<(), String> {
        self.flush_card()
    }
    /// Put another disc of the same game in.
    fn change_disc(&mut self, path: &Path) -> Result<(), String> {
        let disc = Disc::open(path)?;
        if let Some(m) = &mut self.machine { m.change_disc(disc); }
        self.rewind.clear();
        self.say(format!("Disc: {}", name_of(path)));
        Ok(())
    }
    fn show_cheats(&mut self) {
        self.cheat_menu.title = self.cheats.title().into();
        self.cheat_menu.set_items(self.cheats.items());
        self.screen = Screen::Cheats;
    }
    /// The list changed: use it, keep it and show it.
    fn cheats_changed(&mut self) {
        self.message.clear(); // "Not a code" has been put right.
        if let (Some(m), Some(path)) = (&mut self.machine, &self.rom_path) {
            m.set_cheats(self.cheats.codes());
            if let Err(e) = write(&file_for(&self.home, "cheats", path, ".cheats"), self.cheats.to_text().as_bytes()) {
                self.say(format!("Cheats not saved: {e}"));
            }
        }
        self.show_cheats();
    }
    /// A letter typed while a new cheat is asked for.
    fn typed(&mut self, c: char) {
        if let Screen::TypeCheat(text) = &mut self.screen && text.len() < 60 { text.push(c); }
    }
    fn slot_path(&self, slot: usize) -> Option<PathBuf> {
        let path = self.rom_path.as_ref()?;
        Some(file_for(&self.home, "states", path, &format!("-slot{slot}.state")))
    }

    /// Fill the slot menu with each slot's age (or "empty") and show it.
    fn refresh_slots(&mut self, save: bool) {
        self.slots.title = if save { "Save state" } else { "Load state" }.into();
        let items = (1..=SLOTS)
            .map(|s| {
                match self.slot_path(s).and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok()) {
                    Some(t) => {
                        let age = t.elapsed().map(|d| d.as_secs()).unwrap_or(0);
                        format!("Slot {s}   saved {} ago", human_age(age))
                    }
                    None => format!("Slot {s}   (empty)"),
                }
            })
            .collect();
        self.slots.set_items(items);
        self.screen = Screen::Slots { save };
    }

    fn save_slot(&mut self, slot: usize) -> Result<(), String> {
        let path = self.slot_path(slot).ok_or("no game loaded")?;
        let m = self.machine.as_mut().ok_or("no game loaded")?;
        write(&path, &m.save_state())
    }

    fn load_slot(&mut self, slot: usize) -> Result<(), String> {
        let path = self.slot_path(slot).ok_or("no game loaded")?;
        let data = match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(format!("Slot {slot} is empty")),
            r => r.map_err(|e| format!("{}: {e}", path.display()))?,
        };
        let m = self.machine.as_mut().ok_or("no game loaded")?;
        m.load_state(&data)?;
        self.rewind.clear();
        Ok(())
    }

    /// Save or load a slot and say how it went; true when it worked.
    fn use_slot(&mut self, save: bool, slot: usize) -> bool {
        let r = if save { self.save_slot(slot) } else { self.load_slot(slot) };
        let ok = r.is_ok();
        self.say(match r {
            Ok(()) => format!("{} slot {slot}", if save { "Saved" } else { "Loaded" }),
            Err(e) => e,
        });
        ok
    }

    fn screenshot(&mut self) {
        let r = (|| {
            let m = self.machine.as_ref().ok_or("no game loaded")?;
            let rom = self.rom_path.as_ref().ok_or("no game loaded")?;
            // The first number not taken yet.
            let file = (0u64..)
                .map(|i| file_for(&self.home, "screens", rom, &format!("-{i}.png")))
                .find(|f| !f.exists())
                .ok_or("too many screenshots")?;
            std::fs::create_dir_all(self.home.join("screens")).map_err(|e| format!("screens: {e}"))?;
            let (pixels, w, h) = m.picture();
            // As it looks on a screen, 4 to 3.
            write_png(&file, Fit::default().run(Filter::Nearest, pixels, w, h, W, H), W)?;
            Ok::<_, String>(format!("Screenshot: {}", file.display()))
        })();
        self.say(r.unwrap_or_else(|e| format!("Screenshot failed: {e}")));
    }

    /// Start a game from the launcher; one that vanished or broke is dropped
    /// from the list.
    fn launch_recent(&mut self, path: &Path) -> bool {
        let Err(e) = self.load(path) else { return true };
        self.cfg.recent.retain(|r| r != path);
        self.changed();
        self.say(e);
        self.screen = Screen::Launcher;
        false
    }

    fn browse(&mut self, disc: bool) {
        let browser = Browser::new("Choose a game", &self.directory).only(if disc { &GAMES[..4] } else { &GAMES });
        self.screen = Screen::Browser { browser: Box::new(browser), disc };
    }

    fn key(&mut self, key: UiKey) {
        self.input(Input::Key(key));
    }

    fn input(&mut self, input: Input) {
        let screen = std::mem::replace(&mut self.screen, Screen::Launcher);
        match screen {
            Screen::Launcher => {
                if let Event::Activate(i) = input.menu(&mut self.launcher) {
                    match self.launch.get(i).cloned() {
                        Some(Launch::Browse) => {
                            self.browse(false);
                        }
                        Some(Launch::Recent(path)) => { self.launch_recent(&path); }
                        Some(Launch::LoadState) => {
                            if let Some(path) = self.cfg.recent.first().cloned() && self.launch_recent(&path) {
                                self.refresh_slots(false);
                            }
                        }
                        Some(Launch::Size) => self.next_size(),
                        Some(Launch::Filter) => self.next_filter(),
                        Some(Launch::Accel) => self.next_accel(),
                        Some(Launch::Controls) => self.screen = Screen::Help,
                        Some(Launch::Quit) | None => self.quit = true,
                    }
                }
            }
            Screen::Browser { mut browser, disc } => {
                let ev = input.browser(&mut browser);
                let dir = browser.dir.clone();
                // Navigating is remembered in memory as you go; it is written
                // when you leave the browser (or the window) so that a long
                // browse is one write, not one per key.
                self.directory = dir.clone();
                self.cfg.last_dir = Some(dir);
                match ev {
                    Pick::File(path) => {
                        let done = if disc { self.change_disc(&path) } else { self.load(&path) };
                        if done.is_ok() && disc { self.resume(); }
                        if let Err(e) = done {
                            self.say(e);
                            // Stay in the folder so another file can be picked.
                            self.screen = Screen::Browser { browser, disc };
                            if let Err(e) = self.persist() {
                                self.say(format!("Settings not saved: {e}"));
                            }
                        }
                    }
                    Pick::Cancel => {
                        if let Err(e) = self.persist() {
                            self.say(format!("Settings not saved: {e}"));
                        }
                        self.screen = if disc { Screen::Paused } else { Screen::Launcher };
                    }
                    Pick::None => self.screen = Screen::Browser { browser, disc },
                }
            }
            Screen::Running => {
                self.screen = Screen::Running;
                if let Input::Key(UiKey::Escape) = input {
                    self.pause.selected = 0;
                    // A game can switch the sticks itself.
                    self.refresh_pause();
                    self.screen = Screen::Paused;
                }
            }
            Screen::Paused => {
                self.screen = Screen::Paused;
                match input.menu(&mut self.pause) {
                    Event::Cancel => self.resume(),
                    Event::Activate(i) => if let Some(&item) = PAUSE.get(i) { self.pause_item(item) },
                    Event::None => {}
                }
            }
            Screen::Slots { save } => {
                match input.menu(&mut self.slots) {
                    Event::Activate(i) => {
                        if self.use_slot(save, i + 1) && !save { self.resume(); } else { self.refresh_slots(save); }
                    }
                    Event::Cancel => self.screen = Screen::Paused,
                    Event::None => self.screen = Screen::Slots { save },
                }
            }
            Screen::Cheats => {
                match input.menu(&mut self.cheat_menu) {
                    Event::Activate(i) => match self.cheats.choose(i) {
                        Choice::Changed => self.cheats_changed(),
                        Choice::Add => self.screen = Screen::TypeCheat(String::new()),
                        Choice::Nothing => self.show_cheats(),
                    },
                    Event::Cancel => if self.cheats.back() { self.show_cheats() } else { self.screen = Screen::Paused },
                    Event::None => self.screen = Screen::Cheats,
                }
            }
            Screen::TypeCheat(mut text) => match input {
                Input::Key(UiKey::Escape) => self.show_cheats(),
                Input::Key(UiKey::Enter) => {
                    match self.cheats.add_line(&text) {
                        Ok(()) => self.cheats_changed(),
                        Err(e) => { self.say(e); self.screen = Screen::TypeCheat(text); }
                    }
                }
                Input::Key(UiKey::Back) => { text.pop(); self.screen = Screen::TypeCheat(text); }
                _ => self.screen = Screen::TypeCheat(text),
            },
            Screen::Help => {
                let close = matches!(input, Input::Key(_) | Input::Mouse { clicked: true, .. });
                self.screen = match (close, self.machine.is_some()) {
                    (false, _) => Screen::Help,
                    (true, true) => Screen::Paused,
                    (true, false) => Screen::Launcher,
                };
            }
        }
    }

    fn resume(&mut self) {
        self.pacer.reset();
        self.screen = Screen::Running;
    }

    fn pause_item(&mut self, item: Pause) {
        match item {
            Pause::Resume => self.resume(),
            Pause::Reset => {
                self.rewind.clear();
                match self.machine.as_mut().map_or(Ok(()), Console::reset) {
                    Ok(()) => self.resume(),
                    Err(e) => self.say(e),
                }
            }
            Pause::Save => self.refresh_slots(true),
            Pause::Load => self.refresh_slots(false),
            Pause::Screenshot => self.screenshot(),
            Pause::Status => { self.cfg.status = !self.cfg.status; self.changed(); }
            Pause::Sound => { self.cfg.sound = !self.cfg.sound; self.changed(); }
            Pause::Speed => self.set_boost(next_speed(self.boost)),
            Pause::Cap => {
                self.cfg.fps_cap = self.cfg.next_fps_cap();
                self.set_boost(self.boost);
                self.changed();
            }
            Pause::Size => self.next_size(),
            Pause::Filter => self.next_filter(),
            Pause::Accel => self.next_accel(),
            Pause::Sticks => self.toggle_sticks(),
            Pause::Disc => self.browse(true),
            Pause::Cheats => { self.cheats.open(); self.cheat_menu.selected = 0; self.show_cheats(); }
            Pause::Controls => self.screen = Screen::Help,
            Pause::Launcher => match self.leave_game() {
                Ok(()) => {
                    self.rewind.clear();
                    self.machine = None;
                    self.rom_path = None;
                    self.screen = Screen::Launcher;
                }
                Err(e) => self.say(e),
            },
            Pause::Quit => match self.leave_game() { Ok(()) => self.quit = true, Err(e) => self.say(e) },
        }
    }

    /// A front-end key pressed while the game runs.
    fn hotkey(&mut self, key: Key) {
        match key {
            Key::Escape | Key::P => self.key(UiKey::Escape),
            Key::F5 => { self.use_slot(true, 1); }
            Key::F9 => { self.use_slot(false, 1); }
            Key::F12 => self.screenshot(),
            Key::F3 => self.toggle_sticks(),
            Key::F4 => self.next_accel(),
            Key::F2 => {
                self.next_filter();
                self.say(format!("Filter: {}", self.cfg.filter.label()));
            }
            Key::F => {
                self.set_boost(next_speed(self.boost));
                let sound = if self.boost > 1 { " (sound off)" } else { "" };
                self.say(format!("Speed: {}{sound}", speed_label(self.boost)));
            }
            _ => {}
        }
    }

    /// Run one picture with these buttons held.
    fn step(&mut self, pads: Pads) {
        let Some(m) = &mut self.machine else { return; };
        self.rewind.record(m);
        for (player, input) in pads.into_iter().enumerate() { m.set_input(player, input); }
        m.run_frame();
        m.drain_into(&mut self.sample_buf);
    }

    /// One window tick: the frames that are due, within `budget`. `fast` runs
    /// flat out for the whole budget; `rewind` goes back one frame, and wins
    /// when both are held. The sound is in [`App::samples`] afterwards.
    fn emulate(&mut self, pads: Pads, fast: bool, rewind: bool, budget: Duration) {
        self.sample_buf.clear();
        let fast = fast && !rewind;
        if (self.fast && !fast) || (self.rewinding && !rewind) {
            // The skipped time is neither owed nor owing.
            self.pacer.reset();
            self.rewind_tick = 0;
        }
        (self.fast, self.rewinding) = (fast, rewind);
        // Sped-up sound would only pile up behind the picture: make none.
        let audible = self.audible();
        if let Some(m) = &mut self.machine { m.set_capture(audible); }
        let started = Instant::now();
        let mut ran = 0;
        if rewind {
            // One snapshot every three ticks: twice as fast as it was played.
            self.rewind_tick = (self.rewind_tick + 1) % 3;
            if self.rewind_tick == 1 && let Some(m) = &mut self.machine { self.rewind.step_back(m); }
        } else {
            let due = if fast { u64::MAX } else { self.pacer.due() };
            while ran < due && (ran == 0 || started.elapsed() < budget) {
                self.step(pads);
                ran += 1;
            }
            if !fast { self.pacer.ran(ran); }
        }
        if !audible { self.sample_buf.clear(); }
        if self.card_at.elapsed() >= CARD_EVERY && let Err(e) = self.flush_card() {
            self.say(format!("Memory card not written: {e}"));
        }
        // A game can switch between the two video norms.
        let own = self.machine.as_ref().map_or(NTSC_FPS, Console::fps);
        let fps = self.cfg.fps(own) * self.boost as f64;
        if self.pacer.fps().is_some_and(|f| f != fps) { self.pacer.set_fps(fps); }
        self.rate_frames += ran;
        let elapsed = self.rate_at.elapsed().as_secs_f64();
        if elapsed >= 1.0 {
            self.rate = self.rate_frames as f64 / elapsed;
            self.rate_at = Instant::now();
            self.rate_frames = 0;
        }
    }

    /// The game is at its own speed, and sound is wanted.
    fn audible(&self) -> bool {
        self.cfg.sound && !self.fast && !self.rewinding && self.boost == 1
    }

    /// The sound of the last [`App::emulate`] call (interleaved left, right).
    fn samples(&self) -> &[i16] {
        &self.sample_buf
    }

    /// The game is on the screen: `Some(dimmed)`.
    fn shows_game(&self) -> Option<bool> {
        self.machine.as_ref()?;
        match self.screen {
            Screen::Running => Some(false),
            Screen::Paused | Screen::Slots { .. } | Screen::Help | Screen::Cheats | Screen::TypeCheat(_) => Some(true),
            Screen::Launcher | Screen::Browser { .. } => None,
        }
    }

    fn draw(&mut self, fb: &mut Framebuffer) {
        let game = self.shows_game();
        fb.clear(color::BG);
        if let (Some(_), Some(m)) = (game, &mut self.machine) {
            m.fetch();
            let (pixels, w, h) = m.picture();
            fb.pixels_mut().copy_from_slice(self.fit.run(Filter::Nearest, pixels, w, h, W, H));
        }
        if game == Some(true) {
            draw::shade(fb, 0, 0, W, H, color::BG, DIM);
        }
        match &mut self.screen {
            Screen::Launcher => self.draw_launcher(fb),
            Screen::Browser { browser, .. } => browser.draw(fb, 2),
            Screen::Paused => self.pause.draw(fb, PAUSE.len(), 2, true),
            Screen::Slots { .. } => self.slots.draw(fb, SLOTS, 2, true),
            Screen::Cheats => self.cheat_menu.draw(fb, 14, 2, true),
            Screen::TypeCheat(text) => draw_typing(fb, text),
            Screen::Help => draw_help(fb),
            Screen::Running => if self.cfg.status { self.draw_status(fb) },
        }
        if !self.message.is_empty() && self.message_at.elapsed() < MESSAGE_TIME {
            let msg = draw::ellipsize(&self.message, W - 24, 1);
            let w = draw::text_width(&msg, 1) + 16;
            let x = ((W - w) / 2) as i32;
            draw::panel(fb, x, 8, w, draw::line_height(1) + 8, true);
            draw::text(fb, x + 8, 13, &msg, color::WARN, 1);
        }
    }

    fn draw_launcher(&mut self, fb: &mut Framebuffer) {
        let centred = |fb: &mut Framebuffer, y: i32, text: &str, rgb, scale| {
            let x = (W as i32 - draw::text_width(text, scale) as i32) / 2;
            draw::text(fb, x, y, text, rgb, scale);
        };
        centred(fb, 34, "ezps", color::ACCENT, 6);
        centred(fb, 88, "a PlayStation emulator, written from scratch", color::DIM, 1);
        self.launcher.draw(fb, 10, 2, false);
        if self.cfg.recent.is_empty() {
            centred(fb, H as i32 - 36, "New here? Choose a game's .cue file. Controls lists every key.", color::TEXT, 1);
        }
        centred(fb, H as i32 - 20, "Up/Down select   Enter choose   mouse works too", color::DIM, 1);
    }

    fn draw_status(&self, fb: &mut Framebuffer) {
        let Some(m) = &self.machine else { return };
        let line = draw::line_height(1);
        let y = (H - line - 2) as i32;
        draw::shade(fb, 0, y - 2, W, line + 4, color::BG, 200);
        let mode = if self.rewinding {
            format!("<< rewind, {:.0} s left", self.rewind.seconds(m.fps()))
        } else if self.fast {
            ">> fast-forward".into()
        } else if self.boost > 1 {
            format!(">> speed x{}", self.boost)
        } else {
            format!("cap {}", cap_label(self.cfg.fps_cap))
        };
        let text = format!("{} frames   {:.1} fps   {mode}   Esc: menu", m.frames, self.rate);
        draw::text(fb, 6, y, &text, color::TEXT, 1);
    }

    /// "Game - ezps 1.0.0" while one is loaded.
    fn title(&self) -> String {
        let app = format!("ezps {}", env!("CARGO_PKG_VERSION"));
        match self.rom_path.as_ref().and_then(|p| p.file_stem()) {
            Some(game) => format!("{} - {app}", game.to_string_lossy()),
            None => app,
        }
    }
}

/// The line being typed, and what to type.
fn draw_typing(fb: &mut Framebuffer, text: &str) {
    // Keep the end in sight: that is where the next letter goes.
    let from = text.len().saturating_sub(34);
    let lines = [
        format!("{}_", &text[from..]), String::new(),
        "Type a code, then a name if you like:".into(),
        "800A1234 0063 Infinite lives".into(), String::new(),
        "Enter: add    Esc: cancel".into(),
    ];
    let mut menu = Menu::new("Add a code", lines.to_vec());
    menu.highlight = false;
    menu.min_width = draw::text_width("Type a code, then a name if you like:", 2);
    menu.draw(fb, 6, 2, true);
}

fn draw_help(fb: &mut Framebuffer) {
    let lines: Vec<String> = pad::KEYS.iter().map(|&(_, label)| label)
        .chain([""])
        .chain(pad::HOTKEYS.iter().copied())
        .map(String::from)
        .collect();
    let rows = lines.len();
    let mut menu = Menu::new("Controls (any key closes)", lines);
    menu.highlight = false;
    menu.draw(fb, rows, 2, true);
}

/// Build the window image, `r` times the size of the UI surface `fb`
/// (640x480). Each surface pixel becomes an `r`x`r` block, except where it
/// still shows the game exactly as [`App::draw`] put it there (darkened when
/// `dim`): there the block comes from `hi`, the game picture filtered to the
/// window's size. Menus, text and the status bar keep their crisp pixels.
fn compose(fb: &[u32], game: Option<(&[u32], bool)>, hi: &[u32], r: usize, out: &mut Vec<u32>) {
    let ow = W * r;
    out.resize(ow * H * r, 0);
    // Every pixel enlarged as it is.
    for (line, block) in fb.as_chunks::<W>().0.iter().zip(out.chunks_exact_mut(ow * r)) {
        let (first, rest) = block.split_at_mut(ow);
        for (&p, cells) in line.iter().zip(first.chunks_exact_mut(r)) {
            cells.fill(p);
        }
        for row in rest.chunks_exact_mut(ow) {
            row.copy_from_slice(first);
        }
    }
    let Some((game, dim)) = game else { return };
    let mix = |p: u32| if dim { draw::mix(p, color::BG, DIM) } else { p };
    for (i, (row, new)) in out.chunks_exact_mut(ow).zip(hi.chunks_exact(ow)).enumerate() {
        let shown = fb[i / r * W..][..W].iter().zip(&game[i / r * W..][..W]);
        for ((&shown, &game), (cells, new)) in shown.zip(row.chunks_exact_mut(r).zip(new.chunks_exact(r))) {
            if shown == mix(game) {
                for (c, &p) in cells.iter_mut().zip(new) { *c = mix(p); }
            }
        }
    }
}

/// The file of one kind kept for the game at `rom`, named after it: its whole
/// file name.
fn file_for(home: &Path, dir: &str, rom: &Path, suffix: &str) -> PathBuf {
    let mut name = rom.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    home.join(dir).join(name)
}
/// The memory card of the game at `path`. All discs of one game share it.
fn card_file(home: &Path, path: &Path) -> PathBuf {
    home.join("cards").join(config::card_name(path))
}
/// Read a file, `None` when there is none.
fn read_kept(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}
fn write(path: &Path, data: &[u8]) -> Result<(), String> {
    config::write_file(path, data).map_err(|e| format!("{}: {e}", path.display()))
}
fn ui_key(key: Key) -> Option<UiKey> { Some(match key {
    Key::Up => UiKey::Up, Key::Down => UiKey::Down, Key::PageUp => UiKey::PageUp,
    Key::PageDown => UiKey::PageDown, Key::Home => UiKey::Home, Key::End => UiKey::End,
    Key::Enter | Key::NumPadEnter => UiKey::Enter, Key::Backspace => UiKey::Back,
    Key::Escape => UiKey::Escape, _ => return None,
}) }

/// The letter on a key, for typing a cheat.
fn letter(key: Key, shift: bool) -> Option<char> {
    match key {
        Key::Space => return Some(' '),
        Key::Minus | Key::NumPadMinus => return Some('-'),
        Key::Equal | Key::NumPadPlus => return Some('+'),
        Key::Semicolon => return Some(':'),
        _ => {}
    }
    // Their names: "A", "Key0", "NumPad0".
    let name = format!("{key:?}");
    let name = name.trim_start_matches("NumPad").trim_start_matches("Key");
    let c = name.chars().next().filter(|c| name.len() == 1 && c.is_ascii_alphanumeric())?;
    Some(if shift { c } else { c.to_ascii_lowercase() })
}

/// The buttons held on the keyboard.
fn keyboard(win: &Window) -> u16 {
    [
        (Key::Z, button::CROSS), (Key::X, button::CIRCLE), (Key::A, button::SQUARE), (Key::S, button::TRIANGLE),
        (Key::Q, button::L1), (Key::W, button::R1), (Key::Key1, button::L2), (Key::Key2, button::R2),
        (Key::Enter, button::START), (Key::RightShift, button::SELECT), (Key::Backspace, button::SELECT),
        (Key::Up, button::UP), (Key::Down, button::DOWN), (Key::Left, button::LEFT), (Key::Right, button::RIGHT),
    ].iter().filter(|(k, _)| win.is_key_down(*k)).fold(0, |pad, (_, bit)| pad | bit)
}

/// How many window pixels each surface pixel gets before minifb's own
/// scaling: 1 at window scale 1, else 2 (the game drawn at 4x, enough for
/// the filters).
fn render_factor(scale: u32) -> usize {
    scale.clamp(1, 2) as usize
}

fn open_window(scale: u32, title: &str) -> Result<Window, String> {
    let r = render_factor(scale);
    let scale = match scale as usize / r { 2 => Scale::X2, 4 => Scale::X4, _ => Scale::X1 };
    let options = WindowOptions { resize: true, scale, ..WindowOptions::default() };
    let mut win = Window::new(title, W * r, H * r, options).map_err(|e| format!("cannot open window: {e}"))?;
    win.set_target_fps(60);
    Ok(win)
}

/// The mouse, turned into menu input: moving selects, a click chooses.
#[derive(Default)]
struct Mouse { down: bool, last: Option<(i32, i32)> }

impl Mouse {
    fn poll(&mut self, win: &Window, r: usize) -> Option<Input> {
        let down = win.get_mouse_down(MouseButton::Left);
        let clicked = down && !self.down;
        self.down = down;
        let (x, y) = win.get_mouse_pos(MouseMode::Discard).map(|(x, y)| ((x / r as f32) as i32, (y / r as f32) as i32))?;
        // A pointer that just lies there must not fight the keyboard.
        let moved = self.last.is_some_and(|last| last != (x, y));
        self.last = Some((x, y));
        (moved || clicked).then_some(Input::Mouse { x, y, clicked })
    }
}

/// Show the surface, through the picture filter where it shows the game.
#[derive(Default)]
struct Presenter { surface: Fit, screen: Fit, out: Vec<u32> }

impl Presenter {
    fn image<'a>(&'a mut self, app: &App, fb: &'a Framebuffer, r: usize) -> &'a [u32] {
        let game = app.shows_game().zip(app.machine.as_ref());
        let filter = app.cfg.filter;
        if r == 1 && (filter == Filter::Nearest || game.is_none()) {
            return fb.as_u32_slice();
        }
        let (game, hi) = match game {
            Some((dim, m)) => {
                let (pixels, w, h) = m.picture();
                let game = self.surface.run(Filter::Nearest, pixels, w, h, W, H);
                (Some((game, dim)), self.screen.run(filter, pixels, w, h, W * r, H * r))
            }
            None => (None, &[][..]),
        };
        compose(fb.as_u32_slice(), game, hi, r, &mut self.out);
        &self.out
    }
}

/// Run the launcher, optionally starting a game directly.
/// Settings come from `ui.conf` in [`config::dir`]; with no usable last
/// directory the browser starts in the current directory.
pub fn run(rom: Option<&Path>) -> Result<(), String> {
    let cfg = Config::load();
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let directory = cfg.last_dir.clone().filter(|d| d.is_dir()).unwrap_or(cwd);
    let mut app = App::with_config(directory, cfg, config::dir());
    if !app.cfg.read_ok() {
        app.say("Settings file unreadable; changes will not be saved");
    }
    if let Some(path) = rom {
        // A bad file is an error, not a reason to start the launcher.
        app.load(path)?;
    }
    let result = window_loop(&mut app);
    // The directory last browsed is written here too, in case the window
    // closed while the browser was open.
    let _ = app.persist();
    app.leave_game()?;
    result
}

fn window_loop(app: &mut App) -> Result<(), String> {
    let (mut scale, mut title) = (app.cfg.scale, app.title());
    let mut win = open_window(scale, &title)?;
    let mut fb = Framebuffer::new(W, H);
    let mut presenter = Presenter::default();
    let mut pads = Gamepads::new();
    let mut held = PadState::default().menu();
    let mut mouse = Mouse::default();
    let mut sound: Option<Sound> = None;
    let mut sound_wanted = false;
    let mut was_audible = false;
    while win.is_open() && !app.quit {
        if app.cfg.scale != scale {
            scale = app.cfg.scale;
            win = open_window(scale, &title)?;
            mouse = Mouse::default();
        }
        if app.title() != title {
            title = app.title();
            win.set_title(&title);
        }
        if app.cfg.sound != sound_wanted {
            sound_wanted = app.cfg.sound;
            sound = None;
            if sound_wanted {
                match Sound::open() {
                    Ok(s) => sound = Some(s),
                    Err(e) => app.say(format!("No sound: {e}")),
                }
            }
        }

        let states = pads.poll();
        // Any pad works the menus.
        let now = super::pad::PadButtons(states.iter().fold(0, |b, p| b | p.menu().0));
        let before = std::mem::replace(&mut held, now);
        let pointer = mouse.poll(&win, render_factor(scale));
        let once = |key| win.is_key_pressed(key, KeyRepeat::No);
        if matches!(app.screen, Screen::Running) {
            for key in [Key::F5, Key::F9, Key::F12, Key::F2, Key::F3, Key::F4, Key::F, Key::Escape, Key::P] {
                if once(key) && matches!(app.screen, Screen::Running) { app.hotkey(key); }
            }
            if held.menu_combo(before) && matches!(app.screen, Screen::Running) { app.key(UiKey::Escape); }
        } else {
            // Escape does not repeat: held, it would open and close menus.
            let keys = win.get_keys_pressed(KeyRepeat::Yes).into_iter().filter(|&k| k != Key::Escape || once(k));
            let shift = win.is_key_down(Key::LeftShift) || win.is_key_down(Key::RightShift);
            for key in keys.filter(|&k| match letter(k, shift) {
                Some(c) => { app.typed(c); false }
                None => true,
            }).collect::<Vec<_>>().into_iter().filter_map(ui_key).chain(held.menu_keys(before)) {
                if !matches!(app.screen, Screen::Running) { app.key(key); }
            }
            if let Some(input) = pointer && !matches!(app.screen, Screen::Running) { app.input(input); }
        }

        let running = matches!(app.screen, Screen::Running);
        if running {
            let analog = |player: usize| app.machine.as_ref().is_some_and(|m| m.bus.sio.pads[player].analog);
            let mut inputs: Pads = std::array::from_fn(|i| states.get(i).map_or_else(Default::default, |p| p.input(analog(i))));
            inputs[0].buttons |= keyboard(&win);
            // The second controller is there once there is a second pad.
            if states.len() > 1 && let Some(m) = &mut app.machine { m.bus.sio.pads[1].plugged = true; }
            let fast = win.is_key_down(Key::Tab);
            let rewind = win.is_key_down(Key::R);
            app.emulate(inputs, fast, rewind, Duration::from_millis(16));
        }
        if let Some(s) = &sound {
            let audible = running && app.audible();
            if audible { s.feed(app.samples()); } else if was_audible { s.stop(); }
            was_audible = audible;
            if let Some(e) = s.trouble() { app.say(e); }
        }
        app.draw(&mut fb);
        let r = render_factor(scale);
        win.update_with_buffer(presenter.image(app, &fb, r), W * r, H * r)
            .map_err(|e| format!("window update failed: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::sample_exe;

    const NONE: Pads = [sio::Input { buttons: 0, sticks: [128; 4] }; 2];

    /// Choose a launcher or pause-menu item, wherever it is.
    fn launch(app: &mut App, item: Launch) {
        app.launcher.selected = app.launch.iter().position(|l| *l == item).unwrap();
        app.key(UiKey::Enter);
    }
    fn choose(app: &mut App, item: Pause) {
        assert!(matches!(app.screen, Screen::Paused));
        app.pause.selected = PAUSE.iter().position(|p| *p == item).unwrap();
        app.key(UiKey::Enter);
    }
    /// One picture, whatever the clock says.
    fn frame(app: &mut App) {
        app.sample_buf.clear();
        app.step(NONE);
    }
    /// A folder with a game in it, gone at the end.
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) { std::fs::remove_dir_all(&self.0).ok(); }
    }
    fn fixture(name: &str) -> (Fixture, PathBuf, App) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("ezps-app-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, crate::disc::image(&[("PSX.EXE;1", &sample_exe())])).unwrap();
        let app = App::new(dir.clone());
        (Fixture(dir), path, app)
    }
    fn game(app: &mut App) -> &mut Console { app.machine.as_mut().unwrap() }

    #[test] fn launcher_browse_cancel_and_quit() {
        let mut app = App::new(std::env::temp_dir());
        app.key(UiKey::Enter); assert!(matches!(app.screen, Screen::Browser { disc: false, .. }));
        app.key(UiKey::Escape); assert!(matches!(app.screen, Screen::Launcher));
        launch(&mut app, Launch::Quit); assert!(app.quit);
    }
    #[test] fn failed_load_keeps_the_screen_and_machine() {
        let mut app = App::new(std::env::temp_dir());
        assert!(app.load(Path::new("/definitely-not-an-ezps-disc")).is_err());
        assert!(matches!(app.screen, Screen::Launcher)); assert!(app.machine.is_none());
    }
    #[test] fn pause_resume_reset_and_return_to_launcher() {
        let (_dir, path, mut app) = fixture("game.bin");
        app.load(&path).unwrap();
        assert!(matches!(app.screen, Screen::Running));
        frame(&mut app);
        app.key(UiKey::Escape); assert!(matches!(app.screen, Screen::Paused));
        app.key(UiKey::Escape); assert!(matches!(app.screen, Screen::Running));
        app.key(UiKey::Escape); choose(&mut app, Pause::Reset);
        assert!(matches!(app.screen, Screen::Running));
        assert_eq!((game(&mut app).frames, app.rewind.len()), (0, 0));
        app.key(UiKey::Escape); choose(&mut app, Pause::Launcher);
        assert!(matches!(app.screen, Screen::Launcher) && app.machine.is_none());
        launch(&mut app, Launch::Recent(path));
        assert!(matches!(app.screen, Screen::Running));
    }
    #[test] fn the_memory_card_is_kept_and_shared_by_the_discs_of_a_game() {
        let (dir, path, mut app) = fixture("Game (USA) (Disc 1).bin");
        let file = dir.0.join("cards/Game (USA).mcr");
        app.load(&path).unwrap();
        app.card_at = Instant::now().checked_sub(CARD_EVERY).unwrap();
        app.emulate(NONE, false, false, Duration::ZERO);
        assert!(!file.exists(), "nothing was saved yet");
        game(&mut app).bus.sio.cards[0].write_sector(100, &[7; 128]);
        app.emulate(NONE, false, false, Duration::ZERO);
        assert!(!file.exists(), "not on every tick");
        app.card_at = Instant::now().checked_sub(CARD_EVERY).unwrap();
        app.emulate(NONE, false, false, Duration::ZERO);
        assert_eq!(std::fs::read(&file).unwrap()[12800], 7);
        // The other disc finds it.
        let two = dir.0.join("Game (USA) (Disc 2).bin");
        std::fs::copy(&path, &two).unwrap();
        app.load(&two).unwrap();
        assert_eq!(game(&mut app).bus.sio.cards[0].data[12800], 7);
        // A file that is no card is an error, and stays as it is.
        std::fs::write(&file, [1, 2, 3]).unwrap();
        assert!(app.load(&path).unwrap_err().contains("not a memory card"));
        assert_eq!(std::fs::read(&file).unwrap(), [1, 2, 3]);
    }
    #[test] fn another_disc_goes_in_from_the_menu() {
        let (dir, path, mut app) = fixture("a.bin");
        std::fs::copy(&path, dir.0.join("b.bin")).unwrap();
        app.load(&path).unwrap();
        app.key(UiKey::Escape); choose(&mut app, Pause::Disc);
        app.key(UiKey::Escape); assert!(matches!(app.screen, Screen::Paused), "back to the menu");
        choose(&mut app, Pause::Disc);
        app.key(UiKey::End); app.key(UiKey::Enter);
        assert!(matches!(app.screen, Screen::Running), "{}", app.message);
        assert_eq!(app.message, "Disc: b.bin");
        assert_eq!(app.rom_path.as_ref().unwrap(), &path, "the game keeps its files");
    }
    #[test] fn cheats_are_typed_used_and_kept_for_their_game() {
        let (_dir, path, mut app) = fixture("game.bin");
        app.load(&path).unwrap();
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Cheats);
        app.key(UiKey::Enter); // the only item adds one
        "80021000 00".chars().for_each(|c| app.typed(c));
        app.key(UiKey::Enter);
        assert!(app.message.contains("Not a code") && matches!(&app.screen, Screen::TypeCheat(t) if t == "80021000 00"));
        "63 all of it".chars().for_each(|c| app.typed(c));
        app.key(UiKey::Back);
        app.key(UiKey::Enter);
        assert_eq!(app.cheat_menu.items[0], "[x] all of i");
        frame(&mut app);
        assert_eq!(game(&mut app).bus.peek(0x8002_1000), 0x63);
        app.draw(&mut Framebuffer::new(W, H));
        // The next start has it.
        app.load(&path).unwrap();
        frame(&mut app);
        assert_eq!(game(&mut app).bus.peek(0x8002_1000), 0x63);
    }
    #[test] fn keys_have_their_letters() {
        let keys = [Key::A, Key::Key0, Key::NumPad7, Key::Minus, Key::Space, Key::Equal, Key::Enter, Key::F5, Key::Up];
        let typed: Vec<_> = keys.into_iter().map(|k| letter(k, false)).collect();
        assert_eq!(typed, [Some('a'), Some('0'), Some('7'), Some('-'), Some(' '), Some('+'), None, None, None]);
        assert_eq!(letter(Key::A, true), Some('A'));
    }
    #[test] fn slots_and_screenshots() {
        let (dir, path, mut app) = fixture("a.b.bin");
        app.load(&path).unwrap();
        for slot in 1..=SLOTS {
            game(&mut app).bus.poke(0x8003_0000, slot as u32);
            app.save_slot(slot).unwrap();
        }
        for slot in 1..=SLOTS {
            app.load_slot(slot).unwrap();
            assert_eq!(game(&mut app).bus.peek(0x8003_0000), slot as u32);
        }
        let file = dir.0.join("states/a.b.bin-slot2.state");
        std::fs::write(&file, b"garbage").unwrap();
        assert!(app.load_slot(2).is_err());
        assert_eq!(game(&mut app).bus.peek(0x8003_0000), SLOTS as u32, "the game goes on");
        std::fs::remove_file(file).unwrap();
        app.refresh_slots(false);
        assert!(app.slots.items[1].contains("empty") && !app.slots.items[0].contains("empty"));
        frame(&mut app);
        app.screenshot();
        app.screenshot();
        assert!(dir.0.join("screens/a.b.bin-0.png").exists() && dir.0.join("screens/a.b.bin-1.png").exists(), "{}", app.message);
    }
    #[test] fn fast_forward_runs_ahead_and_rewind_goes_back() {
        let (_dir, path, mut app) = fixture("rewind.bin");
        app.load(&path).unwrap();
        while app.machine.as_ref().unwrap().frames < 60 {
            app.emulate(NONE, true, false, Duration::from_millis(30));
        }
        assert!(app.samples().is_empty(), "silent");
        let had = app.rewind.len();
        let count = game(&mut app).bus.peek(0x8002_0000);
        for _ in 0..12 { app.emulate(NONE, true, true, Duration::ZERO); }
        assert!(app.samples().is_empty());
        assert!((had - 4..had).contains(&app.rewind.len()), "one snapshot every three ticks");
        assert!(game(&mut app).bus.peek(0x8002_0000) < count, "rewind wins over fast-forward");
    }
    #[test] fn frames_follow_the_clock_and_the_speed() {
        let (_dir, path, mut app) = fixture("pace.bin");
        app.load(&path).unwrap();
        std::thread::sleep(Duration::from_millis(60));
        app.emulate(NONE, false, false, Duration::from_secs(1));
        assert!(game(&mut app).frames >= 3);
        assert!(!app.samples().is_empty());
        app.hotkey(Key::F);
        assert_eq!((app.boost, app.pacer.fps()), (2, Some(2.0 * NTSC_FPS)));
        std::thread::sleep(Duration::from_millis(30));
        app.emulate(NONE, false, false, Duration::from_secs(1));
        assert!(app.samples().is_empty(), "no sound at x2");
        app.load(&path).unwrap();
        assert_eq!(app.boost, 1, "a game starts at normal speed");
    }
    #[test] fn sticks_switch_on_and_off() {
        let (_dir, path, mut app) = fixture("sticks.bin");
        app.load(&path).unwrap();
        app.hotkey(Key::F3);
        assert!(app.sticks() && app.message.ends_with("on"));
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Sticks);
        assert!(!app.sticks() && app.pause.items.iter().any(|i| i == "Analog sticks: off"));
    }
    #[test] fn settings_change_from_the_menu_and_are_kept() {
        let (dir, path, mut app) = fixture("settings.bin");
        app.load(&path).unwrap();
        app.key(UiKey::Escape);
        for item in [Pause::Status, Pause::Sound, Pause::Cap, Pause::Size, Pause::Filter, Pause::Accel] { choose(&mut app, item); }
        let kept = Config::load_from(&dir.0.join("ui.conf"));
        assert_eq!((kept.status, kept.sound, kept.fps_cap, kept.scale), (false, false, 120, 4));
        assert_eq!(kept.filter, Filter::Scale2x);
        // On a computer without OpenGL it says so and stays off.
        let started = app.message == "Acceleration: 2x";
        assert!(started || app.message.starts_with("No acceleration: "), "{}", app.message);
        assert_eq!(kept.accel, if started { 2 } else { 0 });
        frame(&mut app);
        app.draw(&mut Framebuffer::new(W, H));
        app.machine.as_mut().unwrap().reset().unwrap();
        frame(&mut app);
        choose(&mut app, Pause::Speed);
        assert_eq!(app.pacer.fps(), Some(240.0), "the speed multiplies the cap");
    }
    #[test] fn the_mouse_chooses_menu_items() {
        let mut app = App::new(std::env::temp_dir());
        app.draw(&mut Framebuffer::new(W, H));
        let i = app.launch.iter().position(|l| *l == Launch::Controls).unwrap();
        let hit = (0..H as i32).find(|&y| app.launcher.item_at(W as i32 / 2, y) == Some(i)).unwrap();
        app.input(Input::Mouse { x: W as i32 / 2, y: hit + 2, clicked: true });
        assert!(matches!(app.screen, Screen::Help));
        app.input(Input::Mouse { x: 1, y: 1, clicked: true });
        assert!(matches!(app.screen, Screen::Launcher));
    }
    #[test] fn load_state_on_the_launcher_opens_the_last_game() {
        let (_dir, path, mut app) = fixture("resume.bin");
        app.load(&path).unwrap();
        game(&mut app).bus.poke(0x8003_0000, 9);
        assert!(app.use_slot(true, 1));
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Launcher);
        launch(&mut app, Launch::LoadState);
        app.key(UiKey::Enter);
        assert!(matches!(app.screen, Screen::Running));
        assert_eq!(game(&mut app).bus.peek(0x8003_0000), 9);
    }
    #[test] fn a_vanished_recent_game_is_dropped_from_the_list() {
        let (dir, path, mut app) = fixture("gone.bin");
        app.load(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        app.machine = None;
        app.screen = Screen::Launcher;
        app.key(UiKey::Enter);
        assert!(matches!(app.screen, Screen::Launcher) && !app.message.is_empty());
        assert_eq!(app.launch[0], Launch::Browse);
        assert!(Config::load_from(&dir.0.join("ui.conf")).recent.is_empty());
    }
    #[test] fn compose_takes_the_filtered_game_and_keeps_ui_pixels() {
        let game: Vec<u32> = (0..W * H).map(|i| (i as u32).wrapping_mul(2654435) & 0xff_ffff).collect();
        let hi: Vec<u32> = (0..W * H * 4).map(|i| i as u32 | 0x0100_0000).collect();
        let mut fb = Framebuffer::new(W, H);
        fb.pixels_mut().copy_from_slice(&game);
        fb.set_pixel(200, 121, 0xabcdef); // a UI pixel over the game
        let mut out = Vec::new();
        compose(fb.as_u32_slice(), Some((&game, false)), &hi, 2, &mut out);
        for (i, &p) in out.iter().enumerate() {
            let at = (i % (W * 2) / 2, i / (W * 2) / 2);
            assert_eq!(p, if at == (200, 121) { 0xabcdef } else { hi[i] }, "{at:?}");
        }
        // Darkened behind menus.
        draw::shade(&mut fb, 0, 0, W, H, color::BG, DIM);
        compose(fb.as_u32_slice(), Some((&game, true)), &vec![0xffffff; W * H], 1, &mut out);
        let white = draw::mix(0xffffff, color::BG, DIM);
        assert_eq!(out.iter().filter(|&&p| p == white).count(), W * H - 1);
    }
    /// Every screen draws, at every window size and with a filter. With
    /// `EZPS_PREVIEW=dir` they are written there, to look at.
    #[test] fn every_screen_draws() {
        let (_dir, path, mut app) = fixture("screens.bin");
        let mut presenter = Presenter::default();
        let mut fb = Framebuffer::new(W, H);
        let out = std::env::var_os("EZPS_PREVIEW").map(PathBuf::from);
        let mut show = |app: &mut App, name: &str| {
            for (r, filter) in [(1, Filter::Nearest), (1, Filter::Crt), (2, Filter::Nearest), (2, Filter::Xbr)] {
                app.cfg.filter = filter;
                app.draw(&mut fb);
                assert_eq!(presenter.image(app, &fb, r).len(), W * r * H * r);
            }
            if let Some(dir) = &out { write_png(&dir.join(format!("ui-{name}.png")), fb.as_u32_slice(), W).unwrap(); }
        };
        show(&mut app, "launcher");
        launch(&mut app, Launch::Browse); show(&mut app, "browser");
        app.load(&path).unwrap(); show(&mut app, "running");
        app.key(UiKey::Escape); show(&mut app, "paused");
        choose(&mut app, Pause::Controls); show(&mut app, "controls");
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Save); show(&mut app, "slots");
    }
}
