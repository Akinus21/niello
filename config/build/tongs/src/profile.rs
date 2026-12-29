//! Per-app override table (spec Section 6.8).
//!
//! Shipped defaults live in the image; the user table at
//! ~/.config/niello/tongs.toml overrides them per app-id. Overrides
//! are data, not code: fixing one hostile app never needs a release.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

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
}

#[derive(Debug, Clone, Default)]
pub struct OverrideTable {
    apps: BTreeMap<String, AppOverride>,
    osk_height: Option<u32>,
    osk_auto_show: Option<bool>,
    hardware: HardwareSettings,
}

impl OverrideTable {
    pub fn lookup(&self, app_id: &str) -> Option<&AppOverride> {
        self.apps.get(app_id)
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
    let mut out: Vec<String> = Vec::new();
    let mut in_hardware = false;
    let mut done = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_hardware && !done {
                out.push(format!("{key} = {value}"));
                done = true;
            }
            in_hardware = trimmed == "[hardware]";
            out.push(line.to_string());
            continue;
        }
        if in_hardware && !done {
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim() == key {
                    out.push(format!("{key} = {value}"));
                    done = true;
                    continue;
                }
            }
        }
        out.push(line.to_string());
    }
    if in_hardware && !done {
        out.push(format!("{key} = {value}"));
        done = true;
    }
    if !done {
        if !out.is_empty() {
            out.push(String::new());
        }
        out.push("[hardware]".to_string());
        out.push(format!("{key} = {value}"));
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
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
    fn missing_files_are_empty_table() {
        let t = OverrideTable::load(None, None).unwrap();
        assert!(t.is_empty());
    }
}
