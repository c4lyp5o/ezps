//! Gamepads with no extra crates: XInput on Windows, evdev
//! (`/dev/input/event*`) on Linux. Elsewhere there are none and the
//! keyboard is the only pad. The first pad found plays
//! first, the second one second.

#[cfg(any(target_os = "linux", windows))]
use super::pad::PadButtons;
use super::pad::PadState;

/// All connected gamepads, polled once per window tick.
pub struct Gamepads {
    inner: imp::Pads,
}

impl Gamepads {
    pub fn new() -> Self {
        Self { inner: imp::Pads::new() }
    }

    /// The pads that are connected, in the order they came.
    pub fn poll(&mut self) -> Vec<PadState> {
        self.inner.poll()
    }
}

impl Default for Gamepads {
    fn default() -> Self {
        Self::new()
    }
}

/// A stick axis as the console has it, 0 to 255 with 128 between.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
fn stick(value: i32, min: i32, max: i32) -> u8 {
    if max <= min {
        return 128;
    }
    let part = (value as i64 - min as i64) * 255 / (max as i64 - min as i64);
    let v = part.clamp(0, 255) as i32;
    // Worn sticks do not rest quite in the middle.
    if (v - 128).abs() < 20 { 128 } else { v as u8 }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{PadButtons as B, PadState, stick};
    use std::fs::{File, OpenOptions};
    use std::io::{ErrorKind, Read};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const O_NONBLOCK: i32 = 0o4000;
    const EV_KEY: u16 = 1;
    const EV_ABS: u16 = 3;
    const BTN_SOUTH: u16 = 0x130;
    const ABS_Z: u16 = 2;
    const ABS_RX: u16 = 3;
    const ABS_RZ: u16 = 5;
    /// `struct input_event`: a `timeval`, then type, code and value.
    const EVENT_SIZE: usize = 2 * size_of::<usize>() + 8;
    const RESCAN: Duration = Duration::from_secs(3);

    unsafe extern "C" {
        fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
    }

    /// One pad's state from its events.
    #[derive(Default)]
    pub(super) struct State {
        keys: u16,
        hat: u16,
        /// Right x, right y, left x, left y, with the (min, max) of each.
        stick: [i32; 4],
        range: [(i32, i32); 4],
        /// Which axes the right stick is.
        right: [u16; 2],
        /// Analogue triggers: the value and the largest it gets (0 when the
        /// pad has none).
        trigger: [(i32, i32); 2],
        /// The left and top face buttons report each other's codes.
        pub(super) swap_xy: bool,
    }

    impl State {
        pub(super) fn apply(&mut self, kind: u16, code: u16, value: i32) {
            match kind {
                EV_KEY => {
                    let bit = match code {
                        0x130 => B::SOUTH,
                        0x131 => B::EAST,
                        0x133 if self.swap_xy => B::WEST,
                        0x133 => B::NORTH,
                        0x134 if self.swap_xy => B::NORTH,
                        0x134 => B::WEST,
                        0x136 => B::LB,
                        0x137 => B::RB,
                        0x138 => B::LT,
                        0x139 => B::RT,
                        0x13a => B::BACK,
                        0x13b => B::START,
                        0x13d => B::LS,
                        0x13e => B::RS,
                        0x220 => B::UP,
                        0x221 => B::DOWN,
                        0x222 => B::LEFT,
                        0x223 => B::RIGHT,
                        _ => return,
                    };
                    if value != 0 {
                        self.keys |= bit;
                    } else {
                        self.keys &= !bit;
                    }
                }
                EV_ABS => {
                    // The hat: -1, 0 or 1 per axis.
                    let hat = |low: u16, high: u16| if value < 0 { low } else if value > 0 { high } else { 0 };
                    match code {
                        0 | 1 => self.stick[code as usize + 2] = value,
                        _ if code == self.right[0] => self.stick[0] = value,
                        _ if code == self.right[1] => self.stick[1] = value,
                        ABS_Z => self.trigger[0].0 = value,
                        ABS_RZ => self.trigger[1].0 = value,
                        0x10 => self.hat = (self.hat & !(B::LEFT | B::RIGHT)) | hat(B::LEFT, B::RIGHT),
                        0x11 => self.hat = (self.hat & !(B::UP | B::DOWN)) | hat(B::UP, B::DOWN),
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        #[cfg(test)]
        pub(super) fn with_triggers(max: i32) -> Self {
            Self { trigger: [(0, max); 2], right: [ABS_RX, ABS_RX + 1], ..Self::default() }
        }

        pub(super) fn state(&self) -> PadState {
            let pulled = |(value, max): (i32, i32), bit| if max > 0 && value > max / 2 { bit } else { 0 };
            let buttons = self.keys | pulled(self.trigger[0], B::LT) | pulled(self.trigger[1], B::RT) | self.hat;
            let sticks = std::array::from_fn(|i| stick(self.stick[i], self.range[i].0, self.range[i].1));
            PadState { buttons: B(buttons), sticks }
        }
    }

    struct Dev {
        path: PathBuf,
        file: File,
        state: State,
    }

    pub struct Pads {
        devs: Vec<Dev>,
        scan_at: Instant,
    }

    impl Pads {
        pub fn new() -> Self {
            let mut pads = Self { devs: Vec::new(), scan_at: Instant::now() };
            pads.scan();
            pads
        }

        /// Open event devices that are gamepads and not open yet.
        fn scan(&mut self) {
            self.scan_at = Instant::now();
            let Ok(dir) = std::fs::read_dir("/sys/class/input") else { return };
            for entry in dir.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str().filter(|n| n.starts_with("event")) else { continue };
                let path = Path::new("/dev/input").join(name);
                if self.devs.iter().any(|d| d.path == path) || !is_gamepad(&entry.path()) {
                    continue;
                }
                let Ok(file) = OpenOptions::new().read(true).custom_flags(O_NONBLOCK).open(&path) else {
                    continue;
                };
                let mut state = State { right: [ABS_Z, ABS_RZ], ..State::default() };
                // On pads whose right stick is RX/RY, Z and RZ are the
                // triggers; on others they are the right stick itself.
                if abs_range(&file, ABS_RX as u32).is_some() {
                    state.right = [ABS_RX, ABS_RX + 1];
                    for (t, axis) in state.trigger.iter_mut().zip([ABS_Z, ABS_RZ]) {
                        t.1 = abs_range(&file, axis as u32).map_or(0, |(_, max)| max);
                    }
                }
                for (i, axis) in [state.right[0], state.right[1], 0, 1].into_iter().enumerate() {
                    state.range[i] = abs_range(&file, axis as u32).unwrap_or((-32768, 32767));
                    state.stick[i] = (state.range[i].0 + state.range[i].1) / 2;
                }
                state.swap_xy = names_xy_by_letter(&entry.path());
                self.devs.push(Dev { path, file, state });
            }
        }

        pub fn poll(&mut self) -> Vec<PadState> {
            if self.scan_at.elapsed() >= RESCAN {
                self.scan();
            }
            let mut buf = [0u8; EVENT_SIZE * 64];
            self.devs.retain_mut(|dev| loop {
                match dev.file.read(&mut buf) {
                    Ok(0) => return false,
                    Ok(n) => {
                        for ev in buf[..n].as_chunks::<EVENT_SIZE>().0 {
                            let at = EVENT_SIZE - 8;
                            let kind = u16::from_ne_bytes([ev[at], ev[at + 1]]);
                            let code = u16::from_ne_bytes([ev[at + 2], ev[at + 3]]);
                            let value = i32::from_ne_bytes([ev[at + 4], ev[at + 5], ev[at + 6], ev[at + 7]]);
                            dev.state.apply(kind, code, value);
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    // Unplugged.
                    Err(_) => return false,
                }
            });
            self.devs.iter().map(|d| d.state.state()).collect()
        }
    }

    /// Linux has one code for "X" and "north" and one for "Y" and "west".
    /// The Xbox drivers mean the letters, so there X, the left button, says
    /// north; other drivers mean the positions.
    fn names_xy_by_letter(sys: &Path) -> bool {
        let vendor = std::fs::read_to_string(sys.join("device/id/vendor")).unwrap_or_default();
        let driver = std::fs::read_link(sys.join("device/device/driver")).unwrap_or_default();
        vendor.trim() == "045e" || driver.file_name().is_some_and(|n| n == "xpad")
    }

    /// Whether `/sys/class/input/eventN` reports BTN_SOUTH (BTN_GAMEPAD).
    fn is_gamepad(sys: &Path) -> bool {
        let Ok(text) = std::fs::read_to_string(sys.join("device/capabilities/key")) else { return false };
        // Hex words, most significant first, each as wide as a C long.
        let bits = usize::BITS as usize;
        let word = BTN_SOUTH as usize / bits;
        let words: Vec<&str> = text.split_whitespace().collect();
        let Some(w) = words.len().checked_sub(1 + word).map(|i| words[i]) else { return false };
        u64::from_str_radix(w, 16).is_ok_and(|v| v >> (BTN_SOUTH as usize % bits) & 1 == 1)
    }

    /// EVIOCGABS: an axis's (min, max).
    fn abs_range(file: &File, axis: u32) -> Option<(i32, i32)> {
        let mut info = [0i32; 6];
        let request = (2u32 << 30) | ((size_of::<[i32; 6]>() as u32) << 16) | (u32::from(b'E') << 8) | (0x40 + axis);
        // SAFETY: EVIOCGABS writes one `struct input_absinfo` (six i32s).
        let r = unsafe { ioctl(file.as_raw_fd(), request as std::ffi::c_ulong, info.as_mut_ptr()) };
        (r >= 0 && info[2] > info[1]).then_some((info[1], info[2]))
    }
}

#[cfg(windows)]
mod imp {
    use super::{PadButtons as B, PadState, stick};
    use std::ffi::{CStr, c_char, c_void};
    use std::time::{Duration, Instant};

    #[repr(C)]
    #[derive(Default)]
    struct XInputState {
        packet: u32,
        buttons: u16,
        left_trigger: u8,
        right_trigger: u8,
        lx: i16,
        ly: i16,
        rx: i16,
        ry: i16,
    }

    type GetState = unsafe extern "system" fn(u32, *mut XInputState) -> u32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryA(name: *const c_char) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    /// Asking XInput about an empty slot is slow: look again this often.
    const PROBE: Duration = Duration::from_secs(2);

    pub struct Pads {
        get: Option<GetState>,
        connected: [bool; 4],
        probe_at: Option<Instant>,
    }

    impl Pads {
        pub fn new() -> Self {
            let mut get = None;
            let dlls: [&CStr; 3] = [c"xinput1_4.dll", c"xinput1_3.dll", c"xinput9_1_0.dll"];
            for dll in dlls {
                // SAFETY: NUL-terminated names; a null result means absent.
                unsafe {
                    let module = LoadLibraryA(dll.as_ptr());
                    if module.is_null() {
                        continue;
                    }
                    let f = GetProcAddress(module, c"XInputGetState".as_ptr());
                    if !f.is_null() {
                        get = Some(std::mem::transmute::<*mut c_void, GetState>(f));
                        break;
                    }
                }
            }
            Self { get, connected: [false; 4], probe_at: None }
        }

        pub fn poll(&mut self) -> Vec<PadState> {
            let Some(get) = self.get else { return Vec::new() };
            let probe = self.probe_at.is_none_or(|t| t.elapsed() >= PROBE);
            if probe {
                self.probe_at = Some(Instant::now());
            }
            let mut out = Vec::new();
            for (slot, connected) in self.connected.iter_mut().enumerate() {
                if !*connected && !probe {
                    continue;
                }
                let mut s = XInputState::default();
                // SAFETY: XInputGetState fills one XINPUT_STATE.
                let ok = unsafe { get(slot as u32, &mut s) } == 0;
                *connected = ok;
                if ok {
                    let mut buttons = from_xinput(s.buttons);
                    buttons |= if s.left_trigger > 127 { B::LT } else { 0 };
                    buttons |= if s.right_trigger > 127 { B::RT } else { 0 };
                    let along = |v: i16| stick(v as i32, -32768, 32767);
                    // XInput's Y axis points up.
                    let down = |v: i16| stick(-(v as i32), -32767, 32768);
                    out.push(PadState { buttons: B(buttons), sticks: [along(s.rx), down(s.ry), along(s.lx), down(s.ly)] });
                }
            }
            out
        }
    }

    fn from_xinput(buttons: u16) -> u16 {
        let map = [
            (0x0001, B::UP),
            (0x0002, B::DOWN),
            (0x0004, B::LEFT),
            (0x0008, B::RIGHT),
            (0x0010, B::START),
            (0x0020, B::BACK),
            (0x0040, B::LS),
            (0x0080, B::RS),
            (0x0100, B::LB),
            (0x0200, B::RB),
            (0x1000, B::SOUTH),
            (0x2000, B::EAST),
            (0x4000, B::WEST),
            (0x8000, B::NORTH),
        ];
        map.iter().filter(|(x, _)| buttons & x != 0).fold(0, |b, (_, p)| b | p)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn xinput_buttons() {
            assert_eq!(from_xinput(0x1000 | 0x0010 | 0x0040), B::SOUTH | B::START | B::LS);
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use super::PadState;

    pub struct Pads;

    impl Pads {
        pub fn new() -> Self {
            Self
        }

        pub fn poll(&mut self) -> Vec<PadState> {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens the platform's pads and polls them: no pads, no buttons.
    /// `cargo test --features window probe_pads -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn probe_pads() {
        let mut pads = Gamepads::new();
        for _ in 0..3 {
            println!("pads: {:?}", pads.poll());
        }
    }

    #[test]
    fn sticks_reach_both_ends_and_rest_in_the_middle() {
        assert_eq!([-32768, 0, 1500, 32767].map(|v| stick(v, -32768, 32767)), [0, 128, 128, 255]);
        assert_eq!([0, 127, 128, 255].map(|v| stick(v, 0, 255)), [0, 128, 128, 255]);
        assert_eq!(stick(5, 0, 0), 128, "no such axis");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn evdev_events_update_the_pad() {
        let mut s = imp::State::with_triggers(255);
        s.apply(1, 0x130, 1); // BTN_SOUTH down
        s.apply(3, 0x11, -1); // hat up
        s.apply(3, 5, 200); // right trigger
        assert_eq!(s.state().buttons.0, PadButtons::SOUTH | PadButtons::UP | PadButtons::RT);
        s.apply(1, 0x130, 0);
        s.apply(3, 0x11, 0);
        s.apply(3, 5, 20);
        assert_eq!(s.state(), PadState::default());
        s.apply(1, 0x138, 1); // a digital one
        assert_eq!(s.state().buttons.0, PadButtons::LT);
    }

    /// X on an Xbox pad is the left button, whatever its code is called.
    #[cfg(target_os = "linux")]
    #[test]
    fn xbox_pads_keep_x_on_the_left() {
        for (swap_xy, want) in [(false, PadButtons::NORTH), (true, PadButtons::WEST)] {
            let mut s = imp::State::default();
            s.swap_xy = swap_xy;
            s.apply(1, 0x133, 1);
            assert_eq!(s.state().buttons.0, want);
        }
    }
}
