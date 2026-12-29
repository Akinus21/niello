//! `tongs launch` nested-gamescope wrapper (spec Section 10.3).
//!
//! Default: games run directly on niri. A game gets a nested
//! gamescope only for render scaling, a hard frame cap, or a fixed
//! virtual display. The wrapper builds the gamescope argument vector;
//! per-game policy comes from the override table (Section 6.8).

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct GamescopePreset {
    pub enabled: bool,
    /// Render size (internal resolution the game renders at).
    pub render_w: u32,
    pub render_h: u32,
    /// Output size (the panel or docked display).
    pub output_w: u32,
    pub output_h: u32,
    /// Frame cap, Hz. 0 means uncapped.
    pub frame_cap: u32,
    /// Scaler: "fsr", "integer", "linear", "nis".
    pub scaler: String,
    pub adaptive_sync: bool,
    /// Pass --force-windows-fullscreen (force-gamescope preset).
    pub force_fullscreen: bool,
}

impl Default for GamescopePreset {
    fn default() -> Self {
        GamescopePreset {
            enabled: false,
            render_w: 1280,
            render_h: 720,
            output_w: 1920,
            output_h: 1080,
            frame_cap: 0,
            scaler: "fsr".to_string(),
            adaptive_sync: true,
            force_fullscreen: false,
        }
    }
}

impl GamescopePreset {
    /// The battery preset from spec 9.3/10.3: render 720p, output
    /// 1080p, FSR upscale, 40 Hz cap for titles that cannot hold 60.
    pub fn battery() -> Self {
        GamescopePreset {
            enabled: true,
            frame_cap: 40,
            ..Default::default()
        }
    }

    /// The quality preset: the wrapper's default gamescope
    /// geometry (720p render, 1080p output, FSR upscale — the
    /// preset `tongs launch --gamescope` has always used), no
    /// frame cap of its own (a global FPS limit, when set,
    /// supplies the cap).
    pub fn quality() -> Self {
        GamescopePreset {
            enabled: true,
            ..Default::default()
        }
    }

    /// Force-gamescope: nested gamescope with the default
    /// geometry plus --force-windows-fullscreen, for titles
    /// that misbehave with niri's window management (spec
    /// 10.3 item 3, the fixed-virtual-display case).
    pub fn force_gamescope() -> Self {
        GamescopePreset {
            enabled: true,
            force_fullscreen: true,
            ..Default::default()
        }
    }

    /// Build the full command line: gamescope args, then the game
    /// command after `--`. Returns the game command unchanged when
    /// the preset is disabled.
    pub fn wrap(&self, command: &[String]) -> Vec<String> {
        if !self.enabled || command.is_empty() {
            return command.to_vec();
        }
        let mut out: Vec<String> = vec![
            "gamescope".to_string(),
            "--backend".to_string(),
            "wayland".to_string(),
            "-W".to_string(),
            self.output_w.to_string(),
            "-H".to_string(),
            self.output_h.to_string(),
            "-w".to_string(),
            self.render_w.to_string(),
            "-h".to_string(),
            self.render_h.to_string(),
            "-F".to_string(),
            self.scaler.clone(),
        ];
        if self.frame_cap > 0 {
            out.push("-r".to_string());
            out.push(self.frame_cap.to_string());
            out.push("--framerate-limit".to_string());
            out.push(self.frame_cap.to_string());
        }
        if self.adaptive_sync {
            out.push("--adaptive-sync".to_string());
        }
        if self.force_fullscreen {
            out.push("--force-windows-fullscreen".to_string());
        }
        out.push("--expose-wayland".to_string());
        out.push("--force-grab-cursor".to_string());
        out.push("--".to_string());
        out.extend(command.iter().cloned());
        out
    }
}

/// Apply a per-game fix's launch options to a command
/// (audit row 4). Steam launch-options syntax: the string is
/// split shell-style; when a `%command%` token is present the
/// game command replaces it, otherwise the tokens are placed
/// before the command (the wrapper form, e.g. "gamemoderun").
/// Environment embedded in the options (leading KEY=VALUE
/// tokens before %command%) stays in the token stream, where
/// `env`-style wrappers and Steam both honour it; the separate
/// `env` field is applied as real process environment by the
/// caller. An unparseable string leaves the command unchanged
/// rather than breaking the launch.
pub fn apply_launch_options(command: &[String], launch_options: Option<&str>) -> Vec<String> {
    let Some(opts) = launch_options else {
        return command.to_vec();
    };
    let Some(tokens) = shlex::split(opts) else {
        return command.to_vec();
    };
    if tokens.is_empty() {
        return command.to_vec();
    }
    if let Some(pos) = tokens.iter().position(|t| t == "%command%") {
        let mut out: Vec<String> = tokens[..pos].to_vec();
        out.extend(command.iter().cloned());
        out.extend(tokens[pos + 1..].iter().cloned());
        out
    } else {
        let mut out = tokens;
        out.extend(command.iter().cloned());
        out
    }
}

/// Parse a per-game fix's `env` field: space-separated
/// KEY=VALUE pairs. Pairs without '=' or with an empty key
/// are dropped (a typo must not break the launch).
pub fn parse_env(env: Option<&str>) -> Vec<(String, String)> {
    let Some(env) = env else { return Vec::new() };
    let Some(tokens) = shlex::split(env) else {
        return Vec::new();
    };
    tokens
        .iter()
        .filter_map(|t| {
            let (k, v) = t.split_once('=')?;
            if k.is_empty() {
                None
            } else {
                Some((k.to_string(), v.to_string()))
            }
        })
        .collect()
}

/// Resolve the preset for one launch (spec 10.3, audit
/// row 6). Explicit CLI flags win over the per-game table;
/// in the table, `launch_preset` wins over the legacy
/// `gamescope` bool. A global FPS limit (audit row 10), when
/// set, replaces the preset's own frame cap on wrapped
/// launches — it is the user's current cap, the preset cap
/// is a default.
pub fn preset_for(
    ov: Option<&crate::profile::AppOverride>,
    battery_flag: bool,
    gamescope_flag: bool,
    global_fps_limit: u32,
) -> GamescopePreset {
    let mut p = if battery_flag {
        GamescopePreset::battery()
    } else if gamescope_flag {
        GamescopePreset::quality()
    } else {
        match ov {
            Some(o) => match o.launch_preset.as_deref() {
                Some("battery") => GamescopePreset::battery(),
                Some("quality") => GamescopePreset::quality(),
                Some("force-gamescope") => GamescopePreset::force_gamescope(),
                Some("none") => GamescopePreset::default(),
                Some(_) => GamescopePreset::default(),
                None => {
                    if o.gamescope == Some(true) {
                        GamescopePreset::force_gamescope()
                    } else {
                        GamescopePreset::default()
                    }
                }
            },
            None => GamescopePreset::default(),
        }
    };
    if p.enabled && global_fps_limit > 0 {
        p.frame_cap = global_fps_limit;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd() -> Vec<String> {
        vec!["steam".to_string(), "-applaunch".to_string(), "1245620".to_string()]
    }

    #[test]
    fn disabled_preset_passes_command_through() {
        let p = GamescopePreset::default();
        assert_eq!(p.wrap(&cmd()), cmd());
    }

    #[test]
    fn battery_preset_builds_nested_wayland_gamescope() {
        let p = GamescopePreset::battery();
        let out = p.wrap(&cmd());
        assert_eq!(out[0], "gamescope");
        assert!(out.windows(2).any(|w| w == ["--backend", "wayland"]));
        assert!(out.windows(2).any(|w| w == ["-W", "1920"]));
        assert!(out.windows(2).any(|w| w == ["-w", "1280"]));
        assert!(out.windows(2).any(|w| w == ["-r", "40"]));
        assert!(out.windows(2).any(|w| w == ["-F", "fsr"]));
        let sep = out.iter().position(|a| a == "--").unwrap();
        assert_eq!(&out[sep + 1..], cmd().as_slice());
    }

    #[test]
    fn preset_resolution_table_flags_and_global_cap() {
        use crate::profile::AppOverride;
        let mut ov = AppOverride::default();
        ov.launch_preset = Some("battery".into());
        let p = preset_for(Some(&ov), false, false, 0);
        assert!(p.enabled && p.frame_cap == 40);
        // Global FPS limit replaces the preset cap on wrapped launches.
        let p = preset_for(Some(&ov), false, false, 60);
        assert_eq!(p.frame_cap, 60);
        // Explicit flag wins over the table.
        let p = preset_for(Some(&ov), false, true, 0);
        assert!(p.enabled && p.frame_cap == 0 && !p.force_fullscreen);
        // Explicit none in the table beats a legacy gamescope=true.
        ov.launch_preset = Some("none".into());
        ov.gamescope = Some(true);
        assert!(!preset_for(Some(&ov), false, false, 0).enabled);
        // Legacy bool alone forces gamescope.
        ov.launch_preset = None;
        let p = preset_for(Some(&ov), false, false, 0);
        assert!(p.enabled && p.force_fullscreen);
        // force-gamescope preset carries the fullscreen flag.
        ov.launch_preset = Some("force-gamescope".into());
        ov.gamescope = None;
        let out = preset_for(Some(&ov), false, false, 0).wrap(&cmd());
        assert!(out.iter().any(|a| a == "--force-windows-fullscreen"));
    }

    #[test]
    #[test]
    fn fix_launch_options_and_env() {
        // Wrapper form: tokens go before the command.
        let out = apply_launch_options(&cmd(), Some("gamemoderun"));
        assert_eq!(out[0], "gamemoderun");
        assert_eq!(&out[1..], cmd().as_slice());
        // %command% form: command replaces the token, suffix kept.
        let out = apply_launch_options(&cmd(), Some("PROTON_LOG=1 %command% -dx11"));
        assert_eq!(out, vec!["PROTON_LOG=1", "steam", "-applaunch", "1245620", "-dx11"]);
        // Absent / unparseable options leave the command alone.
        assert_eq!(apply_launch_options(&cmd(), None), cmd());
        assert_eq!(apply_launch_options(&cmd(), Some("'unterminated")), cmd());
        // Env parsing keeps only KEY=VALUE pairs.
        assert_eq!(parse_env(Some("DXVK_HUD=fps BAD VKD3D_CONFIG=dxr")),
            vec![("DXVK_HUD".to_string(), "fps".to_string()), ("VKD3D_CONFIG".to_string(), "dxr".to_string())]);
        assert!(parse_env(None).is_empty());
    }

    fn empty_command_is_unchanged() {
        let p = GamescopePreset::battery();
        assert!(p.wrap(&[]).is_empty());
    }
}
