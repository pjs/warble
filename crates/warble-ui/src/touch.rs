// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What a finger does on a touch screen: it taps, scrolls, holds down for a menu, and pulls at sliders.

use winit::event::TouchPhase;

use crate::geom::Point;
use crate::ui::{Button, Event};

/// How far a finger may slip while it taps.
const SLIP: f32 = 10.0;
/// After this many seconds it is no tap any more, but asks for the menu.
const HOLD: f64 = 0.5;

/// The first finger on the screen. Others are left out.
#[derive(Clone, Copy, Debug)]
pub struct Finger {
    id: u64,
    from: Point,
    at: Point,
    since: f64,
    does: Does,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Does {
    Nothing,
    Scrolls,
    /// It holds on to something that goes along with it.
    Pulls,
}

/// Turns what a finger does into what a mouse would do. `pulls` says whether something at a point can be pulled along.
pub fn touch(
    finger: &mut Option<Finger>,
    (id, phase): (u64, TouchPhase),
    at: Point,
    now: f64,
    pulls: impl Fn(Point) -> bool,
) -> Vec<Event> {
    match (phase, finger.as_mut()) {
        (TouchPhase::Started, None) => {
            let does = if pulls(at) { Does::Pulls } else { Does::Nothing };
            *finger = Some(Finger { id, from: at, at, since: now, does });
            let mut out = vec![Event::Move(at)];
            if does == Does::Pulls {
                out.push(Event::Down(Button::Left, 1));
            }
            out
        }
        (TouchPhase::Moved, Some(f)) if f.id == id => {
            let by = Point::new(f.at.x - at.x, f.at.y - at.y);
            if f.does == Does::Nothing && (at.x - f.from.x).hypot(at.y - f.from.y) > SLIP {
                f.does = Does::Scrolls;
            }
            match f.does {
                Does::Nothing => vec![],
                Does::Pulls => {
                    f.at = at;
                    vec![Event::Move(at)]
                }
                Does::Scrolls => {
                    f.at = at;
                    vec![Event::Wheel(by, false)]
                }
            }
        }
        (TouchPhase::Ended | TouchPhase::Cancelled, Some(f)) if f.id == id => {
            let f = *f;
            *finger = None;
            let mut out = match f.does {
                Does::Pulls => vec![Event::Up(Button::Left)],
                Does::Nothing if phase == TouchPhase::Ended => {
                    let b = if now - f.since > HOLD { Button::Right } else { Button::Left };
                    vec![Event::Down(b, 1), Event::Up(b)]
                }
                _ => vec![],
            };
            // Nothing stays under a finger that is gone.
            out.push(Event::Leave);
            out
        }
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finger_taps_scrolls_holds_and_pulls() {
        let p = Point::new;
        let run = |steps: &[(u64, TouchPhase, Point, f64)], pulls: bool| {
            let mut f = None;
            let all = steps.iter().flat_map(|(id, t, at, now)| touch(&mut f, (*id, *t), *at, *now, |_| pulls));
            let all: Vec<String> = all.map(|e| format!("{e:?}")).collect();
            assert!(f.is_none());
            all.join(" ")
        };
        use TouchPhase::{Cancelled, Ended, Moved, Started};
        let text = |e: &[Event]| e.iter().map(|e| format!("{e:?}")).collect::<Vec<_>>().join(" ");
        let (at, left, right) = (p(50.0, 50.0), Button::Left, Button::Right);
        let tap = text(&[Event::Move(at), Event::Down(left, 1), Event::Up(left), Event::Leave]);
        assert_eq!(run(&[(1, Started, at, 0.0), (1, Moved, p(53.0, 51.0), 0.05), (1, Ended, at, 0.1)], false), tap);
        // A second finger changes nothing.
        let two = [(1, Started, at, 0.0), (2, Started, p(9.0, 9.0), 0.02), (2, Ended, at, 0.05), (1, Ended, at, 0.1)];
        assert_eq!(run(&two, false), tap);
        let menu = text(&[Event::Move(at), Event::Down(right, 1), Event::Up(right), Event::Leave]);
        assert_eq!(run(&[(1, Started, at, 0.0), (1, Ended, at, 0.8)], false), menu);
        let up =
            text(&[Event::Move(at), Event::Wheel(p(0.0, 20.0), false), Event::Wheel(p(0.0, 5.0), false), Event::Leave]);
        let moves = [(1, Started, at, 0.0), (1, Moved, p(50.0, 30.0), 0.1), (1, Moved, p(50.0, 25.0), 0.2)];
        assert_eq!(run(&[&moves[..], &[(1, Ended, p(50.0, 25.0), 0.3)]].concat(), false), up);
        let slid =
            text(&[Event::Move(at), Event::Down(left, 1), Event::Move(p(80.0, 50.0)), Event::Up(left), Event::Leave]);
        assert_eq!(run(&[(1, Started, at, 0.0), (1, Moved, p(80.0, 50.0), 0.1), (1, Ended, at, 0.2)], true), slid);
        assert_eq!(
            run(&[(1, Started, at, 0.0), (1, Cancelled, at, 0.1)], false),
            text(&[Event::Move(at), Event::Leave])
        );
    }
}
