//! The catalogue chord transport (vocabulary audit item 6,
//! Jan 1, 2027).
//!
//! The action catalogue has 330 entries and InputPlumber's
//! DBus vocabulary has 25 names, so catalogue actions can
//! never ride `dbus:` targets from the physical pad. They
//! ride chords instead: Tongs owns a reserved block of niri
//! keybinds on otherwise-unused chords (rendered by
//! [`render_kdl`], shipped as tongs-chords.kdl and included
//! by the niri config), each bind spawns `tongs action
//! <spec>`, and a profile binding for a catalogue action is
//! written as the action's chord in plain `keyboard:`
//! targets — a transport InputPlumber is not
//! vocabulary-limited on.
//!
//! The assignment is deterministic: catalogue specs sorted
//! lexicographically, chords taken from the pool in order.
//! The pool is built from keys no shipped Niello bind and no
//! sane application uses: F13–F24 with any modifier set,
//! F1–F12 with three or more modifiers, letters with three
//! heavy modifier sets, digits with two Alt-bearing sets,
//! and a final letter tier on Ctrl+Shift+Super minus the
//! four letters the shipped desktop config already binds
//! there. Known collisions with the shipped niri configs
//! are excluded in [`excluded`]; the tripwire test also
//! scans the shipped kdl files when it can find them, so a
//! future bind that lands on a pool chord fails the test
//! suite instead of silently shadowing a transport chord.
//!
//! Stability note: the assignment is a pure function of the
//! catalogue's spec set. Adding a catalogue entry renumbers
//! the chords after its sort position; catalogue changes
//! ship with the image (the catalogue is generated from the
//! pinned niri / Noctalia versions), and the kdl block is
//! regenerated from the same assignment, so profiles and
//! binds can only drift if one is updated without the
//! other — the tripwire pins the checked-in kdl to the
//! assignment for exactly that reason.

use std::collections::HashMap;
use std::sync::OnceLock;

pub const MOD_CTRL: u8 = 1;
pub const MOD_ALT: u8 = 2;
pub const MOD_SHIFT: u8 = 4;
pub const MOD_META: u8 = 8;

/// One reserved chord: a modifier bitmask (MOD_* bits) and
/// the non-modifier key, as an InputPlumber keyboard
/// capability name (e.g. "KeyF13", "KeyA", "Key1").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Chord {
    pub mods: u8,
    pub key: &'static str,
}

const F13_F24: &[&str] = &[
    "KeyF13", "KeyF14", "KeyF15", "KeyF16", "KeyF17", "KeyF18", "KeyF19", "KeyF20", "KeyF21",
    "KeyF22", "KeyF23", "KeyF24",
];
const F1_F12: &[&str] = &[
    "KeyF1", "KeyF2", "KeyF3", "KeyF4", "KeyF5", "KeyF6", "KeyF7", "KeyF8", "KeyF9", "KeyF10",
    "KeyF11", "KeyF12",
];
const LETTERS: &[&str] = &[
    "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL",
    "KeyM", "KeyN", "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX",
    "KeyY", "KeyZ",
];
const DIGITS: &[&str] = &[
    "Key1", "Key2", "Key3", "Key4", "Key5", "Key6", "Key7", "Key8", "Key9", "Key0",
];

/// All 15 non-empty modifier sets, heaviest first (by
/// popcount, then by bitmask descending) so the earliest
/// assignments get the least collision-prone chords.
const ALL_MOD_SETS: &[u8] = &[15, 14, 13, 11, 7, 12, 10, 9, 6, 5, 3, 8, 4, 2, 1];
/// Modifier sets with three or more modifiers.
const HEAVY_MOD_SETS: &[u8] = &[15, 14, 13, 11, 7];
/// Letter tiers: heavy sets that avoid the shipped
/// config's Ctrl+Shift+Super letter binds entirely (that
/// set is used only in the final tier, minus its letters).
const LETTER_MOD_SETS: &[u8] = &[
    MOD_CTRL | MOD_ALT | MOD_SHIFT | MOD_META,
    MOD_CTRL | MOD_ALT | MOD_SHIFT,
    MOD_ALT | MOD_SHIFT | MOD_META,
];
/// Digit tiers: digits' shifted keysyms are punctuation,
/// so digit chords avoid Shift entirely.
const DIGIT_MOD_SETS: &[u8] = &[MOD_CTRL | MOD_ALT | MOD_META, MOD_CTRL | MOD_ALT];

/// Chords already bound in the shipped niri configs
/// (config/niri/config.kdl, config/handheld/niri/
/// handheld.kdl), which the pool must never claim:
/// handheld.kdl binds Super+Shift+F13..F16 (the RB move
/// modifier over the D-Pad focus keys), and config.kdl
/// binds Ctrl+Shift+Super+H/J/K/L.
fn excluded(mods: u8, key: &str) -> bool {
    if mods == (MOD_SHIFT | MOD_META) && ["KeyF13", "KeyF14", "KeyF15", "KeyF16"].contains(&key) {
        return true;
    }
    if mods == (MOD_CTRL | MOD_SHIFT | MOD_META) && ["KeyH", "KeyJ", "KeyK", "KeyL"].contains(&key)
    {
        return true;
    }
    false
}

/// The chord pool, in assignment order. Deterministic;
/// see the module docs for the tier rationale.
pub fn chord_pool() -> Vec<Chord> {
    let mut pool: Vec<Chord> = Vec::new();
    let mut push = |mods: u8, key: &'static str| {
        if !excluded(mods, key) {
            pool.push(Chord { mods, key });
        }
    };
    // Tier A: F13–F24 × every modifier set.
    for key in F13_F24 {
        for mods in ALL_MOD_SETS {
            push(*mods, key);
        }
    }
    // Tier B: F1–F12 × heavy sets.
    for key in F1_F12 {
        for mods in HEAVY_MOD_SETS {
            push(*mods, key);
        }
    }
    // Tier C: letters × heavy Alt-bearing sets.
    for key in LETTERS {
        for mods in LETTER_MOD_SETS {
            push(*mods, key);
        }
    }
    // Tier D: digits × non-Shift Alt-bearing sets.
    for key in DIGITS {
        for mods in DIGIT_MOD_SETS {
            push(*mods, key);
        }
    }
    // Tier E: letters on Ctrl+Shift+Super, minus the four
    // letters the shipped config binds there (excluded()).
    for key in LETTERS {
        push(MOD_CTRL | MOD_SHIFT | MOD_META, key);
    }
    pool
}

struct Assignment {
    by_spec: HashMap<&'static str, Chord>,
    by_chord: HashMap<Chord, &'static str>,
}

fn assignment() -> &'static Assignment {
    static ASSIGNMENT: OnceLock<Assignment> = OnceLock::new();
    ASSIGNMENT.get_or_init(|| {
        let mut specs: Vec<&'static str> = crate::actions::ACTIONS.iter().map(|e| e.spec).collect();
        specs.sort_unstable();
        specs.dedup();
        let pool = chord_pool();
        let mut by_spec = HashMap::new();
        let mut by_chord = HashMap::new();
        for (spec, chord) in specs.into_iter().zip(pool) {
            by_spec.insert(spec, chord);
            by_chord.insert(chord, spec);
        }
        Assignment { by_spec, by_chord }
    })
}

/// The chord a catalogue action rides, if the pool covers
/// it (the tripwire asserts it always does).
pub fn chord_for_spec(spec: &str) -> Option<Chord> {
    assignment().by_spec.get(spec).copied()
}

/// The catalogue action a set of InputPlumber keyboard
/// target names (one mapping's targets, any order) spells,
/// when they are exactly an assigned chord: the chord's
/// modifiers (left or right variants) plus its key, and
/// nothing else. Used when reading profiles back, so a
/// chord written by the transport reads as the action it
/// carries. A hand-written binding that happens to spell an
/// assigned chord exactly will read as that action — the
/// pool is chosen so nobody hand-writes these chords.
pub fn spec_for_keys(keys: &[&str]) -> Option<&'static str> {
    let mut mods: u8 = 0;
    let mut key: Option<&'static str> = None;
    for name in keys {
        match *name {
            "KeyLeftCtrl" | "KeyRightCtrl" => mods |= MOD_CTRL,
            "KeyLeftAlt" | "KeyRightAlt" => mods |= MOD_ALT,
            "KeyLeftShift" | "KeyRightShift" => mods |= MOD_SHIFT,
            "KeyLeftMeta" | "KeyRightMeta" => mods |= MOD_META,
            other => {
                if key.is_some() {
                    return None;
                }
                key = Some(
                    match crate::vocab::KEYBOARD_CAPABILITIES
                        .iter()
                        .find(|c| **c == other)
                    {
                        Some(c) => c,
                        None => return None,
                    },
                );
            }
        }
    }
    let key = key?;
    if mods == 0 {
        return None;
    }
    assignment().by_chord.get(&Chord { mods, key }).copied()
}

/// The chord as InputPlumber keyboard target names, in
/// profile order: modifiers (Ctrl, Alt, Shift, Meta — the
/// left variants, matching how the shipped profiles write
/// chords) then the key.
pub fn chord_target_names(chord: Chord) -> Vec<&'static str> {
    let mut out = Vec::new();
    if chord.mods & MOD_CTRL != 0 {
        out.push("KeyLeftCtrl");
    }
    if chord.mods & MOD_ALT != 0 {
        out.push("KeyLeftAlt");
    }
    if chord.mods & MOD_SHIFT != 0 {
        out.push("KeyLeftShift");
    }
    if chord.mods & MOD_META != 0 {
        out.push("KeyLeftMeta");
    }
    out.push(chord.key);
    out
}

/// The chord in niri bind syntax: `Ctrl+Alt+Shift+Super+F13`.
/// Letters follow the shipped config's convention — capital
/// when Shift is in the set (the shifted keysym), lowercase
/// otherwise.
pub fn niri_chord_name(chord: Chord) -> String {
    let mut parts: Vec<String> = Vec::new();
    if chord.mods & MOD_CTRL != 0 {
        parts.push("Ctrl".into());
    }
    if chord.mods & MOD_ALT != 0 {
        parts.push("Alt".into());
    }
    if chord.mods & MOD_SHIFT != 0 {
        parts.push("Shift".into());
    }
    if chord.mods & MOD_META != 0 {
        parts.push("Super".into());
    }
    parts.push(niri_key_name(chord));
    parts.join("+")
}

/// The niri (xkb keysym) name of a chord's key.
pub fn niri_key_name(chord: Chord) -> String {
    let raw = chord.key.strip_prefix("Key").unwrap_or(chord.key);
    if raw.len() == 1 && raw.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
        if chord.mods & MOD_SHIFT != 0 {
            raw.to_string()
        } else {
            raw.to_lowercase()
        }
    } else {
        raw.to_string()
    }
}

/// Render the reserved niri bind block: one bind per
/// catalogue action, each spawning `tongs action <spec>`.
/// This is the content of the shipped tongs-chords.kdl;
/// regenerate with `tongs chords`.
pub fn render_kdl() -> String {
    let mut specs: Vec<&'static str> = crate::actions::ACTIONS.iter().map(|e| e.spec).collect();
    specs.sort_unstable();
    specs.dedup();
    let mut out = String::new();
    out.push_str(
        "// Tongs catalogue chord transport — GENERATED by `tongs chords`.\n\
         // Do not edit by hand: the chord for each action is a pure\n\
         // function of the catalogue (tongs chords.rs). One reserved\n\
         // niri bind per catalogue action; a pad profile binding for\n\
         // the action emits the chord as keyboard targets, niri\n\
         // consumes it and spawns the action back through tongs.\n\nbinds {\n",
    );
    for spec in specs {
        let chord = chord_for_spec(spec).expect("pool covers the catalogue");
        out.push_str(&format!(
            "    {} {{ spawn \"tongs\" \"action\" \"{}\"; }}\n",
            niri_chord_name(chord),
            spec
        ));
    }
    out.push_str("}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn pool_covers_the_catalogue_uniquely() {
        let pool = chord_pool();
        let unique: HashSet<Chord> = pool.iter().copied().collect();
        assert_eq!(unique.len(), pool.len(), "pool has duplicate chords");
        assert!(
            pool.len() >= crate::actions::ACTIONS.len(),
            "pool {} < catalogue {}",
            pool.len(),
            crate::actions::ACTIONS.len()
        );
        for e in crate::actions::ACTIONS {
            assert!(chord_for_spec(e.spec).is_some(), "no chord for {}", e.spec);
        }
    }

    #[test]
    fn pool_avoids_the_shipped_configs_binds() {
        for chord in chord_pool() {
            assert!(
                !excluded(chord.mods, chord.key),
                "pool claims excluded chord {}",
                niri_chord_name(chord)
            );
        }
        // The concrete shipped binds, spelled out so the
        // exclusion list cannot silently rot:
        assert!(excluded(MOD_SHIFT | MOD_META, "KeyF13"));
        assert!(excluded(MOD_CTRL | MOD_SHIFT | MOD_META, "KeyH"));
        assert!(!excluded(MOD_CTRL | MOD_SHIFT | MOD_META, "KeyA"));
    }

    #[test]
    fn chord_roundtrips_through_key_names() {
        for e in crate::actions::ACTIONS {
            let chord = chord_for_spec(e.spec).unwrap();
            let names = chord_target_names(chord);
            assert_eq!(
                spec_for_keys(&names),
                Some(e.spec),
                "roundtrip failed for {}",
                e.spec
            );
            // Order in the profile must not matter.
            let mut reversed = names.clone();
            reversed.reverse();
            assert_eq!(spec_for_keys(&reversed), Some(e.spec));
        }
        // Non-chords do not resolve: a plain key, a bare
        // modifier pair with no key, two keys.
        assert_eq!(spec_for_keys(&["KeyA"]), None);
        assert_eq!(spec_for_keys(&["KeyLeftCtrl", "KeyLeftShift"]), None);
        assert_eq!(spec_for_keys(&["KeyLeftCtrl", "KeyA", "KeyB"]), None);
    }

    #[test]
    fn niri_names_follow_the_shipped_convention() {
        assert_eq!(
            niri_chord_name(Chord {
                mods: 15,
                key: "KeyF13"
            }),
            "Ctrl+Alt+Shift+Super+F13"
        );
        assert_eq!(
            niri_chord_name(Chord {
                mods: MOD_CTRL | MOD_SHIFT,
                key: "KeyA"
            }),
            "Ctrl+Shift+A"
        );
        assert_eq!(
            niri_chord_name(Chord {
                mods: MOD_CTRL,
                key: "KeyA"
            }),
            "Ctrl+a"
        );
        assert_eq!(
            niri_chord_name(Chord {
                mods: MOD_CTRL | MOD_ALT,
                key: "Key1"
            }),
            "Ctrl+Alt+1"
        );
    }

    #[test]
    fn shipped_kdl_matches_the_assignment() {
        // The checked-in tongs-chords.kdl must be exactly
        // render_kdl()'s output: profiles carry chords by
        // hand (the layer profiles' stick/R3 rows), so a
        // catalogue change that renumbers chords must
        // regenerate the kdl and re-check those rows in the
        // same commit. Skips inside the image build's staged
        // copy, where the repo layout is absent.
        let shipped = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../handheld/niri/tongs-chords.kdl");
        if shipped.exists() {
            assert_eq!(
                std::fs::read_to_string(&shipped).unwrap(),
                render_kdl(),
                "regenerate with `tongs chords > config/handheld/niri/tongs-chords.kdl`"
            );
        }
    }

    #[test]
    fn rendered_kdl_has_one_bind_per_action() {
        let kdl = render_kdl();
        assert_eq!(
            kdl.matches("spawn \"tongs\" \"action\"").count(),
            crate::actions::ACTIONS.len()
        );
        // No two binds may claim the same chord.
        let names: HashSet<String> = kdl
            .lines()
            .filter(|l| l.contains("spawn \"tongs\""))
            .filter_map(|l| l.trim().split(" {").next().map(|s| s.to_string()))
            .collect();
        assert_eq!(names.len(), crate::actions::ACTIONS.len());
    }
}
