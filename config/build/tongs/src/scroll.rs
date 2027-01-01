//! Left-stick scrolling for the shell profile (Dec 31, 2026).
//!
//! Gabriel's report: the left stick scrolled up and down in
//! apps but not left and right. The mechanism behind the
//! vertical "scroll" was the niello-shell profile mapping the
//! stick directions to arrow KEYS (KeyUp/KeyDown): most
//! scrollable views follow arrow keys vertically, but
//! horizontally the same keys move a caret or do nothing —
//! arrow keys are not scroll events, cannot act on both axes
//! at once, and cannot be proportional.
//!
//! The fix gives the stick a real scroll path. The shell
//! profile now maps the four stick directions to
//! InputPlumber's built-in directional DBus actions
//! (ui_up / ui_down / ui_left / ui_right) — the only names an
//! axis source can deliver a value under (root-caused
//! Dec 29, 2026; see osk.rs stick_event) — so the daemon
//! receives the same continuous deflection stream the OSK
//! stepper consumes. This module turns that stream into
//! pointer scroll: each tick it converts the signed
//! deflection on each axis into a wl_pointer axis delta via
//! the virtual-pointer actuator (vpointer.rs), so both axes
//! scroll simultaneously and diagonally, at a rate
//! proportional to the push.
//!
//! Arbitration: the daemon only ticks this engine enabled in
//! shell mode, base layer, no panel open, capture off, and
//! the OSK DOWN. While the OSK is up the same events belong
//! to the OSK model (stepping) and this engine is halted, so
//! the stick never scrolls the app behind the keyboard. Game
//! profiles never map the stick to ui_*, so nothing arrives
//! in game mode. Panels apply their own profile (their stick
//! stays arrow keys for the panel cursor), which also means
//! the event stream stops when a panel opens; the freshness
//! window below is the backstop that halts scrolling within
//! ~140 ms if the stream ever stops mid-deflection (profile
//! swap, device loss) without a return-to-centre.
//!
//! This module is pure logic: events and timestamps in,
//! scroll deltas out. All IO lives in the daemon ticker.

use std::time::{Duration, Instant};

use crate::osk::Dir;

/// Deflection below this on an axis produces no scroll; the
/// ramp rescales from here to full deflection so the whole
/// remaining throw is usable speed range.
const ENGAGE: f64 = 0.22;

/// Scroll speed at full deflection, in wl_pointer axis units
/// per second (AxisSource::Continuous deltas, which GTK
/// treats as surface units — roughly pixels).
const MAX_SPEED: f64 = 900.0;

/// A direction's last reported deflection counts as current
/// for this long. InputPlumber streams value updates
/// continuously while the stick is off centre (and a fall to
/// ~0 as it returns), so a stale reading means the stream
/// stopped, not that the stick is held.
const FRESH: Duration = Duration::from_millis(140);

fn idx(d: Dir) -> usize {
    match d {
        Dir::Up => 0,
        Dir::Down => 1,
        Dir::Left => 2,
        Dir::Right => 3,
    }
}

/// What the daemon should emit after a tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Output {
    /// Nothing: no scroll, and none was in flight.
    Idle,
    /// One frame of scroll deltas (horizontal, vertical) in
    /// wl_pointer axis units; positive vertical is down,
    /// positive horizontal is right.
    Scroll(f64, f64),
    /// Scrolling just ended (release, gate closed, stream
    /// lost): emit axis_stop so clients end the scroll burst
    /// cleanly. Returned once per burst.
    Stop,
}

#[derive(Debug, Default)]
pub struct StickScroll {
    /// Last deflection reported per direction (0..=1).
    defl: [f64; 4],
    /// When each direction last reported.
    seen: [Option<Instant>; 4],
    /// A scroll burst is in flight (a Stop is owed when it
    /// ends).
    active: bool,
}

impl StickScroll {
    pub fn new() -> Self {
        Self::default()
    }

    /// One ui_* direction event: `value` is the stick's
    /// deflection along that direction, streamed by
    /// InputPlumber while the stick is off centre and falling
    /// to ~0 as it returns.
    pub fn event(&mut self, dir: Dir, value: f64, now: Instant) {
        let i = idx(dir);
        self.defl[i] = value.clamp(0.0, 1.0);
        self.seen[i] = Some(now);
    }

    /// Signed current deflection on one axis: the positive
    /// direction's magnitude minus the negative's, with stale
    /// readings (older than FRESH) read as centred.
    fn axis(&self, now: Instant, pos: Dir, neg: Dir) -> f64 {
        let get = |d: Dir| {
            let i = idx(d);
            match self.seen[i] {
                Some(t) if now.duration_since(t) <= FRESH => self.defl[i],
                _ => 0.0,
            }
        };
        get(pos) - get(neg)
    }

    /// Timer poll (the daemon calls this on its 20 ms
    /// cadence). `enabled` is the arbitration gate described
    /// in the module docs; while it is closed the engine
    /// forgets the stick and owes at most one Stop.
    pub fn tick(&mut self, now: Instant, dt: Duration, enabled: bool) -> Output {
        if !enabled {
            return self.halt();
        }
        // Deadzone + rescale: 0 at ENGAGE, 1 at full push.
        let ramp = |v: f64| {
            let a = v.abs();
            if a <= ENGAGE {
                0.0
            } else {
                v.signum() * (a - ENGAGE) / (1.0 - ENGAGE)
            }
        };
        let rx = ramp(self.axis(now, Dir::Right, Dir::Left));
        let ry = ramp(self.axis(now, Dir::Down, Dir::Up));
        if rx == 0.0 && ry == 0.0 {
            return self.halt();
        }
        self.active = true;
        let scale = MAX_SPEED * dt.as_secs_f64();
        Output::Scroll(rx * scale, ry * scale)
    }

    /// End any burst, forget the stick, and report whether a
    /// Stop is owed.
    fn halt(&mut self) -> Output {
        self.defl = [0.0; 4];
        self.seen = [None; 4];
        if self.active {
            self.active = false;
            Output::Stop
        } else {
            Output::Idle
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: Duration = Duration::from_millis(100);

    fn at(t: &Instant, ms: u64) -> Instant {
        *t + Duration::from_millis(ms)
    }

    #[test]
    fn below_engage_is_idle() {
        let t0 = Instant::now();
        let mut s = StickScroll::new();
        s.event(Dir::Down, 0.2, t0);
        assert_eq!(s.tick(at(&t0, 50), DT, true), Output::Idle);
    }

    #[test]
    fn full_deflection_scrolls_at_max_speed() {
        let t0 = Instant::now();
        let mut s = StickScroll::new();
        s.event(Dir::Down, 1.0, t0);
        match s.tick(at(&t0, 50), DT, true) {
            Output::Scroll(dx, dy) => {
                assert_eq!(dx, 0.0);
                assert!((dy - MAX_SPEED * 0.1).abs() < 1e-9, "dy={dy}");
            }
            other => panic!("expected Scroll, got {other:?}"),
        }
    }

    #[test]
    fn half_throw_is_half_speed() {
        // (0.61 - ENGAGE) / (1 - ENGAGE) == 0.5 of full speed.
        let t0 = Instant::now();
        let mut s = StickScroll::new();
        s.event(Dir::Right, 0.61, t0);
        match s.tick(at(&t0, 50), DT, true) {
            Output::Scroll(dx, dy) => {
                assert!((dx - MAX_SPEED * 0.05).abs() < 1e-9, "dx={dx}");
                assert_eq!(dy, 0.0);
            }
            other => panic!("expected Scroll, got {other:?}"),
        }
    }

    #[test]
    fn diagonal_scrolls_both_axes_at_once() {
        let t0 = Instant::now();
        let mut s = StickScroll::new();
        s.event(Dir::Right, 0.9, t0);
        s.event(Dir::Down, 0.9, t0);
        match s.tick(at(&t0, 50), DT, true) {
            Output::Scroll(dx, dy) => {
                assert!(dx > 0.0 && dy > 0.0, "dx={dx} dy={dy}");
                assert!((dx - dy).abs() < 1e-9, "dx={dx} dy={dy}");
            }
            other => panic!("expected Scroll, got {other:?}"),
        }
    }

    #[test]
    fn opposing_directions_cancel() {
        let t0 = Instant::now();
        let mut s = StickScroll::new();
        s.event(Dir::Left, 0.8, t0);
        s.event(Dir::Right, 0.8, t0);
        assert_eq!(s.tick(at(&t0, 50), DT, true), Output::Idle);
    }

    #[test]
    fn up_and_left_are_negative() {
        let t0 = Instant::now();
        let mut s = StickScroll::new();
        s.event(Dir::Up, 1.0, t0);
        s.event(Dir::Left, 1.0, t0);
        match s.tick(at(&t0, 50), DT, true) {
            Output::Scroll(dx, dy) => assert!(dx < 0.0 && dy < 0.0),
            other => panic!("expected Scroll, got {other:?}"),
        }
    }

    #[test]
    fn release_stops_once() {
        let t0 = Instant::now();
        let mut s = StickScroll::new();
        s.event(Dir::Down, 1.0, t0);
        assert!(matches!(s.tick(at(&t0, 50), DT, true), Output::Scroll(..)));
        // Streamed return to centre.
        s.event(Dir::Down, 0.0, at(&t0, 80));
        assert_eq!(s.tick(at(&t0, 100), DT, true), Output::Stop);
        assert_eq!(s.tick(at(&t0, 150), DT, true), Output::Idle);
    }

    #[test]
    fn stale_stream_stops() {
        // No return-to-centre event ever arrives (profile
        // swapped mid-hold): freshness expiry ends the burst.
        let t0 = Instant::now();
        let mut s = StickScroll::new();
        s.event(Dir::Down, 1.0, t0);
        assert!(matches!(s.tick(at(&t0, 50), DT, true), Output::Scroll(..)));
        let late = at(&t0, 50) + FRESH + Duration::from_millis(10);
        assert_eq!(s.tick(late, DT, true), Output::Stop);
    }

    #[test]
    fn gate_closing_stops_and_forgets() {
        let t0 = Instant::now();
        let mut s = StickScroll::new();
        s.event(Dir::Down, 1.0, t0);
        assert!(matches!(s.tick(at(&t0, 50), DT, true), Output::Scroll(..)));
        // OSK opens mid-hold: the gate closes.
        assert_eq!(s.tick(at(&t0, 80), DT, false), Output::Stop);
        assert_eq!(s.tick(at(&t0, 100), DT, false), Output::Idle);
        // The gate reopens with no fresh event since the
        // close: the wiped state must not resurrect the
        // scroll on its own.
        assert_eq!(s.tick(at(&t0, 120), DT, true), Output::Idle);
        // But the stream is still live (the OSK profile
        // streams the same names, and the daemon feeds this
        // engine unconditionally), so a stick still held when
        // the OSK hides scrolls again from the next event.
        s.event(Dir::Down, 1.0, at(&t0, 130));
        assert!(matches!(
            s.tick(at(&t0, 150), DT, true),
            Output::Scroll(..)
        ));
    }
}
