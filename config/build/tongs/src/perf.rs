//! Global performance overlay + FPS limit (audit rows 9/10).
//!
//! Two mechanisms, two different reaches — kept honest here
//! and in the panel labels:
//! - MangoHud config: read by every title that runs with the
//!   MangoHud Vulkan layer enabled (Flatpak titles using the
//!   org.freedesktop.Platform.VulkanLayer.MangoHud runtime
//!   extension — Steam/Heroic/Lutris Flatpak games). The
//!   `fps_limit` in the config caps those titles, and the
//!   overlay level controls what MangoHud draws. Titles run
//!   without the layer never see it.
//! - `tongs launch` gamescope wrapper: the FPS limit is also
//!   passed as gamescope's `-r`/`--framerate-limit` when a
//!   title is launched through the wrapper with a gamescope
//!   preset, which caps that title regardless of MangoHud.
//!   Titles launched direct on niri without the wrapper and
//!   without MangoHud are reached by neither mechanism.
//!
//! MangoHud config locations: Flatpak apps are sandboxed, so
//! the host's ~/.config/MangoHud/MangoHud.conf is NOT what a
//! Steam Flatpak game reads — it reads
//! ~/.var/app/com.valvesoftware.Steam/.config/MangoHud/
//! MangoHud.conf. `mangohud_config_paths` therefore writes the
//! host path (non-Flatpak MangoHud users) plus every Flatpak
//! sandbox that already has a MangoHud config dir, plus the
//! known gaming launchers' sandboxes when the app is
//! installed.

use crate::profile::{OverlayLevel, PerfSettings};
use std::path::PathBuf;

/// Render the MangoHud.conf body for these settings. Keys are
/// the documented MangoHud config parameters; boolean stats
/// are written explicitly so switching levels cannot leave a
/// stale stat enabled from a previous level's file (this file
/// is Tongs-owned — see the header line it carries).
pub fn mangohud_conf(perf: &PerfSettings) -> String {
    let level = perf.overlay.unwrap_or(OverlayLevel::Off);
    let fps_limit = perf.fps_limit.unwrap_or(0);
    let mut s = String::new();
    s.push_str("# Written by Tongs (tongs perf set). Manual edits are overwritten.\n");
    s.push_str(&format!("fps_limit={fps_limit}\n"));
    s.push_str("toggle_hud=Shift_R+F12\n");
    s.push_str("toggle_fps_limit=Shift_L+F1\n");
    match level {
        OverlayLevel::Off => {
            // no_display starts MangoHud hidden; the toggle
            // key above can still raise it in-game.
            s.push_str("no_display=1\n");
        }
        OverlayLevel::Fps => {
            s.push_str("fps=1\n");
            s.push_str("frametime=1\n");
            s.push_str("frame_timing=0\n");
            s.push_str("cpu_stats=0\n");
            s.push_str("gpu_stats=0\n");
            s.push_str("vram=0\n");
            s.push_str("ram=0\n");
            s.push_str("battery=0\n");
        }
        OverlayLevel::Full => {
            s.push_str("fps=1\n");
            s.push_str("frametime=1\n");
            s.push_str("frame_timing=1\n");
            s.push_str("cpu_stats=1\n");
            s.push_str("gpu_stats=1\n");
            s.push_str("cpu_temp=1\n");
            s.push_str("gpu_temp=1\n");
            s.push_str("vram=1\n");
            s.push_str("ram=1\n");
            s.push_str("battery=1\n");
            s.push_str("throttling_status=1\n");
        }
    }
    s
}

/// Flatpak app ids whose sandboxes get a MangoHud config when
/// the app is installed, even if no config dir exists yet.
pub const KNOWN_GAMING_FLATPAKS: [&str; 3] = [
    "com.valvesoftware.Steam",
    "com.heroicgameslauncher.hgl",
    "net.lutris.Lutris",
];

/// Every MangoHud.conf path these settings should be written
/// to under `home`: the host config, plus each Flatpak
/// sandbox that either already has a MangoHud config dir or
/// belongs to a known gaming launcher that is installed.
pub fn mangohud_config_paths(home: &std::path::Path) -> Vec<PathBuf> {
    let mut out = vec![home.join(".config/MangoHud/MangoHud.conf")];
    let apps_dir = home.join(".var/app");
    if let Ok(entries) = std::fs::read_dir(&apps_dir) {
        for e in entries.flatten() {
            let app_dir = e.path();
            let conf = app_dir.join(".config/MangoHud/MangoHud.conf");
            let app_id = e.file_name().to_string_lossy().into_owned();
            if conf.parent().map(|p| p.exists()).unwrap_or(false)
                || KNOWN_GAMING_FLATPAKS.contains(&app_id.as_str())
            {
                out.push(conf);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Write the rendered config to every path; returns the
/// paths written. Creates config dirs as needed.
pub fn write_mangohud_configs(home: &std::path::Path, perf: &PerfSettings) -> std::io::Result<Vec<PathBuf>> {
    let body = mangohud_conf(perf);
    let paths = mangohud_config_paths(home);
    for p in &paths {
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(p, &body)?;
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::PerfSettings;

    #[test]
    fn conf_levels_and_limit() {
        let off = mangohud_conf(&PerfSettings { overlay: Some(OverlayLevel::Off), fps_limit: Some(40) });
        assert!(off.contains("no_display=1"));
        assert!(off.contains("fps_limit=40"));
        let fps = mangohud_conf(&PerfSettings { overlay: Some(OverlayLevel::Fps), fps_limit: None });
        assert!(fps.contains("fps_limit=0"));
        assert!(fps.contains("cpu_stats=0"));
        assert!(!fps.contains("no_display"));
        let full = mangohud_conf(&PerfSettings { overlay: Some(OverlayLevel::Full), fps_limit: Some(60) });
        assert!(full.contains("cpu_stats=1"));
        assert!(full.contains("gpu_temp=1"));
        assert!(full.contains("fps_limit=60"));
    }

    #[test]
    fn paths_cover_host_and_flatpak_sandboxes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        // Steam installed, no MangoHud dir yet: known launcher -> included.
        std::fs::create_dir_all(home.join(".var/app/com.valvesoftware.Steam/.config")).unwrap();
        // Random flatpak with an existing MangoHud dir: included.
        std::fs::create_dir_all(home.join(".var/app/org.example.Game/.config/MangoHud")).unwrap();
        // Random flatpak without one: excluded.
        std::fs::create_dir_all(home.join(".var/app/org.example.Other/.config")).unwrap();
        let paths = mangohud_config_paths(home);
        assert!(paths.iter().any(|p| p.ends_with(".config/MangoHud/MangoHud.conf") && p.starts_with(home.join(".config"))));
        assert!(paths.iter().any(|p| p.to_string_lossy().contains("com.valvesoftware.Steam")));
        assert!(paths.iter().any(|p| p.to_string_lossy().contains("org.example.Game")));
        assert!(!paths.iter().any(|p| p.to_string_lossy().contains("org.example.Other")));
    }
}
