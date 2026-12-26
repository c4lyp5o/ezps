//! Rewind: the console as it was a few times in every second, stepped back
//! through on request.
//!
//! Only the newest snapshot is kept whole. Each older one is the bytes in
//! which it differs from the next, so many seconds fit in little memory.
//! Snapshots leave the picture out: stepping back runs one picture from there,
//! which draws it.

use std::collections::VecDeque;

use crate::console::Console;

/// Pictures between two snapshots. A state has 3.5 MB, too much for each one.
pub const EVERY: u32 = 6;
/// Snapshots kept: 30 seconds of play.
pub const SNAPSHOTS: usize = 30 * 60 / EVERY as usize;
/// Memory limit for the history, for games that change a lot.
const MAX_BYTES: usize = 192 << 20;
/// States are compared in blocks of this many bytes.
const BLOCK: usize = 32;

#[derive(Default)]
pub struct Rewind {
    newest: Option<Vec<u8>>,
    /// Oldest first: the way back from the next state.
    older: VecDeque<Vec<u8>>,
    bytes: usize,
    /// Pictures since the newest, or steps back asked for since the last one.
    wait: u32,
}

impl Rewind {
    pub fn new() -> Self {
        Self::default()
    }

    /// Call before each picture.
    pub fn record(&mut self, c: &mut Console) {
        if self.newest.is_some() && self.wait + 1 < EVERY {
            self.wait += 1;
            return;
        }
        self.wait = 0;
        let state = c.save_state();
        if let Some(old) = self.newest.replace(state) {
            let back = diff(self.newest.as_ref().unwrap(), &old);
            self.bytes += back.len();
            self.older.push_back(back);
        }
        while self.older.len() >= SNAPSHOTS || self.bytes > MAX_BYTES {
            let Some(gone) = self.older.pop_front() else { break };
            self.bytes -= gone.len();
        }
    }

    /// Go back one snapshot and show the picture of that moment. False when
    /// there is nothing further back.
    pub fn step_back(&mut self, c: &mut Console) -> bool {
        let Some(mut state) = self.newest.take() else { return false };
        // The first step goes to the newest itself.
        if self.wait == 0 {
            match self.older.pop_back() {
                Some(back) => {
                    self.bytes -= back.len();
                    patch(&mut state, &back);
                }
                None => {
                    self.newest = Some(state);
                    return false;
                }
            }
        }
        self.wait = 0;
        if c.load_state(&state).is_err() {
            self.clear();
            return false;
        }
        self.newest = Some(state);
        c.run_frame();
        c.take_sound();
        true
    }

    /// Forget everything (a new game, a loaded state).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Seconds that can still be stepped back, at `fps` pictures a second.
    pub fn seconds(&self, fps: f64) -> f64 {
        (self.older.len() * EVERY as usize) as f64 / fps
    }

    /// Snapshots kept.
    pub fn len(&self) -> usize {
        self.older.len() + usize::from(self.newest.is_some())
    }

    pub fn is_empty(&self) -> bool {
        self.newest.is_none()
    }

    /// Memory the history uses, without the newest state.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// What turns `from` into `to`: the length of `to`, then runs of offset,
/// length, bytes.
fn diff(from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = (to.len() as u32).to_le_bytes().to_vec();
    let changed = |i: usize| {
        let end = (i + BLOCK).min(to.len());
        i < to.len() && from.get(i..end) != Some(&to[i..end])
    };
    let mut i = 0;
    while i < to.len() {
        if !changed(i) {
            i += BLOCK;
            continue;
        }
        let start = i;
        while changed(i) {
            i += BLOCK;
        }
        let run = &to[start..i.min(to.len())];
        out.extend_from_slice(&(start as u32).to_le_bytes());
        out.extend_from_slice(&(run.len() as u32).to_le_bytes());
        out.extend_from_slice(run);
    }
    out
}

/// Apply a [`diff`].
fn patch(state: &mut Vec<u8>, diff: &[u8]) {
    let word = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
    state.resize(word(diff), 0);
    let mut diff = &diff[4..];
    while !diff.is_empty() {
        let (at, len) = (word(diff), word(&diff[4..]));
        state[at..at + len].copy_from_slice(&diff[8..8 + len]);
        diff = &diff[8 + len..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_back_through_exactly_the_same_moments() {
        let mut c = Console::sample();
        let mut rw = Rewind::new();
        let mut seen = Vec::new();
        for frame in 0..EVERY * 10 {
            if frame % EVERY == 0 {
                seen.push(c.save_state());
            }
            rw.record(&mut c);
            c.run_frame();
        }
        assert_eq!(rw.len(), 10);
        let mut again = Console::sample();
        while let Some(state) = seen.pop() {
            assert!(rw.step_back(&mut c));
            again.load_state(&state).unwrap();
            again.run_frame();
            assert!(c.save_state() == again.save_state(), "{} left", seen.len());
        }
        assert!(!rw.step_back(&mut c), "nothing further back");
        // And playing goes on from there.
        rw.record(&mut c);
        c.run_frame();
        assert_eq!(rw.len(), 1);
    }

    #[test]
    fn the_history_has_an_end() {
        let (mut c, mut rw) = (Console::sample(), Rewind::new());
        // As if it was full already.
        rw.record(&mut c);
        rw.older.extend(std::iter::repeat_n(vec![0; 100], SNAPSHOTS));
        rw.bytes = 100 * SNAPSHOTS;
        for _ in 0..EVERY * 3 {
            c.run_frame();
            rw.record(&mut c);
        }
        assert_eq!(rw.len(), SNAPSHOTS);
        assert!(rw.bytes() < 100 * SNAPSHOTS + (1 << 20), "{} bytes", rw.bytes());
        rw.clear();
        assert_eq!((rw.len(), rw.bytes()), (0, 0));
    }

    #[test]
    fn a_diff_restores_the_other_state() {
        let a: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
        let mut b = a.clone();
        for i in [0, 31, 32, 500, 501, 999] {
            b[i] ^= 0x55;
        }
        for b in [b.clone(), b[..700].to_vec(), [&b[..], &[9; 50]].concat()] {
            let mut c = b.clone();
            patch(&mut c, &diff(&b, &a));
            assert_eq!(c, a);
        }
        assert_eq!(diff(&a, &a).len(), 4);
    }
}
