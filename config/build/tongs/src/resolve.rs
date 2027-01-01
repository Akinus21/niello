//! Per-app profile resolution (proposal
//! niello-handheld-per-app-pad-profiles-proposal-2026-12-29-v1,
//! Sections 2-3; approved with all recommendations Dec 29,
//! 2026).
//!
//! Every focused window resolves to exactly one pad profile,
//! and the profile's class decides the pad's nature:
//!   Game    — raw passthrough, the shell fully out of the way
//!   Tuned   — a named per-app scheme (Iron is the proof)
//!   Generic — the one desktop fallback for untuned apps
//!
//! Resolution is a ladder, first match wins, and the match is
//! recorded as the resolution's `why` — a first-class value
//! the bar, the switcher and the editor all show:
//!   1. temporary override ("switch now" in the switcher;
//!      runtime state only, dies when the focused app changes)
//!   2. his association (`profile =` in his tongs.toml)
//!   3. shipped association (`profile =` in the defaults file)
//!   4. game detection (the classify.rs patterns, demoted to
//!      this rung; his/shipped force_game entries land here
//!      in spirit — they resolve to the Game profile with the
//!      attribution of the layer that declared them)
//!   5. Generic Desktop (niello-shell under its label)
//!
//! Failure direction (proposal 2.3): detection requires
//! positive evidence and the default is Generic — a false
//! Generic degrades a game but keeps the shell drivable so
//! the classification can be fixed in the moment; a false
//! Game strands the pad dead inside a desktop app.
//!
//! Dialog transparency (proposal 2.2, decision 11): portal
//! and agent windows are separate niri windows with their
//! own app-ids; classifying them on their own would flip the
//! profile for the dialog's lifetime (a file picker opened
//! from a game would drop the pad into Generic mid-game).
//! Focus events from TRANSPARENT_APP_IDS do not re-resolve
//! at all: resolve() returns None and the caller keeps the
//! previous window's resolution in force.

use crate::classify::{classify_with_context, Class, WindowInfo};
use crate::profile::OverrideTable;

/// The fallback profile: today's niello-shell, labelled
/// Generic Desktop (proposal 3.3). Gabriel's user copy of
/// niello-shell (his D-pad picks, his Menu binding) IS his
/// copy of Generic — the shadow layout makes that automatic.
pub const GENERIC_PROFILE: &str = "niello-shell";
/// The shipped passthrough game profile.
pub const GAME_PROFILE: &str = "niello-game";
/// The DualSense passthrough variant (gyro axes).
pub const GAME_PROFILE_DUALSENSE: &str = "niello-game-dualsense";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileClass {
    Game,
    Tuned,
    Generic,
}

impl ProfileClass {
    pub fn parse(s: &str) -> Option<ProfileClass> {
        match s.to_lowercase().as_str() {
            "game" => Some(ProfileClass::Game),
            "tuned" => Some(ProfileClass::Tuned),
            "generic" => Some(ProfileClass::Generic),
            _ => None,
        }
    }

    /// The tongs.toml / state-output spelling.
    pub fn name(&self) -> &'static str {
        match self {
            ProfileClass::Game => "game",
            ProfileClass::Tuned => "tuned",
            ProfileClass::Generic => "generic",
        }
    }
}

/// Which rung of the ladder fired. The state spelling is
/// what `tongs state` prints as profile_why=; the phrase is
/// what the indicator toast and the switcher show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Temporary,
    Yours,
    /// A doctor-created association (auto-layer system,
    /// Jan 1, 2027): same rung as Yours (it lives in his
    /// tongs.toml — the only writable layer), but the entry
    /// carries `auto = true`, so surfaces can attribute it
    /// honestly instead of claiming he made it.
    Auto,
    Shipped,
    DetectedGame,
    Fallback,
}

impl Why {
    pub fn name(&self) -> &'static str {
        match self {
            Why::Temporary => "temporary",
            Why::Yours => "yours",
            Why::Auto => "auto",
            Why::Shipped => "shipped",
            Why::DetectedGame => "detected",
            Why::Fallback => "fallback",
        }
    }

    /// Plain-words form for the toast / switcher header.
    pub fn phrase(&self) -> &'static str {
        match self {
            Why::Temporary => "temporary override",
            Why::Yours => "your profile",
            Why::Auto => "automatic profile",
            Why::Shipped => "built-in profile",
            Why::DetectedGame => "detected game",
            Why::Fallback => "no profile for this app",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Resolution {
    /// InputPlumber profile name to hold for the window.
    pub profile: String,
    pub class: ProfileClass,
    pub why: Why,
    /// Display label (metadata label, else the builtin
    /// table, else the profile name itself).
    pub label: String,
}

/// Shell-surface app-ids that are transparent to resolution
/// (proposal 2.2): portal dialogs and auth agents. Their
/// focus events never re-resolve. Layer surfaces (Noctalia
/// panels) never enter the niri window stream at all; this
/// list covers the real-window agents. The 300 ms debounce
/// absorbs sub-dialog flicker; this covers long-lived ones.
pub const TRANSPARENT_APP_IDS: &[&str] = &[
    // xdg-desktop-portal backends (file choosers, etc.)
    "org.freedesktop.impl.portal.desktop.gtk",
    "org.freedesktop.impl.portal.desktop.kde",
    "xdg-desktop-portal-gtk",
    // polkit agents
    "org.gnome.polkit.gnome-authentication-agent-1",
    "polkit-gnome-authentication-agent-1",
    "org.kde.polkit-kde-authentication-agent-1",
    "lxqt-policykit-agent",
    // GNOME keyring / ssh askpass prompters
    "gcr-prompter",
    "Gcr-prompter",
    "org.gnome.keyring.prompter",
    "pinentry",
    "pinentry-gnome3",
    "pinentry-gtk-2",
    "pinentry-qt",
];

pub fn is_transparent(app_id: &str) -> bool {
    TRANSPARENT_APP_IDS.contains(&app_id)
}

/// Builtin class/label for the profiles the image has always
/// carried, used when no [profiles] metadata declares them
/// (a defaults file from before the metadata existed, or the
/// file missing entirely). Metadata wins over this table.
fn builtin_info(name: &str) -> Option<(ProfileClass, &'static str)> {
    match name {
        "niello-shell" => Some((ProfileClass::Generic, "Generic Desktop")),
        "niello-game" => Some((ProfileClass::Game, "Passthrough")),
        "niello-game-dualsense" => Some((ProfileClass::Game, "Passthrough (DualSense)")),
        "niello-keys" => Some((ProfileClass::Tuned, "Iron")),
        "niello-keys2" => Some((ProfileClass::Tuned, "Windows")),
        "niello-keys3" => Some((ProfileClass::Tuned, "System")),
        "niello-keys4" => Some((ProfileClass::Tuned, "More")),
        _ => None,
    }
}

/// Internal profiles that exist for the shell's own machinery
/// and are never resolution results or editor content.
pub fn is_internal(name: &str) -> bool {
    // niello-panel joined the set with the panel profile
    // (audit gap 11): like the OSK and capture profiles it is
    // a daemon mechanism, never a user-facing scheme.
    matches!(name, "niello-osk" | "niello-capture" | "niello-panel")
}

/// The class and display label for a profile name: declared
/// metadata first, then the builtin table, then the name
/// itself as a Tuned scheme (a user-created profile is a
/// tuned scheme by construction — it exists because someone
/// made it for an app).
pub fn profile_info(table: &OverrideTable, name: &str) -> (ProfileClass, String) {
    let meta = table.profile_meta(name);
    let class = meta
        .and_then(|m| m.class.as_deref())
        .and_then(ProfileClass::parse)
        .or_else(|| builtin_info(name).map(|(c, _)| c))
        .unwrap_or(ProfileClass::Tuned);
    let label = meta
        .and_then(|m| m.label.clone())
        .or_else(|| builtin_info(name).map(|(_, l)| l.to_string()))
        .unwrap_or_else(|| name.to_string());
    (class, label)
}

fn from_profile(table: &OverrideTable, profile: &str, why: Why) -> Resolution {
    let (class, label) = profile_info(table, profile);
    Resolution {
        profile: profile.to_string(),
        class,
        why,
        label,
    }
}

fn game(table: &OverrideTable, why: Why) -> Resolution {
    from_profile(table, GAME_PROFILE, why)
}

/// Resolve one focused window to a profile. `temp` is the
/// daemon's temporary override as (app_id, profile), already
/// cleared by the caller when a different app took focus.
/// Returns None for transparent windows: keep the previous
/// resolution in force.
pub fn resolve(
    win: &WindowInfo,
    table: &OverrideTable,
    on_games_workspace: bool,
    temp: Option<(&str, &str)>,
) -> Option<Resolution> {
    if is_transparent(&win.app_id) {
        return None;
    }
    // 1. Temporary override.
    if let Some((app, profile)) = temp {
        if app == win.app_id {
            return Some(from_profile(table, profile, Why::Temporary));
        }
    }
    // 2. His association. A doctor-created entry (auto =
    // true) attributes as Auto: same rung, honest label.
    if let Some(p) = table.user_association(&win.app_id) {
        let auto = table
            .user_entry(&win.app_id)
            .is_some_and(|e| e.auto == Some(true));
        return Some(from_profile(
            table,
            p,
            if auto { Why::Auto } else { Why::Yours },
        ));
    }
    // His explicit force_game is an association to the Game
    // profile in everything but spelling.
    if table
        .user_entry(&win.app_id)
        .is_some_and(|e| e.force_game)
    {
        return Some(game(table, Why::Yours));
    }
    // 3. Shipped association.
    if let Some(p) = table.shipped_association(&win.app_id) {
        return Some(from_profile(table, p, Why::Shipped));
    }
    if table
        .shipped_entry(&win.app_id)
        .is_some_and(|e| e.force_game)
    {
        return Some(game(table, Why::Shipped));
    }
    // 4. Game detection. classify_with_context carries the
    // builtin patterns, the launcher rules and the narrow
    // Games-workspace inheritance; its merged-override check
    // also honours force_shell in both layers (a forced-shell
    // app never reaches this rung as a game). The Steam-client
    // hardcode inside classify is now only a safety net for a
    // missing defaults file: with the shipped associations
    // present, Steam resolves at rung 3 and never gets here.
    if classify_with_context(win, table, on_games_workspace) == Class::Game {
        return Some(game(table, Why::DetectedGame));
    }
    // 5. Generic Desktop.
    Some(from_profile(table, GENERIC_PROFILE, Why::Fallback))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::OverrideTable;

    fn win(app_id: &str) -> WindowInfo {
        WindowInfo {
            app_id: app_id.to_string(),
            ..Default::default()
        }
    }

    fn shipped_table() -> OverrideTable {
        OverrideTable::from_toml_str(crate::profile::SHIPPED_DEFAULTS_TOML).unwrap()
    }

    #[test]
    fn untuned_app_falls_back_to_generic() {
        // from_toml_str is a single layer (treated as his);
        // an empty table still resolves everything to Generic.
        let t = OverrideTable::default();
        let r = resolve(&win("com.spotify.Client"), &t, false, None).unwrap();
        assert_eq!(r.profile, "niello-shell");
        assert_eq!(r.class, ProfileClass::Generic);
        assert_eq!(r.why, Why::Fallback);
        assert_eq!(r.label, "Generic Desktop");
    }

    #[test]
    fn shipped_associations_resolve_at_the_shipped_rung() {
        // The fallback constant stands in for the shipped file:
        // from_toml_str loads it as one layer, so emulate the
        // layering by loading it as the shipped file.
        let dir = tempfile::tempdir().unwrap();
        let shipped = dir.path().join("shipped.toml");
        std::fs::write(&shipped, crate::profile::SHIPPED_DEFAULTS_TOML).unwrap();
        let t = OverrideTable::load(Some(&shipped), None).unwrap();
        let r = resolve(&win("org.blueak.iron"), &t, false, None).unwrap();
        assert_eq!(r.profile, "niello-keys");
        assert_eq!(r.class, ProfileClass::Tuned);
        assert_eq!(r.why, Why::Shipped);
        assert_eq!(r.label, "Iron");
        let r = resolve(&win("com.valvesoftware.Steam"), &t, false, None).unwrap();
        assert_eq!(r.profile, "niello-game");
        assert_eq!(r.class, ProfileClass::Game);
        assert_eq!(r.why, Why::Shipped);
        let _ = shipped_table();
    }

    #[test]
    fn his_association_beats_shipped_and_detection() {
        let dir = tempfile::tempdir().unwrap();
        let shipped = dir.path().join("shipped.toml");
        let user = dir.path().join("user.toml");
        std::fs::write(&shipped, crate::profile::SHIPPED_DEFAULTS_TOML).unwrap();
        std::fs::write(&user, "[apps.\"org.blueak.iron\"]\nprofile = \"my-iron\"\n").unwrap();
        let t = OverrideTable::load(Some(&shipped), Some(&user)).unwrap();
        let r = resolve(&win("org.blueak.iron"), &t, false, None).unwrap();
        assert_eq!(r.profile, "my-iron");
        assert_eq!(r.why, Why::Yours);
        // An unknown user profile is a Tuned scheme labelled
        // by its name.
        assert_eq!(r.class, ProfileClass::Tuned);
        assert_eq!(r.label, "my-iron");
    }

    #[test]
    fn doctor_association_attributes_as_auto() {
        let t = OverrideTable::from_toml_str(
            "[apps.\"io.github.kolunmi.Bazaar\"]\nprofile = \"bazaar\"\nauto = true\n\n[apps.\"my.app\"]\nprofile = \"mine\"\n",
        )
        .unwrap();
        let r = resolve(&win("io.github.kolunmi.Bazaar"), &t, false, None).unwrap();
        assert_eq!(r.profile, "bazaar");
        assert_eq!(r.why, Why::Auto);
        assert_eq!(r.why.name(), "auto");
        // A hand-made association in the same file stays Yours.
        let r = resolve(&win("my.app"), &t, false, None).unwrap();
        assert_eq!(r.why, Why::Yours);
    }

    #[test]
    fn temporary_override_beats_everything_and_is_app_scoped() {
        let t = OverrideTable::default();
        let temp = Some(("com.spotify.Client", "niello-game"));
        let r = resolve(&win("com.spotify.Client"), &t, false, temp).unwrap();
        assert_eq!(r.profile, "niello-game");
        assert_eq!(r.why, Why::Temporary);
        // A different app ignores the override entirely.
        let r = resolve(&win("org.blueak.iron"), &t, false, temp).unwrap();
        assert_eq!(r.why, Why::Fallback);
    }

    #[test]
    fn detection_still_catches_the_patterns() {
        let t = OverrideTable::default();
        for id in [
            "steam_app_1245620",
            "gamescope",
            "org.libretro.RetroArch",
            "com.moonlight_stream.Moonlight",
            "some.game.exe",
        ] {
            let r = resolve(&win(id), &t, false, None).unwrap();
            assert_eq!(r.class, ProfileClass::Game, "{id}");
            assert_eq!(r.why, Why::DetectedGame, "{id}");
            assert_eq!(r.profile, "niello-game", "{id}");
        }
        // Launchers stay shell class (their children classify
        // on their own app-ids).
        let r = resolve(&win("com.heroicgameslauncher.hgl"), &t, false, None).unwrap();
        assert_eq!(r.class, ProfileClass::Generic);
    }

    #[test]
    fn force_shell_beats_detection_and_force_game_attributes() {
        let t = OverrideTable::from_toml_str(
            "[apps.\"steam_app_999\"]\nforce_shell = true\n\n[apps.\"org.blueak.iron\"]\nforce_game = true\n",
        )
        .unwrap();
        let r = resolve(&win("steam_app_999"), &t, false, None).unwrap();
        assert_eq!(r.class, ProfileClass::Generic);
        assert_eq!(r.why, Why::Fallback);
        // from_toml_str loads as his layer: force_game is his.
        let r = resolve(&win("org.blueak.iron"), &t, false, None).unwrap();
        assert_eq!(r.class, ProfileClass::Game);
        assert_eq!(r.why, Why::Yours);
    }

    #[test]
    fn transparent_windows_do_not_resolve() {
        let t = OverrideTable::default();
        for id in [
            "org.freedesktop.impl.portal.desktop.gtk",
            "gcr-prompter",
            "org.kde.polkit-kde-authentication-agent-1",
        ] {
            assert!(resolve(&win(id), &t, false, None).is_none(), "{id}");
            assert!(is_transparent(id));
        }
        assert!(!is_transparent("org.blueak.iron"));
    }

    #[test]
    fn metadata_overrides_the_builtin_table() {
        let t = OverrideTable::from_toml_str(
            "[profiles.\"niello-shell\"]\nclass = \"generic\"\nlabel = \"Desktop (mine)\"\n\n[profiles.\"custom\"]\nclass = \"game\"\nlabel = \"My Game Scheme\"\n",
        )
        .unwrap();
        let (class, label) = profile_info(&t, "niello-shell");
        assert_eq!(class, ProfileClass::Generic);
        assert_eq!(label, "Desktop (mine)");
        let (class, label) = profile_info(&t, "custom");
        assert_eq!(class, ProfileClass::Game);
        assert_eq!(label, "My Game Scheme");
        // Builtin table still covers undeclared known names.
        let (class, label) = profile_info(&t, "niello-keys3");
        assert_eq!(class, ProfileClass::Tuned);
        assert_eq!(label, "System");
    }
}
