//! The unified launcher catalog (console launcher proposal,
//! Dec 31, 2026, Phase 0): Steam games + non-Steam shortcuts
//! (the library.rs readers, unchanged) PLUS every desktop
//! entry, merged into one list where apps are peers of games.
//!
//! Merge and identity (proposal 4.2): one tile per launchable
//! thing. Identity key: `steam:<appid>`, `shortcut:<u32>`,
//! `app:<desktop-id>`. De-duplication: many BoilR shortcuts
//! ARE desktop apps (Firefox, VLC were imported). When a
//! shortcut's canonical launch target matches a desktop
//! entry's, the shortcut tile wins (it carries artwork and
//! playtime) and the desktop twin is suppressed; the desktop
//! entry reappears if the shortcut is ever deleted. Matching
//! is by canonical target (Flatpak app id / resolved Exec),
//! never by name alone; same name with different targets
//! shows both tiles (proposal 10: a duplicate tile is a
//! smaller sin than a missing app).
//!
//! State (proposal 4.4): favourites, hidden apps, the launch
//! log and the launcher's focus memory live in ONE Tongs-owned
//! file, ~/.local/state/tongs/catalog.toml, written only
//! through these verbs (the profile store's single-writer
//! discipline). Recency for apps comes from the launch log:
//! only launches made through the catalog stamp an app
//! (proposal 4.2, stated plainly — Recent is exact for games,
//! approximate for apps).
//!
//! Rows are tab-separated for the surfaces (the library.rs
//! pattern: parsing lives here, renderers stay dumb):
//! kind, id, name, last_played, playtime_min, artwork ("-"
//! when none), running (0/1), meta, fav (0/1), icon ("-" when
//! none), app_id (window app id for profile resolution, "-"
//! when none), target (canonical launch target), hidden (0/1).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::library::{self, LibraryEntry};

// ── Desktop entries ───────────────────────────────────────────

/// One parsed .desktop file.
#[derive(Debug, Clone, PartialEq)]
pub struct DesktopEntry {
    /// Desktop id: the file's basename without ".desktop"
    /// (for Flatpak entries this IS the Flatpak app id).
    pub id: String,
    pub name: String,
    /// Raw Exec line.
    pub exec: String,
    /// Icon name or absolute path, if any.
    pub icon: Option<String>,
    /// StartupWMClass, if any: the window app id niri reports
    /// when it differs from the desktop id.
    pub wm_class: Option<String>,
    /// The desktop file itself (launch goes through it:
    /// `gio launch <path>`, never a re-parsed Exec).
    pub path: PathBuf,
}

impl DesktopEntry {
    /// The window app id this entry's windows carry: the
    /// StartupWMClass when the entry declares one, else the
    /// desktop id (the Flatpak case, and the common native
    /// case — the Billet apps.rs finding).
    pub fn window_app_id(&self) -> String {
        self.wm_class.clone().unwrap_or_else(|| self.id.clone())
    }
}

/// Parse one .desktop file's contents. Returns None for
/// non-applications and for Hidden/NoDisplay entries (the
/// launcher enumerates what a launcher would show).
pub fn parse_desktop_entry(path: &Path, contents: &str) -> Option<DesktopEntry> {
    let id = path
        .file_name()?
        .to_string_lossy()
        .strip_suffix(".desktop")?
        .to_string();
    let mut name: Option<String> = None;
    let mut exec: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut wm_class: Option<String> = None;
    let mut in_entry = false;
    for raw in contents.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        // Only unlocalised keys: "Name[de]" must not win, and
        // strip_prefix("Name=") never matches it.
        if line == "Hidden=true" || line == "NoDisplay=true" {
            return None;
        }
        if let Some(v) = line.strip_prefix("Type=") {
            if v != "Application" {
                return None;
            }
        } else if let Some(v) = line.strip_prefix("Name=") {
            if name.is_none() {
                name = Some(v.to_string());
            }
        } else if let Some(v) = line.strip_prefix("Exec=") {
            if exec.is_none() {
                exec = Some(v.to_string());
            }
        } else if let Some(v) = line.strip_prefix("Icon=") {
            if icon.is_none() && !v.is_empty() {
                icon = Some(v.to_string());
            }
        } else if let Some(v) = line.strip_prefix("StartupWMClass=") {
            if wm_class.is_none() && !v.is_empty() {
                wm_class = Some(v.to_string());
            }
        }
    }
    Some(DesktopEntry {
        name: name.unwrap_or_else(|| id.clone()),
        exec: exec.unwrap_or_default(),
        icon,
        wm_class,
        path: path.to_path_buf(),
        id,
    })
}

/// XDG application directories in precedence order (data home
/// first, per the XDG spec — a user entry shadows the system
/// entry of the same id), including both Flatpak export trees.
pub fn desktop_dirs() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    vec![
        PathBuf::from(format!("{home}/.local/share/applications")),
        PathBuf::from(format!(
            "{home}/.local/share/flatpak/exports/share/applications"
        )),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
        PathBuf::from("/usr/share/applications"),
    ]
}

/// Every visible desktop entry under `dirs`, deduped by id
/// (first directory wins).
pub fn load_desktop_entries(dirs: &[PathBuf]) -> Vec<DesktopEntry> {
    let mut by_id: BTreeMap<String, DesktopEntry> = BTreeMap::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("desktop"))
            .collect();
        paths.sort();
        for path in paths {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Some(entry) = parse_desktop_entry(&path, &text) {
                by_id.entry(entry.id.clone()).or_insert(entry);
            }
        }
    }
    by_id.into_values().collect()
}

// ── Canonical launch targets (dedupe keys) ────────────────────

/// The first non-flag token after `flatpak run` in an argv:
/// the Flatpak app id being run.
fn flatpak_run_target(argv: &[String]) -> Option<String> {
    if argv.len() < 2 || argv[1] != "run" {
        return None;
    }
    argv[2..]
        .iter()
        .find(|t| !t.starts_with('-'))
        .map(|t| format!("flatpak:{t}"))
}

/// Canonical target for an argv: `flatpak:<appid>` when the
/// argv runs a Flatpak, else `exec:<argv0>`.
pub fn argv_target(argv: &[String]) -> Option<String> {
    let first = argv.first()?;
    if Path::new(first)
        .file_name()
        .is_some_and(|n| n == "flatpak")
    {
        if let Some(t) = flatpak_run_target(argv) {
            return Some(t);
        }
    }
    Some(format!("exec:{first}"))
}

/// Canonical target for a desktop entry: a Flatpak export's
/// entry IS the app (target by id, whatever its Exec says);
/// a native entry targets its Exec's argv0 — or, when the
/// Exec itself is a `flatpak run`, the Flatpak it runs.
pub fn desktop_target(entry: &DesktopEntry) -> String {
    if entry
        .path
        .components()
        .any(|c| c.as_os_str() == "flatpak")
    {
        return format!("flatpak:{}", entry.id);
    }
    let argv = shlex::split(&entry.exec).unwrap_or_default();
    argv_target(&argv).unwrap_or_else(|| format!("exec:{}", entry.id))
}

/// Canonical target for a shortcut, from its resolved launch
/// argv (library::shortcut_command semantics).
pub fn shortcut_target(sc: &library::Shortcut) -> Option<String> {
    argv_target(&library::shortcut_command(sc))
}

// ── State ─────────────────────────────────────────────────────

/// The catalog state file's contents (proposal 4.4).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogState {
    #[serde(default)]
    pub favourites: BTreeSet<String>,
    #[serde(default)]
    pub hidden: BTreeSet<String>,
    /// Catalog id -> epoch seconds of its last launch made
    /// through the catalog.
    #[serde(default)]
    pub launches: BTreeMap<String, u64>,
    /// Focus memory: the tab the launcher last showed.
    #[serde(default)]
    pub memory_tab: String,
    /// Focus memory: the tile it last focused.
    #[serde(default)]
    pub memory_id: String,
}

pub fn state_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join(".local/state/tongs/catalog.toml")
}

pub fn load_state(path: &Path) -> CatalogState {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| toml::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save_state(path: &Path, state: &CatalogState) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = toml::to_string(state)?;
    // Write-then-rename: a crash mid-write must not truncate
    // the only copy (the store.rs discipline).
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ── Assembly ──────────────────────────────────────────────────

/// One row of the unified catalog.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogEntry {
    /// "steam", "shortcut" or "app".
    pub kind: &'static str,
    /// "steam:<appid>", "shortcut:<u32>" or "app:<desktop-id>".
    pub id: String,
    pub name: String,
    /// Epoch seconds of the last play/launch (catalog launch
    /// log merged in), 0 = never.
    pub last_played: u64,
    pub playtime_min: u64,
    pub artwork: Option<PathBuf>,
    pub running: bool,
    pub fav: bool,
    pub icon: Option<String>,
    /// Window app id for profile resolution ("" when none:
    /// shortcuts carry no stable window identity).
    pub app_id: String,
    /// Canonical launch target (the dedupe key).
    pub target: String,
    pub hidden: bool,
    /// The desktop file (app rows only; launch goes through it).
    pub desktop_path: Option<PathBuf>,
}

/// Build the whole catalog from its three sources. `apps` is
/// the desktop-entry set (already deduped by id); the Steam
/// half comes from library::load_library. Shortcut rows are
/// re-derived here (not taken from load_library's output)
/// because dedupe needs each shortcut's canonical target,
/// which the library rows do not carry.
pub fn build_catalog(
    steam_root: &Path,
    apps: Vec<DesktopEntry>,
    window_app_ids: &HashSet<String>,
    state: &CatalogState,
) -> Vec<CatalogEntry> {
    let mut out: Vec<CatalogEntry> = Vec::new();
    let mut shortcut_targets: HashSet<String> = HashSet::new();

    // Steam games, straight from the library rows.
    let lib = library::load_library(steam_root, window_app_ids);
    for e in &lib {
        if e.kind == "steam" {
            out.push(catalog_from_library(e, state));
        }
    }

    // Shortcuts, re-read so each carries its target.
    if let Some(account) = library_active_account(steam_root) {
        let account_path = steam_root.join("userdata").join(&account);
        if let Ok(bytes) = std::fs::read(account_path.join("config/shortcuts.vdf")) {
            for sc in library::parse_shortcuts(&bytes) {
                let target = shortcut_target(&sc).unwrap_or_default();
                if !target.is_empty() {
                    shortcut_targets.insert(target.clone());
                }
                let row = lib.iter().find(|e| e.id == format!("shortcut:{}", sc.appid));
                let (last_played, artwork, running) = match row {
                    Some(r) => (r.last_played, r.artwork.clone(), r.running),
                    None => (sc.last_play_time, None, false),
                };
                out.push(CatalogEntry {
                    kind: "shortcut",
                    id: format!("shortcut:{}", sc.appid),
                    name: sc.name.clone(),
                    last_played: merged_recency(
                        state,
                        &format!("shortcut:{}", sc.appid),
                        last_played,
                    ),
                    playtime_min: 0,
                    artwork,
                    running,
                    fav: state
                        .favourites
                        .contains(&format!("shortcut:{}", sc.appid)),
                    icon: None,
                    app_id: String::new(),
                    target,
                    hidden: false,
                    desktop_path: None,
                });
            }
        }
    }

    // Desktop apps, minus the twins a shortcut already covers.
    for app in apps {
        let target = desktop_target(&app);
        if shortcut_targets.contains(&target) {
            continue;
        }
        let id = format!("app:{}", app.id);
        let window_id = app.window_app_id();
        out.push(CatalogEntry {
            kind: "app",
            id: id.clone(),
            name: app.name.clone(),
            last_played: merged_recency(state, &id, 0),
            playtime_min: 0,
            artwork: None,
            running: window_app_ids.contains(&window_id),
            fav: state.favourites.contains(&id),
            icon: app.icon.clone(),
            app_id: window_id,
            target,
            hidden: state.hidden.contains(&id),
            desktop_path: Some(app.path.clone()),
        });
    }

    sort_catalog(&mut out);
    out
}

fn catalog_from_library(e: &LibraryEntry, state: &CatalogState) -> CatalogEntry {
    let appid = e.id.strip_prefix("steam:").unwrap_or_default();
    CatalogEntry {
        kind: "steam",
        id: e.id.clone(),
        name: e.name.clone(),
        last_played: merged_recency(state, &e.id, e.last_played),
        playtime_min: e.playtime_min,
        artwork: e.artwork.clone(),
        running: e.running,
        fav: state.favourites.contains(&e.id),
        icon: None,
        app_id: format!("steam_app_{appid}"),
        target: format!("steam:{appid}"),
        hidden: false,
        desktop_path: None,
    }
}

/// Effective recency: Steam's record, or the catalog's own
/// launch log when it is newer (a game launched from the
/// launcher before Steam wrote its record still lands in
/// Recent).
fn merged_recency(state: &CatalogState, id: &str, native: u64) -> u64 {
    state
        .launches
        .get(id)
        .copied()
        .unwrap_or(0)
        .max(native)
}

/// Running first, then recency, then playtime, then name —
/// the library's order, kept so Recents and the launcher read
/// the same (proposal 4.3).
fn sort_catalog(entries: &mut [CatalogEntry]) {
    entries.sort_by(|a, b| {
        b.running
            .cmp(&a.running)
            .then(b.last_played.cmp(&a.last_played))
            .then(b.playtime_min.cmp(&a.playtime_min))
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

/// The active Steam account's userdata dir name, via the
/// library reader's own resolution.
fn library_active_account(root: &Path) -> Option<String> {
    library::active_account_dir(root)
}

// ── Rows ──────────────────────────────────────────────────────

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

/// Meta line for a catalog row: the library's formatting for
/// games ("964 h played · Played Mar 19"), "Played <date>"
/// for apps the launcher has launched, plain "App" for the
/// rest — one visual language across the grid (proposal 7).
pub fn meta_string(e: &CatalogEntry) -> String {
    if e.running {
        return "Running now".to_string();
    }
    match e.kind {
        "steam" | "shortcut" => {
            let lib = LibraryEntry {
                kind: e.kind,
                id: e.id.clone(),
                name: e.name.clone(),
                last_played: e.last_played,
                playtime_min: e.playtime_min,
                artwork: e.artwork.clone(),
                running: e.running,
            };
            library::meta_string(&lib)
        }
        _ => {
            if e.last_played > 0 {
                format!("Played {}", library::format_date(e.last_played))
            } else {
                "App".to_string()
            }
        }
    }
}

/// Tab-separated rows (see the module header for the column
/// order). Hidden rows are included only with `include_hidden`
/// (the management view's source).
pub fn format_rows(entries: &[CatalogEntry], include_hidden: bool) -> String {
    let mut out = String::new();
    for e in entries {
        if e.hidden && !include_hidden {
            continue;
        }
        let art = e
            .artwork
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "-".to_string());
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            e.kind,
            e.id,
            clean(&e.name),
            e.last_played,
            e.playtime_min,
            clean(&art),
            if e.running { 1 } else { 0 },
            clean(&meta_string(e)),
            if e.fav { 1 } else { 0 },
            clean(e.icon.as_deref().unwrap_or("-")),
            if e.app_id.is_empty() {
                "-".to_string()
            } else {
                clean(&e.app_id)
            },
            clean(&e.target),
            if e.hidden { 1 } else { 0 },
        ));
    }
    out
}

// ── Launch + state verbs ──────────────────────────────────────

/// Launch one catalog entry by id. Steam titles and
/// shortcuts go through the library's launch (Steam URL /
/// stored Exe); apps launch through their desktop file
/// (`gio launch`, gio's own desktop-entry semantics). Every
/// successful launch stamps the launch log.
pub fn launch(
    steam_root: &Path,
    dirs: &[PathBuf],
    state_file: &Path,
    id: &str,
) -> anyhow::Result<()> {
    if id.starts_with("app:") {
        let desktop_id = id.strip_prefix("app:").unwrap();
        let entry = load_desktop_entries(dirs)
            .into_iter()
            .find(|e| e.id == desktop_id)
            .ok_or_else(|| anyhow::anyhow!("desktop entry {desktop_id} not found"))?;
        library::spawn_detached(
            &["gio".to_string(), "launch".to_string(), entry.path.to_string_lossy().into_owned()],
            None,
        )?;
    } else {
        library::launch(steam_root, id)?;
    }
    let mut state = load_state(state_file);
    state.launches.insert(id.to_string(), now_epoch());
    save_state(state_file, &state)?;
    Ok(())
}

/// Set or clear a favourite flag. Returns the new state.
pub fn set_favourite(state_file: &Path, id: &str, on: bool) -> anyhow::Result<bool> {
    let mut state = load_state(state_file);
    if on {
        state.favourites.insert(id.to_string());
    } else {
        state.favourites.remove(id);
    }
    save_state(state_file, &state)?;
    Ok(on)
}

/// Set or clear the hidden flag (apps only by policy — the
/// CLI refuses game ids; Steam is where games are hidden).
pub fn set_hidden(state_file: &Path, id: &str, on: bool) -> anyhow::Result<bool> {
    if !id.starts_with("app:") {
        anyhow::bail!("only app:<desktop-id> entries can be hidden (games are Steam's to hide)");
    }
    let mut state = load_state(state_file);
    if on {
        state.hidden.insert(id.to_string());
    } else {
        state.hidden.remove(id);
    }
    save_state(state_file, &state)?;
    Ok(on)
}

/// Record the launcher's focus memory (tab and/or tile).
pub fn set_memory(state_file: &Path, tab: Option<&str>, id: Option<&str>) -> anyhow::Result<()> {
    let mut state = load_state(state_file);
    if let Some(t) = tab {
        state.memory_tab = t.to_string();
    }
    if let Some(i) = id {
        state.memory_id = i.to_string();
    }
    save_state(state_file, &state)
}

/// A HashMap-shaped view of shortcut targets for tests and
/// future callers that merge outside build_catalog.
pub fn shortcut_target_map(
    steam_root: &Path,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Some(account) = library_active_account(steam_root) {
        let path = steam_root
            .join("userdata")
            .join(account)
            .join("config/shortcuts.vdf");
        if let Ok(bytes) = std::fs::read(path) {
            for sc in library::parse_shortcuts(&bytes) {
                if let Some(t) = shortcut_target(&sc) {
                    out.insert(format!("shortcut:{}", sc.appid), t);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(path: &Path, content: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(content).unwrap();
    }

    const FIREFOX_FLATPAK: &str = "[Desktop Entry]\nType=Application\nName=Firefox\nExec=/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=firefox org.mozilla.firefox\nIcon=org.mozilla.firefox\nStartupWMClass=org.mozilla.firefox\n";

    const IRON_NATIVE: &str = "[Desktop Entry]\nType=Application\nName=Iron\nExec=/home/linuxbrew/.linuxbrew/bin/iron %U\nIcon=iron\n";

    #[test]
    fn desktop_entry_parsing_full() {
        let p = Path::new("/var/lib/flatpak/exports/share/applications/org.mozilla.firefox.desktop");
        let e = parse_desktop_entry(p, FIREFOX_FLATPAK).unwrap();
        assert_eq!(e.id, "org.mozilla.firefox");
        assert_eq!(e.name, "Firefox");
        assert_eq!(e.icon.as_deref(), Some("org.mozilla.firefox"));
        assert_eq!(e.window_app_id(), "org.mozilla.firefox");
        // Localised names and other sections do not leak in.
        let text = "[Other]\nName=Wrong\n[Desktop Entry]\nType=Application\nName[de]=Fuchs\nName=Right\nExec=/bin/x\n";
        let e2 = parse_desktop_entry(Path::new("/x/a.desktop"), text).unwrap();
        assert_eq!(e2.name, "Right");
        // Hidden / NoDisplay / non-app are excluded.
        assert!(parse_desktop_entry(p, "[Desktop Entry]\nType=Application\nNoDisplay=true\nName=X\n").is_none());
        assert!(parse_desktop_entry(p, "[Desktop Entry]\nType=Application\nHidden=true\nName=X\n").is_none());
        assert!(parse_desktop_entry(p, "[Desktop Entry]\nType=Link\nName=X\n").is_none());
    }

    #[test]
    fn targets_canonicalise_flatpak_and_exec() {
        let p = Path::new("/var/lib/flatpak/exports/share/applications/org.mozilla.firefox.desktop");
        let e = parse_desktop_entry(p, FIREFOX_FLATPAK).unwrap();
        assert_eq!(desktop_target(&e), "flatpak:org.mozilla.firefox");
        // A native entry whose Exec runs a flatpak targets the flatpak.
        let e2 = parse_desktop_entry(
            Path::new("/usr/share/applications/ff.desktop"),
            "[Desktop Entry]\nType=Application\nName=FF\nExec=flatpak run org.mozilla.firefox %U\n",
        )
        .unwrap();
        assert_eq!(desktop_target(&e2), "flatpak:org.mozilla.firefox");
        let e3 = parse_desktop_entry(Path::new("/usr/share/applications/org.blueak.iron.desktop"), IRON_NATIVE).unwrap();
        assert_eq!(desktop_target(&e3), "exec:/home/linuxbrew/.linuxbrew/bin/iron");
        // BoilR shape: quoted flatpak exe + run in the options.
        let sc = library::Shortcut {
            appid: 42,
            exe: "\"/usr/sbin/flatpak\"".to_string(),
            launch_options: "run org.mozilla.firefox --kiosk https://example.com".to_string(),
            ..Default::default()
        };
        assert_eq!(shortcut_target(&sc).as_deref(), Some("flatpak:org.mozilla.firefox"));
    }

    #[test]
    fn state_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state/tongs/catalog.toml");
        let mut st = CatalogState::default();
        st.favourites.insert("steam:2221490".to_string());
        st.hidden.insert("app:org.foo.Bar".to_string());
        st.launches.insert("app:org.foo.Bar".to_string(), 12345);
        st.memory_tab = "games".to_string();
        st.memory_id = "steam:2221490".to_string();
        save_state(&path, &st).unwrap();
        let back = load_state(&path);
        assert!(back.favourites.contains("steam:2221490"));
        assert!(back.hidden.contains("app:org.foo.Bar"));
        assert_eq!(back.launches.get("app:org.foo.Bar"), Some(&12345));
        assert_eq!(back.memory_tab, "games");
        assert_eq!(back.memory_id, "steam:2221490");
        // A missing file is a default state, not an error.
        assert_eq!(load_state(&dir.path().join("nope.toml")).memory_tab, "");
    }

    #[test]
    fn catalog_merges_and_dedupes() {
        // Synthetic Steam tree: one game + one BoilR shortcut
        // whose target is the Firefox flatpak.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        write(
            &root.join("config/loginusers.vdf"),
            b"\"users\"\n{\n\t\"76561198027796172\"\n\t{\n\t\t\"AutoLogin\"\t\t\"1\"\n\t}\n}\n",
        );
        write(
            &root.join("steamapps/appmanifest_2221490.acf"),
            b"\"AppState\"\n{\n\t\"appid\"\t\t\"2221490\"\n\t\"name\"\t\t\"Tom Clancy's The Division 2\"\n}\n",
        );
        // Shortcut fixture: reuse the library test's shape via
        // a minimal binary VDF built by hand.
        let account = root.join("userdata/67530444");
        write(&account.join("config/shortcuts.vdf"), &shortcuts_fixture());
        write(
            &account.join("config/localconfig.vdf"),
            b"\"UserLocalConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"apps\"\n\t\t\t\t{\n\t\t\t\t\t\"2221490\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"LastPlayed\"\t\t\"1773888000\"\n\t\t\t\t\t\t\"Playtime\"\t\t\"57868\"\n\t\t\t\t\t}\n\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n}\n",
        );

        // Desktop dirs: the Firefox flatpak entry (the
        // shortcut's twin) + a native Iron entry.
        let ddir = tempfile::tempdir().unwrap();
        let flat_dir = ddir.path().join("flatpak/exports/share/applications");
        write(
            &flat_dir.join("org.mozilla.firefox.desktop"),
            FIREFOX_FLATPAK.as_bytes(),
        );
        let sys_dir = ddir.path().join("applications");
        write(&sys_dir.join("org.blueak.iron.desktop"), IRON_NATIVE.as_bytes());
        let apps = load_desktop_entries(&[flat_dir, sys_dir]);
        assert_eq!(apps.len(), 2);

        let mut state = CatalogState::default();
        state.favourites.insert("app:org.blueak.iron".to_string());
        let entries = build_catalog(&root, apps, &HashSet::new(), &state);
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        // Game + shortcut + Iron; the Firefox app tile is
        // suppressed by its shortcut twin.
        assert_eq!(ids.len(), 3, "ids: {ids:?}");
        assert!(ids.contains(&"steam:2221490"));
        assert!(ids.contains(&"app:org.blueak.iron"));
        assert!(!ids.contains(&"app:org.mozilla.firefox"));
        let iron = entries.iter().find(|e| e.id == "app:org.blueak.iron").unwrap();
        assert!(iron.fav);
        assert_eq!(iron.app_id, "org.blueak.iron");
        let game = entries.iter().find(|e| e.id == "steam:2221490").unwrap();
        assert_eq!(game.app_id, "steam_app_2221490");
        assert_eq!(game.playtime_min, 57868);
        // Rows: 13 columns, meta reuses the library format.
        let rows = format_rows(&entries, false);
        let first = rows.lines().next().unwrap();
        assert_eq!(first.split('\t').count(), 13);
        assert!(rows.contains("964 h played · Played Mar 19"));
    }

    #[test]
    fn hidden_rows_need_the_flag() {
        let mut state = CatalogState::default();
        state.hidden.insert("app:org.blueak.iron".to_string());
        let e = CatalogEntry {
            kind: "app",
            id: "app:org.blueak.iron".to_string(),
            name: "Iron".to_string(),
            last_played: 0,
            playtime_min: 0,
            artwork: None,
            running: false,
            fav: false,
            icon: Some("iron".to_string()),
            app_id: "org.blueak.iron".to_string(),
            target: "exec:/bin/iron".to_string(),
            hidden: true,
            desktop_path: None,
        };
        assert_eq!(format_rows(&[e.clone()], false), "");
        assert!(format_rows(&[e], true).contains("app:org.blueak.iron"));
        // Hiding a game id is refused by policy.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("catalog.toml");
        assert!(set_hidden(&p, "steam:1", true).is_err());
        assert!(set_hidden(&p, "app:x", true).is_ok());
        assert!(load_state(&p).hidden.contains("app:x"));
    }

    // The library fixture's binary-VDF shape, duplicated here
    // (the original is private to library.rs tests): one
    // shortcut, "Prime Video" — retargeted at the Firefox
    // flatpak so the dedupe rule bites.
    fn shortcuts_fixture() -> Vec<u8> {
        fn cstr(s: &str) -> Vec<u8> {
            let mut v = s.as_bytes().to_vec();
            v.push(0);
            v
        }
        fn rec_str(name: &str, val: &str) -> Vec<u8> {
            [vec![1u8], cstr(name), cstr(val)].concat()
        }
        fn rec_int(name: &str, val: i32) -> Vec<u8> {
            [vec![2u8], cstr(name), val.to_le_bytes().to_vec()].concat()
        }
        let mut v = vec![0u8];
        v.extend(cstr("shortcuts"));
        v.push(0);
        v.extend(cstr("0"));
        v.extend(rec_int("appid", -843460003));
        v.extend(rec_str("AppName", "Prime Video"));
        v.extend(rec_str("Exe", "\"/usr/sbin/flatpak\""));
        v.extend(rec_str("StartDir", "\"/usr/sbin\""));
        v.extend(rec_str("icon", ""));
        v.extend(rec_str(
            "LaunchOptions",
            "run org.mozilla.firefox --kiosk https://example.com",
        ));
        v.extend(rec_int("LastPlayTime", 1790813045));
        v.push(0);
        v.extend(cstr("tags"));
        v.push(8);
        v.push(8);
        v.push(8);
        v
    }
}
