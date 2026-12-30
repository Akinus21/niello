//! The profile store (proposal Section 8): one store, two
//! surfaces (the Noctalia switcher plugin and the Billet
//! editor app), and the daemon as the authority that applies
//! it. This module is the registry half: listing profiles
//! across the InputPlumber shadow layout and the file
//! operations create / copy / delete / rename.
//!
//! Layout (unchanged from spec 8.7): shipped profiles live
//! in /usr/share/inputplumber/profiles/<name>.yaml (in the
//! image); his live in ~/.config/inputplumber/profiles/
//! <name>.yaml and shadow by name. Shipped profiles are
//! copy-on-write (decision 1): editing one writes his copy
//! under the same name (binds::save_user_profile already
//! does this), the shipped file is never modified, and
//! deleting his copy restores the factory version — the
//! per-profile reset path. Generic Desktop gets exactly
//! this treatment, no lock (decision 2).
//!
//! Functions here take the two directories explicitly so the
//! registry is unit-testable over tempdirs; the CLI wrappers
//! in main.rs pass the real paths.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use crate::profile::OverrideTable;
use crate::resolve::{is_internal, profile_info, ProfileClass};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Only the shipped file exists.
    Shipped,
    /// Only his file exists (he created it, or it is a layer
    /// profile the image does not ship yet).
    User,
    /// Both exist: his copy shadows the factory version
    /// (the editor's "modified" state).
    UserModified,
}

impl Origin {
    pub fn name(&self) -> &'static str {
        match self {
            Origin::Shipped => "shipped",
            Origin::User => "user",
            Origin::UserModified => "modified",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProfileInfo {
    pub name: String,
    pub class: ProfileClass,
    pub label: String,
    pub origin: Origin,
    /// Shell-machinery profiles (OSK, capture): listed by
    /// nobody, editable by nobody.
    pub internal: bool,
}

/// Profile names become file names and InputPlumber profile
/// names: lowercase kebab, starting with a letter or digit.
pub fn valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn yaml_stems(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let p = e.path();
                    if p.extension().and_then(|x| x.to_str()) == Some("yaml") {
                        p.file_stem()
                            .and_then(|s| s.to_str())
                            .map(|s| s.to_string())
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out.dedup();
    out
}

/// Every profile the store knows: the union of the YAML
/// files in both directories, the [profiles] metadata names,
/// and the association targets (a profile can be associated
/// before its file is ever edited into existence — it then
/// resolves to an empty scheme until created, which the
/// listing should show rather than hide).
pub fn list_profiles(
    shipped_dir: &Path,
    user_dir: &Path,
    table: &OverrideTable,
) -> Vec<ProfileInfo> {
    let shipped = yaml_stems(shipped_dir);
    let user = yaml_stems(user_dir);
    let mut names: Vec<String> = shipped.clone();
    names.extend(user.iter().cloned());
    names.extend(table.profiles_meta().keys().cloned());
    names.extend(table.associations().into_iter().map(|(_, p, _)| p));
    names.sort();
    names.dedup();
    names
        .into_iter()
        .map(|name| {
            let (class, label) = profile_info(table, &name);
            let origin = match (
                shipped.contains(&name),
                user.contains(&name),
            ) {
                (true, true) => Origin::UserModified,
                (true, false) => Origin::Shipped,
                (false, true) => Origin::User,
                (false, false) => Origin::User,
            };
            let internal = is_internal(&name);
            ProfileInfo {
                name,
                class,
                label,
                origin,
                internal,
            }
        })
        .collect()
}

fn read_doc(path: &Path) -> Result<serde_yaml::Value> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?;
    serde_yaml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

fn write_doc(path: &Path, doc: &serde_yaml::Value) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_yaml::to_string(doc)?;
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

fn set_doc_name(doc: &mut serde_yaml::Value, name: &str) {
    if let Some(map) = doc.as_mapping_mut() {
        map.insert(
            serde_yaml::Value::String("name".into()),
            serde_yaml::Value::String(name.into()),
        );
    }
}

/// The effective document for a profile (his copy when one
/// exists, else the shipped one), or None when neither does.
pub fn effective_doc(
    shipped_dir: &Path,
    user_dir: &Path,
    name: &str,
) -> Result<Option<serde_yaml::Value>> {
    let user = user_dir.join(format!("{name}.yaml"));
    if user.exists() {
        return Ok(Some(read_doc(&user)?));
    }
    let shipped = shipped_dir.join(format!("{name}.yaml"));
    if shipped.exists() {
        return Ok(Some(read_doc(&shipped)?));
    }
    Ok(None)
}

/// Copy a profile: the source's effective document becomes
/// HIS copy of `dst` (copy-on-write: the source, shipped or
/// his, is never modified). Refuses internal names and a
/// destination that already has one of his files (delete it
/// first — silently overwriting his scheme is how work gets
/// lost; a shipped file at the destination is fine, the copy
/// shadows it).
pub fn copy_profile(
    shipped_dir: &Path,
    user_dir: &Path,
    src: &str,
    dst: &str,
) -> Result<PathBuf> {
    if !valid_profile_name(dst) {
        anyhow::bail!("invalid profile name {dst:?}");
    }
    if is_internal(src) || is_internal(dst) {
        anyhow::bail!("internal profiles cannot be copied");
    }
    let dst_path = user_dir.join(format!("{dst}.yaml"));
    if dst_path.exists() {
        anyhow::bail!(
            "profile {dst} already has a user copy at {}; delete it first",
            dst_path.display()
        );
    }
    let mut doc = effective_doc(shipped_dir, user_dir, src)?
        .ok_or_else(|| anyhow::anyhow!("no such profile: {src}"))?;
    set_doc_name(&mut doc, dst);
    write_doc(&dst_path, &doc)?;
    Ok(dst_path)
}

/// Create a blank profile: every control unbound (a real
/// option for game variants, proposal 6.3). Written as his
/// file via the same skeleton binds uses to seed a profile.
pub fn create_blank(user_dir: &Path, name: &str) -> Result<PathBuf> {
    if !valid_profile_name(name) {
        anyhow::bail!("invalid profile name {name:?}");
    }
    if is_internal(name) {
        anyhow::bail!("internal profiles cannot be created");
    }
    let path = user_dir.join(format!("{name}.yaml"));
    if path.exists() {
        anyhow::bail!("profile {name} already exists at {}", path.display());
    }
    write_doc(&path, &crate::binds::empty_profile(name))?;
    Ok(path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// His copy was removed; a shipped file of the same name
    /// (if any) is the effective profile again.
    RemovedUserCopy,
    /// No user copy existed (nothing to do — the factory
    /// version, if any, was already in force).
    NoUserCopy,
}

/// Delete a profile: removes HIS copy only. A shipped
/// profile of the same name becomes effective again (the
/// factory restore); a profile that exists only as his file
/// is gone entirely. Associations pointing at the name are
/// the caller's concern (the CLI/editor shows the blast
/// radius and clears them explicitly); resolution always
/// terminates at Generic, so a dangling association can
/// never strand the pad — but it would resolve to an empty
/// seeded scheme, so surfaces clear them.
pub fn delete_profile(user_dir: &Path, name: &str) -> Result<DeleteOutcome> {
    if is_internal(name) {
        anyhow::bail!("internal profiles cannot be deleted");
    }
    let path = user_dir.join(format!("{name}.yaml"));
    if path.exists() {
        std::fs::remove_file(&path)
            .with_context(|| format!("removing {}", path.display()))?;
        Ok(DeleteOutcome::RemovedUserCopy)
    } else {
        Ok(DeleteOutcome::NoUserCopy)
    }
}

/// Rename: his copy of `new` is created from the effective
/// `old` document, and his copy of `old` (if any) is
/// removed. Renaming a shipped-only profile therefore forks
/// it under the new name and leaves the factory original in
/// place — the store has no way to rename an image file, and
/// associations are rewritten by the caller (user layer in
/// full; shipped associations get user-layer entries pointing
/// at the new name, since his layer wins).
pub fn rename_profile(
    shipped_dir: &Path,
    user_dir: &Path,
    old: &str,
    new: &str,
) -> Result<PathBuf> {
    if !valid_profile_name(new) {
        anyhow::bail!("invalid profile name {new:?}");
    }
    if is_internal(old) || is_internal(new) {
        anyhow::bail!("internal profiles cannot be renamed");
    }
    let path = copy_profile(shipped_dir, user_dir, old, new)?;
    let _ = delete_profile(user_dir, old)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let shipped = d.path().join("shipped");
        let user = d.path().join("user");
        std::fs::create_dir_all(&shipped).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        (d, shipped, user)
    }

    fn write_profile(dir: &Path, name: &str) {
        let doc = crate::binds::empty_profile(name);
        write_doc(&dir.join(format!("{name}.yaml")), &doc).unwrap();
    }

    #[test]
    fn listing_unions_files_metadata_and_associations() {
        let (_d, shipped, user) = dirs();
        write_profile(&shipped, "niello-shell");
        write_profile(&shipped, "niello-game");
        write_profile(&user, "niello-shell"); // his copy shadows
        write_profile(&user, "my-scheme");
        let table = OverrideTable::from_toml_str(
            "[apps.\"a.b\"]\nprofile = \"ghost\"\n\n[profiles.\"declared\"]\nclass = \"tuned\"\n",
        )
        .unwrap();
        let list = list_profiles(&shipped, &user, &table);
        let by_name: std::collections::HashMap<_, _> =
            list.iter().map(|p| (p.name.as_str(), p)).collect();
        assert_eq!(by_name["niello-shell"].origin, Origin::UserModified);
        assert_eq!(by_name["niello-shell"].class, ProfileClass::Generic);
        assert_eq!(by_name["niello-game"].origin, Origin::Shipped);
        assert_eq!(by_name["my-scheme"].origin, Origin::User);
        assert!(by_name.contains_key("ghost"));
        assert!(by_name.contains_key("declared"));
        assert_eq!(by_name["declared"].class, ProfileClass::Tuned);
    }

    #[test]
    fn copy_creates_his_copy_and_never_touches_the_source() {
        let (_d, shipped, user) = dirs();
        write_profile(&shipped, "niello-shell");
        let path = copy_profile(&shipped, &user, "niello-shell", "my-shell").unwrap();
        assert!(path.exists());
        let doc = read_doc(&path).unwrap();
        assert_eq!(
            doc.as_mapping()
                .and_then(|m| m.get(serde_yaml::Value::String("name".into())))
                .and_then(|v| v.as_str()),
            Some("my-shell")
        );
        // Second copy to the same destination refuses.
        assert!(copy_profile(&shipped, &user, "niello-shell", "my-shell").is_err());
        // Copying a nonexistent profile refuses.
        assert!(copy_profile(&shipped, &user, "nope", "other").is_err());
    }

    #[test]
    fn create_blank_and_delete_round_trip() {
        let (_d, shipped, user) = dirs();
        write_profile(&shipped, "niello-shell");
        create_blank(&user, "blank-one").unwrap();
        assert!(create_blank(&user, "blank-one").is_err());
        // Delete of a user-only profile removes it outright.
        assert_eq!(
            delete_profile(&user, "blank-one").unwrap(),
            DeleteOutcome::RemovedUserCopy
        );
        // Delete with no user copy is a no-op report.
        assert_eq!(
            delete_profile(&user, "niello-shell").unwrap(),
            DeleteOutcome::NoUserCopy
        );
        // His copy over a shipped profile: delete restores
        // the factory version as the effective document.
        write_profile(&user, "niello-shell");
        assert_eq!(
            delete_profile(&user, "niello-shell").unwrap(),
            DeleteOutcome::RemovedUserCopy
        );
        assert!(effective_doc(&shipped, &user, "niello-shell").unwrap().is_some());
    }

    #[test]
    fn rename_forks_and_removes_his_old_copy() {
        let (_d, shipped, user) = dirs();
        write_profile(&shipped, "niello-shell");
        write_profile(&user, "mine");
        rename_profile(&shipped, &user, "mine", "renamed").unwrap();
        assert!(user.join("renamed.yaml").exists());
        assert!(!user.join("mine.yaml").exists());
        // Renaming a shipped-only profile forks it; the
        // factory original stays.
        rename_profile(&shipped, &user, "niello-shell", "shell-two").unwrap();
        assert!(user.join("shell-two.yaml").exists());
        assert!(shipped.join("niello-shell.yaml").exists());
        assert!(!user.join("niello-shell.yaml").exists());
    }

    #[test]
    fn internal_and_invalid_names_are_refused() {
        let (_d, shipped, user) = dirs();
        assert!(create_blank(&user, "niello-osk").is_err());
        assert!(delete_profile(&user, "niello-capture").is_err());
        assert!(create_blank(&user, "Bad Name").is_err());
        assert!(create_blank(&user, "../escape").is_err());
        assert!(valid_profile_name("niello-shell"));
        assert!(valid_profile_name("spotify-2"));
        assert!(!valid_profile_name(""));
        assert!(!valid_profile_name("-leading-dash"));
        let _ = shipped;
    }
}
