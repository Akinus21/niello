//! InputPlumber control (spec Sections 6.2, 6.4 item 1, 7.1).
//!
//! InputPlumber runs as a system service with a DBus API at
//! org.shadowblip.InputPlumber. Tongs is the only client the shipped
//! polkit config permits. The operations Tongs needs:
//!   - find the composite device for the handheld pad,
//!   - set its intercept mode (ALL / PASS / NONE / GAMEPAD_ONLY),
//!   - load a profile (niello-shell / niello-game).
//!
//! Intercept semantics (upstream docs): NONE passes everything, PASS
//! intercepts only the Guide-class button and auto-switches to ALL
//! when it fires (the reclaim), ALL intercepts everything to DBus,
//! GAMEPAD_ONLY intercepts only gamepad inputs.
//!
//! The DBus calls are made with busctl so the exact interface can be
//! re-verified on device in M1/M3 without a recompile; the parsing
//! and argument construction are pure and unit-tested here.

use std::process::Command;

pub const SERVICE: &str = "org.shadowblip.InputPlumber";
pub const MANAGER_PATH: &str = "/org/shadowblip/InputPlumber/Manager";
pub const MANAGER_IFACE: &str = "org.shadowblip.InputManager";
pub const DEVICE_IFACE: &str = "org.shadowblip.Input.CompositeDevice";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterceptMode {
    None,
    Pass,
    All,
    GamepadOnly,
}

impl InterceptMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            InterceptMode::None => "NONE",
            InterceptMode::Pass => "PASS",
            InterceptMode::All => "ALL",
            InterceptMode::GamepadOnly => "GAMEPAD_ONLY",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "NONE" => Some(Self::None),
            "PASS" => Some(Self::Pass),
            "ALL" => Some(Self::All),
            "GAMEPAD_ONLY" => Some(Self::GamepadOnly),
            _ => None,
        }
    }
}

/// Parse the object paths out of a busctl reply listing composite
/// devices. Reply lines contain quoted object paths; anything under
/// the CompositeDevice namespace is a device.
pub fn parse_device_paths(busctl_output: &str) -> Vec<String> {
    let mut out = Vec::new();
    for token in busctl_output.split(|c: char| c == '"' || c.is_whitespace()) {
        if token.starts_with("/org/shadowblip/InputPlumber/CompositeDevice") {
            out.push(token.to_string());
        }
    }
    out.sort();
    out.dedup();
    out
}

pub struct InputPlumber {
    pub dry_run: bool,
}

impl Default for InputPlumber {
    fn default() -> Self {
        Self::new()
    }
}

impl InputPlumber {
    pub fn new() -> Self {
        InputPlumber { dry_run: false }
    }

    fn busctl(&self, args: &[&str]) -> anyhow::Result<String> {
        if self.dry_run {
            return Ok(String::new());
        }
        let out = Command::new("busctl").arg("--system").args(args).output()?;
        if !out.status.success() {
            anyhow::bail!(
                "busctl {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    /// Object paths of all composite devices InputPlumber manages.
    pub fn composite_devices(&self) -> anyhow::Result<Vec<String>> {
        let reply = self.busctl(&[
            "call",
            SERVICE,
            MANAGER_PATH,
            MANAGER_IFACE,
            "GetCompositeDevices",
        ])?;
        Ok(parse_device_paths(&reply))
    }

    pub fn set_intercept_mode(&self, device_path: &str, mode: InterceptMode) -> anyhow::Result<()> {
        self.busctl(&[
            "call",
            SERVICE,
            device_path,
            DEVICE_IFACE,
            "SetInterceptMode",
            "s",
            mode.as_str(),
        ])?;
        Ok(())
    }

    pub fn load_profile(&self, device_path: &str, profile_path: &str) -> anyhow::Result<()> {
        self.busctl(&[
            "call",
            SERVICE,
            device_path,
            DEVICE_IFACE,
            "LoadProfilePath",
            "s",
            profile_path,
        ])?;
        Ok(())
    }

    /// Apply a full mode transition to every composite device: the
    /// pad is one composite device on the Ally, but other handhelds
    /// may present more than one (spec Q2 portability).
    pub fn apply_mode(
        &self,
        intercept: InterceptMode,
        profile_path: &str,
    ) -> anyhow::Result<usize> {
        let devices = self.composite_devices()?;
        for d in &devices {
            self.load_profile(d, profile_path)?;
            self.set_intercept_mode(d, intercept)?;
        }
        Ok(devices.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intercept_mode_roundtrip() {
        for m in [
            InterceptMode::None,
            InterceptMode::Pass,
            InterceptMode::All,
            InterceptMode::GamepadOnly,
        ] {
            assert_eq!(InterceptMode::parse(m.as_str()), Some(m));
        }
        assert_eq!(InterceptMode::parse("BOGUS"), None);
    }

    #[test]
    fn parses_device_paths_from_busctl_reply() {
        let reply = "ao 2 \"/org/shadowblip/InputPlumber/CompositeDevice0\" \"/org/shadowblip/InputPlumber/CompositeDevice1\"";
        let paths = parse_device_paths(reply);
        assert_eq!(paths.len(), 2);
        assert!(paths[0].ends_with("CompositeDevice0"));
    }

    #[test]
    fn dry_run_apply_mode_reports_zero_devices() {
        let ip = InputPlumber { dry_run: true };
        // In dry-run the device list call returns an empty reply, so
        // zero devices are configured and nothing is executed.
        assert_eq!(ip.apply_mode(InterceptMode::All, "/tmp/p.yaml").unwrap(), 0);
    }
}
