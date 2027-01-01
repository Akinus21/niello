//! Input-method bridge: auto-show the OSK on text focus.
//!
//! The compositor (niri) advertises
//! `zwp_input_method_manager_v2` and `zwp_text_input_manager_v3`
//! (verified live on the Ally, Dec 28, 2026: registry globals 24
//! and 23). wvkbd-mobintl 0.19.4 cannot consume that: it is a
//! layer-shell + virtual-keyboard client whose only visibility
//! interface is `--hidden` plus SIGUSR2/SIGUSR1 (see main.rs).
//! So Tongs itself becomes the seat's input method: this module
//! binds `zwp_input_method_manager_v2`, takes the
//! `zwp_input_method_v2` object for the seat, and translates its
//! activate/deactivate lifecycle into OSK show/hide requests.
//!
//! The bridge never commits text, never sets preedit and never
//! grabs the keyboard: it is a pure observer of the activation
//! state, so physical typing, wvkbd's virtual-keyboard input and
//! apps that don't speak text-input-v3 are all unaffected.
//!
//! Protocol state is double-buffered: Activate/Deactivate only
//! take effect at Done. The Wayland thread applies that rule and
//! emits a single [`ImFocusEvent`] per net focus transition. The
//! decision of what a transition *means* for the OSK lives in
//! [`ImTracker`], a pure state machine the daemon glue drives:
//!
//! - a text focus in shell mode shows the OSK (auto-owned show);
//! - losing text focus hides the OSK only when the bridge owns
//!   the current show — a manual show (View, Guide pairing,
//!   plugin) is never torn down by a blur, and a manual hide
//!   while a field is still focused is never overridden (no new
//!   Activate will arrive until focus actually changes);
//! - in game mode a text focus is recorded but never shows the
//!   OSK (fail-closed: if the mode later flips to shell with the
//!   field still focused, the OSK stays down until the next real
//!   focus transition rather than popping up on a guess).

use std::sync::mpsc::Sender;

/// A net text-focus transition, emitted by the Wayland thread
/// after the protocol's Done has applied the pending state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImFocusEvent {
    /// A text input became active (text field focused).
    Activated,
    /// The text input went away (blur, focus moved to non-text
    /// UI, field destroyed).
    Deactivated,
    /// The active field's content purpose changed (applied at
    /// Done, sent before the Activated of the same batch):
    /// `password` is true for password/PIN purposes. The OSK
    /// still shows for those fields — Steam does, and they
    /// need it most — but prediction is suppressed and
    /// nothing is learned from them (replication spec 3.8).
    Purpose { password: bool },
}

/// Pure ownership/decision state for auto-show. The daemon keeps
/// one in `Shared`, feeds it focus events plus the current mode
/// and OSK visibility, and performs the returned show/hide
/// through the same `osk_set` funnel as every manual path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImTracker {
    /// A text input is currently active for the seat.
    active: bool,
    /// The OSK is up because the bridge showed it. Only an
    /// auto-owned show is auto-hidden on blur.
    auto_shown: bool,
}

impl ImTracker {
    /// A net focus transition arrived. Returns `Some(show)` when
    /// the daemon should drive the OSK, `None` to leave it alone.
    ///
    /// `suppressed` is the Iron-overlay case (see
    /// [`iron_overlay_open`]): the focused app has one of its
    /// own pad-navigation overlays up, and the text claim comes
    /// from the overlay's entry. The focus is recorded, never
    /// shown for — and if a previous auto-owned show is still
    /// up (the overlay opened over a focused page field), it is
    /// taken down: the overlay, not the keyboard, owns the pad
    /// now. A manual show is never touched, as everywhere else
    /// in this tracker.
    /// `osk_window_state` is the OSK model's focus sub-state
    /// (spec 3.4 of the replication spec): true when the user
    /// has flipped the pad to the Window. It amends only the
    /// blur rule (transition T9): an auto-owned show whose
    /// user is mid-task in the window converts to manual
    /// ownership instead of hiding — clicking around the app
    /// must never dismiss the keyboard from under the task.
    pub fn on_focus(
        &mut self,
        focused: bool,
        shell_mode: bool,
        osk_shown: bool,
        suppressed: bool,
        osk_window_state: bool,
    ) -> Option<bool> {
        if focused {
            self.active = true;
            if suppressed {
                if self.auto_shown {
                    self.auto_shown = false;
                    if osk_shown {
                        return Some(false);
                    }
                }
                return None;
            }
            if shell_mode && !osk_shown {
                self.auto_shown = true;
                return Some(true);
            }
            // Already up (manual show owns it) or game mode
            // (recorded, never shown): leave the OSK alone.
            None
        } else {
            self.active = false;
            if self.auto_shown {
                self.auto_shown = false;
                if osk_window_state {
                    // T9: convert to manual ownership (the
                    // flag clear above is the conversion); the
                    // keyboard stays up for the window task.
                    return None;
                }
                if osk_shown {
                    return Some(false);
                }
            }
            None
        }
    }

    /// Record an OSK visibility transition that actually happened
    /// (any path, via `osk_set`). Any transition the bridge did
    /// not cause itself revokes auto ownership, as does any
    /// hide: from then on, blur must not touch the OSK.
    pub fn note_transition(&mut self, shown: bool, by_auto: bool) {
        if !by_auto || !shown {
            self.auto_shown = false;
        }
    }

    /// A text input is active for the seat (applied state).
    pub fn active(&self) -> bool {
        self.active
    }

    /// The current OSK show belongs to the bridge.
    pub fn auto_shown(&self) -> bool {
        self.auto_shown
    }
}

/// Whether Iron currently has a pad-navigation overlay up (its
/// command palette, settings, or find bar). Iron keeps a
/// per-surface marker file in `$XDG_RUNTIME_DIR` for each such
/// overlay (`iron-overlay-<surface>`; the names are a matched
/// pair with Iron's `overlay_marker` module) and removes it
/// when the overlay closes. While any marker exists,
/// text-input activations come from an overlay entry, not
/// from a field the user means to type into, so auto-show is
/// suppressed. Iron releases the settings marker while a
/// settings field is being edited (its text sub-state), so
/// genuine typing still shows the OSK exactly as before.
///
/// The marker alone is the test — deliberately no focused-app
/// condition. The first cut (6845b80) also required the
/// daemon's focused app to read as Iron, but while an overlay
/// is up the window-focus tracking reads NO focused app (the
/// overlay's grab blanks it; the profile resolution falls
/// back to Generic Desktop at the same moment), so the
/// condition could never hold in the very case it exists for.
/// Device proof, Dec 30, 2026: palette opened over a page
/// whose field had auto-shown the OSK; the palette marker
/// existed, focused_app read empty, and the OSK stayed up
/// over the palette. Iron is the markers' only writer and
/// removes them on close, so existence is a sound signal.
pub fn iron_overlay_open() -> bool {
    let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") else {
        return false;
    };
    any_iron_overlay_marker(std::path::Path::new(&dir))
}

/// The marker-existence half of [`iron_overlay_open`], split
/// out so tests can point it at a scratch directory.
fn any_iron_overlay_marker(base: &std::path::Path) -> bool {
    ["palette", "settings", "find"]
        .iter()
        .any(|s| base.join(format!("iron-overlay-{s}")).exists())
}

// ── Wayland input-method thread ───────────────────────────────

use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
};

struct ImState {
    tx: Sender<ImFocusEvent>,
    /// Last state applied at Done.
    applied: bool,
    /// State requested by Activate/Deactivate, applied at Done.
    pending: Option<bool>,
    /// Last purpose applied at Done (true = password-class).
    applied_password: bool,
    /// Purpose requested by ContentType, applied at Done.
    pending_password: Option<bool>,
    /// The compositor replaced us with another input method
    /// (the `unavailable` event): stop, don't fight for the seat.
    unavailable: bool,
}

impl ImState {
    fn done(&mut self) {
        if let Some(pw) = self.pending_password.take() {
            if pw != self.applied_password {
                self.applied_password = pw;
                let _ = self.tx.send(ImFocusEvent::Purpose { password: pw });
            }
        }
        if let Some(p) = self.pending.take() {
            if p != self.applied {
                self.applied = p;
                let ev = if p {
                    ImFocusEvent::Activated
                } else {
                    ImFocusEvent::Deactivated
                };
                let _ = self.tx.send(ev);
            }
        }
    }
}

/// Is this content purpose a password-class one (password or
/// PIN)? Unknown future values are treated as non-password.
fn is_password_purpose(
    purpose: wayland_client::WEnum<
        wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose,
    >,
) -> bool {
    use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose;
    matches!(
        purpose,
        wayland_client::WEnum::Value(ContentPurpose::Password)
            | wayland_client::WEnum::Value(ContentPurpose::Pin)
    )
}

impl Dispatch<ZwpInputMethodV2, ()> for ImState {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_input_method_v2::Event;
        match event {
            Event::Activate => state.pending = Some(true),
            Event::Deactivate => state.pending = Some(false),
            Event::ContentType { purpose, .. } => {
                state.pending_password = Some(is_password_purpose(purpose));
            }
            Event::Done { .. } => state.done(),
            Event::Unavailable => {
                eprintln!(
                    "tongs: imbridge: input method replaced by another \
                     client; auto-show disabled for this daemon run"
                );
                state.unavailable = true;
            }
            // Surrounding text, content type and change cause are
            // state we deliberately do not consume: the bridge
            // shows for every text purpose (passwords included —
            // they need the OSK most) and never composes text.
            _ => {}
        }
    }
}

impl Dispatch<wayland_client::protocol::wl_registry::WlRegistry,
    wayland_client::globals::GlobalListContents> for ImState
{
    fn event(
        _: &mut Self,
        _: &wayland_client::protocol::wl_registry::WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &wayland_client::globals::GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(ImState: ignore WlSeat);
wayland_client::delegate_noop!(ImState: ignore ZwpInputMethodManagerV2);

enum SessionEnd {
    /// Connection/protocol failure: reconnect after a pause.
    Retry,
    /// Replaced by another input method: stop for good.
    Stop,
}

fn run_session(tx: &Sender<ImFocusEvent>) -> SessionEnd {
    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(_) => return SessionEnd::Retry,
    };
    let (globals, mut queue) =
        match wayland_client::globals::registry_queue_init::<ImState>(&conn) {
            Ok(g) => g,
            Err(_) => return SessionEnd::Retry,
        };
    let qh = queue.handle();
    let seat: WlSeat = match globals.bind(&qh, 1..=9, ()) {
        Ok(s) => s,
        Err(_) => return SessionEnd::Retry,
    };
    let manager: ZwpInputMethodManagerV2 = match globals.bind(&qh, 1..=1, ()) {
        Ok(m) => m,
        Err(_) => {
            eprintln!(
                "tongs: imbridge: compositor does not advertise \
                 zwp_input_method_manager_v2; auto-show unavailable"
            );
            return SessionEnd::Stop;
        }
    };
    let _im = manager.get_input_method(&seat, &qh, ());
    let mut state = ImState {
        tx: tx.clone(),
        applied: false,
        pending: None,
        applied_password: false,
        pending_password: None,
        unavailable: false,
    };
    eprintln!("tongs: imbridge: input method bound; watching text focus");
    loop {
        if queue.blocking_dispatch(&mut state).is_err() {
            return SessionEnd::Retry;
        }
        if state.unavailable {
            return SessionEnd::Stop;
        }
    }
}

/// Spawn the input-method thread. It owns its own Wayland
/// connection (independent of the virtual-pointer actuator's),
/// reconnects after compositor restarts, and stops permanently
/// if another input method takes the seat. Events arrive on
/// `tx` as net, Done-applied focus transitions.
pub fn spawn(tx: Sender<ImFocusEvent>) {
    std::thread::Builder::new()
        .name("tongs-imbridge".into())
        .spawn(move || loop {
            match run_session(&tx) {
                SessionEnd::Retry => {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
                SessionEnd::Stop => break,
            }
        })
        .expect("spawn imbridge thread");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_in_shell_shows_and_blur_hides() {
        let mut t = ImTracker::default();
        assert_eq!(t.on_focus(true, true, false, false, false), Some(true));
        assert!(t.active());
        assert!(t.auto_shown());
        t.note_transition(true, true);
        assert_eq!(t.on_focus(false, true, true, false, false), Some(false));
        assert!(!t.auto_shown());
    }

    #[test]
    fn blur_in_window_state_converts_auto_show_to_manual() {
        // Spec 3.4 T9: the bridge showed the OSK; the user
        // flipped the pad to the Window and clicked around;
        // the blur that follows must not hide the keyboard —
        // the show converts to manual ownership instead.
        let mut t = ImTracker::default();
        assert_eq!(t.on_focus(true, true, false, false, false), Some(true));
        t.note_transition(true, true);
        assert_eq!(t.on_focus(false, true, true, false, true), None);
        assert!(!t.auto_shown(), "ownership converted to manual");
        // A later blur is inert, like any manual show's.
        assert_eq!(t.on_focus(false, true, true, false, false), None);
    }

    #[test]
    fn blur_does_not_hide_a_manual_show() {
        let mut t = ImTracker::default();
        // Field focuses while the OSK is already up manually:
        // the bridge must not claim ownership.
        assert_eq!(t.on_focus(true, true, true, false, false), None);
        assert!(!t.auto_shown());
        assert_eq!(t.on_focus(false, true, true, false, false), None);
    }

    #[test]
    fn manual_hide_while_focused_sticks() {
        let mut t = ImTracker::default();
        assert_eq!(t.on_focus(true, true, false, false, false), Some(true));
        t.note_transition(true, true);
        // User dismisses the OSK by hand mid-focus.
        t.note_transition(false, false);
        assert!(!t.auto_shown());
        // The eventual blur has nothing to do.
        assert_eq!(t.on_focus(false, true, false, false, false), None);
    }

    #[test]
    fn manual_show_takes_ownership_from_auto() {
        let mut t = ImTracker::default();
        assert_eq!(t.on_focus(true, true, false, false, false), Some(true));
        t.note_transition(true, true);
        // Any manual transition (here a re-show via toggle off/on
        // collapses to the hide) revokes ownership.
        t.note_transition(false, false);
        assert!(!t.auto_shown());
        assert_eq!(t.on_focus(false, true, false, false, false), None);
    }

    #[test]
    fn game_mode_focus_is_recorded_never_shown() {
        let mut t = ImTracker::default();
        assert_eq!(t.on_focus(true, false, false, false, false), None);
        assert!(t.active());
        assert!(!t.auto_shown());
        assert_eq!(t.on_focus(false, false, false, false, false), None);
    }

    #[test]
    fn suppressed_focus_is_recorded_never_shown() {
        let mut t = ImTracker::default();
        // An Iron overlay's entry claims text input: no show.
        assert_eq!(t.on_focus(true, true, false, true, false), None);
        assert!(t.active());
        assert!(!t.auto_shown());
        // The overlay closes and focus returns to a real field:
        // the next activation is unsuppressed and shows.
        assert_eq!(t.on_focus(false, true, false, true, false), None);
        assert_eq!(t.on_focus(true, true, false, false, false), Some(true));
    }

    #[test]
    fn suppressed_focus_takes_down_an_auto_owned_show() {
        let mut t = ImTracker::default();
        // Page field focused: the bridge showed the OSK.
        assert_eq!(t.on_focus(true, true, false, false, false), Some(true));
        t.note_transition(true, true);
        // The palette opens over it: its entry's activation is
        // suppressed, and the auto-owned show comes down — the
        // overlay owns the pad now.
        assert_eq!(t.on_focus(true, true, true, true, false), Some(false));
        assert!(!t.auto_shown());
    }

    #[test]
    fn suppressed_focus_never_touches_a_manual_show() {
        let mut t = ImTracker::default();
        // OSK up manually before the overlay opened.
        assert_eq!(t.on_focus(true, true, true, true, false), None);
        assert!(!t.auto_shown());
        assert_eq!(t.on_focus(false, true, true, true, false), None);
    }

    #[test]
    fn refocus_after_blur_shows_again() {
        let mut t = ImTracker::default();
        assert_eq!(t.on_focus(true, true, false, false, false), Some(true));
        t.note_transition(true, true);
        assert_eq!(t.on_focus(false, true, true, false, false), Some(false));
        t.note_transition(false, true);
        assert_eq!(t.on_focus(true, true, false, false, false), Some(true));
    }

    // (This test once carried a duplicated #[test] attribute,
    // which registered it twice; the two concurrent runs
    // shared this test's PID-named temp dir and raced on the
    // marker files. One registration is the fix.)
    #[test]
    fn marker_presence_is_the_whole_overlay_test() {
        // No focused-app input exists anymore: a marker file
        // in the runtime dir is, by itself, the overlay signal
        // (Dec 30, 2026 — the focus reading is blank exactly
        // while an overlay is up).
        let dir = std::env::temp_dir().join(format!(
            "tongs-imbridge-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!any_iron_overlay_marker(&dir));
        std::fs::write(dir.join("iron-overlay-palette"), "").unwrap();
        assert!(any_iron_overlay_marker(&dir));
        std::fs::remove_file(dir.join("iron-overlay-palette")).unwrap();
        assert!(!any_iron_overlay_marker(&dir));
        std::fs::write(dir.join("iron-overlay-settings"), "").unwrap();
        assert!(any_iron_overlay_marker(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn done_applies_only_net_transitions() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut s = ImState {
            tx,
            applied: false,
            pending: None,
            applied_password: false,
            pending_password: None,
            unavailable: false,
        };
        // Activate then Deactivate before Done: net nothing.
        s.pending = Some(true);
        s.pending = Some(false);
        s.done();
        assert!(rx.try_recv().is_err());
        // Activate + Done emits once; a repeated Done is silent.
        s.pending = Some(true);
        s.done();
        s.done();
        assert_eq!(rx.try_recv(), Ok(ImFocusEvent::Activated));
        assert!(rx.try_recv().is_err());
        // Deactivate + Done emits Deactivated.
        s.pending = Some(false);
        s.done();
        assert_eq!(rx.try_recv(), Ok(ImFocusEvent::Deactivated));
    }
}
