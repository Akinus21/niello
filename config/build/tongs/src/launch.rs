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
        out.push("--expose-wayland".to_string());
        out.push("--force-grab-cursor".to_string());
        out.push("--".to_string());
        out.extend(command.iter().cloned());
        out
    }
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
    fn empty_command_is_unchanged() {
        let p = GamescopePreset::battery();
        assert!(p.wrap(&[]).is_empty());
    }
}
