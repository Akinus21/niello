//! InputPlumber's DBus vocabulary and the daemon's
//! context-gated translations over it (vocabulary audit,
//! Jan 1, 2027).
//!
//! InputPlumber 0.86.1's DBus target device can emit ONLY the
//! 25 names in [`VOCABULARY`] — the set its TargetCapabilities
//! property advertises, read back live from the Ally. A profile
//! mapping that targets `dbus:<anything else>` loads silently
//! and is never emitted: the button is dead on the physical
//! pad, with no error anywhere. That one mechanism produced
//! the dead OSK badge row (fixed in 125a2bd), Gabriel's dead
//! per-app D-Pad/Menu bindings, the unreachable keys layers
//! 2–4, the dead press-to-capture, and the unreachable
//! `ui_lock` handler.
//!
//! The remediation gives every internal daemon event an
//! emittable transport name per CONTEXT and translates in the
//! daemon, gated on the applied profile exactly the way
//! `osk_vocab_event` is gated on the OSK being shown. Contexts
//! are mutually exclusive by construction (one applied profile
//! at a time), so a name may carry different meanings in
//! different contexts; within one context every name is used
//! at most once. The tables here are the single source for
//! those meanings: the shipped profiles emit the names, the
//! daemon translates them, and the tests pin the pairing.

/// The 25 event names InputPlumber 0.86.1's DBus target
/// device can emit (TargetCapabilities, read back live from
/// the Ally, Jan 1, 2027; the same 25 `ui_*` strings are the
/// only ones present in the inputplumber binary).
pub const VOCABULARY: &[&str] = &[
    "ui_accept",
    "ui_action",
    "ui_back",
    "ui_context",
    "ui_down",
    "ui_guide",
    "ui_l1",
    "ui_l2",
    "ui_l3",
    "ui_left",
    "ui_osk",
    "ui_option",
    "ui_quick",
    "ui_quick2",
    "ui_r1",
    "ui_r2",
    "ui_r3",
    "ui_right",
    "ui_screenshot",
    "ui_select",
    "ui_touch",
    "ui_up",
    "ui_volume_down",
    "ui_volume_mute",
    "ui_volume_up",
];

/// True when `name` is one of the 25 emittable DBus names.
pub fn is_vocabulary(name: &str) -> bool {
    VOCABULARY.contains(&name)
}

/// The keyboard capability names InputPlumber 0.86.1's
/// keyboard target device advertises (TargetCapabilities,
/// read back live from the Ally, Jan 1, 2027). A profile that
/// targets `keyboard:<anything else>` fails to load that
/// mapping with an "Invalid keyboard string" error from
/// InputPlumber and the control is dead — the class that
/// killed niello-hearth's `KeyMenu` / `KeyBackSpace` entries.
/// Used by the profile tripwire and by `Target::parse`, so a
/// malformed keyboard target is refused at bind time instead
/// of dying silently on the pad.
pub const KEYBOARD_CAPABILITIES: &[&str] = &[
    "Key0",
    "Key1",
    "Key102nd",
    "Key2",
    "Key3",
    "Key4",
    "Key5",
    "Key6",
    "Key7",
    "Key8",
    "Key9",
    "KeyA",
    "KeyAgain",
    "KeyApostrophe",
    "KeyB",
    "KeyBack",
    "KeyBackslash",
    "KeyBackspace",
    "KeyBlue",
    "KeyBrightnessDown",
    "KeyBrightnessUp",
    "KeyC",
    "KeyCalc",
    "KeyCapslock",
    "KeyComma",
    "KeyCompose",
    "KeyCopy",
    "KeyCut",
    "KeyD",
    "KeyDelete",
    "KeyDot",
    "KeyDown",
    "KeyE",
    "KeyEdit",
    "KeyEjectCD",
    "KeyEnd",
    "KeyEnter",
    "KeyEqual",
    "KeyEsc",
    "KeyExit",
    "KeyF",
    "KeyF1",
    "KeyF10",
    "KeyF11",
    "KeyF12",
    "KeyF13",
    "KeyF14",
    "KeyF15",
    "KeyF16",
    "KeyF17",
    "KeyF18",
    "KeyF19",
    "KeyF2",
    "KeyF20",
    "KeyF21",
    "KeyF22",
    "KeyF23",
    "KeyF24",
    "KeyF3",
    "KeyF4",
    "KeyF5",
    "KeyF6",
    "KeyF7",
    "KeyF8",
    "KeyF9",
    "KeyFind",
    "KeyForward",
    "KeyFront",
    "KeyG",
    "KeyGrave",
    "KeyGreen",
    "KeyH",
    "KeyHanja",
    "KeyHelp",
    "KeyHenkan",
    "KeyHiragana",
    "KeyHome",
    "KeyI",
    "KeyInfo",
    "KeyInsert",
    "KeyJ",
    "KeyK",
    "KeyKatakana",
    "KeyKatakanaHiragana",
    "KeyKp0",
    "KeyKp1",
    "KeyKp2",
    "KeyKp3",
    "KeyKp4",
    "KeyKp5",
    "KeyKp6",
    "KeyKp7",
    "KeyKp8",
    "KeyKp9",
    "KeyKpAsterisk",
    "KeyKpComma",
    "KeyKpDot",
    "KeyKpEnter",
    "KeyKpEqual",
    "KeyKpJpComma",
    "KeyKpLeftParen",
    "KeyKpMinus",
    "KeyKpPlus",
    "KeyKpRightParen",
    "KeyKpSlash",
    "KeyL",
    "KeyLeft",
    "KeyLeftAlt",
    "KeyLeftBrace",
    "KeyLeftCtrl",
    "KeyLeftMeta",
    "KeyLeftShift",
    "KeyM",
    "KeyMinus",
    "KeyMuhenkan",
    "KeyMute",
    "KeyN",
    "KeyNextSong",
    "KeyNumlock",
    "KeyO",
    "KeyOk",
    "KeyOpen",
    "KeyP",
    "KeyPageDown",
    "KeyPageUp",
    "KeyPaste",
    "KeyPause",
    "KeyPlayPause",
    "KeyPower",
    "KeyPreviousSong",
    "KeyProg1",
    "KeyProg2",
    "KeyProg3",
    "KeyProg4",
    "KeyProps",
    "KeyQ",
    "KeyR",
    "KeyRed",
    "KeyRefresh",
    "KeyRight",
    "KeyRightAlt",
    "KeyRightBrace",
    "KeyRightCtrl",
    "KeyRightMeta",
    "KeyRightShift",
    "KeyRo",
    "KeyRootMenu",
    "KeyS",
    "KeyScrollDown",
    "KeyScrollLock",
    "KeyScrollUp",
    "KeySemicolon",
    "KeySlash",
    "KeySleep",
    "KeySpace",
    "KeyStop",
    "KeyStopCD",
    "KeySysrq",
    "KeyT",
    "KeyTab",
    "KeyU",
    "KeyUndo",
    "KeyUp",
    "KeyV",
    "KeyVolumeDown",
    "KeyVolumeUp",
    "KeyW",
    "KeyWww",
    "KeyX",
    "KeyY",
    "KeyYellow",
    "KeyYen",
    "KeyZ",
    "KeyZenkakuhankaku",
];

/// True when `name` is a keyboard capability InputPlumber
/// 0.86.1's keyboard target can emit.
pub fn is_keyboard_capability(name: &str) -> bool {
    KEYBOARD_CAPABILITIES.contains(&name)
}

/// Which applied-profile context a pad event arrived in. The
/// daemon computes this from its own state (mode, layer,
/// panel, resolved base profile); the translation tables are
/// keyed by it. Contexts are mutually exclusive because
/// exactly one profile is applied at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Context {
    /// niello-shell or a shell-derived profile (a doctor
    /// per-app copy, a user profile) is the applied base at
    /// layer 0. Carries Gabriel's own D-Pad/Menu bindings.
    ShellDerived,
    /// niello-keys is applied — as an app's base (Iron) or as
    /// layer 1 over any base.
    KeysBase,
    /// niello-hearth is the applied base at layer 0.
    Hearth,
    /// A keys layer profile (niello-keys2/3/4) is applied;
    /// the payload is the layer index (2..=4).
    KeysLayer(u8),
    /// The panel profile (niello-panel) is applied.
    Panel,
    /// Anything else (OSK, game profiles, no shell mode):
    /// no translation.
    Other,
}

/// What a translated vocabulary event means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Translated {
    /// Continue dispatch with this internal event name: a
    /// catalogue event (resolved through `actions::by_event`)
    /// or a layer event (`ui_layer` / `ui_layer_next`, fed to
    /// `handle_layer_event`).
    Event(&'static str),
    /// Emit one key through the daemon's key sender (an xkb
    /// keysym name for wtype, e.g. "Return"). Press edge
    /// only. Used where InputPlumber cannot carry the key at
    /// all (the Menu keysym) or cannot carry it from the
    /// source that needs it (trigger sources, see below).
    Key(&'static str),
    /// Emit a modifier+key chord through the daemon's key
    /// sender: (wtype modifier tokens, xkb keysym). Press
    /// edge only. niello-keys' trigger bindings live here:
    /// a trigger source's keyboard targets are never emitted
    /// by InputPlumber 0.86.1 (Gabriel's witnessed presses,
    /// Jan 1, 2027 — RT/LT produced nothing at all, not even
    /// a collapsed chord), so the triggers emit DBus names
    /// and the daemon sends the chords itself.
    Chord(&'static [&'static str], &'static str),
}

/// Gabriel's shell bindings (audit item 1): the five
/// catalogue actions his D-Pad and Menu carry in every
/// shell-derived profile, on the transport names his shell
/// copy and its doctor-propagated copies now emit.
const SHELL_ACTIONS: &[(&str, &str)] = &[
    ("ui_select", "niri_focus_workspace_up"),
    ("ui_touch", "niri_focus_workspace_down"),
    ("ui_quick2", "niri_focus_column_left"),
    ("ui_accept", "niri_focus_column_right"),
    ("ui_option", "msg_settings_open"),
];

/// Keys layers 2–4 action tables (audit item 5): per layer,
/// the transport name each button/trigger emits and the
/// catalogue event it means. The layers are mutually
/// exclusive contexts, so the name pool is reused per layer.
/// Deliberately NOT used in any layer table: ui_guide /
/// ui_quick (global handlers in every layer), ui_action and
/// the directionals (consumed by the OSK/scroll routing
/// before translation), ui_l3 (the dispatcher's L3 split),
/// ui_osk (Select keeps its OSK-toggle meaning in layers
/// 1–2), ui_select / ui_touch (the layer controls), ui_r3
/// (the picker's Lock transport, valid in every context).
/// The stick rows cannot ride this table (axis sources can
/// only emit the directionals, which are consumed early);
/// they ride the catalogue chord transport (chords.rs) as
/// keyboard targets in the profiles instead.
const LAYER_ACTIONS: &[(u8, &str, &str)] = &[
    // Layer 2 (niello-keys2, Windows): R3 keeps its native
    // ui_screenshot and Select its ui_osk; neither is a
    // table entry.
    (2, "ui_accept", "niri_maximize_column"),
    (2, "ui_back", "niri_fullscreen_window"),
    (2, "ui_context", "niri_toggle_window_floating"),
    (2, "ui_option", "niri_toggle_column_tabbed_display"),
    (2, "ui_volume_up", "niri_focus_window_up"),
    (2, "ui_volume_down", "niri_focus_window_down"),
    (2, "ui_quick2", "niri_move_column_left"),
    (2, "ui_volume_mute", "niri_move_column_right"),
    (2, "ui_l1", "niri_consume_or_expel_window_left"),
    (2, "ui_r1", "niri_consume_or_expel_window_right"),
    (2, "ui_l2", "niri_set_column_width_sub10pct"),
    (2, "ui_r2", "niri_set_column_width_add10pct"),
    // Layer 3 (niello-keys3, System): Y keeps its keyboard
    // chord (Meta+N) and Guide/Quick their keyboard chords
    // in the profile; R3 rides the chord transport.
    (3, "ui_option", "msg_window_switcher"),
    (3, "ui_accept", "msg_session_lock"),
    (3, "ui_back", "msg_panel_toggle_control_center"),
    (3, "ui_context", "msg_notification_dnd_toggle"),
    (3, "ui_volume_up", "msg_volume_up"),
    (3, "ui_volume_down", "msg_volume_down"),
    (3, "ui_volume_mute", "msg_media_previous"),
    (3, "ui_quick2", "msg_media_next"),
    (3, "ui_l1", "msg_brightness_down"),
    (3, "ui_r1", "msg_brightness_up"),
    (3, "ui_l2", "msg_volume_mute"),
    (3, "ui_r2", "msg_media_toggle"),
    // Layer 4 (niello-keys4, More): Guide/Quick are the
    // global ui_guide / ui_quick again (the niri_quit /
    // power-off-monitors remap stays refused — global means
    // global); Select keeps its keyboard chord; R3 rides
    // the chord transport.
    (4, "ui_accept", "niri_move_window_up"),
    (4, "ui_back", "niri_move_window_down"),
    (4, "ui_context", "niri_consume_window_into_column"),
    (4, "ui_option", "niri_expel_window_from_column"),
    (4, "ui_volume_up", "niri_center_column"),
    (4, "ui_volume_down", "niri_center_visible_columns"),
    (4, "ui_volume_mute", "niri_move_column_to_first"),
    (4, "ui_quick2", "niri_move_column_to_last"),
    (4, "ui_l1", "niri_maximize_window_to_edges"),
    (4, "ui_r1", "niri_expand_column_to_available_width"),
    (4, "ui_l2", "niri_reset_window_height"),
    (4, "ui_r2", "niri_screenshot_screen"),
];

/// The layer controls (audit item 2), shared by every
/// keys-scheme context (niello-keys as base or layer 1,
/// niello-keys2/3/4, niello-hearth): L3 and Menu emit these
/// two transport names, and the daemon feeds the internal
/// layer events to `handle_layer_event`. This is what makes
/// the 14eab85 L3 tap-close real on hardware.
fn layer_control(event: &str) -> Option<Translated> {
    Some(match event {
        "ui_select" => Translated::Event("ui_layer"),
        "ui_touch" => Translated::Event("ui_layer_next"),
        _ => return None,
    })
}

/// Translate one vocabulary event in the given context.
/// Returns None when the event has no transported meaning
/// here (the dispatcher then continues with the original
/// event: global handlers, native names, the fallthrough
/// action map).
pub fn translate(ctx: Context, event: &str) -> Option<Translated> {
    match ctx {
        Context::ShellDerived => SHELL_ACTIONS
            .iter()
            .find(|(name, _)| *name == event)
            .map(|(_, ev)| Translated::Event(ev)),
        Context::KeysBase => {
            if let Some(t) = layer_control(event) {
                return Some(t);
            }
            // niello-keys' triggers (audit item 9): the
            // chords Iron binds to LT/RT, sent by the daemon
            // because InputPlumber never emits a trigger
            // source's keyboard targets.
            Some(match event {
                "ui_l2" => Translated::Chord(&["ctrl"], "backslash"),
                "ui_r2" => Translated::Chord(&["ctrl"], "i"),
                _ => return None,
            })
        }
        Context::Hearth => {
            if let Some(t) = layer_control(event) {
                return Some(t);
            }
            // Hearth's trigger keys and its Menu key
            // (audit item 9 + the KeyMenu defect): RT
            // confirms, LT pages, Menu opens the action
            // sheet. None of these can ride InputPlumber
            // keyboard targets — the triggers because of
            // the trigger-source defect, Menu because
            // "KeyMenu" is not an InputPlumber keyboard
            // capability at all — so the daemon sends the
            // keys itself.
            Some(match event {
                "ui_r2" => Translated::Key("Return"),
                "ui_l2" => Translated::Key("Page_Down"),
                "ui_option" => Translated::Key("Menu"),
                _ => return None,
            })
        }
        Context::KeysLayer(layer) => {
            if let Some(t) = layer_control(event) {
                return Some(t);
            }
            LAYER_ACTIONS
                .iter()
                .find(|(l, name, _)| *l == layer && *name == event)
                .map(|(_, _, ev)| Translated::Event(ev))
        }
        Context::Panel => match event {
            // niello-panel's RT (audit item 9): Enter,
            // sent by the daemon; the profile's old
            // trigger->keyboard target was never emitted.
            "ui_r2" => Some(Translated::Key("Return")),
            _ => None,
        },
        Context::Other => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vocabulary_is_the_live_25() {
        assert_eq!(VOCABULARY.len(), 25);
        for name in VOCABULARY {
            assert!(name.starts_with("ui_"), "{name}");
        }
        // The internal names that must NEVER be emitted by a
        // profile (they exist only inside the daemon).
        for internal in ["ui_layer", "ui_layer_next", "ui_lock", "ui_osk_shift"] {
            assert!(!is_vocabulary(internal), "{internal}");
        }
    }

    #[test]
    fn keyboard_capabilities_match_the_live_list() {
        assert_eq!(KEYBOARD_CAPABILITIES.len(), 174);
        assert!(is_keyboard_capability("KeyBackspace"));
        assert!(is_keyboard_capability("KeyF13"));
        // The two hearth defects (Jan 1, 2027): these strings
        // are NOT capabilities and must stay out.
        assert!(!is_keyboard_capability("KeyBackSpace"));
        assert!(!is_keyboard_capability("KeyMenu"));
        // The picker's spelling differed from the device's:
        // the capability is KeyCapslock, not KeyCapsLock.
        assert!(!is_keyboard_capability("KeyCapsLock"));
    }

    #[test]
    fn tables_only_use_vocabulary_names_and_real_catalogue_events() {
        for (name, ev) in SHELL_ACTIONS {
            assert!(is_vocabulary(name), "shell table name {name}");
            assert!(
                crate::actions::by_event(ev).is_some(),
                "shell table event {ev} is not a catalogue event"
            );
        }
        let mut seen: Vec<(u8, &str)> = Vec::new();
        for (layer, name, ev) in LAYER_ACTIONS {
            assert!(is_vocabulary(name), "layer {layer} name {name}");
            assert!(
                crate::actions::by_event(ev).is_some(),
                "layer {layer} event {ev} is not a catalogue event"
            );
            assert!(
                !seen.contains(&(*layer, name)),
                "layer {layer} reuses {name} twice"
            );
            seen.push((*layer, name));
            // Reserved names stay out of the layer tables.
            assert!(
                !matches!(
                    *name,
                    "ui_guide"
                        | "ui_quick"
                        | "ui_action"
                        | "ui_l3"
                        | "ui_r3"
                        | "ui_up"
                        | "ui_down"
                        | "ui_left"
                        | "ui_right"
                        | "ui_select"
                        | "ui_touch"
                ),
                "layer {layer} table claims reserved name {name}"
            );
        }
    }

    #[test]
    fn translation_is_context_gated() {
        // Gabriel's D-Up means focus-workspace-up ONLY in a
        // shell-derived profile; the same transport name is
        // the layer exit in a keys context.
        assert_eq!(
            translate(Context::ShellDerived, "ui_select"),
            Some(Translated::Event("niri_focus_workspace_up"))
        );
        assert_eq!(
            translate(Context::KeysBase, "ui_select"),
            Some(Translated::Event("ui_layer"))
        );
        assert_eq!(
            translate(Context::KeysLayer(3), "ui_select"),
            Some(Translated::Event("ui_layer"))
        );
        // And nothing translates outside its context.
        assert_eq!(translate(Context::Other, "ui_select"), None);
        assert_eq!(translate(Context::Panel, "ui_select"), None);
        assert_eq!(
            translate(Context::ShellDerived, "ui_l2"),
            None,
            "shell context has no trigger translation"
        );
        assert_eq!(
            translate(Context::KeysLayer(2), "ui_r2"),
            Some(Translated::Event("niri_set_column_width_add10pct"))
        );
        assert_eq!(
            translate(Context::KeysLayer(4), "ui_r2"),
            Some(Translated::Event("niri_screenshot_screen"))
        );
    }
}
