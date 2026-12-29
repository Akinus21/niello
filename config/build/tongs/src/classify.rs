//! Window classification (spec Sections 5.3, 6.4 item 3).
//!
//! Decides whether a window is a game (GAME mode) or an app (SHELL
//! mode). Classification is by app-id first, then by the per-app
//! override table, then by launcher-child inheritance. Fullscreen is
//! never the trigger (spec 7.2).

use crate::profile::{AppOverride, OverrideTable};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Game,
    App,
}

/// Window facts Tongs gets from the niri event stream.
#[derive(Debug, Clone, Default)]
pub struct WindowInfo {
    pub id: u64,
    pub app_id: String,
    pub title: String,
    pub workspace: String,
    pub is_fullscreen: bool,
}

/// app-ids that are launchers: their game children inherit Games
/// classification where the child window can be tied back to them.
pub const LAUNCHER_APP_IDS: &[&str] = &[
    "com.valvesoftware.Steam",
    "com.heroicgameslauncher.hgl",
    "net.lutris.Lutris",
];

/// app-ids that are games or game runtimes by construction.
fn builtin_game(app_id: &str) -> bool {
    let id = app_id.to_lowercase();
    id == "gamescope"
        || id.starts_with("steam_app_")       // Steam titles under Proton/native
        || id.contains("proton")
        || id.ends_with(".exe")              // wine windows keep the exe name
        || id.starts_with("org.winehq")
        || id.contains("retroarch")
        // Emulation frontends (content pack, audit row 36): ES-DE's
        // window app-id; RetroArch is covered by the check above.
        || id.contains("emulationstation")
        || id.starts_with("org.es_de")
        // Streaming clients (audit row 37): Moonlight and Chiaki-ng
        // are GAME class, not launcher-class. Unlike Heroic/Lutris
        // (stores/libraries, shell class; their children classify on
        // their own), a streaming client's window IS the play surface
        // for the whole session — the same reasoning that makes the
        // Steam client itself GAME class. Game mode gives them the
        // game input profile while they are focused.
        || id.contains("moonlight")
        || id.contains("chiaki")
}

/// Classify one window. Override table wins over builtins in both
/// directions (spec 6.8: force game / force shell per app-id).
pub fn classify(win: &WindowInfo, overrides: &OverrideTable) -> Class {
    if let Some(ov) = overrides.lookup(&win.app_id) {
        return class_from_override(ov);
    }
    // Steam client itself: Big Picture is game-mode (spec 7.3 rule 5
    // fallback: the Steam window is always GAME class, because its
    // desktop mode is fully pad-navigable through Steam Input).
    if win.app_id == "com.valvesoftware.Steam" {
        return Class::Game;
    }
    if LAUNCHER_APP_IDS.contains(&win.app_id.as_str()) {
        // The launcher UIs themselves are shell-driven (they are
        // stores and libraries, used briefly); their game children
        // classify on their own app-ids.
        return Class::App;
    }
    if builtin_game(&win.app_id) {
        return Class::Game;
    }
    Class::App
}

fn class_from_override(ov: &AppOverride) -> Class {
    if ov.force_game {
        Class::Game
    } else {
        // force_shell and plain sensitivity-only overrides both leave
        // the window in shell class unless a builtin says game and the
        // override does not force shell.
        Class::App
    }
}

/// Classify with inheritance: a window whose app-id is unknown but
/// which was spawned from a launcher workspace context inherits the
/// launcher's shelf. Kept deliberately narrow (spec 5.3 UNVERIFIED
/// fallback): only used when the window opened on the Games workspace
/// with a wine/proton-ish title token.
pub fn classify_with_context(
    win: &WindowInfo,
    overrides: &OverrideTable,
    on_games_workspace: bool,
) -> Class {
    let base = classify(win, overrides);
    if base == Class::Game {
        return base;
    }
    if overrides.lookup(&win.app_id).is_some() {
        return base;
    }
    if on_games_workspace {
        let t = win.title.to_lowercase();
        if t.contains("proton") || t.contains("wine") || win.app_id.to_lowercase().contains("wine") {
            return Class::Game;
        }
    }
    base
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

    #[test]
    fn steam_title_is_game() {
        let t = OverrideTable::default();
        assert_eq!(classify(&win("steam_app_1245620"), &t), Class::Game);
    }

    #[test]
    fn browser_is_app() {
        let t = OverrideTable::default();
        assert_eq!(classify(&win("org.blueak.iron"), &t), Class::App);
    }

    #[test]
    fn gamescope_window_is_game() {
        let t = OverrideTable::default();
        assert_eq!(classify(&win("gamescope"), &t), Class::Game);
    }

    #[test]
    fn launcher_ui_is_app_but_steam_client_is_game() {
        let t = OverrideTable::default();
        assert_eq!(classify(&win("com.heroicgameslauncher.hgl"), &t), Class::App);
        assert_eq!(classify(&win("com.valvesoftware.Steam"), &t), Class::Game);
    }

    #[test]
    fn override_forces_both_ways() {
        let mut t = OverrideTable::default();
        t.insert(
            "org.blueak.iron".to_string(),
            AppOverride {
                force_game: true,
                ..Default::default()
            },
        );
        assert_eq!(classify(&win("org.blueak.iron"), &t), Class::Game);
        let mut t2 = OverrideTable::default();
        t2.insert(
            "steam_app_999".to_string(),
            AppOverride {
                force_shell: true,
                ..Default::default()
            },
        );
        assert_eq!(classify(&win("steam_app_999"), &t2), Class::App);
    }

    #[test]
    fn emulation_and_streaming_clients_are_game() {
        let t = OverrideTable::default();
        assert_eq!(classify(&win("org.libretro.RetroArch"), &t), Class::Game);
        assert_eq!(
            classify(&win("org.es_de.EmulationStation-DE"), &t),
            Class::Game
        );
        assert_eq!(
            classify(&win("com.moonlight_stream.Moonlight"), &t),
            Class::Game
        );
        assert_eq!(
            classify(&win("io.github.streetpea.Chiaki4deck"), &t),
            Class::Game
        );
        // OBS is a desktop tool, never a game (audit row 34).
        assert_eq!(classify(&win("com.obsproject.Studio"), &t), Class::App);
    }

    #[test]
    fn wine_child_on_games_shelf_inherits() {
        let t = OverrideTable::default();
        let mut w = win("unknown-window");
        w.title = "ELDEN RING (Wine)".to_string();
        assert_eq!(classify_with_context(&w, &t, true), Class::Game);
        assert_eq!(classify_with_context(&w, &t, false), Class::App);
    }
}
