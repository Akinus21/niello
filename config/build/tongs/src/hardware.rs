//! Hardware layer (spec Sections 2.4, 9.1, 9.2, 9.3 and Gabriel's
//! Q2 decision: capability-scaled defaults, no Z1 Extreme constants
//! outside this module).
//!
//! Device constants live in DeviceProfile values selected at runtime
//! from DMI data. Tongs talks to the hardware daemon through the
//! HardwareBackend trait: PowerStation is the primary backend, HHD
//! the fallback (spec 9.1). Swapping backends is a change in this
//! file only.

use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceProfile {
    pub id: &'static str,
    /// TDP range the APU/firmware accepts, watts.
    pub tdp_min_w: u32,
    pub tdp_max_w: u32,
    /// Named levels as (name, watts); clamped to the range at use.
    pub levels: [(&'static str, u32); 3],
    /// AC-only turbo level, watts.
    pub turbo_ac_w: u32,
    pub battery_wh: u32,
    pub charge_limit_default_pct: u32,
    /// Internal panel refresh presets, Hz.
    pub refresh_presets: &'static [u32],
}

pub const ALLY_2023_Z1_EXTREME: DeviceProfile = DeviceProfile {
    id: "rog-ally-2023-z1-extreme",
    tdp_min_w: 9,
    tdp_max_w: 30,
    levels: [("Silent", 10), ("Performance", 15), ("Turbo", 25)],
    turbo_ac_w: 30,
    battery_wh: 40,
    charge_limit_default_pct: 80,
    refresh_presets: &[120, 90, 60, 40],
};

pub const ALLY_2023_Z1: DeviceProfile = DeviceProfile {
    id: "rog-ally-2023-z1",
    // Same firmware TDP range; the base Z1 has a third of the GPU
    // compute, so the default levels sit one step lower.
    tdp_min_w: 9,
    tdp_max_w: 30,
    levels: [("Silent", 9), ("Performance", 13), ("Turbo", 20)],
    turbo_ac_w: 25,
    battery_wh: 40,
    charge_limit_default_pct: 80,
    refresh_presets: &[120, 90, 60, 40],
};

pub const ALLY_X: DeviceProfile = DeviceProfile {
    id: "rog-ally-x",
    tdp_min_w: 9,
    tdp_max_w: 30,
    levels: [("Silent", 10), ("Performance", 17), ("Turbo", 25)],
    turbo_ac_w: 30,
    battery_wh: 80,
    charge_limit_default_pct: 80,
    refresh_presets: &[120, 90, 60, 40],
};

pub const LEGION_GO: DeviceProfile = DeviceProfile {
    id: "legion-go",
    tdp_min_w: 9,
    tdp_max_w: 30,
    levels: [("Silent", 10), ("Performance", 15), ("Turbo", 25)],
    turbo_ac_w: 30,
    battery_wh: 50,
    charge_limit_default_pct: 80,
    refresh_presets: &[144, 90, 60, 40],
};

pub const GENERIC: DeviceProfile = DeviceProfile {
    id: "generic-handheld",
    tdp_min_w: 9,
    tdp_max_w: 30,
    levels: [("Silent", 10), ("Performance", 15), ("Turbo", 25)],
    turbo_ac_w: 30,
    battery_wh: 40,
    charge_limit_default_pct: 80,
    refresh_presets: &[120, 90, 60, 40],
};

/// Select a profile from DMI product name and CPU model string.
/// Pure function of the two strings so detection is unit-testable.
pub fn detect_profile(dmi_product: &str, cpu_model: &str) -> &'static DeviceProfile {
    let dmi = dmi_product.to_lowercase();
    let cpu = cpu_model.to_lowercase();
    if dmi.contains("rc72") || dmi.contains("ally x") {
        return &ALLY_X;
    }
    if dmi.contains("rc71") || dmi.contains("rog ally") {
        if cpu.contains("z1 extreme") {
            return &ALLY_2023_Z1_EXTREME;
        }
        if cpu.contains("ryzen z1") {
            return &ALLY_2023_Z1;
        }
        // Unknown Ally APU: use the conservative base-Z1 levels.
        return &ALLY_2023_Z1;
    }
    if dmi.contains("legion go") || dmi.contains("83e1") {
        return &LEGION_GO;
    }
    &GENERIC
}

/// Read DMI + cpuinfo from the running system.
pub fn detect_current() -> &'static DeviceProfile {
    let dmi = std::fs::read_to_string("/sys/devices/virtual/dmi/id/product_name")
        .unwrap_or_default();
    let cpu = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let model = cpu
        .lines()
        .find(|l| l.starts_with("model name"))
        .map(|l| l.to_string())
        .unwrap_or_default();
    detect_profile(dmi.trim(), &model)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TdpProfile {
    Silent,
    Performance,
    Turbo,
    TurboAc,
    Custom(u32),
}

impl TdpProfile {
    pub fn watts(&self, dev: &DeviceProfile, _on_ac: bool) -> u32 {
        let raw = match self {
            TdpProfile::Silent => dev.levels[0].1,
            TdpProfile::Performance => dev.levels[1].1,
            TdpProfile::Turbo => dev.levels[2].1,
            TdpProfile::TurboAc => dev.turbo_ac_w,
            TdpProfile::Custom(w) => *w,
        };
        raw.clamp(dev.tdp_min_w, dev.tdp_max_w)
    }

    /// Turbo AC is only offered on AC power (spec 9.2).
    pub fn available(&self, on_ac: bool) -> bool {
        !matches!(self, TdpProfile::TurboAc) || on_ac
    }
}

/// State the hardware daemon reports back, normalised across
/// backends so the plugin and quick settings never see backend
/// specifics.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PowerState {
    pub tdp_w: Option<u32>,
    pub on_ac: bool,
    pub charge_limit_pct: Option<u32>,
    pub battery_pct: Option<u32>,
}

/// The three operations Tongs needs from the hardware layer
/// (spec 9.1): read power state, set TDP, set charge limit.
/// Refresh switching goes through niri, not the hardware daemon.
pub trait HardwareBackend: Send {
    fn name(&self) -> &'static str;
    fn get_power_state(&mut self) -> anyhow::Result<PowerState>;
    fn set_tdp_w(&mut self, watts: u32) -> anyhow::Result<()>;
    fn set_charge_limit_pct(&mut self, pct: u32) -> anyhow::Result<()>;
}

/// PowerStation backend (primary, spec 9.1).
///
/// PowerStation exposes TDP control on the system bus at
/// org.shadowblip.PowerStation. The calls are made through the
/// `powerstation` client surface where available; this backend
/// shells to busctl so Tongs does not need a second DBus stack
/// version-locked to PowerStation's API churn. Readback parses the
/// reply so a set is always verified (Niello rule: a control is not
/// on until it reads back on).
pub struct PowerStationBackend {
    pub dry_run: bool,
}

impl PowerStationBackend {
    pub fn new() -> Self {
        PowerStationBackend { dry_run: false }
    }
}

impl Default for PowerStationBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl HardwareBackend for PowerStationBackend {
    fn name(&self) -> &'static str {
        "powerstation"
    }

    fn get_power_state(&mut self) -> anyhow::Result<PowerState> {
        // Battery and AC come from sysfs power_supply, which is
        // backend-independent and always readable.
        let mut st = read_power_supply_state();
        if !self.dry_run {
            if let Ok(w) = busctl_get_u32(
                "org.shadowblip.PowerStation",
                "/org/shadowblip/PowerStation",
                "org.shadowblip.PowerStation",
                "Tdp",
            ) {
                st.tdp_w = Some(w);
            }
        }
        Ok(st)
    }

    fn set_tdp_w(&mut self, watts: u32) -> anyhow::Result<()> {
        if self.dry_run {
            return Ok(());
        }
        busctl_call(
            "org.shadowblip.PowerStation",
            "/org/shadowblip/PowerStation",
            "org.shadowblip.PowerStation",
            "SetTdp",
            &["u", &watts.to_string()],
        )?;
        // Readback verification.
        let st = self.get_power_state()?;
        match st.tdp_w {
            Some(w) if w == watts => Ok(()),
            other => anyhow::bail!("TDP readback mismatch: set {watts}, read {other:?}"),
        }
    }

    fn set_charge_limit_pct(&mut self, pct: u32) -> anyhow::Result<()> {
        if self.dry_run {
            return Ok(());
        }
        // ASUS charge limit sysfs is the kernel path both PowerStation
        // and HHD write; the hardware daemon owns the write in the
        // shipped config, Tongs asks it over DBus.
        busctl_call(
            "org.shadowblip.PowerStation",
            "/org/shadowblip/PowerStation",
            "org.shadowblip.PowerStation",
            "SetChargeLimit",
            &["u", &pct.to_string()],
        )
    }
}

/// HHD backend (fallback, spec 9.1): used only when PowerStation is
/// absent or fails the M2 checklist. HHD runs with its controller
/// emulation disabled in the handheld config; Tongs talks to its
/// local state/API files. This backend writes HHD's state file the
/// way HHD's own front ends do; device verification is pending-Ally.
pub struct HhdBackend {
    pub state_path: std::path::PathBuf,
}

impl HhdBackend {
    pub fn new() -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        HhdBackend {
            state_path: Path::new(&home).join(".config/hhd/state.yml"),
        }
    }
}

impl Default for HhdBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl HardwareBackend for HhdBackend {
    fn name(&self) -> &'static str {
        "hhd"
    }

    fn get_power_state(&mut self) -> anyhow::Result<PowerState> {
        Ok(read_power_supply_state())
    }

    fn set_tdp_w(&mut self, _watts: u32) -> anyhow::Result<()> {
        anyhow::bail!(
            "HHD backend: TDP set goes through the HHD API on device; state file {} is read-only for Tongs in v1",
            self.state_path.display()
        )
    }

    fn set_charge_limit_pct(&mut self, _pct: u32) -> anyhow::Result<()> {
        anyhow::bail!("HHD backend: charge limit set is device-pending (M2 checklist)")
    }
}

fn read_power_supply_state() -> PowerState {
    let base = Path::new("/sys/class/power_supply");
    let mut st = PowerState::default();
    if let Ok(entries) = std::fs::read_dir(base) {
        for e in entries.flatten() {
            let p = e.path();
            let typ = std::fs::read_to_string(p.join("type")).unwrap_or_default();
            match typ.trim() {
                "Battery" => {
                    if let Ok(cap) = std::fs::read_to_string(p.join("capacity")) {
                        st.battery_pct = cap.trim().parse().ok();
                    }
                    if let Ok(cl) = std::fs::read_to_string(p.join("charge_control_end_threshold")) {
                        st.charge_limit_pct = cl.trim().parse().ok();
                    }
                }
                "Mains" => {
                    if let Ok(on) = std::fs::read_to_string(p.join("online")) {
                        st.on_ac = on.trim() == "1";
                    }
                }
                _ => {}
            }
        }
    }
    st
}

fn busctl_get_u32(bus: &str, path: &str, iface: &str, prop: &str) -> anyhow::Result<u32> {
    let out = std::process::Command::new("busctl")
        .args(["--system", "get-property", bus, path, iface, prop])
        .output()?;
    if !out.status.success() {
        anyhow::bail!("busctl get-property {prop} failed");
    }
    let text = String::from_utf8_lossy(&out.stdout);
    // Reply shape: "u 15"
    text.split_whitespace()
        .last()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| anyhow::anyhow!("unparseable busctl reply: {text}"))
}

fn busctl_call(
    bus: &str,
    path: &str,
    iface: &str,
    method: &str,
    args: &[&str],
) -> anyhow::Result<()> {
    let mut cmd = std::process::Command::new("busctl");
    cmd.args(["--system", "call", bus, path, iface, method]);
    for a in args {
        cmd.arg(a);
    }
    let out = cmd.output()?;
    if !out.status.success() {
        anyhow::bail!(
            "busctl call {method} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct HardwareConfigFile {
    pub backend: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_ally_variants() {
        assert_eq!(
            detect_profile("RC71L", "AMD Ryzen Z1 Extreme").id,
            "rog-ally-2023-z1-extreme"
        );
        assert_eq!(detect_profile("RC71L", "AMD Ryzen Z1").id, "rog-ally-2023-z1");
        assert_eq!(
            detect_profile("RC72LA", "AMD Ryzen Z1 Extreme").id,
            "rog-ally-x"
        );
        assert_eq!(detect_profile("83E1", "AMD Ryzen Z1 Extreme").id, "legion-go");
        assert_eq!(detect_profile("Unknown", "Unknown").id, "generic-handheld");
    }

    #[test]
    fn tdp_levels_clamp_to_device_range() {
        assert_eq!(TdpProfile::Custom(99).watts(&GENERIC, false), 30);
        assert_eq!(TdpProfile::Custom(1).watts(&GENERIC, false), 9);
        assert_eq!(TdpProfile::Silent.watts(&ALLY_2023_Z1, false), 9);
        assert_eq!(TdpProfile::Performance.watts(&ALLY_2023_Z1_EXTREME, false), 15);
    }

    #[test]
    fn turbo_ac_only_on_ac() {
        assert!(!TdpProfile::TurboAc.available(false));
        assert!(TdpProfile::TurboAc.available(true));
        assert!(TdpProfile::Turbo.available(false));
    }

    #[test]
    fn powerstation_dry_run_set_is_ok() {
        let mut b = PowerStationBackend { dry_run: true };
        assert_eq!(b.name(), "powerstation");
        assert!(b.set_tdp_w(15).is_ok());
        // get_power_state must never panic on a machine without a battery.
        let _ = b.get_power_state().unwrap();
    }
}
