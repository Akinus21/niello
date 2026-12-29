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

    /// Lowercase name as used on the CLI and in `tongs state`.
    pub fn name(&self) -> &'static str {
        match self {
            TdpProfile::Silent => "silent",
            TdpProfile::Performance => "performance",
            TdpProfile::Turbo => "turbo",
            TdpProfile::TurboAc => "turbo-ac",
            TdpProfile::Custom(_) => "custom",
        }
    }

    /// The named profile a watt reading corresponds to on this
    /// device, if it matches a level exactly. Used to report the
    /// profile the hardware is actually at instead of trusting a
    /// name something set earlier.
    pub fn from_watts(dev: &DeviceProfile, watts: u32) -> Option<TdpProfile> {
        if watts == dev.levels[0].1 {
            Some(TdpProfile::Silent)
        } else if watts == dev.levels[1].1 {
            Some(TdpProfile::Performance)
        } else if watts == dev.levels[2].1 {
            Some(TdpProfile::Turbo)
        } else if watts == dev.turbo_ac_w {
            Some(TdpProfile::TurboAc)
        } else {
            None
        }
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
    pub fan: Option<FanState>,
}

/// One fan-curve point: at `temp_c` degrees the fan runs at
/// `pwm_pct` percent. The ASUS WMI custom-curve hwmon device
/// (asus_custom_fan_curve) takes eight points per fan; the pwm
/// values it exposes are percent (device read-back Dec 28, 2026:
/// points 40°C/10, 45°C/20, 55°C/66 — a percent scale, not the
/// 0-255 raw scale of generic hwmon pwm).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FanPoint {
    pub temp_c: u32,
    pub pwm_pct: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FanCurve {
    pub points: [FanPoint; 8],
}

impl FanCurve {
    /// Gentle curve: quiet at desktop temperatures, full speed
    /// before the APU's thermal limit. The shipped default.
    pub const BALANCED: FanCurve = FanCurve {
        points: [
            FanPoint { temp_c: 40, pwm_pct: 15 },
            FanPoint { temp_c: 50, pwm_pct: 25 },
            FanPoint { temp_c: 60, pwm_pct: 40 },
            FanPoint { temp_c: 68, pwm_pct: 55 },
            FanPoint { temp_c: 75, pwm_pct: 70 },
            FanPoint { temp_c: 82, pwm_pct: 85 },
            FanPoint { temp_c: 88, pwm_pct: 95 },
            FanPoint { temp_c: 93, pwm_pct: 100 },
        ],
    };

    pub const QUIET: FanCurve = FanCurve {
        points: [
            FanPoint { temp_c: 45, pwm_pct: 10 },
            FanPoint { temp_c: 55, pwm_pct: 20 },
            FanPoint { temp_c: 65, pwm_pct: 35 },
            FanPoint { temp_c: 72, pwm_pct: 50 },
            FanPoint { temp_c: 78, pwm_pct: 65 },
            FanPoint { temp_c: 84, pwm_pct: 80 },
            FanPoint { temp_c: 90, pwm_pct: 92 },
            FanPoint { temp_c: 95, pwm_pct: 100 },
        ],
    };

    pub const PERFORMANCE: FanCurve = FanCurve {
        points: [
            FanPoint { temp_c: 35, pwm_pct: 25 },
            FanPoint { temp_c: 45, pwm_pct: 40 },
            FanPoint { temp_c: 55, pwm_pct: 55 },
            FanPoint { temp_c: 63, pwm_pct: 70 },
            FanPoint { temp_c: 70, pwm_pct: 82 },
            FanPoint { temp_c: 77, pwm_pct: 90 },
            FanPoint { temp_c: 84, pwm_pct: 97 },
            FanPoint { temp_c: 90, pwm_pct: 100 },
        ],
    };

    pub fn preset(name: &str) -> Option<FanCurve> {
        match name.to_lowercase().as_str() {
            "balanced" => Some(Self::BALANCED),
            "quiet" => Some(Self::QUIET),
            "performance" => Some(Self::PERFORMANCE),
            _ => None,
        }
    }

    pub const PRESET_NAMES: [&str; 3] = ["quiet", "balanced", "performance"];

    /// Safety bounds for any curve Tongs will write (spec 9.2:
    /// thermals stay the firmware's and the fan curve's job —
    /// a curve that cannot reach full speed at high temperature
    /// is not a curve Tongs writes). Temperatures strictly
    /// increasing, duty non-decreasing, first point cool enough
    /// that the fan engages early, last point at 100 percent.
    pub fn validate(&self) -> anyhow::Result<()> {
        for (i, p) in self.points.iter().enumerate() {
            if !(20..=100).contains(&p.temp_c) {
                anyhow::bail!("fan curve point {}: temp {}C outside 20..=100", i + 1, p.temp_c);
            }
            if p.pwm_pct > 100 {
                anyhow::bail!("fan curve point {}: pwm {}% above 100", i + 1, p.pwm_pct);
            }
            if i > 0 {
                let prev = &self.points[i - 1];
                if p.temp_c <= prev.temp_c {
                    anyhow::bail!("fan curve temps must strictly increase (point {})", i + 1);
                }
                if p.pwm_pct < prev.pwm_pct {
                    anyhow::bail!("fan curve pwm must not decrease (point {})", i + 1);
                }
            }
        }
        if self.points[0].temp_c > 60 {
            anyhow::bail!("fan curve first point must engage by 60C");
        }
        if self.points[7].pwm_pct != 100 {
            anyhow::bail!("fan curve last point must be 100% (thermal safety floor)");
        }
        Ok(())
    }
}

/// Fan state read from the ASUS hwmon devices: RPM from the
/// `asus` device, the active custom curve from
/// `asus_custom_fan_curve` (None when the kernel does not
/// expose one).
#[derive(Debug, Clone, PartialEq)]
pub struct FanState {
    pub rpm: [Option<u32>; 2],
    pub curve: Option<FanCurve>,
    /// pwm1_enable on the custom-curve device (2 = custom
    /// curve mode on asus-wmi).
    pub curve_enable: Option<u32>,
}

/// The three operations Tongs needs from the hardware layer
/// (spec 9.1): read power state, set TDP, set charge limit.
/// Refresh switching goes through niri, not the hardware daemon.
/// Charge limit and fan curve are daemon-independent: both are
/// ASUS sysfs controls no daemon in the stack exposes
/// (PowerStation 0.10.3 census, Dec 28, 2026: CPU boost/SMT and
/// GPU TDP/clocks only — no fan, no charge), so the trait's
/// default implementations write sysfs directly with read-back
/// verification. The sysfs files are root-writable only; the
/// image's niello-hw-perms.service grants the wheel group write
/// access at boot. Until an image carrying it lands, the writes
/// fail with a permission error that says exactly that.
pub trait HardwareBackend: Send {
    fn name(&self) -> &'static str;
    fn get_power_state(&mut self) -> anyhow::Result<PowerState>;
    fn set_tdp_w(&mut self, watts: u32) -> anyhow::Result<()>;
    fn set_charge_limit_pct(&mut self, pct: u32) -> anyhow::Result<()> {
        write_charge_limit(pct)
    }
    fn set_fan_curve(&mut self, curve: &FanCurve) -> anyhow::Result<()> {
        write_fan_curve(curve)
    }
}

/// PowerStation backend (primary, spec 9.1).
///
/// PowerStation 0.10 (0.10.3 in the current image) dropped the
/// pre-0.9 API the first version of this backend was written
/// against: there is no /org/shadowblip/PowerStation object and
/// no SetTdp method, so every call failed with "Unknown object".
/// The 0.10 API is property-based. The daemon owns the well-known
/// name org.shadowblip.PowerStation on the system bus and exposes
/// the APU power limit as the writable `TDP` property (a double,
/// in watts) of interface org.shadowblip.GPU.Card.TDP on the GPU
/// card object /org/shadowblip/Performance/GPU/card<N>. The calls
/// are made through busctl so Tongs does not need a second DBus
/// stack version-locked to PowerStation's API churn. Readback
/// parses the reply so a set is always verified (Niello rule: a
/// control is not on until it reads back on).
pub struct PowerStationBackend {
    pub dry_run: bool,
    card_path: Option<String>,
}

const PS_SERVICE: &str = "org.shadowblip.PowerStation";
const PS_TDP_IFACE: &str = "org.shadowblip.GPU.Card.TDP";
const PS_GPU_PREFIX: &str = "/org/shadowblip/Performance/GPU/card";

impl PowerStationBackend {
    pub fn new() -> Self {
        PowerStationBackend {
            dry_run: false,
            card_path: None,
        }
    }

    /// Locate the GPU card object in PowerStation's tree. The
    /// card index is not stable API, so it is discovered, never
    /// hardcoded.
    fn gpu_card_path(&mut self) -> anyhow::Result<String> {
        if let Some(p) = &self.card_path {
            return Ok(p.clone());
        }
        let out = std::process::Command::new("busctl")
            .args(["--system", "tree", PS_SERVICE])
            .output()?;
        if !out.status.success() {
            anyhow::bail!(
                "busctl tree {PS_SERVICE} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let tree = String::from_utf8_lossy(&out.stdout);
        let path = parse_gpu_card_path(&tree).ok_or_else(|| {
            anyhow::anyhow!("no GPU card object in PowerStation's D-Bus tree")
        })?;
        self.card_path = Some(path.clone());
        Ok(path)
    }

    fn get_tdp_w(&mut self) -> anyhow::Result<u32> {
        let path = self.gpu_card_path()?;
        let w = busctl_get_f64(PS_SERVICE, &path, PS_TDP_IFACE, "TDP")?;
        Ok(w.round() as u32)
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
            if let Ok(w) = self.get_tdp_w() {
                st.tdp_w = Some(w);
            }
        }
        Ok(st)
    }

    fn set_tdp_w(&mut self, watts: u32) -> anyhow::Result<()> {
        if self.dry_run {
            return Ok(());
        }
        let path = self.gpu_card_path()?;
        let out = std::process::Command::new("busctl")
            .args([
                "--system",
                "set-property",
                PS_SERVICE,
                &path,
                PS_TDP_IFACE,
                "TDP",
                "d",
                &watts.to_string(),
            ])
            .output()?;
        // PowerStation 0.10 sometimes returns an error reply
        // ("No TDP Interface available to set TDP") for a set that
        // did land: its journal shows the ASUS WMI SPL write and
        // the new value, and the property reads back changed. The
        // readback is the authority, so the set-property exit
        // status is only surfaced when the readback disagrees.
        let st = self.get_power_state()?;
        match st.tdp_w {
            Some(w) if w == watts => Ok(()),
            other => anyhow::bail!(
                "TDP set failed ({}); readback: set {watts}, read {other:?}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        }
    }

    fn set_charge_limit_pct(&mut self, pct: u32) -> anyhow::Result<()> {
        if self.dry_run {
            return Ok(());
        }
        // PowerStation 0.10 exposes no charge-limit interface —
        // verified by D-Bus census Dec 28, 2026 — so this is the
        // direct ASUS sysfs write the trait default performs.
        write_charge_limit(pct)
    }

    fn set_fan_curve(&mut self, curve: &FanCurve) -> anyhow::Result<()> {
        if self.dry_run {
            return Ok(());
        }
        write_fan_curve(curve)
    }
}

/// Extract the GPU card object path from `busctl tree` output for
/// the PowerStation service. Card objects sit directly under
/// /org/shadowblip/Performance/GPU/ as card<N>; their children
/// (card1/DP/1, ...) are not cards.
fn parse_gpu_card_path(tree: &str) -> Option<String> {
    for tok in tree.split(|c: char| c.is_whitespace() || matches!(c, '├' | '└' | '─' | '│')) {
        if let Some(rest) = tok.strip_prefix(PS_GPU_PREFIX) {
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                return Some(tok.to_string());
            }
        }
    }
    None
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

    // set_charge_limit_pct / set_fan_curve: the trait defaults
    // (direct ASUS sysfs). HHD is not installed on the device
    // (M2 checklist, Dec 28, 2026) and is not needed for these
    // two controls.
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
    st.fan = read_fan_state_in(Path::new("/sys/class/hwmon"));
    st
}

// ── Direct ASUS sysfs controls (charge limit, fan curve) ─────
//
// Both controls are root-writable-only sysfs files on the stock
// image (verified Dec 28, 2026: -rw-r--r-- root root). The
// image's niello-hw-perms.service chgrp wheel + g+w's exactly
// these files at boot; until an image carrying it lands, writes
// fail EPERM and the error says so. Reads are world-readable
// and always work. Every write is verified by read-back: a
// control is not set until it reads back set.

const CHARGE_LIMIT_RANGE: std::ops::RangeInclusive<u32> = 60..=100;

fn sysfs_write(path: &Path, value: &str) -> anyhow::Result<()> {
    std::fs::write(path, value).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            anyhow::anyhow!(
                "permission denied writing {} — the file is root-only until an image \
                 carrying niello-hw-perms.service lands (image-pending)",
                path.display()
            )
        } else {
            anyhow::anyhow!("writing {}: {e}", path.display())
        }
    })
}

fn sysfs_read_u32(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// The battery directory under a power_supply root that exposes
/// a charge threshold (the Ally's BAT0). Pure path search so it
/// is unit-testable against a fake tree.
fn battery_threshold_path_in(base: &Path) -> Option<std::path::PathBuf> {
    let mut names: Vec<std::path::PathBuf> = std::fs::read_dir(base)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    names.sort();
    for p in names {
        let cand = p.join("charge_control_end_threshold");
        if cand.exists() {
            return Some(cand);
        }
    }
    None
}

pub fn write_charge_limit(pct: u32) -> anyhow::Result<()> {
    write_charge_limit_in(Path::new("/sys/class/power_supply"), pct)
}

fn write_charge_limit_in(base: &Path, pct: u32) -> anyhow::Result<()> {
    if !CHARGE_LIMIT_RANGE.contains(&pct) {
        anyhow::bail!("charge limit must be 60..=100 (spec 9.4), got {pct}");
    }
    let path = battery_threshold_path_in(base)
        .ok_or_else(|| anyhow::anyhow!("no battery charge_control_end_threshold under {}", base.display()))?;
    sysfs_write(&path, &pct.to_string())?;
    match sysfs_read_u32(&path) {
        Some(v) if v == pct => Ok(()),
        other => anyhow::bail!(
            "charge limit set failed: wrote {pct}, read back {other:?} from {}",
            path.display()
        ),
    }
}

/// Find a hwmon device directory by its `name` file under a
/// hwmon root (indices are not stable across boots).
fn hwmon_by_name_in(base: &Path, name: &str) -> Option<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = std::fs::read_dir(base)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    dirs.sort();
    for d in dirs {
        if let Ok(n) = std::fs::read_to_string(d.join("name")) {
            if n.trim() == name {
                return Some(d);
            }
        }
    }
    None
}

fn read_fan_state_in(hwmon_base: &Path) -> Option<FanState> {
    let asus = hwmon_by_name_in(hwmon_base, "asus")?;
    let rpm = [
        sysfs_read_u32(&asus.join("fan1_input")),
        sysfs_read_u32(&asus.join("fan2_input")),
    ];
    let (curve, curve_enable) = match hwmon_by_name_in(hwmon_base, "asus_custom_fan_curve") {
        Some(dev) => (read_fan_curve_in(&dev, 1), sysfs_read_u32(&dev.join("pwm1_enable"))),
        None => (None, None),
    };
    Some(FanState { rpm, curve, curve_enable })
}

fn read_fan_curve_in(dev: &Path, fan: u32) -> Option<FanCurve> {
    let mut pts = [FanPoint { temp_c: 0, pwm_pct: 0 }; 8];
    for (i, p) in pts.iter_mut().enumerate() {
        let n = i + 1;
        p.temp_c = sysfs_read_u32(&dev.join(format!("pwm{fan}_auto_point{n}_temp")))?;
        p.pwm_pct = sysfs_read_u32(&dev.join(format!("pwm{fan}_auto_point{n}_pwm")))?;
    }
    Some(FanCurve { points: pts })
}

pub fn write_fan_curve(curve: &FanCurve) -> anyhow::Result<()> {
    write_fan_curve_in(Path::new("/sys/class/hwmon"), curve)
}

fn write_fan_curve_in(hwmon_base: &Path, curve: &FanCurve) -> anyhow::Result<()> {
    curve.validate()?;
    let dev = hwmon_by_name_in(hwmon_base, "asus_custom_fan_curve").ok_or_else(|| {
        anyhow::anyhow!("no asus_custom_fan_curve hwmon device; kernel fan-curve control absent")
    })?;
    // Both fans get the same curve (the Ally's two fans cool one
    // APU in one chassis; HHD drives them identically too).
    for fan in [1u32, 2] {
        for (i, p) in curve.points.iter().enumerate() {
            let n = i + 1;
            sysfs_write(&dev.join(format!("pwm{fan}_auto_point{n}_temp")), &p.temp_c.to_string())?;
            sysfs_write(&dev.join(format!("pwm{fan}_auto_point{n}_pwm")), &p.pwm_pct.to_string())?;
        }
        // 2 selects the custom curve on asus-wmi.
        sysfs_write(&dev.join(format!("pwm{fan}_enable")), "2")?;
    }
    match read_fan_curve_in(&dev, 1) {
        Some(got) if got == *curve => Ok(()),
        other => anyhow::bail!("fan curve set failed: read-back {other:?} != requested {curve:?}"),
    }
}

fn busctl_get_f64(bus: &str, path: &str, iface: &str, prop: &str) -> anyhow::Result<f64> {
    let out = std::process::Command::new("busctl")
        .args(["--system", "get-property", bus, path, iface, prop])
        .output()?;
    if !out.status.success() {
        anyhow::bail!(
            "busctl get-property {prop} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_busctl_f64(&text)
        .ok_or_else(|| anyhow::anyhow!("unparseable busctl reply: {text}"))
}

/// Parse a busctl get-property reply for a double property.
/// Reply shape: "d 25".
fn parse_busctl_f64(text: &str) -> Option<f64> {
    text.split_whitespace().last()?.parse().ok()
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
        let mut b = PowerStationBackend {
            dry_run: true,
            card_path: None,
        };
        assert_eq!(b.name(), "powerstation");
        assert!(b.set_tdp_w(15).is_ok());
        // get_power_state must never panic on a machine without a battery.
        let _ = b.get_power_state().unwrap();
    }

    #[test]
    fn gpu_card_path_parsed_from_tree() {
        // Shape of `busctl tree org.shadowblip.PowerStation` on
        // the Ally (PowerStation 0.10.3), trimmed.
        let tree = "\
└─ /org
  └─ /org/shadowblip
    └─ /org/shadowblip/Performance
      ├─ /org/shadowblip/Performance/CPU
      └─ /org/shadowblip/Performance/GPU
        └─ /org/shadowblip/Performance/GPU/card1
          ├─ /org/shadowblip/Performance/GPU/card1/DP
          │ ├─ /org/shadowblip/Performance/GPU/card1/DP/1
          └─ /org/shadowblip/Performance/GPU/card1/eDP
            └─ /org/shadowblip/Performance/GPU/card1/eDP/1
";
        assert_eq!(
            parse_gpu_card_path(tree).as_deref(),
            Some("/org/shadowblip/Performance/GPU/card1")
        );
        assert_eq!(parse_gpu_card_path("└─ /org\n"), None);
    }

    #[test]
    fn busctl_f64_reply_parsed() {
        assert_eq!(parse_busctl_f64("d 25\n"), Some(25.0));
        assert_eq!(parse_busctl_f64("d 13.5"), Some(13.5));
        assert_eq!(parse_busctl_f64(""), None);
    }

    #[test]
    fn fan_curve_presets_validate() {
        for name in FanCurve::PRESET_NAMES {
            let c = FanCurve::preset(name).unwrap();
            c.validate().unwrap();
        }
        assert!(FanCurve::preset("ludicrous").is_none());
    }

    #[test]
    fn fan_curve_validation_rejects_unsafe() {
        let mut c = FanCurve::BALANCED;
        c.points[7].pwm_pct = 90; // never reaches full speed
        assert!(c.validate().is_err());
        let mut c = FanCurve::BALANCED;
        c.points[3].temp_c = c.points[2].temp_c; // not increasing
        assert!(c.validate().is_err());
        let mut c = FanCurve::BALANCED;
        c.points[0].temp_c = 70; // engages too late
        assert!(c.validate().is_err());
    }

    fn fake_sysfs() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let bat = dir.path().join("BAT0");
        std::fs::create_dir_all(&bat).unwrap();
        std::fs::write(bat.join("type"), "Battery\n").unwrap();
        std::fs::write(bat.join("charge_control_end_threshold"), "100\n").unwrap();
        let hw = dir.path().join("hwmon7");
        std::fs::create_dir_all(&hw).unwrap();
        std::fs::write(hw.join("name"), "asus_custom_fan_curve\n").unwrap();
        for fan in [1, 2] {
            std::fs::write(hw.join(format!("pwm{fan}_enable")), "2\n").unwrap();
            for n in 1..=8 {
                std::fs::write(hw.join(format!("pwm{fan}_auto_point{n}_temp")), "50\n").unwrap();
                std::fs::write(hw.join(format!("pwm{fan}_auto_point{n}_pwm")), "50\n").unwrap();
            }
        }
        let hw6 = dir.path().join("hwmon6");
        std::fs::create_dir_all(&hw6).unwrap();
        std::fs::write(hw6.join("name"), "asus\n").unwrap();
        std::fs::write(hw6.join("fan1_input"), "2800\n").unwrap();
        std::fs::write(hw6.join("fan2_input"), "2600\n").unwrap();
        dir
    }

    #[test]
    fn charge_limit_write_reads_back() {
        let dir = fake_sysfs();
        write_charge_limit_in(dir.path(), 80).unwrap();
        let v = std::fs::read_to_string(dir.path().join("BAT0/charge_control_end_threshold")).unwrap();
        assert_eq!(v.trim(), "80");
        assert!(write_charge_limit_in(dir.path(), 40).is_err());
        assert!(write_charge_limit_in(dir.path(), 101).is_err());
    }

    #[test]
    fn fan_curve_write_reads_back_and_state_reads() {
        let dir = fake_sysfs();
        write_fan_curve_in(dir.path(), &FanCurve::QUIET).unwrap();
        let st = read_fan_state_in(dir.path()).unwrap();
        assert_eq!(st.rpm, [Some(2800), Some(2600)]);
        assert_eq!(st.curve, Some(FanCurve::QUIET));
        assert_eq!(st.curve_enable, Some(2));
    }

    #[test]
    fn profile_from_watts_matches_levels() {
        assert_eq!(
            TdpProfile::from_watts(&ALLY_2023_Z1, 9),
            Some(TdpProfile::Silent)
        );
        assert_eq!(
            TdpProfile::from_watts(&ALLY_2023_Z1, 13),
            Some(TdpProfile::Performance)
        );
        assert_eq!(
            TdpProfile::from_watts(&ALLY_2023_Z1, 20),
            Some(TdpProfile::Turbo)
        );
        assert_eq!(
            TdpProfile::from_watts(&ALLY_2023_Z1, 25),
            Some(TdpProfile::TurboAc)
        );
        // PowerStation's own power-on default on the Ally: no
        // named Tongs level, must not be reported as one.
        assert_eq!(TdpProfile::from_watts(&ALLY_2023_Z1, 30), None);
        assert_eq!(TdpProfile::TurboAc.name(), "turbo-ac");
        assert_eq!(TdpProfile::Custom(17).name(), "custom");
    }
}
