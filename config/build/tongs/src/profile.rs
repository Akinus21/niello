//! Per-app override table (spec Section 6.8).
//!
//! Shipped defaults live in the image; the user table at
//! ~/.config/niello/tongs.toml overrides them per app-id. Overrides
//! are data, not code: fixing one hostile app never needs a release.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

/// Per-game TDP choice (spec 6.8, audit row 5): either a named
/// profile (`tdp = "performance"`) or a custom wattage
/// (`tdp = 17`). TOML keeps the two shapes distinct, so the
/// untagged enum accepts both.
#[derive(Debug, Clone, PartialEq)]
pub enum TdpSetting {
    Named(String),
    Watts(u32),
}

impl<'de> Deserialize<'de> for TdpSetting {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            S(String),
            U(u32),
        }
        match Raw::deserialize(deserializer)? {
            Raw::S(s) => Ok(TdpSetting::Named(s.to_lowercase())),
            Raw::U(w) => Ok(TdpSetting::Watts(w)),
        }
    }
}

impl TdpSetting {
    /// Display form: the profile name, or "<w>W" for custom.
    pub fn display(&self) -> String {
        match self {
            TdpSetting::Named(n) => n.clone(),
            TdpSetting::Watts(w) => format!("{w}W"),
        }
    }

    /// The name the global TDP path (`set_tdp_by_name`) accepts:
    /// profile names pass through; custom watts become their
    /// decimal string, which that parser also accepts.
    pub fn as_cli_name(&self) -> String {
        match self {
            TdpSetting::Named(n) => n.clone(),
            TdpSetting::Watts(w) => w.to_string(),
        }
    }

    /// TOML scalar text for this setting, for file writes.
    pub fn to_toml_scalar(&self) -> String {
        match self {
            TdpSetting::Named(n) => format!("\"{}\"", n.replace('\\', "\\\\").replace('"', "\\\"")),
            TdpSetting::Watts(w) => w.to_string(),
        }
    }

    /// Parse a CLI value: a bare number is custom watts,
    /// anything else is a profile name.
    pub fn parse_cli(s: &str) -> TdpSetting {
        match s.parse::<u32>() {
            Ok(w) => TdpSetting::Watts(w),
            Err(_) => TdpSetting::Named(s.to_lowercase()),
        }
    }
}

/// Launch presets for the per-game panel (spec 10.3, audit
/// row 6): the values `launch_preset` may hold in the table.
pub const LAUNCH_PRESETS: [&str; 4] = ["none", "battery", "quality", "force-gamescope"];

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppOverride {
    /// Treat as a game even if unclassified.
    pub force_game: bool,
    /// Treat as a shell app even if it looks like a game.
    pub force_shell: bool,
    /// Pointer sensitivity multiplier for shell mode in this app.
    pub pointer_sensitivity: Option<f32>,
    /// InputPlumber profile name to load when this app is focused.
    pub inputplumber_profile: Option<String>,
    /// Virtual gamepad target: "xbox" (default) or "dualsense".
    pub virtual_target: Option<String>,
    /// Nested gamescope policy for this app (spec 10.3).
    pub gamescope: Option<bool>,
    /// Per-game TDP (audit row 5): applied by the daemon on
    /// game focus, restored on focus-out (see
    /// `plan_tdp_transition` for the restore semantics).
    pub tdp: Option<TdpSetting>,
    /// Per-game launch preset (audit row 6): one of
    /// LAUNCH_PRESETS. Present beats the `gamescope` bool;
    /// "none" is an explicit no-wrap choice.
    pub launch_preset: Option<String>,
    /// Per-game fix note (audit row 4): a human-readable
    /// record of WHY this title needs a fix (a documented
    /// requirement, not a guess). Carried in the table so the
    /// fix and its justification can never drift apart.
    pub fix_note: Option<String>,
    /// Per-game launch options (audit row 4), Steam syntax:
    /// tokens placed before the game command, with `%command%`
    /// marking where the command goes when present (e.g.
    /// "gamemoderun %command%", "PROTON_LOG=1 %command%").
    /// Applied by `tongs launch` (see launch::apply_fix);
    /// for titles launched from inside Steam itself, the same
    /// string belongs in Steam's per-game Launch Options field.
    pub launch_options: Option<String>,
    /// Per-game environment (audit row 4): space-separated
    /// KEY=VALUE pairs applied by `tongs launch` to the child
    /// process (e.g. "DXVK_HUD=fps VKD3D_CONFIG=dxr").
    pub env: Option<String>,
}

impl AppOverride {
    /// True when the entry carries any per-game performance
    /// choice (the per-game panel's game list is built from
    /// these entries).
    pub fn has_perf_choice(&self) -> bool {
        self.tdp.is_some()
            || self.launch_preset.is_some()
            || self.virtual_target.is_some()
            || self.gamescope.is_some()
    }

    /// True when the entry carries a per-game fix (audit
    /// row 4): launch options, environment, or just the note
    /// documenting a requirement handled elsewhere.
    pub fn has_fix(&self) -> bool {
        self.launch_options.is_some() || self.env.is_some() || self.fix_note.is_some()
    }
}

/// Global performance-overlay / FPS-limit settings (audit
/// rows 9/10), in tongs.toml as `[perf] overlay = "fps"` /
/// `fps_limit = 40`. Written by `tongs perf set`, consumed by
/// the MangoHud config writer and by `tongs launch`.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct PerfSettings {
    /// Overlay level: "off" | "fps" | "full".
    pub overlay: Option<OverlayLevel>,
    /// FPS limit in Hz; 0 / absent = unlimited.
    pub fps_limit: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayLevel {
    Off,
    Fps,
    Full,
}

impl<'de> Deserialize<'de> for OverlayLevel {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        OverlayLevel::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("unknown overlay level {s:?}")))
    }
}

impl OverlayLevel {
    pub fn parse(s: &str) -> Option<OverlayLevel> {
        match s.to_lowercase().as_str() {
            "off" => Some(OverlayLevel::Off),
            "fps" => Some(OverlayLevel::Fps),
            "full" => Some(OverlayLevel::Full),
            _ => None,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            OverlayLevel::Off => "off",
            OverlayLevel::Fps => "fps",
            OverlayLevel::Full => "full",
        }
    }
}

/// The per-game TDP state the daemon holds while a game with
/// a TDP override is focused.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveGameTdp {
    pub app_id: String,
    /// Watts the override applied (read back from hardware).
    pub watts: u32,
    /// The global watts in effect just before the override
    /// applied: the restore target on focus-out.
    pub restore_w: u32,
}

/// What a focus change should do to TDP. Restore semantics
/// (audit row 5, defined here):
/// - Focus enters a game with a TDP override: snapshot the
///   current hardware watts (the user's global state at that
///   moment) and apply the override.
/// - Focus leaves to a game without an override, another app,
///   or the shell: restore the snapshot — the user's global
///   setting as it was when the game took focus, never a
///   hardcoded value.
/// - If the hardware watts at focus-out differ from the
///   override's watts, someone changed the global TDP while
///   the override was active (the quick panel's global TDP
///   buttons write the hardware directly). That change wins:
///   no restore happens, and if focus moves straight into
///   another override game, the changed value becomes that
///   game's restore snapshot.
/// - A global change made while an override is active is
///   therefore effective immediately and survives focus-out;
///   on the NEXT focus into an override game the daemon
///   snapshots the then-current global watts as usual.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TdpPlan {
    /// Watts to write as a restore, before any apply.
    pub restore: Option<u32>,
    /// (app_id, watts to apply, restore snapshot for it).
    pub apply: Option<(String, u32, u32)>,
}

pub fn plan_tdp_transition(
    active: Option<&ActiveGameTdp>,
    want: Option<(&str, u32)>,
    current_w: Option<u32>,
) -> TdpPlan {
    if let (Some(a), Some((app, _))) = (active, want) {
        if a.app_id == app {
            return TdpPlan::default(); // already holding this game's override
        }
    }
    let mut plan = TdpPlan::default();
    // The watts that count as "global" once any active
    // override is released.
    let mut global_w = current_w;
    if let Some(a) = active {
        if current_w == Some(a.watts) {
            plan.restore = Some(a.restore_w);
            global_w = Some(a.restore_w);
        }
        // else: external (global) change during the override;
        // it wins, no restore, and it is the new global.
    }
    if let (Some((app, watts)), Some(g)) = (want, global_w) {
        plan.apply = Some((app.to_string(), watts, g));
    }
    plan
}

/// OSK settings (spec 6.7.3): the pinned wvkbd height, shared
/// by the wvkbd unit's `-L` flag and Tongs' grid model. In
/// tongs.toml as `[osk] height = 132`.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct OskSettings {
    pub height: Option<u32>,
    /// Auto-show the OSK when a text field gains focus (the
    /// input-method bridge). In tongs.toml as
    /// `[osk] auto_show = false` to disable; default on.
    pub auto_show: Option<bool>,
}

/// Hardware preferences (spec 9.1/9.4): the user's chosen
/// charge limit and fan-curve preset, in tongs.toml as
/// `[hardware] charge_limit = 80` / `fan_curve = "balanced"`.
/// Absent charge_limit means the device profile default
/// (80 on every current profile); absent fan_curve means the
/// firmware curve is left alone. The daemon applies both at
/// startup — the ASUS threshold is not guaranteed to survive
/// a reboot, so the desired value lives here, not only in
/// the EC.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct HardwareSettings {
    pub charge_limit: Option<u32>,
    pub fan_curve: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct TableFile {
    apps: BTreeMap<String, AppOverride>,
    osk: OskSettings,
    hardware: HardwareSettings,
    perf: PerfSettings,
}

#[derive(Debug, Clone, Default)]
pub struct OverrideTable {
    apps: BTreeMap<String, AppOverride>,
    osk_height: Option<u32>,
    osk_auto_show: Option<bool>,
    hardware: HardwareSettings,
    perf: PerfSettings,
}

impl OverrideTable {
    pub fn lookup(&self, app_id: &str) -> Option<&AppOverride> {
        self.apps.get(app_id)
    }

    /// All app entries, in app-id order (the per-game panel's
    /// game list).
    pub fn iter(&self) -> impl Iterator<Item = (&String, &AppOverride)> {
        self.apps.iter()
    }

    /// Global overlay / FPS-limit settings ([perf] section).
    pub fn perf(&self) -> PerfSettings {
        self.perf
    }

    pub fn insert(&mut self, app_id: String, ov: AppOverride) {
        self.apps.insert(app_id, ov);
    }

    pub fn len(&self) -> usize {
        self.apps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.apps.is_empty()
    }

    /// Load the shipped defaults, then merge a user file over them
    /// (user entries replace shipped entries per app-id; the
    /// user's [osk] height replaces the shipped one).
    pub fn load(shipped: Option<&Path>, user: Option<&Path>) -> anyhow::Result<Self> {
        let mut table = OverrideTable::default();
        for path in [shipped, user].into_iter().flatten() {
            if path.exists() {
                let text = std::fs::read_to_string(path)?;
                let parsed: TableFile = toml::from_str(&text)?;
                for (k, v) in parsed.apps {
                    table.apps.insert(k, v);
                }
                if parsed.osk.height.is_some() {
                    table.osk_height = parsed.osk.height;
                }
                if parsed.osk.auto_show.is_some() {
                    table.osk_auto_show = parsed.osk.auto_show;
                }
                if parsed.hardware.charge_limit.is_some() {
                    table.hardware.charge_limit = parsed.hardware.charge_limit;
                }
                if parsed.hardware.fan_curve.is_some() {
                    table.hardware.fan_curve = parsed.hardware.fan_curve;
                }
                if parsed.perf.overlay.is_some() {
                    table.perf.overlay = parsed.perf.overlay;
                }
                if parsed.perf.fps_limit.is_some() {
                    table.perf.fps_limit = parsed.perf.fps_limit;
                }
            }
        }
        Ok(table)
    }

    pub fn from_toml_str(text: &str) -> anyhow::Result<Self> {
        let parsed: TableFile = toml::from_str(text)?;
        Ok(OverrideTable {
            apps: parsed.apps,
            osk_height: parsed.osk.height,
            osk_auto_show: parsed.osk.auto_show,
            hardware: parsed.hardware,
            perf: parsed.perf,
        })
    }

    /// The user's chosen charge limit, when they set one.
    pub fn hardware_charge_limit(&self) -> Option<u32> {
        self.hardware.charge_limit
    }

    /// The user's chosen fan-curve preset name, when set.
    pub fn hardware_fan_curve(&self) -> Option<&str> {
        self.hardware.fan_curve.as_deref()
    }

    /// The pinned OSK height (spec 6.7.3): the [osk] setting
    /// when configured, else the built-in default, which the
    /// shipped tongs-defaults.toml also states.
    pub fn osk_height(&self) -> u32 {
        self.osk_height
            .unwrap_or(crate::osk::DEFAULT_OSK_HEIGHT)
    }

    /// Whether the input-method bridge may auto-show the OSK on
    /// text focus: the [osk] setting when configured, else on.
    pub fn osk_auto_show(&self) -> bool {
        self.osk_auto_show.unwrap_or(true)
    }
}

/// Set one `key = value` line inside the [hardware] section of
/// a tongs.toml text, preserving everything else byte-for-byte
/// (the user's app overrides and comments are theirs). Creates
/// the section at the end when absent. Pure text surgery so it
/// is unit-testable; the caller writes the result back.
pub fn set_hardware_value(text: &str, key: &str, value: &str) -> String {
    // Delegates to the generic section writer (below): the
    // original hand-rolled version could append a duplicate
    // [hardware] section when the section sat mid-file with
    // later sections after it — a shape the per-game and
    // [perf] writers now create routinely.
    set_section_value(text, "[hardware]", key, Some(value))
}

/// Set or remove one `key = value` line inside a named
/// `[section]` of a tongs.toml text, preserving everything else
/// byte-for-byte. `value = None` removes the key's line (used
/// to clear a per-game choice back to the global/default
/// behaviour). Creates the section at the end when absent.
/// Pure text surgery, unit-testable like set_hardware_value.
pub fn set_section_value(text: &str, section_header: &str, key: &str, value: Option<&str>) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_section = false;
    let mut done = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_section && !done {
                if let Some(v) = value {
                    out.push(format!("{key} = {v}"));
                }
                done = true;
            }
            in_section = trimmed == section_header;
            out.push(line.to_string());
            continue;
        }
        if in_section && !done {
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim() == key {
                    if let Some(v) = value {
                        out.push(format!("{key} = {v}"));
                    }
                    done = true;
                    continue;
                }
            }
        }
        out.push(line.to_string());
    }
    if in_section && !done {
        if let Some(v) = value {
            out.push(format!("{key} = {v}"));
        }
        done = true;
    }
    if !done {
        if let Some(v) = value {
            if !out.is_empty() {
                out.push(String::new());
            }
            out.push(section_header.to_string());
            out.push(format!("{key} = {v}"));
        }
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// The `[apps."<id>"]` section header for an app id, with the
/// id TOML-escaped for the quoted key form.
pub fn app_section_header(app_id: &str) -> String {
    format!("[apps.\"{}\"]", app_id.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Set or remove one key inside an app's override entry.
pub fn set_app_value(text: &str, app_id: &str, key: &str, value: Option<&str>) -> String {
    set_section_value(text, &app_section_header(app_id), key, value)
}

/// Shipped defaults for the spec Section 11 test app list. Kept in
/// sync with config/handheld/tongs-defaults.toml in the niello repo;
/// this constant is the fallback when the file is missing.
pub const SHIPPED_DEFAULTS_TOML: &str = r#"
[apps."com.valvesoftware.Steam"]
virtual_target = "xbox"

[apps."gamescope"]
force_game = true
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_overrides() {
        let t = OverrideTable::from_toml_str(
            r#"
[apps."my.game"]
force_game = true
pointer_sensitivity = 1.5
"#,
        )
        .unwrap();
        let ov = t.lookup("my.game").unwrap();
        assert!(ov.force_game);
        assert_eq!(ov.pointer_sensitivity, Some(1.5));
    }

    #[test]
    fn user_file_overrides_shipped() {
        let dir = tempfile::tempdir().unwrap();
        let shipped = dir.path().join("shipped.toml");
        let user = dir.path().join("user.toml");
        std::fs::write(&shipped, "[apps.\"a.b\"]\nforce_game = true\n").unwrap();
        std::fs::write(&user, "[apps.\"a.b\"]\nforce_shell = true\n").unwrap();
        let t = OverrideTable::load(Some(&shipped), Some(&user)).unwrap();
        let ov = t.lookup("a.b").unwrap();
        assert!(ov.force_shell);
        assert!(!ov.force_game);
    }

    #[test]
    fn osk_height_defaults_and_overrides() {
        let t = OverrideTable::from_toml_str("").unwrap();
        assert_eq!(t.osk_height(), crate::osk::DEFAULT_OSK_HEIGHT);
        let t = OverrideTable::from_toml_str("[osk]\nheight = 150\n").unwrap();
        assert_eq!(t.osk_height(), 150);
    }

    #[test]
    fn osk_auto_show_defaults_on_and_overrides() {
        let t = OverrideTable::from_toml_str("").unwrap();
        assert!(t.osk_auto_show());
        let t = OverrideTable::from_toml_str("[osk]\nauto_show = false\n").unwrap();
        assert!(!t.osk_auto_show());
        let t = OverrideTable::from_toml_str("[osk]\nauto_show = true\n").unwrap();
        assert!(t.osk_auto_show());
    }

    #[test]
    fn hardware_settings_parse_and_merge() {
        let t = OverrideTable::from_toml_str("[hardware]\ncharge_limit = 90\nfan_curve = \"quiet\"\n").unwrap();
        assert_eq!(t.hardware_charge_limit(), Some(90));
        assert_eq!(t.hardware_fan_curve(), Some("quiet"));
        let t = OverrideTable::from_toml_str("").unwrap();
        assert_eq!(t.hardware_charge_limit(), None);
        assert_eq!(t.hardware_fan_curve(), None);
    }

    #[test]
    fn set_hardware_value_creates_and_updates() {
        // Creates the section in an empty file.
        let s = set_hardware_value("", "charge_limit", "80");
        let t = OverrideTable::from_toml_str(&s).unwrap();
        assert_eq!(t.hardware_charge_limit(), Some(80));
        // Updates in place, preserving other content.
        let orig = "# mine\n[apps.\"a.b\"]\nforce_game = true\n\n[hardware]\ncharge_limit = 80\nfan_curve = \"quiet\"\n";
        let s = set_hardware_value(orig, "charge_limit", "100");
        assert!(s.contains("force_game = true"));
        assert!(s.contains("fan_curve = \"quiet\""));
        let t = OverrideTable::from_toml_str(&s).unwrap();
        assert_eq!(t.hardware_charge_limit(), Some(100));
        // Inserts a new key into an existing section, before the
        // next section starts.
        let orig = "[hardware]\ncharge_limit = 80\n\n[osk]\nheight = 132\n";
        let s = set_hardware_value(orig, "fan_curve", "\"balanced\"");
        let t = OverrideTable::from_toml_str(&s).unwrap();
        assert_eq!(t.hardware_fan_curve(), Some("balanced"));
        assert_eq!(t.osk_height(), 132);
    }

    #[test]
    fn per_game_perf_fields_parse() {
        let t = OverrideTable::from_toml_str(
            "[apps.\"my.game\"]\ntdp = \"turbo\"\nlaunch_preset = \"battery\"\nvirtual_target = \"dualsense\"\n\n[apps.\"other.game\"]\ntdp = 17\n",
        )
        .unwrap();
        let ov = t.lookup("my.game").unwrap();
        assert_eq!(ov.tdp, Some(TdpSetting::Named("turbo".into())));
        assert_eq!(ov.launch_preset.as_deref(), Some("battery"));
        assert!(ov.has_perf_choice());
        let ov2 = t.lookup("other.game").unwrap();
        assert_eq!(ov2.tdp, Some(TdpSetting::Watts(17)));
        assert_eq!(ov2.tdp.as_ref().unwrap().display(), "17W");
        assert_eq!(ov2.tdp.as_ref().unwrap().as_cli_name(), "17");
    }

    #[test]
    fn perf_section_parses() {
        let t = OverrideTable::from_toml_str("[perf]\noverlay = \"full\"\nfps_limit = 40\n").unwrap();
        assert_eq!(t.perf().overlay, Some(OverlayLevel::Full));
        assert_eq!(t.perf().fps_limit, Some(40));
        let t = OverrideTable::from_toml_str("").unwrap();
        assert_eq!(t.perf(), PerfSettings::default());
    }

    #[test]
    fn set_app_value_creates_updates_and_clears() {
        // Creates the entry.
        let s = set_app_value("", "my.game", "tdp", Some("\"turbo\""));
        let t = OverrideTable::from_toml_str(&s).unwrap();
        assert_eq!(t.lookup("my.game").unwrap().tdp, Some(TdpSetting::Named("turbo".into())));
        // Adds a second key to the same entry, preserving the first.
        let s = set_app_value(&s, "my.game", "launch_preset", Some("\"battery\""));
        let t = OverrideTable::from_toml_str(&s).unwrap();
        let ov = t.lookup("my.game").unwrap();
        assert!(ov.tdp.is_some() && ov.launch_preset.is_some());
        // Clearing removes only that key.
        let s = set_app_value(&s, "my.game", "tdp", None);
        let t = OverrideTable::from_toml_str(&s).unwrap();
        let ov = t.lookup("my.game").unwrap();
        assert!(ov.tdp.is_none() && ov.launch_preset.is_some());
        // Other sections and entries survive untouched.
        let orig = "[hardware]\ncharge_limit = 80\n\n[apps.\"a.b\"]\nforce_game = true\n";
        let s = set_app_value(orig, "c.d", "virtual_target", Some("\"dualsense\""));
        assert!(s.contains("charge_limit = 80") && s.contains("force_game = true"));
        let t = OverrideTable::from_toml_str(&s).unwrap();
        assert_eq!(t.lookup("c.d").unwrap().virtual_target.as_deref(), Some("dualsense"));
    }

    #[test]
    fn tdp_transition_restore_semantics() {
        let active = ActiveGameTdp { app_id: "g1".into(), watts: 25, restore_w: 15 };
        // Same game refocused: keep.
        assert_eq!(plan_tdp_transition(Some(&active), Some(("g1", 25)), Some(25)), TdpPlan::default());
        // Leave to shell, hardware untouched: restore the global snapshot.
        assert_eq!(
            plan_tdp_transition(Some(&active), None, Some(25)),
            TdpPlan { restore: Some(15), apply: None }
        );
        // Global changed during the override (hardware now 13, not 25):
        // the change wins, no restore.
        assert_eq!(plan_tdp_transition(Some(&active), None, Some(13)), TdpPlan::default());
        // Game -> game, untouched: restore first game's snapshot, then
        // apply the second with that snapshot as its restore target.
        assert_eq!(
            plan_tdp_transition(Some(&active), Some(("g2", 9)), Some(25)),
            TdpPlan { restore: Some(15), apply: Some(("g2".into(), 9, 15)) }
        );
        // Game -> game after a global change: no restore; the changed
        // global becomes the second game's snapshot.
        assert_eq!(
            plan_tdp_transition(Some(&active), Some(("g2", 9)), Some(13)),
            TdpPlan { restore: None, apply: Some(("g2".into(), 9, 13)) }
        );
        // Enter from global: snapshot current watts.
        assert_eq!(
            plan_tdp_transition(None, Some(("g1", 25)), Some(15)),
            TdpPlan { restore: None, apply: Some(("g1".into(), 25, 15)) }
        );
        // No override anywhere: nothing.
        assert_eq!(plan_tdp_transition(None, None, Some(15)), TdpPlan::default());
    }

    #[test]
    fn missing_files_are_empty_table() {
        let t = OverrideTable::load(None, None).unwrap();
        assert!(t.is_empty());
    }
}
