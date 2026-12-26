//! The app as a state machine: touches, keys and picker results in; a
//! picture, sound and requests to the platform out. Nothing here touches
//! Android, so it runs (and is tested) anywhere.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ezps::cheat::{Cheats, Choice};
use ezps::console::Console;
use ezps::disc::Disc;
use ezps::fb::Framebuffer;
use ezps::pace::{NTSC_FPS, Pacer, Refresh, next_speed, speed_label};
use ezps::accel;
use ezps::picture::Fit;
use ezps::sio::{self, button as key};
use ezps::ui::config::write_file;
use ezps::ui::draw::{self, color};
use ezps::ui::widgets::{Event, Menu, UiKey};
use ezps::video::Filter;

use crate::layout::{Layout, canvas_size};
use crate::overlay;
use crate::store::{Settings, Store};

/// A finger on the screen, in canvas pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Touch {
    Down { id: i32, x: f32, y: f32 },
    Move { id: i32, x: f32, y: f32 },
    Up { id: i32, x: f32, y: f32 },
    Cancel,
}

/// A gamepad or keyboard button, by position (Android's own names).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    /// The bottom face button (Android's BUTTON_A, Xbox A).
    South,
    East,
    West,
    North,
    Start,
    Select,
    L1,
    R1,
    L2,
    R2,
    /// The sticks, pressed.
    L3,
    R3,
    /// The system back button, Escape, or a pad's Back/Mode button.
    Back,
}

/// What the file picker came back with.
#[derive(Clone, Debug, PartialEq)]
pub enum Picked {
    /// Everything that was copied: the first is the one to play.
    Files(Vec<PathBuf>),
    Cancelled,
    Failed(String),
}

/// The sticks and triggers of a gamepad, -1 to 1 (triggers 0 to 1).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Axes {
    pub hat: (f32, f32),
    pub left: (f32, f32),
    pub right: (f32, f32),
    pub triggers: (f32, f32),
}

/// Something only the platform can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    OpenPicker,
    /// Ask for a cheat code and its name, starting from these.
    AskCheat { code: String, name: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    Library,
    Playing,
    Menu,
    /// The system file picker is open.
    Picking,
    Cheats,
    /// The dialog that asks for a cheat is open.
    Typing,
}

/// Pause-menu items, in order.
const MENU: [&str; 14] = [
    "Resume",
    "Save state",
    "Load state",
    "Speed",
    "Stick",
    "Cheats",
    "Change disc",
    "Change game",
    "Reset game",
    "Acceleration",
    "Filter",
    "Sound",
    "How to play",
    "Remove game",
];

/// The first-play card, also under "How to play" in the menu.
const TIPS: [&str; 7] = [
    "D-pad, shapes, L R: play",
    "START: start or pause it",
    ">>: speed up (x2, x4, x8)",
    "MENU: save, load, change game",
    "A gamepad works too.",
    "Your place is kept when you leave.",
    "",
];

/// What the drawn controls show: the buttons and the stick held, if they are
/// on the screen, and the speed.
type Shown = (Option<(u16, Option<[u8; 2]>)>, u32);

pub struct App {
    store: Store,
    settings: Settings,
    machine: Option<Console>,
    /// The game's memory card file, and the writes it holds.
    card: Option<(PathBuf, u64)>,
    card_checked: Instant,
    screen: Screen,
    /// Where Back from the library or the picker goes.
    came_from: Screen,
    menu: Menu,
    cheats: Cheats,
    cheat_menu: Menu,
    library: Menu,
    library_roms: Vec<PathBuf>,
    /// The library is open to choose another disc for this game.
    swapping: bool,
    /// "Remove game" was chosen once: the next time it is meant.
    removing: bool,
    /// What the platform says about a copy that is going on.
    pub progress: String,
    /// Canvas rows under the status bar or the camera.
    top: usize,
    layout: Layout,
    fb: Framebuffer,
    fit: Fit,
    /// The game picture at the layout's size, redone when frames run.
    picture: Option<Vec<u32>>,
    /// The touch controls drawn on black, for the buttons held (None when
    /// hidden) and the speed; redrawn only when those change.
    backdrop: Option<(Shown, Framebuffer)>,
    /// Fast-forward: 1 (normal), 2, 4 or 8.
    speed: u32,
    /// The "How to play" card is up; the game waits under it.
    tips: bool,
    pacer: Pacer,
    /// The screen's refreshes, and the frames they ask for while the game
    /// goes by them and not by `pacer`.
    refresh: Refresh,
    refreshed_at: Instant,
    owed: Option<u64>,
    touches: Vec<(i32, f32, f32)>,
    /// Where a touch on a menu started, for dragging through long lists.
    drag: Option<(i32, f32, f32)>,
    keys: u16,
    /// The hat and the triggers as buttons, the left stick as directions, and
    /// the sticks as the console has them.
    axes: u16,
    stick: u16,
    sticks: [u8; 4],
    /// Hidden while a gamepad is in use; a touch brings them back.
    show_touch: bool,
    toast: Option<(String, Instant)>,
    requests: Vec<Request>,
    samples: Vec<i16>,
}

/// Load a state file. A damaged one leaves the game as it was.
fn load_state(m: &mut Console, path: &Path) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|_| "No saved state for this game yet")?;
    m.load_state(&bytes).map_err(|e| format!("State not loaded: {e}"))
}

/// Rename a save file that cannot be used to the first free `.mcr.old1`, 2...
fn set_aside(file: &Path) -> std::io::Result<()> {
    let free = (1u32..).map(|n| file.with_extension(format!("mcr.old{n}"))).find(|p| !p.exists());
    std::fs::rename(file, free.expect("a free name"))
}

/// When a file was last written, if it is there.
fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn sound_label(on: bool) -> String {
    format!("Sound: {}", if on { "on" } else { "off" })
}

impl App {
    /// Start up: the last game is booted and resumed where it was left.
    pub fn new(root: PathBuf, canvas: (usize, usize)) -> Self {
        let store = Store::new(root);
        let settings = store.load_settings();
        let (cw, ch) = canvas;
        let mut app = App {
            fit: Fit::default(),
            store,
            settings,
            machine: None,
            card: None,
            card_checked: Instant::now(),
            screen: Screen::Library,
            came_from: Screen::Library,
            menu: Menu::new("Paused", Vec::new()),
            cheats: Cheats::default(),
            cheat_menu: Menu::new("Cheats", Vec::new()),
            library: Menu::new("Games", Vec::new()),
            library_roms: Vec::new(),
            swapping: false,
            removing: false,
            progress: String::new(),
            top: 0,
            layout: Layout::new(canvas, 0),
            fb: Framebuffer::new(cw, ch),
            picture: None,
            backdrop: None,
            speed: 1,
            tips: false,
            pacer: Pacer::new(NTSC_FPS),
            refresh: Refresh::default(),
            refreshed_at: Instant::now(),
            owed: None,
            touches: Vec::new(),
            drag: None,
            keys: 0,
            axes: 0,
            stick: 0,
            sticks: [128; 4],
            show_touch: true,
            toast: None,
            requests: Vec::new(),
            samples: Vec::new(),
        };
        app.refresh_menu();
        app.refresh_library();
        if let Some(rom) = app.settings.rom.clone().filter(|r| r.exists()) {
            app.boot(&rom, true);
        }
        app
    }

    /// The window's size in canvas pixels changed (rotation, split screen).
    pub fn resize(&mut self, canvas: (usize, usize)) {
        let layout = Layout::new(canvas, self.top);
        if layout != self.layout {
            let (cw, ch) = canvas;
            self.layout = layout;
            self.fb = Framebuffer::new(cw, ch);
            self.picture = None;
            self.backdrop = None;
        }
    }

    /// The status bar or the camera covers this many canvas rows at the top.
    pub fn set_top(&mut self, top: usize) {
        if top != self.top {
            self.top = top;
            self.resize(self.layout.canvas);
        }
    }

    /// The canvas for a screen of `w` x `h` pixels.
    pub fn canvas_for(w: usize, h: usize) -> (usize, usize) {
        canvas_size(w, h)
    }

    pub fn canvas(&self) -> (usize, usize) {
        self.layout.canvas
    }

    pub fn sound_on(&self) -> bool {
        self.settings.sound
    }

    pub fn take_requests(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.requests)
    }

    /// Sound produced since the last call.
    pub fn take_samples(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.samples)
    }

    pub fn waiting_for_cheat(&self) -> bool {
        self.screen == Screen::Typing
    }

    pub fn waiting_for_picker(&self) -> bool {
        self.screen == Screen::Picking
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn refresh_menu(&mut self) {
        let items = MENU
            .iter()
            .map(|&item| match item {
                "Filter" => format!("Filter: {}", self.settings.filter.label()),
                "Acceleration" => accel::label(self.settings.accel),
                "Sound" => sound_label(self.settings.sound),
                "Speed" => format!("Speed: {}", speed_label(self.speed)),
                "Stick" => format!("Analog stick: {}", if self.analog() { "on" } else { "off" }),
                "Remove game" if self.removing => "Really remove it?".into(),
                other => other.to_string(),
            })
            .collect();
        self.menu.set_items(items);
        self.menu.min_width = draw::text_width("Filter: NTSC composite", 2);
    }

    /// The first controller's sticks are on.
    fn analog(&self) -> bool {
        self.machine.as_ref().is_some_and(|m| m.bus.sio.pads[0].analog)
    }

    fn refresh_library(&mut self) {
        self.library_roms = self.store.library();
        let mut items = vec!["+ Add a game...".to_string()];
        items.extend(self.library_roms.iter().map(|p| {
            p.file_stem().map_or_else(String::new, |n| n.to_string_lossy().into_owned())
        }));
        self.library.set_items(items);
    }

    /// Let the graphics chip do the drawing, or not, as the settings say.
    fn accelerate(&mut self) {
        let wanted = std::mem::take(&mut self.settings.accel);
        let Some(m) = &mut self.machine else { return self.settings.accel = wanted };
        if wanted > 0 {
            // A bad driver can take the app down with it. Then the next start
            // must find the setting off.
            let _ = self.store.save_settings(&self.settings);
        }
        match m.accelerate(wanted) {
            Ok(()) => self.settings.accel = wanted,
            Err(e) => self.toast(format!("No acceleration: {e}")),
        }
    }

    fn save_settings(&mut self) {
        if let Err(e) = self.store.save_settings(&self.settings) {
            self.toast(format!("Settings not saved: {e}"));
        }
    }

    /// Load `rom` and play it, from where it was left when `resume`.
    fn boot(&mut self, rom: &Path, resume: bool) -> bool {
        let mut m = match Console::open(rom, None) {
            Ok(m) => m,
            Err(e) => {
                self.toast(e);
                return false;
            }
        };
        // First, as it may be this very game that is running.
        self.keep_place();
        let file = self.store.card(rom);
        let mut keep = true;
        let card = match std::fs::read(&file) {
            Ok(data) if data.len() == sio::CARD_SIZE => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => sio::Card::blank(),
            _ => {
                // The game will write its own: never over this one.
                keep = set_aside(&file).is_ok();
                self.toast("The memory card could not be read: this is a new one");
                sio::Card::blank()
            }
        };
        m.bus.sio.cards[0].insert(card);
        // The console was on with it: it is not a new one.
        m.bus.sio.cards[0].seen();
        self.cheats = std::fs::read(self.store.cheats(rom))
            .map(|text| Cheats::from_text(&String::from_utf8_lossy(&text)))
            .unwrap_or_default();
        m.set_cheats(self.cheats.codes());
        let place = self.store.resume(rom);
        // A card newer than the place kept: the app was killed since. Going
        // back there would undo what was played up to the save.
        let stale = modified(&file) > modified(&place);
        if resume && !stale && load_state(&mut m, &place).is_ok() {
            self.toast("Resumed where you left off");
        }
        let writes = m.bus.sio.cards[0].writes;
        self.card = keep.then_some((file, writes));
        self.machine = Some(m);
        self.accelerate();
        self.settings.rom = Some(rom.to_path_buf());
        self.save_settings();
        self.store.touch(rom);
        self.screen = Screen::Playing;
        self.picture = None;
        self.set_speed(1);
        if !self.settings.tips_seen {
            self.tips = true;
        }
        true
    }

    /// Run at `speed` times the console's own rate.
    fn set_speed(&mut self, speed: u32) {
        self.speed = speed;
        let own = self.machine.as_ref().map_or(NTSC_FPS, Console::fps);
        self.pacer = Pacer::new(own * speed as f64);
        self.owed = None;
    }

    fn step_speed(&mut self) {
        self.set_speed(next_speed(self.speed));
        let sound = if self.speed > 1 && self.settings.sound { " (sound off)" } else { "" };
        self.toast(format!("Speed: {}{sound}", speed_label(self.speed)));
    }

    fn close_tips(&mut self) {
        if self.tips {
            self.tips = false;
            self.settings.tips_seen = true;
            self.save_settings();
            self.pacer.reset();
        }
    }

    /// Write the memory card if the game wrote to it.
    fn flush_card(&mut self) {
        self.card_checked = Instant::now();
        let (Some(m), Some((path, kept))) = (&self.machine, &mut self.card) else { return };
        let card = &m.bus.sio.cards[0];
        if card.writes != *kept {
            match write_file(path, &card.data) {
                Ok(()) => *kept = card.writes,
                Err(e) => self.toast(format!("Memory card not written: {e}")),
            }
        }
    }

    /// Write the memory card, then where the game is: it must be the newer.
    fn keep_place(&mut self) {
        self.flush_card();
        if let (Some(m), Some(rom)) = (&mut self.machine, &self.settings.rom) {
            let path = self.store.resume(rom);
            if let Err(e) = write_file(&path, &m.save_state()) {
                self.toast(format!("Could not keep your place: {e}"));
            }
        }
    }

    /// The app is going to the background (or away): keep everything.
    pub fn suspend(&mut self) {
        self.keep_place();
        if self.screen == Screen::Playing {
            self.screen = Screen::Menu;
        }
        self.touches.clear();
        (self.keys, self.axes, self.stick, self.sticks) = (0, 0, 0, [128; 4]);
    }

    /// Back from the background.
    pub fn resume(&mut self) {
        self.pacer.reset();
    }

    /// The screen refreshed, at `at` nanoseconds on its clock.
    pub fn refreshed(&mut self, at: i64) {
        self.refreshed_at = Instant::now();
        let due = self.refresh.at(at).filter(|_| self.speed == 1 && !self.machine.as_ref().is_some_and(Console::pal));
        if due.is_none() && self.owed.is_some() {
            self.pacer.reset();
        }
        self.owed = due.map(|n| n + self.owed.unwrap_or(0));
    }

    /// The game goes by the screen: there is nothing to do before the next
    /// [`App::refreshed`].
    pub fn follows_screen(&self) -> bool {
        self.owed.is_some()
    }

    /// Run the frames that are due, if a game is playing. Returns whether
    /// there is a new picture.
    pub fn tick(&mut self) -> bool {
        if self.screen != Screen::Playing || self.tips {
            return false;
        }
        if self.owed.is_some() && self.refreshed_at.elapsed() > Duration::from_millis(250) {
            // The refreshes stopped coming.
            self.owed = None;
            self.pacer.reset();
        }
        let input = self.input();
        // A game can switch between 50 and 60 pictures a second.
        let own = self.machine.as_ref().map_or(NTSC_FPS, Console::fps) * self.speed as f64;
        if self.pacer.fps() != Some(own) {
            self.pacer.set_fps(own);
        }
        let Some(m) = self.machine.as_mut() else { return false };
        m.set_input(0, input);
        // Sped-up sound would only pile up behind the picture: make none.
        let audible = self.speed == 1 && self.settings.sound;
        m.set_capture(audible);
        // A few frames at most per pass, so input stays fresh at any speed.
        let due = match &mut self.owed {
            Some(owed) => std::mem::take(owed),
            None => self.pacer.due(),
        };
        let due = due.min(2 + 2 * u64::from(self.speed));
        for _ in 0..due {
            m.run_frame();
        }
        self.pacer.ran(due);
        if due > 0 {
            self.picture = None;
            if audible {
                m.drain_into(&mut self.samples);
            }
        }
        if self.card_checked.elapsed() >= Duration::from_secs(2) {
            self.flush_card();
        }
        due > 0
    }

    /// Sleep until the next frame is due (only while playing).
    pub fn wait(&mut self) {
        if self.playing() && !self.follows_screen() {
            self.pacer.wait();
        }
    }

    /// A game is running (not paused, not under the "How to play" card).
    pub fn playing(&self) -> bool {
        self.screen == Screen::Playing && !self.tips
    }

    /// What the touch controls and gamepad hold.
    fn input(&self) -> sio::Input {
        let analog = self.analog();
        let mut input = sio::Input { buttons: self.keys | self.axes, ..Default::default() };
        if analog {
            input.sticks = self.sticks;
        } else {
            input.buttons |= self.stick;
        }
        for &(_, x, y) in &self.touches {
            match self.layout.stick_at(x, y).filter(|_| analog) {
                Some(at) => input.sticks[2..].copy_from_slice(&at),
                None => input.buttons |= self.layout.buttons_at(x, y),
            }
        }
        input
    }

    // Input.

    pub fn touch(&mut self, t: Touch) {
        if !matches!(t, Touch::Cancel) {
            self.show_touch = true;
        }
        match self.screen {
            Screen::Playing => self.touch_game(t),
            Screen::Menu | Screen::Library | Screen::Cheats => self.touch_menu(t),
            Screen::Picking | Screen::Typing => {}
        }
    }

    fn touch_game(&mut self, t: Touch) {
        if self.tips {
            // Any tap puts the card away.
            if let Touch::Up { .. } = t {
                self.close_tips();
            }
            return;
        }
        match t {
            Touch::Down { id, x, y } => {
                if self.layout.on_menu(x, y) {
                    self.open_menu();
                    return;
                }
                if self.layout.on_fast(x, y) {
                    self.step_speed();
                    return;
                }
                self.touches.retain(|&(i, ..)| i != id);
                self.touches.push((id, x, y));
            }
            Touch::Move { id, x, y } => {
                if let Some(p) = self.touches.iter_mut().find(|(i, ..)| *i == id) {
                    *p = (id, x, y);
                }
            }
            Touch::Up { id, .. } => self.touches.retain(|&(i, ..)| i != id),
            Touch::Cancel => self.touches.clear(),
        }
    }

    fn touch_menu(&mut self, t: Touch) {
        let menu = match self.screen {
            Screen::Menu => &mut self.menu,
            Screen::Cheats => &mut self.cheat_menu,
            _ => &mut self.library,
        };
        let row = draw::line_height(2) as f32;
        let event = match t {
            Touch::Down { id, x, y } => {
                self.drag = Some((id, y, y));
                menu.mouse(x as i32, y as i32, false)
            }
            Touch::Move { id, y, .. } => {
                // Dragging moves through the list a row at a time.
                if let Some((d, _, last)) = &mut self.drag
                    && *d == id
                {
                    while y - *last >= row {
                        menu.key(UiKey::Up);
                        *last += row;
                    }
                    while *last - y >= row {
                        menu.key(UiKey::Down);
                        *last -= row;
                    }
                }
                Event::None
            }
            Touch::Up { id, x, y } => {
                // A tap (not a drag) on an item chooses it.
                let tap = matches!(self.drag, Some((d, start, _)) if d == id && (y - start).abs() < row);
                self.drag = None;
                if tap { menu.mouse(x as i32, y as i32, true) } else { Event::None }
            }
            Touch::Cancel => {
                self.drag = None;
                Event::None
            }
        };
        self.menu_event(event);
    }

    /// A gamepad or keyboard button went down or up. Returns whether it
    /// was used (an unused Back lets the system close the app).
    pub fn key(&mut self, k: Key, down: bool) -> bool {
        // The phone's own Back button is not a sign of a gamepad.
        if k != Key::Back {
            self.show_touch = false;
        }
        if self.screen == Screen::Playing && self.tips {
            if down {
                self.close_tips();
            }
            return true;
        }
        if self.screen == Screen::Playing {
            let bit = match k {
                Key::Up => key::UP,
                Key::Down => key::DOWN,
                Key::Left => key::LEFT,
                Key::Right => key::RIGHT,
                Key::South => key::CROSS,
                Key::East => key::CIRCLE,
                Key::West => key::SQUARE,
                Key::North => key::TRIANGLE,
                Key::L1 => key::L1,
                Key::R1 => key::R1,
                Key::L2 => key::L2,
                Key::R2 => key::R2,
                Key::L3 => key::L3,
                Key::R3 => key::R3,
                Key::Start => key::START,
                Key::Select => key::SELECT,
                Key::Back => {
                    if down {
                        self.open_menu();
                    }
                    return true;
                }
            };
            if down {
                self.keys |= bit;
            } else {
                self.keys &= !bit;
            }
            return true;
        }
        if !down {
            return true;
        }
        let ui = match k {
            Key::Up => UiKey::Up,
            Key::Down => UiKey::Down,
            Key::South | Key::Start => UiKey::Enter,
            Key::East | Key::Back => UiKey::Escape,
            _ => return true,
        };
        match self.screen {
            Screen::Menu => {
                let e = self.menu.key(ui);
                self.menu_event(e);
                true
            }
            Screen::Library => {
                if ui == UiKey::Escape && self.machine.is_none() {
                    // Nothing to go back to: let the system close the app.
                    return false;
                }
                let e = self.library.key(ui);
                self.menu_event(e);
                true
            }
            Screen::Cheats => {
                let e = self.cheat_menu.key(ui);
                self.menu_event(e);
                true
            }
            Screen::Playing | Screen::Picking | Screen::Typing => true,
        }
    }

    /// The sticks, hat and triggers of a gamepad.
    pub fn axes(&mut self, a: Axes) {
        self.show_touch = false;
        let dirs = |(x, y): (f32, f32)| {
            let mut dirs = if x < -0.5 { key::LEFT } else if x > 0.5 { key::RIGHT } else { 0 };
            dirs |= if y < -0.5 { key::UP } else if y > 0.5 { key::DOWN } else { 0 };
            dirs
        };
        let before = self.axes | self.stick;
        self.stick = dirs(a.left);
        self.axes = dirs(a.hat);
        self.axes |= if a.triggers.0 > 0.5 { key::L2 } else { 0 };
        self.axes |= if a.triggers.1 > 0.5 { key::R2 } else { 0 };
        let along = |v: f32| if v.abs() < 0.12 { 128 } else { (128.0 + v * 127.5).clamp(0.0, 255.0) as u8 };
        self.sticks = [a.right.0, a.right.1, a.left.0, a.left.1].map(along);
        // In the menus a push moves the selection once.
        let pressed = (self.axes | self.stick) & !before;
        if self.screen != Screen::Playing {
            if pressed & key::UP != 0 {
                self.key(Key::Up, true);
            }
            if pressed & key::DOWN != 0 {
                self.key(Key::Down, true);
            }
        }
    }

    /// Play the game at `path`, or put its disc in when one was asked for.
    fn start(&mut self, path: &Path, resume: bool) -> bool {
        if !std::mem::take(&mut self.swapping) {
            return self.boot(path, resume);
        }
        match Disc::open(path) {
            Ok(disc) => {
                if let Some(m) = &mut self.machine {
                    m.change_disc(disc);
                }
                self.toast("The other disc is in");
                self.play();
                true
            }
            Err(e) => {
                self.toast(e);
                false
            }
        }
    }

    /// The file picker closed.
    pub fn picked(&mut self, p: Picked) {
        self.screen = self.came_from;
        self.progress.clear();
        match p {
            Picked::Files(files) => {
                let done = files.first().is_some_and(|f| self.start(f, false));
                if !done {
                    // Not something this can run: do not keep the copies.
                    for f in &files {
                        let _ = std::fs::remove_file(f);
                    }
                }
                self.refresh_library();
            }
            Picked::Cancelled => {}
            Picked::Failed(e) => self.toast(format!("Could not open that file: {e}")),
        }
    }

    /// The dialog for a cheat closed: the code and the name, or nothing.
    pub fn typed_cheat(&mut self, typed: Option<(String, String)>) {
        self.show_cheats();
        let Some((code, name)) = typed else { return };
        match self.cheats.add(&code, &name) {
            Ok(()) => self.cheats_changed(),
            Err(e) => {
                // Ask again, with what was typed.
                self.toast(e);
                self.screen = Screen::Typing;
                self.requests.push(Request::AskCheat { code, name });
            }
        }
    }

    fn show_cheats(&mut self) {
        self.cheat_menu.title = self.cheats.title().into();
        self.cheat_menu.set_items(self.cheats.items());
        self.screen = Screen::Cheats;
    }

    /// The list changed: use it, keep it and show it.
    fn cheats_changed(&mut self) {
        self.toast = None; // "Not a code" has been put right.
        if let (Some(m), Some(rom)) = (&mut self.machine, &self.settings.rom) {
            m.set_cheats(self.cheats.codes());
            if let Err(e) = write_file(&self.store.cheats(rom), self.cheats.to_text().as_bytes()) {
                self.toast(format!("Cheats not saved: {e}"));
            }
        }
        self.show_cheats();
    }

    fn open_menu(&mut self) {
        self.touches.clear();
        self.keys = 0;
        self.menu.selected = 0;
        self.removing = false;
        self.refresh_menu();
        self.screen = Screen::Menu;
    }

    fn menu_event(&mut self, e: Event) {
        match (self.screen, e) {
            (Screen::Menu, Event::Cancel) => self.play(),
            (Screen::Menu, Event::Activate(i)) => self.menu_item(i),
            (Screen::Cheats, Event::Cancel) => {
                if self.cheats.back() {
                    self.show_cheats();
                } else {
                    self.screen = Screen::Menu;
                }
            }
            (Screen::Cheats, Event::Activate(i)) => match self.cheats.choose(i) {
                Choice::Changed => self.cheats_changed(),
                Choice::Add => {
                    self.screen = Screen::Typing;
                    self.requests.push(Request::AskCheat { code: String::new(), name: String::new() });
                }
                Choice::Nothing => self.show_cheats(),
            },
            (Screen::Library, Event::Cancel) => {
                if self.machine.is_some() {
                    self.screen = Screen::Menu;
                }
            }
            (Screen::Library, Event::Activate(0)) => {
                self.came_from = Screen::Library;
                self.screen = Screen::Picking;
                self.requests.push(Request::OpenPicker);
            }
            (Screen::Library, Event::Activate(i)) => {
                if let Some(rom) = self.library_roms.get(i - 1).cloned() {
                    self.start(&rom, true);
                    self.refresh_library();
                }
            }
            _ => {}
        }
    }

    fn play(&mut self) {
        if self.machine.is_some() {
            self.screen = Screen::Playing;
            self.pacer.reset();
        }
    }

    /// The games, to play one or to put its disc into the running game.
    fn show_library(&mut self, swapping: bool) {
        self.swapping = swapping;
        self.library.title = if swapping { "Which disc?" } else { "Games" }.into();
        self.refresh_library();
        self.library.selected = 0;
        self.screen = Screen::Library;
    }

    /// Menu items by name, so their order can change freely.
    fn item(i: usize) -> Option<&'static str> {
        MENU.get(i).copied()
    }

    fn menu_item(&mut self, i: usize) {
        let rom = self.settings.rom.clone();
        let sure = std::mem::replace(&mut self.removing, Self::item(i) == Some("Remove game"));
        match Self::item(i) {
            Some("Resume") => self.play(),
            Some("Save state") => {
                if let (Some(m), Some(rom)) = (&mut self.machine, &rom) {
                    match write_file(&self.store.state(rom), &m.save_state()) {
                        Ok(()) => self.toast("State saved"),
                        Err(e) => self.toast(format!("State not saved: {e}")),
                    }
                }
                self.play();
            }
            Some("Load state") => {
                if let (Some(m), Some(rom)) = (&mut self.machine, &rom) {
                    let loaded = load_state(m, &self.store.state(rom));
                    match loaded {
                        Ok(()) => {
                            self.picture = None;
                            self.toast("State loaded");
                        }
                        Err(e) => self.toast(e),
                    }
                }
                self.play();
            }
            Some("Speed") => {
                self.set_speed(next_speed(self.speed));
                self.refresh_menu();
            }
            Some("Stick") => {
                let was = self.analog();
                if let Some(m) = &mut self.machine {
                    m.bus.sio.pads[0].toggle_analog();
                }
                if was == self.analog() {
                    self.toast("This game decides about the stick");
                }
                self.refresh_menu();
            }
            Some("Remove game") if !sure => {
                self.toast("Your saves stay. Tap again to remove it");
                self.refresh_menu();
            }
            Some("Remove game") => {
                self.flush_card();
                self.machine = None;
                self.removing = false;
                self.settings.rom = None;
                self.save_settings();
                if let Some(rom) = rom
                    && let Err(e) = self.store.remove(&rom)
                {
                    self.toast(format!("Not removed: {e}"));
                }
                self.show_library(false);
            }
            Some("Cheats") => {
                self.cheats.open();
                self.cheat_menu.selected = 0;
                self.show_cheats();
            }
            Some("How to play") => {
                self.tips = true;
                self.screen = Screen::Playing;
            }
            Some("Reset game") => {
                if let Some(rom) = rom {
                    self.boot(&rom, false);
                    self.toast("Game reset");
                }
            }
            Some("Change game") => self.show_library(false),
            Some("Change disc") => self.show_library(true),
            Some("Filter") => {
                let i = Filter::ALL.iter().position(|&f| f == self.settings.filter).unwrap_or(0);
                self.settings.filter = Filter::ALL[(i + 1) % Filter::ALL.len()];
                self.picture = None;
                self.save_settings();
                self.refresh_menu();
            }
            Some("Acceleration") => {
                self.settings.accel = accel::next(self.settings.accel);
                self.accelerate();
                self.picture = None;
                self.save_settings();
                self.refresh_menu();
            }
            Some("Sound") => {
                self.settings.sound = !self.settings.sound;
                self.save_settings();
                self.refresh_menu();
            }
            _ => {}
        }
    }

    // Drawing.

    /// The screen as it stands, `canvas()` pixels.
    pub fn draw(&mut self) -> &Framebuffer {
        let l = self.layout;
        if self.screen == Screen::Playing {
            // The controls never overlap the picture: copy them in whole.
            let key = (self.show_touch.then(|| {
                let i = self.input();
                (i.buttons, self.analog().then(|| [i.sticks[2], i.sticks[3]]))
            }), self.speed);
            if self.backdrop.as_ref().is_none_or(|(k, _)| *k != key) {
                let (cw, ch) = l.canvas;
                let mut layer = Framebuffer::new(cw, ch);
                if let (Some((pressed, stick)), speed) = key {
                    overlay::controls(&mut layer, &l, pressed, stick, speed);
                }
                self.backdrop = Some((key, layer));
            }
            if let Some((_, layer)) = &self.backdrop {
                self.fb.pixels_mut().copy_from_slice(layer.as_u32_slice());
            }
        } else {
            self.fb.clear(0x00_00_00);
        }
        if self.machine.is_some() && self.screen != Screen::Library {
            self.draw_picture();
        }
        match self.screen {
            Screen::Playing => {
                if self.tips {
                    self.draw_tips();
                }
            }
            Screen::Menu => {
                let (cw, ch) = l.canvas;
                draw::shade(&mut self.fb, 0, 0, cw, ch, color::BG, 170);
                self.menu.draw(&mut self.fb, MENU.len(), 2, true);
            }
            Screen::Cheats | Screen::Typing => {
                let (cw, ch) = l.canvas;
                draw::shade(&mut self.fb, 0, 0, cw, ch, color::BG, 170);
                let rows = (ch.saturating_sub(80) / draw::line_height(2)).clamp(3, 20);
                self.cheat_menu.min_width = draw::text_width("Remove a code...", 2);
                self.cheat_menu.draw(&mut self.fb, rows, 2, true);
            }
            Screen::Library => self.draw_library(),
            Screen::Picking => {
                if self.machine.is_none() {
                    self.draw_library();
                }
                let text = if self.progress.is_empty() { "Pick a disc's files...".into() } else { self.progress.clone() };
                self.banner(&text);
            }
        }
        self.draw_toast();
        &self.fb
    }

    fn draw_picture(&mut self) {
        let l = self.layout;
        if self.picture.is_none()
            && let Some(m) = &mut self.machine
        {
            m.fetch();
            let (pixels, w, h) = m.picture();
            self.picture = Some(self.fit.run(self.settings.filter, pixels, w, h, l.size.0, l.size.1).to_vec());
        }
        if let Some(p) = &self.picture {
            overlay::picture(&mut self.fb, &l, p);
        }
    }

    fn draw_library(&mut self) {
        let (cw, ch) = self.layout.canvas;
        let top = 24 + self.layout.above as i32;
        draw::fill(&mut self.fb, 0, 0, cw, ch, color::BG);
        let title = "ezps";
        let big = if ch >= 500 { 6 } else { 4 };
        let tw = draw::text_width(title, big) as i32;
        draw::text(&mut self.fb, (cw as i32 - tw) / 2, top, title, color::ACCENT, big);
        self.library.min_width = (cw * 3 / 4).min(draw::text_width("x", 2) * 40);
        let rows = (ch.saturating_sub(140) / draw::line_height(2)).clamp(3, 14);
        self.library.draw(&mut self.fb, rows, 2, false);
        let sub = "PlayStation emulator";
        let sw = draw::text_width(sub, 2) as i32;
        let below = top + draw::line_height(big) as i32;
        draw::text(&mut self.fb, (cw as i32 - sw) / 2, below, sub, color::DIM, 2);
        if self.library_roms.is_empty() {
            // First run: what to do, under the title.
            let lh = draw::line_height(2) as i32;
            for (i, line) in ["Your games appear here.", "Tap + Add a game, then pick", "a disc's .cue and .bin files", "together (hold to pick more)."].iter().enumerate() {
                let w = draw::text_width(line, 2) as i32;
                draw::text(&mut self.fb, (cw as i32 - w) / 2, below + lh * (2 + i as i32), line, color::TEXT, 2);
            }
        }
    }

    fn draw_tips(&mut self) {
        let (cw, ch) = self.layout.canvas;
        draw::shade(&mut self.fb, 0, 0, cw, ch, color::BG, 150);
        let lines: Vec<String> = TIPS.iter().map(|s| s.to_string()).chain(["Tap to play".to_string()]).collect();
        let rows = lines.len();
        let mut card = Menu::new("How to play", lines);
        card.highlight = false;
        card.draw(&mut self.fb, rows, 2, true);
    }

    fn banner(&mut self, msg: &str) {
        let (cw, ch) = self.layout.canvas;
        let tw = draw::text_width(msg, 2);
        let w = (tw + 32).min(cw);
        let h = draw::line_height(2) + 20;
        let (x, y) = (((cw - w) / 2) as i32, ((ch - h) / 2) as i32);
        draw::panel(&mut self.fb, x, y, w, h, false);
        draw::text(&mut self.fb, x + 16, y + 12, msg, color::TEXT, 2);
    }

    fn draw_toast(&mut self) {
        let Some((msg, at)) = &self.toast else { return };
        if at.elapsed() > Duration::from_secs(3) {
            self.toast = None;
            return;
        }
        let msg = msg.clone();
        let (cw, _) = self.layout.canvas;
        let scale = 2;
        let msg = draw::ellipsize(&msg, cw - 40, scale);
        let tw = draw::text_width(&msg, scale);
        let h = draw::line_height(scale) + 12;
        let x = ((cw - (tw + 24).min(cw)) / 2) as i32;
        let y = 12 + self.layout.above as i32;
        draw::panel(&mut self.fb, x, y, tw + 24, h, true);
        draw::text(&mut self.fb, x + 12, y + 6, &msg, color::TEXT, scale);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder for one test, gone at the end.
    struct Folder(PathBuf);
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn folder(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("ezps-android-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("roms")).unwrap();
        Folder(dir)
    }

    /// A disc whose program counts at 80020000h for ever.
    fn disc(dir: &Folder, name: &str) -> PathBuf {
        let mut exe = vec![0; 0x1000];
        exe[..8].copy_from_slice(b"PS-X EXE");
        for (at, v) in [(0x10, 0x8001_0000u32), (0x18, 0x8001_0000), (0x1c, 0x800), (0x30, 0x801f_ff00)] {
            exe[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        let code = [0x3c08_8002u32, 0x8d09_0000, 0, 0x2529_0001, 0x1000_fffc, 0xad09_0000];
        for (i, op) in code.iter().enumerate() {
            exe[0x800 + i * 4..][..4].copy_from_slice(&op.to_le_bytes());
        }
        let path = dir.0.join("roms").join(name);
        std::fs::write(&path, ezps::disc::image(&[("PSX.EXE;1", &exe)])).unwrap();
        path
    }

    /// The app playing a game.
    fn playing(name: &str) -> (Folder, PathBuf, App) {
        let dir = folder(name);
        let rom = disc(&dir, "game.bin");
        let mut app = App::new(dir.0.clone(), (1200, 540));
        app.settings.tips_seen = true;
        assert!(app.boot(&rom, false));
        (dir, rom, app)
    }

    fn game(app: &mut App) -> &mut Console {
        app.machine.as_mut().unwrap()
    }

    fn count(app: &mut App) -> u32 {
        game(app).bus.peek(0x8002_0000)
    }

    fn choose(app: &mut App, item: &str) {
        if app.screen != Screen::Menu {
            app.open_menu();
        }
        app.menu_item(MENU.iter().position(|&m| m == item).unwrap());
    }

    /// The game saves: a sector of the card gets this byte.
    fn save(app: &mut App, byte: u8) {
        game(app).bus.sio.cards[0].write_sector(100, &[byte; 128]);
    }

    fn saved(app: &App, rom: &Path) -> (u8, u8) {
        let file = std::fs::read(app.store.card(rom)).unwrap();
        (app.machine.as_ref().unwrap().bus.sio.cards[0].data[12800], file[12800])
    }

    #[test]
    fn first_launch_shows_the_library_and_asks_for_the_picker() {
        let dir = folder("first");
        let mut app = App::new(dir.0.clone(), (1200, 540));
        assert_eq!(app.screen, Screen::Library);
        app.draw();
        assert!(app.key(Key::South, true));
        assert_eq!(app.take_requests(), [Request::OpenPicker]);
        assert!(app.waiting_for_picker());
        app.progress = "Copying... 40%".into();
        app.draw();
        app.picked(Picked::Cancelled);
        assert_eq!(app.screen, Screen::Library);
        assert!(!app.key(Key::Back, true), "Back with no game lets the system close the app");
    }

    #[test]
    fn a_picked_game_plays_and_is_resumed_next_launch() {
        let dir = folder("resume");
        let rom = disc(&dir, "game.bin");
        let mut app = App::new(dir.0.clone(), (540, 1200));
        app.key(Key::South, true);
        app.picked(Picked::Files(vec![rom.clone()]));
        assert!(!app.playing(), "the card comes first");
        app.draw();
        app.touch(Touch::Down { id: 1, x: 10.0, y: 10.0 });
        app.touch(Touch::Up { id: 1, x: 10.0, y: 10.0 });
        assert!(app.playing());
        std::thread::sleep(Duration::from_millis(60));
        assert!(app.tick());
        app.draw();
        let before = count(&mut app);
        app.suspend();
        let mut app = App::new(dir.0.clone(), (540, 1200));
        assert!(app.playing(), "boots the last game, without the card");
        assert_eq!(count(&mut app), before, "where it was left");
    }

    #[test]
    fn files_that_are_no_game_are_refused_and_removed() {
        let dir = folder("junk");
        let files = ["x.cue", "x.bin"].map(|n| dir.0.join("roms").join(n));
        for f in &files {
            std::fs::write(f, b"hello").unwrap();
        }
        let mut app = App::new(dir.0.clone(), (1200, 540));
        app.key(Key::South, true);
        app.picked(Picked::Files(files.to_vec()));
        assert!(!app.playing() && app.toast.is_some());
        assert!(files.iter().all(|f| !f.exists()));
    }

    #[test]
    fn saves_outlive_resets_other_games_and_crashes() {
        let (dir, rom, mut app) = playing("saves");
        save(&mut app, 7);
        choose(&mut app, "Reset game");
        assert_eq!(saved(&app, &rom), (7, 7));
        let other = disc(&dir, "other.bin");
        app.boot(&other, true);
        assert_eq!(game(&mut app).bus.sio.cards[0].data[12800], 0, "each game has its own card");
        app.boot(&rom, true);
        assert_eq!(saved(&app, &rom), (7, 7));
        // A save, and then the phone dies: the save is newer than the place.
        game(&mut app).run_frame();
        app.suspend();
        std::thread::sleep(Duration::from_millis(20));
        save(&mut app, 8);
        app.flush_card();
        drop(app);
        let mut app = App::new(dir.0.clone(), (1200, 540));
        assert_eq!(saved(&app, &rom), (8, 8));
        assert_eq!(count(&mut app), 0, "from the start, with the save");
    }

    #[test]
    fn a_card_that_cannot_be_read_is_kept_aside() {
        let (_dir, rom, mut app) = playing("aside");
        let file = app.store.card(&rom);
        app.machine = None;
        write_file(&file, &[1; 100]).unwrap();
        app.boot(&rom, false);
        save(&mut app, 7);
        app.flush_card();
        assert_eq!(saved(&app, &rom), (7, 7));
        assert_eq!(std::fs::read(file.with_extension("mcr.old1")).unwrap(), [1; 100]);
    }

    #[test]
    fn a_card_that_could_not_be_written_is_tried_again() {
        let (dir, rom, mut app) = playing("full");
        std::fs::write(dir.0.join("cards"), b"").unwrap(); // in the way of the folder
        save(&mut app, 7);
        app.flush_card();
        std::fs::remove_file(dir.0.join("cards")).unwrap();
        app.flush_card();
        assert_eq!(saved(&app, &rom), (7, 7));
    }

    #[test]
    fn another_disc_goes_in_and_the_game_goes_on() {
        let (dir, rom, mut app) = playing("discs");
        disc(&dir, "second.bin");
        game(&mut app).run_frame();
        let before = count(&mut app);
        choose(&mut app, "Change disc");
        assert_eq!(app.library.title, "Which disc?");
        app.draw();
        app.library.selected = 1 + app.library_roms.iter().position(|r| r.ends_with("second.bin")).unwrap();
        app.key(Key::South, true);
        assert!(app.playing());
        assert_eq!((count(&mut app), app.settings.rom.as_ref()), (before, Some(&rom)));
        // Backing out of it does not make the next game a disc change.
        choose(&mut app, "Change disc");
        app.key(Key::Back, true);
        choose(&mut app, "Change game");
        assert!(!app.swapping);
    }

    #[test]
    fn a_game_is_removed_only_when_asked_twice() {
        let (_dir, rom, mut app) = playing("remove");
        save(&mut app, 7);
        choose(&mut app, "Remove game");
        choose(&mut app, "Sound");
        choose(&mut app, "Remove game");
        assert!(rom.exists() && app.machine.is_some());
        choose(&mut app, "Remove game");
        assert!(!rom.exists() && app.machine.is_none());
        assert_eq!(app.screen, Screen::Library);
        assert!(app.store.card(&rom).exists(), "the saves stay");
    }

    #[test]
    fn touches_and_gamepads_reach_the_controller() {
        let (_dir, _, mut app) = playing("touch");
        let l = app.layout;
        app.touch(Touch::Down { id: 1, x: l.faces[2].x, y: l.faces[2].y });
        app.touch(Touch::Down { id: 2, x: l.dpad.x + l.dpad.r * 0.8, y: l.dpad.y });
        assert_eq!(app.input().buttons, key::CROSS | key::RIGHT);
        // With the stick on, the same finger moves it.
        choose(&mut app, "Stick");
        app.play();
        assert!(app.analog());
        app.touch(Touch::Down { id: 2, x: l.dpad.x + l.dpad.r * 0.8, y: l.dpad.y });
        assert_eq!(app.input(), sio::Input { buttons: 0, sticks: [128, 128, 255, 128] });
        app.draw();
        app.touch(Touch::Cancel);
        app.axes(Axes { left: (-1.0, 0.0), right: (0.0, 1.0), triggers: (0.0, 1.0), hat: (0.0, -1.0) });
        assert_eq!(app.input(), sio::Input { buttons: key::R2 | key::UP, sticks: [128, 255, 0, 128] });
        assert!(!app.show_touch);
        choose(&mut app, "Stick");
        app.play();
        assert_eq!(app.input().buttons, key::R2 | key::UP | key::LEFT);
        app.key(Key::L1, true);
        assert_ne!(app.input().buttons & key::L1, 0);
        // The menu button lets go of everything that is touched.
        app.touch(Touch::Down { id: 3, x: (l.menu.x + 4) as f32, y: (l.menu.y + 4) as f32 });
        assert_eq!(app.screen, Screen::Menu);
        app.key(Key::Back, true);
        assert!(app.playing());
    }

    #[test]
    fn the_status_bar_moves_the_picture_down_at_once() {
        let (_dir, _, mut app) = playing("top");
        app.resize((540, 1200));
        app.set_top(50);
        assert_eq!(app.layout.game.1, 58);
        app.draw();
        assert!(app.fb.as_u32_slice()[..58 * 540].iter().all(|&p| p == 0) || app.toast.is_some());
    }

    #[test]
    fn cheats_are_asked_for_used_and_kept() {
        let (dir, _, mut app) = playing("cheats");
        choose(&mut app, "Cheats");
        app.draw();
        app.key(Key::South, true);
        let ask = |code: &str, name: &str| Request::AskCheat { code: code.into(), name: name.into() };
        assert_eq!(app.take_requests(), [ask("", "")]);
        app.draw();
        // A mistyped code comes back to be put right.
        app.typed_cheat(Some(("8002100".into(), "Lives".into())));
        assert_eq!(app.take_requests(), [ask("8002100", "Lives")]);
        app.typed_cheat(Some(("80021000 0045".into(), "Lives".into())));
        assert_eq!(app.cheat_menu.items[0], "[x] Lives");
        app.suspend();
        let mut app = App::new(dir.0.clone(), (540, 1200));
        game(&mut app).run_frame();
        assert_eq!(game(&mut app).bus.peek(0x8002_1000), 0x45);
    }

    #[test]
    fn a_game_at_normal_speed_follows_the_screen() {
        let (_dir, _, mut app) = playing("screen");
        let mut at = 0;
        let mut refresh = |app: &mut App, n: u32| {
            for _ in 0..n {
                at += 16_666_667;
                app.refreshed(at);
            }
        };
        refresh(&mut app, 20);
        assert!(app.follows_screen());
        app.tick();
        // One picture to a refresh, whatever the time, and none between.
        for _ in 0..10 {
            let before = game(&mut app).frames;
            refresh(&mut app, 1);
            assert!(app.tick() && !app.tick());
            assert_eq!(game(&mut app).frames, before + 1);
        }
        let f = app.layout.fast;
        app.touch(Touch::Down { id: 1, x: (f.x + 4) as f32, y: (f.y + 4) as f32 });
        assert_eq!(app.speed, 2);
        refresh(&mut app, 1);
        assert!(!app.follows_screen());
    }

    #[test]
    fn the_menu_saves_and_loads_a_state() {
        let (_dir, rom, mut app) = playing("menu");
        game(&mut app).run_frame();
        let before = count(&mut app);
        choose(&mut app, "Save state");
        assert!(app.store.state(&rom).exists());
        game(&mut app).run_frame();
        choose(&mut app, "Load state");
        assert_eq!(count(&mut app), before);
        choose(&mut app, "Filter");
        assert_eq!(app.settings.filter, Filter::ALL[1]);
        // A damaged one leaves the game alone.
        std::fs::write(app.store.state(&rom), b"cut").unwrap();
        choose(&mut app, "Load state");
        assert_eq!(count(&mut app), before);
    }

    /// Every screen draws, both ways up. With `EZPS_PREVIEW=dir` they are
    /// written there, to look at; `EZPS_PREVIEW_GAME` is the game in them.
    #[test]
    fn every_screen_draws() {
        let out = std::env::var_os("EZPS_PREVIEW").map(PathBuf::from);
        for (name, canvas) in [("landscape", (1200, 540)), ("portrait", (540, 1200))] {
            let dir = folder(name);
            let mut app = App::new(dir.0.clone(), canvas);
            app.set_top(40);
            let shot = |app: &mut App, tag: &str| {
                app.toast = None;
                app.picture = None;
                let fb = app.draw();
                if let Some(out) = &out {
                    let path = out.join(format!("{name}-{tag}.png"));
                    ezps::picture::write_png(&path, fb.as_u32_slice(), fb.width()).unwrap();
                }
            };
            shot(&mut app, "empty");
            let rom = disc(&dir, "A Game (USA).bin");
            let given = std::env::var_os("EZPS_PREVIEW_GAME").map(PathBuf::from);
            assert!(app.boot(given.as_ref().unwrap_or(&rom), false));
            for _ in 0..60 {
                game(&mut app).run_frame();
            }
            shot(&mut app, "tips");
            app.close_tips();
            app.set_speed(4);
            let l = app.layout;
            app.touch(Touch::Down { id: 1, x: l.dpad.x + l.dpad.r * 0.8, y: l.dpad.y });
            app.touch(Touch::Down { id: 2, x: l.faces[1].x, y: l.faces[1].y });
            shot(&mut app, "playing");
            choose(&mut app, "Stick");
            shot(&mut app, "menu");
            app.play();
            app.touch(Touch::Down { id: 1, x: l.dpad.x + l.dpad.r * 0.5, y: l.dpad.y });
            shot(&mut app, "stick");
            app.settings.rom = None; // nothing to keep for a game from outside
            app.show_library(false);
            shot(&mut app, "library");
        }
    }
}
