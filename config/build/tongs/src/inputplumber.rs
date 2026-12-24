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
//!
//! Interface shape verified on device against InputPlumber 0.86.1
//! (ROG Ally, Dec 22, 2026): the Manager has NO GetCompositeDevices
//! method; composite devices are listed in the GamepadOrder property.
//! The CompositeDevice has NO SetInterceptMode method; InterceptMode
//! is a writable u32 property (NONE=0, PASS=1, ALL=2, GAMEPAD_ONLY=3).
//! LoadProfilePath(s) exists as a method, as originally assumed.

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

    /// Value of the CompositeDevice InterceptMode D-Bus property
    /// (u32) in InputPlumber 0.86.1.
    pub fn as_u32(&self) -> u32 {
        match self {
            InterceptMode::None => 0,
            InterceptMode::Pass => 1,
            InterceptMode::All => 2,
            InterceptMode::GamepadOnly => 3,
        }
    }
}

/// Parse composite device paths out of `busctl tree` output. Tree
/// lines end with the object path as the final whitespace-separated
/// token; only direct CompositeDevice<N> children of the service
/// root count (target/source device paths live elsewhere in the
/// tree and must not match).
pub fn parse_tree_device_paths(tree_output: &str) -> Vec<String> {
    const PREFIX: &str = "/org/shadowblip/InputPlumber/CompositeDevice";
    let mut out: Vec<String> = Vec::new();
    for line in tree_output.lines() {
        for token in line.split_whitespace() {
            if let Some(rest) = token.strip_prefix(PREFIX) {
                if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                    let path = token.to_string();
                    if !out.contains(&path) {
                        out.push(path);
                    }
                }
            }
        }
    }
    out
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

/// Parse a busctl get-property reply for a u32 property
/// (shape: `u 2`).
pub fn parse_intercept_reply(reply: &str) -> Option<u32> {
    let mut parts = reply.split_whitespace();
    if parts.next()? != "u" {
        return None;
    }
    parts.next()?.parse().ok()
}

/// Parse a busctl get-property reply for a string property
/// (shape: `s "niello-shell"`).
pub fn parse_profile_reply(reply: &str) -> Option<String> {
    let rest = reply.trim().strip_prefix("s ")?;
    Some(rest.trim().trim_matches('"').to_string())
}

/// Has a device drifted from the desired intercept mode + profile?
/// Unknown state (a property that could not be read) counts as
/// drift: re-applying is idempotent, and a device that just appeared
/// starts at InputPlumber's defaults (NONE + "Default"), which is
/// exactly the dead-pad state this guards against.
///
/// One exception: in GAME mode InputPlumber itself moves
/// PASS -> ALL when the Guide-class button fires (the reclaim).
/// ALL under a game-profile PASS desire is that transition in
/// progress, not drift; forcing PASS back would yank the pad out
/// from under the shell surface the reclaim is opening. The state
/// machine's next apply resolves the mode properly.
///
/// The tolerance is scoped to the game profile on purpose: since
/// the shell-mode correction, shell desire is also PASS, but ALL
/// under the SHELL profile is a stuck, dead state (in ALL the
/// shell profile's keyboard/mouse translations are discarded) that
/// nothing transitions out of on its own. That is drift, and the
/// reconciler must repair it.
pub fn is_drift(
    cur_intercept: Option<u32>,
    cur_profile: Option<&str>,
    want: InterceptMode,
    want_profile_name: &str,
) -> bool {
    if cur_profile != Some(want_profile_name) {
        return true;
    }
    match cur_intercept {
        None => true,
        Some(cur) => {
            cur != want.as_u32()
                && !(want == InterceptMode::Pass
                    && cur == InterceptMode::All.as_u32()
                    && want_profile_name == "niello-game")
        }
    }
}

/// Outcome of one device reconcile, for the daemon's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileOutcome {
    /// Device already matched the desired state; nothing was done.
    AlreadyOk,
    /// Desired state was applied; carries before/after read-backs
    /// and whether the read-back matches the desire.
    Applied {
        before_intercept: Option<u32>,
        before_profile: Option<String>,
        after_intercept: Option<u32>,
        after_profile: Option<String>,
        verified: bool,
    },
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
    /// There is no GetCompositeDevices method in 0.86.1.
    ///
    /// Enumeration must NOT use the Manager's GamepadOrder property:
    /// InputPlumber only lists a composite device there while it
    /// has a GAMEPAD target attached (the order exists to number
    /// players). The shell profile's targets are keyboard/mouse/
    /// dbus, so a device running the shell profile vanishes from
    /// GamepadOrder — Tongs went blind the moment its first apply
    /// succeeded and could never repair later drift (found
    /// Dec 23, 2026: the device sat at the wrong intercept while
    /// Tongs reported "no composite devices yet"). The D-Bus
    /// object tree always lists the CompositeDevice nodes, so
    /// parse `busctl tree`; GamepadOrder remains as a fallback.
    pub fn composite_devices(&self) -> anyhow::Result<Vec<String>> {
        let tree = self.busctl(&["tree", SERVICE])?;
        let paths = parse_tree_device_paths(&tree);
        if !paths.is_empty() {
            return Ok(paths);
        }
        let reply = self.busctl(&[
            "get-property",
            SERVICE,
            MANAGER_PATH,
            MANAGER_IFACE,
            "GamepadOrder",
        ])?;
        Ok(parse_device_paths(&reply))
    }

    /// Current InterceptMode of one composite device (None when the
    /// property cannot be read, e.g. the device vanished mid-poll).
    pub fn get_intercept_mode(&self, device_path: &str) -> Option<u32> {
        let reply = self
            .busctl(&[
                "get-property",
                SERVICE,
                device_path,
                DEVICE_IFACE,
                "InterceptMode",
            ])
            .ok()?;
        parse_intercept_reply(&reply)
    }

    /// Current profile NAME of one composite device (the property
    /// returns the profile's name, e.g. "niello-shell", not a path).
    pub fn get_profile_name(&self, device_path: &str) -> Option<String> {
        let reply = self
            .busctl(&[
                "get-property",
                SERVICE,
                device_path,
                DEVICE_IFACE,
                "ProfileName",
            ])
            .ok()?;
        parse_profile_reply(&reply)
    }

    /// Load a profile and set the intercept mode on ONE device.
    pub fn apply_to_device(
        &self,
        device_path: &str,
        intercept: InterceptMode,
        profile_path: &str,
    ) -> anyhow::Result<()> {
        self.load_profile(device_path, profile_path)?;
        self.set_intercept_mode(device_path, intercept)?;
        Ok(())
    }

    /// Reconcile ONE device against the desired state: read its
    /// current intercept mode and profile, and only when they have
    /// drifted (or cannot be read) apply the desired profile +
    /// intercept and read the result back. Returns what was found
    /// and done so the caller can log it; the daemon's reconciler is
    /// the caller, and its log is the record that was missing when
    /// this failure hid for a day.
    pub fn reconcile_device(
        &self,
        device_path: &str,
        want: InterceptMode,
        want_profile_path: &str,
        want_profile_name: &str,
    ) -> anyhow::Result<ReconcileOutcome> {
        let cur_intercept = self.get_intercept_mode(device_path);
        let cur_profile = self.get_profile_name(device_path);
        if !is_drift(
            cur_intercept,
            cur_profile.as_deref(),
            want,
            want_profile_name,
        ) {
            return Ok(ReconcileOutcome::AlreadyOk);
        }
        self.apply_to_device(device_path, want, want_profile_path)?;
        let after_intercept = self.get_intercept_mode(device_path);
        let after_profile = self.get_profile_name(device_path);
        let verified = after_intercept == Some(want.as_u32())
            && after_profile.as_deref() == Some(want_profile_name);
        Ok(ReconcileOutcome::Applied {
            before_intercept: cur_intercept,
            before_profile: cur_profile,
            after_intercept,
            after_profile,
            verified,
        })
    }

    /// InterceptMode is a writable u32 property on the
    /// CompositeDevice in 0.86.1; there is no SetInterceptMode method.
    pub fn set_intercept_mode(&self, device_path: &str, mode: InterceptMode) -> anyhow::Result<()> {
        self.busctl(&[
            "set-property",
            SERVICE,
            device_path,
            DEVICE_IFACE,
            "InterceptMode",
            "u",
            &mode.as_u32().to_string(),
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
        // Shape of `busctl get-property ... GamepadOrder` on 0.86.1.
        let reply = "as 2 \"/org/shadowblip/InputPlumber/CompositeDevice0\" \"/org/shadowblip/InputPlumber/CompositeDevice1\"";
        let paths = parse_device_paths(reply);
        assert_eq!(paths.len(), 2);
        assert!(paths[0].ends_with("CompositeDevice0"));
    }

    #[test]
    fn parses_device_paths_from_busctl_tree() {
        // Shape of `busctl tree org.shadowblip.InputPlumber` on
        // 0.86.1: only the CompositeDevice<N> roots count; the
        // Manager and devices/ subtree must not match.
        let tree = "\
`- /org/shadowblip/InputPlumber
  |- /org/shadowblip/InputPlumber/CompositeDevice0
  |- /org/shadowblip/InputPlumber/Manager
  `- /org/shadowblip/InputPlumber/devices
    |- /org/shadowblip/InputPlumber/devices/source/event3
    `- /org/shadowblip/InputPlumber/devices/target/keyboard0
";
        let paths = parse_tree_device_paths(tree);
        assert_eq!(
            paths,
            vec!["/org/shadowblip/InputPlumber/CompositeDevice0".to_string()]
        );
        assert!(parse_tree_device_paths("").is_empty());
    }

    #[test]
    fn intercept_mode_property_values() {
        assert_eq!(InterceptMode::None.as_u32(), 0);
        assert_eq!(InterceptMode::Pass.as_u32(), 1);
        assert_eq!(InterceptMode::All.as_u32(), 2);
        assert_eq!(InterceptMode::GamepadOnly.as_u32(), 3);
    }

    #[test]
    fn dry_run_apply_mode_reports_zero_devices() {
        let ip = InputPlumber { dry_run: true };
        // In dry-run the device list call returns an empty reply, so
        // zero devices are configured and nothing is executed.
        assert_eq!(ip.apply_mode(InterceptMode::All, "/tmp/p.yaml").unwrap(), 0);
    }

    #[test]
    fn parses_intercept_and_profile_replies() {
        assert_eq!(parse_intercept_reply("u 2"), Some(2));
        assert_eq!(parse_intercept_reply("u 0"), Some(0));
        assert_eq!(parse_intercept_reply("s \"x\""), None);
        assert_eq!(parse_intercept_reply(""), None);
        assert_eq!(
            parse_profile_reply("s \"niello-shell\""),
            Some("niello-shell".to_string())
        );
        assert_eq!(parse_profile_reply("u 2"), None);
        assert_eq!(parse_profile_reply(""), None);
    }

    #[test]
    fn drift_when_state_unknown_or_mismatched() {
        // Unknown state counts as drift (a fresh device sits at
        // InputPlumber defaults: NONE + "Default").
        assert!(is_drift(None, None, InterceptMode::All, "niello-shell"));
        assert!(is_drift(
            Some(0),
            Some("Default"),
            InterceptMode::All,
            "niello-shell"
        ));
        // Intercept matches but profile does not.
        assert!(is_drift(
            Some(2),
            Some("Default"),
            InterceptMode::All,
            "niello-shell"
        ));
        // Profile matches but intercept does not.
        assert!(is_drift(
            Some(0),
            Some("niello-shell"),
            InterceptMode::All,
            "niello-shell"
        ));
    }

    #[test]
    fn no_drift_when_state_matches() {
        assert!(!is_drift(
            Some(1),
            Some("niello-shell"),
            InterceptMode::Pass,
            "niello-shell"
        ));
        assert!(!is_drift(
            Some(1),
            Some("niello-game"),
            InterceptMode::Pass,
            "niello-game"
        ));
    }

    #[test]
    fn pass_desire_tolerates_reclaim_all() {
        // InputPlumber moves PASS -> ALL itself on the Guide-class
        // button; that is the reclaim transition, not drift.
        assert!(!is_drift(
            Some(2),
            Some("niello-game"),
            InterceptMode::Pass,
            "niello-game"
        ));
        // But NONE under a PASS desire is a device that lost its
        // intercept entirely: drift.
        assert!(is_drift(
            Some(0),
            Some("niello-game"),
            InterceptMode::Pass,
            "niello-game"
        ));
    }

    #[test]
    fn shell_all_is_drift_not_reclaim() {
        // ALL under the shell profile is the stuck dead-pad state:
        // the shell profile's keyboard/mouse translations are
        // discarded in ALL and nothing transitions out of it.
        // Unlike the game-profile case, the reconciler must repair
        // it, so it counts as drift.
        assert!(is_drift(
            Some(2),
            Some("niello-shell"),
            InterceptMode::Pass,
            "niello-shell"
        ));
    }
}
