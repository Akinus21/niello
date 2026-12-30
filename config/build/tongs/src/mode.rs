//! Mode state machine (spec Sections 6.4 item 1 and 7.1/7.2).
//!
//! Exactly two modes. SHELL: intercept PASS with the shell profile,
//! whose translated keyboard/mouse events flow to InputPlumber's
//! uinput targets while Guide/QuickAccess translate to D-Bus UI
//! events for Tongs. GAME: intercept PASS with the one-to-one game
//! profile, pad flows to the focused game, Guide-class button
//! intercepted by InputPlumber itself switches to ALL (the reclaim
//! path).
//!
//! SHELL is PASS, not ALL, on purpose (corrected Dec 23, 2026): in
//! InputPlumber 0.86.1's InterceptMode::Always, CompositeDevice::
//! write_event routes EVERY event to the D-Bus target devices only,
//! and the D-Bus target implements no keyboard/mouse capabilities,
//! so the shell profile's keyboard/mouse translations are silently
//! discarded and the pad can only ever fire D-Bus UI events. That
//! was the dead-pad root cause: buttons produced panel toggles but
//! no key or pointer ever reached an application. In PASS the
//! translated events reach the uinput targets, and the profile's
//! Guide/QuickAccess mappings (D-Bus capabilities) still land on
//! the D-Bus target, because write_event checks the capability
//! before the intercept mode.
//!
//! This module is pure logic: it takes events and a timestamp and
//! returns the actions the daemon must perform. All IO lives in the
//! daemon loop, so the arbitration policy is unit-testable.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Shell,
    Game,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Focus landed on a window classified as a game.
    FocusGame,
    /// Focus landed on anything else (app, launcher, lock, OSK).
    FocusShell,
    /// The reclaim button transition was observed (InputPlumber moved
    /// to ALL on its own in PASS mode, or the user pressed the shell
    /// home button while in shell mode).
    ReclaimPressed,
    /// User asked to return to the game from the shell (reclaim again).
    ReturnToGame,
    /// The focused game window closed.
    GameClosed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Set InputPlumber intercept mode: "PASS" (both modes; see the
    /// module docs for why shell mode is not "ALL").
    SetIntercept(&'static str),
    /// Load an InputPlumber profile by name.
    SetProfile(&'static str),
    /// Open the quick settings surface (reclaim landing, spec 7.4).
    OpenQuickSettings,
    /// Close shell surfaces and refocus the game window.
    RefocusGame,
    /// No-op marker used in tests.
    None,
}

pub const PROFILE_SHELL: &str = "niello-shell";
pub const PROFILE_GAME: &str = "niello-game";
/// The DualSense game profile (spec 6.2/6.8): identical
/// one-to-one mapping to PROFILE_GAME, but the virtual target
/// is InputPlumber's `ds5` instead of `xbox-series`. The Xbox
/// target has no gyro axes; the DS5 target exposes a Motion
/// Sensors evdev node (ABS_X/Y/Z accel + ABS_RX/RY/RZ gyro,
/// verified on device Dec 28, 2026), which is what Steam Input
/// needs for gyro aim. Selected per app via the 6.8 override
/// table's `virtual_target = "dualsense"`; the default stays
/// Xbox (spec 6.2 decision).
pub const PROFILE_GAME_DUALSENSE: &str = "niello-game-dualsense";

/// The game-mode profile for the focused game's virtual
/// target choice.
pub fn game_profile(dualsense: bool) -> &'static str {
    if dualsense {
        PROFILE_GAME_DUALSENSE
    } else {
        PROFILE_GAME
    }
}
/// The OSK step-mode profile (spec 6.7 amendment): held by the
/// reconciler while the OSK is shown and step mode is engaged,
/// above the keys layer and the mode profile, below capture.
pub const PROFILE_OSK: &str = "niello-osk";
/// The panel profile (audit gap 11, Dec 29, 2026): identical
/// to the base shell profile except the right trigger sends
/// Enter instead of a mouse Left click. Held by the
/// reconciler while one of the handheld plugin's panels holds
/// the shell's focus (the plugin service reports panel
/// open/close over D-Bus; see SetPanelOpen in main.rs), so in
/// a panel RT activates the item under the grid cursor —
/// exactly what A/Enter does — instead of clicking wherever
/// the pointer happens to be resting. Precedence in shell
/// mode: below capture and the OSK, above the keys layer.
pub const PROFILE_PANEL: &str = "niello-panel";
/// The keys layers (spec 8.8, Dec 28, 2026): extra shell-mode
/// profiles whose buttons are the desktop shortcut grid (Iron
/// layer, window layer, system layer, more layer). A layer is
/// not a Mode — the mode machine still arbitrates shell vs game;
/// the layer only chooses WHICH shell profile the reconciler
/// holds while in shell mode. Index 0 is the base shell
/// profile; indices 1..=4 are the keys layers.
pub const LAYER_PROFILES: [&str; 5] = [
    "niello-shell",
    "niello-keys",
    "niello-keys2",
    "niello-keys3",
    "niello-keys4",
];
pub const MAX_LAYER: u8 = 4;

/// Display names for the layer indices, aligned with
/// LAYER_PROFILES (names from niello-shortcut-mapping-v1.md).
/// Index 0 is the base shell profile; the layer indicator
/// (bar widget + change toast, Dec 28, 2026) renders these so
/// the name Gabriel sees always matches the profile Tongs
/// actually holds.
pub const LAYER_NAMES: [&str; 5] = ["Base", "Iron", "Windows", "System", "More"];

/// Display name for a layer index (clamped to the known range).
pub fn layer_name(layer: u8) -> &'static str {
    LAYER_NAMES[(layer as usize).min(LAYER_NAMES.len() - 1)]
}

/// Profile for a layer index (clamped to the known range).
pub fn layer_profile(layer: u8) -> &'static str {
    LAYER_PROFILES[(layer as usize).min(LAYER_PROFILES.len() - 1)]
}
pub const DEBOUNCE: Duration = Duration::from_millis(300);

#[derive(Debug)]
pub struct StateMachine {
    mode: Mode,
    /// A game window is currently focused (or was, before reclaim).
    game_focused: bool,
    pending: Option<(Mode, Instant)>,
}

impl Default for StateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl StateMachine {
    pub fn new() -> Self {
        StateMachine {
            mode: Mode::Shell,
            game_focused: false,
            pending: None,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn game_focused(&self) -> bool {
        self.game_focused
    }

    /// Feed an event. Returns the actions to perform now. Focus-driven
    /// transitions are debounced: they are recorded as pending and only
    /// applied by `tick` once DEBOUNCE has elapsed with no newer focus
    /// event (spec 7.2: flipping rapidly through the strip must not
    /// thrash profiles). Reclaim is never debounced.
    pub fn handle(&mut self, ev: Event, now: Instant) -> Vec<Action> {
        match ev {
            Event::FocusGame => {
                self.game_focused = true;
                self.pending = Some((Mode::Game, now));
                Vec::new()
            }
            Event::FocusShell => {
                self.game_focused = false;
                self.pending = Some((Mode::Shell, now));
                Vec::new()
            }
            Event::GameClosed => {
                self.game_focused = false;
                self.pending = None;
                self.enter(Mode::Shell)
            }
            Event::ReclaimPressed => {
                self.pending = None;
                match self.mode {
                    // In game mode the reclaim lands in the shell with
                    // quick settings open (spec 7.4 invariant).
                    Mode::Game => {
                        let mut v = self.enter(Mode::Shell);
                        v.push(Action::OpenQuickSettings);
                        v
                    }
                    // In shell mode reclaim is the home button: open
                    // quick settings, change nothing else.
                    Mode::Shell => vec![Action::OpenQuickSettings],
                }
            }
            Event::ReturnToGame => {
                self.pending = None;
                if self.game_focused {
                    let mut v = self.enter(Mode::Game);
                    v.push(Action::RefocusGame);
                    v
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// Apply a pending debounced transition whose time has come.
    pub fn tick(&mut self, now: Instant) -> Vec<Action> {
        if let Some((target, since)) = self.pending {
            if now.duration_since(since) >= DEBOUNCE {
                self.pending = None;
                if target != self.mode {
                    return self.enter(target);
                }
            }
        }
        Vec::new()
    }

    fn enter(&mut self, mode: Mode) -> Vec<Action> {
        if self.mode == mode {
            return Vec::new();
        }
        self.mode = mode;
        match mode {
            Mode::Shell => vec![
                Action::SetProfile(PROFILE_SHELL),
                Action::SetIntercept("PASS"),
            ],
            Mode::Game => vec![
                Action::SetProfile(PROFILE_GAME),
                Action::SetIntercept("PASS"),
            ],
        }
    }

    /// Failure posture (spec 6.4): if Tongs restarts, it must leave the
    /// pad usable. On startup the daemon forces game profile + PASS
    /// when a game is focused, shell profile + PASS otherwise; this
    /// returns the startup action set for a given focus state.
    pub fn startup_actions(game_focused: bool) -> Vec<Action> {
        let mut sm = StateMachine::new();
        sm.game_focused = game_focused;
        if game_focused {
            sm.enter(Mode::Game)
        } else {
            vec![
                Action::SetProfile(PROFILE_SHELL),
                Action::SetIntercept("PASS"),
            ]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_profile_follows_virtual_target() {
        assert_eq!(game_profile(false), PROFILE_GAME);
        assert_eq!(game_profile(true), PROFILE_GAME_DUALSENSE);
    }

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn focus_game_enters_game_mode_after_debounce() {
        let mut sm = StateMachine::new();
        let t = t0();
        assert!(sm.handle(Event::FocusGame, t).is_empty());
        assert_eq!(sm.mode(), Mode::Shell);
        let acts = sm.tick(t + DEBOUNCE + Duration::from_millis(1));
        assert_eq!(sm.mode(), Mode::Game);
        assert!(acts.contains(&Action::SetIntercept("PASS")));
        assert!(acts.contains(&Action::SetProfile(PROFILE_GAME)));
    }

    #[test]
    fn rapid_focus_flips_do_not_thrash() {
        let mut sm = StateMachine::new();
        let t = t0();
        sm.handle(Event::FocusGame, t);
        sm.handle(Event::FocusShell, t + Duration::from_millis(100));
        sm.handle(Event::FocusGame, t + Duration::from_millis(150));
        // 300 ms after the LAST focus event the game transition lands.
        assert!(sm.tick(t + Duration::from_millis(400)).is_empty());
        assert_eq!(sm.mode(), Mode::Shell);
        let acts = sm.tick(t + Duration::from_millis(460));
        assert_eq!(sm.mode(), Mode::Game);
        assert!(!acts.is_empty());
    }

    #[test]
    fn reclaim_from_game_lands_in_shell_with_quick_settings() {
        let mut sm = StateMachine::new();
        let t = t0();
        sm.handle(Event::FocusGame, t);
        sm.tick(t + DEBOUNCE + Duration::from_millis(1));
        assert_eq!(sm.mode(), Mode::Game);
        let acts = sm.handle(Event::ReclaimPressed, t + Duration::from_secs(1));
        assert_eq!(sm.mode(), Mode::Shell);
        assert!(acts.contains(&Action::SetIntercept("PASS")));
        assert!(acts.contains(&Action::OpenQuickSettings));
    }

    #[test]
    fn reclaim_in_shell_only_opens_quick_settings() {
        let mut sm = StateMachine::new();
        let acts = sm.handle(Event::ReclaimPressed, t0());
        assert_eq!(acts, vec![Action::OpenQuickSettings]);
        assert_eq!(sm.mode(), Mode::Shell);
    }

    #[test]
    fn return_to_game_requires_a_focused_game() {
        let mut sm = StateMachine::new();
        assert!(sm.handle(Event::ReturnToGame, t0()).is_empty());
        let t = t0();
        sm.handle(Event::FocusGame, t);
        sm.tick(t + DEBOUNCE + Duration::from_millis(1));
        sm.handle(Event::ReclaimPressed, t + Duration::from_secs(1));
        let acts = sm.handle(Event::ReturnToGame, t + Duration::from_secs(2));
        assert_eq!(sm.mode(), Mode::Game);
        assert!(acts.contains(&Action::RefocusGame));
    }

    #[test]
    fn game_close_forces_shell_immediately() {
        let mut sm = StateMachine::new();
        let t = t0();
        sm.handle(Event::FocusGame, t);
        sm.tick(t + DEBOUNCE + Duration::from_millis(1));
        let acts = sm.handle(Event::GameClosed, t + Duration::from_secs(1));
        assert_eq!(sm.mode(), Mode::Shell);
        assert!(acts.contains(&Action::SetIntercept("PASS")));
    }
}
