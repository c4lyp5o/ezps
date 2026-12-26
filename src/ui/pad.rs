//! The controller as the keyboard and gamepads see it. Gamepads are read as an
//! Xbox-layout [`PadButtons`] and mapped by position: the bottom face button is
//! the cross, the right one the circle.

use crate::sio::{Input, button};
use crate::ui::widgets::UiKey;

/// A gamepad's state in the standard (Xbox) layout, whatever the backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PadButtons(pub u16);

impl PadButtons {
    pub const UP: u16 = 1 << 0;
    pub const DOWN: u16 = 1 << 1;
    pub const LEFT: u16 = 1 << 2;
    pub const RIGHT: u16 = 1 << 3;
    /// A on Xbox, cross on PlayStation.
    pub const SOUTH: u16 = 1 << 4;
    pub const EAST: u16 = 1 << 5;
    pub const WEST: u16 = 1 << 6;
    pub const NORTH: u16 = 1 << 7;
    pub const BACK: u16 = 1 << 8;
    pub const START: u16 = 1 << 9;
    pub const LB: u16 = 1 << 10;
    pub const RB: u16 = 1 << 11;
    pub const LT: u16 = 1 << 12;
    pub const RT: u16 = 1 << 13;
    /// The sticks, pressed.
    pub const LS: u16 = 1 << 14;
    pub const RS: u16 = 1 << 15;

    pub fn has(self, bits: u16) -> bool {
        self.0 & bits != 0
    }

    /// The controller's [`button`] bits.
    pub fn game(self) -> u16 {
        let map = [
            (Self::UP, button::UP),
            (Self::DOWN, button::DOWN),
            (Self::LEFT, button::LEFT),
            (Self::RIGHT, button::RIGHT),
            (Self::SOUTH, button::CROSS),
            (Self::EAST, button::CIRCLE),
            (Self::WEST, button::SQUARE),
            (Self::NORTH, button::TRIANGLE),
            (Self::LB, button::L1),
            (Self::RB, button::R1),
            (Self::LT, button::L2),
            (Self::RT, button::R2),
            (Self::LS, button::L3),
            (Self::RS, button::R3),
            (Self::BACK, button::SELECT),
            (Self::START, button::START),
        ];
        map.iter().filter(|(p, _)| self.has(*p)).fold(0, |b, (_, n)| b | n)
    }

    /// Buttons down now that were up in `before`.
    pub fn pressed_since(self, before: PadButtons) -> PadButtons {
        PadButtons(self.0 & !before.0)
    }

    /// Back + Start, the moment the pair is complete: the pause menu.
    pub fn menu_combo(self, before: PadButtons) -> bool {
        let both = Self::BACK | Self::START;
        self.0 & both == both && before.0 & both != both
    }

    /// Menu keys for newly pressed buttons: D-pad to move, A or Start to
    /// choose, B to go back.
    pub fn menu_keys(self, before: PadButtons) -> Vec<UiKey> {
        let new = self.pressed_since(before);
        let map = [
            (Self::UP, UiKey::Up),
            (Self::DOWN, UiKey::Down),
            (Self::LEFT, UiKey::PageUp),
            (Self::RIGHT, UiKey::PageDown),
            (Self::SOUTH | Self::START, UiKey::Enter),
            (Self::EAST, UiKey::Escape),
        ];
        map.iter().filter(|(p, _)| new.has(*p)).map(|&(_, k)| k).collect()
    }
}

/// One gamepad: its buttons, and its sticks as [`Input::sticks`] has them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PadState {
    pub buttons: PadButtons,
    pub sticks: [u8; 4],
}

impl Default for PadState {
    fn default() -> Self {
        Self { buttons: PadButtons(0), sticks: [128; 4] }
    }
}

impl PadState {
    /// The left stick as directions: past half-way from the centre.
    pub fn directions(&self) -> PadButtons {
        let one = |v: u8, low: u16, high: u16| match v {
            0..=63 => low,
            192.. => high,
            _ => 0,
        };
        let [_, _, x, y] = self.sticks;
        PadButtons(one(x, PadButtons::LEFT, PadButtons::RIGHT) | one(y, PadButtons::UP, PadButtons::DOWN))
    }

    /// The buttons for menus: the stick moves too.
    pub fn menu(&self) -> PadButtons {
        PadButtons(self.buttons.0 | self.directions().0)
    }

    /// What the console gets. A controller whose sticks are off has the left
    /// one work as the D-pad.
    pub fn input(&self, analog: bool) -> Input {
        if analog {
            return Input { buttons: self.buttons.game(), sticks: self.sticks };
        }
        Input { buttons: self.menu().game(), sticks: [128; 4] }
    }
}

/// Keyboard layout as (button bits, label) for the Controls screen.
pub const KEYS: &[(u16, &str)] = &[
    (button::UP | button::DOWN | button::LEFT | button::RIGHT, "Arrows    D-pad"),
    (button::CROSS | button::CIRCLE, "Z / X     Cross / Circle"),
    (button::SQUARE | button::TRIANGLE, "A / S     Square / Triangle"),
    (button::L1 | button::R1, "Q / W     L1 / R1"),
    (button::L2 | button::R2, "1 / 2     L2 / R2"),
    (button::START, "Enter     Start"),
    (button::SELECT, "R Shift   Select (or Backspace)"),
];

/// Front-end hotkeys, for the Controls screen.
pub const HOTKEYS: &[&str] = &[
    "F         Speed: normal, x2, x4, x8",
    "Tab       Fast-forward (hold)",
    "R         Rewind (hold)",
    "F5 / F9   Quick save / load",
    "F2        Next filter",
    "F3        Analog sticks on / off",
    "F4        Acceleration: off, 2x, 4x",
    "F12       Screenshot",
    "Esc / P   Pause menu",
    "Gamepad: Back+Start opens the menu",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gamepad_maps_by_position() {
        let p = PadButtons(PadButtons::SOUTH | PadButtons::EAST | PadButtons::UP);
        assert_eq!(p.game(), button::CROSS | button::CIRCLE | button::UP);
        assert_eq!(PadButtons(0xffff).game(), 0xffff, "every button is reachable");
    }

    #[test]
    fn the_left_stick_is_the_d_pad_until_sticks_are_on() {
        let p = PadState { buttons: PadButtons(PadButtons::SOUTH), sticks: [10, 20, 0, 255] };
        assert_eq!(p.input(false).buttons, button::CROSS | button::LEFT | button::DOWN);
        assert_eq!(p.input(false).sticks, [128; 4]);
        assert_eq!(p.input(true), Input { buttons: button::CROSS, sticks: [10, 20, 0, 255] });
        assert_eq!(PadState::default().menu(), PadButtons(0));
    }

    #[test]
    fn gamepad_menu_combo_and_keys_fire_once() {
        let none = PadButtons(0);
        let back = PadButtons(PadButtons::BACK);
        let both = PadButtons(PadButtons::BACK | PadButtons::START);
        assert!(both.menu_combo(back));
        assert!(!both.menu_combo(both), "held, not pressed again");
        let down = PadButtons(PadButtons::DOWN | PadButtons::SOUTH);
        assert_eq!(down.menu_keys(none), vec![UiKey::Down, UiKey::Enter]);
        assert!(down.menu_keys(down).is_empty());
    }

    #[test]
    fn every_key_is_on_the_controls_screen_once() {
        let mut seen = 0;
        for &(bits, _) in KEYS {
            assert_eq!(seen & bits, 0, "duplicate {bits:#x}");
            seen |= bits;
        }
        // A keyboard has no sticks to press.
        assert_eq!(seen, !(button::L3 | button::R3));
    }
}
