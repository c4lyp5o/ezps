//! Save states. Every hardware block lists its fields once, in a `sync`
//! function, and [`Sync`] either writes them out or reads them back. So what
//! is saved and what is loaded cannot drift apart.

pub enum Sync<'a> {
    Write(Vec<u8>),
    Read { data: &'a [u8], at: usize, error: Option<String> },
}

impl<'a> Sync<'a> {
    pub fn reader(data: &'a [u8]) -> Self {
        Self::Read { data, at: 0, error: None }
    }

    pub fn reading(&self) -> bool {
        matches!(self, Self::Read { .. })
    }

    /// The bytes written.
    pub fn into_bytes(self) -> Vec<u8> {
        match self {
            Self::Write(out) => out,
            Self::Read { .. } => Vec::new(),
        }
    }

    /// Whether everything was read, with nothing left over.
    pub fn finish(self) -> Result<(), String> {
        match self {
            Self::Write(_) => Ok(()),
            Self::Read { error: Some(e), .. } => Err(e),
            Self::Read { data, at, .. } if at != data.len() => {
                Err(format!("the state has {} bytes too many", data.len() - at))
            }
            Self::Read { .. } => Ok(()),
        }
    }

    /// Refuse the state being read.
    pub fn fail(&mut self, why: &str) {
        if let Self::Read { error, .. } = self {
            error.get_or_insert_with(|| why.to_string());
        }
    }

    pub fn bytes(&mut self, bytes: &mut [u8]) {
        match self {
            Self::Write(out) => out.extend_from_slice(bytes),
            Self::Read { data, at, error } => {
                if error.is_some() {
                    return;
                }
                match data.get(*at..*at + bytes.len()) {
                    Some(from) => {
                        bytes.copy_from_slice(from);
                        *at += bytes.len();
                    }
                    None => *error = Some(format!("the state ends early, at byte {}", data.len())),
                }
            }
        }
    }

    pub fn field<T: Field>(&mut self, value: &mut T) {
        value.sync(self);
    }
}

/// Something a state can hold.
pub trait Field {
    fn sync(&mut self, s: &mut Sync);
}

macro_rules! numbers {
    ($($t:ty),*) => { $(
        impl Field for $t {
            fn sync(&mut self, s: &mut Sync) {
                let mut b = self.to_le_bytes();
                s.bytes(&mut b);
                *self = <$t>::from_le_bytes(b);
            }
        }
    )* };
}
numbers!(u8, i8, u16, i16, u32, i32, u64, i64);

impl Field for bool {
    fn sync(&mut self, s: &mut Sync) {
        let mut b = [*self as u8];
        s.bytes(&mut b);
        *self = b[0] != 0;
    }
}

impl Field for usize {
    fn sync(&mut self, s: &mut Sync) {
        let mut v = *self as u64;
        v.sync(s);
        *self = v as usize;
    }
}

impl<T: Field, const N: usize> Field for [T; N] {
    fn sync(&mut self, s: &mut Sync) {
        for v in self {
            v.sync(s);
        }
    }
}

impl<A: Field, B: Field> Field for (A, B) {
    fn sync(&mut self, s: &mut Sync) {
        self.0.sync(s);
        self.1.sync(s);
    }
}

/// The longest list a state may hold; more means a broken file.
const LONGEST: usize = 1 << 24;

fn sync_len(len: usize, s: &mut Sync) -> usize {
    let mut n = len;
    n.sync(s);
    if n > LONGEST {
        s.fail("the state holds a list that is too long");
    }
    if matches!(s, Sync::Read { error: Some(_), .. }) { 0 } else { n }
}

impl<T: Field + Default + Clone> Field for Vec<T> {
    fn sync(&mut self, s: &mut Sync) {
        let n = sync_len(self.len(), s);
        self.resize(n, T::default());
        for v in self {
            v.sync(s);
        }
    }
}

impl<T: Field + Default + Clone> Field for std::collections::VecDeque<T> {
    fn sync(&mut self, s: &mut Sync) {
        let n = sync_len(self.len(), s);
        self.resize(n, T::default());
        for v in self {
            v.sync(s);
        }
    }
}

/// `fields!(s, self.a, self.b)`: each of them, in order.
#[macro_export]
macro_rules! fields {
    ($s:expr, $($f:expr),* $(,)?) => { $( $s.field(&mut $f); )* };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn what_goes_in_comes_out() {
        let mut a = (1u8, 0x1234u16);
        let mut b = [1i32, -2, 3];
        let mut c = vec![true, false];
        let mut d = VecDeque::from([7u64]);
        let mut s = Sync::Write(Vec::new());
        fields!(s, a, b, c, d);
        let bytes = s.into_bytes();
        let (mut a2, mut b2, mut c2, mut d2) = ((0, 0), [0; 3], vec![], VecDeque::new());
        let mut s = Sync::reader(&bytes);
        fields!(s, a2, b2, c2, d2);
        s.finish().unwrap();
        assert_eq!((a, b, c, d), (a2, b2, c2, d2));
    }

    #[test]
    fn a_short_or_long_state_is_refused() {
        let mut v = 0u32;
        let mut s = Sync::reader(&[1, 2]);
        s.field(&mut v);
        assert!(s.finish().is_err());
        let mut s = Sync::reader(&[1, 2, 3, 4, 5]);
        s.field(&mut v);
        assert!(s.finish().is_err());
        let mut list = vec![0u8];
        let mut s = Sync::reader(&[0xff; 8]);
        s.field(&mut list);
        assert!(s.finish().is_err());
    }
}
