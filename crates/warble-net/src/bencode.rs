// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The little that is needed of the format that nodes of the DHT talk in. What comes in can be from anyone.

/// How deep lists and dictionaries may lie in each other.
const DEEP: usize = 8;

/// Splits off the first value, whatever it is.
fn split(b: &[u8], deep: usize) -> Option<(&[u8], &[u8])> {
    let n = match b.first()? {
        b'0'..=b'9' => b.len() - string(b)?.1.len(),
        b'i' => b.iter().position(|c| *c == b'e')? + 1,
        b'l' | b'd' if deep < DEEP => {
            let mut rest = &b[1..];
            while rest.first()? != &b'e' {
                rest = split(rest, deep + 1)?.1;
            }
            b.len() - rest.len() + 1
        }
        _ => return None,
    };
    Some(b.split_at(n))
}

/// Splits off a string.
fn string(b: &[u8]) -> Option<(&[u8], &[u8])> {
    let colon = b.iter().take(6).position(|c| *c == b':')?;
    let n: usize = number(&b[..colon])?;
    b[colon + 1..].split_at_checked(n)
}

fn number<T: std::str::FromStr>(b: &[u8]) -> Option<T> {
    std::str::from_utf8(b).ok()?.parse().ok()
}

/// A dictionary that came in.
#[derive(Clone, Copy)]
pub(crate) struct Dict<'a>(&'a [u8]);

impl<'a> Dict<'a> {
    /// Reads all of it. What comes after it doesn't count.
    pub fn read(b: &'a [u8]) -> Option<Self> {
        let (d, _) = split(b, 0)?;
        (d[0] == b'd').then(|| Self(&d[1..d.len() - 1]))
    }

    fn get(&self, key: &[u8]) -> Option<&'a [u8]> {
        let mut rest = self.0;
        while !rest.is_empty() {
            let (k, r) = string(rest)?;
            let (v, r) = split(r, 1)?;
            if k == key {
                return Some(v);
            }
            rest = r;
        }
        None
    }

    pub fn dict(&self, key: &[u8]) -> Option<Self> {
        Self::read(self.get(key)?)
    }

    pub fn bytes(&self, key: &[u8]) -> Option<&'a [u8]> {
        Some(string(self.get(key)?)?.0)
    }

    pub fn array<const N: usize>(&self, key: &[u8]) -> Option<[u8; N]> {
        self.bytes(key)?.try_into().ok()
    }

    pub fn number(&self, key: &[u8]) -> Option<i64> {
        number(self.get(key)?.strip_prefix(b"i")?.strip_suffix(b"e")?)
    }

    /// The first number in a list.
    pub fn first_number(&self, key: &[u8]) -> Option<i64> {
        let l = self.get(key)?.strip_prefix(b"l")?;
        number(split(l, 1)?.0.strip_prefix(b"i")?.strip_suffix(b"e")?)
    }
}

/// A dictionary that goes out. Its keys have to come in order.
pub(crate) struct Write(Vec<u8>);

impl Write {
    pub fn new() -> Self {
        Self(vec![b'd'])
    }

    pub fn bytes(mut self, key: &str, v: &[u8]) -> Self {
        for s in [key.as_bytes(), v] {
            self.0.extend_from_slice(s.len().to_string().as_bytes());
            self.0.push(b':');
            self.0.extend_from_slice(s);
        }
        self
    }

    fn key(mut self, key: &str) -> Self {
        self.0.extend_from_slice(format!("{}:{key}", key.len()).as_bytes());
        self
    }

    pub fn number(self, key: &str, v: i64) -> Self {
        let mut s = self.key(key);
        s.0.extend_from_slice(format!("i{v}e").as_bytes());
        s
    }

    pub fn dict(self, key: &str, v: Self) -> Self {
        let mut s = self.key(key);
        s.0.extend(v.end());
        s
    }

    pub fn end(mut self) -> Vec<u8> {
        self.0.push(b'e');
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_goes_out_comes_in() {
        let inner = Write::new().bytes("id", &[7; 20]).number("seq", -5);
        let b = Write::new().dict("a", inner).bytes("q", b"get").number("ro", 1).end();
        assert!(b.starts_with(b"d1:ad2:id20:") && b.ends_with(b"e1:q3:get2:roi1ee"));
        let d = Dict::read(&b).unwrap();
        let a = d.dict(b"a").unwrap();
        assert_eq!((a.array(b"id"), a.number(b"seq")), (Some([7; 20]), Some(-5)));
        assert_eq!((d.bytes(b"q"), d.number(b"ro"), d.bytes(b"x")), (Some(&b"get"[..]), Some(1), None));
        let e = Dict::read(b"d1:eli302e3:olde1:t2:abe").unwrap();
        assert_eq!((e.first_number(b"e"), e.bytes(b"t")), (Some(302), Some(&b"ab"[..])));
    }

    #[test]
    fn nonsense_is_no_dictionary() {
        let deep = [vec![b'l'; 5000], vec![b'e'; 5000]].concat();
        let deep = [b"d1:a", &deep[..], b"e"].concat();
        let all: [&[u8]; 9] = [b"", b"d", b"le", b"d1:a", b"d1:ae", b"d9:abe", b"d1:a99999999:e", b"di1ei2ee", &deep];
        for b in all {
            assert!(Dict::read(b).is_none_or(|d| d.get(b"a").is_none() && d.bytes(b"i").is_none()), "{b:?}");
        }
        let good = Write::new().bytes("a", b"some bytes").number("b", 7).end();
        for n in 0..good.len() {
            assert!(Dict::read(&good[..n]).is_none());
        }
    }
}
