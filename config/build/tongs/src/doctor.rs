//! The profile doctor (auto-layer system, Gabriel's
//! direction, Jan 1, 2027): every installed desktop app on
//! the handheld gets a gamepad navigation profile of its
//! own, automatically — the way Iron has one — so no app
//! needs bespoke work just to be navigable by pad.
//!
//! One mechanism, three duties, run by the daemon at start,
//! on a directory watch while it runs, and on demand via
//! `tongs doctor`:
//!   CREATE  an installed desktop app with no association
//!           gains a profile copied from Generic Desktop
//!           (copy-on-write, the store's idiom) plus an
//!           association in the user tongs.toml marked
//!           `auto = true`. Resolution attributes it as
//!           Why::Auto, never as Gabriel's own choice.
//!   REPAIR  structural breakage in associations the store
//!           already carries: a target profile whose file
//!           is gone is recreated from the seed; a target
//!           file that fails to parse is regenerated from
//!           the seed (the broken file is kept, renamed
//!           `.broken-<epoch>`, never silently destroyed).
//!   PRUNE   an auto association whose app has vanished is
//!           removed; its profile file is deleted only when
//!           it is still byte-for-byte the seed it was born
//!           as (parsed-document equality, name aside). An
//!           edited profile is Gabriel's work: the file
//!           stays in the store, unassociated.
//!
//! The no-clobber line is absolute: the doctor NEVER
//! rewrites a valid existing profile, NEVER touches an
//! association that lacks the auto marker (his associations
//! are his), and NEVER removes a profile file that differs
//! from the seed. Games are out of scope: an app that
//! classifies as a game resolves through game detection
//! and gets no auto profile; Steam shortcuts are not
//! desktop entries and carry no stable window identity, so
//! they are out of scope by construction. Portal/polkit
//! surfaces (resolve::TRANSPARENT_APP_IDS) never resolve,
//! so they never get profiles either.

use anyhow::Result;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use crate::catalog;
use crate::classify::{classify_with_context, Class, WindowInfo};
use crate::profile::{self, OverrideTable};
use crate::resolve::{self, GENERIC_PROFILE};
use crate::store;

/// Every location the doctor works against, explicit so the
/// whole pass is unit-testable over tempdirs (the store.rs
/// discipline). main.rs fills these with the real paths.
pub struct DoctorPaths {
    pub shipped_dir: PathBuf,
    pub user_dir: PathBuf,
    pub shipped_table: Option<PathBuf>,
    pub user_table: PathBuf,
    pub desktop_dirs: Vec<PathBuf>,
}

/// What one pass did, as human-readable lines per category
/// (the CLI prints them; the daemon logs them).
#[derive(Debug, Default)]
pub struct Report {
    pub created: Vec<String>,
    pub repaired: Vec<String>,
    pub pruned: Vec<String>,
    pub notes: Vec<String>,
    /// Installed apps examined and deliberately left alone
    /// (already associated, games, transparent surfaces).
    pub skipped: usize,
    /// Any file changed (or would change, on a dry run).
    pub changed: bool,
}

impl Report {
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        for l in &self.created {
            out.push(format!("created: {l}"));
        }
        for l in &self.repaired {
            out.push(format!("repaired: {l}"));
        }
        for l in &self.pruned {
            out.push(format!("pruned: {l}"));
        }
        for l in &self.notes {
            out.push(format!("note: {l}"));
        }
        out
    }

    pub fn touched(&self) -> usize {
        self.created.len() + self.repaired.len() + self.pruned.len()
    }
}

fn epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Lowercase, fold every non-name character to a dash,
/// collapse and trim dashes (app_id_slug's rules, mirrored
/// in the library because the original is a binary helper).
fn sanitize(s: &str) -> String {
    let mut out: String = s
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    out.trim_matches('-').to_string()
}

/// The app-id stem: the last dotted segment ("org.gnome.
/// Loupe" -> "loupe", "io.github.kolunmi.Bazaar" ->
/// "bazaar"). The profile naming convention create-for-app
/// established on device (the switcher's display-derived
/// names).
fn stem_of(app_id: &str) -> String {
    let last = app_id
        .rsplit(|c| c == '.' || c == '/')
        .next()
        .unwrap_or(app_id);
    sanitize(last)
}

fn slug_of(app_id: &str) -> String {
    sanitize(app_id)
}

/// Candidate profile names for an app, most-preferred
/// first: the stem, then the full slug, then the slug with
/// a numeric suffix.
fn name_candidates(app_id: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let stem = stem_of(app_id);
    if store::valid_profile_name(&stem) {
        out.push(stem);
    }
    let slug = slug_of(app_id);
    if store::valid_profile_name(&slug) && !out.contains(&slug) {
        out.push(slug.clone());
    }
    for n in 2..100 {
        out.push(format!("{slug}-{n}"));
    }
    out
}

/// Drop a `[section]` header (and the blank lines that
/// belong to it) when nothing but blanks remains under it.
/// Comment lines count as content: a section Gabriel
/// annotated is never dropped out from under his words.
fn drop_section_if_empty(text: &str, header: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let Some(start) = lines.iter().position(|l| l.trim() == header) else {
        return text.to_string();
    };
    let mut end = start + 1;
    while end < lines.len() {
        let t = lines[end].trim();
        if t.starts_with('[') {
            break;
        }
        if !t.is_empty() {
            return text.to_string(); // content (or a comment) remains
        }
        end += 1;
    }
    let mut out: Vec<&str> = Vec::new();
    out.extend_from_slice(&lines[..start]);
    out.extend_from_slice(&lines[end..]);
    let mut s = out.join("\n");
    if !s.is_empty() {
        s.push('\n');
    }
    s
}

/// Parsed-document equality ignoring the top-level `name`
/// (a copy carries its own name; everything else is the
/// seed's substance). This is the prune test: a profile
/// equal to the seed was never edited.
fn doc_eq_ignoring_name(a: &serde_yaml::Value, b: &serde_yaml::Value) -> bool {
    fn stripped(v: &serde_yaml::Value) -> serde_yaml::Value {
        let mut v = v.clone();
        if let Some(m) = v.as_mapping_mut() {
            m.remove(serde_yaml::Value::String("name".into()));
        }
        v
    }
    stripped(a) == stripped(b)
}

/// Run one doctor pass. `dry_run` computes the full report
/// and writes nothing.
pub fn run(paths: &DoctorPaths, dry_run: bool) -> Result<Report> {
    let mut report = Report::default();
    let mut table = OverrideTable::load(
        paths.shipped_table.as_deref(),
        Some(&paths.user_table),
    )?;
    // The daemon's view of the world includes the compiled-in
    // factory defaults; judge associations against the same
    // table resolution uses.
    table.seed_factory_defaults();

    // Inventory: window app id -> desktop entry (first wins,
    // the catalog's precedence). Steam game shortcuts are
    // excluded entirely: their Exec is a steam://rungameid/
    // URL, their desktop ids are game TITLES that no window
    // ever carries, and the games themselves resolve
    // through steam_app_<id> detection — games are out of
    // scope, so these entries are not apps for the doctor's
    // purposes (which also makes the prune pass clean up
    // any auto profiles an earlier build made for them).
    let entries = catalog::load_desktop_entries(&paths.desktop_dirs);
    let mut inventory: BTreeMap<String, &catalog::DesktopEntry> = BTreeMap::new();
    for e in &entries {
        if e.exec.contains("steam://rungameid/") {
            continue;
        }
        inventory.entry(e.window_app_id()).or_insert(e);
    }

    // Profile-name ownership from associations.
    let mut owner: HashMap<String, String> = HashMap::new();
    for (app, prof, _his) in table.associations() {
        owner.insert(prof, app);
    }

    // The user table's text, edited in memory and written
    // once at the end (the persist_* discipline).
    let mut text = std::fs::read_to_string(&paths.user_table).unwrap_or_default();
    let mut text_changed = false;

    // ── REPAIR: every association's target must exist and
    // parse. Runs over all associations, installed app or
    // not: a dangling target strands the pad on an empty
    // scheme at focus time.
    for (app, prof, _his) in table.associations() {
        if resolve::is_internal(&prof) {
            continue;
        }
        match store::effective_doc(&paths.shipped_dir, &paths.user_dir, &prof) {
            Ok(Some(_)) => {}
            Ok(None) => {
                // Dangling: the profile file is gone from
                // both layers. Recreate it from the seed so
                // the association means something again.
                if prof == GENERIC_PROFILE {
                    report.notes.push(format!(
                        "{app} -> {prof}: the Generic Desktop seed itself is missing; cannot repair"
                    ));
                    continue;
                }
                if !dry_run {
                    if let Err(e) =
                        store::copy_profile(&paths.shipped_dir, &paths.user_dir, GENERIC_PROFILE, &prof)
                    {
                        report.notes.push(format!("{app} -> {prof}: recreate failed: {e}"));
                        continue;
                    }
                }
                report.changed = true;
                report.repaired.push(format!(
                    "{app} -> {prof}: profile file was missing; recreated from the Generic Desktop seed"
                ));
            }
            Err(e) => {
                // Unparseable. The user file shadows, so it
                // is the broken one whenever it exists; a
                // broken SHIPPED file is an image defect the
                // userspace doctor cannot rewrite.
                let user_file = paths.user_dir.join(format!("{prof}.yaml"));
                if !user_file.exists() {
                    report.notes.push(format!(
                        "{app} -> {prof}: shipped profile fails to parse ({e}); image defect, not repairable here"
                    ));
                    continue;
                }
                if !dry_run {
                    let broken = paths
                        .user_dir
                        .join(format!("{prof}.yaml.broken-{}", epoch()));
                    if let Err(e2) = std::fs::rename(&user_file, &broken) {
                        report.notes.push(format!(
                            "{app} -> {prof}: could not set the broken file aside: {e2}"
                        ));
                        continue;
                    }
                    if let Err(e2) =
                        store::copy_profile(&paths.shipped_dir, &paths.user_dir, GENERIC_PROFILE, &prof)
                    {
                        report.notes.push(format!(
                            "{app} -> {prof}: regenerate failed after setting the broken file aside: {e2}"
                        ));
                        continue;
                    }
                }
                report.changed = true;
                report.repaired.push(format!(
                    "{app} -> {prof}: profile file failed to parse; broken copy kept as {prof}.yaml.broken-{}, regenerated from the Generic Desktop seed",
                    epoch()
                ));
            }
        }
    }

    // ── CREATE: installed desktop apps with no association
    // gain a seed copy + an auto association.
    for (app_id, entry) in &inventory {
        let app_id = app_id.as_str();
        if resolve::is_transparent(app_id) {
            report.skipped += 1;
            continue;
        }
        if table.user_association(app_id).is_some()
            || table.shipped_association(app_id).is_some()
        {
            report.skipped += 1;
            continue;
        }
        let win = WindowInfo {
            app_id: app_id.to_string(),
            ..Default::default()
        };
        if classify_with_context(&win, &table, false) == Class::Game {
            // Games resolve through detection; an auto
            // profile would fight it. Out of scope.
            report.skipped += 1;
            continue;
        }
        // Pick a name: first candidate that is free, or
        // already this app's unassociated doctor profile
        // (the reinstall-after-prune case: reuse the file).
        let user_file_exists = |name: &str| paths.user_dir.join(format!("{name}.yaml")).exists();
        let shipped_file_exists =
            |name: &str| paths.shipped_dir.join(format!("{name}.yaml")).exists();
        let mut chosen: Option<String> = None;
        for cand in name_candidates(app_id) {
            if resolve::is_internal(&cand) {
                continue;
            }
            if let Some(o) = owner.get(&cand) {
                if o != app_id {
                    continue; // another app's profile
                }
            }
            if shipped_file_exists(&cand) && !user_file_exists(&cand) {
                continue; // a factory profile for something else; never shadow it for this app
            }
            chosen = Some(cand);
            break;
        }
        let Some(name) = chosen else {
            report.notes.push(format!("{app_id}: no free profile name found; skipped"));
            continue;
        };
        let reused = user_file_exists(&name);
        if !reused && !dry_run {
            if let Err(e) =
                store::copy_profile(&paths.shipped_dir, &paths.user_dir, GENERIC_PROFILE, &name)
            {
                report.notes.push(format!("{app_id}: seed copy failed: {e}"));
                continue;
            }
        }
        if !dry_run {
            text = profile::set_app_value(&text, app_id, "profile", Some(&format!("\"{name}\"")));
            text = profile::set_app_value(&text, app_id, "auto", Some("true"));
            text = profile::set_profile_meta_value(&text, &name, "class", Some("\"tuned\""));
            text = profile::set_profile_meta_value(
                &text,
                &name,
                "label",
                Some(&format!(
                    "\"{}\"",
                    entry.name.replace('\\', "\\\\").replace('"', "\\\"")
                )),
            );
            text = profile::set_profile_meta_value(&text, &name, "origin", Some("\"auto\""));
            text_changed = true;
        }
        owner.insert(name.clone(), app_id.to_string());
        report.changed = true;
        report.created.push(format!(
            "{app_id} -> {name} ({})",
            if reused {
                "existing profile re-associated"
            } else {
                "seeded from Generic Desktop"
            }
        ));
    }

    // ── PRUNE: auto associations whose app has vanished.
    // Only entries the doctor itself wrote (auto = true,
    // pointing at a doctor-made profile) are eligible; his
    // associations are never pruned, full stop.
    let seed_doc = store::effective_doc(&paths.shipped_dir, &paths.user_dir, GENERIC_PROFILE)
        .ok()
        .flatten();
    let user_entries: Vec<(String, String)> = table
        .associations()
        .into_iter()
        .filter(|(app, _, his)| {
            *his && !inventory.contains_key(app)
        })
        .filter(|(app, _, _)| {
            table
                .user_entry(app)
                .is_some_and(|e| e.auto == Some(true))
        })
        .map(|(app, prof, _)| (app, prof))
        .collect();
    for (app_id, prof) in user_entries {
        let meta_auto = table
            .profile_meta(&prof)
            .and_then(|m| m.origin.as_deref())
            == Some("auto");
        let name_matches = name_candidates(&app_id).iter().any(|c| c == &prof);
        if !meta_auto && !name_matches {
            // auto flag but a profile the doctor did not
            // make: Gabriel repurposed the entry. Hands off.
            report.notes.push(format!(
                "{app_id} -> {prof}: app gone, but the profile is not doctor-made; left alone"
            ));
            continue;
        }
        if !dry_run {
            text = profile::set_app_value(&text, &app_id, "profile", None);
            text = profile::set_app_value(&text, &app_id, "auto", None);
            text = drop_section_if_empty(&text, &profile::app_section_header(&app_id));
            text_changed = true;
        }
        report.changed = true;
        // The profile file: deleted only when it is still
        // exactly the seed it was born as.
        let user_file = paths.user_dir.join(format!("{prof}.yaml"));
        let mut removed_file = false;
        if user_file.exists() {
            let is_seed = match (
                store::effective_doc(&paths.shipped_dir, &paths.user_dir, &prof),
                &seed_doc,
            ) {
                (Ok(Some(doc)), Some(seed)) => doc_eq_ignoring_name(&doc, seed),
                _ => false,
            };
            if is_seed {
                if !dry_run {
                    let _ = store::delete_profile(&paths.user_dir, &prof);
                    text = profile::set_profile_meta_value(&text, &prof, "class", None);
                    text = profile::set_profile_meta_value(&text, &prof, "label", None);
                    text = profile::set_profile_meta_value(&text, &prof, "origin", None);
                    text = drop_section_if_empty(
                        &text,
                        &profile::profile_section_header(&prof),
                    );
                    text_changed = true;
                }
                removed_file = true;
            } else {
                report.notes.push(format!(
                    "{app_id} -> {prof}: profile kept in the store (edited since creation; it is Gabriel's work now)"
                ));
            }
        }
        report.pruned.push(format!(
            "{app_id} -> {prof}: app no longer installed; auto association removed{}",
            if removed_file {
                "; unedited seed profile deleted"
            } else {
                ""
            }
        ));
    }

    if text_changed && !dry_run {
        if let Some(parent) = paths.user_table.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&paths.user_table, &text)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    struct Fixture {
        _dir: tempfile::TempDir,
        paths: DoctorPaths,
    }

    /// A store with a distinctive Generic Desktop seed (one
    /// recognisable binding), an empty user table, and one
    /// applications dir.
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let shipped_dir = root.join("shipped");
        let user_dir = root.join("user");
        let apps_dir = root.join("applications");
        std::fs::create_dir_all(&shipped_dir).unwrap();
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::create_dir_all(&apps_dir).unwrap();
        // Seed: niello-shell with a marker binding (South ->
        // keyboard KeyEnter) so copies are recognisable.
        let mut doc = crate::binds::empty_profile(GENERIC_PROFILE);
        if let Some(m) = doc.as_mapping_mut() {
            m.insert(
                serde_yaml::Value::String("doctor_marker".into()),
                serde_yaml::Value::String("seed-v1".into()),
            );
        }
        std::fs::write(
            shipped_dir.join("niello-shell.yaml"),
            serde_yaml::to_string(&doc).unwrap(),
        )
        .unwrap();
        // The rest of the factory profile files, as the real
        // image ships them: the compiled-in factory table
        // associates apps with these names, and a fixture
        // without the files would make every factory
        // association look dangling.
        for name in [
            "niello-keys",
            "niello-keys2",
            "niello-keys3",
            "niello-keys4",
            "niello-game",
            "niello-game-dualsense",
            "niello-hearth",
        ] {
            let doc = crate::binds::empty_profile(name);
            std::fs::write(
                shipped_dir.join(format!("{name}.yaml")),
                serde_yaml::to_string(&doc).unwrap(),
            )
            .unwrap();
        }
        let user_table = root.join("tongs.toml");
        std::fs::write(&user_table, "").unwrap();
        Fixture {
            paths: DoctorPaths {
                shipped_dir,
                user_dir,
                shipped_table: None,
                user_table,
                desktop_dirs: vec![apps_dir],
            },
            _dir: dir,
        }
    }

    fn add_app(fx: &Fixture, id: &str, name: &str) {
        let dir = &fx.paths.desktop_dirs[0];
        std::fs::write(
            dir.join(format!("{id}.desktop")),
            format!("[Desktop Entry]\nType=Application\nName={name}\nExec=/usr/bin/x\n"),
        )
        .unwrap();
    }

    fn remove_app(fx: &Fixture, id: &str) {
        std::fs::remove_file(fx.paths.desktop_dirs[0].join(format!("{id}.desktop"))).unwrap();
    }

    fn load_table(fx: &Fixture) -> OverrideTable {
        let mut t = OverrideTable::load(None, Some(&fx.paths.user_table)).unwrap();
        t.seed_factory_defaults();
        t
    }

    #[test]
    fn backfill_creates_seed_copy_association_and_metadata() {
        let fx = fixture();
        add_app(&fx, "io.github.kolunmi.Bazaar", "Bazaar");
        let report = run(&fx.paths, false).unwrap();
        assert_eq!(report.created.len(), 1, "{:?}", report.lines());
        // Profile file: the seed's document under a new name.
        let created = store::effective_doc(&fx.paths.shipped_dir, &fx.paths.user_dir, "bazaar")
            .unwrap()
            .unwrap();
        let seed = store::effective_doc(
            &fx.paths.shipped_dir,
            &fx.paths.user_dir,
            GENERIC_PROFILE,
        )
        .unwrap()
        .unwrap();
        assert!(doc_eq_ignoring_name(&created, &seed));
        assert_eq!(
            created
                .as_mapping()
                .and_then(|m| m.get(serde_yaml::Value::String("name".into())))
                .and_then(|v| v.as_str()),
            Some("bazaar")
        );
        // Association + auto marker + metadata.
        let t = load_table(&fx);
        assert_eq!(t.user_association("io.github.kolunmi.Bazaar"), Some("bazaar"));
        assert_eq!(
            t.user_entry("io.github.kolunmi.Bazaar").unwrap().auto,
            Some(true)
        );
        let meta = t.profile_meta("bazaar").unwrap();
        assert_eq!(meta.label.as_deref(), Some("Bazaar"));
        assert_eq!(meta.origin.as_deref(), Some("auto"));
        // Resolution attributes it as Auto at the user rung.
        let win = WindowInfo {
            app_id: "io.github.kolunmi.Bazaar".into(),
            ..Default::default()
        };
        let r = resolve::resolve(&win, &t, false, None).unwrap();
        assert_eq!(r.profile, "bazaar");
        assert_eq!(r.why, resolve::Why::Auto);
        // A second pass is a no-op for this app.
        let report2 = run(&fx.paths, false).unwrap();
        assert!(report2.created.is_empty());
        assert!(!report2.changed);
    }

    #[test]
    fn doctor_never_clobbers_an_edited_profile() {
        let fx = fixture();
        add_app(&fx, "org.gnome.Loupe", "Loupe");
        run(&fx.paths, false).unwrap();
        // Gabriel edits his copy: change the marker value.
        let path = fx.paths.user_dir.join("loupe.yaml");
        let mut doc: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        doc.as_mapping_mut()
            .unwrap()
            .insert(
                serde_yaml::Value::String("doctor_marker".into()),
                serde_yaml::Value::String("gabriel-edited".into()),
            );
        let edited_text = serde_yaml::to_string(&doc).unwrap();
        std::fs::write(&path, &edited_text).unwrap();
        let report = run(&fx.paths, false).unwrap();
        assert!(report.created.is_empty() && report.repaired.is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited_text);
    }

    #[test]
    fn dangling_association_is_repaired_from_the_seed() {
        let fx = fixture();
        std::fs::write(
            &fx.paths.user_table,
            "[apps.\"a.b\"]\nprofile = \"ghost\"\n",
        )
        .unwrap();
        let report = run(&fx.paths, false).unwrap();
        assert_eq!(report.repaired.len(), 1, "{:?}", report.lines());
        let doc = store::effective_doc(&fx.paths.shipped_dir, &fx.paths.user_dir, "ghost")
            .unwrap()
            .unwrap();
        let seed = store::effective_doc(
            &fx.paths.shipped_dir,
            &fx.paths.user_dir,
            GENERIC_PROFILE,
        )
        .unwrap()
        .unwrap();
        assert!(doc_eq_ignoring_name(&doc, &seed));
        // His association itself is untouched.
        let t = load_table(&fx);
        assert_eq!(t.user_association("a.b"), Some("ghost"));
    }

    #[test]
    fn unparseable_profile_is_regenerated_and_the_broken_file_kept() {
        let fx = fixture();
        std::fs::write(
            fx.paths.user_dir.join("mine.yaml"),
            "a: [unclosed\n  b: }broken",
        )
        .unwrap();
        std::fs::write(
            &fx.paths.user_table,
            "[apps.\"a.b\"]\nprofile = \"mine\"\n",
        )
        .unwrap();
        let report = run(&fx.paths, false).unwrap();
        assert_eq!(report.repaired.len(), 1, "{:?}", report.lines());
        // The regenerated file parses and equals the seed.
        let doc = store::effective_doc(&fx.paths.shipped_dir, &fx.paths.user_dir, "mine")
            .unwrap()
            .unwrap();
        let seed = store::effective_doc(
            &fx.paths.shipped_dir,
            &fx.paths.user_dir,
            GENERIC_PROFILE,
        )
        .unwrap()
        .unwrap();
        assert!(doc_eq_ignoring_name(&doc, &seed));
        // The broken original survives under a .broken- name.
        let names: Vec<String> = std::fs::read_dir(&fx.paths.user_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().any(|n| n.starts_with("mine.yaml.broken-")),
            "{names:?}"
        );
    }

    #[test]
    fn vanished_app_is_pruned_unedited_and_kept_edited() {
        let fx = fixture();
        add_app(&fx, "org.gnome.Loupe", "Loupe");
        add_app(&fx, "org.example.Editor", "Editor");
        run(&fx.paths, false).unwrap();
        // Edit the Editor's profile; leave Loupe's pristine.
        let ed = fx.paths.user_dir.join("editor.yaml");
        let mut doc: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(&ed).unwrap()).unwrap();
        doc.as_mapping_mut().unwrap().insert(
            serde_yaml::Value::String("doctor_marker".into()),
            serde_yaml::Value::String("edited".into()),
        );
        std::fs::write(&ed, serde_yaml::to_string(&doc).unwrap()).unwrap();
        // Both apps vanish.
        remove_app(&fx, "org.gnome.Loupe");
        remove_app(&fx, "org.example.Editor");
        let report = run(&fx.paths, false).unwrap();
        assert_eq!(report.pruned.len(), 2, "{:?}", report.lines());
        let t = load_table(&fx);
        assert_eq!(t.user_association("org.gnome.Loupe"), None);
        assert_eq!(t.user_association("org.example.Editor"), None);
        // Unedited: file deleted. Edited: file kept.
        assert!(!fx.paths.user_dir.join("loupe.yaml").exists());
        assert!(fx.paths.user_dir.join("editor.yaml").exists());
        // The user table carries no leftover associations.
        let text = std::fs::read_to_string(&fx.paths.user_table).unwrap();
        assert!(!text.contains("profile ="), "{text}");
    }

    #[test]
    fn games_transparent_and_associated_apps_are_skipped() {
        let fx = fixture();
        add_app(&fx, "steam_app_1234", "Some Game");
        add_app(&fx, "gcr-prompter", "Prompter");
        add_app(&fx, "org.blueak.iron", "Iron");
        // Iron carries a shipped association (factory table):
        // the doctor must not add an auto one over it.
        let report = run(&fx.paths, false).unwrap();
        assert!(report.created.is_empty(), "{:?}", report.lines());
        let t = load_table(&fx);
        assert_eq!(t.user_association("steam_app_1234"), None);
        assert_eq!(t.user_association("org.blueak.iron"), None);
        assert_eq!(t.shipped_association("org.blueak.iron"), Some("niello-keys"));
    }

    #[test]
    fn name_collision_falls_back_to_the_slug() {
        let fx = fixture();
        add_app(&fx, "org.gnome.Loupe", "Loupe");
        add_app(&fx, "com.example.Loupe", "Loupe Clone");
        let report = run(&fx.paths, false).unwrap();
        assert_eq!(report.created.len(), 2, "{:?}", report.lines());
        let t = load_table(&fx);
        let a = t.user_association("org.gnome.Loupe").unwrap().to_string();
        let b = t.user_association("com.example.Loupe").unwrap().to_string();
        assert_ne!(a, b);
        // Inventory order is app-id order: com.example.Loupe
        // is processed first and takes the stem; the second
        // app falls back to its full slug.
        assert_eq!(b, "loupe");
        assert_eq!(a, "org-gnome-loupe");
    }

    #[test]
    fn steam_game_shortcuts_are_out_of_scope() {
        let fx = fixture();
        // A Steam-created game shortcut: title-named desktop
        // file, rungameid Exec. No profile is created, and
        // an auto profile an earlier build made for one is
        // pruned as vanished (the entry is not inventory).
        let dir = &fx.paths.desktop_dirs[0];
        std::fs::write(
            dir.join("Borderlands 2.desktop"),
            "[Desktop Entry]\nType=Application\nName=Borderlands 2\nExec=steam steam://rungameid/49520\n",
        )
        .unwrap();
        let report = run(&fx.paths, false).unwrap();
        assert!(report.created.is_empty(), "{:?}", report.lines());
        // Simulate the earlier build's mistake, then re-run.
        std::fs::write(
            &fx.paths.user_table,
            "[apps.\"Borderlands 2\"]\nprofile = \"borderlands-2\"\nauto = true\n\n[profiles.\"borderlands-2\"]\nclass = \"tuned\"\nlabel = \"Borderlands 2\"\norigin = \"auto\"\n",
        )
        .unwrap();
        let doc = crate::binds::empty_profile("borderlands-2");
        std::fs::write(
            fx.paths.user_dir.join("borderlands-2.yaml"),
            serde_yaml::to_string(&doc).unwrap(),
        )
        .unwrap();
        // The fixture's "seed" is niello-shell WITH a marker
        // key, so an empty_profile copy is not seed-equal and
        // the file is kept; the association must still go.
        let report = run(&fx.paths, false).unwrap();
        assert_eq!(report.pruned.len(), 1, "{:?}", report.lines());
        let t = load_table(&fx);
        assert_eq!(t.user_association("Borderlands 2"), None);
    }

    #[test]
    fn dry_run_writes_nothing() {
        let fx = fixture();
        add_app(&fx, "org.gnome.Loupe", "Loupe");
        let report = run(&fx.paths, true).unwrap();
        assert_eq!(report.created.len(), 1);
        assert!(!fx.paths.user_dir.join("loupe.yaml").exists());
        assert_eq!(
            std::fs::read_to_string(&fx.paths.user_table).unwrap(),
            ""
        );
    }

    #[test]
    fn seed_copy_is_byte_stable_across_creations() {
        // Two apps created in one pass get identical files
        // modulo the name line — the seed-copy correctness
        // the on-device proof byte-compares against.
        let fx = fixture();
        add_app(&fx, "org.gnome.Loupe", "Loupe");
        add_app(&fx, "org.example.Editor", "Editor");
        run(&fx.paths, false).unwrap();
        let a = std::fs::read_to_string(fx.paths.user_dir.join("loupe.yaml")).unwrap();
        let b = std::fs::read_to_string(fx.paths.user_dir.join("editor.yaml")).unwrap();
        assert_eq!(
            a.replace("loupe", "NAME"),
            b.replace("editor", "NAME")
        );
        let _ = Path::new("");
    }
}
