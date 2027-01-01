//! Gamepad keybind management for the shell profile (spec 8.7).
//!
//! The keybind settings surface in the Noctalia plugin needs three
//! things from Tongs:
//!   - the full control table for the pad (every bindable source
//!     InputPlumber exposes for the Ally composite device),
//!   - read/edit of the effective niello-shell profile's mappings,
//!     persisted as a user profile that shadows the shipped one,
//!   - a capture profile for press-to-capture assignment: every
//!     control mapped to a unique DBus capability (cap_<id>) so
//!     the daemon learns which physical control was pressed while
//!     nothing reaches any application.
//!
//! Profile files are YAML. Edits go through serde_yaml::Value so
//! everything the surface does not manage survives untouched
//! (comments do not survive a rewrite; the shipped file keeps its
//! comments and is only shadowed, never modified). Every save
//! first backs up the previously effective profile under
//! ~/.config/inputplumber/profiles/backups/ (newest 5 kept).

use anyhow::{Context, Result};
use serde_yaml::{Mapping, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const SHELL_PROFILE: &str = "niello-shell";
pub const CAPTURE_PROFILE: &str = "niello-capture";
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_BACKUPS: usize = 5;

// ── Paths ────────────────────────────────────────────────────────

pub fn user_profiles_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join(".config/inputplumber/profiles")
}

pub fn shipped_profile_path(name: &str) -> PathBuf {
    PathBuf::from(format!("/usr/share/inputplumber/profiles/{name}.yaml"))
}

pub fn user_profile_path(name: &str) -> PathBuf {
    user_profiles_dir().join(format!("{name}.yaml"))
}

/// The profile file InputPlumber should load for `name`: the user
/// copy when one exists, else the shipped copy. This is what makes
/// keybind edits (and the spec 7.4 reset, which deletes the user
/// copies) take effect through the daemon's normal apply path.
pub fn effective_profile_path(name: &str) -> PathBuf {
    let user = user_profile_path(name);
    if user.exists() {
        user
    } else {
        shipped_profile_path(name)
    }
}

// ── Controls ─────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// gamepad button (South, DPadUp, Guide, ...)
    Button(&'static str),
    /// gamepad trigger with a press deadzone (LeftTrigger, ...)
    Trigger(&'static str),
    /// one direction of a gamepad axis (LeftStick up, ...)
    AxisDir(&'static str, &'static str),
    /// a whole gamepad axis (RightStick as the pointer)
    Axis(&'static str),
}

#[derive(Debug, Clone, Copy)]
pub struct Control {
    /// Stable id used in specs, state keys and cap_<id> events.
    pub id: &'static str,
    /// Label shown in the surface.
    pub display: &'static str,
    /// Grouping label in the surface.
    pub group: &'static str,
    /// Name of the mapping entry in the profile file.
    pub profile_name: &'static str,
    /// Shell-critical binding (launcher / quick settings / OSK).
    /// Rebinding is allowed; the surface marks these so the user
    /// knows what they are changing.
    pub reserved: bool,
    pub source: SourceKind,
}

const fn btn(
    id: &'static str,
    display: &'static str,
    group: &'static str,
    profile_name: &'static str,
    reserved: bool,
    button: &'static str,
) -> Control {
    Control {
        id,
        display,
        group,
        profile_name,
        reserved,
        source: SourceKind::Button(button),
    }
}

/// Every bindable control on the Ally pad. Mirrors the source
/// capabilities in InputPlumber's 50-rog_ally.yaml composite
/// device (XInput pad plus the ASUS device: Guide, QuickAccess,
/// stick clicks, triggers) and the shipped niello-shell profile.
/// LeftStickClick (L3) is in the device but unmapped by the
/// shipped profile; it is bindable here like everything else.
pub const CONTROLS: &[Control] = &[
    // System (reserved: the shell's own lifelines)
    btn("guide", "Guide", "System", "Guide", true, "Guide"),
    btn(
        "quick_access",
        "Quick Access",
        "System",
        "Quick Access",
        true,
        "QuickAccess",
    ),
    btn("select", "View", "System", "Select", true, "Select"),
    btn("start", "Menu", "System", "Menu", false, "Start"),
    // Face
    btn("south", "A", "Face", "A Button", false, "South"),
    btn("east", "B", "Face", "B Button", false, "East"),
    btn("west", "X", "Face", "X Button", false, "West"),
    btn("north", "Y", "Face", "Y Button", false, "North"),
    // D-Pad
    btn("dpad_up", "D-Pad Up", "D-Pad", "D-Up", false, "DPadUp"),
    btn(
        "dpad_down",
        "D-Pad Down",
        "D-Pad",
        "D-Down",
        false,
        "DPadDown",
    ),
    btn(
        "dpad_left",
        "D-Pad Left",
        "D-Pad",
        "D-Left",
        false,
        "DPadLeft",
    ),
    btn(
        "dpad_right",
        "D-Pad Right",
        "D-Pad",
        "D-Right",
        false,
        "DPadRight",
    ),
    // Shoulders
    btn("left_bumper", "LB", "Shoulders", "LB", false, "LeftBumper"),
    btn(
        "right_bumper",
        "RB",
        "Shoulders",
        "RB",
        false,
        "RightBumper",
    ),
    Control {
        id: "left_trigger",
        display: "LT",
        group: "Shoulders",
        profile_name: "Left Trigger",
        reserved: false,
        source: SourceKind::Trigger("LeftTrigger"),
    },
    Control {
        id: "right_trigger",
        display: "RT",
        group: "Shoulders",
        profile_name: "Right Trigger",
        reserved: false,
        source: SourceKind::Trigger("RightTrigger"),
    },
    // Sticks
    btn("left_stick_click", "L3", "Sticks", "L3", false, "LeftStick"),
    btn(
        "right_stick_click",
        "R3",
        "Sticks",
        "R3",
        false,
        "RightStick",
    ),
    Control {
        id: "left_stick_up",
        display: "Left Stick Up",
        group: "Sticks",
        profile_name: "Stick Up",
        reserved: false,
        source: SourceKind::AxisDir("LeftStick", "up"),
    },
    Control {
        id: "left_stick_down",
        display: "Left Stick Down",
        group: "Sticks",
        profile_name: "Stick Down",
        reserved: false,
        source: SourceKind::AxisDir("LeftStick", "down"),
    },
    Control {
        id: "left_stick_left",
        display: "Left Stick Left",
        group: "Sticks",
        profile_name: "Stick Left",
        reserved: false,
        source: SourceKind::AxisDir("LeftStick", "left"),
    },
    Control {
        id: "left_stick_right",
        display: "Left Stick Right",
        group: "Sticks",
        profile_name: "Stick Right",
        reserved: false,
        source: SourceKind::AxisDir("LeftStick", "right"),
    },
    Control {
        id: "right_stick",
        display: "Right Stick",
        group: "Sticks",
        profile_name: "Joystick Mouse",
        reserved: false,
        source: SourceKind::Axis("RightStick"),
    },
];

pub fn control(id: &str) -> Option<&'static Control> {
    CONTROLS.iter().find(|c| c.id == id)
}

// ── Targets ──────────────────────────────────────────────────────

/// One target event of a mapping. The spec string form is what
/// crosses the CLI / plugin boundary; the YAML form is what
/// InputPlumber reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Keyboard(String),
    MouseButton(String),
    MouseWheel(String), // "up" | "down"
    MouseMotion,
    Dbus(String),
    GamepadButton(String),
    /// A catalogue action (spec 8.7 amendment, Dec 25, 2026):
    /// a niri action or a Noctalia msg command from
    /// crate::actions. The spec string is the catalogue key
    /// ("niri:FocusColumnLeft", "noctalia:volume-up", ...).
    /// In the profile it rides as a DBus target carrying the
    /// catalogue's event name; the daemon resolves the event
    /// back to the entry and executes it on a press.
    Action(String),
}

impl Target {
    pub fn parse(token: &str) -> Result<Target> {
        let (kind, rest) = token
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("bad target spec: {token}"))?;
        match kind {
            "keyboard" if !rest.is_empty() => Ok(Target::Keyboard(rest.to_string())),
            "dbus" if !rest.is_empty() => Ok(Target::Dbus(rest.to_string())),
            "niri" | "noctalia" if !rest.is_empty() => {
                // Catalogue specs are exact keys, not a free
                // grammar: an unknown action name is an error
                // here, not a binding that silently does
                // nothing on the pad.
                if crate::actions::by_spec(token).is_some() {
                    Ok(Target::Action(token.to_string()))
                } else {
                    anyhow::bail!("unknown action spec: {token}")
                }
            }
            "gamepad" if !rest.is_empty() => Ok(Target::GamepadButton(rest.to_string())),
            "mouse" => match rest {
                "motion" => Ok(Target::MouseMotion),
                _ => {
                    let (sub, val) = rest
                        .split_once(':')
                        .ok_or_else(|| anyhow::anyhow!("bad mouse spec: {token}"))?;
                    match sub {
                        "button" if ["Left", "Right", "Middle"].contains(&val) => {
                            Ok(Target::MouseButton(val.to_string()))
                        }
                        "wheel" if ["up", "down"].contains(&val) => {
                            Ok(Target::MouseWheel(val.to_string()))
                        }
                        _ => anyhow::bail!("bad mouse spec: {token}"),
                    }
                }
            },
            _ => anyhow::bail!("bad target spec: {token}"),
        }
    }

    pub fn spec(&self) -> String {
        match self {
            Target::Keyboard(k) => format!("keyboard:{k}"),
            Target::MouseButton(b) => format!("mouse:button:{b}"),
            Target::MouseWheel(d) => format!("mouse:wheel:{d}"),
            Target::MouseMotion => "mouse:motion".to_string(),
            Target::Dbus(e) => format!("dbus:{e}"),
            Target::GamepadButton(b) => format!("gamepad:{b}"),
            Target::Action(s) => s.clone(),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Target::Keyboard(k) => key_label(k),
            Target::MouseButton(b) => format!("{} click", b.to_lowercase()),
            Target::MouseWheel(d) => format!("Scroll {d}"),
            Target::MouseMotion => "Pointer".to_string(),
            Target::Dbus(e) => match e.as_str() {
                "ui_guide" => "Launcher".to_string(),
                "ui_quick" => "Quick settings".to_string(),
                "ui_osk" => "Keyboard".to_string(),
                // X: Tongs splits the press into a Backspace tap
                // and, while the OSK is up, a hold-to-repeat
                // (spec 6.7 amendment; X hold never toggles the
                // OSK, Q5).
                "ui_action" => "Backspace".to_string(),
                // The left stick's deflection stream (spec 6.7
                // amendment; Dec 31, 2026): InputPlumber's
                // BUILT-IN directional action names (ui_up &
                // friends) are the only names an axis source can
                // deliver values under — a custom dbus name on
                // an axis mapping is silently dropped inside
                // InputPlumber 0.86.1 (root-caused Dec 29, 2026;
                // see osk.rs stick_event). Two profiles bind
                // them, and Tongs routes the stream by state:
                // in niello-shell (OSK down) it is stick SCROLL
                // in both axes (scroll.rs); in niello-osk (OSK
                // up) the same events step the keyboard, the
                // stick being the OSK's only navigator since
                // Dec 29, 2026 (the osk profile's D-pad binds
                // plain keyboard arrows, which read back
                // through the keyboard-target labels above). The
                // label names the shell meaning, the one a
                // profile editor is arranging; the OSK meaning
                // is fixed by the osk profile itself.
                "ui_up" => "Scroll up".to_string(),
                "ui_down" => "Scroll down".to_string(),
                "ui_left" => "Scroll left".to_string(),
                "ui_right" => "Scroll right".to_string(),
                "ui_osk_confirm" => "Keyboard: press key".to_string(),
                "ui_osk_shift" => "Keyboard: Shift".to_string(),
                "ui_osk_enter" => "Keyboard: Enter".to_string(),
                "ui_osk_space" => "Keyboard: Space".to_string(),
                "ui_osk_dismiss" => "Keyboard: dismiss".to_string(),
                "ui_osk_layer" => "Keyboard: switch layer".to_string(),
                "ui_osk_caret_left" => "Keyboard: caret left".to_string(),
                "ui_osk_caret_right" => "Keyboard: caret right".to_string(),
                "ui_lock" => "Lock".to_string(),
                "ui_screenshot" => "Screenshot".to_string(),
                // L3 in the shell profile: Tongs splits the press
                // into a CloseWindow tap and a hold that enters
                // the keys layers (spec 8.8, Dec 28, 2026).
                "ui_l3" => "Close window (hold: keys layer)".to_string(),
                // In a keys layer: Menu advances to the next
                // layer, L3 leaves the layers entirely.
                "ui_layer_next" => "Next keys layer".to_string(),
                "ui_layer" => "Leave keys layers".to_string(),
                other => other.to_string(),
            },
            Target::Action(s) => match crate::actions::by_spec(s) {
                Some(e) if s.starts_with("niri:") => format!("Niri: {}", e.label),
                Some(e) => format!("Noctalia: {}", e.label),
                None => s.clone(),
            },
            Target::GamepadButton(b) => format!("Pad {}", button_label(b)),
        }
    }

    pub fn to_yaml(&self) -> Value {
        let mut inner = Mapping::new();
        let v = match self {
            Target::Keyboard(k) => {
                return Value::Mapping(single("keyboard", Value::String(k.clone())));
            }
            Target::Dbus(e) => {
                return Value::Mapping(single("dbus", Value::String(e.clone())));
            }
            Target::Action(s) => {
                // A catalogue action rides in the profile as a
                // DBus target with the catalogue's event name;
                // the daemon's event watcher resolves it back.
                let event = crate::actions::by_spec(s)
                    .map(|e| e.event.to_string())
                    .unwrap_or_else(|| s.clone());
                return Value::Mapping(single("dbus", Value::String(event)));
            }
            Target::MouseButton(b) => {
                inner.insert(Value::String("button".into()), Value::String(b.clone()));
                Value::Mapping(inner)
            }
            Target::MouseWheel(d) => {
                let mut wheel = Mapping::new();
                wheel.insert(Value::String("direction".into()), Value::String(d.clone()));
                inner.insert(Value::String("wheel".into()), Value::Mapping(wheel));
                Value::Mapping(inner)
            }
            Target::MouseMotion => {
                let mut motion = Mapping::new();
                motion.insert(Value::String("speed_pps".into()), Value::Number(800.into()));
                inner.insert(Value::String("motion".into()), Value::Mapping(motion));
                Value::Mapping(inner)
            }
            Target::GamepadButton(b) => {
                inner.insert(Value::String("button".into()), Value::String(b.clone()));
                Value::Mapping(inner)
            }
        };
        let key = match self {
            Target::MouseButton(_) | Target::MouseWheel(_) | Target::MouseMotion => "mouse",
            Target::GamepadButton(_) => "gamepad",
            _ => unreachable!(),
        };
        Value::Mapping(single(key, v))
    }

    pub fn from_yaml(v: &Value) -> Option<Target> {
        let map = v.as_mapping()?;
        let (key, val) = map.iter().next()?;
        match key.as_str()? {
            "keyboard" => Some(Target::Keyboard(val.as_str()?.to_string())),
            "dbus" => {
                let name = val.as_str()?;
                match crate::actions::by_event(name) {
                    Some(e) => Some(Target::Action(e.spec.to_string())),
                    None => Some(Target::Dbus(name.to_string())),
                }
            }
            "mouse" => {
                let m = val.as_mapping()?;
                if let Some(b) = m.get(Value::String("button".into())) {
                    Some(Target::MouseButton(b.as_str()?.to_string()))
                } else if let Some(w) = m.get(Value::String("wheel".into())) {
                    let d = w.as_mapping()?.get(Value::String("direction".into()))?;
                    Some(Target::MouseWheel(d.as_str()?.to_string()))
                } else if m.contains_key(Value::String("motion".into())) {
                    Some(Target::MouseMotion)
                } else {
                    None
                }
            }
            "gamepad" => {
                let b = val.as_mapping()?.get(Value::String("button".into()))?;
                Some(Target::GamepadButton(b.as_str()?.to_string()))
            }
            _ => None,
        }
    }
}

fn single(key: &str, val: Value) -> Mapping {
    let mut m = Mapping::new();
    m.insert(Value::String(key.into()), val);
    m
}

fn key_label(k: &str) -> String {
    match k {
        "KeyEnter" => "Enter".into(),
        "KeyEsc" => "Esc".into(),
        "KeyBackspace" => "Backspace".into(),
        "KeyLeftMeta" => "Meta".into(),
        "KeyRightMeta" => "Meta (R)".into(),
        "KeyLeftShift" => "Shift".into(),
        "KeyRightShift" => "Shift (R)".into(),
        "KeyLeftCtrl" => "Ctrl".into(),
        "KeyRightCtrl" => "Ctrl (R)".into(),
        "KeyLeftAlt" => "Alt".into(),
        "KeyRightAlt" => "Alt (R)".into(),
        other => other.strip_prefix("Key").unwrap_or(other).to_string(),
    }
}

fn button_label(b: &str) -> String {
    match b {
        "South" => "A".into(),
        "East" => "B".into(),
        "West" => "X".into(),
        "North" => "Y".into(),
        other => other.to_string(),
    }
}

/// A full binding: one or more targets fired together (the
/// shipped RB binding is Meta+Shift). Spec form joins target
/// specs with '+'; "none" means unbound.
pub fn parse_binding(spec: &str) -> Result<Option<Vec<Target>>> {
    let spec = spec.trim();
    if spec.is_empty() || spec == "none" {
        return Ok(None);
    }
    let mut out = Vec::new();
    for token in spec.split('+') {
        out.push(Target::parse(token.trim())?);
    }
    Ok(Some(out))
}

pub fn binding_spec(targets: &[Target]) -> String {
    if targets.is_empty() {
        "none".to_string()
    } else {
        targets
            .iter()
            .map(|t| t.spec())
            .collect::<Vec<_>>()
            .join("+")
    }
}

pub fn binding_label(targets: &[Target]) -> String {
    if targets.is_empty() {
        "—".to_string()
    } else {
        targets
            .iter()
            .map(|t| t.label())
            .collect::<Vec<_>>()
            .join(" + ")
    }
}

// ── Profile document ─────────────────────────────────────────────

/// The control's source_event value, in profile grammar.
pub fn source_yaml(c: &Control) -> Value {
    let mut gamepad = Mapping::new();
    match c.source {
        SourceKind::Button(b) => {
            gamepad.insert(Value::String("button".into()), Value::String(b.into()));
        }
        SourceKind::Trigger(t) => {
            let mut trig = Mapping::new();
            trig.insert(Value::String("name".into()), Value::String(t.into()));
            trig.insert(
                Value::String("deadzone".into()),
                Value::Number(serde_yaml::Number::from(0.2f64)),
            );
            gamepad.insert(Value::String("trigger".into()), Value::Mapping(trig));
        }
        SourceKind::AxisDir(axis, dir) => {
            let mut ax = Mapping::new();
            ax.insert(Value::String("name".into()), Value::String(axis.into()));
            ax.insert(Value::String("direction".into()), Value::String(dir.into()));
            ax.insert(
                Value::String("deadzone".into()),
                Value::Number(serde_yaml::Number::from(0.3f64)),
            );
            gamepad.insert(Value::String("axis".into()), Value::Mapping(ax));
        }
        SourceKind::Axis(axis) => {
            let mut ax = Mapping::new();
            ax.insert(Value::String("name".into()), Value::String(axis.into()));
            gamepad.insert(Value::String("axis".into()), Value::Mapping(ax));
        }
    }
    let mut src = Mapping::new();
    src.insert(Value::String("gamepad".into()), Value::Mapping(gamepad));
    Value::Mapping(src)
}

/// Does a profile source_event value name this control? Matching
/// is by capability identity (button / trigger name / axis name +
/// direction), ignoring deadzones and key order.
fn source_matches(v: &Value, c: &Control) -> bool {
    let Some(gamepad) = v
        .as_mapping()
        .and_then(|m| m.get(Value::String("gamepad".into())))
        .and_then(|g| g.as_mapping())
    else {
        return false;
    };
    let get = |m: &Mapping, k: &str| {
        m.get(Value::String(k.into()))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
    };
    match c.source {
        SourceKind::Button(b) => get(gamepad, "button").as_deref() == Some(b),
        SourceKind::Trigger(t) => {
            gamepad
                .get(Value::String("trigger".into()))
                .and_then(|x| x.as_mapping())
                .and_then(|m| get(m, "name"))
                .as_deref()
                == Some(t)
        }
        SourceKind::AxisDir(axis, dir) => {
            let Some(ax) = gamepad
                .get(Value::String("axis".into()))
                .and_then(|x| x.as_mapping())
            else {
                return false;
            };
            get(ax, "name").as_deref() == Some(axis) && get(ax, "direction").as_deref() == Some(dir)
        }
        SourceKind::Axis(axis) => {
            let Some(ax) = gamepad
                .get(Value::String("axis".into()))
                .and_then(|x| x.as_mapping())
            else {
                return false;
            };
            get(ax, "name").as_deref() == Some(axis)
                && !ax.contains_key(Value::String("direction".into()))
        }
    }
}

fn mappings_mut(doc: &mut Value) -> Result<&mut Vec<Value>> {
    let map = doc
        .as_mapping_mut()
        .ok_or_else(|| anyhow::anyhow!("profile is not a mapping"))?;
    let entry = map
        .entry(Value::String("mapping".into()))
        .or_insert_with(|| Value::Sequence(Vec::new()));
    entry
        .as_sequence_mut()
        .ok_or_else(|| anyhow::anyhow!("profile mapping is not a sequence"))
}

/// Current binding of a control in a profile document (empty vec
/// when the control has no mapping entry).
pub fn binding_of(doc: &Value, c: &Control) -> Vec<Target> {
    let Some(seq) = doc
        .as_mapping()
        .and_then(|m| m.get(Value::String("mapping".into())))
        .and_then(|x| x.as_sequence())
    else {
        return Vec::new();
    };
    for entry in seq {
        let Some(em) = entry.as_mapping() else {
            continue;
        };
        let Some(src) = em.get(Value::String("source_event".into())) else {
            continue;
        };
        if source_matches(src, c) {
            return em
                .get(Value::String("target_events".into()))
                .and_then(|t| t.as_sequence())
                .map(|ts| ts.iter().filter_map(Target::from_yaml).collect())
                .unwrap_or_default();
        }
    }
    Vec::new()
}

/// Set (or clear, when `targets` is None) a control's binding in
/// the document, creating the mapping entry from the control's
/// source template when absent. Also keeps target_devices honest:
/// the virtual Xbox target exists exactly while some binding
/// emits gamepad events.
pub fn set_binding(doc: &mut Value, c: &Control, targets: Option<Vec<Target>>) -> Result<()> {
    {
        let seq = mappings_mut(doc)?;
        let pos = seq.iter().position(|entry| {
            entry
                .as_mapping()
                .and_then(|em| em.get(Value::String("source_event".into())))
                .is_some_and(|src| source_matches(src, c))
        });
        match (pos, &targets) {
            (Some(i), Some(ts)) => {
                let entry = seq[i].as_mapping_mut().unwrap();
                entry.insert(
                    Value::String("target_events".into()),
                    Value::Sequence(ts.iter().map(|t| t.to_yaml()).collect()),
                );
            }
            (Some(i), None) => {
                seq.remove(i);
            }
            (None, Some(ts)) => {
                let mut entry = Mapping::new();
                entry.insert(
                    Value::String("name".into()),
                    Value::String(c.profile_name.into()),
                );
                entry.insert(Value::String("source_event".into()), source_yaml(c));
                entry.insert(
                    Value::String("target_events".into()),
                    Value::Sequence(ts.iter().map(|t| t.to_yaml()).collect()),
                );
                seq.push(Value::Mapping(entry));
            }
            (None, None) => {}
        }
    }
    sync_target_devices(doc);
    Ok(())
}

fn sync_target_devices(doc: &mut Value) {
    let Some(map) = doc.as_mapping_mut() else {
        return;
    };
    let mut devices: Vec<String> = map
        .get(Value::String("target_devices".into()))
        .and_then(|v| v.as_sequence())
        .map(|s| {
            s.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    for base in ["keyboard", "mouse"] {
        if !devices.iter().any(|d| d == base) {
            devices.push(base.to_string());
        }
    }
    let has_gamepad = map
        .get(Value::String("mapping".into()))
        .and_then(|v| v.as_sequence())
        .is_some_and(|seq| {
            seq.iter().any(|entry| {
                entry
                    .as_mapping()
                    .and_then(|em| em.get(Value::String("target_events".into())))
                    .and_then(|t| t.as_sequence())
                    .is_some_and(|ts| {
                        ts.iter()
                            .filter_map(Target::from_yaml)
                            .any(|t| matches!(t, Target::GamepadButton(_)))
                    })
            })
        });
    let has_xbox = devices.iter().any(|d| d == "xbox-series");
    if has_gamepad && !has_xbox {
        devices.push("xbox-series".to_string());
    } else if !has_gamepad && has_xbox {
        devices.retain(|d| d != "xbox-series");
    }
    map.insert(
        Value::String("target_devices".into()),
        Value::Sequence(devices.into_iter().map(Value::String).collect()),
    );
}

// ── Load / save ──────────────────────────────────────────────────

pub fn load_effective(name: &str) -> Result<(Value, PathBuf)> {
    let path = effective_profile_path(name);
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let doc: Value =
        serde_yaml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok((doc, path))
}

/// A minimal, valid profile document for `name`, used to seed a
/// profile that has no file yet. The keys layer (spec 8.8) ships
/// no profile in the image yet: the first `binds set --profile
/// niello-keys` starts from this skeleton and save_user_profile
/// writes the user copy InputPlumber then loads.
pub fn empty_profile(name: &str) -> Value {
    let mut doc = Mapping::new();
    doc.insert(Value::String("version".into()), Value::Number(1.into()));
    doc.insert(
        Value::String("kind".into()),
        Value::String("DeviceProfile".into()),
    );
    doc.insert(Value::String("name".into()), Value::String(name.into()));
    doc.insert(
        Value::String("description".into()),
        Value::String(format!("Niello Handheld profile {name}")),
    );
    doc.insert(
        Value::String("target_devices".into()),
        Value::Sequence(vec![
            Value::String("keyboard".into()),
            Value::String("mouse".into()),
        ]),
    );
    doc.insert(Value::String("mapping".into()), Value::Sequence(Vec::new()));
    Value::Mapping(doc)
}

/// load_effective, except a profile with no file anywhere yet
/// starts from empty_profile instead of erroring. The returned
/// path is where a save would land (the user profile path).
pub fn load_or_seed(name: &str) -> Result<(Value, PathBuf)> {
    if effective_profile_path(name).exists() {
        load_effective(name)
    } else {
        Ok((empty_profile(name), user_profile_path(name)))
    }
}

/// Back up the currently effective profile, then write `doc` as
/// the user profile. Backups live in backups/ next to the user
/// profiles; the newest MAX_BACKUPS are kept.
pub fn save_user_profile(name: &str, doc: &Value) -> Result<PathBuf> {
    let dir = user_profiles_dir();
    std::fs::create_dir_all(&dir)?;
    let backup_dir = dir.join("backups");
    std::fs::create_dir_all(&backup_dir)?;
    let effective = effective_profile_path(name);
    if let Ok(prev) = std::fs::read_to_string(&effective) {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let backup = backup_dir.join(format!("{name}-{ts}.yaml"));
        std::fs::write(&backup, prev)?;
        prune_backups(&backup_dir, name);
    }
    let text = serde_yaml::to_string(doc)?;
    let path = user_profile_path(name);
    std::fs::write(&path, text)?;
    Ok(path)
}

fn prune_backups(dir: &Path, name: &str) {
    let prefix = format!("{name}-");
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".yaml"))
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    while files.len() > MAX_BACKUPS {
        let _ = std::fs::remove_file(files.remove(0));
    }
}

// ── Capture ──────────────────────────────────────────────────────

/// The capture profile: every control mapped to a unique DBus
/// capability so a press identifies itself and nothing else
/// happens. Target devices mirror the effective shell profile so
/// the composite device topology does not change mid-capture.
pub fn capture_profile_doc(target_devices: &[String]) -> Value {
    let mut root = Mapping::new();
    root.insert(Value::String("version".into()), Value::Number(1.into()));
    root.insert(
        Value::String("kind".into()),
        Value::String("DeviceProfile".into()),
    );
    root.insert(
        Value::String("name".into()),
        Value::String(CAPTURE_PROFILE.into()),
    );
    root.insert(
        Value::String("description".into()),
        Value::String("Tongs press-to-capture (transient)".into()),
    );
    root.insert(
        Value::String("target_devices".into()),
        Value::Sequence(
            target_devices
                .iter()
                .map(|d| Value::String(d.clone()))
                .collect(),
        ),
    );
    let mut seq = Vec::new();
    for c in CONTROLS {
        let mut entry = Mapping::new();
        entry.insert(
            Value::String("name".into()),
            Value::String(format!("Capture {}", c.display)),
        );
        entry.insert(Value::String("source_event".into()), source_yaml(c));
        entry.insert(
            Value::String("target_events".into()),
            Value::Sequence(vec![Value::Mapping(single(
                "dbus",
                Value::String(format!("cap_{}", c.id)),
            ))]),
        );
        seq.push(Value::Mapping(entry));
    }
    root.insert(Value::String("mapping".into()), Value::Sequence(seq));
    Value::Mapping(root)
}

pub fn write_capture_profile() -> Result<PathBuf> {
    let devices = match load_effective(SHELL_PROFILE) {
        Ok((doc, _)) => doc
            .as_mapping()
            .and_then(|m| m.get(Value::String("target_devices".into())))
            .and_then(|v| v.as_sequence())
            .map(|s| {
                s.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect::<Vec<_>>()
            })
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| vec!["keyboard".to_string(), "mouse".to_string()]),
        Err(_) => vec!["keyboard".to_string(), "mouse".to_string()],
    };
    let doc = capture_profile_doc(&devices);
    let dir = user_profiles_dir();
    std::fs::create_dir_all(&dir)?;
    let path = user_profile_path(CAPTURE_PROFILE);
    std::fs::write(&path, serde_yaml::to_string(&doc)?)?;
    Ok(path)
}

/// Press-to-capture state, shared between the daemon's DBus
/// service, its InputPlumber event watcher and its reconciler.
/// Pure transitions so the timeout/identify logic is unit-tested
/// without a bus.
#[derive(Debug, Default)]
pub struct CaptureState {
    pub active: bool,
    deadline: Option<Instant>,
    result: Option<String>,
}

impl CaptureState {
    pub fn start(&mut self, now: Instant) -> bool {
        if self.active {
            return false;
        }
        self.active = true;
        self.deadline = Some(now + CAPTURE_TIMEOUT);
        self.result = None;
        true
    }

    /// Feed one DBus target event. Returns true when this event
    /// completed the capture.
    pub fn on_event(&mut self, event: &str, value: f64) -> bool {
        if !self.active || value < 0.5 {
            return false;
        }
        let Some(id) = event.strip_prefix("cap_") else {
            return false;
        };
        if control(id).is_none() {
            return false;
        }
        self.result = Some(id.to_string());
        self.active = false;
        self.deadline = None;
        true
    }

    /// Check the deadline; returns true when this call timed the
    /// capture out.
    pub fn check_timeout(&mut self, now: Instant) -> bool {
        if self.active && self.deadline.is_some_and(|d| now >= d) {
            self.active = false;
            self.deadline = None;
            self.result = Some("timeout".to_string());
            return true;
        }
        false
    }

    pub fn cancel(&mut self) {
        self.active = false;
        self.deadline = None;
        self.result = None;
    }

    /// "idle" | "pending" | "timeout" | a control id.
    pub fn status(&self) -> String {
        if self.active {
            "pending".to_string()
        } else {
            self.result.clone().unwrap_or_else(|| "idle".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIPPED_SHELL: &str = include_str!("../tests/fixtures/niello-shell.yaml");
    const SHIPPED_OSK: &str = include_str!("../tests/fixtures/niello-osk.yaml");

    fn shipped_doc() -> Value {
        serde_yaml::from_str(SHIPPED_SHELL).unwrap()
    }

    #[test]
    fn osk_profile_dpad_is_caret_and_stick_steps() {
        // Gabriel, Dec 29, 2026: the D-pad must not navigate
        // the OSK; the left stick is the only navigator. The
        // shipped niello-osk profile therefore binds the
        // D-pad to plain keyboard arrow keys (the text caret,
        // delivered to the app by InputPlumber) and the stick
        // directions to the built-in ui_* step events. If a future
        // edit re-points a D-pad entry at a step event, the
        // D-pad would silently become a step source again —
        // this test is the tripwire.
        let doc: Value = serde_yaml::from_str(SHIPPED_OSK).unwrap();
        let spec = |id: &str| binding_spec(&binding_of(&doc, control(id).unwrap()));
        assert_eq!(spec("dpad_up"), "keyboard:KeyUp");
        assert_eq!(spec("dpad_down"), "keyboard:KeyDown");
        assert_eq!(spec("dpad_left"), "keyboard:KeyLeft");
        assert_eq!(spec("dpad_right"), "keyboard:KeyRight");
        assert_eq!(spec("left_stick_up"), "dbus:ui_up");
        assert_eq!(spec("left_stick_down"), "dbus:ui_down");
        assert_eq!(spec("left_stick_left"), "dbus:ui_left");
        assert_eq!(spec("left_stick_right"), "dbus:ui_right");
        // The D-pad's panel labels are the arrow names, via
        // the keyboard-target rendering. The stick's label
        // names its shell meaning (scroll); in this profile
        // the same target is the OSK's step event (see the
        // label table in Target::label).
        let label = |id: &str| binding_label(&binding_of(&doc, control(id).unwrap()));
        assert_eq!(label("dpad_up"), "Up");
        assert_eq!(label("dpad_left"), "Left");
        assert_eq!(label("left_stick_up"), "Scroll up");
    }

    #[test]
    fn osk_profile_badge_buttons_use_inputplumber_vocabulary() {
        // Jan 1, 2027: the whole OSK badge row was dead on the
        // physical pad. The profile targeted custom ui_osk_*
        // DBus names, but InputPlumber 0.86.1's DBus target can
        // only emit its fixed vocabulary (the TargetCapabilities
        // set, read back live from the device); a target outside
        // it loads silently and is never emitted. The badge
        // buttons therefore emit vocabulary names and the
        // daemon translates them back while the OSK is shown
        // (main.rs osk_vocab_event — the two must stay in step).
        // Guide, Quick Access, View and L3 were already
        // vocabulary names and are unchanged.
        //
        // North/West are exchanged on purpose (Jan 1, 2027):
        // on the Ally the evdev code names cross the X/Y pair
        // (BTN_X is the NORTH code, BTN_Y the WEST code) and
        // the pad emits label codes, so the printed X lands
        // on source North and the printed Y on source West.
        // Source North therefore carries ui_action (the
        // printed X's Backspace) and source West carries
        // ui_context (the printed Y's Space). See the shipped
        // profile's header note; do not swap them back.
        let doc: Value = serde_yaml::from_str(SHIPPED_OSK).unwrap();
        let spec = |id: &str| binding_spec(&binding_of(&doc, control(id).unwrap()));
        assert_eq!(spec("left_trigger"), "dbus:ui_l2");
        assert_eq!(spec("right_trigger"), "dbus:ui_r2");
        assert_eq!(spec("south"), "dbus:ui_accept");
        assert_eq!(spec("east"), "dbus:ui_back");
        assert_eq!(spec("north"), "dbus:ui_action");
        assert_eq!(spec("start"), "dbus:ui_option");
        assert_eq!(spec("left_bumper"), "dbus:ui_l1");
        assert_eq!(spec("right_bumper"), "dbus:ui_r1");
        assert_eq!(spec("west"), "dbus:ui_context");
        // No mapping in the profile may target a ui_osk_* name:
        // that is the undeliverable class itself.
        for c in CONTROLS {
            let s = spec(c.id);
            assert!(
                !s.starts_with("dbus:ui_osk_"),
                "{} targets {s}, outside InputPlumber's DBus vocabulary",
                c.id
            );
        }
    }

    #[test]
    fn table_covers_shipped_profile_sources() {
        // Every mapping in the shipped profile must be readable
        // through the control table, and every control must
        // round-trip: binding_of after set_binding returns it.
        let doc = shipped_doc();
        let mut mapped = 0;
        for c in CONTROLS {
            let b = binding_of(&doc, c);
            if !b.is_empty() {
                mapped += 1;
            }
        }
        // The shipped profile maps every control, L3
        // included (ui_l3: tap closes the window, hold
        // enters the keys layer). L3 was missing until
        // Jan 1, 2027 and survived only in on-device user
        // copies; this assertion is the tripwire against
        // it going missing again.
        assert_eq!(mapped, CONTROLS.len());
        assert_eq!(
            binding_spec(&binding_of(&doc, control("left_stick_click").unwrap())),
            "dbus:ui_l3"
        );
    }

    #[test]
    fn shipped_bindings_read_back() {
        let doc = shipped_doc();
        let spec = |id: &str| binding_spec(&binding_of(&doc, control(id).unwrap()));
        assert_eq!(spec("guide"), "dbus:ui_guide");
        assert_eq!(spec("quick_access"), "dbus:ui_quick");
        assert_eq!(spec("select"), "dbus:ui_osk");
        assert_eq!(spec("west"), "dbus:ui_action");
        assert_eq!(spec("south"), "keyboard:KeyEnter");
        assert_eq!(spec("east"), "keyboard:KeyEsc");
        assert_eq!(
            spec("right_bumper"),
            "keyboard:KeyLeftMeta+keyboard:KeyLeftShift"
        );
        assert_eq!(spec("right_trigger"), "mouse:button:Left");
        assert_eq!(spec("left_bumper"), "mouse:wheel:down");
        assert_eq!(spec("right_stick"), "mouse:motion");
        assert_eq!(spec("dpad_up"), "keyboard:KeyF15");
        // The shell stick is scroll, not arrows (Dec 31,
        // 2026): the four directions bind the built-in ui_*
        // deflection events, and Tongs turns the stream into
        // pointer scroll in both axes (scroll.rs). Binding
        // keyboard arrows here again would silently restore
        // the old behaviour — vertical caret-following that
        // merely looks like scroll, and no horizontal scroll
        // at all (Gabriel's report).
        assert_eq!(spec("left_stick_up"), "dbus:ui_up");
        assert_eq!(spec("left_stick_down"), "dbus:ui_down");
        assert_eq!(spec("left_stick_left"), "dbus:ui_left");
        assert_eq!(spec("left_stick_right"), "dbus:ui_right");
    }

    #[test]
    fn set_and_clear_binding() {
        let mut doc = shipped_doc();
        let l3 = control("left_stick_click").unwrap();
        set_binding(&mut doc, l3, parse_binding("keyboard:KeySpace").unwrap()).unwrap();
        assert_eq!(binding_spec(&binding_of(&doc, l3)), "keyboard:KeySpace");
        set_binding(&mut doc, l3, None).unwrap();
        assert!(binding_of(&doc, l3).is_empty());
        // Untouched bindings survive.
        assert_eq!(
            binding_spec(&binding_of(&doc, control("south").unwrap())),
            "keyboard:KeyEnter"
        );
    }

    #[test]
    fn passthrough_adds_and_removes_xbox_target() {
        let mut doc = shipped_doc();
        let a = control("south").unwrap();
        set_binding(&mut doc, a, parse_binding("gamepad:South").unwrap()).unwrap();
        let devices = doc
            .as_mapping()
            .unwrap()
            .get(Value::String("target_devices".into()))
            .unwrap()
            .as_sequence()
            .unwrap()
            .clone();
        assert!(devices.contains(&Value::String("xbox-series".into())));
        set_binding(&mut doc, a, parse_binding("keyboard:KeyEnter").unwrap()).unwrap();
        let devices = doc
            .as_mapping()
            .unwrap()
            .get(Value::String("target_devices".into()))
            .unwrap()
            .as_sequence()
            .unwrap()
            .clone();
        assert!(!devices.contains(&Value::String("xbox-series".into())));
    }

    #[test]
    fn spec_roundtrip() {
        for s in [
            "keyboard:KeyEnter",
            "keyboard:KeyLeftMeta+keyboard:KeyLeftShift",
            "mouse:button:Right",
            "mouse:wheel:up",
            "mouse:motion",
            "dbus:ui_osk",
            "gamepad:North",
            "niri:FocusColumnLeft",
            "niri:FocusWorkspace:3",
            "niri:SetColumnWidth:sub10pct",
            "noctalia:volume-up",
            "noctalia:session:lock",
            "noctalia:panel-toggle:akinus/niello-handheld:quick",
        ] {
            let parsed = parse_binding(s).unwrap().unwrap();
            assert_eq!(binding_spec(&parsed), s);
        }
        assert!(parse_binding("none").unwrap().is_none());
        assert!(parse_binding("mouse:button:Side").is_err());
        assert!(parse_binding("bogus").is_err());
        // Unknown catalogue actions are rejected at parse time.
        assert!(parse_binding("niri:NoSuchAction").is_err());
        assert!(parse_binding("noctalia:no-such-command").is_err());
    }

    #[test]
    fn action_targets_ride_as_dbus_events_in_yaml() {
        let mut doc = shipped_doc();
        let l3 = control("left_stick_click").unwrap();
        set_binding(&mut doc, l3, parse_binding("niri:ToggleOverview").unwrap()).unwrap();
        // The profile entry is a plain dbus target carrying the
        // catalogue event name...
        let text = serde_yaml::to_string(&doc).unwrap();
        assert!(text.contains("dbus"), "yaml: {text}");
        assert!(text.contains("niri_toggle_overview"), "yaml: {text}");
        // ...and reading it back resolves to the action spec.
        assert_eq!(binding_spec(&binding_of(&doc, l3)), "niri:ToggleOverview");
        assert_eq!(
            binding_label(&binding_of(&doc, l3)),
            "Niri: Toggle Overview"
        );
        // A pre-catalogue dbus target still reads back as itself.
        assert_eq!(
            binding_spec(&binding_of(&doc, control("guide").unwrap())),
            "dbus:ui_guide"
        );
    }

    #[test]
    fn yaml_roundtrip_preserves_unmanaged_content() {
        let mut doc = shipped_doc();
        // A field the surface does not know about must survive.
        doc.as_mapping_mut().unwrap().insert(
            Value::String("x-custom".into()),
            Value::String("keep".into()),
        );
        set_binding(
            &mut doc,
            control("west").unwrap(),
            parse_binding("keyboard:KeyDelete").unwrap(),
        )
        .unwrap();
        let text = serde_yaml::to_string(&doc).unwrap();
        let back: Value = serde_yaml::from_str(&text).unwrap();
        assert_eq!(
            back.as_mapping()
                .unwrap()
                .get(Value::String("x-custom".into())),
            Some(&Value::String("keep".into()))
        );
        assert_eq!(
            binding_spec(&binding_of(&back, control("west").unwrap())),
            "keyboard:KeyDelete"
        );
    }

    #[test]
    fn capture_profile_maps_every_control_to_dbus() {
        let doc = capture_profile_doc(&["keyboard".to_string(), "mouse".to_string()]);
        for c in CONTROLS {
            let b = binding_of(&doc, c);
            assert_eq!(b.len(), 1, "control {}", c.id);
            assert_eq!(b[0], Target::Dbus(format!("cap_{}", c.id)));
        }
    }

    #[test]
    fn capture_state_machine() {
        let mut cap = CaptureState::default();
        let t0 = Instant::now();
        assert_eq!(cap.status(), "idle");
        assert!(cap.start(t0));
        assert!(!cap.start(t0)); // already running
        assert_eq!(cap.status(), "pending");
        assert!(!cap.on_event("ui_guide", 1.0)); // not a capture event
        assert!(!cap.on_event("cap_south", 0.0)); // release ignored
        assert!(cap.on_event("cap_south", 1.0));
        assert_eq!(cap.status(), "south");
        // Timeout path.
        assert!(cap.start(t0));
        assert!(cap.check_timeout(t0 + CAPTURE_TIMEOUT + Duration::from_secs(1)));
        assert_eq!(cap.status(), "timeout");
        // Cancel path.
        assert!(cap.start(t0));
        cap.cancel();
        assert_eq!(cap.status(), "idle");
    }
}
