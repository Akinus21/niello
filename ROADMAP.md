# Niello Roadmap

Niello is designed around five focuses. Every change should be able to name
which focus it serves; a change that serves none is a candidate for removal.

1. **Keyboard-driven**
2. **Rust-centric**
3. **Beautiful**
4. **Secure**
5. **Optimized**

This document records where each focus stands and what it is still missing.
It is a direction document, not a schedule.

## Keyboard-driven

**Where it stands:** niri with a full Noctalia keybind layer (control center,
settings, window switcher, notifications, media and brightness keys),
wl-kbptr as the pointer escape hatch, vim keys in Iron, and a keyboard-first
rule for driving the desktop (pointer moves trip the top-left hot corner).

**What is missing:**

- **One grammar, discoverable.** Keybinds live in niri's kdl, Noctalia,
  Iron, and Patina with no unified reference. A `Mod+?` cheatsheet overlay
  generated from the configs themselves would make the system
  self-documenting and unable to drift from the real bindings.
- **Dialogs are the weak spot.** Portals, the polkit prompt (now with Duo
  in its stack), and notifications are where keyboard flow goes untested.
  Every new surface should ship with its keyboard paths exercised,
  including cancel and dismissal, not just the happy path.

## Rust-centric

**Where it stands:** the tools Niello ships for itself are Rust: Iron,
Flux, Corten, Patina, Anvil, Slag, Apprentice, and the AKSprayPaint CLI,
named for metals, alloys, and metalworking. Upstream components (Noctalia,
niri) are best-of-breed and exempt.

**What is missing:**

- **niello-init is still a shell script**, and it is the piece that has
  broken boot more than once. Converting the init path to a compiled,
  testable Rust binary is the highest-value Rust conversion in the OS.
- **CI does not run tests.** Releases are gated on builds, not on
  `cargo test`. Rust-centric should mean tested, not just written in Rust.
- **A shared crate.** Flux, Patina, Apprentice, and AKSprayPaint each read
  Noctalia's theme and config their own way. One shared crate for theme,
  config, and IPC ends that drift.

## Beautiful

**Where it stands:** the Purple Haze palette (#0C070D, #A8E000, #6B3FA0),
a derived icon family for every first-party tool, the Plymouth emblem on
the stock bgrt theme, a greeter that syncs the user's wallpaper and theme,
and AKSprayPaint recoloring the wallpaper from Noctalia's palette.

**What is missing:**

- **Motion is undesigned.** Everything so far is static. Window and
  workspace animation timing and easing in niri should be tuned as one
  system, with a small set of durations and curves used everywhere.
- **Typography is not yet a decision.** There is no deliberate font stack
  shared across the shell, the terminal, GTK, and Iron.
- **Sound does not exist as a decision.** No notification or UI sound
  design at all. A small, tasteful sound theme belongs in this focus.

## Secure

**Where it stands:** an immutable bootc base, Tailscale managed by Flux,
Flux's token auth with elevation only through polkit and a full audit
log, the 1Password SSH agent, and Duo Push as the primary factor for
sudo and polkit with the account password as fallback.

**What is missing:**

- **Disk encryption.** Nothing currently establishes that the machine's
  disk is LUKS-encrypted. The machine travels; an unencrypted stolen
  laptop makes every other control moot. This is the largest open gap
  in the OS.
- **The boot chain is open.** Secure Boot is disabled and the image is
  unsigned (permissive container policy, no cosign). Image signing plus
  enrolled keys would mean the machine only boots images its owner
  actually published.
- **USB trust.** No USBGuard policy. A new USB device, especially a HID,
  should not be trusted by default.
- **Anomaly visibility.** A denied Duo push or a burst of failed
  authentication attempts on this machine is a signal. It should surface
  to the owner proactively, not sit in a log.

## Optimized

**Where it stands:** ZRAM, three variant images built in parallel so no
device waits on another device's build, pinned versions throughout, and
a nightly Homebrew update timer.

**What is missing:**

- **Battery has never been addressed.** The primary machine is a laptop,
  and there is no power-profile, suspend, or charge-limit decision
  anywhere in the build.
- **No boot-time budget.** Boot work so far has been about correctness,
  never measured. A `systemd-analyze` target turns "optimized" into a
  claim that can be checked.
- **Upgrade weight.** Full image pulls are the recurring cost of the
  bootc model, and the connection is not fast. Rechunked, delta-friendly
  images would cut upgrade traffic substantially.
- **Memory policy.** ZRAM exists, but its sizing and the machine's
  behavior under memory pressure have never been deliberately set.

## Cross-cutting

Two principles serve all five focuses and are recorded here so they are
not lost:

- **Recoverability.** DejaDup ships by default, but no backup
  destination or policy exists. Secure includes surviving loss, not
  just resisting attack.
- **Self-knowledge.** The OS should be able to report its own state,
  versions, and health on demand, measured rather than assumed. Flux is
  the start of this; it should become a property of the whole system.
