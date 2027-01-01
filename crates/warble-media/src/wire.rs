// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What the helper and the app say to each other, over the helper's standard input and output.

use std::io::{self, Read, Write};

/// No message is longer than this. A frame of a large clip fits.
const MOST: usize = 256 << 20;

/// From the app.
#[derive(Debug, PartialEq)]
pub enum Job {
    /// Opens a picture and makes it fit. Gives an `Image` for each frame, then `Done`.
    Look { size: u64, fit: (u32, u32), most: u64 },
    /// Cuts a picture to a square of at most this many pixels and gives it back as a PNG.
    Shrink { size: u64, side: u32 },
    /// Makes a picture small enough to go along with a message: at most this many pixels a side, and this many bytes as
    /// a JPEG.
    Still { size: u64, side: u32, most: u32 },
    /// Says what a file is.
    Ask { size: u64 },
    /// Plays a sound or a clip from this moment on.
    Play { size: u64, from: u32 },
    /// The bytes that were asked for.
    Bytes(Vec<u8>),
}

/// From the helper.
#[derive(Debug, PartialEq)]
pub enum Say {
    Want {
        at: u64,
        len: u32,
    },
    Image {
        width: u32,
        height: u32,
        ms: u32,
        rgba: Vec<u8>,
    },
    What {
        kind: u8,
        width: u32,
        height: u32,
        more: u32,
        still: Vec<u8>,
    },
    /// A picture that was made small, as a PNG or a JPEG.
    Small(Vec<u8>),
    Video {
        at: u32,
        width: u32,
        height: u32,
        planes: Vec<u8>,
    },
    /// Stereo at 48 kHz.
    Sound(Vec<f32>),
    /// The clip has sound that can't be played.
    Mute,
    Done,
    Fail(u8),
}

struct Out(Vec<u8>);

impl Out {
    fn new(tag: u8) -> Self {
        Self(vec![0, 0, 0, 0, tag])
    }
    fn n(mut self, n: u32) -> Self {
        self.0.extend_from_slice(&n.to_le_bytes());
        self
    }
    fn long(mut self, n: u64) -> Self {
        self.0.extend_from_slice(&n.to_le_bytes());
        self
    }
    fn send(mut self, tail: &[u8], to: &mut impl Write) -> io::Result<()> {
        let len = (self.0.len() - 4 + tail.len()) as u32;
        self.0[..4].copy_from_slice(&len.to_le_bytes());
        to.write_all(&self.0)?;
        to.write_all(tail)?;
        to.flush()
    }
}

struct In(Vec<u8>, usize);

fn wrong() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "not a message")
}

impl In {
    fn read(from: &mut impl Read) -> io::Result<Self> {
        let mut len = [0; 4];
        from.read_exact(&mut len)?;
        let len = u32::from_le_bytes(len) as usize;
        if len == 0 || len > MOST {
            return Err(wrong());
        }
        // All of it at once, or what is kept of it would take twice the memory. It costs nothing until it is filled.
        let mut b = Vec::with_capacity(len);
        from.take(len as u64).read_to_end(&mut b)?;
        if b.len() == len { Ok(Self(b, 1)) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
    }
    fn n(&mut self) -> io::Result<u32> {
        let b = self.0.get(self.1..self.1 + 4).ok_or_else(wrong)?;
        self.1 += 4;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn long(&mut self) -> io::Result<u64> {
        Ok(u64::from(self.n()?) | u64::from(self.n()?) << 32)
    }
    fn rest(mut self) -> Vec<u8> {
        self.0.drain(..self.1);
        self.0
    }
}

impl Job {
    pub fn send(&self, to: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Look { size, fit, most } => Out::new(1).long(*size).n(fit.0).n(fit.1).long(*most).send(&[], to),
            Self::Shrink { size, side } => Out::new(2).long(*size).n(*side).send(&[], to),
            Self::Ask { size } => Out::new(3).long(*size).send(&[], to),
            Self::Play { size, from } => Out::new(4).long(*size).n(*from).send(&[], to),
            Self::Bytes(b) => Out::new(5).send(b, to),
            Self::Still { size, side, most } => Out::new(6).long(*size).n(*side).n(*most).send(&[], to),
        }
    }

    pub fn read(from: &mut impl Read) -> io::Result<Self> {
        let mut m = In::read(from)?;
        Ok(match m.0[0] {
            1 => Self::Look { size: m.long()?, fit: (m.n()?, m.n()?), most: m.long()? },
            2 => Self::Shrink { size: m.long()?, side: m.n()? },
            3 => Self::Ask { size: m.long()? },
            4 => Self::Play { size: m.long()?, from: m.n()? },
            5 => Self::Bytes(m.rest()),
            6 => Self::Still { size: m.long()?, side: m.n()?, most: m.n()? },
            _ => return Err(wrong()),
        })
    }
}

impl Say {
    pub fn send(&self, to: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Want { at, len } => Out::new(1).long(*at).n(*len).send(&[], to),
            Self::Image { width, height, ms, rgba } => Out::new(2).n(*width).n(*height).n(*ms).send(rgba, to),
            Self::What { kind, width, height, more, still } => {
                Out::new(3).n(u32::from(*kind)).n(*width).n(*height).n(*more).send(still, to)
            }
            Self::Small(b) => Out::new(4).send(b, to),
            Self::Video { at, width, height, planes } => Out::new(5).n(*at).n(*width).n(*height).send(planes, to),
            Self::Sound(s) => Out::new(6).send(&s.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>(), to),
            Self::Mute => Out::new(9).send(&[], to),
            Self::Done => Out::new(7).send(&[], to),
            Self::Fail(w) => Out::new(8).n(u32::from(*w)).send(&[], to),
        }
    }

    /// Reads one message. The helper may have been taken over, so nothing it says is believed: every picture has to
    /// have as many bytes as its size asks for.
    pub fn read(from: &mut impl Read) -> io::Result<Self> {
        let mut m = In::read(from)?;
        let whole = |w: u32, h: u32, len: usize, by: u64| {
            let all = (u64::from(w) * u64::from(h)).checked_mul(by);
            if w > 0 && h > 0 && all == Some(len as u64 * 2) { Ok(()) } else { Err(wrong()) }
        };
        Ok(match m.0[0] {
            1 => Self::Want { at: m.long()?, len: m.n()? },
            2 => {
                let (width, height, ms) = (m.n()?, m.n()?, m.n()?);
                let rgba = m.rest();
                whole(width, height, rgba.len(), 8)?;
                Self::Image { width, height, ms, rgba }
            }
            3 => {
                let (kind, width, height, more) = (m.n()?, m.n()?, m.n()?, m.n()?);
                Self::What { kind: kind as u8, width, height, more, still: m.rest() }
            }
            4 => Self::Small(m.rest()),
            5 => {
                let (at, width, height) = (m.n()?, m.n()?, m.n()?);
                let planes = m.rest();
                whole(width, height, planes.len(), 3)?;
                if width % 2 + height % 2 != 0 {
                    return Err(wrong());
                }
                Self::Video { at, width, height, planes }
            }
            6 => {
                let s = |b: &[u8]| f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                let clean = |s: f32| if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
                Self::Sound(m.rest().chunks_exact(4).map(|b| clean(s(b))).collect())
            }
            7 => Self::Done,
            9 => Self::Mute,
            8 => Self::Fail(m.n()? as u8),
            _ => return Err(wrong()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        let jobs = [
            Job::Look { size: 1 << 40, fit: (400, 300), most: 50_000_000 },
            Job::Shrink { size: 9, side: 512 },
            Job::Still { size: 9, side: 640, most: 40_000 },
            Job::Ask { size: 7 },
            Job::Play { size: 3, from: 1500 },
            Job::Bytes(vec![1, 2, 3]),
        ];
        for j in jobs {
            let mut b = vec![];
            j.send(&mut b).unwrap();
            assert_eq!(Job::read(&mut &b[..]).unwrap(), j);
        }
        let says = [
            Say::Want { at: 5 << 33, len: 9 },
            Say::Image { width: 2, height: 1, ms: 40, rgba: vec![9; 8] },
            Say::Video { at: 40, width: 4, height: 2, planes: vec![0; 12] },
            Say::Sound(vec![0.5, -0.25]),
            Say::Mute,
            Say::Done,
            Say::Fail(1),
        ];
        for s in says {
            let mut b = vec![];
            s.send(&mut b).unwrap();
            assert_eq!(Say::read(&mut &b[..]).unwrap(), s);
        }
    }

    #[test]
    fn a_picture_that_lies_is_refused() {
        for s in [
            Say::Image { width: 3, height: 1, ms: 0, rgba: vec![9; 8] },
            Say::Image { width: 0, height: 0, ms: 0, rgba: vec![] },
            Say::Image { width: u32::MAX, height: u32::MAX, ms: 0, rgba: vec![9; 8] },
            Say::Video { at: 0, width: 3, height: 3, planes: vec![0; 13] },
        ] {
            let mut b = vec![];
            s.send(&mut b).unwrap();
            assert!(Say::read(&mut &b[..]).is_err(), "{s:?}");
        }
        let mut b = vec![];
        Say::Sound(vec![f32::NAN, 9.0]).send(&mut b).unwrap();
        assert_eq!(Say::read(&mut &b[..]).unwrap(), Say::Sound(vec![0.0, 1.0]));
        assert!(Say::read(&mut &[255, 255, 255, 255, 1][..]).is_err());
    }
}
