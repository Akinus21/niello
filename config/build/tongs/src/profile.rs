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

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct TableFile {
    apps: BTreeMap<String, AppOverride>,
}

#[derive(Debug, Clone, Default)]
pub struct OverrideTable {
    apps: BTreeMap<String, AppOverride>,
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
    /// (user entries replace shipped entries per app-id).
    pub fn load(shipped: Option<&Path>, user: Option<&Path>) -> anyhow::Result<Self> {
        let mut table = OverrideTable::default();
        for path in [shipped, user].into_iter().flatten() {
            if path.exists() {
                let text = std::fs::read_to_string(path)?;
                let parsed: TableFile = toml::from_str(&text)?;
                for (k, v) in parsed.apps {
                    table.apps.insert(k, v);
                }
            }
        }
        Ok(table)
    }

    pub fn from_toml_str(text: &str) -> anyhow::Result<Self> {
        let parsed: TableFile = toml::from_str(text)?;
        Ok(OverrideTable { apps: parsed.apps })
    }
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
    fn missing_files_are_empty_table() {
        let t = OverrideTable::load(None, None).unwrap();
        assert!(t.is_empty());
    }
}
