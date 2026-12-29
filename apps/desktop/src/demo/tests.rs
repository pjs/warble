// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

use super::boards;
use super::screen;

const SIZE: (f32, f32) = (1440.0, 900.0);

/// Every state can be shown, and whatever it says to click is there.
#[test]
fn every_state_opens() {
    for name in boards::ALL {
        assert!(screen(name, SIZE, false).is_some(), "{name}");
    }
}

#[test]
fn menus_open() {
    for name in boards::ALL {
        let Some((_, Some(then))) = boards::board(name) else { continue };
        let s = screen(name, SIZE, false).unwrap();
        assert!(s.app.menu.is_some(), "{name}: {then:?}");
    }
}
