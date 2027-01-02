//! Tongs: Niello Handheld mode-arbitration daemon and CLI.
//!
//! Responsibilities are exactly the eight in spec Section 6.4:
//! mode state machine, niri IPC, focus classification, focus
//! history, shell surface control, hardware quick actions, escape
//! watchdog, per-app profiles. Raw input devices belong to
//! InputPlumber; sysfs power writes belong to the hardware daemon;
//! window policy belongs to niri config. Tongs does none of those.

use std::collections::HashMap;
use std::io::BufRead;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use clap::{Parser, Subcommand};
use tongs::classify::WindowInfo;
use tongs::hardware::{
    detect_current, FanCurve, HardwareBackend, PowerStationBackend, TdpProfile,
};
use tongs::inputplumber::{InputPlumber, InterceptMode, ReconcileOutcome};
use tongs::mode::{Action, Event, Mode, StateMachine};
use tongs::niri::{FocusHistory, NiriClient, NiriEvent, NiriWindow, NiriWorkspace};
use tongs::osk::{Dir, Effect, OskFocus, OskState, Shot};
use tongs::pin::{AttemptOutcome, AttemptState, PinVerifier};
use tongs::profile::OverrideTable;
use tongs::resolve::{ProfileClass, Resolution, Why};

const SHIPPED_OVERRIDES: &str = "/usr/share/niello/handheld/tongs-defaults.toml";

#[derive(Parser)]
#[command(name = "tongs", about = "Niello Handheld arbitration daemon and tools")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the arbitration daemon (systemd user service entry).
    Daemon,
    /// Escape watchdog: keep the pad usable if the daemon dies
    /// (spec 7.4). Run by tongs-watchdog.service.
    Watchdog,
    /// Launch a command, optionally inside a nested gamescope
    /// (spec 10.3). Used in Steam/Heroic/Lutris wrapper fields.
    Launch {
        /// Use the battery gamescope preset (720p render, FSR, 40 Hz cap).
        #[arg(long)]
        battery: bool,
        /// Force gamescope with the default quality preset.
        #[arg(long)]
        gamescope: bool,
        /// App id whose per-game override (launch preset, spec
        /// 6.8) applies to this launch. Explicit flags win.
        #[arg(long)]
        app: Option<String>,
        /// The command to run, after --.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Per-game performance overrides (spec 6.8, audit rows 5/6).
    Game {
        #[command(subcommand)]
        cmd: GameCmd,
    },
    /// Global performance overlay + FPS limit (audit rows 9/10).
    Perf {
        #[command(subcommand)]
        cmd: PerfCmd,
    },
    /// PIN management for the lock screen (spec 12).
    Pin {
        #[command(subcommand)]
        cmd: PinCmd,
    },
    /// Print daemon state as key=value lines (plugin engine).
    State,
    /// List niri windows as id<TAB>app_id<TAB>title lines (plugin).
    Windows,
    /// Focus a niri window by id.
    Focus { id: u64 },
    /// Set the internal panel refresh rate in Hz (spec 9.3).
    SetRefresh { hz: u32 },
    /// Set variable refresh rate on the internal panel
    /// (spec 9.3): `tongs set-vrr on|off`, verified by read-back.
    /// (A plain String, parsed in run_set_vrr: a bool field with
    /// a value parser makes clap treat it as a flag and reject
    /// the value — proven on device Dec 28, 2026.)
    SetVrr { on: String },
    /// Hardware quick actions (spec 9).
    Hw {
        #[command(subcommand)]
        cmd: HwCmd,
    },
    /// Gamepad keybinds for the shell profile (spec 8.7).
    Binds {
        #[command(subcommand)]
        cmd: BindsCmd,
    },
    /// Steam library reader for the Recents panel (library
    /// home Option C): installed games + non-Steam shortcuts,
    /// most recently played first.
    Library {
        #[command(subcommand)]
        cmd: LibraryCmd,
    },
    /// Unified launcher catalog (console launcher proposal,
    /// Dec 31, 2026): Steam games + shortcuts + every desktop
    /// app as one catalog, with the Tongs-owned favourites /
    /// hidden / launch-log / focus-memory state. The Hearth
    /// launcher renders what this serves.
    Catalog {
        #[command(subcommand)]
        cmd: CatalogCmd,
    },
    /// Per-app pad profiles (proposal Dec 29, 2026): the
    /// profile store — list, copy, create, delete, rename,
    /// and the app associations the resolution ladder reads.
    /// The switcher plugin and the Billet editor both drive
    /// the store through these verbs; the daemon stays the
    /// authority that applies it.
    Profiles {
        #[command(subcommand)]
        cmd: ProfilesCmd,
    },
    /// The profile doctor (auto-layer system, Jan 1, 2027):
    /// one pass that gives every installed desktop app its
    /// own seed-copied profile + auto association, repairs
    /// dangling/unparseable association targets, and prunes
    /// auto associations whose app is gone. The daemon runs
    /// it at start and whenever the applications directories
    /// change; this verb runs the same pass on demand.
    Doctor {
        /// Report what would happen, write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Execute one catalogue action by spec
    /// (niri:FocusColumnLeft, noctalia:volume-up, ...). The
    /// chord transport's reserved niri binds spawn this: a
    /// pad profile binding for an action emits the action's
    /// chord as keyboard targets, niri consumes the chord and
    /// runs the action back through here (crate::chords).
    Action {
        /// The catalogue spec to execute.
        spec: String,
    },
    /// Print the chord transport's niri bind block
    /// (tongs-chords.kdl) to stdout, regenerated from the
    /// current catalogue assignment.
    Chords,
}

#[derive(Subcommand)]
enum ProfilesCmd {
    /// List every profile in the store (tab-separated rows
    /// for the surfaces): name, class, label, origin
    /// (shipped | user | modified), internal flag.
    List,
    /// Show one profile: name, class, label, origin, files,
    /// and the apps associated with it.
    Show { name: String },
    /// Copy a profile (the source's effective scheme becomes
    /// your copy of the destination; the source is never
    /// modified — copy-on-write).
    Copy { src: String, dst: String },
    /// Create a blank profile (every control unbound).
    Create { name: String },
    /// Delete YOUR copy of a profile: a shipped profile of
    /// the same name becomes effective again (the factory
    /// restore). Refuses while associations point at it
    /// unless --force, which clears those associations too.
    Delete {
        name: String,
        #[arg(long)]
        force: bool,
    },
    /// Rename a profile: your copy of the new name is made
    /// from the effective old scheme, your old copy is
    /// removed, and associations are rewritten (shipped
    /// associations get user-layer entries to the new name).
    Rename { old: String, new: String },
    /// List associations (tab-separated): app_id, profile,
    /// source (yours | shipped).
    Associations,
    /// Associate a profile with an app ("Use this profile
    /// for THIS app"): writes profile = into your tongs.toml;
    /// the daemon applies it to the focused window at once
    /// and to every future focus of the app.
    Associate { app_id: String, profile: String },
    /// Remove your association for an app ("Stop using a
    /// profile for this app"): the ladder falls through to
    /// the shipped association, detection, or Generic.
    Unassociate { app_id: String },
    /// Print the resolution for an app id (key=value): what
    /// the ladder would pick for it right now.
    Resolve { app_id: String },
    /// "Switch now": hold a profile for the currently
    /// focused app as a temporary override (dies when a
    /// different app takes focus). An empty name clears it.
    SwitchNow {
        /// Profile name; omit to clear the override.
        profile: Option<String>,
    },
    /// Create a profile for an app: a copy of the profile
    /// the app currently resolves to, associated with the
    /// app immediately (proposal 5.2, action 3). The default
    /// name is a slug of the app id; the switcher passes a
    /// display-derived name with --name.
    CreateForApp {
        app_id: String,
        #[arg(long)]
        name: Option<String>,
    },
}

#[derive(Subcommand)]
enum LibraryCmd {
    /// Print the library as tab-separated rows for the
    /// plugin's Recents panel: kind, id, name, last_played,
    /// playtime_min, artwork ("-" when none), running, meta.
    List,
    /// Launch one entry by id ("steam:<appid>" or
    /// "shortcut:<appid>"), detached.
    Launch {
        /// Entry id, as printed by `tongs library list`.
        id: String,
    },
}

#[derive(Subcommand)]
enum CatalogCmd {
    /// Print the catalog as tab-separated rows: kind, id,
    /// name, last_played, playtime_min, artwork ("-" when
    /// none), running, meta, fav, icon, app_id, target,
    /// hidden. Hidden apps are excluded unless --all.
    List {
        #[arg(long)]
        all: bool,
    },
    /// Launch one entry by id ("steam:<appid>",
    /// "shortcut:<appid>" or "app:<desktop-id>"), detached,
    /// and stamp the catalog launch log.
    Launch {
        /// Entry id, as printed by `tongs catalog list`.
        id: String,
    },
    /// Mark an entry a favourite (our own store; Steam
    /// favourites are not imported).
    Fav { id: String },
    /// Remove an entry from favourites.
    Unfav { id: String },
    /// Hide an app from the launcher (apps only; games are
    /// Steam's to hide).
    Hide { id: String },
    /// Undo a hide.
    Unhide { id: String },
    /// Print the hidden rows only (the management view).
    Hidden,
    /// Focus memory: with no flags, print "tab<TAB>id"; with
    /// flags, record the launcher's last tab and/or tile.
    Memory {
        #[arg(long)]
        tab: Option<String>,
        #[arg(long)]
        id: Option<String>,
    },
}

#[derive(Subcommand)]
enum BindsCmd {
    /// Print every control and its current binding (tab-separated
    /// rows for the plugin's keybind surface).
    List {
        /// Profile to read (default: the shell profile). The
        /// keys layer is `--profile niello-keys` (spec 8.8).
        #[arg(long)]
        profile: Option<String>,
    },
    /// Set a control's binding from a spec string
    /// (e.g. keyboard:KeyEnter, mouse:button:Left, dbus:ui_osk,
    /// gamepad:South, niri:FocusColumnLeft,
    /// noctalia:volume-up, chords joined with '+'), or clear
    /// it with the spec "none". The full action catalogue is
    /// `tongs binds actions`.
    Set {
        control: String,
        spec: String,
        /// Profile to edit (default: the shell profile). The
        /// keys layer is `--profile niello-keys` (spec 8.8).
        #[arg(long)]
        profile: Option<String>,
    },
    /// Print the bindable action catalogue (tab-separated
    /// spec / label / category rows for the plugin's keybind
    /// surface): the shell's own actions, every niri action,
    /// every Noctalia command, and the keyboard key list.
    Actions,
    /// Press-to-capture: arm capture on the running daemon and
    /// print the id of the control pressed (spec 8.7).
    Capture,
}

#[derive(Subcommand)]
enum GameCmd {
    /// List games with per-game performance overrides
    /// (tab-separated rows for the plugin's per-game panel):
    /// app_id, tdp, launch_preset, virtual_target.
    List,
    /// Print one game's override (key=value lines).
    Get { app_id: String },
    /// Set per-game choices for one app id. Each flag left
    /// unset leaves that choice alone; pass "global"/"none"
    /// (tdp / virtual-target) or "clear" to remove a choice.
    Set {
        app_id: String,
        /// TDP: a profile name (silent, performance, turbo,
        /// turbo-ac), a wattage for custom, or "global" to clear.
        #[arg(long)]
        tdp: Option<String>,
        /// Launch preset: none, battery, quality, force-gamescope.
        #[arg(long)]
        preset: Option<String>,
        /// Virtual gamepad target: xbox, dualsense, or "none" to clear.
        #[arg(long)]
        virtual_target: Option<String>,
        /// Per-game fix note (audit row 4): why this title
        /// needs a fix; "clear" removes it.
        #[arg(long)]
        fix_note: Option<String>,
        /// Per-game launch options (audit row 4), Steam
        /// syntax, e.g. "gamemoderun %command%"; "clear" removes.
        #[arg(long)]
        launch_options: Option<String>,
        /// Per-game environment (audit row 4): space-separated
        /// KEY=VALUE pairs; "clear" removes.
        #[arg(long)]
        env: Option<String>,
    },
}

#[derive(Subcommand)]
enum PerfCmd {
    /// Print the global overlay level and FPS limit (key=value).
    Get,
    /// Set the global overlay level and/or FPS limit, and
    /// rewrite the MangoHud configs (host + Flatpak sandboxes).
    Set {
        /// Overlay level: off, fps, full.
        #[arg(long)]
        overlay: Option<String>,
        /// FPS limit in Hz: 0 (off), 30, 40, 60, 120.
        #[arg(long)]
        fps_limit: Option<u32>,
    },
}

#[derive(Subcommand)]
enum PinCmd {
    /// Set or replace the lock-screen PIN (prompts on the tty).
    Set,
    /// Verify a PIN against the stored verifier (for scripts/tests).
    Verify { pin: String },
    /// Report PIN state: configured, attempts left, latched off.
    Status,
    /// Clear the failure latch after a password unlock (spec 12).
    ResetAfterPassword,
}

#[derive(Subcommand)]
enum HwCmd {
    /// Print the detected device profile and power state.
    Info,
    /// Set a TDP profile by name: silent, performance, turbo,
    /// turbo-ac, or a wattage for custom.
    SetTdp { profile: String },
    /// Cycle to the next TDP profile.
    CycleTdp,
    /// Set the battery charge limit percent (60-100).
    SetChargeLimit { pct: u32 },
    /// Print fan RPM and the active fan curve.
    Fan,
    /// Set a fan-curve preset: quiet, balanced, performance.
    SetFanCurve { preset: String },
}

fn profile_path(name: &str) -> String {
    // A user copy under ~/.config/inputplumber/profiles shadows
    // the shipped profile: keybind edits write one (spec 8.7) and
    // the spec 7.4 reset deletes the user copies to return to
    // shipped behaviour.
    tongs::binds::effective_profile_path(name)
        .to_string_lossy()
        .into_owned()
}

fn user_overrides_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join(".config/niello/tongs.toml")
}

fn load_overrides() -> OverrideTable {
    let mut table = OverrideTable::load(
        Some(std::path::Path::new(SHIPPED_OVERRIDES)),
        Some(&user_overrides_path()),
    )
    .unwrap_or_default();
    // The compiled-in factory defaults fill gaps the booted
    // image's defaults file predates (profile metadata and
    // associations); the file wins wherever it speaks.
    table.seed_factory_defaults();
    table
}

// ── Shell surface control ────────────────────────────────────────

fn noctalia_panel_toggle(panel: &str) {
    let _ = std::process::Command::new("noctalia")
        .args(["msg", "panel-toggle", panel])
        .status();
}

fn noctalia_msg(args: &[&str]) {
    let mut cmd = std::process::Command::new("noctalia");
    cmd.arg("msg").args(args);
    let _ = cmd.status();
}

/// Text of the layer-change toast (spec 8.8 indicator,
/// Dec 28, 2026). Pure so the wording is unit-testable.
fn layer_osd_text(layer: u8) -> String {
    if layer == 0 {
        "Layer: Base".to_string()
    } else {
        format!("Layer {layer}: {}", tongs::mode::layer_name(layer))
    }
}

/// Fire the layer-change toast the moment the layer changes.
/// The daemon fires it itself rather than the handheld plugin:
/// layer changes originate here (pad events), the plugin API
/// has no D-Bus subscription for the service to react with,
/// and its 5 s state poll would make the toast arrive seconds
/// late. The plugin's poll still owns the persistent bar
/// indicator (it reads layer/layer_name from `tongs state`).
/// Same proven path as the plugin's own OSDs: `noctalia msg
/// osd-show` against the shipped [osd] custom kind. Not fired
/// for the reconciler's silent game-entry layer clear: the
/// mode change to GAME is the visible transition there, and
/// the bar drops the layer segment in game mode anyway.
fn announce_layer(layer: u8) {
    let text = layer_osd_text(layer);
    noctalia_msg(&["osd-show", "layers", &text]);
}

/// The per-app profile resolution in force for the focused
/// window (proposal Dec 29, 2026): what the ladder picked,
/// its class, which rung fired, and the display label. The
/// reconciler reads `profile` as the shell-mode base and
/// `game_profile` in game mode; the D-Bus service and
/// `tongs state` read the rest for the indicator surfaces.
#[derive(Clone, Debug)]
struct ResolvedState {
    /// App id this resolution belongs to ("" when no window
    /// is focused).
    app_id: String,
    /// The InputPlumber profile in force in shell mode.
    profile: String,
    /// The profile held in game mode: for the passthrough
    /// pair this follows the focused game's virtual-target
    /// choice; any other game-class profile is held verbatim.
    game_profile: String,
    class: ProfileClass,
    why: Why,
    label: String,
}

impl Default for ResolvedState {
    fn default() -> Self {
        Self {
            app_id: String::new(),
            profile: tongs::resolve::GENERIC_PROFILE.to_string(),
            game_profile: tongs::resolve::GAME_PROFILE.to_string(),
            class: ProfileClass::Generic,
            why: Why::Fallback,
            label: "Generic Desktop".to_string(),
        }
    }
}

impl ResolvedState {
    fn from_resolution(res: &Resolution, app_id: Option<String>, dualsense: bool) -> Self {
        // The passthrough pair is one logical profile whose
        // concrete file follows the game's virtual target;
        // any other game-class profile (a remapped scheme,
        // decision 9) is held exactly as resolved.
        let game_profile = if res.profile == tongs::resolve::GAME_PROFILE
            || res.profile == tongs::resolve::GAME_PROFILE_DUALSENSE
        {
            if dualsense {
                tongs::resolve::GAME_PROFILE_DUALSENSE.to_string()
            } else {
                tongs::resolve::GAME_PROFILE.to_string()
            }
        } else {
            res.profile.clone()
        };
        Self {
            app_id: app_id.unwrap_or_default(),
            profile: res.profile.clone(),
            game_profile,
            class: res.class,
            why: res.why,
            label: res.label.clone(),
        }
    }

    /// Identity for toast de-duplication: the toast fires
    /// when this changes and then settles, not on every
    /// focus event.
    fn toast_key(&self) -> String {
        format!("{}|{}|{}", self.app_id, self.profile, self.why.name())
    }
}

/// Text of the resolution toast: the profile's name AND why
/// it is in force, in Gabriel's words (proposal 5.1/6.1).
/// Pure so the wording is unit-testable.
fn resolution_osd_text(res: &ResolvedState) -> String {
    format!("{} — {}", res.label, res.why.phrase())
}

/// Fire the resolution toast on the same OSD kind as the
/// layer toast (the "layers" custom kind in the shipped
/// [osd] config).
fn announce_resolution(res: &ResolvedState) {
    let text = resolution_osd_text(res);
    noctalia_msg(&["osd-show", "layers", &text]);
}

/// The profile the state surfaces report (the D-Bus
/// getters, `tongs state`): normally the ladder's
/// resolution — but while a handheld panel holds the shell,
/// the PANEL profile is the one in force, and the state
/// must say so. Precedence (ruling, Dec 30, 2026):
/// capture > OSK > panel > app-profile resolution > keys
/// layer > mode. A panel is a transient shell surface and
/// owns the pad while it is open, exactly the logic that
/// already puts the OSK above mode/layer; the reconciler
/// has applied the panel profile in this position since
/// 2171db5, but the state getters kept reporting the
/// underlying resolution, so `tongs state` showed Iron's
/// profile with the quick panel open over it. The resolved
/// app profile resumes here the moment the panel closes,
/// because the panel state clears on close. The OSK and
/// capture keep reporting the underlying resolution: both
/// are momentary pad states, and the indicator deliberately
/// names what the pad returns to when they end.
/// Returns (name, label, class, why).
fn state_profile(
    mode: Mode,
    panel_open: bool,
    osk_active: bool,
    capturing: bool,
    res: &ResolvedState,
) -> (String, String, String, String) {
    if mode == Mode::Shell && panel_open && !osk_active && !capturing {
        (
            tongs::mode::PROFILE_PANEL.to_string(),
            "Panel".to_string(),
            ProfileClass::Tuned.name().to_string(),
            "panel".to_string(),
        )
    } else {
        (
            res.profile.clone(),
            res.label.clone(),
            res.class.name().to_string(),
            res.why.name().to_string(),
        )
    }
}

/// Text of the OSK focus-flip toast (Dec 29, 2026). Pure so
/// the wording is unit-testable, like layer_osd_text.
fn osk_focus_osd_text(keyboard: bool) -> &'static str {
    if keyboard {
        "Keyboard"
    } else {
        "Window"
    }
}

/// Fire the focus-flip toast. Called only on an actual flip
/// (the daemon compares the model's sub-state across each
/// event), never per click: repeated RT clicks in the app
/// stay silent, and the toast arrives exactly when the
/// buttons change meaning — the layer-toast precedent. Same
/// proven osd-show path as announce_layer.
fn announce_osk_focus(focus: OskFocus) {
    let text = osk_focus_osd_text(focus == OskFocus::Keyboard);
    noctalia_msg(&["osd-show", "layers", text]);
}

// wvkbd 0.19.4 (the shipped COPR build) has no SIGRTMIN toggle:
// SIGRTMIN kills it (verified on device Dec 22, 2026, exit
// status 163 in the unit journal). Its real interface is
// --hidden at start, SIGUSR2 to show, SIGUSR1 to hide, so the
// visibility state is tracked here. Spec 6.7's SIGRTMIN note is
// an erratum against the pinned wvkbd.
static OSK_SHOWN: AtomicBool = AtomicBool::new(false);

fn osk_shown() -> bool {
    OSK_SHOWN.load(Ordering::Relaxed)
}

fn set_osk(show: bool) {
    let sig = if show { libc::SIGUSR2 } else { libc::SIGUSR1 };
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for e in entries.flatten() {
            let name = e.file_name();
            let Some(pid) = name.to_str().and_then(|s| s.parse::<i32>().ok()) else {
                continue;
            };
            if let Ok(cmd) = std::fs::read_to_string(e.path().join("comm")) {
                if cmd.trim().starts_with("wvkbd") {
                    unsafe {
                        libc::kill(pid, sig);
                    }
                    OSK_SHOWN.store(show, Ordering::Relaxed);
                }
            }
        }
    }
}

/// Execute the OSK model's effects (spec 6.7 amendment):
/// pointer hops and clicks go through the virtual-pointer
/// actuator (the output extent is the one captured at show
/// time), key synthesis through wtype.
fn exec_osk_effects(effects: Vec<Effect>, extent: (u32, u32)) {
    for e in effects {
        match e {
            Effect::MoveTo(x, y) => tongs::vpointer::move_to(extent, x, y),
            Effect::Click => tongs::vpointer::click(),
            Effect::WindowClick(x, y) => {
                // The witness covers that region: the click
                // goes through its punch-and-replay so the
                // window beneath receives it at the pointer's
                // real position (spec 3.4 T3/T4).
                if !tongs::witness::replay_click(x, y) {
                    eprintln!(
                        "tongs: osk: window click at ({x:.0},{y:.0}) not replayed \
                         (witness not mapped)"
                    );
                }
            }
            Effect::Key(k) => {
                eprintln!("tongs: osk: key: {k}");
                send_key(k);
            }
            Effect::CommitText(text) => {
                eprintln!("tongs: osk: commit: {text:?}");
                send_text(&text);
            }
            Effect::LearnWord(word) => {
                // The caller filters this out for
                // password-purpose fields (spec 3.8); here we
                // just learn it into the local history.
                let mut h = tongs::predict::History::load();
                h.learn(&word);
                h.save();
            }
            Effect::Osd(text) => {
                eprintln!("tongs: osk: osd: {text}");
                noctalia_msg(&["osd-show", "osk", text]);
            }
        }
    }
}

/// Show or hide the OSK and drive step mode with it (spec
/// 6.7.4). Every daemon show/hide path goes through here so the
/// model, the OSK_SHOWN flag and the reconciler never disagree:
/// on show, the grid rectangle is computed from the niri
/// Outputs reply and the pointer actuator is probed; step mode
/// engages only when both succeed. On hide, step state clears.
/// The reconciler is bumped so the profile swap lands
/// immediately.
fn osk_set(shared: &Arc<Mutex<Shared>>, signal: &Arc<ReconSignal>, show: bool) {
    osk_set_src(shared, signal, show, false);
}

/// Recompute the OSK rectangle after a mid-show dock change
/// (the Move toggle): the model adopts the new rectangle and
/// the witness re-maps around it. The own surface re-anchors
/// from the daemon's state sync on its own cadence.
fn refresh_osk_rect(shared: &Arc<Mutex<Shared>>) {
    let (height, dock_top) = match shared.lock() {
        Ok(s) => (s.osk_height, s.osk.dock_top()),
        Err(_) => return,
    };
    let (rect, extent) = match NiriClient::from_env()
        .and_then(|n| n.outputs())
        .ok()
        .and_then(|o| tongs::osk::osk_rect(&o, height, dock_top))
    {
        Some(v) => v,
        None => return,
    };
    if let Ok(mut sh) = shared.lock() {
        sh.osk.update_rect(rect);
        sh.osk_extent = extent;
    }
    tongs::witness::show(rect, extent);
}

/// Build the own-surface state line from the model (see
/// oskown.rs for the protocol). Candidates are computed
/// here, never for password-purpose fields (spec 3.8).
fn osk_surface_state(sh: &Shared) -> String {
    let osk = &sh.osk;
    let layer = match osk.layer() {
        tongs::osk::Layer::Landscape => "Landscape",
        tongs::osk::Layer::Special => "Special",
        tongs::osk::Layer::Emoji => "Emoji",
        tongs::osk::Layer::Unmodelled => "Landscape",
    };
    let (row, col) = osk.cell();
    let h = osk.rect().map(|r| r.h as u32).unwrap_or(0);
    let cands = if sh.im_password || !osk.own_surface() {
        String::new()
    } else {
        let hist = tongs::predict::History::load();
        tongs::predict::candidates(osk.current_word(), &hist, 3).join(",")
    };
    let popup = match osk.alt_popup() {
        Some(p) => format!("{}:{}", p.index, p.options.join(",")),
        None => "-".to_string(),
    };
    format!(
        "state shown={} h={} dock={} layer={} cell={},{} shift={} caps={} word={} cands={} popup={}",
        if osk.shown { 1 } else { 0 },
        h,
        if osk.dock_top() { "top" } else { "bottom" },
        layer,
        row,
        col,
        if osk.shift_armed() { 1 } else { 0 },
        if osk.caps_latched() { 1 } else { 0 },
        osk.current_word(),
        cands,
        popup,
    )
}

/// One line from the own surface: hover/tap reports in
/// surface-local coordinates, converted to output
/// coordinates through the model's rectangle.
fn handle_surface_line(shared: &Arc<Mutex<Shared>>, line: &str) {
    let mut parts = line.split_whitespace();
    let kind = parts.next().unwrap_or("");
    let now = Instant::now();
    match kind {
        "ready" => {
            eprintln!("tongs: oskown: surface ready");
            // A (re)spawned surface starts from its default
            // state and the ticker only sends on change, so
            // hand it the current state unconditionally —
            // without this, a respawned surface never learns
            // the OSK is up (device-caught Dec 31, 2026).
            if let Ok(sh) = shared.lock() {
                if sh.osk_own_surface {
                    let line = if sh.osk.shown {
                        osk_surface_state(&sh)
                    } else {
                        "state shown=0".to_string()
                    };
                    tongs::oskown::send_state(&line);
                }
            }
        }
        "popup_pick" | "cand_pick" => {
            let Ok(idx) = parts.next().unwrap_or("").parse::<usize>() else {
                return;
            };
            let (effects, extent) = match shared.lock() {
                Ok(mut sh) => {
                    let fx = if kind == "popup_pick" {
                        sh.osk.popup_pick(idx)
                    } else if sh.im_password {
                        Vec::new()
                    } else {
                        let hist = tongs::predict::History::load();
                        let cands = tongs::predict::candidates(
                            sh.osk.current_word(),
                            &hist,
                            3,
                        );
                        match cands.get(idx) {
                            Some(c) => {
                                let c = c.clone();
                                sh.osk.accept_candidate(&c)
                            }
                            None => Vec::new(),
                        }
                    };
                    (fx, sh.osk_extent)
                }
                Err(_) => return,
            };
            exec_osk_effects(effects, extent);
        }
        "hover" | "tap" => {
            let (Ok(x), Ok(y)) = (
                parts.next().unwrap_or("").parse::<f64>(),
                parts.next().unwrap_or("").parse::<f64>(),
            ) else {
                return;
            };
            let (effects, extent) = match shared.lock() {
                Ok(mut sh) => {
                    let Some(rect) = sh.osk.rect() else {
                        return;
                    };
                    let gpos = (rect.x + x, rect.y + y);
                    let fx = if kind == "hover" {
                        sh.osk.pointer_surface(gpos, now);
                        Vec::new()
                    } else {
                        let mut fx = sh.osk.surface_tap(gpos, now);
                        if sh.im_password {
                            fx.retain(|e| {
                                !matches!(e, Effect::LearnWord(_))
                            });
                        }
                        fx
                    };
                    (fx, sh.osk_extent)
                }
                Err(_) => return,
            };
            exec_osk_effects(effects, extent);
        }
        _ => {}
    }
}

/// `osk_set` with provenance: `auto` is true only for the
/// input-method bridge's own transitions, so the tracker's
/// ownership record (which shows a blur may hide) stays exact —
/// every manual path revokes auto ownership (see imbridge).
fn osk_set_src(
    shared: &Arc<Mutex<Shared>>,
    signal: &Arc<ReconSignal>,
    show: bool,
    auto: bool,
) {
    if show == osk_shown() {
        return;
    }
    let own_surface = shared
        .lock()
        .map(|s| s.osk_own_surface)
        .unwrap_or(false);
    if show {
        if own_surface {
            // The own surface replaces wvkbd: the shown flag
            // is ours to keep (set_osk only sets it when it
            // finds a wvkbd to signal), and the surface
            // process is spawned/connected via oskown.
            OSK_SHOWN.store(true, Ordering::Relaxed);
            tongs::oskown::ensure_started();
        } else {
            set_osk(true);
        }
        let (height, dock_top) = shared
            .lock()
            .map(|s| (s.osk_height, s.osk.dock_top()))
            .unwrap_or((tongs::osk::DEFAULT_OSK_HEIGHT, false));
        let (rect, extent) = match NiriClient::from_env()
            .and_then(|n| n.outputs())
            .ok()
            .and_then(|o| tongs::osk::osk_rect(&o, height, dock_top))
        {
            Some((r, size)) => (Some(r), size),
            None => (None, (0, 0)),
        };
        let probe_ok = rect.is_some() && tongs::vpointer::probe(extent);
        let witness_rect = rect;
        let (effects, engaged, gen) = match shared.lock() {
            Ok(mut sh) => {
                sh.osk_extent = extent;
                sh.osk_gen += 1;
                let gen = sh.osk_gen;
                let output = match rect {
                    Some(_) if extent != (0, 0) => {
                        Some((extent.0 as f64, extent.1 as f64))
                    }
                    _ => None,
                };
                sh.osk.set_own_surface(own_surface);
                let fx = sh.osk.on_show(rect, probe_ok, output);
                (fx, sh.osk.step_active, Some(gen))
            }
            Err(_) => (Vec::new(), false, None),
        };
        eprintln!(
            "tongs: osk: shown; step mode {}",
            if engaged { "engaged" } else { "off (probe or outputs)" }
        );
        exec_osk_effects(effects, extent);
        // The pointer witness maps for exactly this show's
        // lifetime (spec 3.3 S1): it is what makes the
        // pointer's position over the app region — and with
        // it, position-routed RT — real. If it cannot map,
        // no events arrive and the model degrades to the
        // cell on its own (the witness thread journals its
        // own failures).
        if let Some(r) = witness_rect {
            tongs::witness::show(r, extent);
        }
        // The hop just issued cannot be trusted: it is sent
        // before the reconciler's InputPlumber profile swap
        // (measured at ~140 ms after the show) and before
        // wvkbd's surface settles, and a motion sent in that
        // window does not survive — after a show the pointer
        // is found at its pre-show position, so the first
        // confirm clicked whatever key it had been resting on
        // (Dec 28, 2026; hops issued after the swap land
        // exactly). Confirm re-asserts the cell before
        // clicking, so typing is correct regardless; this
        // repair thread restores the visible resting highlight
        // once the swap has actually landed.
        if engaged && !own_surface {
            if let Some(gen) = gen {
                spawn_osk_hop_repair(Arc::clone(shared), gen);
            }
        }
    } else {
        if own_surface {
            OSK_SHOWN.store(false, Ordering::Relaxed);
            // The ticker's state sync sends shown=0 (it is
            // the only sender; see the sync block).
        } else {
            set_osk(false);
        }
        tongs::witness::hide();
        if let Ok(mut sh) = shared.lock() {
            sh.osk_gen += 1;
            sh.osk.on_hide();
        }
        eprintln!("tongs: osk: hidden");
    }
    if let Ok(mut sh) = shared.lock() {
        sh.im.note_transition(show, auto);
    }
    signal.bump();
}

/// One-shot repair of the show-time pointer hop (see osk_set):
/// wait until InputPlumber reports the osk profile on the
/// composite device (3 s timeout), then re-assert the model's
/// current cell centre as the resting pointer, provided this
/// show is still the live one and step mode is still engaged.
/// Polling the device property (rather than sleeping a fixed
/// delay) keeps the repair on the far side of the swap that
/// eats the original hop.
fn spawn_osk_hop_repair(shared: Arc<Mutex<Shared>>, gen: u64) {
    let spawned = std::thread::Builder::new()
        .name("tongs-osk-hop-repair".into())
        .spawn(move || {
            let ip = InputPlumber::new();
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut observed = false;
            while Instant::now() < deadline {
                let devices = ip.composite_devices().unwrap_or_default();
                if let Some(dev) = devices.first() {
                    if ip.get_profile_name(dev).as_deref()
                        == Some(tongs::mode::PROFILE_OSK)
                    {
                        observed = true;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let (effects, extent) = match shared.lock() {
                Ok(sh) => {
                    if sh.osk_gen != gen || !sh.osk.shown || !sh.osk.step_active {
                        return;
                    }
                    (sh.osk.current_hop(), sh.osk_extent)
                }
                Err(_) => return,
            };
            if !effects.is_empty() {
                eprintln!(
                    "tongs: osk: hop repair: re-asserted the resting hop \
                     (profile swap {})",
                    if observed {
                        "observed"
                    } else {
                        "not observed within 3 s"
                    }
                );
                exec_osk_effects(effects, extent);
            }
        });
    if let Err(e) = spawned {
        eprintln!("tongs: osk: hop repair: cannot spawn thread: {e}");
    }
}

fn osk_toggle(shared: &Arc<Mutex<Shared>>, signal: &Arc<ReconSignal>) {
    osk_set(shared, signal, !osk_shown());
}

/// Open/close state for the stock Noctalia launcher and its OSK
/// pairing (spec 8.1 as amended Dec 24, 2026). Guide toggles the
/// launcher; opening it also raises the OSK so Gabriel can type a
/// search, and closing hides the OSK again — but only when Tongs
/// was the one that raised it (a keyboard he opened himself with
/// View stays up). Pure so the pairing is unit-testable.
#[derive(Debug, Default, Clone, Copy)]
struct LauncherPairing {
    open: bool,
    osk_shown_by_us: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LauncherToggle {
    Open { show_osk: bool },
    Close { hide_osk: bool },
}

impl LauncherPairing {
    fn toggle(&mut self, osk_shown: bool) -> LauncherToggle {
        if self.open {
            self.open = false;
            let hide_osk = self.osk_shown_by_us;
            self.osk_shown_by_us = false;
            LauncherToggle::Close { hide_osk }
        } else {
            self.open = true;
            let show_osk = !osk_shown;
            self.osk_shown_by_us = show_osk;
            LauncherToggle::Open { show_osk }
        }
    }
}

/// The Hearth launcher's window app id (console launcher
/// proposal, Dec 31, 2026).
const HEARTH_APP_ID: &str = "org.blueak.hearth";

/// Guide tap on handheld: toggle the Hearth console launcher
/// (proposal 5, Gabriel's Dec 31, 2026 decision — the stock
/// Noctalia launcher keeps the desktop image only). Hearth is
/// a resident window, so the toggle is focus-based: not
/// running → spawn it; running but unfocused → focus it;
/// focused → FocusWindowPrevious (back to whatever held focus
/// before it; the app stays resident, per proposal 6). If the
/// hearth binary is missing the stock launcher still opens —
/// the front door must never be a dead button.
fn toggle_hearth(shared: &Arc<Mutex<Shared>>, _signal: &Arc<ReconSignal>) {
    let focused = shared
        .lock()
        .ok()
        .and_then(|s| s.focused_app.clone())
        .unwrap_or_default();
    // Find Hearth's window, if it is running.
    let mut hearth_id: Option<u64> = None;
    if let Ok(niri) = NiriClient::from_env() {
        if let Ok(reply) = niri_request_windows(&niri) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(reply.trim()) {
                if let Some(wins) = v
                    .get("Ok")
                    .and_then(|o| o.get("Windows"))
                    .and_then(|w| w.as_array())
                {
                    for w in wins {
                        if w.get("app_id").and_then(|a| a.as_str()) == Some(HEARTH_APP_ID) {
                            hearth_id = w.get("id").and_then(|i| i.as_u64());
                        }
                    }
                }
            }
        }
    }
    match hearth_id {
        Some(id) => {
            if let Ok(niri) = NiriClient::from_env() {
                if focused == HEARTH_APP_ID {
                    let _ = niri.action("FocusWindowPrevious", None);
                } else {
                    let _ = niri.focus_window(id);
                }
            }
        }
        None => {
            // Detached spawn, never waited on: a
            // `systemd-run --scope` + status() couples this
            // call to the app's whole lifetime (and to the
            // caller's session), and the first device run
            // failed exactly there — the scope started, the
            // wait reported failure, and the fallback opened
            // the stock launcher over a running Hearth
            // (Dec 31, 2026). spawn_detached is the library
            // launch's own idiom.
            let spawned =
                tongs::library::spawn_detached(&["hearth".to_string()], None).is_ok();
            if !spawned {
                eprintln!("tongs: guide tap: hearth spawn failed; stock launcher fallback");
                toggle_stock_launcher(shared, _signal);
            }
        }
    }
}

/// Guide press: toggle the stock Noctalia launcher, paired with
/// the OSK as described on LauncherPairing. Explicit panel-open /
/// panel-close (not panel-toggle) because Tongs owns the state.
fn toggle_stock_launcher(shared: &Arc<Mutex<Shared>>, signal: &Arc<ReconSignal>) {
    let step = match shared.lock() {
        Ok(mut sh) => sh.launcher.toggle(osk_shown()),
        Err(_) => return,
    };
    match step {
        LauncherToggle::Open { show_osk } => {
            noctalia_msg(&["panel-open", "launcher"]);
            if show_osk {
                osk_set(shared, signal, true);
            }
        }
        LauncherToggle::Close { hide_osk } => {
            noctalia_msg(&["panel-close", "launcher"]);
            if hide_osk {
                osk_set(shared, signal, false);
            }
        }
    }
}

/// Synthesize one key tap with wtype (a virtual-keyboard
/// client, like wvkbd). InputPlumber's SendEvent is polkit-blocked
/// for the daemon's own use, and the shell profile no longer maps
/// X to a key at all, so X's Backspace and the OSK model's
/// synthesized keys (Return, Space, caret arrows) live here.
/// Keysym spelling verified on device Dec 24, 2026: "BackSpace"
/// (the launcher search test deleted exactly one character).
/// Map a model key label to the X keysym name wtype wants.
/// Labels are display names from the OSK tables; single letters
/// and digits are already valid keysyms and pass through, but
/// named keys and every punctuation label differ. A label that
/// passes through unmapped and is not a keysym name makes
/// wtype fail silently and the press delivers nothing — the
/// own-surface matrix on Jan 1, 2027 caught exactly that for
/// Esc and the ' / - , . keys (fixed below, with the Special
/// layer's punctuation swept in the same pass).
fn keysym_for(label: &str) -> &str {
    match label {
        "Backspace" => "BackSpace",
        "Enter" => "Return",
        "Space" => "space",
        "CapsLock" => "Caps_Lock",
        "Ctrl" => "Control_L",
        "Alt" => "Alt_L",
        "Super" => "Super_L",
        "AltGr" => "ISO_Level3_Shift",
        "Compose" => "Multi_key",
        "Del" => "Delete",
        "PageUp" => "Page_Up",
        "PageDown" => "Page_Down",
        "Esc" => "Escape",
        "'" => "apostrophe",
        "/" => "slash",
        "-" => "minus",
        "," => "comma",
        "." => "period",
        "`" => "grave",
        "=" => "equal",
        "[" => "bracketleft",
        "]" => "bracketright",
        "\\" => "backslash",
        ";" => "semicolon",
        "<" => "less",
        ">" => "greater",
        other => other,
    }
}

fn send_key(keysym: &str) {
    let keysym = keysym_for(keysym);
    let _ = std::process::Command::new("wtype")
        .args(["-k", keysym])
        .status();
}

/// Type a string of text (emoji, alternates, candidates)
/// through ydotool, the same daemon the pointer actuator
/// uses. Best-effort: a missing ydotoold just drops the text.
fn send_text(text: &str) {
    if text.is_empty() {
        return;
    }
    let sock = std::env::var("YDOTOOL_SOCKET")
        .unwrap_or_else(|_| "/tmp/.ydotool_socket".to_string());
    let _ = std::process::Command::new("ydotool")
        .env("YDOTOOL_SOCKET", sock)
        .args(["type", "--", text])
        .status();
}

/// Hold detection for L3 (spec 8.8, Dec 28, 2026). InputPlumber
/// 0.86.1 has no long-press concept, so the shell profile maps L3
/// to dbus ui_l3 and Tongs splits the press by duration: a release
/// under the threshold is the tap action; holding past it fires
/// once and swallows the release. (X used this machinery until
/// the OSK amendment; X's tap/hold semantics now live in the OSK
/// model, which never lets a hold toggle the keyboard — Q5.)
/// Pure and unit-testable; the watcher supplies the clock and the
/// timer.
const X_HOLD_THRESHOLD: Duration = Duration::from_millis(450);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum XRelease {
    /// Released before the threshold: emit a Backspace tap.
    Tap,
    /// The hold already fired: swallow the release.
    Swallow,
}

#[derive(Debug, Default, Clone, Copy)]
struct XHold {
    pressed_at: Option<Instant>,
    fired: bool,
}

impl XHold {
    fn press(&mut self, now: Instant) {
        self.pressed_at = Some(now);
        self.fired = false;
    }

    /// True between a press and its release. The ui_layer
    /// router uses it to send a release to the L3 split when
    /// the matching press armed it, even if the layer index
    /// has since moved (the hold itself entered layer 1).
    fn is_armed(&self) -> bool {
        self.pressed_at.is_some()
    }

    /// Timer poll while held: returns true exactly once, at the
    /// first poll at or past the threshold.
    fn poll(&mut self, now: Instant) -> bool {
        if !self.fired
            && self
                .pressed_at
                .is_some_and(|t| now.duration_since(t) >= X_HOLD_THRESHOLD)
        {
            self.fired = true;
            true
        } else {
            false
        }
    }

    fn release(&mut self) -> Option<XRelease> {
        self.pressed_at.take()?;
        let fired = std::mem::replace(&mut self.fired, false);
        Some(if fired {
            XRelease::Swallow
        } else {
            XRelease::Tap
        })
    }
}

/// One ui_action press or release: X in the shell, keys and OSK
/// profiles. The OSK model owns the semantics (spec 6.7
/// amendment): a tap is a Backspace in both modes; while the OSK
/// is up, holding past the repeat delay repeats Backspace (driven
/// by the daemon tick); in shell mode a hold does nothing. X
/// never shows or hides the OSK (Q5). Shell mode only: in game
/// mode the game profile maps West to the pad itself and
/// ui_action does not arrive.
fn handle_x_action(shared: &Arc<Mutex<Shared>>, value: f64) {
    let now = Instant::now();
    if value >= 0.5 {
        if let Ok(mut sh) = shared.lock() {
            if sh.mode == Mode::Shell {
                sh.osk.x_press(now);
            }
        }
    } else {
        let (effects, extent) = match shared.lock() {
            Ok(mut sh) if sh.mode == Mode::Shell => {
                (sh.osk.x_release(now), sh.osk_extent)
            }
            _ => (Vec::new(), (0, 0)),
        };
        exec_osk_effects(effects, extent);
    }
}

/// One ui_osk_* event from the niello-osk profile (spec 6.7
/// amendment): the left stick's direction events carry the
/// deflection along that direction (the model engages at
/// 0.35, steps on engage, and repeats via the tick at a
/// deflection-proportional rate; the D-pad is plain arrow
/// keys in the profile and never reaches here); the
/// single-shot button actions (confirm, shift, enter,
/// space, layer) fire on the rising edge only, gated by the
/// model's shot_edge — a press is a level, not an edge, and the
/// analog triggers stream value updates while held, so firing
/// on every value >= 0.5 typed the highlighted key once per
/// streamed event (Dec 28, 2026). Dismiss is an action on the
/// daemon, not a model effect.
///
/// The stick's step events also route here, under
/// InputPlumber's built-in directional names (ui_up /
/// ui_down / ui_left / ui_right): those are the ONLY names an
/// axis source can reach a daemon with, because the dbus
/// target unpacks an axis Vector2 value only for the four
/// built-in actions — custom names are silently dropped
/// inside InputPlumber 0.86.1 (root-caused Dec 29, 2026; see
/// osk.rs stick_event). Two profiles map an axis to them:
/// niello-osk (while the OSK is up, the model steps the
/// keyboard) and, since Dec 31, 2026, niello-shell (while the
/// OSK is down, the scroll engine in scroll.rs turns the same
/// stream into pointer scroll). Both consumers are fed on
/// every event; each gates itself — the model on step mode,
/// the engine on the ticker's arbitration gate — so the
/// stream has exactly one live consumer at a time.
/// The focus-flip toast machinery below fires on the flips
/// the witness-era state machine makes (see osk.rs OskFocus).
fn handle_osk_event(
    shared: &Arc<Mutex<Shared>>,
    signal: &Arc<ReconSignal>,
    event: &str,
    value: f64,
) {
    let now = Instant::now();
    let press = value >= 0.5;
    if event == "ui_osk_dismiss" {
        if press {
            // An open alternates popup eats the first B:
            // closing a popup must not also dismiss the
            // keyboard under it.
            let consumed = shared
                .lock()
                .map(|mut sh| sh.osk.close_popup())
                .unwrap_or(false);
            if !consumed {
                osk_set(shared, signal, false);
            }
        }
        return;
    }
    let (effects, extent, flip) = match shared.lock() {
        Ok(mut sh) => {
            let focus_before = sh.osk.focus();
            // The scroll engine tracks the same deflection
            // stream (Dec 31, 2026); it only acts while the
            // ticker's gate is open (OSK down), so feeding it
            // here is unconditional.
            match event {
                "ui_up" => sh.scroll.event(Dir::Up, value, now),
                "ui_down" => sh.scroll.event(Dir::Down, value, now),
                "ui_left" => sh.scroll.event(Dir::Left, value, now),
                "ui_right" => sh.scroll.event(Dir::Right, value, now),
                _ => {}
            }
            let fx = match event {
                "ui_up" => sh.osk.stick_event(Dir::Up, value, now),
                "ui_down" => sh.osk.stick_event(Dir::Down, value, now),
                "ui_left" => sh.osk.stick_event(Dir::Left, value, now),
                "ui_right" => sh.osk.stick_event(Dir::Right, value, now),
                "ui_osk_confirm" => {
                    if sh.osk.shot_edge(Shot::Confirm, value) {
                        eprintln!("tongs: osk: shot: confirm");
                        let fx = sh.osk.confirm_press();
                        // Arm the long-press alternates timer
                        // (own surface; a no-op otherwise).
                        sh.osk.rt_pressed(now);
                        fx
                    } else if !press {
                        // Release commits an open alternates
                        // popup's selection.
                        sh.osk.rt_released(now)
                    } else {
                        Vec::new()
                    }
                }
                "ui_osk_shift" => {
                    if sh.osk.shot_edge(Shot::Shift, value) {
                        eprintln!("tongs: osk: shot: shift");
                        sh.osk.shift(now)
                    } else {
                        Vec::new()
                    }
                }
                "ui_osk_enter" => {
                    if sh.osk.shot_edge(Shot::Enter, value) {
                        eprintln!("tongs: osk: shot: enter");
                        sh.osk.enter()
                    } else {
                        Vec::new()
                    }
                }
                "ui_osk_space" => {
                    if sh.osk.shot_edge(Shot::Space, value) {
                        eprintln!("tongs: osk: shot: space");
                        sh.osk.space()
                    } else {
                        Vec::new()
                    }
                }
                "ui_osk_layer" => {
                    // Hold detection for the Move dock toggle:
                    // a press records the time and spawns the
                    // checker; a release clears it. The tap
                    // still cycles the layer via shot_edge.
                    if press {
                        sh.osk_layer_press = Some(now);
                        let chk = shared.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(450));
                            let toggled = match chk.lock() {
                                Ok(mut sh) => {
                                    let held = sh
                                        .osk_layer_press
                                        .map(|t| {
                                            Instant::now().duration_since(t)
                                                >= Duration::from_millis(450)
                                        })
                                        .unwrap_or(false);
                                    if held {
                                        sh.osk_layer_press = None;
                                        Some(sh.osk.toggle_dock())
                                    } else {
                                        None
                                    }
                                }
                                Err(_) => None,
                            };
                            if let Some(top) = toggled {
                                eprintln!(
                                    "tongs: osk: dock -> {} (layer-key hold)",
                                    if top { "top" } else { "bottom" }
                                );
                                if osk_shown() {
                                    refresh_osk_rect(&chk);
                                }
                            }
                        });
                    } else {
                        sh.osk_layer_press = None;
                    }
                    if sh.osk.shot_edge(Shot::Layer, value) {
                        eprintln!("tongs: osk: shot: layer");
                        sh.osk.layer_key()
                    } else {
                        Vec::new()
                    }
                }
                "ui_osk_caret_left" => {
                    if press {
                        sh.osk.caret_press(true, now)
                    } else {
                        sh.osk.caret_release(true);
                        Vec::new()
                    }
                }
                "ui_osk_caret_right" => {
                    if press {
                        sh.osk.caret_press(false, now)
                    } else {
                        sh.osk.caret_release(false);
                        Vec::new()
                    }
                }
                _ => Vec::new(),
            };
            let focus_after = sh.osk.focus();
            let flip = (focus_after != focus_before).then_some(focus_after);
            // Password-purpose fields never teach the
            // predictor (spec 3.8).
            let mut fx = fx;
            if sh.im_password {
                fx.retain(|e| !matches!(e, Effect::LearnWord(_)));
            }
            (fx, sh.osk_extent, flip)
        }
        Err(_) => return,
    };
    exec_osk_effects(effects, extent);
    // A logical focus flip (Dec 29, 2026) is journaled and
    // toasted — on the transition only, so the feedback can't
    // get chatty (see announce_osk_focus).
    if let Some(focus) = flip {
        eprintln!(
            "tongs: osk: focus -> {}",
            if focus == OskFocus::Keyboard {
                "keyboard"
            } else {
                "window"
            }
        );
        announce_osk_focus(focus);
    }
    // A confirm can suspend step mode (the Emoji key leaves the
    // modelled layers); bump so the reconciler restores the
    // layer/mode profile even though the OSK is still up.
    signal.bump();
}

/// One observation from the pointer witness (witness.rs):
/// feed it to the OSK model. Motion only updates the tracked
/// position (it never flips focus, spec 3.4 T13/T14); a press
/// or tap the witness already replayed into the window flips
/// logical focus to Window, with the same transition-only
/// toast as the pad path.
fn handle_witness_event(shared: &Arc<Mutex<Shared>>, event: tongs::witness::WitnessEvent) {
    use tongs::witness::WitnessEvent;
    let now = Instant::now();
    match event {
        WitnessEvent::Moved(x, y) => {
            if let Ok(mut sh) = shared.lock() {
                sh.osk.pointer_moved((x, y), now);
            }
        }
        WitnessEvent::Left(x, y) => {
            if let Ok(mut sh) = shared.lock() {
                sh.osk.pointer_crossed((x, y), now);
            }
        }
        WitnessEvent::Pressed(x, y) | WitnessEvent::TouchTap(x, y) => {
            let flip = match shared.lock() {
                Ok(mut sh) => {
                    let before = sh.osk.focus();
                    sh.osk.witness_pressed((x, y));
                    let after = sh.osk.focus();
                    (after != before).then_some(after)
                }
                Err(_) => None,
            };
            if let Some(focus) = flip {
                eprintln!("tongs: osk: focus -> window (witness press)");
                announce_osk_focus(focus);
            }
        }
    }
}

/// Translate one of InputPlumber's fixed DBus vocabulary
/// names back to the OSK's internal event name (Jan 1, 2027).
///
/// InputPlumber 0.86.1's DBus target device can only emit the
/// names in its built-in vocabulary — the set its
/// TargetCapabilities property advertises (ui_accept, ui_back,
/// ui_context, ui_option, ui_l1, ui_l2, ui_r1, ui_r2, ui_l3,
/// ui_action, ui_guide, ui_quick, ui_osk, the stick's
/// ui_up/down/left/right, ...). A profile target named
/// anything else (the ui_osk_* names this daemon uses
/// internally) loads without error but is never emitted: no
/// signal, no log, the button is simply dead on the physical
/// path. That is why the whole niello-osk badge row (LT, RT,
/// A, B, Y, Menu, LB, RB) did nothing on real hardware while
/// the stick (built-in names) and X (ui_action) worked, and
/// why every injection-hook proof passed — the hook feeds the
/// daemon's dispatch directly and never crosses InputPlumber.
/// The OSK profile therefore emits the vocabulary names for
/// the badge buttons, and they are translated back here, but
/// only while the OSK is shown: with the OSK down those names
/// keep their fall-through routing for other profiles, and
/// the only profile that emits them is niello-osk, which the
/// reconciler applies exactly while the OSK is up. Pure, so
/// the mapping is unit-testable without a bus.
fn osk_vocab_event(event: &str) -> Option<&'static str> {
    Some(match event {
        "ui_l2" => "ui_osk_shift",
        "ui_r2" => "ui_osk_confirm",
        "ui_accept" => "ui_osk_enter",
        "ui_back" => "ui_osk_dismiss",
        "ui_context" => "ui_osk_space",
        "ui_option" => "ui_osk_layer",
        "ui_l1" => "ui_osk_caret_left",
        "ui_r1" => "ui_osk_caret_right",
        _ => return None,
    })
}

/// Route one pad event into the OSK machinery: ui_action (X),
/// every ui_osk_* event, the four built-in directional
/// names (ui_up / ui_down / ui_left / ui_right) that carry the
/// left stick's steps, and — while the OSK is shown — the
/// InputPlumber vocabulary names the OSK profile's badge
/// buttons emit (see osk_vocab_event). Returns true when the
/// event was consumed. Used by the InputPlumber watcher and
/// by the daemon's OskEvent D-Bus method, which exists so the
/// step-mode path can be exercised and verified without a
/// physical pad.
fn handle_pad_osk_event(
    shared: &Arc<Mutex<Shared>>,
    signal: &Arc<ReconSignal>,
    event: &str,
    value: f64,
) -> bool {
    let event = if osk_shown() {
        osk_vocab_event(event).unwrap_or(event)
    } else {
        event
    };
    if event == "ui_action" {
        handle_x_action(shared, value);
        true
    } else if event.starts_with("ui_osk_")
        || matches!(event, "ui_up" | "ui_down" | "ui_left" | "ui_right")
    {
        handle_osk_event(shared, signal, event, value);
        true
    } else {
        false
    }
}

/// One ui_l3 press or release (spec 8.8, Dec 28, 2026). The
/// shell profile maps L3 to dbus ui_l3 and Tongs splits the
/// press by duration, exactly like X: a release under the
/// threshold closes the focused window (niri CloseWindow, the
/// pad's answer to Mod+Backslash for windows like Iron that
/// have no close button); holding past it enters the keys
/// layer and swallows the release. Shell mode only.
fn handle_l3_action(shared: &Arc<Mutex<Shared>>, signal: &Arc<ReconSignal>, value: f64) {
    if value >= 0.5 {
        l3_press(shared, signal);
    } else {
        l3_release(shared);
    }
}

/// The press half of the L3 split: record the press and spawn
/// the threshold timer that enters the keys layer on a hold.
/// Shared by ui_l3 (the shell and OSK profiles' L3) and by
/// ui_layer at layer 0 (the keys scheme's L3 when that scheme
/// is the resolved base — Iron, Hearth): one physical button
/// and one hold state, so a press/release pair split across a
/// profile swap (the OSK showing mid-press, say) still
/// resolves as a single gesture.
fn l3_press(shared: &Arc<Mutex<Shared>>, signal: &Arc<ReconSignal>) {
    let armed = match shared.lock() {
        Ok(mut sh) if sh.mode == Mode::Shell => {
            sh.l3_hold.press(Instant::now());
            true
        }
        _ => false,
    };
    if armed {
        let shared = shared.clone();
        let signal = signal.clone();
        std::thread::spawn(move || {
            std::thread::sleep(X_HOLD_THRESHOLD);
            let (fired, entered) = match shared.lock() {
                Ok(mut sh) => {
                    let past = sh.mode == Mode::Shell && sh.l3_hold.poll(Instant::now());
                    let entered = past && sh.layer == 0;
                    if entered {
                        sh.layer = 1;
                    }
                    (past && sh.layer != 0, entered)
                }
                Err(_) => (false, false),
            };
            if fired {
                eprintln!("tongs: keys layer: on (L3 hold)");
                signal.bump();
                if entered {
                    announce_layer(1);
                }
            }
        });
    }
}

/// The release half of the L3 split: a release under the hold
/// threshold closes the focused window (niri CloseWindow); a
/// release after the hold fired is swallowed.
fn l3_release(shared: &Arc<Mutex<Shared>>) {
    let (release, in_shell) = match shared.lock() {
        Ok(mut sh) => (sh.l3_hold.release(), sh.mode == Mode::Shell),
        Err(_) => (None, false),
    };
    if in_shell && release == Some(XRelease::Tap) {
        match NiriClient::from_env().and_then(|n| n.close_window(None)) {
            Ok(()) => eprintln!("tongs: bind action: niri:CloseWindow fired (L3 tap)"),
            Err(e) => eprintln!("tongs: L3 tap close-window failed: {e}"),
        }
    }
}

/// One ui_guide press or release (library home Option C,
/// library-home-options.md Q3, Dec 28, 2026). InputPlumber has
/// no long-press, so Tongs splits Guide by duration with the
/// same XHold machinery as L3: a release under the threshold is
/// the tap — since Dec 31, 2026 the Hearth console launcher
/// (console launcher proposal 5; it was the stock launcher
/// toggle under Gabriel's Dec 24, 2026 decision) — while
/// holding past it opens the Recents panel
/// (akinus/niello-handheld:recents) once and swallows the
/// release. The quick settings panel carries the
/// same Recents surface as a button, for discoverability.
/// Shell mode only: in game mode the game profile maps Guide
/// to the pad itself and ui_guide does not arrive.
fn handle_guide_event(shared: &Arc<Mutex<Shared>>, signal: &Arc<ReconSignal>, value: f64) {
    if value >= 0.5 {
        let armed = match shared.lock() {
            Ok(mut sh) if sh.mode == Mode::Shell => {
                sh.guide_hold.press(Instant::now());
                true
            }
            _ => false,
        };
        if armed {
            let shared = shared.clone();
            std::thread::spawn(move || {
                std::thread::sleep(X_HOLD_THRESHOLD);
                let fired = match shared.lock() {
                    Ok(mut sh) => {
                        sh.mode == Mode::Shell && sh.guide_hold.poll(Instant::now())
                    }
                    Err(_) => false,
                };
                if fired {
                    eprintln!("tongs: guide hold: opening recents panel");
                    noctalia_panel_toggle("akinus/niello-handheld:recents");
                }
            });
        }
    } else {
        let (release, in_shell) = match shared.lock() {
            Ok(mut sh) => (sh.guide_hold.release(), sh.mode == Mode::Shell),
            Err(_) => (None, false),
        };
        if in_shell && release == Some(XRelease::Tap) {
            toggle_hearth(shared, signal);
        }
    }
}

/// One ui_layer / ui_layer_next event (spec 8.8): ui_layer
/// leaves the keys layers entirely (the keys profiles' L3),
/// ui_layer_next advances one layer and wraps past the last
/// back to base (the keys profiles' Menu). Since the per-app
/// profiles rebase (Dec 29, 2026), ui_layer_next at layer 0
/// ENTERS the excursion stack at layer 1: a tuned profile
/// sitting at base (Iron, say) binds Menu to ui_layer_next,
/// and that press must go somewhere — before the rebase the
/// stack was only reachable from niello-shell's L3 hold, and
/// a base profile that was not niello-shell had no way in.
/// (When the base IS niello-keys, layer 1 is the same scheme;
/// the press is spent, the next one advances — the stack's
/// profiles are fixed, only the base became per-app.)
/// The reconciler performs the actual profile swap; this
/// only moves the index, bumps it, and fires the layer-change
/// toast. Returns true when the event was one of the two
/// (consumed), whether or not it changed anything. Used by
/// the InputPlumber watcher and by the OskEvent D-Bus
/// verification hook, so the layer path can be exercised
/// without a physical pad.
///
/// ui_layer at layer 0 is NOT an exit — there is no layer to
/// leave. It is a base profile's L3 (the keys scheme serving
/// as an app's base, e.g. Iron; Hearth likewise), so it takes
/// the shell L3's tap/hold split instead: tap closes the
/// focused window, hold enters layer 1 (l3_press/l3_release,
/// the same shared hold state ui_l3 uses). Before this, a
/// ui_layer press at layer 0 resolved to nothing, so the
/// pad's close-window binding was dead in exactly the apps
/// whose base is the keys scheme (Gabriel, Jan 1, 2027: L3
/// in Iron cycled the OSK and profiles and closed nothing).
/// At layer >= 1 ui_layer keeps its meaning: exit on press.

/// What one ui_layer event should do, decided purely from
/// the press/release edge, the current layer index, and
/// whether the shared L3 hold is armed. A release pairs with
/// the press that armed the hold, wherever the layer index
/// sits by then (the hold itself may have entered layer 1);
/// an unarmed release is an exit press's other half and does
/// nothing, as releases always did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiLayerRoute {
    /// Press at base: arm the L3 tap/hold split.
    BasePress,
    /// Release with the hold armed: resolve the split.
    BaseRelease,
    /// Press inside an excursion: exit to base (handled by
    /// the caller's original path).
    Exit,
    /// Release with nothing armed: consume, do nothing.
    Nothing,
}

fn ui_layer_route(value: f64, layer: u8, hold_armed: bool) -> UiLayerRoute {
    if value >= 0.5 {
        if layer == 0 {
            UiLayerRoute::BasePress
        } else {
            UiLayerRoute::Exit
        }
    } else if hold_armed {
        UiLayerRoute::BaseRelease
    } else {
        UiLayerRoute::Nothing
    }
}
fn handle_layer_event(
    shared: &Arc<Mutex<Shared>>,
    signal: &Arc<ReconSignal>,
    event: &str,
    value: f64,
) -> bool {
    if event != "ui_layer" && event != "ui_layer_next" {
        return false;
    }
    if event == "ui_layer" {
        let (layer, armed) = match shared.lock() {
            Ok(sh) => (sh.layer, sh.l3_hold.is_armed()),
            Err(_) => (0, false),
        };
        match ui_layer_route(value, layer, armed) {
            UiLayerRoute::BasePress => {
                l3_press(shared, signal);
                return true;
            }
            UiLayerRoute::BaseRelease => {
                l3_release(shared);
                return true;
            }
            UiLayerRoute::Nothing => return true,
            UiLayerRoute::Exit => {}
        }
    }
    if value >= 0.5 {
        let changed_to = match shared.lock() {
            Ok(mut sh) if sh.mode == Mode::Shell => {
                if event == "ui_layer" {
                    if sh.layer == 0 {
                        None
                    } else {
                        sh.layer = 0;
                        Some(sh.layer)
                    }
                } else if sh.layer >= tongs::mode::MAX_LAYER {
                    sh.layer = 0;
                    Some(sh.layer)
                } else {
                    sh.layer += 1;
                    Some(sh.layer)
                }
            }
            _ => None,
        };
        if let Some(layer) = changed_to {
            eprintln!("tongs: keys layer: {event}");
            signal.bump();
            announce_layer(layer);
        }
    }
    true
}

// ── InputPlumber DBus UI events (Guide / Quick / View / X) ──────
//
// In shell mode the shell profile maps Guide to the dbus target
// ui_guide, QuickAccess to ui_quick, View (Select) to ui_osk and
// X to ui_action (niello-shell.yaml).
// InputPlumber 0.86.1's DBus target device emits those as
// InputEvent SIGNALS — interface org.shadowblip.Input.DBusDevice,
// body (event: String, value: f64) — on the SYSTEM bus at the
// target device object path (verified against the v0.86.1 source:
// src/input/target/dbus.rs, src/dbus/interface/target/dbus.rs,
// src/input/event/dbus.rs; signals, not method calls). Nothing
// consumed them, so Guide and Quick Access were dead buttons;
// this subscriber is the consumer.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiAction {
    OpenQuickSettings,
    ToggleOsk,
    Lock,
    Screenshot,
}

/// Map an InputPlumber DBus UI event to a shell action. Only
/// presses (value >= 0.5) act; releases and unknown events are
/// ignored. Pure so the mapping is unit-testable without a bus.
fn ui_event_action(event: &str, value: f64) -> Option<UiAction> {
    if value < 0.5 {
        return None;
    }
    match event {
        // ui_guide is NOT here: Guide is split tap/hold by
        // handle_guide_event (tap = the stock launcher this
        // action used to fire on press, hold = Recents panel).
        "ui_quick" => Some(UiAction::OpenQuickSettings),
        "ui_osk" => Some(UiAction::ToggleOsk),
        // Lock rides ui_r3 since the vocabulary remediation
        // (audit item 4, Jan 1, 2027): ui_lock is not in
        // InputPlumber's vocabulary and could never arrive
        // from the pad. ui_r3 is reserved for it in every
        // translation context (vocab.rs), so this mapping is
        // unambiguous. ui_lock stays as a legacy alias for
        // the OskEvent verification hook, the one path that
        // can still deliver it.
        "ui_r3" => Some(UiAction::Lock),
        "ui_lock" => Some(UiAction::Lock),
        "ui_screenshot" => Some(UiAction::Screenshot),
        _ => None,
    }
}

/// The translation context for one pad event (vocab.rs):
/// derived from the daemon state the reconciler maintains —
/// the keys layer in force, whether a panel is open, and the
/// resolved base profile. The OSK being shown forces Other:
/// while it is up, niello-osk is the applied profile and its
/// badge names belong to the OSK machinery (which runs
/// earlier in dispatch), never to these tables.
fn translation_context(shared: &Arc<Mutex<Shared>>) -> tongs::vocab::Context {
    use tongs::vocab::Context;
    if osk_shown() {
        return Context::Other;
    }
    match shared.lock() {
        Ok(sh) => {
            if sh.mode != Mode::Shell {
                Context::Other
            } else if !sh.panel.is_empty() {
                Context::Panel
            } else if sh.layer >= 2 {
                Context::KeysLayer(sh.layer)
            } else if sh.layer == 1 || sh.resolved.profile == tongs::mode::LAYER_PROFILES[1] {
                Context::KeysBase
            } else if sh.resolved.profile == "niello-hearth" {
                Context::Hearth
            } else {
                Context::ShellDerived
            }
        }
        Err(_) => Context::Other,
    }
}

/// Emit one key by xkb keysym, verbatim (no keysym_for label
/// mapping): the vocabulary tables carry real keysyms
/// (Return, Page_Down, Menu) for the daemon-mediated keys.
fn send_key_direct(keysym: &str) {
    let _ = std::process::Command::new("wtype")
        .args(["-k", keysym])
        .status();
}

/// Emit a modifier chord by xkb names: modifiers down, key,
/// modifiers up (wtype -M/-m), the daemon-mediated form of
/// the trigger bindings (audit item 9).
fn send_chord(mods: &[&str], keysym: &str) {
    let mut cmd = std::process::Command::new("wtype");
    for m in mods {
        cmd.args(["-M", m]);
    }
    cmd.args(["-k", keysym]);
    for m in mods.iter().rev() {
        cmd.args(["-m", m]);
    }
    let _ = cmd.status();
}

/// One pad UI event, fully dispatched. THE entry point for
/// both the InputPlumber watcher (the physical path) and the
/// OskEvent D-Bus verification hook, so the two can never
/// drift apart. Order: press-to-capture (its profile replaces
/// every other mapping while it runs), the OSK machinery, L3,
/// Guide, the gated vocabulary translations (audit items 1,
/// 2, 5 and 9), layer navigation, catalogue actions, and the
/// shell fallthrough actions.
fn dispatch_ui_event(
    shared: &Arc<Mutex<Shared>>,
    signal: &Arc<ReconSignal>,
    event: &str,
    value: f64,
) {
    // Press-to-capture events (vocabulary names under the
    // capture profile, binds::CAPTURE_EVENTS) are checked
    // first: while a capture runs, a press must complete the
    // capture and nothing else.
    let captured = match shared.lock() {
        Ok(mut sh) => sh.capture.on_event(event, value),
        Err(_) => false,
    };
    if captured {
        eprintln!("tongs: capture: identified {event}");
        signal.bump();
        return;
    }
    // X (ui_action) and the OSK step-mode events (ui_osk_*)
    // are press/release pairs routed into the OSK machinery;
    // see handle_pad_osk_event.
    if handle_pad_osk_event(shared, signal, event, value) {
        return;
    }
    // L3 is the same shape (tap = close window, hold = keys
    // layer); see handle_l3_action (spec 8.8).
    if event == "ui_l3" {
        handle_l3_action(shared, signal, value);
        return;
    }
    // Guide likewise (tap = launcher, hold = Recents panel);
    // see handle_guide_event.
    if event == "ui_guide" {
        handle_guide_event(shared, signal, value);
        return;
    }
    // The gated vocabulary translations: free names carrying
    // per-profile meanings (shell D-Pad/Menu, the keys
    // scheme's layer controls, layers 2–4's action sets, the
    // daemon-mediated trigger keys). A translated event is
    // consumed here, press edge only for actions and keys;
    // layer controls keep their press/release split inside
    // handle_layer_event.
    match tongs::vocab::translate(translation_context(shared), event) {
        Some(tongs::vocab::Translated::Event(name)) => {
            if name == "ui_layer" || name == "ui_layer_next" {
                handle_layer_event(shared, signal, name, value);
            } else if value >= 0.5 {
                if let Some(entry) = tongs::actions::by_event(name) {
                    execute_action(entry);
                }
            }
            return;
        }
        Some(tongs::vocab::Translated::Key(keysym)) => {
            if value >= 0.5 {
                send_key_direct(keysym);
            }
            return;
        }
        Some(tongs::vocab::Translated::Chord(mods, keysym)) => {
            if value >= 0.5 {
                send_chord(mods, keysym);
            }
            return;
        }
        None => {}
    }
    // Keys-layer navigation (spec 8.8): ui_layer /
    // ui_layer_next, for events no translation claimed.
    if handle_layer_event(shared, signal, event, value) {
        return;
    }
    // Catalogue actions (spec 8.7 amendment, Dec 25, 2026):
    // a legacy profile may still carry one as a DBus target
    // with the catalogue's event name; resolve and execute on
    // the press edge only. (New bindings ride the chord
    // transport and never arrive here.)
    if let Some(entry) = tongs::actions::by_event(event) {
        if value >= 0.5 {
            execute_action(entry);
        }
        return;
    }
    match ui_event_action(event, value) {
        Some(UiAction::OpenQuickSettings) => {
            noctalia_panel_toggle("akinus/niello-handheld:quick")
        }
        Some(UiAction::ToggleOsk) => osk_toggle(shared, signal),
        Some(UiAction::Lock) => {
            let _ = std::process::Command::new("loginctl")
                .args(["lock-session"])
                .status();
        }
        Some(UiAction::Screenshot) => {
            if let Ok(niri) = NiriClient::from_env() {
                let _ = niri.screenshot();
            }
        }
        None => {}
    }
}

async fn watch_inputplumber_ui_events(
    shared: Arc<Mutex<Shared>>,
    signal: Arc<ReconSignal>,
) {
    use futures_lite::StreamExt as _;
    // Failure posture mirrors the niri focus stream (32d7bb3):
    // this watcher used to subscribe once and end silently on
    // the first stream error or EOF — no log line, no retry —
    // leaving a live daemon whose pad badge events simply
    // never arrived (the residual gap in the Jan 1, 2027 OSK
    // badge diagnosis; nothing could prove whether the stream
    // had died mid-evening). A dead stream now costs a
    // reconnect, not the watcher, and every failure is logged.
    loop {
        let conn = match zbus::Connection::system().await {
            Ok(c) => c,
            Err(e) => {
                eprintln!(
                    "tongs: ui events: cannot connect to system bus: {e}; retrying"
                );
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let rule = match zbus::MatchRule::builder()
            .sender("org.shadowblip.InputPlumber")
            .and_then(|b| b.path("/org/shadowblip/InputPlumber/devices/target/dbus0"))
            .and_then(|b| b.interface("org.shadowblip.Input.DBusDevice"))
            .and_then(|b| b.member("InputEvent"))
        {
            Ok(b) => b.build(),
            Err(e) => {
                // A bad rule is a build-time defect, not a
                // transient failure: retrying cannot fix it.
                eprintln!("tongs: ui events: bad match rule: {e}");
                return;
            }
        };
        let mut stream =
            match zbus::MessageStream::for_match_rule(rule, &conn, Some(64)).await {
                Ok(s) => s,
                Err(e) => {
                    eprintln!(
                        "tongs: ui events: cannot subscribe: {e}; reconnecting"
                    );
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
            };
        eprintln!("tongs: ui events: subscribed to InputPlumber dbus0 InputEvent");
        while let Some(msg) = stream.next().await {
            match msg {
                Ok(msg) => {
                    if let Ok((event, value)) =
                        msg.body().deserialize::<(String, f64)>()
                    {
                        dispatch_ui_event(&shared, &signal, &event, value);
                    }
                }
                Err(e) => {
                    eprintln!("tongs: ui events: stream error: {e}");
                }
            }
        }
        eprintln!("tongs: ui events: stream ended; reconnecting");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Execute one catalogue action on a pad press (spec 8.7
/// amendment, Dec 25, 2026). The implementation is
/// tongs::exec::execute, shared with the `tongs action` verb
/// the chord transport's niri binds spawn, so a daemon-fired
/// action and a chord-fired action cannot drift apart.
/// Failures are logged, never fatal: a dead compositor must
/// not take the event watcher down with it.
fn execute_action(entry: &tongs::actions::ActionEntry) {
    match tongs::exec::execute(entry) {
        Ok(()) => eprintln!("tongs: bind action: {} fired", entry.spec),
        Err(e) => eprintln!("tongs: bind action {} failed: {e}", entry.spec),
    }
}

// ── Daemon core (std threads; the niri stream is blocking IO) ────

struct Shared {
    mode: Mode,
    tdp_profile_name: String,
    /// Press-to-capture state (spec 8.7), shared by the DBus
    /// service (arm/status/cancel), the InputPlumber event
    /// watcher (completion) and the reconciler (profile swap and
    /// timeout).
    capture: tongs::binds::CaptureState,
    /// Stock-launcher open state and OSK pairing (spec 8.1 as
    /// amended Dec 24, 2026), driven by Guide presses and the
    /// OpenLauncher DBus method.
    launcher: LauncherPairing,
    /// OSK step-mode model (spec 6.7 amendment): visibility,
    /// grid position, layer, repeat timers and X's tap/hold
    /// semantics, fed by ui_action and ui_osk_* events.
    osk: OskState,
    /// Left-stick scroll engine (Dec 31, 2026): fed by the
    /// same ui_* deflection stream as the OSK model. The
    /// ticker runs it enabled only while the OSK is down
    /// (shell mode, base layer, no panel, no capture), where
    /// it turns the stream into pointer scroll; while the
    /// OSK is up the stream belongs to the stepper alone.
    scroll: tongs::scroll::StickScroll,
    /// Logical size of the output the OSK sits on, captured at
    /// show time; the pointer actuator's motion extent.
    osk_extent: (u32, u32),
    /// Pinned OSK height from the override table ([osk] in
    /// tongs.toml; default 132, spec 6.7.3).
    osk_height: u32,
    /// OSK transition generation, bumped on every show and
    /// hide. The post-swap hop-repair thread (see osk_set)
    /// captures it at show time and aborts if it has moved:
    /// a newer transition has superseded its show.
    osk_gen: u64,
    /// Input-method bridge state (auto-show on text focus):
    /// the pure tracker from tongs::imbridge, fed by the
    /// bridge thread and by osk_set's transition notes.
    im: tongs::imbridge::ImTracker,
    /// Whether auto-show is enabled ([osk] auto_show in
    /// tongs.toml; default on). When off, the bridge thread
    /// is never spawned and the OSK is manual-only.
    osk_auto_show: bool,
    /// Whether auto-show is suppressed while a physical
    /// keyboard is attached ([osk] suppress_kb; default on).
    osk_suppress_kb: bool,
    /// Whether the own keyboard surface (tongs-osk) replaces
    /// wvkbd ([osk] own_surface; default off).
    osk_own_surface: bool,
    /// The focused field is a password/PIN purpose
    /// (imbridge): prediction is suppressed and nothing is
    /// learned while this holds.
    im_password: bool,
    /// When the layer key was last pressed (Move dock hold
    /// detection in handle_osk_event).
    osk_layer_press: Option<Instant>,
    /// Keys layer index (spec 8.8, Dec 28, 2026): 0 is the
    /// base shell profile; 1..=MAX_LAYER are the keys layers.
    /// While the mode is Shell, the reconciler holds
    /// LAYER_PROFILES[layer]. Set by an L3 hold (ui_l3),
    /// advanced by ui_layer_next, cleared by ui_layer or by
    /// entering game mode.
    layer: u8,
    /// The focused game's virtual-target choice (spec 6.8):
    /// true when its override says `virtual_target =
    /// "dualsense"`, so game mode loads niello-game-dualsense
    /// (the DS5 target, the one with gyro axes) instead of
    /// niello-game (xbox-series). Set by DaemonCore on every
    /// game focus, cleared on shell focus.
    game_dualsense: bool,
    /// L3 hold detector, same press/poll/release machinery as
    /// X: tap closes the focused window, hold enters the keys
    /// layer. Fed by ui_l3 presses/releases.
    l3_hold: XHold,
    /// Guide hold detector (library home Option C, Dec 28,
    /// 2026): tap toggles the stock launcher (Gabriel's Dec 24
    /// decision, unchanged), hold opens the Recents panel.
    /// Same XHold machinery as L3. Fed by ui_guide
    /// presses/releases.
    guide_hold: XHold,
    /// Name of the handheld-plugin panel currently holding
    /// the shell's focus ("" when none). Set over D-Bus by
    /// the plugin service as panels open and close
    /// (SetPanelOpen); while non-empty in shell mode the
    /// reconciler holds the panel profile (PROFILE_PANEL),
    /// where RT is Enter instead of a mouse click (audit
    /// gap 11). Cleared on game entry, like the keys layer.
    panel: String,
    /// App id of the currently focused window, if any (the
    /// per-game panel's "current game" source).
    focused_app: Option<String>,
    /// App id of the most recent REAL window focus. Unlike
    /// focused_app and the resolution, a focus loss (bare
    /// desktop, a shell panel) never clears it: it is the
    /// last-resort anchor for "the app a panel acts on"
    /// when the resolution itself was already reset.
    last_app: Option<String>,
    /// Per-game TDP override currently applied by the daemon
    /// (spec 6.8, audit row 5): the game, the watts applied,
    /// and the global watts to restore on focus-out. Restore
    /// semantics are defined at plan_tdp_transition in
    /// profile.rs.
    game_tdp: Option<tongs::profile::ActiveGameTdp>,
    /// The per-app profile resolution in force (proposal
    /// Dec 29, 2026): written by DaemonCore on every focus
    /// change and by store-driven re-resolutions; read by
    /// the reconciler (the profile pair), the D-Bus service
    /// and `tongs state` (the indicator fields).
    resolved: ResolvedState,
    /// "Switch now" temporary override (proposal 5.2,
    /// decision 3): (app_id, profile) held until a DIFFERENT
    /// app takes focus. Runtime state only — never written
    /// to disk; set through the D-Bus SwitchNow method.
    temp_override: Option<(String, String)>,
    /// Profile-store generation: bumped by DaemonCore when
    /// it observes the store change on disk (profile files
    /// or tongs.toml). Surfaces poll it to know when to
    /// re-read the store.
    store_gen: u64,
    /// Set by the D-Bus service when a runtime request (a
    /// switch-now, an override clear) needs the core thread
    /// to re-resolve the current focus against the store.
    reresolve: bool,
}

struct DaemonCore {
    sm: StateMachine,
    ip: InputPlumber,
    niri: Option<NiriClient>,
    windows: HashMap<u64, NiriWindow>,
    workspaces: HashMap<u64, NiriWorkspace>,
    history: FocusHistory,
    overrides: OverrideTable,
    /// mtime of the user override file when `overrides` was
    /// loaded; the per-game panel writes the file through the
    /// CLI while the daemon runs, so focus changes re-load
    /// when the mtime moves.
    overrides_mtime: Option<SystemTime>,
    /// mtime of the user's profiles directory when last
    /// observed; profile-file writes (Billet, the CLI) bump
    /// the directory mtime, which is how the daemon notices
    /// the store changed without watching every file.
    profiles_mtime: Option<SystemTime>,
    shared: Arc<Mutex<Shared>>,
    /// The reconciler wake-up signal: set_resolution bumps
    /// it so a profile change applies immediately, not on
    /// the reconciler's next periodic pass.
    signal: Arc<ReconSignal>,
    /// The last real focus (window + game-target flag), kept
    /// so a store change can re-resolve the CURRENT window
    /// without waiting for the next focus event.
    last_focus: Option<(WindowInfo, bool)>,
    /// A resolution toast waiting out its debounce: the
    /// resolution and the moment it settled. Fired by
    /// periodic() once the focus has been stable a moment,
    /// so alt-tabbing through windows does not toast each
    /// one (proposal 6.1).
    pending_toast: Option<(ResolvedState, Instant)>,
    /// toast_key() of the last toast actually fired.
    last_toasted: String,
    /// Window id the core currently believes is focused,
    /// tracked at id level (shared.focused_app is app-id
    /// level) so the reconcile pass can compare it against a
    /// fresh niri query and repair a stream that went stale.
    focused_id: Option<u64>,
    /// When the last reconcile pass ran; periodic() re-runs
    /// it on a slow throttle.
    last_reconcile: Instant,
}

impl DaemonCore {
    /// Reload the override table when the user file changed
    /// since the load (per-game panel / CLI writes). Also
    /// watches the user profiles directory: a changed mtime
    /// there means profile files were written. Returns true
    /// when anything was reloaded.
    fn maybe_reload_overrides(&mut self) -> bool {
        let mut changed = false;
        let mtime = std::fs::metadata(user_overrides_path())
            .and_then(|m| m.modified())
            .ok();
        if mtime != self.overrides_mtime {
            self.overrides = load_overrides();
            self.overrides_mtime = mtime;
            changed = true;
        }
        let pmtime = std::fs::metadata(tongs::binds::user_profiles_dir())
            .and_then(|m| m.modified())
            .ok();
        if pmtime != self.profiles_mtime {
            self.profiles_mtime = pmtime;
            changed = true;
        }
        changed
    }

    /// Record a fresh resolution: feed the mode machine from
    /// the class (the state machine still owns mode; the
    /// ladder only decides WHICH profile each mode holds),
    /// store the resolution for the reconciler and the
    /// indicator surfaces, log the transition, and arm the
    /// debounced toast. Returns the state-machine actions.
    fn set_resolution(
        &mut self,
        res: &Resolution,
        app_id: Option<String>,
        dualsense: bool,
    ) -> Vec<Action> {
        let event = match res.class {
            ProfileClass::Game => Event::FocusGame,
            _ => Event::FocusShell,
        };
        let actions = self.sm.handle(event, Instant::now());
        let state = ResolvedState::from_resolution(res, app_id, dualsense);
        let changed = {
            let mut sh = match self.shared.lock() {
                Ok(s) => s,
                Err(_) => return actions,
            };
            let changed = sh.resolved.profile != state.profile
                || sh.resolved.game_profile != state.game_profile
                || sh.resolved.app_id != state.app_id;
            if changed {
                eprintln!(
                    "tongs: profile: {} -> {} ({}, {}) for {}",
                    sh.resolved.profile,
                    state.profile,
                    state.class.name(),
                    state.why.name(),
                    if state.app_id.is_empty() {
                        "<none>"
                    } else {
                        &state.app_id
                    },
                );
            }
            sh.resolved = state.clone();
            changed
        };
        if changed {
            self.pending_toast = Some((state, Instant::now()));
            self.signal.bump();
        }
        actions
    }

    /// Re-resolve the last focused window against the
    /// current store (a store write or a switch-now landed).
    /// TDP is deliberately NOT re-planned here: watts follow
    /// focus changes, not store edits.
    fn reresolve_current(&mut self) {
        let Some((win, dualsense)) = self.last_focus.clone() else {
            return;
        };
        let temp = self
            .shared
            .lock()
            .ok()
            .and_then(|s| s.temp_override.clone());
        let temp_ref = temp.as_ref().map(|(a, p)| (a.as_str(), p.as_str()));
        let on_games = win.workspace.eq_ignore_ascii_case("games");
        if let Some(res) = tongs::resolve::resolve(&win, &self.overrides, on_games, temp_ref) {
            let actions = self.set_resolution(&res, Some(win.app_id.clone()), dualsense);
            self.apply(actions);
        }
    }

    /// Rebuild the window/workspace maps and the tracked
    /// focus from direct niri queries, repairing whatever the
    /// event stream dropped. The stream is the fast path but
    /// it is not reliable: it went silently stale in the field
    /// on Dec 29, 2026 (a ~15-minute stall, dead-on-start
    /// instances) and again on Jan 1, 2027, when the daemon
    /// resolved Bazaar one minute after starting and then
    /// never tracked another focus change — Iron's shipped
    /// association never applied, and the only route to its
    /// Settings was the manual L3-hold layer path. This pass
    /// runs at startup, on every stream (re)connect, and every
    /// few seconds from periodic(); when the query agrees
    /// with the tracked state it changes nothing.
    fn reconcile_focus(&mut self) {
        self.last_reconcile = Instant::now();
        // Each query's result is owned, so no borrow of
        // self.niri is alive while the maps are rebuilt.
        let wins = match self.niri.as_ref().map(|n| n.windows()) {
            Some(Ok(w)) => w,
            Some(Err(e)) => {
                eprintln!("tongs: reconcile: windows query failed: {e}");
                return;
            }
            None => return,
        };
        let before: Vec<u64> = self.windows.keys().copied().collect();
        self.windows = wins.into_iter().map(|w| (w.id, w)).collect();
        for old in before {
            if !self.windows.contains_key(&old) {
                self.history.forget(old);
            }
        }
        if let Some(Ok(ws)) = self.niri.as_ref().map(|n| n.workspaces()) {
            self.workspaces = ws.into_iter().map(|w| (w.id, w)).collect();
        }
        let focused = match self.niri.as_ref().map(|n| n.focused_window()) {
            Some(Ok(f)) => f,
            Some(Err(e)) => {
                eprintln!("tongs: reconcile: focused-window query failed: {e}");
                return;
            }
            None => return,
        };
        let fid = focused.map(|w| w.id);
        if fid != self.focused_id {
            eprintln!(
                "tongs: reconcile: focus {:?} -> {:?} (stream had it wrong)",
                self.focused_id, fid
            );
            self.on_focus(fid);
        }
    }

    /// The 200 ms tick's housekeeping (the run loop calls
    /// this whenever the niri socket times out): store
    /// reloads, runtime re-resolve requests, and the
    /// debounced resolution toast.
    fn periodic(&mut self) {
        if self.last_reconcile.elapsed() >= Duration::from_secs(3) {
            self.reconcile_focus();
        }
        if self.maybe_reload_overrides() {
            if let Ok(mut sh) = self.shared.lock() {
                sh.store_gen += 1;
            }
            self.reresolve_current();
        }
        let want_reresolve = self
            .shared
            .lock()
            .map(|mut s| std::mem::take(&mut s.reresolve))
            .unwrap_or(false);
        if want_reresolve {
            self.reresolve_current();
        }
        if let Some((state, since)) = &self.pending_toast {
            if since.elapsed() >= Duration::from_millis(600) {
                let state = state.clone();
                self.pending_toast = None;
                if state.toast_key() != self.last_toasted {
                    self.last_toasted = state.toast_key();
                    announce_resolution(&state);
                }
            }
        }
    }

    /// Apply the per-game TDP plan for a focus change (audit
    /// row 5). `want` is the focused game's (app_id, resolved
    /// watts), already resolved against the device profile
    /// and AC state; None means the newly focused surface has
    /// no TDP override. All writes go through the PowerStation
    /// backend, whose set path verifies by read-back.
    fn apply_tdp_focus(&mut self, want: Option<(&str, u32)>) {
        let active = self
            .shared
            .lock()
            .ok()
            .and_then(|s| s.game_tdp.clone());
        if let (Some(a), Some((app, _))) = (&active, want) {
            if a.app_id == app {
                return;
            }
        }
        let mut backend = PowerStationBackend::new();
        let current_w = backend.get_power_state().ok().and_then(|st| st.tdp_w);
        let plan = tongs::profile::plan_tdp_transition(active.as_ref(), want, current_w);
        if plan.restore.is_none() && plan.apply.is_none() {
            if active.is_some() && want.is_none() {
                // External global change during the override:
                // it wins; just drop the daemon's record.
                if let Ok(mut sh) = self.shared.lock() {
                    sh.game_tdp = None;
                }
            }
            return;
        }
        if let Some(w) = plan.restore {
            match backend.set_tdp_w(w) {
                Ok(()) => eprintln!("tongs: per-game TDP: restored global {w}W (read-back verified)"),
                Err(e) => eprintln!("tongs: per-game TDP: restore to {w}W failed: {e}"),
            }
        }
        match plan.apply {
            Some((app_id, watts, restore_w)) => {
                match backend.set_tdp_w(watts) {
                    Ok(()) => {
                        eprintln!(
                            "tongs: per-game TDP: {app_id} -> {watts}W (read-back verified; restore target {restore_w}W)"
                        );
                        if let Ok(mut sh) = self.shared.lock() {
                            sh.game_tdp = Some(tongs::profile::ActiveGameTdp {
                                app_id,
                                watts,
                                restore_w,
                            });
                        }
                    }
                    Err(e) => {
                        eprintln!("tongs: per-game TDP: apply {watts}W for {app_id} failed: {e}");
                        if let Ok(mut sh) = self.shared.lock() {
                            sh.game_tdp = None;
                        }
                    }
                }
            }
            None => {
                if let Ok(mut sh) = self.shared.lock() {
                    sh.game_tdp = None;
                }
            }
        }
    }
}

impl DaemonCore {
    fn apply(&mut self, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::SetIntercept(s) => {
                    // The action string no longer identifies the
                    // profile on its own: since the shell-mode
                    // correction both modes apply PASS. The state
                    // machine's current mode is the source of truth
                    // for the (intercept, profile) pair, with the
                    // keys layer choosing the shell profile.
                    let (layer, osk_active, panel_open, base, game) = self
                        .shared
                        .lock()
                        .map(|s| {
                            (
                                s.layer,
                                s.osk.step_active,
                                !s.panel.is_empty(),
                                s.resolved.profile.clone(),
                                s.resolved.game_profile.clone(),
                            )
                        })
                        .unwrap_or_else(|_| {
                            (
                                0,
                                false,
                                false,
                                tongs::resolve::GENERIC_PROFILE.to_string(),
                                tongs::resolve::GAME_PROFILE.to_string(),
                            )
                        });
                    let (mode, profile_name) = desired_profile(
                        self.sm.mode(),
                        layer,
                        osk_active,
                        panel_open,
                        &base,
                        &game,
                    );
                    let profile = profile_path(&profile_name);
                    match self.ip.apply_mode(mode, &profile) {
                        Ok(0) => {
                            eprintln!(
                                "tongs: apply {s}: no composite devices yet; \
                                 the reconciler will apply it when one appears"
                            );
                        }
                        Ok(n) => {
                            eprintln!(
                                "tongs: applied intercept {} + profile {profile} \
                                 to {n} composite device(s)",
                                mode.as_str()
                            );
                        }
                        Err(e) => {
                            eprintln!("tongs: inputplumber apply_mode failed: {e}");
                        }
                    }
                }
                Action::SetProfile(_) => {
                    // Profile is applied together with the intercept
                    // mode in apply_mode; nothing separate to do.
                }
                Action::OpenQuickSettings => {
                    noctalia_panel_toggle("akinus/niello-handheld:quick");
                }
                Action::RefocusGame => {
                    if let (Some(niri), Some(id)) = (&self.niri, self.history.current()) {
                        let _ = niri.focus_window(id);
                    }
                }
                Action::None => {}
            }
        }
        if let Ok(mut sh) = self.shared.lock() {
            sh.mode = self.sm.mode();
        }
    }

    fn on_focus(&mut self, id: Option<u64>) {
        let now = Instant::now();
        self.focused_id = id;
        self.maybe_reload_overrides();
        match id {
            Some(wid) => {
                if !self.windows.contains_key(&wid) {
                    // The focus event beat the window's
                    // WindowsChanged — or the stream dropped
                    // that event entirely. Refresh the map from
                    // a direct query and look again. The old
                    // code fell through silently here, which is
                    // how a dropped event became a permanently
                    // wrong focus state (Jan 1, 2027: Iron's
                    // shipped profile never applied).
                    let fresh = self.niri.as_ref().and_then(|n| n.windows().ok());
                    if let Some(wins) = fresh {
                        self.windows =
                            wins.into_iter().map(|w| (w.id, w)).collect();
                    }
                    if !self.windows.contains_key(&wid) {
                        eprintln!(
                            "tongs: focus event for unknown window {wid}; ignoring"
                        );
                    }
                }
                if let Some(w) = self.windows.get(&wid).cloned() {
                    let ws_name = w
                        .workspace_id
                        .and_then(|i| self.workspaces.get(&i))
                        .and_then(|ws| ws.name.clone())
                        .unwrap_or_default();
                    let info: WindowInfo = w.to_window_info(&ws_name);
                    // Dialog transparency (proposal decision
                    // 11): portal and auth surfaces inherit the
                    // summoning app's profile. They are not
                    // recorded in focus history (a dialog
                    // closing must refocus the app, not the
                    // dialog) and they never move the
                    // resolution: the current one simply stays
                    // in force.
                    if tongs::resolve::is_transparent(&info.app_id) {
                        return;
                    }
                    self.history.record_focus(wid);
                    // The temporary override dies when a
                    // DIFFERENT app takes focus (decision 3).
                    if let Ok(mut sh) = self.shared.lock() {
                        let stale = matches!(
                            &sh.temp_override,
                            Some((app, _)) if *app != info.app_id
                        );
                        if stale {
                            sh.temp_override = None;
                            eprintln!(
                                "tongs: profile: temporary override dropped (focus moved)"
                            );
                        }
                    }
                    let temp = self
                        .shared
                        .lock()
                        .ok()
                        .and_then(|s| s.temp_override.clone());
                    let temp_ref = temp.as_ref().map(|(a, p)| (a.as_str(), p.as_str()));
                    // Per-app virtual target (spec 6.8): a game
                    // whose override asks for the DualSense
                    // target gets the DS5 profile (gyro axes);
                    // everything else keeps the Xbox target.
                    let dualsense = self
                        .overrides
                        .lookup(&info.app_id)
                        .and_then(|o| o.virtual_target.as_deref())
                        == Some("dualsense");
                    // The resolution ladder (proposal 4.2):
                    // temporary override > his association >
                    // shipped association > game detection >
                    // Generic Desktop.
                    let Some(res) = tongs::resolve::resolve(
                        &info,
                        &self.overrides,
                        ws_name.eq_ignore_ascii_case("games"),
                        temp_ref,
                    ) else {
                        return;
                    };
                    let class = res.class;
                    if let Ok(mut sh) = self.shared.lock() {
                        let ds_flag = class == ProfileClass::Game && dualsense;
                        if sh.game_dualsense != ds_flag {
                            sh.game_dualsense = ds_flag;
                            eprintln!(
                                "tongs: game virtual target: {}",
                                if ds_flag { "dualsense (ds5)" } else { "xbox" }
                            );
                        }
                        sh.focused_app = Some(info.app_id.clone());
                        sh.last_app = Some(info.app_id.clone());
                    }
                    self.last_focus = Some((info.clone(), dualsense));
                    // Per-game TDP (spec 6.8, audit row 5):
                    // resolve the override's TDP against the
                    // device profile and AC state; an
                    // unavailable profile (turbo-ac on battery)
                    // is skipped with a log, leaving the
                    // global state in place.
                    let want_tdp: Option<(String, u32)> = if class == ProfileClass::Game {
                        self.overrides
                            .lookup(&info.app_id)
                            .and_then(|o| o.tdp.clone())
                            .and_then(|setting| {
                                let dev = detect_current();
                                let mut backend = PowerStationBackend::new();
                                let on_ac = backend
                                    .get_power_state()
                                    .map(|st| st.on_ac)
                                    .unwrap_or(false);
                                match resolve_tdp_watts(&setting.as_cli_name(), dev, on_ac) {
                                    Ok(w) => Some((info.app_id.clone(), w)),
                                    Err(e) => {
                                        eprintln!(
                                            "tongs: per-game TDP for {} skipped: {e}",
                                            info.app_id
                                        );
                                        None
                                    }
                                }
                            })
                    } else {
                        None
                    };
                    self.apply_tdp_focus(
                        want_tdp.as_ref().map(|(a, w)| (a.as_str(), *w)),
                    );
                    let acts = self.set_resolution(&res, Some(info.app_id.clone()), dualsense);
                    self.apply(acts);
                }
            }
            None => {
                let panel_held = if let Ok(mut sh) = self.shared.lock() {
                    sh.focused_app = None;
                    let panel_held = !sh.panel.is_empty();
                    if !panel_held {
                        // No window focused: the resolution
                        // falls back to Generic Desktop (the
                        // desktop itself is the generic
                        // surface). The temporary override is
                        // kept — it is scoped to its app and
                        // dies when a different app takes
                        // focus, not on an empty focus.
                        sh.resolved = ResolvedState::default();
                    }
                    // With a panel held, the focus loss is
                    // the panel's, not the user's: niri
                    // reports no focused window the whole
                    // time a layer panel holds keyboard
                    // focus, but the resolution — and the
                    // app under the panel — persist. Zeroing
                    // them here (the pre-Dec-30 behaviour)
                    // left the switcher panel with no app
                    // to act on and Switch-now with nothing
                    // to anchor to.
                    panel_held
                } else {
                    false
                };
                if !panel_held {
                    self.last_focus = None;
                }
                self.apply_tdp_focus(None);
                let acts = self.sm.handle(Event::FocusShell, now);
                self.apply(acts);
            }
        }
    }

    fn run(&mut self) {
        // Failure posture: set a sane starting mode for the focus
        // state we can see, then follow the event stream.
        let startup = StateMachine::startup_actions(false);
        self.apply(startup);
        if self.niri.is_none() {
            eprintln!("tongs: no niri socket; daemon idle (not in a niri session)");
            return;
        }
        // Seed from direct queries before following the stream,
        // so the daemon starts from the focus as it actually is
        // even if the stream's initial snapshot races or drops.
        self.reconcile_focus();
        // The stream is consumed inside a reconnect loop: the
        // old shape opened it once and broke out permanently on
        // the first error or EOF, leaving a live daemon whose
        // focus state was frozen at whatever it last saw (the
        // Jan 1, 2027 failure behind Iron's unapplied profile).
        // A dead stream now costs a reconnect, not the core.
        loop {
            let mut reader = loop {
                match self.niri.as_ref().map(|n| n.event_stream()) {
                    Some(Ok(s)) => break s,
                    Some(Err(e)) => {
                        eprintln!(
                            "tongs: cannot open niri event stream: {e}; retrying"
                        );
                        self.periodic();
                        std::thread::sleep(Duration::from_secs(1));
                    }
                    None => return,
                }
            };
            // A fresh stream replays niri's snapshot; reconcile
            // anyway — the query is authoritative and cheap.
            self.reconcile_focus();
            let mut line = String::new();
            let mut stream_dead = false;
            while !stream_dead {
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        eprintln!("tongs: niri event stream closed; reconnecting");
                        stream_dead = true;
                    }
                    Ok(_) => {
                        if let Ok(ev) = tongs::niri::parse_event(&line) {
                            match ev {
                                NiriEvent::WindowsChanged(wins) => {
                                    let before: Vec<u64> =
                                        self.windows.keys().copied().collect();
                                    self.windows =
                                        wins.into_iter().map(|w| (w.id, w)).collect();
                                    for old in before {
                                        if !self.windows.contains_key(&old) {
                                            self.history.forget(old);
                                            let acts = self
                                                .sm
                                                .handle(Event::GameClosed, Instant::now());
                                            self.apply(acts);
                                            if let Some(niri) = &self.niri {
                                                if let Some(target) =
                                                    self.history.refocus_target(old)
                                                {
                                                    let _ = niri.focus_window(target);
                                                }
                                            }
                                        }
                                    }
                                }
                                NiriEvent::WorkspacesChanged(ws) => {
                                    self.workspaces =
                                        ws.into_iter().map(|w| (w.id, w)).collect();
                                }
                                NiriEvent::WindowFocusChanged(id) => self.on_focus(id),
                                NiriEvent::WindowClosed(id) => {
                                    self.windows.remove(&id);
                                    self.history.forget(id);
                                }
                                NiriEvent::Other(_) => {}
                            }
                        }
                        // The line is consumed only once complete:
                        // the socket has a 200 ms read timeout
                        // (niri::event_stream), and a timeout error
                        // can leave a partial line in the buffer —
                        // clearing it there would corrupt the next
                        // event. Clear here, after a full line was
                        // processed.
                        line.clear();
                        let acts = self.sm.tick(Instant::now());
                        self.apply(acts);
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        // Read timeout: the periodic tick (store
                        // reload, re-resolve requests, toast
                        // debounce) and the state machine's own
                        // tick, then back to the stream. The
                        // partial line, if any, stays buffered.
                        self.periodic();
                        let acts = self.sm.tick(Instant::now());
                        self.apply(acts);
                    }
                    Err(e) => {
                        eprintln!("tongs: niri stream error: {e}; reconnecting");
                        stream_dead = true;
                    }
                }
            }
        }
    }
}

// ── InputPlumber device reconciler ───────────────────────────────
//
// The failure this exists for (found Dec 23, 2026): the daemon's
// startup apply ran before InputPlumber had created a composite
// device, apply_mode silently configured zero devices, and nothing
// ever retried — the pad sat at InputPlumber's defaults (intercept
// NONE, profile "Default") while every service reported healthy.
// The reconciler owns the invariant "every composite device matches
// the current mode's profile + intercept":
//   - it waits for a composite device to exist instead of assuming
//     one does at startup,
//   - a D-Bus signal watcher (below) wakes it the moment
//     InputPlumber reports a property change or restarts, so a
//     recreated device (which starts at defaults) is re-applied
//     immediately rather than at the next focus change,
//   - a slow periodic pass backstops the signals,
//   - and every apply it performs is logged with before/after
//     read-backs. Silence is what hid the original failure.

/// Desired InputPlumber state for a mode: (intercept, profile name).
/// Both modes are PASS: in ALL, InputPlumber 0.86.1 routes every
/// event to the D-Bus targets only, which silently discards the
/// shell profile's keyboard/mouse translations (see mode.rs docs).
fn desired_for_mode(mode: Mode) -> (InterceptMode, &'static str) {
    match mode {
        Mode::Shell => (InterceptMode::Pass, "niello-shell"),
        Mode::Game => (InterceptMode::Pass, "niello-game"),
    }
}

/// Desired profile with the per-app resolution as the base
/// (proposal Dec 29, 2026), the keys layer (spec 8.8), the
/// OSK step-mode profile (spec 6.7 amendment) and the panel
/// profile (audit gap 11) applied. Precedence inside shell
/// mode: osk (while shown and step mode engaged) above the
/// panel profile (while a handheld panel holds focus) above
/// the keys layer above the RESOLVED base profile — "Base"
/// is no longer a fixed scheme; it is whatever the ladder
/// resolved for the focused app (Generic Desktop, a tuned
/// scheme, an association). The layer index itself is
/// untouched by an OSK show or a panel open, so closing
/// either restores exactly the profile that was desired
/// before. Game mode holds the resolved game profile (the
/// passthrough pair modulated by the virtual-target choice,
/// or a remapped game scheme verbatim) and ignores the rest.
fn desired_profile(
    mode: Mode,
    layer: u8,
    osk_active: bool,
    panel_open: bool,
    base: &str,
    game: &str,
) -> (InterceptMode, String) {
    match mode {
        Mode::Shell => {
            if osk_active {
                (InterceptMode::Pass, tongs::mode::PROFILE_OSK.to_string())
            } else if panel_open {
                (InterceptMode::Pass, tongs::mode::PROFILE_PANEL.to_string())
            } else if layer > 0 {
                (
                    InterceptMode::Pass,
                    tongs::mode::layer_profile(layer).to_string(),
                )
            } else {
                (InterceptMode::Pass, base.to_string())
            }
        }
        Mode::Game => (InterceptMode::Pass, game.to_string()),
    }
}

/// Generation counter + condvar the D-Bus watcher bumps to wake
/// the reconciler early.
struct ReconSignal {
    gen: Mutex<u64>,
    cvar: std::sync::Condvar,
}

impl ReconSignal {
    fn new() -> Self {
        ReconSignal {
            gen: Mutex::new(0),
            cvar: std::sync::Condvar::new(),
        }
    }

    fn bump(&self) {
        if let Ok(mut g) = self.gen.lock() {
            *g += 1;
        }
        self.cvar.notify_all();
    }

    /// Block until the generation moves past `last` or `timeout`
    /// elapses; returns the current generation.
    fn wait_next(&self, last: u64, timeout: Duration) -> u64 {
        let guard = match self.gen.lock() {
            Ok(g) => g,
            Err(_) => return last,
        };
        if *guard != last {
            return *guard;
        }
        match self.cvar.wait_timeout(guard, timeout) {
            Ok((g, _)) => *g,
            Err(_) => last,
        }
    }
}

fn reconcile_loop(shared: Arc<Mutex<Shared>>, signal: Arc<ReconSignal>) {
    let ip = InputPlumber::new();
    let mut gen = 0u64;
    // Log a status line only when it changes; applies always log.
    let mut last_status = "";
    loop {
        let mode = shared
            .lock()
            .map(|s| s.mode)
            .unwrap_or(Mode::Shell);
        // Press-to-capture (spec 8.7) overrides the desired
        // profile while it runs: the capture profile routes every
        // press to DBus so the daemon can identify the control,
        // and clearing the capture (press, timeout, cancel) makes
        // this same loop restore the mode's profile. The timeout
        // is checked here so a capture can never strand the pad on
        // the capture profile.
        let capturing = match shared.lock() {
            Ok(mut sh) => {
                sh.capture.check_timeout(Instant::now());
                sh.capture.active
            }
            Err(_) => false,
        };
        // Keys layer (spec 8.8): below capture, above the mode
        // profile. Entering game mode clears it — the layer is a
        // shell concept, and a stale layer must not greet the
        // user on the next shell entry.
        let layer = match shared.lock() {
            Ok(mut sh) => {
                if mode == Mode::Game && sh.layer != 0 {
                    sh.layer = 0;
                    eprintln!("tongs: keys layer: cleared on game entry");
                }
                sh.layer
            }
            Err(_) => 0,
        };
        // OSK step mode (spec 6.7 amendment): below capture,
        // above the keys layer. The layer index is deliberately
        // NOT cleared by an OSK show, so hiding the OSK restores
        // the layer (or base) profile that was desired before.
        let osk_active = shared
            .lock()
            .map(|s| s.osk.step_active)
            .unwrap_or(false);
        // Panel focus (audit gap 11): below the OSK, above the
        // keys layer. Set by the plugin service over D-Bus as
        // panels open/close; cleared on game entry like the
        // layer, so a panel left open over a game launch can
        // never hold the panel profile into game mode.
        let panel_open = match shared.lock() {
            Ok(mut sh) => {
                if mode == Mode::Game && !sh.panel.is_empty() {
                    sh.panel.clear();
                    eprintln!("tongs: panel state: cleared on game entry");
                }
                !sh.panel.is_empty()
            }
            Err(_) => false,
        };
        let (base, game) = shared
            .lock()
            .map(|s| (s.resolved.profile.clone(), s.resolved.game_profile.clone()))
            .unwrap_or_else(|_| {
                (
                    tongs::resolve::GENERIC_PROFILE.to_string(),
                    tongs::resolve::GAME_PROFILE.to_string(),
                )
            });
        let (want, profile_name, profile);
        if capturing {
            want = InterceptMode::Pass;
            profile_name = tongs::binds::CAPTURE_PROFILE.to_string();
            profile = tongs::binds::user_profile_path(&profile_name)
                .to_string_lossy()
                .into_owned();
        } else {
            let (w, name) = desired_profile(mode, layer, osk_active, panel_open, &base, &game);
            want = w;
            profile_name = name;
            profile = profile_path(&profile_name);
        }
        match ip.composite_devices() {
            Err(e) => {
                if last_status != "unreachable" {
                    eprintln!(
                        "tongs: reconcile: cannot list composite devices \
                         (InputPlumber not up yet?): {e}"
                    );
                    last_status = "unreachable";
                }
            }
            Ok(devices) if devices.is_empty() => {
                if last_status != "waiting" {
                    eprintln!(
                        "tongs: reconcile: no composite device yet; will apply \
                         {profile_name} + {} when one appears",
                        want.as_str()
                    );
                    last_status = "waiting";
                }
            }
            Ok(devices) => {
                if last_status != "present" {
                    eprintln!(
                        "tongs: reconcile: composite device(s) present: {}",
                        devices.join(", ")
                    );
                    last_status = "present";
                }
                for d in &devices {
                    match ip.reconcile_device(d, want, &profile, &profile_name) {
                        Ok(ReconcileOutcome::AlreadyOk) => {}
                        Ok(ReconcileOutcome::Applied {
                            before_intercept,
                            before_profile,
                            after_intercept,
                            after_profile,
                            verified,
                        }) => {
                            eprintln!(
                                "tongs: reconcile: {d}: applied {profile_name} + \
                                 intercept {} (was intercept {before_intercept:?} \
                                 profile {before_profile:?}); read-back intercept \
                                 {after_intercept:?} profile {after_profile:?} \
                                 verified={verified}",
                                want.as_str()
                            );
                        }
                        Err(e) => {
                            eprintln!("tongs: reconcile: {d}: apply failed: {e}");
                        }
                    }
                }
            }
        }
        gen = signal.wait_next(gen, Duration::from_secs(2));
    }
}

/// Wake the reconciler when InputPlumber changes anything: a
/// PropertiesChanged anywhere under its namespace (the Manager's
/// GamepadOrder changes when devices appear or vanish; a device's
/// own properties change when it is recreated or reset) or the
/// service changing owner (InputPlumber restarted). The periodic
/// pass in the reconcile loop backstops any missed signal.
async fn watch_inputplumber_device_events(signal: Arc<ReconSignal>) {
    use futures_lite::StreamExt as _;
    let conn = match zbus::Connection::system().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("tongs: device events: cannot connect to system bus: {e}");
            return;
        }
    };
    let props_rule = match zbus::MatchRule::builder()
        .sender(tongs::inputplumber::SERVICE)
        .and_then(|b| b.interface("org.freedesktop.DBus.Properties"))
        .and_then(|b| b.member("PropertiesChanged"))
    {
        Ok(b) => b.build(),
        Err(e) => {
            eprintln!("tongs: device events: bad match rule: {e}");
            return;
        }
    };
    let owner_rule = match zbus::MatchRule::builder()
        .sender("org.freedesktop.DBus")
        .and_then(|b| b.interface("org.freedesktop.DBus"))
        .and_then(|b| b.member("NameOwnerChanged"))
    {
        Ok(b) => b.build(),
        Err(e) => {
            eprintln!("tongs: device events: bad match rule: {e}");
            return;
        }
    };
    let mut props = match zbus::MessageStream::for_match_rule(props_rule, &conn, Some(64)).await
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("tongs: device events: cannot subscribe (properties): {e}");
            return;
        }
    };
    let mut owners = match zbus::MessageStream::for_match_rule(owner_rule, &conn, Some(64)).await
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("tongs: device events: cannot subscribe (owner): {e}");
            return;
        }
    };
    loop {
        tokio::select! {
            msg = props.next() => {
                match msg {
                    Some(Ok(m)) => {
                        let path = m
                            .header()
                            .path()
                            .map(|p| p.as_str().to_string());
                        if path
                            .as_deref()
                            .is_some_and(|p| p.starts_with("/org/shadowblip/InputPlumber"))
                        {
                            signal.bump();
                        }
                    }
                    Some(Err(_)) => {}
                    None => break,
                }
            }
            msg = owners.next() => {
                match msg {
                    Some(Ok(m)) => {
                        if let Ok((name, _, _)) =
                            m.body().deserialize::<(String, String, String)>()
                        {
                            if name == tongs::inputplumber::SERVICE {
                                eprintln!(
                                    "tongs: device events: InputPlumber changed owner; \
                                     reconciling"
                                );
                                signal.bump();
                            }
                        }
                    }
                    Some(Err(_)) => {}
                    None => break,
                }
            }
        }
    }
}

// ── Post-resume capability repair (P1-1b) ────────────────────────
//
// The Dec 28, 2026 suspend soak found the pad's back paddles and
// QuickAccess buttons dead after the FIRST resume of a boot, on all
// 50 cycles: the composite's Capabilities dropped 25 -> 20 and the
// five capability-map targets (LeftPaddle1, RightPaddle1,
// QuickAccess, QuickAccess2, Keyboard) never returned. Root cause
// (InputPlumber 0.86.1 source, composite_device/mod.rs): the map
// targets are inserted into the capability set only in
// CompositeDevice::new, but remove_source_device purges every
// capability no surviving source natively provides — and mapped
// targets are native to no source. On resume the xpad source dies
// ENODEV (USB reset re-enumerates it), its removal purges the five,
// and its re-add never restores them. The source devices themselves
// (kernel, udev, D-Bus) are all present after resume; only the
// composite's advertised capability set is wrong, and with it every
// consumer that enumerates capabilities (Tongs' own bind picker
// included).
//
// The repair: snapshot the capability union when logind announces
// sleep, and after the wake announcement, if any snapshotted
// capability is durably missing, rebuild the composite (Stop +
// Manager rediscovery — both permitted to this user by
// InputPlumber's shipped polkit rules, no prompt; verified on
// device Dec 28, 2026: capabilities returned 20 -> 25 and the
// auto-managed composite survived ManageAllDevices being set back
// to false). The reconciler then re-applies profile + PASS to the
// fresh composite, which starts at InputPlumber's defaults.

/// Blocking post-resume check + repair. Runs on a worker thread
/// (spawn_blocking): every InputPlumber call here is a busctl
/// subprocess and the rebuild polls with sleeps.
fn resume_capability_repair(
    snapshot: std::collections::BTreeSet<String>,
    signal: Arc<ReconSignal>,
) {
    let ip = InputPlumber::new();
    // Let the resume settle first: the xpad source has to die and
    // be re-added (that re-add is what makes the loss final) before
    // a capability read means anything.
    std::thread::sleep(Duration::from_secs(3));
    let mut missing: Vec<String> = Vec::new();
    let mut stable_missing_polls = 0u32;
    for _ in 0..15 {
        let now = ip.all_capabilities();
        if now.is_empty() {
            // InputPlumber (or the composite) is not back yet; that
            // is the reconciler's waiting state, not this repair's.
            stable_missing_polls = 0;
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        missing = tongs::inputplumber::missing_capabilities(&snapshot, &now);
        if missing.is_empty() {
            eprintln!(
                "tongs: resume repair: all {} pre-sleep capabilities present \
                 after resume; no rebuild needed",
                snapshot.len()
            );
            return;
        }
        stable_missing_polls += 1;
        if stable_missing_polls >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    if missing.is_empty() {
        eprintln!("tongs: resume repair: no capabilities readable after resume; skipping");
        return;
    }
    eprintln!(
        "tongs: resume repair: capabilities lost across resume: {}; \
         rebuilding composite device(s)",
        missing.join(", ")
    );
    let devices = match ip.composite_devices() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("tongs: resume repair: cannot list composite devices: {e}");
            return;
        }
    };
    for d in &devices {
        match ip.rebuild_composite_device(d) {
            Ok(new_path) => {
                eprintln!("tongs: resume repair: rebuilt {d} as {new_path}");
            }
            Err(e) => {
                eprintln!("tongs: resume repair: rebuild of {d} failed: {e}");
            }
        }
    }
    // The fresh composite starts at NONE + "Default"; wake the
    // reconciler so profile + PASS land immediately.
    signal.bump();
    for _ in 0..8 {
        std::thread::sleep(Duration::from_secs(2));
        let now = ip.all_capabilities();
        let still = tongs::inputplumber::missing_capabilities(&snapshot, &now);
        if !now.is_empty() && still.is_empty() {
            eprintln!(
                "tongs: resume repair: verified: all {} pre-sleep capabilities \
                 restored after rebuild",
                snapshot.len()
            );
            return;
        }
    }
    let now = ip.all_capabilities();
    eprintln!(
        "tongs: resume repair: WARNING: after rebuild, still missing: {}",
        tongs::inputplumber::missing_capabilities(&snapshot, &now).join(", ")
    );
}

/// Watch logind's PrepareForSleep: snapshot composite capabilities
/// when sleep starts, repair them when the system wakes. The
/// signal is broadcast on the system bus and needs no privilege to
/// receive.
async fn watch_sleep_resume(signal: Arc<ReconSignal>) {
    use futures_lite::StreamExt as _;
    let conn = match zbus::Connection::system().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("tongs: resume repair: cannot connect to system bus: {e}");
            return;
        }
    };
    let rule = match zbus::MatchRule::builder()
        .sender("org.freedesktop.login1")
        .and_then(|b| b.interface("org.freedesktop.login1.Manager"))
        .and_then(|b| b.member("PrepareForSleep"))
    {
        Ok(b) => b.build(),
        Err(e) => {
            eprintln!("tongs: resume repair: bad match rule: {e}");
            return;
        }
    };
    let mut stream = match zbus::MessageStream::for_match_rule(rule, &conn, Some(16)).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("tongs: resume repair: cannot subscribe to PrepareForSleep: {e}");
            return;
        }
    };
    let snapshot: Arc<Mutex<std::collections::BTreeSet<String>>> =
        Arc::new(Mutex::new(std::collections::BTreeSet::new()));
    while let Some(msg) = stream.next().await {
        let Ok(m) = msg else { continue };
        let Ok((starting,)) = m.body().deserialize::<(bool,)>() else {
            continue;
        };
        if starting {
            let snap = snapshot.clone();
            tokio::task::spawn_blocking(move || {
                let caps = InputPlumber::new().all_capabilities();
                if let Ok(mut s) = snap.lock() {
                    *s = caps.clone();
                }
                eprintln!(
                    "tongs: resume repair: system going to sleep; snapshotted \
                     {} composite capabilities",
                    caps.len()
                );
            });
        } else {
            let snap = match snapshot.lock() {
                Ok(s) => s.clone(),
                Err(_) => continue,
            };
            if snap.is_empty() {
                continue;
            }
            let sig = signal.clone();
            tokio::task::spawn_blocking(move || resume_capability_repair(snap, sig));
        }
    }
}

// ── DBus session service for the Noctalia plugin ─────────────────

/// The app a "Switch now" override targets: the live
/// focused app when there is one; otherwise the app the
/// current resolution belongs to; otherwise the most
/// recent real focus. While a shell panel holds keyboard
/// focus niri reports no focused window, but the app under
/// the panel is still the target — the switcher panel is
/// itself such a panel, so keying off the live focus alone
/// would make its own Switch-now refuse.
fn switch_target_app(
    focused: &Option<String>,
    resolved_app: &str,
    last_app: &Option<String>,
) -> Option<String> {
    match focused {
        Some(app) if !app.is_empty() => Some(app.clone()),
        _ if !resolved_app.is_empty() => Some(resolved_app.to_string()),
        _ => match last_app {
            Some(app) if !app.is_empty() => Some(app.clone()),
            _ => None,
        },
    }
}

struct TongsService {
    shared: Arc<Mutex<Shared>>,
    device: &'static tongs::hardware::DeviceProfile,
    recon: Arc<ReconSignal>,
}

#[zbus::interface(name = "org.niello.Tongs")]
impl TongsService {
    fn mode(&self) -> String {
        match self.shared.lock().map(|s| s.mode) {
            Ok(Mode::Shell) => "shell".to_string(),
            Ok(Mode::Game) => "game".to_string(),
            Err(_) => "unknown".to_string(),
        }
    }

    /// Active keys layer (spec 8.8): display name of the layer
    /// index ("Base" at rest), or "unknown" if the state lock
    /// is poisoned. The layer indicator's source of truth.
    fn layer(&self) -> String {
        match self.shared.lock() {
            Ok(s) => tongs::mode::layer_name(s.layer).to_string(),
            Err(_) => "unknown".to_string(),
        }
    }

    /// Active keys layer index: 0 = base, 1..=4 = keys layers.
    fn layer_index(&self) -> u8 {
        self.shared.lock().map(|s| s.layer).unwrap_or(0)
    }

    fn device_profile(&self) -> String {
        self.device.id.to_string()
    }

    fn tdp_profile(&self) -> String {
        self.shared
            .lock()
            .map(|s| s.tdp_profile_name.clone())
            .unwrap_or_else(|_| "performance".to_string())
    }

    fn power_state(&self) -> (i32, bool, u32) {
        let mut backend = PowerStationBackend::new();
        match backend.get_power_state() {
            Ok(st) => (
                st.tdp_w.map(|w| w as i32).unwrap_or(-1),
                st.on_ac,
                st.battery_pct.unwrap_or(0),
            ),
            Err(_) => (-1, false, 0),
        }
    }

    /// App id of the focused window ("" when none): the
    /// per-game panel's current-game source.
    fn focused_app(&self) -> String {
        self.shared
            .lock()
            .ok()
            .and_then(|s| s.focused_app.clone())
            .unwrap_or_default()
    }

    /// App id the current profile resolution belongs to.
    /// Unlike focused_app this survives a shell panel
    /// holding keyboard focus (niri then reports no focused
    /// window): it names the app UNDER the panel, which is
    /// the app a panel acts on. The switcher panel's target
    /// source (added Dec 30, 2026 after the panel was found
    /// snapshotting an empty or stale focused_app).
    fn resolved_app(&self) -> String {
        self.shared
            .lock()
            .map(|s| s.resolved.app_id.clone())
            .unwrap_or_default()
    }

    /// App id of the most recent real window focus ("" when
    /// none since daemon start). Never cleared by a focus
    /// loss; the last-resort "app a panel acts on" anchor.
    fn last_app(&self) -> String {
        self.shared
            .lock()
            .ok()
            .and_then(|s| s.last_app.clone())
            .unwrap_or_default()
    }

    /// The pad profile in force for the focused window
    /// (per-app profiles): the ladder's resolution, or the
    /// panel profile while a handheld panel holds the shell
    /// (see state_profile). The switcher's status source.
    fn profile(&self) -> String {
        self.shared
            .lock()
            .map(|s| {
                state_profile(s.mode, !s.panel.is_empty(), s.osk.step_active, s.capture.active, &s.resolved).0
            })
            .unwrap_or_default()
    }

    /// The in-force profile's display label ("Generic
    /// Desktop", "Iron", "Panel", a user scheme's name).
    fn profile_label(&self) -> String {
        self.shared
            .lock()
            .map(|s| {
                state_profile(s.mode, !s.panel.is_empty(), s.osk.step_active, s.capture.active, &s.resolved).1
            })
            .unwrap_or_default()
    }

    /// The in-force profile's class: game | tuned | generic.
    fn profile_class(&self) -> String {
        self.shared
            .lock()
            .map(|s| {
                state_profile(s.mode, !s.panel.is_empty(), s.osk.step_active, s.capture.active, &s.resolved).2
            })
            .unwrap_or_default()
    }

    /// Why the in-force profile holds: temporary | yours |
    /// shipped | detected | fallback (the ladder), or panel
    /// while a panel holds the shell.
    fn profile_why(&self) -> String {
        self.shared
            .lock()
            .map(|s| {
                state_profile(s.mode, !s.panel.is_empty(), s.osk.step_active, s.capture.active, &s.resolved).3
            })
            .unwrap_or_default()
    }

    /// The profile the temporary override holds, or "" when
    /// no override is in force.
    fn temp_override(&self) -> String {
        self.shared
            .lock()
            .ok()
            .and_then(|s| s.temp_override.as_ref().map(|(_, p)| p.clone()))
            .unwrap_or_default()
    }

    /// Store generation, as a string (busctl-friendly like
    /// the other state values): bumped when the daemon
    /// observes the profile store change.
    fn store_gen(&self) -> String {
        self.shared
            .lock()
            .map(|s| s.store_gen.to_string())
            .unwrap_or_default()
    }

    /// "Switch now" (proposal 5.2): hold `profile` for the
    /// currently focused app as a temporary override —
    /// runtime state only, dies when a different app takes
    /// focus (decision 3). An empty profile clears the
    /// override (back to the ladder). Returns false when no
    /// app is focused or the profile does not exist.
    ///
    /// The target app is the live focus if there is one,
    /// else the app the current resolution belongs to: while
    /// a shell panel holds keyboard focus niri reports NO
    /// focused window (shared.focused_app is None), but the
    /// resolution — and the app under the panel — persists.
    /// Keying off the live focus alone made Switch-now
    /// refuse from the switcher panel itself, the one
    /// surface that exists to call it (found on device,
    /// Dec 30, 2026: panel open ⇒ focused_app empty ⇒
    /// "the daemon refused the override").
    fn switch_now(&self, profile: String) -> bool {
        let mut sh = match self.shared.lock() {
            Ok(s) => s,
            Err(_) => return false,
        };
        let Some(app) = switch_target_app(&sh.focused_app, &sh.resolved.app_id, &sh.last_app) else {
            return false;
        };
        if profile.is_empty() {
            sh.temp_override = None;
            sh.reresolve = true;
            drop(sh);
            self.recon.bump();
            return true;
        }
        if !tongs::binds::effective_profile_path(&profile).exists()
            && load_overrides().profile_meta(&profile).is_none()
        {
            return false;
        }
        sh.temp_override = Some((app, profile));
        sh.reresolve = true;
        drop(sh);
        self.recon.bump();
        true
    }

    /// Effective TDP source (audit row 5): "global", or
    /// "per-game:<appid>" while the daemon holds a per-game
    /// override for the focused game.
    fn tdp_source(&self) -> String {
        match self.shared.lock() {
            Ok(s) => match &s.game_tdp {
                Some(a) => format!("per-game:{}", a.app_id),
                None => "global".to_string(),
            },
            Err(_) => "global".to_string(),
        }
    }

    fn set_tdp_profile(&self, name: String) -> zbus::fdo::Result<()> {
        set_tdp_by_name(&name).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        if let Ok(mut sh) = self.shared.lock() {
            sh.tdp_profile_name = name;
        }
        Ok(())
    }

    fn open_launcher(&self) {
        toggle_stock_launcher(&self.shared, &self.recon);
    }

    /// Guide-tap's surface as a D-Bus verb (console launcher
    /// proposal, Dec 31, 2026): toggle the Hearth launcher.
    fn open_hearth(&self) {
        toggle_hearth(&self.shared, &self.recon);
    }

    /// The unified catalog as tab-separated rows (the
    /// `tongs catalog list` format), for surfaces that speak
    /// D-Bus rather than shelling to the CLI. Parsing happens
    /// here in Rust, never in a renderer (the Dec 23 rule).
    fn catalog_rows(&self) -> String {
        let state = tongs::catalog::load_state(&tongs::catalog::state_path());
        let entries = tongs::catalog::build_catalog(
            &tongs::library::steam_root(),
            tongs::catalog::load_desktop_entries(&tongs::catalog::desktop_dirs()),
            &window_app_ids(),
            &state,
        );
        tongs::catalog::format_rows(&entries, false)
    }

    fn open_quick_settings(&self) {
        noctalia_panel_toggle("akinus/niello-handheld:quick");
    }

    fn toggle_osk(&self) {
        osk_toggle(&self.shared, &self.recon);
    }

    /// Name of the handheld-plugin panel currently holding
    /// the shell's focus ("" when none); the `tongs state`
    /// panel= line and the verification read-back.
    fn panel(&self) -> String {
        self.shared
            .lock()
            .map(|s| s.panel.clone())
            .unwrap_or_default()
    }

    /// Panel focus state (audit gap 11), driven by the
    /// handheld plugin's service as its panels open and
    /// close. While a panel is held in shell mode the
    /// reconciler swaps the pad to the panel profile, where
    /// RT is Enter (activate the highlighted item) instead
    /// of a mouse click at the pointer's resting place.
    /// A close only clears the state when it names the panel
    /// currently held (or names none), so an open/close race
    /// between two panels cannot clear the wrong one; the
    /// plugin service also asserts the cleared state once at
    /// startup, and game entry clears it in the reconciler.
    fn set_panel_open(&self, name: String, open: bool) {
        let changed = match self.shared.lock() {
            Ok(mut sh) => {
                if open {
                    if sh.panel != name {
                        sh.panel = name.clone();
                        true
                    } else {
                        false
                    }
                } else if sh.panel == name || name.is_empty() {
                    if sh.panel.is_empty() {
                        false
                    } else {
                        sh.panel.clear();
                        true
                    }
                } else {
                    false
                }
            }
            Err(_) => false,
        };
        if changed {
            eprintln!(
                "tongs: panel state: {} {}",
                if open { "open" } else { "closed" },
                name
            );
            // The witness must not sit under a panel
            // intercepting its clicks (spec 3.4): it unmaps
            // while any panel is held and remaps on close if
            // the OSK is still shown.
            tongs::witness::set_panel_open(open);
            self.recon.bump();
        }
    }

    /// Verification hook for the pad dispatch (spec 6.7
    /// amendment; spec 8.8): feed one pad event into
    /// dispatch_ui_event — literally the same function the
    /// InputPlumber watcher runs — so the OSK machinery, the
    /// keys layers, press-to-capture and the vocabulary
    /// translations can be exercised without a physical pad.
    /// Remote input injection cannot prove physical pad
    /// behaviour; this only drives the daemon's own dispatch.
    fn osk_event(&self, event: String, value: f64) {
        dispatch_ui_event(&self.shared, &self.recon, &event, value);
    }

    /// Arm press-to-capture (spec 8.7): writes the capture
    /// profile and flags the capture active; the reconciler swaps
    /// it in and restores the mode profile when the capture
    /// completes, times out, or is cancelled. Returns false when a
    /// capture is already running or the profile cannot be
    /// written.
    fn start_capture(&self) -> bool {
        if let Err(e) = tongs::binds::write_capture_profile() {
            eprintln!("tongs: capture: cannot write capture profile: {e}");
            return false;
        }
        let started = match self.shared.lock() {
            Ok(mut sh) => sh.capture.start(Instant::now()),
            Err(_) => false,
        };
        if started {
            self.recon.bump();
        }
        started
    }

    /// Capture state: "idle", "pending", "timeout", or the id of
    /// the control that was pressed.
    fn capture_status(&self) -> String {
        match self.shared.lock() {
            Ok(mut sh) => {
                sh.capture.check_timeout(Instant::now());
                sh.capture.status()
            }
            Err(_) => "idle".to_string(),
        }
    }

    fn cancel_capture(&self) {
        if let Ok(mut sh) = self.shared.lock() {
            sh.capture.cancel();
        }
        self.recon.bump();
    }

    fn verify_pin(&self, pin: String) -> String {
        pin_attempt(&pin)
    }
}

fn pin_attempt(pin: &str) -> String {
    let vpath = tongs::pin::default_verifier_path();
    let spath = tongs::pin::default_state_path();
    let verifier = match PinVerifier::load(&vpath) {
        Ok(v) => v,
        Err(_) => return "not-configured".to_string(),
    };
    let mut state = AttemptState::load(&spath);
    let outcome = state.attempt(&verifier, pin, SystemTime::now());
    let _ = state.save(&spath);
    match outcome {
        AttemptOutcome::Ok => "ok".to_string(),
        AttemptOutcome::WrongPin { attempts_left } => format!("wrong:{attempts_left}"),
        AttemptOutcome::Backoff { retry_after } => {
            format!("backoff:{}", retry_after.as_secs())
        }
        AttemptOutcome::PinDisabled => "disabled".to_string(),
    }
}

/// Resolve a TDP name (profile name or custom wattage) to
/// watts for this device and power state. Shared by the
/// global set path and the per-game override path so both
/// clamp and gate identically.
fn resolve_tdp_watts(
    name: &str,
    dev: &tongs::hardware::DeviceProfile,
    on_ac: bool,
) -> anyhow::Result<u32> {
    let profile = match name.to_lowercase().as_str() {
        "silent" => TdpProfile::Silent,
        "performance" => TdpProfile::Performance,
        "turbo" => TdpProfile::Turbo,
        "turbo-ac" | "turbo_ac" => TdpProfile::TurboAc,
        other => {
            let w: u32 = other
                .parse()
                .map_err(|_| anyhow::anyhow!("unknown TDP profile: {name}"))?;
            TdpProfile::Custom(w)
        }
    };
    if !profile.available(on_ac) {
        anyhow::bail!("{name} is only available on AC power");
    }
    Ok(profile.watts(dev, on_ac))
}

fn set_tdp_by_name(name: &str) -> anyhow::Result<()> {
    let dev = detect_current();
    let mut backend = PowerStationBackend::new();
    let st = backend.get_power_state()?;
    let watts = resolve_tdp_watts(name, dev, st.on_ac)?;
    backend.set_tdp_w(watts)
}

// ── Watchdog (spec 7.4) ──────────────────────────────────────────

fn watchdog() -> anyhow::Result<()> {
    // One job: if the daemon is dead, leave the pad in game profile
    // with PASS intercept (usable in the current app, reclaim still
    // armed at the InputPlumber level) and restart the daemon.
    let ip = InputPlumber::new();
    let mut inactive_checks = 0u32;
    loop {
        let active = std::process::Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", "tongs.service"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if active {
            inactive_checks = 0;
        } else {
            inactive_checks += 1;
            if inactive_checks >= 2 {
                let _ = ip.apply_mode(
                    InterceptMode::Pass,
                    &profile_path("niello-game"),
                );
                let _ = std::process::Command::new("systemctl")
                    .args(["--user", "start", "tongs.service"])
                    .status();
                inactive_checks = 0;
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

// ── Entry points ─────────────────────────────────────────────────

/// Apply the recorded hardware preferences at daemon start
/// (spec 9.4): the charge limit (user's [hardware] choice, else
/// the device profile default — 80 percent on every current
/// profile) and the fan curve when the user picked a preset.
/// The ASUS charge threshold is not guaranteed to survive a
/// reboot, so the desired values live in tongs.toml and are
/// re-applied here, never assumed. The sysfs files are
/// root-only until the image's niello-hw-perms.service lands;
/// that service runs at boot and the daemon at login, with no
/// ordering guarantee between them, so this retries quietly
/// for a few minutes and logs the final outcome either way.
fn apply_hardware_prefs_at_start() {
    let table = load_overrides();
    let dev = detect_current();
    let charge = table
        .hardware_charge_limit()
        .unwrap_or(dev.charge_limit_default_pct);
    let fan = table.hardware_fan_curve().and_then(FanCurve::preset);
    let mut backend = PowerStationBackend::new();
    let mut charge_done = false;
    let mut fan_done = fan.is_none();
    for attempt in 0..15 {
        if !charge_done {
            match backend.set_charge_limit_pct(charge) {
                Ok(()) => {
                    charge_done = true;
                    eprintln!(
                        "tongs: hardware: charge limit {charge}% applied at start (read-back verified)"
                    );
                }
                Err(e) => {
                    if attempt == 14 {
                        eprintln!("tongs: hardware: charge limit {charge}% NOT applied: {e}");
                    }
                }
            }
        }
        if !fan_done {
            if let Some(curve) = &fan {
                match backend.set_fan_curve(curve) {
                    Ok(()) => {
                        fan_done = true;
                        eprintln!("tongs: hardware: fan curve applied at start (read-back verified)");
                    }
                    Err(e) => {
                        if attempt == 14 {
                            eprintln!("tongs: hardware: fan curve NOT applied: {e}");
                        }
                    }
                }
            }
        }
        if charge_done && fan_done {
            return;
        }
        std::thread::sleep(Duration::from_secs(20));
    }
}

async fn run_daemon() -> anyhow::Result<()> {
    std::thread::spawn(apply_hardware_prefs_at_start);
    spawn_doctor_thread();
    let shared = Arc::new(Mutex::new(Shared {
        mode: Mode::Shell,
        tdp_profile_name: "performance".to_string(),
        capture: tongs::binds::CaptureState::default(),
        launcher: LauncherPairing::default(),
        osk: OskState::new(),
        scroll: tongs::scroll::StickScroll::new(),
        osk_extent: (0, 0),
        osk_height: load_overrides().osk_height(),
        im: tongs::imbridge::ImTracker::default(),
        osk_auto_show: load_overrides().osk_auto_show(),
        osk_suppress_kb: load_overrides().osk_suppress_kb(),
        osk_own_surface: load_overrides().osk_own_surface(),
        im_password: false,
        osk_layer_press: None,
        osk_gen: 0,
        layer: 0,
        game_dualsense: false,
        l3_hold: XHold::default(),
        guide_hold: XHold::default(),
        panel: String::new(),
        focused_app: None,
        last_app: None,
        game_tdp: None,
        resolved: ResolvedState::default(),
        temp_override: None,
        store_gen: 0,
        reresolve: false,
    }));
    let core_shared = shared.clone();
    let recon_shared = shared.clone();
    let ui_shared = shared.clone();
    let tick_shared = shared.clone();
    let im_shared = shared.clone();
    let recon_signal = Arc::new(ReconSignal::new());
    let core_signal = recon_signal.clone();
    std::thread::spawn(move || {
        let mut core = DaemonCore {
            sm: StateMachine::new(),
            ip: InputPlumber::new(),
            niri: NiriClient::from_env().ok(),
            windows: HashMap::new(),
            workspaces: HashMap::new(),
            history: FocusHistory::default(),
            overrides: load_overrides(),
            overrides_mtime: std::fs::metadata(user_overrides_path())
                .and_then(|m| m.modified())
                .ok(),
            profiles_mtime: std::fs::metadata(tongs::binds::user_profiles_dir())
                .and_then(|m| m.modified())
                .ok(),
            shared: core_shared,
            signal: core_signal,
            last_focus: None,
            pending_toast: None,
            last_toasted: String::new(),
            focused_id: None,
            last_reconcile: Instant::now(),
        };
        core.run();
    });
    let service = TongsService {
        shared,
        device: detect_current(),
        recon: recon_signal.clone(),
    };
    let _conn = zbus::connection::Builder::session()?
        .name("org.niello.Tongs")?
        .serve_at("/org/niello/Tongs", service)?
        .build()
        .await?;
    tokio::spawn(watch_inputplumber_ui_events(ui_shared, recon_signal.clone()));
    // Input-method bridge (auto-show on text focus): the
    // bridge thread owns a Wayland connection and the seat's
    // zwp_input_method_v2 object; net focus transitions land
    // here and the tracker decides what they mean for the OSK.
    // All show/hide still funnels through osk_set, so profile
    // precedence and step mode engage exactly as for a manual
    // show. Disabled by [osk] auto_show = false in tongs.toml.
    {
        let auto_show = im_shared
            .lock()
            .map(|s| s.osk_auto_show)
            .unwrap_or(true);
        if auto_show {
            let (im_tx, im_rx) =
                std::sync::mpsc::channel::<tongs::imbridge::ImFocusEvent>();
            tongs::imbridge::spawn(im_tx);
            let im_signal = recon_signal.clone();
            std::thread::Builder::new()
                .name("tongs-im-glue".into())
                .spawn(move || {
                    while let Ok(ev) = im_rx.recv() {
                        // Purpose changes only update the
                        // password flag (prediction gating);
                        // they are not focus transitions.
                        if let tongs::imbridge::ImFocusEvent::Purpose {
                            password,
                        } = ev
                        {
                            if let Ok(mut sh) = im_shared.lock() {
                                sh.im_password = password;
                            }
                            eprintln!(
                                "tongs: imbridge: field purpose {}",
                                if password { "password" } else { "normal" }
                            );
                            continue;
                        }
                        let action = match im_shared.lock() {
                            Ok(mut sh) => {
                                let shell = sh.mode == Mode::Shell;
                                // Iron's own overlays (palette,
                                // settings, find) own the pad
                                // while they are up: their entry's
                                // text claim must not auto-show
                                // the OSK over them. A physical
                                // keyboard attached suppresses
                                // auto-show the same way (spec
                                // 3.7): with real keys present the
                                // OSK is a nuisance, and manual
                                // summon still works.
                                let suppressed = tongs::imbridge::iron_overlay_open()
                                    || (sh.osk_suppress_kb
                                        && tongs::kbdetect::physical_keyboard_present());
                                // T9: a blur while the pad is in
                                // the Window state converts an
                                // auto-owned show to manual
                                // instead of hiding it.
                                let in_window = sh.osk.focus() == OskFocus::Window;
                                sh.im.on_focus(
                                    ev == tongs::imbridge::ImFocusEvent::Activated,
                                    shell,
                                    osk_shown(),
                                    suppressed,
                                    in_window,
                                )
                            }
                            Err(_) => None,
                        };
                        if let Some(show) = action {
                            eprintln!(
                                "tongs: imbridge: text focus {} -> osk {}",
                                if show { "gained" } else { "lost" },
                                if show { "show" } else { "hide" },
                            );
                            osk_set_src(&im_shared, &im_signal, show, true);
                        }
                    }
                })
                .expect("spawn im glue thread");
        }
    }
    // Pointer witness + dead reckoning (replication spec
    // 3.3): the witness thread owns a layer-shell surface for
    // the OSK's lifetime and streams compositor-truth pointer
    // positions; the reckoning thread streams InputPlumber
    // mouse deltas for the witness-blind OSK rectangle. Both
    // feed the OSK model and nothing else — the model owns
    // every routing decision.
    {
        let (wit_tx, wit_rx) = std::sync::mpsc::channel::<tongs::witness::WitnessEvent>();
        tongs::witness::init(wit_tx);
        let wit_shared = tick_shared.clone();
        std::thread::Builder::new()
            .name("tongs-witness-glue".into())
            .spawn(move || {
                while let Ok(ev) = wit_rx.recv() {
                    handle_witness_event(&wit_shared, ev);
                }
            })
            .expect("spawn witness glue thread");
        let (dr_tx, dr_rx) = std::sync::mpsc::channel::<(f64, f64)>();
        tongs::pointerdr::spawn(dr_tx);
        let dr_shared = tick_shared.clone();
        std::thread::Builder::new()
            .name("tongs-pointerdr-glue".into())
            .spawn(move || {
                while let Ok((dx, dy)) = dr_rx.recv() {
                    if let Ok(mut sh) = dr_shared.lock() {
                        sh.osk.pointer_drift(dx, dy, Instant::now());
                    }
                }
            })
            .expect("spawn pointerdr glue thread");
        // Own keyboard surface (Phase 3): the listener and
        // the line consumer. Started only when the surface
        // is enabled; shows spawn the process via oskown.
        let own_surface = tick_shared
            .lock()
            .map(|s| s.osk_own_surface)
            .unwrap_or(false);
        if own_surface {
            let (own_tx, own_rx) = std::sync::mpsc::channel::<String>();
            tongs::oskown::init(own_tx);
            let own_shared = tick_shared.clone();
            std::thread::Builder::new()
                .name("tongs-oskown-glue".into())
                .spawn(move || {
                    while let Ok(line) = own_rx.recv() {
                        handle_surface_line(&own_shared, &line);
                    }
                })
                .expect("spawn oskown glue thread");
        }
    }
    // OSK repeat ticker (spec 6.7 amendment): drives the model's
    // hold-to-repeat timers (stick stepping at its proportional
    // rate, X Backspace, caret bumpers) on a 20 ms cadence. The
    // same cadence drives the stick scroll engine (Dec 31,
    // 2026): its arbitration gate is evaluated here, under the
    // lock — shell mode, base layer, no panel holding the
    // shell, no press-to-capture, and the OSK down. While the
    // OSK is up the ui_* stream belongs to the stepper and the
    // engine is halted, so the stick never scrolls the app
    // behind the keyboard.
    std::thread::spawn(move || {
        let mut last = Instant::now();
        let mut last_surface_state = String::new();
        loop {
            std::thread::sleep(Duration::from_millis(20));
            let now = Instant::now();
            let dt = now.duration_since(last);
            last = now;
            let (effects, extent, scroll_out) = match tick_shared.lock() {
                Ok(mut sh) => {
                    let fx = sh.osk.tick(now);
                    let scroll_enabled = sh.mode == Mode::Shell
                        && sh.layer == 0
                        && sh.panel.is_empty()
                        && !sh.capture.active
                        && !osk_shown();
                    let out = sh.scroll.tick(now, dt, scroll_enabled);
                    (fx, sh.osk_extent, out)
                }
                Err(_) => continue,
            };
            if !effects.is_empty() {
                exec_osk_effects(effects, extent);
            }
            // Own-surface state sync: the surface renders
            // exactly what this line says; send on change
            // only (the ticker's 20 ms cadence bounds the
            // latency of a highlight move).
            {
                // The ticker is the ONLY state sender (the
                // hide path in osk_set used to send shown=0
                // directly, which desynced this dedup: the
                // next show's line compared equal to the
                // stale last-sent line and was swallowed —
                // device-caught Dec 31, 2026).
                let line = match tick_shared.lock() {
                    Ok(sh) if sh.osk_own_surface => Some(if sh.osk.shown {
                        osk_surface_state(&sh)
                    } else {
                        "state shown=0".to_string()
                    }),
                    _ => None,
                };
                if let Some(line) = line {
                    if line != last_surface_state {
                        tongs::oskown::send_state(&line);
                        last_surface_state = line;
                    }
                }
            }
            match scroll_out {
                tongs::scroll::Output::Scroll(dx, dy) => {
                    tongs::vpointer::scroll(dx, dy)
                }
                tongs::scroll::Output::Stop => tongs::vpointer::scroll_stop(),
                tongs::scroll::Output::Idle => {}
            }
        }
    });
    // The reconciler keeps every composite device on the current
    // mode's profile + intercept, retrying until a device exists
    // and re-applying when one is (re)created; the signal watcher
    // wakes it immediately on InputPlumber changes.
    {
        let recon_sig = recon_signal.clone();
        std::thread::spawn(move || reconcile_loop(recon_shared, recon_sig));
    }
    tokio::spawn(watch_inputplumber_device_events(recon_signal.clone()));
    tokio::spawn(watch_sleep_resume(recon_signal));
    std::future::pending::<()>().await;
    Ok(())
}

fn run_launch(
    battery: bool,
    gamescope: bool,
    app: Option<String>,
    command: Vec<String>,
) -> anyhow::Result<()> {
    let table = load_overrides();
    let ov = app.as_deref().and_then(|a| table.lookup(a));
    let fps_limit = table.perf().fps_limit.unwrap_or(0);
    let preset = tongs::launch::preset_for(ov, battery, gamescope, fps_limit);
    // Per-game fix (audit row 4): launch options wrap the game
    // command first (innermost), the gamescope preset wraps
    // that; the fix's env pairs become the child's environment.
    let fixed = tongs::launch::apply_launch_options(
        &command,
        ov.and_then(|o| o.launch_options.as_deref()),
    );
    let wrapped = preset.wrap(&fixed);
    if wrapped.is_empty() {
        anyhow::bail!("empty launch command");
    }
    let mut cmd = std::process::Command::new(&wrapped[0]);
    cmd.args(&wrapped[1..]);
    for (k, v) in tongs::launch::parse_env(ov.and_then(|o| o.env.as_deref())) {
        cmd.env(k, v);
    }
    let status = cmd.status()?;
    std::process::exit(status.code().unwrap_or(1));
}

fn run_pin(cmd: PinCmd) -> anyhow::Result<()> {
    let vpath = tongs::pin::default_verifier_path();
    let spath = tongs::pin::default_state_path();
    match cmd {
        PinCmd::Set => {
            let pin = rpassword_prompt()?;
            let mut salt = [0u8; 16];
            fill_random(&mut salt);
            let v = PinVerifier::new(&pin, salt)?;
            if let Some(parent) = vpath.parent() {
                std::fs::create_dir_all(parent)?;
            }
            v.save(&vpath)?;
            println!("PIN set (verifier at {})", vpath.display());
            Ok(())
        }
        PinCmd::Verify { pin } => {
            let outcome = pin_attempt(&pin);
            println!("{outcome}");
            if outcome == "ok" {
                Ok(())
            } else {
                std::process::exit(1);
            }
        }
        PinCmd::Status => {
            let configured = vpath.exists();
            let st = AttemptState::load(&spath);
            println!(
                "configured={} failures={} pin_disabled={}",
                configured, st.failures, st.pin_disabled
            );
            Ok(())
        }
        PinCmd::ResetAfterPassword => {
            let mut st = AttemptState::load(&spath);
            st.reset_after_password_unlock();
            st.save(&spath)?;
            println!("PIN attempt state reset");
            Ok(())
        }
    }
}

fn rpassword_prompt() -> anyhow::Result<String> {
    // Minimal tty prompt without an extra crate: read a line from
    // /dev/tty with echo disabled via stty.
    let _ = std::process::Command::new("stty")
        .args(["-echo", "-F", "/dev/tty"])
        .status();
    eprint!("New PIN (min {} digits): ", tongs::pin::MIN_PIN_LEN);
    let mut line = String::new();
    {
        let tty = std::fs::File::open("/dev/tty")?;
        let mut reader = std::io::BufReader::new(tty);
        reader.read_line(&mut line)?;
    }
    let _ = std::process::Command::new("stty")
        .args(["echo", "-F", "/dev/tty"])
        .status();
    eprintln!();
    Ok(line.trim().to_string())
}

fn fill_random(buf: &mut [u8]) {
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(buf);
    }
}

fn run_binds(cmd: BindsCmd) -> anyhow::Result<()> {
    use tongs::binds;
    match cmd {
        BindsCmd::Actions => {
            // One catalogue for the picker: shell/mouse entries
            // first, then the executable niri/Noctalia actions,
            // then the keyboard list. Rows are
            // spec <TAB> label <TAB> category; category order
            // is first-seen order and the panel preserves it.
            for (spec, label, cat) in tongs::actions::PICKER_HEAD {
                println!("{spec}\t{label}\t{cat}");
            }
            for e in tongs::actions::ACTIONS {
                println!("{}\t{}\t{}", e.spec, e.label, e.category);
            }
            for (spec, label, cat) in tongs::actions::PICKER_KEYS {
                println!("{spec}\t{label}\t{cat}");
            }
            Ok(())
        }
        BindsCmd::List { profile } => {
            let profile = profile.as_deref().unwrap_or(binds::SHELL_PROFILE);
            let (doc, _path) = binds::load_or_seed(profile)?;
            for c in binds::CONTROLS {
                let targets = binds::binding_of(&doc, c);
                let kind = match c.source {
                    binds::SourceKind::Button(_) => "button",
                    binds::SourceKind::Trigger(_) => "trigger",
                    binds::SourceKind::AxisDir(_, _) => "axisdir",
                    binds::SourceKind::Axis(_) => "axis",
                };
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    c.id,
                    c.display,
                    c.group,
                    if c.reserved { "1" } else { "0" },
                    binds::binding_spec(&targets),
                    binds::binding_label(&targets),
                    kind,
                );
            }
            Ok(())
        }
        BindsCmd::Set {
            control,
            spec,
            profile,
        } => {
            let profile_name = profile.as_deref().unwrap_or(binds::SHELL_PROFILE);
            let c = binds::control(&control).ok_or_else(|| {
                anyhow::anyhow!(
                    "unknown control {control}; known: {}",
                    binds::CONTROLS
                        .iter()
                        .map(|c| c.id)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
            // "gamepad:self" is the surface's passthrough: the
            // control's own gamepad button. Only button sources
            // have a verified target grammar for it.
            let spec = if spec.contains("gamepad:self") {
                match c.source {
                    binds::SourceKind::Button(b) => {
                        spec.replace("gamepad:self", &format!("gamepad:{b}"))
                    }
                    _ => anyhow::bail!(
                        "gamepad:self (passthrough) is only available for button controls"
                    ),
                }
            } else {
                spec
            };
            let targets = binds::parse_binding(&spec)?;
            // Item 9 guard (vocabulary audit follow-up,
            // Jan 1, 2027): keyboard targets sourced from the
            // analog triggers emit nothing on the physical
            // path — Gabriel's witnessed RT/LT presses in
            // niello-keys produced nothing at all — and a
            // catalogue action's chord is keyboard targets,
            // so both are refused on trigger controls. Trigger
            // bindings ride dbus: vocabulary names, which the
            // daemon translates per profile (vocab.rs).
            if matches!(c.source, binds::SourceKind::Trigger(_)) {
                if let Some(ts) = &targets {
                    if ts.iter().any(|t| {
                        matches!(t, binds::Target::Keyboard(_) | binds::Target::Action(_))
                    }) {
                        anyhow::bail!(
                            "trigger controls cannot carry keyboard or action targets: \
                             InputPlumber emits nothing for keyboard targets sourced \
                             from the analog triggers (audit item 9). Bind a dbus: \
                             vocabulary name instead; the daemon translates it."
                        );
                    }
                }
            }
            let (mut doc, _) = binds::load_or_seed(profile_name)?;
            binds::set_binding(&mut doc, c, targets.clone())?;
            let path = binds::save_user_profile(profile_name, &doc)?;
            // Live-reload only when the edited profile is the one
            // loaded; otherwise the file persists and the
            // daemon's normal apply picks it up when that profile
            // next becomes active. The reconciler cannot see this
            // change itself: the profile NAME does not change.
            let ip = InputPlumber::new();
            let mut reloaded = false;
            if let Ok(devices) = ip.composite_devices() {
                for d in &devices {
                    if ip.get_profile_name(d).as_deref() == Some(profile_name) {
                        ip.apply_to_device(d, InterceptMode::Pass, &path.to_string_lossy())?;
                        reloaded = true;
                    }
                }
            }
            println!(
                "{} -> {} (saved {}; {})",
                c.id,
                binds::binding_label(&targets.unwrap_or_default()),
                path.display(),
                if reloaded { "applied live" } else { "applies on next shell entry" },
            );
            Ok(())
        }
        BindsCmd::Capture => {
            let call = |method: &str| -> anyhow::Result<String> {
                let out = std::process::Command::new("busctl")
                    .args([
                        "--user", "call", "org.niello.Tongs", "/org/niello/Tongs",
                        "org.niello.Tongs", method,
                    ])
                    .output()?;
                if !out.status.success() {
                    anyhow::bail!(
                        "busctl {method} failed: {}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                }
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
            };
            if call("StartCapture")? != "b true" {
                anyhow::bail!("capture did not start (already running?)");
            }
            let deadline = Instant::now() + binds::CAPTURE_TIMEOUT + Duration::from_secs(3);
            loop {
                let reply = call("CaptureStatus")?;
                // Reply shape: s "south"
                let status = reply
                    .trim_start_matches("s ")
                    .trim_matches('"')
                    .to_string();
                if status != "pending" {
                    println!("{status}");
                    if status == "timeout" || status == "idle" {
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                if Instant::now() > deadline {
                    anyhow::bail!("capture timed out waiting for the daemon");
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
}

fn run_hw(cmd: HwCmd) -> anyhow::Result<()> {
    let dev = detect_current();
    match cmd {
        HwCmd::Info => {
            let mut backend = PowerStationBackend::new();
            let st = backend.get_power_state()?;
            println!("device={}", dev.id);
            println!("tdp_range={}..{}W", dev.tdp_min_w, dev.tdp_max_w);
            println!("tdp_w={:?}", st.tdp_w);
            println!("on_ac={}", st.on_ac);
            println!("battery_pct={:?}", st.battery_pct);
            println!("charge_limit_pct={:?}", st.charge_limit_pct);
            match &st.fan {
                Some(f) => println!("fan_rpm={:?}", f.rpm),
                None => println!("fan_rpm=unavailable"),
            }
            Ok(())
        }
        HwCmd::SetTdp { profile } => {
            set_tdp_by_name(&profile)?;
            println!("tdp profile set: {profile}");
            Ok(())
        }
        HwCmd::CycleTdp => {
            let mut backend = PowerStationBackend::new();
            let st = backend.get_power_state()?;
            let cur = st.tdp_w.unwrap_or(dev.levels[1].1);
            let levels = [
                dev.levels[0].1,
                dev.levels[1].1,
                dev.levels[2].1,
                dev.turbo_ac_w,
            ];
            let next = levels
                .iter()
                .copied()
                .filter(|w| *w != dev.turbo_ac_w || st.on_ac)
                .find(|w| *w > cur)
                .unwrap_or(dev.levels[0].1);
            backend.set_tdp_w(next.clamp(dev.tdp_min_w, dev.tdp_max_w))?;
            println!("tdp set: {next}W");
            Ok(())
        }
        HwCmd::SetChargeLimit { pct } => {
            if !(60..=100).contains(&pct) {
                anyhow::bail!("charge limit must be 60..=100");
            }
            // Record the desired value first: the daemon
            // re-applies it at every start (the ASUS threshold
            // is not guaranteed to survive a reboot), so the
            // preference must exist even when today's apply
            // cannot land (root-only sysfs, image-pending
            // permissions).
            persist_hardware_pref("charge_limit", &pct.to_string())?;
            println!("charge limit recorded: {pct}% (applies at daemon start)");
            let mut backend = PowerStationBackend::new();
            match backend.set_charge_limit_pct(pct) {
                Ok(()) => {
                    println!("charge limit set: {pct}% (read-back verified)");
                    Ok(())
                }
                Err(e) => {
                    println!("charge limit NOT applied now: {e}");
                    Err(e)
                }
            }
        }
        HwCmd::Fan => {
            let mut backend = PowerStationBackend::new();
            let st = backend.get_power_state()?;
            match &st.fan {
                Some(f) => {
                    println!(
                        "fan_rpm={}",
                        f.rpm
                            .iter()
                            .map(|r| r.map(|v| v.to_string()).unwrap_or_else(|| "-1".into()))
                            .collect::<Vec<_>>()
                            .join(",")
                    );
                    println!("fan_curve_enable={:?}", f.curve_enable);
                    match &f.curve {
                        Some(c) => {
                            for (i, p) in c.points.iter().enumerate() {
                                println!("fan_curve_point{}={}C:{}%", i + 1, p.temp_c, p.pwm_pct);
                            }
                        }
                        None => println!("fan_curve=unavailable"),
                    }
                }
                None => println!("fan=unavailable"),
            }
            Ok(())
        }
        HwCmd::SetFanCurve { preset } => {
            let curve = FanCurve::preset(&preset).ok_or_else(|| {
                anyhow::anyhow!(
                    "unknown fan curve preset {preset:?}; choose one of: {}",
                    FanCurve::PRESET_NAMES.join(", ")
                )
            })?;
            persist_hardware_pref("fan_curve", &format!("\"{preset}\""))?;
            println!("fan curve recorded: {preset} (applies at daemon start)");
            let mut backend = PowerStationBackend::new();
            match backend.set_fan_curve(&curve) {
                Ok(()) => {
                    println!("fan curve set: {preset} (read-back verified)");
                    Ok(())
                }
                Err(e) => {
                    println!("fan curve NOT applied now: {e}");
                    Err(e)
                }
            }
        }
    }
}

/// Persist one [hardware] preference into the user's
/// tongs.toml, preserving the rest of the file (app overrides,
/// keybind-era settings, comments) byte-for-byte outside the
/// one line.
fn persist_hardware_pref(key: &str, value: &str) -> anyhow::Result<()> {
    let path = user_overrides_path();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let new = tongs::profile::set_hardware_value(&text, key, value);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, new)?;
    Ok(())
}

/// Persist one per-app override key into the user's
/// tongs.toml (None clears it), preserving the rest of the
/// file. The running daemon picks the change up on the next
/// focus change (mtime reload in DaemonCore).
fn persist_app_pref(app_id: &str, key: &str, value: Option<&str>) -> anyhow::Result<()> {
    let path = user_overrides_path();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let new = tongs::profile::set_app_value(&text, app_id, key, value);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, new)?;
    Ok(())
}

/// Persist one [perf] key into the user's tongs.toml.
fn persist_perf_pref(key: &str, value: &str) -> anyhow::Result<()> {
    let path = user_overrides_path();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let new = tongs::profile::set_section_value(&text, "[perf]", key, Some(value));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, new)?;
    Ok(())
}

fn game_row(app_id: &str, ov: &tongs::profile::AppOverride) -> String {
    // "-" marks an unset field: the panel splits rows on tabs
    // and empty fields would shift the columns.
    let dash = |s: String| if s.is_empty() { "-".to_string() } else { s };
    format!(
        "{}\t{}\t{}\t{}",
        app_id,
        dash(ov.tdp.as_ref().map(|t| t.display()).unwrap_or_default()),
        dash(ov.launch_preset.clone().unwrap_or_default()),
        dash(ov.virtual_target.clone().unwrap_or_default()),
    )
}

fn run_game(cmd: GameCmd) -> anyhow::Result<()> {
    match cmd {
        GameCmd::List => {
            let table = load_overrides();
            for (app_id, ov) in table.iter() {
                if ov.has_perf_choice() {
                    println!("{}", game_row(app_id, ov));
                }
            }
            Ok(())
        }
        GameCmd::Get { app_id } => {
            let table = load_overrides();
            match table.lookup(&app_id) {
                Some(ov) => {
                    println!("app_id={app_id}");
                    println!("tdp={}", ov.tdp.as_ref().map(|t| t.display()).unwrap_or_default());
                    println!("launch_preset={}", ov.launch_preset.clone().unwrap_or_default());
                    println!("virtual_target={}", ov.virtual_target.clone().unwrap_or_default());
                    println!("gamescope={}", ov.gamescope.map(|b| b.to_string()).unwrap_or_default());
                    println!("fix_note={}", ov.fix_note.clone().unwrap_or_default());
                    println!("launch_options={}", ov.launch_options.clone().unwrap_or_default());
                    println!("env={}", ov.env.clone().unwrap_or_default());
                }
                None => println!("app_id={app_id}\ntdp=\nlaunch_preset=\nvirtual_target=\ngamescope=\nfix_note=\nlaunch_options=\nenv="),
            }
            Ok(())
        }
        GameCmd::Set {
            app_id,
            tdp,
            preset,
            virtual_target,
            fix_note,
            launch_options,
            env,
        } => {
            if let Some(t) = &tdp {
                if t.eq_ignore_ascii_case("global") || t.eq_ignore_ascii_case("clear") {
                    persist_app_pref(&app_id, "tdp", None)?;
                    println!("{app_id}: tdp cleared (global)");
                } else {
                    let setting = tongs::profile::TdpSetting::parse_cli(t);
                    // Validate against the device now so a typo
                    // fails at set time, not silently at focus.
                    let dev = detect_current();
                    let mut backend = PowerStationBackend::new();
                    let on_ac = backend.get_power_state().map(|st| st.on_ac).unwrap_or(false);
                    resolve_tdp_watts(&setting.as_cli_name(), dev, on_ac).or_else(|e| {
                        // turbo-ac off AC is a valid stored
                        // choice (it applies when docked); only
                        // unknown names are hard errors.
                        if t.to_lowercase().starts_with("turbo-ac") || t.to_lowercase().starts_with("turbo_ac") {
                            Ok(0)
                        } else {
                            Err(e)
                        }
                    })?;
                    persist_app_pref(&app_id, "tdp", Some(&setting.to_toml_scalar()))?;
                    println!("{app_id}: tdp = {}", setting.display());
                }
            }
            if let Some(p) = &preset {
                let p = p.to_lowercase();
                if !tongs::profile::LAUNCH_PRESETS.contains(&p.as_str()) {
                    anyhow::bail!(
                        "unknown launch preset {p:?}; choose one of: {}",
                        tongs::profile::LAUNCH_PRESETS.join(", ")
                    );
                }
                persist_app_pref(&app_id, "launch_preset", Some(&format!("\"{p}\"")))?;
                println!("{app_id}: launch_preset = {p}");
            }
            if let Some(v) = &virtual_target {
                let v = v.to_lowercase();
                if v == "none" || v == "clear" {
                    persist_app_pref(&app_id, "virtual_target", None)?;
                    println!("{app_id}: virtual_target cleared (xbox default)");
                } else if v == "xbox" || v == "dualsense" {
                    persist_app_pref(&app_id, "virtual_target", Some(&format!("\"{v}\"")))?;
                    println!("{app_id}: virtual_target = {v}");
                } else {
                    anyhow::bail!("unknown virtual target {v:?}; choose xbox, dualsense, or none");
                }
            }
            // Per-game fix fields (audit row 4). Free-form
            // strings, persisted verbatim (TOML-escaped); the
            // justification note and the fix travel together.
            for (key, val) in [
                ("fix_note", &fix_note),
                ("launch_options", &launch_options),
                ("env", &env),
            ] {
                if let Some(v) = val {
                    if v.eq_ignore_ascii_case("clear") {
                        persist_app_pref(&app_id, key, None)?;
                        println!("{app_id}: {key} cleared");
                    } else {
                        let esc = v.replace('\\', "\\\\").replace('"', "\\\"");
                        persist_app_pref(&app_id, key, Some(&format!("\"{esc}\"")))?;
                        println!("{app_id}: {key} = {v}");
                    }
                }
            }
            Ok(())
        }
    }
}

fn run_perf(cmd: PerfCmd) -> anyhow::Result<()> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    match cmd {
        PerfCmd::Get => {
            let perf = load_overrides().perf();
            println!("overlay={}", perf.overlay.map(|o| o.name()).unwrap_or("off"));
            println!("fps_limit={}", perf.fps_limit.unwrap_or(0));
            Ok(())
        }
        PerfCmd::Set { overlay, fps_limit } => {
            if let Some(o) = &overlay {
                let level = tongs::profile::OverlayLevel::parse(o)
                    .ok_or_else(|| anyhow::anyhow!("unknown overlay level {o:?}; choose off, fps, full"))?;
                persist_perf_pref("overlay", &format!("\"{}\"", level.name()))?;
                println!("overlay = {}", level.name());
            }
            if let Some(f) = fps_limit {
                if ![0, 30, 40, 60, 120].contains(&f) {
                    anyhow::bail!("fps limit must be one of 0 (off), 30, 40, 60, 120");
                }
                persist_perf_pref("fps_limit", &f.to_string())?;
                println!("fps_limit = {f}");
            }
            // Rewrite every MangoHud config the settings
            // reach (host + Flatpak sandboxes) so the change
            // is live for the next title launch.
            let perf = load_overrides().perf();
            let written = tongs::perf::write_mangohud_configs(&home, &perf)?;
            for p in &written {
                println!("mangohud_config={}", p.display());
            }
            Ok(())
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Daemon => run_daemon().await,
        Cmd::Watchdog => watchdog(),
        Cmd::Launch {
            battery,
            gamescope,
            app,
            command,
        } => run_launch(battery, gamescope, app, command),
        Cmd::Game { cmd } => run_game(cmd),
        Cmd::Perf { cmd } => run_perf(cmd),
        Cmd::Pin { cmd } => run_pin(cmd),
        Cmd::State => run_state(),
        Cmd::Windows => run_windows(),
        Cmd::Focus { id } => {
            let niri = NiriClient::from_env()?;
            niri.focus_window(id)
        }
        Cmd::SetRefresh { hz } => run_set_refresh(hz),
        Cmd::SetVrr { on } => run_set_vrr(parse_on_off(&on)?),
        Cmd::Hw { cmd } => run_hw(cmd),
        Cmd::Binds { cmd } => run_binds(cmd),
        Cmd::Action { spec } => {
            let entry = tongs::actions::by_spec(&spec)
                .ok_or_else(|| anyhow::anyhow!("unknown action spec: {spec}"))?;
            tongs::exec::execute(entry)
        }
        Cmd::Chords => {
            print!("{}", tongs::chords::render_kdl());
            Ok(())
        }
        Cmd::Library { cmd } => run_library(cmd),
        Cmd::Catalog { cmd } => run_catalog(cmd),
        Cmd::Profiles { cmd } => run_profiles(cmd),
        Cmd::Doctor { dry_run } => run_doctor(dry_run),
    }
}

/// The doctor's view of the world: the real store paths.
fn doctor_paths() -> tongs::doctor::DoctorPaths {
    tongs::doctor::DoctorPaths {
        shipped_dir: std::path::PathBuf::from("/usr/share/inputplumber/profiles"),
        user_dir: tongs::binds::user_profiles_dir(),
        shipped_table: Some(std::path::PathBuf::from(SHIPPED_OVERRIDES)),
        user_table: user_overrides_path(),
        desktop_dirs: tongs::catalog::desktop_dirs(),
    }
}

fn run_doctor(dry_run: bool) -> anyhow::Result<()> {
    let report = tongs::doctor::run(&doctor_paths(), dry_run)?;
    for line in report.lines() {
        println!("{line}");
    }
    println!(
        "doctor: {} created, {} repaired, {} pruned, {} skipped{}",
        report.created.len(),
        report.repaired.len(),
        report.pruned.len(),
        report.skipped,
        if dry_run { " (dry run)" } else { "" }
    );
    Ok(())
}

/// The daemon's doctor thread (auto-layer system): a pass
/// shortly after start, then a pass whenever any
/// applications directory changes (checked every 30 s —
/// installs and uninstalls land there), and a pass at
/// least every 15 minutes regardless. Worst-case detection
/// latency for a fresh install is one 30 s poll. The core
/// thread picks the doctor's file writes up through its
/// existing mtime reloads, so resolution goes live without
/// a restart.
fn spawn_doctor_thread() {
    std::thread::Builder::new()
        .name("tongs-doctor".into())
        .spawn(|| {
            let paths = doctor_paths();
            let fingerprint = |paths: &tongs::doctor::DoctorPaths| -> Vec<Option<std::time::SystemTime>> {
                paths
                    .desktop_dirs
                    .iter()
                    .map(|d| std::fs::metadata(d).and_then(|m| m.modified()).ok())
                    .collect()
            };
            let mut last_fp = fingerprint(&paths);
            let mut last_pass = std::time::Instant::now();
            let mut first = true;
            std::thread::sleep(std::time::Duration::from_secs(30));
            loop {
                let fp = fingerprint(&paths);
                let stale = last_pass.elapsed() > std::time::Duration::from_secs(15 * 60);
                if first || fp != last_fp || stale {
                    first = false;
                    match tongs::doctor::run(&paths, false) {
                        Ok(report) => {
                            for line in report.lines() {
                                eprintln!("tongs: doctor: {line}");
                            }
                            if report.touched() > 0 {
                                eprintln!(
                                    "tongs: doctor: pass complete: {} created, {} repaired, {} pruned",
                                    report.created.len(),
                                    report.repaired.len(),
                                    report.pruned.len()
                                );
                            }
                        }
                        Err(e) => eprintln!("tongs: doctor: pass failed: {e}"),
                    }
                    last_fp = fingerprint(&paths);
                    last_pass = std::time::Instant::now();
                }
                std::thread::sleep(std::time::Duration::from_secs(30));
            }
        })
        .ok();
}

/// Slug for a default profile name from an app id:
/// lowercased, dots and other non-name characters folded to
/// dashes ("com.spotify.Client" -> "com-spotify-client").
/// Unambiguous rather than pretty — the switcher passes a
/// display-derived name when it creates (proposal 5.2).
fn app_id_slug(app_id: &str) -> String {
    let mut s: String = app_id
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
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    s.trim_matches('-').to_string()
}

fn run_profiles(cmd: ProfilesCmd) -> anyhow::Result<()> {
    use tongs::store;
    let shipped_dir = std::path::PathBuf::from("/usr/share/inputplumber/profiles");
    let user_dir = tongs::binds::user_profiles_dir();
    match cmd {
        ProfilesCmd::List => {
            let table = load_overrides();
            for p in store::list_profiles(&shipped_dir, &user_dir, &table) {
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    p.name,
                    p.class.name(),
                    p.label,
                    p.origin.name(),
                    if p.internal { "1" } else { "0" },
                );
            }
            Ok(())
        }
        ProfilesCmd::Show { name } => {
            let table = load_overrides();
            let list = store::list_profiles(&shipped_dir, &user_dir, &table);
            let info = list
                .iter()
                .find(|p| p.name == name)
                .ok_or_else(|| anyhow::anyhow!("no such profile: {name}"))?;
            println!("name={}", info.name);
            println!("class={}", info.class.name());
            println!("label={}", info.label);
            println!("origin={}", info.origin.name());
            let user_path = tongs::binds::user_profile_path(&name);
            let shipped_path = tongs::binds::shipped_profile_path(&name);
            if user_path.exists() {
                println!("user_file={}", user_path.display());
            }
            if shipped_path.exists() {
                println!("shipped_file={}", shipped_path.display());
            }
            for (app, profile, his) in table.associations() {
                if profile == name {
                    println!("associated_app={app} ({})", if his { "yours" } else { "shipped" });
                }
            }
            Ok(())
        }
        ProfilesCmd::Copy { src, dst } => {
            let path = store::copy_profile(&shipped_dir, &user_dir, &src, &dst)?;
            println!("copied {src} -> {dst} ({})", path.display());
            Ok(())
        }
        ProfilesCmd::Create { name } => {
            let path = store::create_blank(&user_dir, &name)?;
            println!("created blank profile {name} ({})", path.display());
            Ok(())
        }
        ProfilesCmd::Delete { name, force } => {
            let table = load_overrides();
            let affected: Vec<String> = table
                .associations()
                .into_iter()
                .filter(|(_, p, his)| *p == name && *his)
                .map(|(app, _, _)| app)
                .collect();
            if !affected.is_empty() && !force {
                anyhow::bail!(
                    "profile {name} is associated with {} app(s): {}; \
                     those apps would fall back down the ladder. \
                     Re-run with --force to clear those associations and delete.",
                    affected.len(),
                    affected.join(", ")
                );
            }
            for app in &affected {
                persist_app_pref(app, "profile", None)?;
                persist_app_pref(app, "auto", None)?;
                println!("{app}: association cleared");
            }
            match store::delete_profile(&user_dir, &name)? {
                store::DeleteOutcome::RemovedUserCopy => {
                    println!("deleted your copy of {name}");
                }
                store::DeleteOutcome::NoUserCopy => {
                    println!("{name}: no user copy existed (factory state already in force)");
                }
            }
            Ok(())
        }
        ProfilesCmd::Rename { old, new } => {
            let table = load_overrides();
            let path = store::rename_profile(&shipped_dir, &user_dir, &old, &new)?;
            // Rewrite his associations; shipped associations
            // get user-layer entries to the new name (his
            // layer wins, so the rename takes effect for
            // them too).
            for (app, profile, _) in table.associations() {
                if profile == old {
                    persist_app_pref(&app, "profile", Some(&format!("\"{new}\"")))?;
                    // A rename is a deliberate act: the entry
                    // stops being doctor-managed.
                    persist_app_pref(&app, "auto", None)?;
                    println!("{app}: association -> {new}");
                }
            }
            println!("renamed {old} -> {new} ({})", path.display());
            Ok(())
        }
        ProfilesCmd::Associations => {
            let table = load_overrides();
            for (app, profile, his) in table.associations() {
                println!("{app}\t{profile}\t{}", if his { "yours" } else { "shipped" });
            }
            Ok(())
        }
        ProfilesCmd::Associate { app_id, profile } => {
            // The profile must exist (a file or declared
            // metadata): associating a typo would resolve the
            // app to an empty seeded scheme at focus time.
            let table = load_overrides();
            let known = store::list_profiles(&shipped_dir, &user_dir, &table)
                .iter()
                .any(|p| p.name == profile && !p.internal);
            if !known {
                anyhow::bail!("no such profile: {profile} (see `tongs profiles list`)");
            }
            persist_app_pref(&app_id, "profile", Some(&format!("\"{profile}\"")))?;
            // A hand-made association is his: clear any
            // doctor marker so the doctor stops managing
            // this entry (auto-layer system, Jan 1, 2027).
            persist_app_pref(&app_id, "auto", None)?;
            println!("{app_id}: profile = {profile} (yours)");
            Ok(())
        }
        ProfilesCmd::Unassociate { app_id } => {
            persist_app_pref(&app_id, "profile", None)?;
            persist_app_pref(&app_id, "auto", None)?;
            println!("{app_id}: association removed");
            Ok(())
        }
        ProfilesCmd::Resolve { app_id } => {
            let table = load_overrides();
            let win = WindowInfo {
                app_id: app_id.clone(),
                ..Default::default()
            };
            match tongs::resolve::resolve(&win, &table, false, None) {
                Some(res) => {
                    println!("app_id={app_id}");
                    println!("profile={}", res.profile);
                    println!("class={}", res.class.name());
                    println!("why={}", res.why.name());
                    println!("label={}", res.label);
                    if table
                        .user_entry(&app_id)
                        .is_some_and(|e| e.auto == Some(true))
                    {
                        println!("auto=1");
                    }
                }
                None => {
                    println!("app_id={app_id}");
                    println!("transparent=1");
                }
            }
            Ok(())
        }
        ProfilesCmd::SwitchNow { profile } => {
            // Runtime state: only the daemon can hold it, so
            // this goes through its D-Bus service (the
            // Capture verb's busctl pattern).
            let name = profile.as_deref().unwrap_or("");
            let out = std::process::Command::new("busctl")
                .args([
                    "--user", "call", "org.niello.Tongs", "/org/niello/Tongs",
                    "org.niello.Tongs", "SwitchNow", "s", name,
                ])
                .output()?;
            if !out.status.success() {
                anyhow::bail!(
                    "SwitchNow failed (is the daemon running?): {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            let reply = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if reply == "b true" {
                if name.is_empty() {
                    println!("temporary override cleared");
                } else {
                    println!("temporary override: {name} (until the focused app changes)");
                }
                Ok(())
            } else {
                anyhow::bail!(
                    "the daemon refused the override (no focused app, or no such profile)"
                );
            }
        }
        ProfilesCmd::CreateForApp { app_id, name } => {
            let table = load_overrides();
            let win = WindowInfo {
                app_id: app_id.clone(),
                ..Default::default()
            };
            let res = tongs::resolve::resolve(&win, &table, false, None)
                .ok_or_else(|| anyhow::anyhow!("{app_id} is a transparent shell surface"))?;
            let name = name.unwrap_or_else(|| app_id_slug(&app_id));
            let path = store::copy_profile(&shipped_dir, &user_dir, &res.profile, &name)?;
            persist_app_pref(&app_id, "profile", Some(&format!("\"{name}\"")))?;
            persist_app_pref(&app_id, "auto", None)?;
            println!(
                "created {name} for {app_id} from {} ({}) and associated it",
                res.profile,
                path.display()
            );
            Ok(())
        }
    }
}

fn run_library(cmd: LibraryCmd) -> anyhow::Result<()> {
    match cmd {
        LibraryCmd::List => {
            // Running = a window with the title's app id is
            // open. Best-effort: without niri the list still
            // renders, just with nothing marked running.
            let mut app_ids = std::collections::HashSet::new();
            if let Ok(niri) = NiriClient::from_env() {
                if let Ok(reply) = niri_request_windows(&niri) {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(reply.trim()) {
                        if let Some(wins) = v
                            .get("Ok")
                            .and_then(|o| o.get("Windows"))
                            .and_then(|w| w.as_array())
                        {
                            for w in wins {
                                if let Some(a) = w.get("app_id").and_then(|a| a.as_str()) {
                                    app_ids.insert(a.to_string());
                                }
                            }
                        }
                    }
                }
            }
            let entries =
                tongs::library::load_library(&tongs::library::steam_root(), &app_ids);
            print!("{}", tongs::library::format_rows(&entries));
            Ok(())
        }
        LibraryCmd::Launch { id } => {
            tongs::library::launch(&tongs::library::steam_root(), &id)
        }
    }
}

/// Window app ids with open windows, best-effort (an empty
/// set when niri is unreachable: lists still render, just
/// with nothing marked running). Shared by the catalog verbs;
/// run_library keeps its own inline copy.
fn window_app_ids() -> std::collections::HashSet<String> {
    let mut app_ids = std::collections::HashSet::new();
    if let Ok(niri) = NiriClient::from_env() {
        if let Ok(reply) = niri_request_windows(&niri) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(reply.trim()) {
                if let Some(wins) = v
                    .get("Ok")
                    .and_then(|o| o.get("Windows"))
                    .and_then(|w| w.as_array())
                {
                    for w in wins {
                        if let Some(a) = w.get("app_id").and_then(|a| a.as_str()) {
                            app_ids.insert(a.to_string());
                        }
                    }
                }
            }
        }
    }
    app_ids
}

fn run_catalog(cmd: CatalogCmd) -> anyhow::Result<()> {
    use tongs::catalog;
    let state_file = catalog::state_path();
    match cmd {
        CatalogCmd::List { all } => {
            let state = catalog::load_state(&state_file);
            let entries = catalog::build_catalog(
                &tongs::library::steam_root(),
                catalog::load_desktop_entries(&catalog::desktop_dirs()),
                &window_app_ids(),
                &state,
            );
            print!("{}", catalog::format_rows(&entries, all));
            Ok(())
        }
        CatalogCmd::Hidden => {
            let state = catalog::load_state(&state_file);
            let entries = catalog::build_catalog(
                &tongs::library::steam_root(),
                catalog::load_desktop_entries(&catalog::desktop_dirs()),
                &window_app_ids(),
                &state,
            );
            let hidden: Vec<_> = entries.into_iter().filter(|e| e.hidden).collect();
            print!("{}", catalog::format_rows(&hidden, true));
            Ok(())
        }
        CatalogCmd::Launch { id } => catalog::launch(
            &tongs::library::steam_root(),
            &catalog::desktop_dirs(),
            &state_file,
            &id,
        ),
        CatalogCmd::Fav { id } => {
            catalog::set_favourite(&state_file, &id, true)?;
            println!("favourite: {id}");
            Ok(())
        }
        CatalogCmd::Unfav { id } => {
            catalog::set_favourite(&state_file, &id, false)?;
            println!("not favourite: {id}");
            Ok(())
        }
        CatalogCmd::Hide { id } => {
            catalog::set_hidden(&state_file, &id, true)?;
            println!("hidden: {id}");
            Ok(())
        }
        CatalogCmd::Unhide { id } => {
            catalog::set_hidden(&state_file, &id, false)?;
            println!("visible: {id}");
            Ok(())
        }
        CatalogCmd::Memory { tab, id } => {
            if tab.is_none() && id.is_none() {
                let state = catalog::load_state(&state_file);
                println!("{}\t{}", state.memory_tab, state.memory_id);
            } else {
                catalog::set_memory(&state_file, tab.as_deref(), id.as_deref())?;
            }
            Ok(())
        }
    }
}

fn run_state() -> anyhow::Result<()> {
    // Daemon state via its session DBus service; fields fall back to
    // hardware-only values when the daemon is not running.
    let get = |method: &str| -> Option<String> {
        let out = std::process::Command::new("busctl")
            .args([
                "--user", "call", "org.niello.Tongs", "/org/niello/Tongs",
                "org.niello.Tongs", method,
            ])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        // Reply shape: s "shell"
        let v = text.trim().trim_start_matches("s ").trim_matches('"');
        Some(v.to_string())
    };
    // Numeric companion to `get` for byte-typed replies
    // (busctl prints e.g. `y 2`).
    let get_num = |method: &str| -> Option<u8> {
        let out = std::process::Command::new("busctl")
            .args([
                "--user", "call", "org.niello.Tongs", "/org/niello/Tongs",
                "org.niello.Tongs", method,
            ])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        text.split_whitespace().last()?.parse().ok()
    };
    let dev = detect_current();
    let mut backend = PowerStationBackend::new();
    let st = backend.get_power_state().unwrap_or_default();
    println!("mode={}", get("Mode").unwrap_or_else(|| "unknown".into()));
    // Keys layer (spec 8.8): empty when the daemon is not
    // answering, so consumers leave their last known value
    // alone instead of flapping to Base.
    println!("layer={}", get_num("LayerIndex").map(|n| n.to_string()).unwrap_or_default());
    println!("layer_name={}", get("Layer").unwrap_or_default());
    // Panel focus state (audit gap 11): the handheld panel
    // Tongs currently holds the panel profile for, "" when
    // none. Empty also when the daemon is not answering.
    println!("panel={}", get("Panel").unwrap_or_default());
    println!("device={}", dev.id);
    // The profile is derived from the wattage the hardware
    // actually reports, never from a name set earlier: the panel
    // previously showed "performance" (a daemon-side default)
    // while PowerStation sat at its own 30 W power-on value.
    // When PowerStation cannot be read, say so.
    let tdp_profile = match st.tdp_w {
        Some(w) => TdpProfile::from_watts(dev, w)
            .map(|p| p.name().to_string())
            .unwrap_or_else(|| "custom".to_string()),
        None => "unavailable".to_string(),
    };
    println!("tdp_profile={tdp_profile}");
    println!("tdp_w={}", st.tdp_w.map(|w| w.to_string()).unwrap_or_else(|| "-1".into()));
    // Effective TDP source (audit row 5): "global", or
    // "per-game:<appid>" while a per-game override is held.
    // Empty when the daemon is not answering (consumers keep
    // their last value, like the layer fields above).
    println!("tdp_source={}", get("TdpSource").unwrap_or_default());
    println!("focused_app={}", get("FocusedApp").unwrap_or_default());
    // The app the current resolution belongs to: survives a
    // shell panel blanking the live focus (see the daemon's
    // ResolvedApp property). Panels acting on "the focused
    // app" should target this, not focused_app.
    println!("resolved_app={}", get("ResolvedApp").unwrap_or_default());
    println!("last_app={}", get("LastApp").unwrap_or_default());
    // Per-app profile resolution (Dec 29, 2026): the profile
    // in force for the focused window, its class and label,
    // and which ladder rung fired. Empty when the daemon is
    // not answering (consumers keep their last value, like
    // the layer fields above).
    println!("profile={}", get("Profile").unwrap_or_default());
    println!("profile_label={}", get("ProfileLabel").unwrap_or_default());
    println!("profile_class={}", get("ProfileClass").unwrap_or_default());
    println!("profile_why={}", get("ProfileWhy").unwrap_or_default());
    println!("temp_override={}", get("TempOverride").unwrap_or_default());
    println!("store_gen={}", get("StoreGen").unwrap_or_default());
    // Global overlay / FPS limit ([perf] in tongs.toml).
    let perf = load_overrides().perf();
    println!("overlay={}", perf.overlay.map(|o| o.name()).unwrap_or("off"));
    println!("fps_limit={}", perf.fps_limit.unwrap_or(0));
    // Refresh rates the internal panel offers at its current
    // resolution, so the quick panel renders only real modes.
    // Empty when niri is unreachable; the panel falls back.
    let (rates, current) = refresh_state().unwrap_or_default();
    println!("refresh_rates={rates}");
    println!("refresh_current={current}");
    // VRR on the internal panel (spec 9.3): "true"/"false", or
    // "unsupported" when the panel cannot do VRR at all, so the
    // quick panel can say so instead of offering a dead toggle.
    // Empty when niri is unreachable.
    let (vrr_supported, vrr_enabled) = vrr_state().unwrap_or_default();
    println!("vrr_supported={vrr_supported}");
    println!("vrr_enabled={vrr_enabled}");
    println!("on_ac={}", st.on_ac);
    println!("battery_pct={}", st.battery_pct.map(|b| b.to_string()).unwrap_or_else(|| "0".into()));
    println!("charge_limit_pct={}", st.charge_limit_pct.map(|b| b.to_string()).unwrap_or_else(|| "-1".into()));
    // Fan RPM (asus hwmon fan1/fan2), "-1,-1" when the kernel
    // exposes no fan device.
    let fan_rpm = match &st.fan {
        Some(f) => f
            .rpm
            .iter()
            .map(|r| r.map(|v| v.to_string()).unwrap_or_else(|| "-1".into()))
            .collect::<Vec<_>>()
            .join(","),
        None => "-1,-1".to_string(),
    };
    println!("fan_rpm={fan_rpm}");
    // Storage free space (audit row 21, P2-14): statvfs on the
    // home volume (the Steam library at ~/.local/share/Steam
    // lives on the same filesystem) and on the first mounted
    // microSD under /run/media/<user>, when one is present.
    // GB are decimal, matching `df -h`-style reporting closely
    // enough for a free-space line (exact bytes in *_bytes).
    let home = std::env::var("HOME").unwrap_or_default();
    if let Some((free, total)) = statvfs_bytes(std::path::Path::new(&home)) {
        println!("storage_home_free_gb={}", free / 1_000_000_000);
        println!("storage_home_total_gb={}", total / 1_000_000_000);
        println!("storage_home_free_bytes={free}");
    } else {
        println!("storage_home_free_gb=");
        println!("storage_home_total_gb=");
        println!("storage_home_free_bytes=");
    }
    let mut card_free = String::new();
    if let Ok(entries) = std::fs::read_dir("/run/media") {
        'outer: for user_dir in entries.flatten() {
            if let Ok(cards) = std::fs::read_dir(user_dir.path()) {
                for card in cards.flatten() {
                    if let Some((free, _)) = statvfs_bytes(&card.path()) {
                        card_free = (free / 1_000_000_000).to_string();
                        break 'outer;
                    }
                }
            }
        }
    }
    println!("storage_card_free_gb={card_free}");
    Ok(())
}

/// (free, total) bytes for the filesystem holding `path`,
/// via statvfs. None when the call fails.
fn statvfs_bytes(path: &std::path::Path) -> Option<(u64, u64)> {
    let cpath = std::ffi::CString::new(path.as_os_str().to_string_lossy().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(cpath.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let free = (st.f_bavail as u64).saturating_mul(st.f_frsize as u64);
    let total = (st.f_blocks as u64).saturating_mul(st.f_frsize as u64);
    Some((free, total))
}

fn run_windows() -> anyhow::Result<()> {
    let niri = NiriClient::from_env()?;
    let reply = niri_request_windows(&niri)?;
    let v: serde_json::Value = serde_json::from_str(reply.trim())?;
    let wins = v
        .get("Ok")
        .and_then(|o| o.get("Windows"))
        .and_then(|w| w.as_array())
        .cloned()
        .unwrap_or_default();
    for w in wins {
        let id = w.get("id").and_then(|i| i.as_u64()).unwrap_or(0);
        let app = w.get("app_id").and_then(|a| a.as_str()).unwrap_or("");
        let title = w.get("title").and_then(|t| t.as_str()).unwrap_or("");
        let title = title.replace(['\t', '\n'], " ");
        println!("{id}\t{app}\t{title}");
    }
    Ok(())
}

fn niri_request_windows(niri: &NiriClient) -> anyhow::Result<String> {
    // Reuse the client's socket through a one-shot request by
    // opening a second connection via the public event-stream path
    // is wrong for a request; use a direct socket write instead.
    let path = tongs::niri::socket_path()
        .ok_or_else(|| anyhow::anyhow!("NIRI_SOCKET is not set"))?;
    use std::io::{BufRead, BufReader, Write};
    let mut stream = std::os::unix::net::UnixStream::connect(path)?;
    stream.write_all(b"\"Windows\"\n")?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let _ = niri;
    Ok(line)
}

/// The output refresh switching acts on: the internal panel
/// (eDP) first, else the first output with a current mode.
fn pick_output(outputs: &serde_json::Value) -> Option<(String, serde_json::Value)> {
    let map = outputs.as_object()?;
    let mut names: Vec<&String> = map.keys().collect();
    names.sort_by_key(|n| !n.starts_with("eDP"));
    for name in names {
        let out = &map[name];
        if !out["current_mode"].is_null() {
            return Some((name.clone(), out.clone()));
        }
    }
    None
}

/// The output's live mode object, via its current_mode index.
fn current_mode(out: &serde_json::Value) -> Option<serde_json::Value> {
    let modes = out["modes"].as_array()?;
    let idx = out["current_mode"].as_u64()? as usize;
    modes.get(idx).cloned()
}

/// (rates, current) in whole Hz for the internal panel at its
/// current resolution, for `tongs state`. Advertised rates are
/// millihertz (119999 means "120 Hz" on the panel).
fn refresh_state() -> Option<(String, String)> {
    let niri = NiriClient::from_env().ok()?;
    let outputs = niri.outputs().ok()?;
    let (_, out) = pick_output(&outputs)?;
    let cur = current_mode(&out)?;
    let cur_mhz = cur["refresh_rate"].as_u64()?;
    let mut rates: Vec<u32> = Vec::new();
    for m in out["modes"].as_array()? {
        if m["width"] == cur["width"] && m["height"] == cur["height"] {
            if let Some(r) = m["refresh_rate"].as_u64() {
                let hz = ((r + 500) / 1000) as u32;
                if !rates.contains(&hz) {
                    rates.push(hz);
                }
            }
        }
    }
    rates.sort_unstable_by(|a, b| b.cmp(a));
    let rates = rates
        .iter()
        .map(|r| r.to_string())
        .collect::<Vec<_>>()
        .join(",");
    Some((rates, ((cur_mhz + 500) / 1000).to_string()))
}

/// (vrr_supported, vrr_enabled) for the internal panel, as
/// "true"/"false" strings for `tongs state`.
fn vrr_state() -> Option<(String, String)> {
    let niri = NiriClient::from_env().ok()?;
    let outputs = niri.outputs().ok()?;
    let (_, out) = pick_output(&outputs)?;
    let supported = out["vrr_supported"].as_bool()?;
    let enabled = out["vrr_enabled"].as_bool()?;
    Some((supported.to_string(), enabled.to_string()))
}

fn parse_on_off(s: &str) -> anyhow::Result<bool> {
    match s.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Ok(true),
        "off" | "false" | "no" | "0" => Ok(false),
        _ => anyhow::bail!("expected on|off, got {s:?}"),
    }
}

fn run_set_vrr(on: bool) -> anyhow::Result<()> {
    let niri = NiriClient::from_env()?;
    let outputs = niri.outputs()?;
    let (name, out) = pick_output(&outputs)
        .ok_or_else(|| anyhow::anyhow!("no output with a current mode found"))?;
    if out["vrr_supported"].as_bool() != Some(true) {
        anyhow::bail!("output {name} does not support VRR");
    }
    niri.set_output_vrr(&name, on)?;
    // "Applied" is not proof: re-query and compare.
    let after = niri.outputs()?;
    let now = after.get(&name).and_then(|o| o["vrr_enabled"].as_bool());
    if now != Some(on) {
        anyhow::bail!(
            "niri reported Applied but output {name} vrr_enabled is {now:?}, not {on}"
        );
    }
    println!("output {name} VRR {}", if on { "on" } else { "off" });
    Ok(())
}

fn run_set_refresh(hz: u32) -> anyhow::Result<()> {
    let niri = NiriClient::from_env()?;
    let outputs = niri.outputs()?;
    let (name, out) = pick_output(&outputs)
        .ok_or_else(|| anyhow::anyhow!("no output with a current mode found"))?;
    let cur = current_mode(&out)
        .ok_or_else(|| anyhow::anyhow!("output {name} has no current mode"))?;
    let w = cur["width"].as_u64().unwrap_or(1920);
    let h = cur["height"].as_u64().unwrap_or(1080);
    // Choose the advertised mode at the current resolution whose
    // rate is closest to the request. niri only applies a
    // Specific mode whose refresh matches an advertised rate
    // exactly (59.999 works; 60.0 is acknowledged with "Applied"
    // but silently keeps the current mode), so the rate sent is
    // the advertised one, never a synthesised round number.
    let target_mhz = (hz as u64) * 1000;
    let mut best: Option<u64> = None;
    if let Some(modes) = out["modes"].as_array() {
        for m in modes {
            if m["width"].as_u64() != Some(w) || m["height"].as_u64() != Some(h) {
                continue;
            }
            if let Some(r) = m["refresh_rate"].as_u64() {
                if best.map_or(true, |b| r.abs_diff(target_mhz) < b.abs_diff(target_mhz)) {
                    best = Some(r);
                }
            }
        }
    }
    let mhz = best
        .ok_or_else(|| anyhow::anyhow!("output {name} advertises no modes at {w}x{h}"))?;
    if mhz.abs_diff(target_mhz) > 500 {
        anyhow::bail!("output {name} does not offer {hz} Hz at {w}x{h}");
    }
    niri.set_output_mode(&name, w, h, mhz as f64 / 1000.0)?;
    // "Applied" is not proof (see NiriClient::set_output_mode):
    // re-query and compare the live current mode.
    let after = niri.outputs()?;
    let now = after
        .get(&name)
        .and_then(current_mode)
        .and_then(|m| m["refresh_rate"].as_u64());
    if now != Some(mhz) {
        anyhow::bail!(
            "niri reported Applied but output {name} is still at {now:?} mHz, not {mhz}"
        );
    }
    println!("output {name} set to {w}x{h}@{}", mhz as f64 / 1000.0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keysym_for_covers_every_modelled_key_label() {
        // The labels the Jan 1, 2027 own-surface matrix caught
        // delivering nothing (wtype rejects a non-keysym name
        // and the press is silently dropped).
        assert_eq!(keysym_for("Esc"), "Escape");
        assert_eq!(keysym_for("'"), "apostrophe");
        assert_eq!(keysym_for("/"), "slash");
        assert_eq!(keysym_for("-"), "minus");
        assert_eq!(keysym_for(","), "comma");
        assert_eq!(keysym_for("."), "period");
        assert_eq!(keysym_for("`"), "grave");
        assert_eq!(keysym_for("="), "equal");
        assert_eq!(keysym_for("["), "bracketleft");
        assert_eq!(keysym_for("]"), "bracketright");
        assert_eq!(keysym_for("\\"), "backslash");
        assert_eq!(keysym_for(";"), "semicolon");
        assert_eq!(keysym_for("<"), "less");
        assert_eq!(keysym_for(">"), "greater");
        // Sweep: no Code/Mod label in any modelled grid may
        // pass through as a bare punctuation character (never
        // a keysym name) or as an empty string.
        use tongs::osk::{KeyKind, EMOJI, LANDSCAPE, SPECIAL};
        for grid in [LANDSCAPE, SPECIAL, EMOJI] {
            for row in grid {
                for kd in *row {
                    if matches!(kd.kind, KeyKind::Code | KeyKind::Mod) {
                        let ks = keysym_for(kd.label);
                        assert!(!ks.is_empty(), "empty keysym for {}", kd.label);
                        assert!(
                            ks.chars().count() > 1
                                || ks.chars().next().is_some_and(|c| c.is_alphanumeric()),
                            "label {} passes through as non-keysym {ks}",
                            kd.label
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn switch_target_app_prefers_live_focus_then_resolution() {
        let none: Option<String> = None;
        // Live focus wins when there is one.
        assert_eq!(
            switch_target_app(&Some("org.gnome.Loupe".into()), "org.blueak.iron", &none),
            Some("org.gnome.Loupe".to_string())
        );
        // Panel holding the shell: no live focus, the
        // resolution's app is the target (the switcher
        // panel's own case).
        assert_eq!(
            switch_target_app(&None, "org.gnome.Loupe", &none),
            Some("org.gnome.Loupe".to_string())
        );
        // Resolution already reset (bare desktop): the
        // most recent real focus is the last-resort anchor.
        assert_eq!(
            switch_target_app(&None, "", &Some("org.gnome.Loupe".into())),
            Some("org.gnome.Loupe".to_string())
        );
        // Nothing focused, resolved or remembered: refuse.
        assert_eq!(switch_target_app(&None, "", &none), None);
        // An empty live focus string is no focus at all.
        assert_eq!(
            switch_target_app(&Some(String::new()), "org.gnome.Loupe", &none),
            Some("org.gnome.Loupe".to_string())
        );
    }

    #[test]
    fn ui_guide_is_not_a_press_action() {
        // Guide is split tap/hold by handle_guide_event (tap =
        // stock launcher on release, hold = Recents panel), so
        // the press-only mapping must not claim it.
        assert_eq!(ui_event_action("ui_guide", 1.0), None);
        assert_eq!(ui_event_action("ui_guide", 0.0), None);
    }

    #[test]
    fn guide_hold_split_tap_vs_hold() {
        // The XHold split handle_guide_event relies on: a
        // release before the threshold is a tap (launcher);
        // polling past it fires the hold (Recents) exactly
        // once and the release is swallowed.
        let t0 = Instant::now();
        let mut tap = XHold::default();
        tap.press(t0);
        assert!(!tap.poll(t0 + Duration::from_millis(100)));
        assert_eq!(tap.release(), Some(XRelease::Tap));

        let mut hold = XHold::default();
        hold.press(t0);
        assert!(hold.poll(t0 + X_HOLD_THRESHOLD));
        assert!(!hold.poll(t0 + X_HOLD_THRESHOLD + Duration::from_millis(50)));
        assert_eq!(hold.release(), Some(XRelease::Swallow));
    }

    #[test]
    fn ui_layer_at_base_takes_the_l3_split() {
        // The Jan 1, 2027 defect: in a keys-scheme base
        // (Iron), L3 emits ui_layer, and at layer 0 that used
        // to resolve to nothing — no close, ever. The route
        // now sends a base press/release pair through the L3
        // tap/hold split, while an excursion keeps exit.
        assert_eq!(ui_layer_route(1.0, 0, false), UiLayerRoute::BasePress);
        assert_eq!(ui_layer_route(1.0, 0, true), UiLayerRoute::BasePress);
        assert_eq!(ui_layer_route(0.0, 0, true), UiLayerRoute::BaseRelease);
        // The hold entered layer 1 before the release: the
        // release still pairs with its press.
        assert_eq!(ui_layer_route(0.0, 1, true), UiLayerRoute::BaseRelease);
        assert_eq!(ui_layer_route(1.0, 1, false), UiLayerRoute::Exit);
        assert_eq!(ui_layer_route(1.0, 4, false), UiLayerRoute::Exit);
        // An exit press's release arms nothing and fires
        // nothing.
        assert_eq!(ui_layer_route(0.0, 0, false), UiLayerRoute::Nothing);
        assert_eq!(ui_layer_route(0.0, 3, false), UiLayerRoute::Nothing);
    }

    #[test]
    fn osk_vocab_names_translate_to_osk_events() {
        // The Jan 1, 2027 badge-row defect: the niello-osk
        // profile targeted custom ui_osk_* names, which
        // InputPlumber's DBus target cannot emit (its
        // vocabulary is fixed), so every badge button was dead
        // on the physical path. The profile now emits the
        // vocabulary names; this is the translation back. If a
        // badge is ever re-pointed at a name outside this map,
        // the physical button dies again — keep the two in
        // step (the fixture test in binds.rs pins the profile
        // side).
        assert_eq!(osk_vocab_event("ui_l2"), Some("ui_osk_shift"));
        assert_eq!(osk_vocab_event("ui_r2"), Some("ui_osk_confirm"));
        assert_eq!(osk_vocab_event("ui_accept"), Some("ui_osk_enter"));
        assert_eq!(osk_vocab_event("ui_back"), Some("ui_osk_dismiss"));
        assert_eq!(osk_vocab_event("ui_context"), Some("ui_osk_space"));
        assert_eq!(osk_vocab_event("ui_option"), Some("ui_osk_layer"));
        assert_eq!(osk_vocab_event("ui_l1"), Some("ui_osk_caret_left"));
        assert_eq!(osk_vocab_event("ui_r1"), Some("ui_osk_caret_right"));
        // Names the OSK does not claim pass through untouched:
        // the stick's built-ins, X, and the shell's events are
        // not vocabulary translations.
        assert_eq!(osk_vocab_event("ui_up"), None);
        assert_eq!(osk_vocab_event("ui_action"), None);
        assert_eq!(osk_vocab_event("ui_l3"), None);
        assert_eq!(osk_vocab_event("ui_guide"), None);
        assert_eq!(osk_vocab_event("ui_osk_shift"), None);
    }

    #[test]
    fn l3_hold_armed_between_press_and_release() {
        let t0 = Instant::now();
        let mut hold = XHold::default();
        assert!(!hold.is_armed());
        hold.press(t0);
        assert!(hold.is_armed());
        assert_eq!(hold.release(), Some(XRelease::Tap));
        assert!(!hold.is_armed());
        // A release with no press is not armed and yields
        // nothing.
        assert_eq!(hold.release(), None);
    }

    #[test]
    fn ui_quick_opens_quick_settings_on_press_only() {
        assert_eq!(
            ui_event_action("ui_quick", 1.0),
            Some(UiAction::OpenQuickSettings)
        );
        assert_eq!(ui_event_action("ui_quick", 0.49), None);
    }

    #[test]
    fn ui_osk_toggles_and_unknown_events_are_ignored() {
        assert_eq!(ui_event_action("ui_osk", 1.0), Some(UiAction::ToggleOsk));
        assert_eq!(ui_event_action("ui_bogus", 1.0), None);
        assert_eq!(ui_event_action("", 1.0), None);
    }

    #[test]
    fn ui_lock_and_screenshot_are_bindable_shell_actions() {
        assert_eq!(ui_event_action("ui_lock", 1.0), Some(UiAction::Lock));
        assert_eq!(
            ui_event_action("ui_screenshot", 1.0),
            Some(UiAction::Screenshot)
        );
        assert_eq!(ui_event_action("ui_lock", 0.0), None);
    }

    #[test]
    fn keys_layer_only_swaps_the_shell_profile() {
        // Layer 0 is the RESOLVED profile (per-app profiles):
        // whatever the ladder picked for the focused app is
        // the base; with Generic in force that is niello-shell.
        assert_eq!(
            desired_profile(Mode::Shell, 0, false, false, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-shell".to_string())
        );
        // A tuned base (Iron) sits at layer 0 unchanged.
        assert_eq!(
            desired_profile(Mode::Shell, 0, false, false, "niello-keys", "niello-game"),
            (InterceptMode::Pass, "niello-keys".to_string())
        );
        assert_eq!(
            desired_profile(Mode::Game, 0, false, false, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-game".to_string())
        );
        // Each layer index picks its excursion profile, never
        // the base or the game one, and out-of-range indices
        // clamp to the last.
        assert_eq!(
            desired_profile(Mode::Shell, 1, false, false, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-keys".to_string())
        );
        assert_eq!(
            desired_profile(Mode::Shell, 4, false, false, "spotify", "niello-game"),
            (InterceptMode::Pass, "niello-keys4".to_string())
        );
        assert_eq!(
            desired_profile(Mode::Shell, 9, false, false, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-keys4".to_string())
        );
        assert_eq!(
            desired_profile(Mode::Game, 3, false, false, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-game".to_string())
        );
    }

    #[test]
    fn osk_profile_sits_above_the_keys_layer() {
        // While step mode is engaged the OSK profile wins over
        // any keys layer and over the resolved base; the layer
        // index is preserved, so with the OSK gone the same
        // layer is desired again (spec 6.7 amendment
        // composition with spec 8.8).
        assert_eq!(
            desired_profile(Mode::Shell, 0, true, false, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-osk".to_string())
        );
        assert_eq!(
            desired_profile(Mode::Shell, 2, true, false, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-osk".to_string())
        );
        assert_eq!(
            desired_profile(Mode::Shell, 2, false, false, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-keys2".to_string())
        );
        // Game mode ignores the OSK term entirely.
        assert_eq!(
            desired_profile(Mode::Game, 0, true, false, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-game".to_string())
        );
    }

    #[test]
    fn panel_profile_sits_between_osk_and_layer() {
        // While a handheld panel holds focus the panel profile
        // wins over any keys layer (audit gap 11); the OSK
        // still wins over the panel, and game mode ignores
        // the panel state entirely.
        assert_eq!(
            desired_profile(Mode::Shell, 0, false, true, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-panel".to_string())
        );
        // The panel also wins over a TUNED app's resolved
        // profile (precedence ruling, Dec 30, 2026): quick
        // panel open over focused Iron — whose resolution is
        // niello-keys, where RT is Ctrl+I — must hold the
        // panel profile, where RT is Enter. Closing the panel
        // returns Iron's profile.
        assert_eq!(
            desired_profile(Mode::Shell, 0, false, true, "niello-keys", "niello-game"),
            (InterceptMode::Pass, "niello-panel".to_string())
        );
        assert_eq!(
            desired_profile(Mode::Shell, 0, false, false, "niello-keys", "niello-game"),
            (InterceptMode::Pass, "niello-keys".to_string())
        );
        assert_eq!(
            desired_profile(Mode::Shell, 2, false, true, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-panel".to_string())
        );
        assert_eq!(
            desired_profile(Mode::Shell, 2, true, true, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-osk".to_string())
        );
        assert_eq!(
            desired_profile(Mode::Game, 0, false, true, "niello-shell", "niello-game"),
            (InterceptMode::Pass, "niello-game".to_string())
        );
    }

    #[test]
    fn game_profile_comes_from_the_resolution() {
        // The DualSense choice is folded into the resolved
        // game profile by ResolvedState::from_resolution; the
        // reconciler just holds what it is told.
        assert_eq!(
            desired_profile(Mode::Game, 0, false, false, "niello-shell", "niello-game-dualsense"),
            (InterceptMode::Pass, "niello-game-dualsense".to_string())
        );
        // A remapped game profile (decision 9) is held
        // verbatim in game mode and never leaks into shell.
        assert_eq!(
            desired_profile(Mode::Game, 0, false, false, "niello-shell", "my-game-scheme"),
            (InterceptMode::Pass, "my-game-scheme".to_string())
        );
        assert_eq!(
            desired_profile(Mode::Shell, 0, false, false, "niello-shell", "my-game-scheme"),
            (InterceptMode::Pass, "niello-shell".to_string())
        );
    }

    #[test]
    fn state_profile_names_the_panel_while_a_panel_is_open() {
        // The state surfaces must report the profile in
        // force, not the bare resolution (precedence ruling,
        // Dec 30, 2026): quick panel open over focused Iron
        // reports the panel profile; the moment the panel
        // closes, Iron's resolution is the report again.
        let iron = ResolvedState {
            app_id: "org.blueak.iron".to_string(),
            profile: "niello-keys".to_string(),
            game_profile: "niello-game".to_string(),
            class: ProfileClass::Tuned,
            why: Why::Shipped,
            label: "Iron".to_string(),
        };
        assert_eq!(
            state_profile(Mode::Shell, true, false, false, &iron),
            (
                "niello-panel".to_string(),
                "Panel".to_string(),
                "tuned".to_string(),
                "panel".to_string(),
            )
        );
        assert_eq!(
            state_profile(Mode::Shell, false, false, false, &iron),
            (
                "niello-keys".to_string(),
                "Iron".to_string(),
                "tuned".to_string(),
                "shipped".to_string(),
            )
        );
        // The OSK and capture sit ABOVE the panel in the
        // precedence and keep reporting the underlying
        // resolution (the indicator names what the pad
        // returns to when they end).
        assert_eq!(
            state_profile(Mode::Shell, true, true, false, &iron).0,
            "niello-keys"
        );
        assert_eq!(
            state_profile(Mode::Shell, true, false, true, &iron).0,
            "niello-keys"
        );
        // A stale panel string in game mode (the reconciler
        // clears it on game entry) never shadows a game.
        let game = ResolvedState {
            profile: "niello-game".to_string(),
            game_profile: "niello-game".to_string(),
            class: ProfileClass::Game,
            why: Why::DetectedGame,
            label: "Passthrough".to_string(),
            ..Default::default()
        };
        assert_eq!(
            state_profile(Mode::Game, true, false, false, &game).0,
            "niello-game"
        );
    }

    #[test]
    fn resolution_toast_text_names_profile_and_why() {
        let mut res = ResolvedState::default();
        assert_eq!(
            resolution_osd_text(&res),
            "Generic Desktop — no profile for this app"
        );
        res.label = "Iron".to_string();
        res.why = Why::Shipped;
        assert_eq!(resolution_osd_text(&res), "Iron — built-in profile");
        res.label = "Spotify".to_string();
        res.why = Why::Yours;
        assert_eq!(resolution_osd_text(&res), "Spotify — your profile");
        res.why = Why::Temporary;
        assert_eq!(resolution_osd_text(&res), "Spotify — temporary override");
    }

    #[test]
    fn resolved_state_folds_the_dualsense_choice() {
        let res = Resolution {
            profile: "niello-game".to_string(),
            class: ProfileClass::Game,
            why: Why::DetectedGame,
            label: "Passthrough".to_string(),
        };
        let st = ResolvedState::from_resolution(&res, Some("g".into()), true);
        assert_eq!(st.game_profile, "niello-game-dualsense");
        let st = ResolvedState::from_resolution(&res, Some("g".into()), false);
        assert_eq!(st.game_profile, "niello-game");
        // A remapped game profile ignores the target flag.
        let res2 = Resolution {
            profile: "my-game-scheme".to_string(),
            class: ProfileClass::Game,
            why: Why::Yours,
            label: "my-game-scheme".to_string(),
        };
        let st = ResolvedState::from_resolution(&res2, Some("g".into()), true);
        assert_eq!(st.game_profile, "my-game-scheme");
        assert_eq!(st.profile, "my-game-scheme");
    }

    #[test]
    fn layer_names_and_osd_text_match_the_mapping() {
        // The indicator's names come from
        // niello-shortcut-mapping-v1.md; pin them so a rename
        // in one place cannot silently drift from the profiles.
        assert_eq!(tongs::mode::layer_name(0), "Base");
        assert_eq!(tongs::mode::layer_name(1), "Iron");
        assert_eq!(tongs::mode::layer_name(2), "Windows");
        assert_eq!(tongs::mode::layer_name(3), "System");
        assert_eq!(tongs::mode::layer_name(4), "More");
        // Out-of-range clamps to the deepest layer, like
        // layer_profile.
        assert_eq!(tongs::mode::layer_name(9), "More");
        assert_eq!(layer_osd_text(0), "Layer: Base");
        assert_eq!(layer_osd_text(1), "Layer 1: Iron");
        assert_eq!(layer_osd_text(4), "Layer 4: More");
    }

    #[test]
    fn osk_focus_toast_text() {
        assert_eq!(osk_focus_osd_text(true), "Keyboard");
        assert_eq!(osk_focus_osd_text(false), "Window");
    }

    #[test]
    fn x_tap_is_backspace_and_hold_fires_once() {
        let t0 = Instant::now();
        let mut hold = XHold::default();
        // Release with no press is nothing.
        assert_eq!(hold.release(), None);
        // Tap: release before the threshold is a Backspace.
        hold.press(t0);
        assert!(!hold.poll(t0 + Duration::from_millis(100)));
        assert_eq!(hold.release(), Some(XRelease::Tap));
        // Hold: the timer poll fires exactly once, at the
        // threshold, and the release is swallowed.
        hold.press(t0);
        assert!(!hold.poll(t0 + X_HOLD_THRESHOLD - Duration::from_millis(1)));
        assert!(hold.poll(t0 + X_HOLD_THRESHOLD));
        assert!(!hold.poll(t0 + X_HOLD_THRESHOLD + Duration::from_millis(50)));
        assert_eq!(hold.release(), Some(XRelease::Swallow));
        // A fresh press after a hold starts clean.
        hold.press(t0);
        assert_eq!(hold.release(), Some(XRelease::Tap));
    }

    #[test]
    fn launcher_pairing_only_hides_the_osk_it_showed() {
        let mut p = LauncherPairing::default();
        // OSK down: opening the launcher raises it, closing
        // hides it again.
        assert_eq!(p.toggle(false), LauncherToggle::Open { show_osk: true });
        assert_eq!(p.toggle(true), LauncherToggle::Close { hide_osk: true });
        // OSK already up (raised with View): opening does not
        // re-show it and closing leaves it up.
        assert_eq!(p.toggle(true), LauncherToggle::Open { show_osk: false });
        assert_eq!(p.toggle(true), LauncherToggle::Close { hide_osk: false });
    }

    #[test]
    fn desired_state_follows_mode() {
        assert_eq!(
            desired_for_mode(Mode::Shell),
            (InterceptMode::Pass, "niello-shell")
        );
        assert_eq!(
            desired_for_mode(Mode::Game),
            (InterceptMode::Pass, "niello-game")
        );
    }
}
