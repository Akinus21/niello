#!/usr/bin/env python3
"""Generate src/actions.rs — the keybind action catalogue.

The catalogue is the single source of truth for what a gamepad
control can be bound to beyond plain keys (spec 8.7 amendment,
Dec 25, 2026):

  - every niri action of the niri version Niello ships
    (26.04; snapshot: tools/niri-actions-26.04.txt, extracted
    from the `niri msg action --help` of the installed binary
    and cross-checked against the niri-ipc v26.04 Action enum),
  - every Noctalia msg command of the shipped Noctalia
    (v5.6.0; snapshot: tools/noctalia-commands-5.6.0.txt, from
    `noctalia msg --help` on the device).

Regenerate after a niri or Noctalia bump: refresh the two
snapshot files from the new binaries, re-run this script, and
fix the policy fallout it reports — every snapshot entry must
be accounted for exactly once below (bound, expanded, or
excluded with a reason), or the script fails.

Arg-action policy (niri):
  - Actions whose args are all optional bind in their
    default / focused-window form (args JSON carries the
    schema defaults explicitly).
  - Actions with a small enumerable arg (workspace / column /
    window index 1..9, size change, display mode, layout
    direction, floating-move direction) expand into one
    catalogue entry per value.
  - Actions needing a runtime identity (window id, cast
    session), free text (workspace name, spawn command), or a
    monitor NAME are excluded: their directional / previous
    variants are all in the list, and on a single-output
    handheld the name forms add nothing. Exclusions are
    listed in the spec amendment.

Arg-action policy (Noctalia):
  - Commands that only print state to stdout are excluded
    (useless on a button).
  - Commands needing free text / paths / ids are excluded.
  - Enum-arg commands expand per value (session, media,
    theme mode, power profile, bar layer, ...).
  - Numeric set-commands expand to fixed steps
    (volume-set 0/25/50/75/100, brightness-set 25/50/75/100,
    mic-volume-set 50/100, keyboard-backlight-set 0/50/100).
  - panel-toggle / panel-open expand over the built-in panel
    ids (launcher, session, control-center + its tabs) and
    this plugin's own panels.
"""

import re
import sys
from pathlib import Path

TOOLS = Path(__file__).resolve().parent

# ── niri policy ──────────────────────────────────────────────

# variant -> args JSON for the default/focused form.
NIRI_DEFAULT_ARGS = {
    "Quit": '{"skip_confirmation":false}',
    "DoScreenTransition": '{"delay_ms":null}',
    "Screenshot": '{"show_pointer":true,"path":null}',
    "ScreenshotScreen": '{"write_to_disk":true,"show_pointer":true,"path":null}',
    "ScreenshotWindow": '{"id":null,"write_to_disk":true,"show_pointer":false}',
}
ID_NULL = '{"id":null}'
for _v in [
    "CloseWindow", "FullscreenWindow", "ToggleWindowedFullscreen",
    "CenterWindow", "ConsumeOrExpelWindowLeft", "ConsumeOrExpelWindowRight",
    "ResetWindowHeight", "SwitchPresetWindowWidth",
    "SwitchPresetWindowWidthBack", "SwitchPresetWindowHeight",
    "SwitchPresetWindowHeightBack", "MaximizeWindowToEdges",
    "ToggleWindowFloating", "MoveWindowToFloating", "MoveWindowToTiling",
    "ToggleWindowRuleOpacity", "SetDynamicCastWindow",
]:
    NIRI_DEFAULT_ARGS[_v] = ID_NULL
NIRI_DEFAULT_ARGS["MoveWindowToWorkspaceDown"] = '{"focus":true}'
NIRI_DEFAULT_ARGS["MoveWindowToWorkspaceUp"] = '{"focus":true}'
NIRI_DEFAULT_ARGS["MoveColumnToWorkspaceDown"] = '{"focus":true}'
NIRI_DEFAULT_ARGS["MoveColumnToWorkspaceUp"] = '{"focus":true}'
NIRI_DEFAULT_ARGS["UnsetWorkspaceName"] = '{"reference":null}'
NIRI_DEFAULT_ARGS["SetDynamicCastMonitor"] = '{"output":null}'
NIRI_DEFAULT_ARGS["LoadConfigFile"] = '{"path":null}'

# variant -> list of (spec token, args JSON, label suffix)
SIZE_CHANGES = [
    ("add10pct", '{"change":{"AdjustProportion":0.1}}', "+10%"),
    ("sub10pct", '{"change":{"AdjustProportion":-0.1}}', "-10%"),
    ("add5pct", '{"change":{"AdjustProportion":0.05}}', "+5%"),
    ("sub5pct", '{"change":{"AdjustProportion":-0.05}}', "-5%"),
]
IDX9 = [(str(i), None, None) for i in range(1, 10)]  # filled below per-variant


def idx_entries(argfmt, labelfmt):
    return [
        (str(i), argfmt.replace("{i}", str(i)), labelfmt.replace("{i}", str(i)))
        for i in range(1, 10)
    ]


NIRI_EXPANDED = {
    "FocusWindowInColumn": idx_entries('{"index":{i}}', " {i}"),
    "FocusColumn": idx_entries('{"index":{i}}', " {i}"),
    "MoveColumnToIndex": idx_entries('{"index":{i}}', " {i}"),
    "FocusWorkspace": idx_entries(
        '{"reference":{"Index":{i}}}', " {i}"),
    "MoveWindowToWorkspace": idx_entries(
        '{"window_id":null,"reference":{"Index":{i}},"focus":true}', " {i}"),
    "MoveColumnToWorkspace": idx_entries(
        '{"reference":{"Index":{i}},"focus":true}', " {i}"),
    "MoveWorkspaceToIndex": idx_entries(
        '{"index":{i},"reference":null}', " {i}"),
    "SetColumnWidth": [
        (tok, args.replace('"change"', '"change"'), suf)
        for tok, args, suf in SIZE_CHANGES
    ],
    "SetWindowWidth": [
        (tok, args, suf) for tok, args, suf in SIZE_CHANGES
    ],
    "SetWindowHeight": [
        (tok, args, suf) for tok, args, suf in SIZE_CHANGES
    ],
    "SetColumnDisplay": [
        ("normal", '{"display":"Normal"}', " normal"),
        ("tabbed", '{"display":"Tabbed"}', " tabbed"),
    ],
    "SwitchLayout": [
        ("next", '{"layout":"Next"}', " next"),
        ("prev", '{"layout":"Prev"}', " previous"),
    ],
    "MoveFloatingWindow": [
        ("left", '{"x":{"AdjustFixed":-50.0},"y":{"AdjustFixed":0.0}}', " left"),
        ("right", '{"x":{"AdjustFixed":50.0},"y":{"AdjustFixed":0.0}}', " right"),
        ("up", '{"x":{"AdjustFixed":0.0},"y":{"AdjustFixed":-50.0}}', " up"),
        ("down", '{"x":{"AdjustFixed":0.0},"y":{"AdjustFixed":50.0}}', " down"),
    ],
}
# SetWindowWidth/Height carry an extra id field in the schema.
for _v in ("SetWindowWidth", "SetWindowHeight"):
    NIRI_EXPANDED[_v] = [
        (tok, args[:-1] + ',"id":null}', suf)
        for tok, args, suf in NIRI_EXPANDED[_v]
    ]
# SetColumnWidth's SIZE_CHANGES args are already complete objects.

NIRI_EXCLUDED = {
    "Spawn": "arbitrary command; needs a text-entry surface",
    "SpawnSh": "arbitrary command; needs a text-entry surface",
    "FocusWindow": "needs a runtime window id",
    "ToggleWindowUrgent": "needs a runtime window id",
    "SetWindowUrgent": "needs a runtime window id",
    "UnsetWindowUrgent": "needs a runtime window id",
    "StopCast": "needs a runtime cast session id",
    "SetWorkspaceName": "needs free-text name entry",
    "FocusMonitor": "needs a monitor name; directional forms cover the handheld",
    "MoveWindowToMonitor": "needs a monitor name; directional forms cover the handheld",
    "MoveColumnToMonitor": "needs a monitor name; directional forms cover the handheld",
    "MoveWorkspaceToMonitor": "needs a monitor name; directional forms cover the handheld",
}

FOCUS = {
    "FocusColumnLeft", "FocusColumnRight", "FocusColumnFirst",
    "FocusColumnLast", "FocusColumnRightOrFirst", "FocusColumnLeftOrLast",
    "FocusColumn", "FocusWindowInColumn", "FocusWindowPrevious",
    "FocusWindowDown", "FocusWindowUp", "FocusWindowTop",
    "FocusWindowBottom", "FocusWindowDownOrTop", "FocusWindowUpOrBottom",
    "FocusWindowOrMonitorUp", "FocusWindowOrMonitorDown",
    "FocusColumnOrMonitorLeft", "FocusColumnOrMonitorRight",
    "FocusWindowDownOrColumnLeft", "FocusWindowDownOrColumnRight",
    "FocusWindowUpOrColumnLeft", "FocusWindowUpOrColumnRight",
    "FocusWindowOrWorkspaceDown", "FocusWindowOrWorkspaceUp",
    "FocusFloating", "FocusTiling", "SwitchFocusBetweenFloatingAndTiling",
}
MOVE = {
    "MoveColumnLeft", "MoveColumnRight", "MoveColumnToFirst",
    "MoveColumnToLast", "MoveColumnLeftOrToMonitorLeft",
    "MoveColumnRightOrToMonitorRight", "MoveColumnToIndex",
    "MoveWindowDown", "MoveWindowUp", "MoveWindowDownOrToWorkspaceDown",
    "MoveWindowUpOrToWorkspaceUp", "ConsumeOrExpelWindowLeft",
    "ConsumeOrExpelWindowRight", "ConsumeWindowIntoColumn",
    "ExpelWindowFromColumn", "SwapWindowRight", "SwapWindowLeft",
    "ToggleWindowFloating", "MoveWindowToFloating", "MoveWindowToTiling",
    "MoveFloatingWindow",
}
WORKSPACES = {
    "FocusWorkspaceDown", "FocusWorkspaceUp", "FocusWorkspace",
    "FocusWorkspacePrevious", "MoveWindowToWorkspaceDown",
    "MoveWindowToWorkspaceUp", "MoveWindowToWorkspace",
    "MoveColumnToWorkspaceDown", "MoveColumnToWorkspaceUp",
    "MoveColumnToWorkspace", "MoveWorkspaceDown", "MoveWorkspaceUp",
    "MoveWorkspaceToIndex", "UnsetWorkspaceName",
}
MONITORS = {
    "FocusMonitorLeft", "FocusMonitorRight", "FocusMonitorDown",
    "FocusMonitorUp", "FocusMonitorPrevious", "FocusMonitorNext",
    "MoveWindowToMonitorLeft", "MoveWindowToMonitorRight",
    "MoveWindowToMonitorDown", "MoveWindowToMonitorUp",
    "MoveWindowToMonitorPrevious", "MoveWindowToMonitorNext",
    "MoveColumnToMonitorLeft", "MoveColumnToMonitorRight",
    "MoveColumnToMonitorDown", "MoveColumnToMonitorUp",
    "MoveColumnToMonitorPrevious", "MoveColumnToMonitorNext",
    "MoveWorkspaceToMonitorLeft", "MoveWorkspaceToMonitorRight",
    "MoveWorkspaceToMonitorDown", "MoveWorkspaceToMonitorUp",
    "MoveWorkspaceToMonitorPrevious", "MoveWorkspaceToMonitorNext",
}
LAYOUT = {
    "SetColumnWidth", "SetWindowWidth", "SetWindowHeight",
    "ResetWindowHeight", "SwitchPresetColumnWidth",
    "SwitchPresetColumnWidthBack", "SwitchPresetWindowWidth",
    "SwitchPresetWindowWidthBack", "SwitchPresetWindowHeight",
    "SwitchPresetWindowHeightBack", "MaximizeColumn",
    "MaximizeWindowToEdges", "ExpandColumnToAvailableWidth",
    "SetColumnDisplay", "ToggleColumnTabbedDisplay", "CenterColumn",
    "CenterWindow", "CenterVisibleColumns",
}


def niri_category(variant):
    if variant in FOCUS:
        return "Niri: Focus"
    if variant in MOVE:
        return "Niri: Move & arrange"
    if variant in WORKSPACES:
        return "Niri: Workspaces"
    if variant in MONITORS:
        return "Niri: Monitors"
    if variant in LAYOUT:
        return "Niri: Layout & size"
    return "Niri: System"


def snake(name):
    return re.sub(r"(?<!^)(?=[A-Z])", "_", name).lower()


def words(name):
    return re.sub(r"(?<!^)(?=[A-Z])", " ", name)


# ── Noctalia policy ──────────────────────────────────────────

MSG_BARE = {
    # Panels / surfaces
    "panel-close": "Noctalia: Panels",
    "settings-open": "Noctalia: Panels",
    "settings-close": "Noctalia: Panels",
    "settings-toggle": "Noctalia: Panels",
    "desktop-widgets-edit": "Noctalia: Panels",
    "desktop-widgets-exit": "Noctalia: Panels",
    "desktop-widgets-hide": "Noctalia: Panels",
    "desktop-widgets-show": "Noctalia: Panels",
    "desktop-widgets-toggle": "Noctalia: Panels",
    "desktop-widgets-toggle-edit": "Noctalia: Panels",
    "lockscreen-widgets-edit": "Noctalia: Panels",
    "lockscreen-widgets-exit": "Noctalia: Panels",
    "lockscreen-widgets-toggle-edit": "Noctalia: Panels",
    "window-switcher": "Noctalia: Panels",
    "clipboard-clear": "Noctalia: Panels",
    # Sound & brightness
    "volume-up": "Noctalia: Sound & brightness",
    "volume-down": "Noctalia: Sound & brightness",
    "volume-mute": "Noctalia: Sound & brightness",
    "volume-osd": "Noctalia: Sound & brightness",
    "mic-mute": "Noctalia: Sound & brightness",
    "mic-volume-up": "Noctalia: Sound & brightness",
    "mic-volume-down": "Noctalia: Sound & brightness",
    "mic-volume-osd": "Noctalia: Sound & brightness",
    "brightness-up": "Noctalia: Sound & brightness",
    "brightness-down": "Noctalia: Sound & brightness",
    "keyboard-backlight-up": "Noctalia: Sound & brightness",
    "keyboard-backlight-down": "Noctalia: Sound & brightness",
    "keyboard-backlight-toggle": "Noctalia: Sound & brightness",
    # Shell
    "bar-hide": "Noctalia: Shell",
    "bar-show": "Noctalia: Shell",
    "bar-toggle": "Noctalia: Shell",
    "bar-reserve-toggle": "Noctalia: Shell",
    "dock-hide": "Noctalia: Shell",
    "dock-show": "Noctalia: Shell",
    "dock-toggle": "Noctalia: Shell",
    "dock-reload": "Noctalia: Shell",
    "wallpaper-next": "Noctalia: Shell",
    "wallpaper-previous": "Noctalia: Shell",
    "wallpaper-random": "Noctalia: Shell",
    "theme-mode-toggle": "Noctalia: Shell",
    "nightlight-enable": "Noctalia: Shell",
    "nightlight-disable": "Noctalia: Shell",
    "nightlight-toggle": "Noctalia: Shell",
    "nightlight-force-toggle": "Noctalia: Shell",
    "caffeine-enable": "Noctalia: Shell",
    "caffeine-disable": "Noctalia: Shell",
    "caffeine-toggle": "Noctalia: Shell",
    "notification-clear-active": "Noctalia: Shell",
    "notification-clear-history": "Noctalia: Shell",
    "notification-dnd-toggle": "Noctalia: Shell",
    "notification-invoke-latest": "Noctalia: Shell",
    "osd-enable": "Noctalia: Shell",
    "osd-disable": "Noctalia: Shell",
    "osd-toggle": "Noctalia: Shell",
    "dpms-off": "Noctalia: Shell",
    "dpms-on": "Noctalia: Shell",
    "greeter-sync": "Noctalia: Shell",
    "templates-apply": "Noctalia: Shell",
    "annotate": "Noctalia: Shell",
    "screenshot-annotate": "Noctalia: Shell",
    "screenshot-fullscreen": "Noctalia: Shell",
    "screenshot-region": "Noctalia: Shell",
    "screenshot-window": "Noctalia: Shell",
    # Connectivity
    "wifi-enable": "Noctalia: Connectivity",
    "wifi-disable": "Noctalia: Connectivity",
    "wifi-toggle": "Noctalia: Connectivity",
    "bluetooth-enable": "Noctalia: Connectivity",
    "bluetooth-disable": "Noctalia: Connectivity",
    "bluetooth-toggle": "Noctalia: Connectivity",
    "network-toggle": "Noctalia: Connectivity",
    # Misc
    "power-cycle": "Noctalia: Misc",
    "keyboard-layout-cycle": "Noctalia: Misc",
    "workspace-alert-clear-all": "Noctalia: Misc",
    "config-reload": "Noctalia: Misc",
}

# command -> list of (extra argv, label suffix); category from MSG_EXPANDED_CAT
MSG_EXPANDED = {
    "session": [
        (["lock"], "Lock"), (["suspend"], "Suspend"),
        (["lock-and-suspend"], "Lock and suspend"),
        (["logout"], "Log out"), (["reboot"], "Reboot"),
        (["reboot-uefi"], "Reboot to UEFI"), (["shutdown"], "Shut down"),
    ],
    "media": [
        (["next"], "Next track"), (["previous"], "Previous track"),
        (["toggle"], "Play / pause"), (["play"], "Play"),
        (["pause"], "Pause"), (["stop"], "Stop"),
        (["next-player"], "Next player"), (["previous-player"], "Previous player"),
    ],
    "panel-toggle": [
        (["launcher"], "Launcher"), (["session"], "Session menu"),
        (["control-center"], "Control Center"),
        (["akinus/niello-handheld:quick"], "Handheld quick settings"),
        (["akinus/niello-handheld:keybinds"], "Handheld keybinds"),
    ],
    "panel-open": [
        (["control-center", "audio"], "Control Center: Audio"),
        (["control-center", "media"], "Control Center: Media"),
        (["control-center", "network"], "Control Center: Network"),
        (["control-center", "monitor"], "Control Center: Brightness"),
        (["control-center", "system"], "Control Center: System"),
        (["control-center", "power"], "Control Center: Power"),
        (["control-center", "calendar"], "Control Center: Calendar"),
    ],
    "brightness-set": [([str(v)], f"Brightness {v}%") for v in (25, 50, 75, 100)],
    "volume-set": [([str(v)], f"Volume {v}%") for v in (0, 25, 50, 75, 100)],
    "mic-volume-set": [([str(v)], f"Mic volume {v}%") for v in (50, 100)],
    "keyboard-backlight-set": [
        ([str(v)], f"Keyboard backlight {v}%") for v in (0, 50, 100)],
    "theme-mode-set": [
        (["dark"], "Dark theme"), (["light"], "Light theme"),
        (["auto"], "Auto theme"),
    ],
    "power-set": [
        (["performance"], "Power: Performance"),
        (["balanced"], "Power: Balanced"),
        (["power-saver"], "Power: Power saver"),
    ],
    "power-cycle": [(["prev"], "Power profile (previous)")],
    "taskbar-cycle": [
        (["next"], "Taskbar: next"), (["prev"], "Taskbar: previous")],
    "bar-auto-hide-set": [
        (["on"], "Bar auto-hide on"), (["off"], "Bar auto-hide off")],
    "bar-layer-set": [
        (["top"], "Bar layer: top"), (["overlay"], "Bar layer: overlay"),
        (["auto"], "Bar layer: auto")],
    "notification-dnd-set": [
        (["on"], "Do Not Disturb on"), (["off"], "Do Not Disturb off")],
}
MSG_EXPANDED_CAT = {
    "session": "Noctalia: Session",
    "media": "Noctalia: Sound & brightness",
    "panel-toggle": "Noctalia: Panels",
    "panel-open": "Noctalia: Panels",
    "brightness-set": "Noctalia: Sound & brightness",
    "volume-set": "Noctalia: Sound & brightness",
    "mic-volume-set": "Noctalia: Sound & brightness",
    "keyboard-backlight-set": "Noctalia: Sound & brightness",
    "theme-mode-set": "Noctalia: Shell",
    "power-set": "Noctalia: Misc",
    "power-cycle": "Noctalia: Misc",
    "taskbar-cycle": "Noctalia: Misc",
    "bar-auto-hide-set": "Noctalia: Shell",
    "bar-layer-set": "Noctalia: Shell",
    "notification-dnd-set": "Noctalia: Shell",
}

MSG_EXCLUDED = {
    "bluetooth-status": "prints state only",
    "wifi-status": "prints state only",
    "brightness-list-backlight-devices": "prints state only",
    "brightness-osd": "needs a value; brightness-set shows the OSD anyway",
    "keyboard-backlight-osd": "needs a value; the set commands cover it",
    "clipboard-copy": "needs free text",
    "clipboard-text": "prints state only",
    "color-scheme-get": "prints state only",
    "color-scheme-set": "needs a scheme selection UI",
    "config-get": "prints state only",
    "config-set": "needs a path and free-text value",
    "effects-profile-set": "needs the user's EasyEffects profile names",
    "log-level-set": "debug surface, not a button action",
    "log-level-status": "prints state only",
    "notification-dnd-status": "prints state only",
    "notification-show": "needs free text",
    "osd-show": "needs an icon and value",
    "plugin": "plugin plumbing, not a button action",
    "plugins": "plugin management, not a button action",
    "settings-open-plugin": "needs a plugin id",
    "settings-open-widget": "needs a bar/widget name",
    "status": "prints state only",
    "wallpaper-get": "prints state only",
    "wallpaper-set": "needs a file path",
    "workspace-alert-add": "needs a workspace reference",
    "workspace-alert-add-window": "needs a window id",
    "workspace-alert-clear": "needs a workspace reference",
    "workspace-alert-status": "prints state only",
    "theme-mode-get": "prints state only",
}


def msg_label(cmd):
    return cmd.replace("-", " ").capitalize()


def sanitize_event_token(tok):
    return re.sub(r"[^a-z0-9]", "_", tok.lower())


# ── picker extras (specs Tongs already executes: the shell's
# own dbus actions, mouse targets, and plain keyboard keys —
# the last grounded in InputPlumber v0.86.1's Keyboard
# capability enum, src/input/capability.rs) ───────────────────

PICKER_HEAD = [
    ("dbus:ui_guide", "Launcher", "Shell"),
    ("dbus:ui_quick", "Quick settings", "Shell"),
    ("dbus:ui_osk", "Keyboard", "Shell"),
    ("dbus:ui_action", "Backspace / hold: keyboard", "Shell"),
    # ui_lock is not in InputPlumber's 25-name DBus
    # vocabulary and can never fire from the pad (audit,
    # Jan 1, 2027); Lock rides ui_r3, which the daemon's
    # fallthrough maps to the lock action in every context.
    ("dbus:ui_r3", "Lock", "Shell"),
    ("dbus:ui_screenshot", "Screenshot", "Shell"),
    ("mouse:button:Left", "Left click", "Mouse"),
    ("mouse:button:Right", "Right click", "Mouse"),
    ("mouse:button:Middle", "Middle click", "Mouse"),
    ("mouse:wheel:up", "Scroll up", "Mouse"),
    ("mouse:wheel:down", "Scroll down", "Mouse"),
    ("mouse:motion", "Pointer", "Mouse"),
]


def _keys(specs_labels, cat):
    return [(f"keyboard:{s}", label, cat) for s, label in specs_labels]


PICKER_KEYS = []
PICKER_KEYS += _keys(
    [(f"Key{c}", c) for c in "ABCDEFGHIJKLMNOPQRSTUVWXYZ"]
    + [(f"Key{d}", d) for d in "0123456789"],
    "Keyboard: Letters & digits",
)
PICKER_KEYS += _keys(
    [(f"KeyF{i}", f"F{i}") for i in range(1, 25)],
    "Keyboard: Function keys",
)
PICKER_KEYS += _keys(
    [
        ("KeyEnter", "Enter"), ("KeyEsc", "Esc"), ("KeyTab", "Tab"),
        ("KeyBackspace", "Backspace"), ("KeySpace", "Space"),
        ("KeyCapslock", "Caps lock"), ("KeyUp", "Up"),
        ("KeyDown", "Down"), ("KeyLeft", "Left"), ("KeyRight", "Right"),
        ("KeyHome", "Home"), ("KeyEnd", "End"), ("KeyPageUp", "PgUp"),
        ("KeyPageDown", "PgDn"), ("KeyInsert", "Insert"),
        ("KeyDelete", "Delete"), ("KeyNumlock", "Num lock"),
        ("KeyScrollLock", "Scroll lock"), ("KeyPause", "Pause"),
        ("KeySysrq", "SysRq"),
    ],
    "Keyboard: Editing & navigation",
)
PICKER_KEYS += _keys(
    [
        ("KeyMinus", "-"), ("KeyEqual", "="), ("KeyLeftBrace", "["),
        ("KeyRightBrace", "]"), ("KeyBackslash", "\\"),
        ("KeySemicolon", ";"), ("KeyApostrophe", "'"),
        ("KeyGrave", "`"), ("KeyComma", ","), ("KeyDot", "."),
        ("KeySlash", "/"),
    ]
    + [(f"KeyKp{i}", f"Keypad {i}") for i in range(10)]
    + [
        ("KeyKpEnter", "Keypad Enter"), ("KeyKpPlus", "Keypad +"),
        ("KeyKpMinus", "Keypad -"), ("KeyKpAsterisk", "Keypad *"),
        ("KeyKpSlash", "Keypad /"), ("KeyKpDot", "Keypad ."),
    ],
    "Keyboard: Punctuation & keypad",
)
PICKER_KEYS += _keys(
    [
        ("KeyVolumeUp", "Volume up"), ("KeyVolumeDown", "Volume down"),
        ("KeyMute", "Mute"), ("KeyPlayPause", "Play / pause"),
        ("KeyNextSong", "Next track"), ("KeyPreviousSong", "Previous track"),
        ("KeyStopCD", "Stop"), ("KeyEjectCD", "Eject"),
        ("KeyBrightnessUp", "Brightness up"),
        ("KeyBrightnessDown", "Brightness down"), ("KeyPower", "Power"),
        ("KeySleep", "Sleep"), ("KeyCalc", "Calculator"),
        ("KeyWww", "Browser"),
    ],
    "Keyboard: Media & system",
)
PICKER_KEYS += _keys(
    [
        ("KeyLeftMeta", "Meta (hold)"), ("KeyRightMeta", "Meta R (hold)"),
        ("KeyLeftShift", "Shift (hold)"), ("KeyRightShift", "Shift R (hold)"),
        ("KeyLeftCtrl", "Ctrl (hold)"), ("KeyRightCtrl", "Ctrl R (hold)"),
        ("KeyLeftAlt", "Alt (hold)"), ("KeyRightAlt", "Alt R (hold)"),
    ],
    "Keyboard: Modifiers (hold)",
)
PICKER_KEYS += [
    ("keyboard:KeyLeftMeta+keyboard:KeyLeftShift", "Meta+Shift (hold)",
     "Keyboard: Modifiers (hold)"),
    ("keyboard:KeyLeftCtrl+keyboard:KeyLeftShift", "Ctrl+Shift (hold)",
     "Keyboard: Modifiers (hold)"),
    ("keyboard:KeyLeftCtrl+keyboard:KeyLeftAlt", "Ctrl+Alt (hold)",
     "Keyboard: Modifiers (hold)"),
    ("keyboard:KeyLeftAlt+keyboard:KeyTab", "Alt+Tab",
     "Keyboard: Modifiers (hold)"),
]


# ── build ────────────────────────────────────────────────────

def main():
    entries = []  # (spec, label, category, event, exec_rust)

    niri_names = [
        line.strip()
        for line in (TOOLS / "niri-actions-26.04.txt").read_text().splitlines()
        if line.strip()
    ]
    accounted = set()
    for v in niri_names:
        if v in NIRI_EXCLUDED:
            accounted.add(v)
            continue
        cat = niri_category(v)
        base_label = words(v)
        if v in NIRI_EXPANDED:
            for token, args, suffix in NIRI_EXPANDED[v]:
                spec = f"niri:{v}:{token}"
                event = f"niri_{snake(v)}_{sanitize_event_token(token)}"
                entries.append((
                    spec, base_label + suffix, cat, event,
                    f'Exec::Niri {{ action: "{v}", args: r#"{args}"# }}',
                ))
            accounted.add(v)
            continue
        args = NIRI_DEFAULT_ARGS.get(v, "{}")
        entries.append((
            f"niri:{v}", base_label, cat, f"niri_{snake(v)}",
            f'Exec::Niri {{ action: "{v}", args: r#"{args}"# }}',
        ))
        accounted.add(v)
    missing = set(niri_names) - accounted
    extra = accounted - set(niri_names)
    if missing or extra:
        print(f"niri policy drift: missing={sorted(missing)} extra={sorted(extra)}")
        return 1

    msg_names = [
        line.strip()
        for line in (TOOLS / "noctalia-commands-5.6.0.txt").read_text().splitlines()
        if line.strip()
    ]
    accounted = set()
    for cmd in msg_names:
        if cmd in MSG_EXCLUDED:
            accounted.add(cmd)
            continue
        if cmd in MSG_EXPANDED:
            cat = MSG_EXPANDED_CAT[cmd]
            for argv_tail, label in MSG_EXPANDED[cmd]:
                argv = [cmd] + argv_tail
                # power-cycle also exists as a bare entry (forward);
                # its expansion adds only "prev", labelled above.
                spec = "noctalia:" + ":".join(argv)
                event = "msg_" + "_".join(sanitize_event_token(a) for a in argv)
                argv_rust = ", ".join(f'"{a}"' for a in argv)
                entries.append((
                    spec, label, cat, event,
                    f"Exec::Msg {{ argv: &[{argv_rust}] }}",
                ))
            accounted.add(cmd)
            if cmd in MSG_BARE:
                argv_rust = f'"{cmd}"'
                entries.append((
                    f"noctalia:{cmd}", msg_label(cmd), MSG_BARE[cmd],
                    "msg_" + sanitize_event_token(cmd),
                    f"Exec::Msg {{ argv: &[{argv_rust}] }}",
                ))
            continue
        if cmd in MSG_BARE:
            argv_rust = f'"{cmd}"'
            entries.append((
                f"noctalia:{cmd}", msg_label(cmd), MSG_BARE[cmd],
                "msg_" + sanitize_event_token(cmd),
                f"Exec::Msg {{ argv: &[{argv_rust}] }}",
            ))
            accounted.add(cmd)
            continue
        print(f"noctalia command unaccounted: {cmd}")
        return 1
    missing = set(msg_names) - accounted
    if missing:
        print(f"noctalia policy drift: {sorted(missing)}")
        return 1

    # Present the catalogue grouped by category in a fixed
    # order (enum order within a category is preserved).
    CAT_ORDER = [
        "Niri: Focus", "Niri: Move & arrange", "Niri: Workspaces",
        "Niri: Monitors", "Niri: Layout & size", "Niri: System",
        "Noctalia: Panels", "Noctalia: Session",
        "Noctalia: Sound & brightness", "Noctalia: Shell",
        "Noctalia: Connectivity", "Noctalia: Misc",
    ]
    entries.sort(key=lambda e: CAT_ORDER.index(e[2]))

    # Invariants: unique specs, unique events, no '+' in a spec
    # (the binding grammar joins chord targets with '+').
    specs = [e[0] for e in entries]
    events = [e[3] for e in entries]
    assert len(specs) == len(set(specs)), "duplicate spec"
    assert len(events) == len(set(events)), "duplicate event name"
    assert all("+" not in s for s in specs), "spec contains '+'"
    assert all(re.fullmatch(r"[a-z0-9_]+", e) for e in events), "bad event name"

    out = []
    out.append("// @generated by tools/gen_actions.py — do not edit by hand.")
    out.append("// Sources: niri 26.04 (`niri msg action --help` on the")
    out.append("// Ally, cross-checked against the niri-ipc v26.04 Action")
    out.append("// enum) and Noctalia v5.6.0 (`noctalia msg --help`).")
    out.append("// Regenerate with: python3 tools/gen_actions.py")
    out.append("")
    out.append("/// What executing a catalogue action means. The args of a")
    out.append("/// niri action are the complete IPC argument object (schema")
    out.append("/// defaults filled in), sent as {\"Action\": {name: args}}.")
    out.append("#[derive(Debug, Clone, Copy, PartialEq, Eq)]")
    out.append("pub enum Exec {")
    out.append("    Niri { action: &'static str, args: &'static str },")
    out.append("    Msg { argv: &'static [&'static str] },")
    out.append("}")
    out.append("")
    out.append("/// One bindable action: its spec string (the CLI / plugin")
    out.append("/// grammar), picker label and category, the InputPlumber")
    out.append("/// DBus event name it rides on in the profile, and how the")
    out.append("/// daemon executes it on a press.")
    out.append("#[derive(Debug, Clone, Copy)]")
    out.append("pub struct ActionEntry {")
    out.append("    pub spec: &'static str,")
    out.append("    pub label: &'static str,")
    out.append("    pub category: &'static str,")
    out.append("    pub event: &'static str,")
    out.append("    pub exec: Exec,")
    out.append("}")
    out.append("")
    out.append(f"pub static ACTIONS: &[ActionEntry] = &[")
    for spec, label, cat, event, execr in entries:
        out.append("    ActionEntry {")
        out.append(f'        spec: "{spec}",')
        out.append(f'        label: "{label}",')
        out.append(f'        category: "{cat}",')
        out.append(f'        event: "{event}",')
        out.append(f"        exec: {execr},")
        out.append("    },")
    out.append("];")
    out.append("")
    out.append("pub fn by_spec(spec: &str) -> Option<&'static ActionEntry> {")
    out.append("    ACTIONS.iter().find(|e| e.spec == spec)")
    out.append("}")
    out.append("")
    out.append("pub fn by_event(event: &str) -> Option<&'static ActionEntry> {")
    out.append("    ACTIONS.iter().find(|e| e.event == event)")
    out.append("}")
    out.append("")
    out.append("/// Picker entries whose specs Tongs already executes")
    out.append("/// through the pre-catalogue target kinds (the shell's own")
    out.append("/// dbus actions and mouse targets). Listed by")
    out.append("/// `tongs binds actions` ahead of ACTIONS so the picker")
    out.append("/// has one catalogue to render.")
    out.append("pub static PICKER_HEAD: &[(&str, &str, &str)] = &[")
    for spec, label, cat in PICKER_HEAD:
        out.append(f'    ("{spec}", "{label}", "{cat}"),')
    out.append("];")
    out.append("")
    out.append("/// Picker entries for plain keyboard targets (single keys")
    out.append("/// and the preset chords), listed after ACTIONS by")
    out.append("/// `tongs binds actions`. Names are InputPlumber v0.86.1")
    out.append("/// Keyboard capabilities.")
    out.append("pub static PICKER_KEYS: &[(&str, &str, &str)] = &[")
    for spec, label, cat in PICKER_KEYS:
        esc = spec.replace("\\", "\\\\")
        lab = label.replace("\\", "\\\\")
        out.append(f'    ("{esc}", "{lab}", "{cat}"),')
    out.append("];")
    out.append("")
    (TOOLS.parent / "src" / "actions.rs").write_text("\n".join(out))
    n_niri = sum(1 for e in entries if e[0].startswith("niri:"))
    n_msg = sum(1 for e in entries if e[0].startswith("noctalia:"))
    print(f"wrote actions.rs: {len(entries)} entries "
          f"({n_niri} niri, {n_msg} noctalia)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
