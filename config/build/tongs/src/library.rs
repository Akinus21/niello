//! Steam library reader and recents launch (library home
//! Option C, `library-home-options.md`, Gabriel's decision
//! Dec 28, 2026).
//!
//! The Recents panel's data comes from here, never from Luau:
//! the Dec 23, 2026 record shows the old plugin service's
//! tile-building blew the Luau async CPU budget, and the paper's
//! Q2 ruling is a Tongs-side Rust reader the plugin only renders.
//! Everything is read from the native Steam tree at
//! ~/.local/share/Steam (the Bazzite-era library the Flatpak
//! override exposes to the client); parsing does not depend on
//! the Flatpak sandbox or on Steam ever having run.
//!
//! Sources, all verified readable on the device Dec 28, 2026:
//! - steamapps/appmanifest_*.acf per library folder
//!   (libraryfolders.vdf): name, appid, size.
//! - userdata/<account>/config/localconfig.vdf: per-app
//!   LastPlayed + Playtime for the active account (the one
//!   loginusers.vdf marks AutoLogin). Two of the six installed
//!   games have no record under any account and sort as
//!   "never played" — a data fact, not a parser gap.
//! - userdata/<account>/config/shortcuts.vdf (binary VDF):
//!   BoilR-imported non-Steam shortcuts (Q5 scope: Steam +
//!   shortcuts; Heroic/Lutris hold no titles and are deferred).
//! - appcache/librarycache/<appid>/: capsule artwork, either
//!   flat (library_600x900.jpg) or one hash-named directory
//!   deep (the newer cache format). Shortcut artwork lives in
//!   userdata/<account>/config/grid/ under the shortcut's
//!   64-bit id ((appid << 32) | 0x02000000).
//!
//! Runtime filtering (paper Q4): manifests carry no type
//! field, so Proton builds, Steam Linux Runtimes, the
//! Steamworks redistributables and the EAC runtime are
//! excluded by a known-appid denylist plus name patterns —
//! both pinned to the device's real manifests in the tests.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// One row of the Recents panel.
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryEntry {
    /// "steam" or "shortcut".
    pub kind: &'static str,
    /// Launch id: "steam:<appid>" or "shortcut:<appid u32>".
    pub id: String,
    pub name: String,
    /// Epoch seconds of the last play, 0 = never played.
    pub last_played: u64,
    /// Lifetime minutes (Steam titles only; 0 for shortcuts).
    pub playtime_min: u64,
    /// Resolved capsule artwork path, if any exists on disk.
    pub artwork: Option<PathBuf>,
    /// A window for this title is open right now.
    pub running: bool,
}

pub fn steam_root() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join(".local/share/Steam")
}

// ── Text VDF (KeyValues) ────────────────────────────────────────
//
// The subset Steam writes: quoted strings, { } nesting, //
// comments, and the occasional unquoted token. Parsed into an
// ordered tree; lookups are case-insensitive because Steam's
// own casing varies between files ("UserLocalConfigStore",
// "apps", "LastPlayed").

#[derive(Debug, Clone, PartialEq)]
enum Vdf {
    Str(String),
    Node(Vec<(String, Vdf)>),
}

impl Vdf {
    fn get(&self, key: &str) -> Option<&Vdf> {
        match self {
            Vdf::Node(pairs) => pairs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v),
            Vdf::Str(_) => None,
        }
    }

    fn path(&self, segments: &[&str]) -> Option<&Vdf> {
        let mut cur = self;
        for seg in segments {
            cur = cur.get(seg)?;
        }
        Some(cur)
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Vdf::Str(s) => Some(s),
            Vdf::Node(_) => None,
        }
    }

    fn pairs(&self) -> &[(String, Vdf)] {
        match self {
            Vdf::Node(pairs) => pairs,
            Vdf::Str(_) => &[],
        }
    }
}

fn vdf_tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c.is_whitespace() {
            i += 1;
        } else if c == '/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if c == '{' || c == '}' {
            out.push(c.to_string());
            i += 1;
        } else if c == '"' {
            let mut s = String::new();
            i += 1;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' if i + 1 < bytes.len() => {
                        // Steam escapes \" and \\ in values;
                        // other escapes pass the char through.
                        s.push(bytes[i + 1] as char);
                        i += 2;
                    }
                    b'"' => {
                        i += 1;
                        break;
                    }
                    b => {
                        // Values are UTF-8 (game names carry
                        // ™ and friends); copy the whole char.
                        let ch_len = utf8_len(b);
                        let end = (i + ch_len).min(bytes.len());
                        s.push_str(&text[i..end]);
                        i = end;
                    }
                }
            }
            out.push(s);
        } else {
            // Unquoted token: read to whitespace or a brace.
            let start = i;
            while i < bytes.len() {
                let b = bytes[i];
                if b.is_ascii_whitespace() || b == b'{' || b == b'}' {
                    break;
                }
                i += 1;
            }
            out.push(text[start..i].to_string());
        }
    }
    out
}

fn utf8_len(lead: u8) -> usize {
    if lead < 0x80 {
        1
    } else if lead >> 5 == 0b110 {
        2
    } else if lead >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

fn vdf_parse(text: &str) -> Option<Vdf> {
    let tokens = vdf_tokenize(text);
    let mut pos = 0;
    let node = vdf_parse_node(&tokens, &mut pos)?;
    Some(node)
}

/// Parse a run of key/value pairs until '}' or end of input.
fn vdf_parse_node(tokens: &[String], pos: &mut usize) -> Option<Vdf> {
    let mut pairs: Vec<(String, Vdf)> = Vec::new();
    while *pos < tokens.len() {
        let tok = &tokens[*pos];
        if tok == "}" {
            *pos += 1;
            return Some(Vdf::Node(pairs));
        }
        if tok == "{" {
            return None; // brace without a key: malformed
        }
        let key = tok.clone();
        *pos += 1;
        if *pos >= tokens.len() {
            return None;
        }
        if tokens[*pos] == "{" {
            *pos += 1;
            let child = vdf_parse_node(tokens, pos)?;
            pairs.push((key, child));
        } else {
            pairs.push((key, Vdf::Str(tokens[*pos].clone())));
            *pos += 1;
        }
    }
    Some(Vdf::Node(pairs))
}

// ── Steam file extraction ───────────────────────────────────────

struct Manifest {
    appid: u32,
    name: String,
}

/// One installed app from an appmanifest_*.acf.
fn parse_manifest(text: &str) -> Option<Manifest> {
    let root = vdf_parse(text)?;
    let state = root.get("AppState")?;
    let appid: u32 = state.get("appid")?.as_str()?.parse().ok()?;
    let name = state.get("name")?.as_str()?.to_string();
    Some(Manifest { appid, name })
}

/// Library roots from libraryfolders.vdf (each path holds a
/// steamapps/ directory). The main root is always included,
/// first, even if the file is missing.
fn library_paths(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![root.to_path_buf()];
    let file = root.join("steamapps/libraryfolders.vdf");
    if let Ok(text) = std::fs::read_to_string(&file) {
        if let Some(vdf) = vdf_parse(&text) {
            if let Some(folders) = vdf.get("libraryfolders") {
                for (_, child) in folders.pairs() {
                    if let Some(p) = child.get("path").and_then(|v| v.as_str()) {
                        let pb = PathBuf::from(p);
                        if !out.contains(&pb) {
                            out.push(pb);
                        }
                    }
                }
            }
        }
    }
    out
}

/// Per-app (last_played, playtime_min) from localconfig.vdf.
fn parse_localconfig(text: &str) -> BTreeMap<u32, (u64, u64)> {
    let mut out = BTreeMap::new();
    let Some(root) = vdf_parse(text) else {
        return out;
    };
    let Some(apps) = root.path(&["UserLocalConfigStore", "Software", "Valve", "Steam", "apps"])
    else {
        return out;
    };
    for (key, child) in apps.pairs() {
        let Ok(appid) = key.parse::<u32>() else {
            continue;
        };
        let last = child
            .get("LastPlayed")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let mins = child
            .get("Playtime")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        if last > 0 || mins > 0 {
            out.insert(appid, (last, mins));
        }
    }
    out
}

/// The active account's userdata directory name: the account
/// loginusers.vdf marks AutoLogin (fallback MostRecent),
/// converted from SteamID64 to the account-id directory name.
/// Falls back to whichever userdata directory's localconfig
/// records the most played apps.
pub fn active_account_dir(root: &Path) -> Option<String> {
    let users_file = root.join("config/loginusers.vdf");
    if let Ok(text) = std::fs::read_to_string(&users_file) {
        if let Some(vdf) = vdf_parse(&text) {
            if let Some(users) = vdf.get("users") {
                let mut fallback: Option<String> = None;
                for (steamid, fields) in users.pairs() {
                    let dir = steamid
                        .parse::<u64>()
                        .ok()
                        .filter(|id| *id >= 76561197960265728)
                        .map(|id| (id - 76561197960265728).to_string());
                    let Some(dir) = dir else { continue };
                    if fields.get("AutoLogin").and_then(|v| v.as_str()) == Some("1") {
                        return Some(dir);
                    }
                    if fields.get("MostRecent").and_then(|v| v.as_str()) == Some("1") {
                        fallback = Some(dir);
                    }
                }
                if fallback.is_some() {
                    return fallback;
                }
            }
        }
    }
    // Fallback: the userdata dir with the most play records.
    let userdata = root.join("userdata");
    let mut best: Option<(usize, String)> = None;
    if let Ok(rd) = std::fs::read_dir(&userdata) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let cfg = entry.path().join("config/localconfig.vdf");
            let count = std::fs::read_to_string(&cfg)
                .map(|t| parse_localconfig(&t).len())
                .unwrap_or(0);
            if best.as_ref().is_none_or(|(c, _)| count > *c) {
                best = Some((count, name));
            }
        }
    }
    best.map(|(_, name)| name)
}

// ── Binary VDF (shortcuts.vdf) ────────────────────────────────
//
// Format: a stream of typed records. 0x00 opens a nested dict
// (name cstring follows), 0x01 is a string (name + value
// cstrings), 0x02 an int32 (name + 4 LE bytes), 0x03 a float,
// 0x08 ends the current dict. The root dict "shortcuts" holds
// one numbered dict per shortcut.

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Shortcut {
    /// The stored int32 bit pattern as u32 (shortcut appids
    /// have the high bit set, so the signed value is negative).
    pub appid: u32,
    pub name: String,
    pub exe: String,
    pub start_dir: String,
    pub icon: String,
    pub launch_options: String,
    pub last_play_time: u64,
}

fn bvdf_read_cstr(data: &[u8], pos: &mut usize) -> Option<String> {
    let start = *pos;
    let mut end = start;
    while end < data.len() && data[end] != 0 {
        end += 1;
    }
    if end >= data.len() {
        return None;
    }
    let s = String::from_utf8_lossy(&data[start..end]).into_owned();
    *pos = end + 1;
    Some(s)
}

/// Parse one dict level into (string fields, int fields, dict
/// children). Consumes the terminating 0x08.
fn bvdf_parse_dict(
    data: &[u8],
    pos: &mut usize,
) -> Option<(
    HashMap<String, String>,
    HashMap<String, i64>,
    Vec<(String, HashMap<String, String>, HashMap<String, i64>)>,
)> {
    let mut strings = HashMap::new();
    let mut ints = HashMap::new();
    let mut children = Vec::new();
    loop {
        let ty = *data.get(*pos)?;
        *pos += 1;
        match ty {
            0x08 => return Some((strings, ints, children)),
            0x00 => {
                let name = bvdf_read_cstr(data, pos)?;
                let (s, i, _) = bvdf_parse_dict(data, pos)?;
                children.push((name, s, i));
            }
            0x01 => {
                let name = bvdf_read_cstr(data, pos)?;
                let value = bvdf_read_cstr(data, pos)?;
                strings.insert(name.to_lowercase(), value);
            }
            0x02 => {
                let name = bvdf_read_cstr(data, pos)?;
                let bytes: [u8; 4] = data.get(*pos..*pos + 4)?.try_into().ok()?;
                *pos += 4;
                ints.insert(name.to_lowercase(), i32::from_le_bytes(bytes) as i64);
            }
            0x03 => {
                let name = bvdf_read_cstr(data, pos)?;
                *pos = pos.checked_add(4).filter(|p| *p <= data.len())?;
                let _ = name;
            }
            _ => return None,
        }
    }
}

pub fn parse_shortcuts(data: &[u8]) -> Vec<Shortcut> {
    if data.first() != Some(&0x00) {
        return Vec::new();
    }
    let mut pos = 1usize;
    if bvdf_read_cstr(data, &mut pos).as_deref() != Some("shortcuts") {
        return Vec::new();
    }
    let Some((_, _, children)) = bvdf_parse_dict(data, &mut pos) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (_, strings, ints) in children {
        let get = |k: &str| strings.get(k).cloned().unwrap_or_default();
        let appid = ints.get("appid").copied().unwrap_or(0) as u32;
        let name = get("appname");
        if name.is_empty() {
            continue;
        }
        out.push(Shortcut {
            appid,
            name,
            exe: get("exe"),
            start_dir: get("startdir"),
            icon: get("icon"),
            launch_options: get("launchoptions"),
            last_play_time: ints.get("lastplaytime").copied().unwrap_or(0) as u64,
        });
    }
    out
}

// ── Runtime filtering (paper Q4) ──────────────────────────────

/// Appids that are Steam infrastructure, not games — verified
/// against the device's own manifests Dec 28, 2026.
const RUNTIME_APPIDS: &[u32] = &[
    228980,  // Steamworks Common Redistributables
    1070560, // Steam Linux Runtime 1.0 (scout)
    1391110, // Steam Linux Runtime 2.0 (soldier)
    1628350, // Steam Linux Runtime 3.0 (sniper)
    4183110, // Steam Linux Runtime 4.0
    1493710, // Proton Experimental
    1826330, // Proton EasyAntiCheat Runtime
    4628710, // Proton 11.0
];

/// A manifest entry is a runtime/tool, not a playable game:
/// denylist by appid, plus name patterns for future Proton
/// and runtime releases the list has not met yet.
pub fn is_runtime(appid: u32, name: &str) -> bool {
    if RUNTIME_APPIDS.contains(&appid) {
        return true;
    }
    name.starts_with("Proton")
        || name.contains("Steam Linux Runtime")
        || name == "Steamworks Common Redistributables"
        || name.contains("Anti-Cheat Runtime")
        || name.contains("BattlEye Runtime")
}

// ── Artwork ───────────────────────────────────────────────────

/// First existing file among `dir/<name>` and `dir/*/<name>`
/// (the hash-named subdirectory cache format).
fn artwork_in(dir: &Path, names: &[&str]) -> Option<PathBuf> {
    for name in names {
        let flat = dir.join(name);
        if flat.is_file() {
            return Some(flat);
        }
    }
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    for name in names {
        for sub in &subdirs {
            let p = sub.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Capsule artwork for a Steam appid: portrait capsule first,
/// then the wide capsule, hero, header, and logo.
fn steam_artwork(root: &Path, appid: u32) -> Option<PathBuf> {
    let dir = root.join(format!("appcache/librarycache/{appid}"));
    artwork_in(
        &dir,
        &[
            "library_600x900.jpg",
            "library_capsule.jpg",
            "library_hero.jpg",
            "library_header.jpg",
            "header.jpg",
            "logo.png",
        ],
    )
}

/// Artwork for a non-Steam shortcut: the grid folder names
/// files by the shortcut's 64-bit id, (appid << 32) |
/// 0x02000000, portrait first; the shortcut's own icon path
/// is the fallback.
fn shortcut_artwork(account_dir: &Path, sc: &Shortcut) -> Option<PathBuf> {
    let grid = account_dir.join("config/grid");
    let id64 = ((sc.appid as u64) << 32) | 0x0200_0000;
    for candidate in [
        format!("{id64}.jpg"),
        format!("{id64}.png"),
        format!("{}p.jpg", sc.appid),
        format!("{}.jpg", sc.appid),
    ] {
        let p = grid.join(candidate);
        if p.is_file() {
            return Some(p);
        }
    }
    if !sc.icon.is_empty() {
        let p = PathBuf::from(&sc.icon);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

// ── Assembly ──────────────────────────────────────────────────

/// Read the whole library from the Steam tree at `root`.
/// `window_app_ids` is the set of app ids with open windows
/// (from niri); Steam titles match `steam_app_<appid>`.
pub fn load_library(root: &Path, window_app_ids: &HashSet<String>) -> Vec<LibraryEntry> {
    let mut entries: Vec<LibraryEntry> = Vec::new();

    let account = active_account_dir(root);
    let account_path = account.as_ref().map(|a| root.join("userdata").join(a));
    let played: BTreeMap<u32, (u64, u64)> = account_path
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p.join("config/localconfig.vdf")).ok())
        .map(|t| parse_localconfig(&t))
        .unwrap_or_default();

    // Installed Steam titles across every library folder.
    let mut seen: HashSet<u32> = HashSet::new();
    for lib in library_paths(root) {
        let steamapps = lib.join("steamapps");
        let Ok(rd) = std::fs::read_dir(&steamapps) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("appmanifest_") || !name.ends_with(".acf") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let Some(m) = parse_manifest(&text) else {
                continue;
            };
            if is_runtime(m.appid, &m.name) || !seen.insert(m.appid) {
                continue;
            }
            let (last_played, playtime_min) =
                played.get(&m.appid).copied().unwrap_or((0, 0));
            entries.push(LibraryEntry {
                kind: "steam",
                id: format!("steam:{}", m.appid),
                name: m.name,
                last_played,
                playtime_min,
                artwork: steam_artwork(root, m.appid),
                running: window_app_ids.contains(&format!("steam_app_{}", m.appid)),
            });
        }
    }

    // Non-Steam shortcuts from the active account.
    if let Some(account_path) = &account_path {
        if let Ok(bytes) = std::fs::read(account_path.join("config/shortcuts.vdf")) {
            for sc in parse_shortcuts(&bytes) {
                let artwork = shortcut_artwork(account_path, &sc);
                entries.push(LibraryEntry {
                    kind: "shortcut",
                    id: format!("shortcut:{}", sc.appid),
                    name: sc.name,
                    last_played: sc.last_play_time,
                    playtime_min: 0,
                    artwork,
                    running: false,
                });
            }
        }
    }

    sort_entries(&mut entries);
    entries
}

/// Running first, then most recently played, then most
/// played, then name. Never-played titles sink to the bottom
/// (paper caveat 2: they sort there until launched).
fn sort_entries(entries: &mut [LibraryEntry]) {
    entries.sort_by(|a, b| {
        b.running
            .cmp(&a.running)
            .then(b.last_played.cmp(&a.last_played))
            .then(b.playtime_min.cmp(&a.playtime_min))
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

// ── Panel rows ────────────────────────────────────────────────

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

/// "964 h played · Mar 19" / "56 min played" / "Played Oct 2"
/// / "Never played" / "Running now". Formatted here so the
/// Luau panel stays a dumb renderer (the service's tab-split
/// pattern).
pub fn meta_string(e: &LibraryEntry) -> String {
    if e.running {
        return "Running now".to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    if e.playtime_min >= 60 {
        parts.push(format!("{} h played", e.playtime_min / 60));
    } else if e.playtime_min > 0 {
        parts.push(format!("{} min played", e.playtime_min));
    }
    if e.last_played > 0 {
        parts.push(format!("Played {}", format_date(e.last_played)));
    } else {
        parts.push("Never played".to_string());
    }
    parts.join(" · ")
}

/// "Mar 19" for an epoch-second timestamp (UTC; the panel
/// only needs the day, and Steam's own timestamps are UTC).
pub fn format_date(epoch: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = (epoch / 86_400) as i64;
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{} {}", MONTHS[(m - 1) as usize], d)
}

/// Tab-separated rows for the plugin service:
/// kind, id, name, last_played, playtime_min, artwork ("-"
/// when none), running (0/1), meta.
pub fn format_rows(entries: &[LibraryEntry]) -> String {
    let mut out = String::new();
    for e in entries {
        let art = e
            .artwork
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "-".to_string());
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            e.kind,
            e.id,
            clean(&e.name),
            e.last_played,
            e.playtime_min,
            clean(&art),
            if e.running { 1 } else { 0 },
            clean(&meta_string(e)),
        ));
    }
    out
}

// ── Launch ────────────────────────────────────────────────────

/// Build the argv for a non-Steam shortcut: the Exe command
/// line (BoilR stores it quoted, e.g. "\"/usr/sbin/flatpak\"")
/// with LaunchOptions appended — Steam's own semantics. A
/// %command% token in the options is replaced by the Exe
/// argv instead of appending.
pub fn shortcut_command(sc: &Shortcut) -> Vec<String> {
    let exe = shlex::split(&sc.exe).unwrap_or_default();
    let opts = shlex::split(&sc.launch_options).unwrap_or_default();
    if let Some(pos) = opts.iter().position(|t| t == "%command%") {
        let mut out: Vec<String> = opts[..pos].to_vec();
        out.extend(exe);
        out.extend(opts[pos + 1..].iter().cloned());
        out
    } else {
        let mut out = exe;
        out.extend(opts);
        out
    }
}

/// Spawn a command detached: its own process group, no stdio,
/// no wait. The child must outlive this short-lived CLI (and
/// the plugin service that ran it).
pub fn spawn_detached(argv: &[String], cwd: Option<&Path>) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    if argv.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty launch command",
        ));
    }
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(dir) = cwd {
        if dir.is_dir() {
            cmd.current_dir(dir);
        }
    }
    cmd.spawn().map(|_| ())
}

/// Launch one entry by its panel id ("steam:<appid>" or
/// "shortcut:<appid u32>"). Steam titles go through the
/// Flatpak client's rungameid URL; the daemon's focus
/// machinery applies the per-game profile/TDP/target when
/// the game's window appears, as for any Steam launch.
/// Shortcuts run their stored Exe + LaunchOptions directly.
pub fn launch(root: &Path, id: &str) -> anyhow::Result<()> {
    if let Some(appid) = id.strip_prefix("steam:") {
        let appid: u32 = appid
            .parse()
            .map_err(|_| anyhow::anyhow!("bad steam appid in id {id:?}"))?;
        return spawn_detached(
            &[
                "flatpak".to_string(),
                "run".to_string(),
                "com.valvesoftware.Steam".to_string(),
                format!("steam://rungameid/{appid}"),
            ],
            None,
        )
        .map_err(Into::into);
    }
    if let Some(raw) = id.strip_prefix("shortcut:") {
        let appid: u32 = raw
            .parse()
            .map_err(|_| anyhow::anyhow!("bad shortcut appid in id {id:?}"))?;
        let account = active_account_dir(root)
            .ok_or_else(|| anyhow::anyhow!("no active Steam account found"))?;
        let bytes = std::fs::read(
            root.join("userdata")
                .join(&account)
                .join("config/shortcuts.vdf"),
        )?;
        let sc = parse_shortcuts(&bytes)
            .into_iter()
            .find(|s| s.appid == appid)
            .ok_or_else(|| anyhow::anyhow!("shortcut {appid} not found"))?;
        let argv = shortcut_command(&sc);
        let cwd = shlex::split(&sc.start_dir)
            .and_then(|parts| parts.into_iter().next())
            .map(PathBuf::from);
        return spawn_detached(&argv, cwd.as_deref()).map_err(Into::into);
    }
    anyhow::bail!("unknown library id {id:?} (want steam:<appid> or shortcut:<appid>)")
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const MANIFEST_DIV2: &str = r#""AppState"
{
	"appid"		"2221490"
	"name"		"Tom Clancy's The Division 2"
	"StateFlags"		"4"
	"installdir"		"Tom Clancy's The Division 2"
	"SizeOnDisk"		"115292150460"
}
"#;

    const MANIFEST_HD2: &str = r#""AppState"
{
	"appid"		"553850"
	"name"		"HELLDIVERS™ 2"
	"installdir"		"Helldivers 2"
}
"#;

    const LOCALCONFIG: &str = r#""UserLocalConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"apps"
				{
					"2221490"
					{
						"LastPlayed"		"1773888000"
						"Playtime"		"57868"
					}
					"49520"
					{
						"Playtime"		"120"
					}
				}
			}
		}
	}
}
"#;

    const LOGINUSERS: &str = r#""users"
{
	"76561198027796172"
	{
		"AccountName"		"akonom21"
		"AutoLogin"		"1"
	}
	"76561198241639388"
	{
		"AccountName"		"n8_ako"
		"AutoLogin"		"0"
	}
}
"#;

    #[test]
    fn manifest_parses_name_and_appid_including_utf8() {
        let m = parse_manifest(MANIFEST_DIV2).unwrap();
        assert_eq!(m.appid, 2221490);
        assert_eq!(m.name, "Tom Clancy's The Division 2");
        let m = parse_manifest(MANIFEST_HD2).unwrap();
        assert_eq!(m.name, "HELLDIVERS™ 2");
    }

    #[test]
    fn localconfig_yields_last_played_and_playtime() {
        let played = parse_localconfig(LOCALCONFIG);
        assert_eq!(played.get(&2221490), Some(&(1773888000, 57868)));
        // Playtime without LastPlayed is kept (Borderlands 2's
        // shape under a secondary account).
        assert_eq!(played.get(&49520), Some(&(0, 120)));
        assert_eq!(played.len(), 2);
    }

    #[test]
    fn active_account_comes_from_autologin() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config/loginusers.vdf"), LOGINUSERS).unwrap();
        // 76561198027796172 - 76561197960265728 = 67530444.
        assert_eq!(active_account_dir(root).as_deref(), Some("67530444"));
    }

    #[test]
    fn runtime_filter_matches_the_devices_real_manifests() {
        // The 8 non-games on the Ally, Dec 28, 2026.
        for (appid, name) in [
            (1070560, "Steam Linux Runtime 1.0 (scout)"),
            (1391110, "Steam Linux Runtime 2.0 (soldier)"),
            (1628350, "Steam Linux Runtime 3.0 (sniper)"),
            (4183110, "Steam Linux Runtime 4.0"),
            (1493710, "Proton Experimental"),
            (1826330, "Proton EasyAntiCheat Runtime"),
            (4628710, "Proton 11.0"),
            (228980, "Steamworks Common Redistributables"),
        ] {
            assert!(is_runtime(appid, name), "{appid} {name} must filter");
        }
        // The 6 games must all pass.
        for (appid, name) in [
            (2221490, "Tom Clancy's The Division 2"),
            (2694490, "Path of Exile 2"),
            (319510, "Five Nights at Freddy's"),
            (4576510, "Casualties: Unknown Demo"),
            (49520, "Borderlands 2"),
            (553850, "HELLDIVERS™ 2"),
        ] {
            assert!(!is_runtime(appid, name), "{appid} {name} must pass");
        }
        // Future releases: patterns catch what the list has not met.
        assert!(is_runtime(9999999, "Proton 12.0"));
        assert!(is_runtime(9999998, "Steam Linux Runtime 5.0"));
    }

    // ── binary VDF fixture ──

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

    fn shortcuts_fixture() -> Vec<u8> {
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
        // A nested (empty) tags dict, as real files carry.
        v.push(0);
        v.extend(cstr("tags"));
        v.push(8); // end tags
        v.push(8); // end entry "0"
        v.push(8); // end "shortcuts"
        v
    }

    #[test]
    fn shortcuts_binary_vdf_parses() {
        let out = parse_shortcuts(&shortcuts_fixture());
        assert_eq!(out.len(), 1);
        let sc = &out[0];
        assert_eq!(sc.appid, -843460003i32 as u32);
        assert_eq!(sc.name, "Prime Video");
        assert_eq!(sc.last_play_time, 1790813045);
        let argv = shortcut_command(sc);
        assert_eq!(
            argv,
            vec![
                "/usr/sbin/flatpak",
                "run",
                "org.mozilla.firefox",
                "--kiosk",
                "https://example.com"
            ]
        );
    }

    #[test]
    fn shortcut_command_honours_percent_command() {
        let sc = Shortcut {
            exe: "\"/usr/bin/game\"".to_string(),
            launch_options: "gamemoderun %command% -dx11".to_string(),
            ..Default::default()
        };
        assert_eq!(
            shortcut_command(&sc),
            vec!["gamemoderun", "/usr/bin/game", "-dx11"]
        );
    }

    // ── artwork + assembly on a synthetic tree ──

    fn write(path: &Path, content: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(content).unwrap();
    }

    #[test]
    fn artwork_flat_nested_and_grid() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // Flat format (Borderlands 2's shape).
        write(
            &root.join("appcache/librarycache/49520/library_600x900.jpg"),
            b"x",
        );
        // Hash-subdir format (Division 2's shape).
        write(
            &root.join("appcache/librarycache/2221490/abc123/library_600x900.jpg"),
            b"x",
        );
        assert!(steam_artwork(root, 49520)
            .unwrap()
            .ends_with("library_600x900.jpg"));
        assert!(steam_artwork(root, 2221490)
            .unwrap()
            .ends_with("library_600x900.jpg"));
        assert!(steam_artwork(root, 999999).is_none());

        // Grid artwork by 64-bit id.
        let account = root.join("userdata/67530444");
        let sc = Shortcut {
            appid: 3450507293,
            ..Default::default()
        };
        let id64 = ((sc.appid as u64) << 32) | 0x02000000;
        write(&account.join(format!("config/grid/{id64}.png")), b"x");
        assert!(shortcut_artwork(&account, &sc).is_some());
    }

    #[test]
    fn load_library_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config/loginusers.vdf"), LOGINUSERS).unwrap();
        write(
            &root.join("steamapps/appmanifest_2221490.acf"),
            MANIFEST_DIV2.as_bytes(),
        );
        write(
            &root.join("steamapps/appmanifest_1493710.acf"),
            "\"AppState\"\n{\n\"appid\" \"1493710\"\n\"name\" \"Proton Experimental\"\n}\n".as_bytes(),
        );
        let account = root.join("userdata/67530444");
        write(
            &account.join("config/localconfig.vdf"),
            LOCALCONFIG.as_bytes(),
        );
        write(&account.join("config/shortcuts.vdf"), &shortcuts_fixture());
        write(
            &root.join("appcache/librarycache/2221490/library_600x900.jpg"),
            b"x",
        );

        let mut windows = HashSet::new();
        windows.insert("steam_app_2221490".to_string());
        let entries = load_library(root, &windows);
        // Runtime filtered, game + shortcut remain.
        assert_eq!(entries.len(), 2);
        let game = &entries[0];
        assert_eq!(game.id, "steam:2221490");
        assert!(game.running);
        assert_eq!(game.last_played, 1773888000);
        assert_eq!(game.playtime_min, 57868);
        assert!(game.artwork.is_some());
        let sc = &entries[1];
        assert_eq!(sc.id, format!("shortcut:{}", -843460003i32 as u32));
        assert_eq!(sc.name, "Prime Video");
        assert_eq!(sc.last_played, 1790813045);
    }

    #[test]
    fn sort_running_then_recency_then_never_played() {
        let mk = |name: &str, last: u64, running: bool| LibraryEntry {
            kind: "steam",
            id: format!("steam:{name}"),
            name: name.to_string(),
            last_played: last,
            playtime_min: 0,
            artwork: None,
            running,
        };
        let mut v = vec![
            mk("never", 0, false),
            mk("old", 100, false),
            mk("running-never", 0, true),
            mk("recent", 200, false),
        ];
        sort_entries(&mut v);
        let names: Vec<&str> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["running-never", "recent", "old", "never"]);
    }

    #[test]
    fn dates_and_meta() {
        // Anchors: 1767225600 = 2026-01-01 UTC, 1782864000 =
        // 2026-07-01 UTC.
        assert_eq!(format_date(1767225600), "Jan 1");
        assert_eq!(format_date(1782864000), "Jul 1");
        let e = LibraryEntry {
            kind: "steam",
            id: "steam:1".to_string(),
            name: "X".to_string(),
            last_played: 1773888000,
            playtime_min: 57868,
            artwork: None,
            running: false,
        };
        assert_eq!(meta_string(&e), "964 h played · Played Mar 19");
        let mut never = e.clone();
        never.last_played = 0;
        never.playtime_min = 0;
        assert_eq!(meta_string(&never), "Never played");
    }
}
