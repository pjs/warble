// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! QR codes, and passphrases made of plain words.

use std::cell::RefCell;
use std::rc::Rc;

use qrcodegen::{QrCode, QrCodeEcc};

type Cells = Rc<Vec<Vec<bool>>>;

/// The dark squares of a QR code, row by row. The last few are kept, since a screen asks for the same one again and again.
pub fn qr(text: &str) -> Cells {
    thread_local!(static LAST: RefCell<Vec<(String, Cells)>> = const { RefCell::new(Vec::new()) });
    if let Some(c) = LAST.with_borrow(|l| l.iter().find(|(t, _)| t == text).map(|(_, c)| c.clone())) {
        return c;
    }
    let cells = match QrCode::encode_text(text, QrCodeEcc::Low) {
        Ok(q) => (0..q.size()).map(|y| (0..q.size()).map(|x| q.get_module(x, y)).collect()).collect(),
        Err(_) => Vec::new(),
    };
    let cells = Rc::new(cells);
    LAST.with_borrow_mut(|l| {
        if l.len() >= 4 {
            l.remove(0);
        }
        l.push((text.to_owned(), cells.clone()));
    });
    cells
}

/// Words picked at random from the list that recovery codes use. Each one adds 11 bits.
pub fn passphrase(words: usize) -> String {
    let list = bip39::Language::English.word_list();
    let mut out = Vec::new();
    for _ in 0..words {
        let mut two = [0; 2];
        if getrandom::fill(&mut two).is_err() {
            return String::new();
        }
        out.push(list[usize::from(u16::from_le_bytes(two)) % list.len()]);
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_codes() {
        let c = qr("https://pjs.github.io/warble/#room/q7Zk2vXn9TfR");
        assert!(c.len() >= 21 && c.iter().all(|r| r.len() == c.len()));
        assert!(c[0][0] && c[6][6] && !c[7][7]);
        assert_eq!(passphrase(5).split(' ').count(), 5);
        assert_ne!(passphrase(5), passphrase(5));
    }
}
