// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Colours, stored as plain sRGB components and blended the same way.

/// A colour with alpha. Components run from 0 to 1 and are not premultiplied.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const CLEAR: Self = Self::rgba(0.0, 0.0, 0.0, 0.0);
    pub const BLACK: Self = Self::rgba(0.0, 0.0, 0.0, 1.0);
    pub const WHITE: Self = Self::rgba(1.0, 1.0, 1.0, 1.0);

    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub fn from_u8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self::rgba(f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0, f32::from(a) / 255.0)
    }

    /// Reads `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`, without the leading `#`.
    pub fn from_hex(hex: &str) -> Option<Self> {
        if !hex.is_ascii() {
            return None;
        }
        let digit = |i: usize| hex.as_bytes().get(i).and_then(|c| (*c as char).to_digit(16)).map(|v| v as u8);
        let short = |i| digit(i).map(|v| v * 17);
        let long = |i: usize| Some(digit(i * 2)? * 16 + digit(i * 2 + 1)?);
        match hex.len() {
            3 => Some(Self::from_u8(short(0)?, short(1)?, short(2)?, 255)),
            4 => Some(Self::from_u8(short(0)?, short(1)?, short(2)?, short(3)?)),
            6 => Some(Self::from_u8(long(0)?, long(1)?, long(2)?, 255)),
            8 => Some(Self::from_u8(long(0)?, long(1)?, long(2)?, long(3)?)),
            _ => None,
        }
    }

    pub fn fade(self, by: f32) -> Self {
        Self { a: self.a * by, ..self }
    }

    pub fn is_clear(self) -> bool {
        self.a <= 0.001
    }

    /// Mixes two colours by the given shares, the way `color-mix(in srgb, …)` does.
    pub fn mix(self, share: f32, other: Self, other_share: f32) -> Self {
        let sum = share + other_share;
        if sum <= 0.0 {
            return Self::CLEAR;
        }
        let (p, q) = (share / sum, other_share / sum);
        let a = self.a * p + other.a * q;
        let scale = sum.min(1.0);
        if a <= 0.0 {
            return Self::CLEAR;
        }
        let ch = |x: f32, y: f32| (x * self.a * p + y * other.a * q) / a;
        Self::rgba(ch(self.r, other.r), ch(self.g, other.g), ch(self.b, other.b), a * scale)
    }

    /// Steps from this colour to another. `t` runs from 0 to 1.
    pub fn lerp(self, to: Self, t: f32) -> Self {
        self.mix(1.0 - t, to, t)
    }

    pub fn array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// Writes the colour as `#rrggbb`, leaving the alpha out.
    pub fn hex(self) -> String {
        let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        format!("#{:02x}{:02x}{:02x}", c(self.r), c(self.g), c(self.b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_hex() {
        assert_eq!(Color::from_hex("fff"), Some(Color::WHITE));
        assert_eq!(Color::from_hex("0000"), Some(Color::CLEAR));
        assert_eq!(Color::from_hex("3f8f3a").map(Color::hex).as_deref(), Some("#3f8f3a"));
        assert_eq!(Color::from_hex("12"), None);
        assert_eq!(Color::from_hex("é1"), None);
    }

    #[test]
    fn mixes_like_a_browser() {
        let half = Color::WHITE.mix(0.5, Color::CLEAR, 0.5);
        assert!((half.a - 0.5).abs() < 1e-6 && (half.r - 1.0).abs() < 1e-6);
    }
}
