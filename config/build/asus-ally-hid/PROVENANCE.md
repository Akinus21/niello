# asus-ally-hid — vendored provenance

Driver: **asus-ally-hid**, Luke Jones's standalone HID driver for the
ASUS ROG Ally / Ally X gamepads (USB 0b05:1abe, 0b05:1b4c). Stock
hid-asus only half-claims the Ally (QUIRK_ROG_ALLY_XPAD covers the
MCU suspend hack, not the gamepad), so without this driver the pad
never becomes a gamepad under the shipped kernel.

## Source

- Repo: https://github.com/flukejones/linux (Luke Jones's kernel
  tree, a fork of ChimeraOS/linux), branch `wip/ally-6.15-refactor`
- Pinned commit: `0c336229c23a65765a866258e4d00844b16e0bb0`
- Path in source tree: `drivers/hid/asus-ally-hid/`
- License: GPL-2.0-or-later (per-file SPDX headers; the driver
  Makefile carries GPL-2.0+)

Vendored files are byte-identical to that commit:

| file | sha256 |
| --- | --- |
| Kconfig | 69347fe85a622939a070dabcfa292aed8ab28fb8978011d2434469c559c56717 |
| Makefile | f61eba5f15a9962d1c607d93cca0120b8cd20fbaeca3171bad1792fff3797a7e |
| asus-ally-hid-config.c | 46d3531c92173bd0d9515ba9789c46faa6fbef7c3bb880e03a97a18f432dacaf |
| asus-ally-hid-core.c | f4d304a8554c5fdfd2d602415cd4662a813dafa7c399f33f1a7fc3056c704c61 |
| asus-ally-hid-input.c | f934005fc7d5692646d8e261f17abfab46bf0ee954e8baab6a60fa34b4765413 |
| asus-ally-rgb.c | c6d4a1a12431efe207ae836e3616dad85b8d8a37f94ef34f3048f8ae2dd36c87 |
| asus-ally.h | 31b4e428910fa9b66cdb88eb9ec87a23e96f904a8f7fd54ebfaf726646033480 |

## The guard patch

`hid-asus-ally-guard.patch` is Luke Jones's own coexistence hunk
(from his commit `08830e91ea` "asus-ally-hid: add new driver for
ASUS Ally handhelds"), regenerated against the current kernel's
hid-asus.c: it wraps the two Ally entries in hid-asus's device
table in `#if !IS_REACHABLE(CONFIG_ASUS_ALLY_HID)`, so a hid-asus
built with the ally driver present stops claiming the Ally IDs
and asus-ally-hid binds instead. build-native.sh applies it to
the shipped kernel's hid-asus.c (fetched from the stable tree at
the matching tag; Fedora's redhat patch touches zero drivers/hid
files — byte-identical for 7.3.10) and builds the replacement
hid-asus with `-DCONFIG_ASUS_ALLY_HID_MODULE`. If a future
kernel's hid-asus.c drifts so the patch no longer applies, the
image build fails loudly: regenerate the patch against the new
file rather than relaxing the gate.

## Why not the alternatives

- Denis Benato's upstream series (v20, Dec 18, 2026) is this same
  work being folded into hid-asus proper; it targets linux-next
  and does not apply to the shipped 7.3 kernel (~200 lines of
  intermediate hid-asus drift). When it merges upstream and
  Fedora's kernel carries it, delete this vendored copy.
- Bazzite's patchwork never carried this driver (it removes the
  Ally quirk from hid-asus and relies on the MCU xpad-mode path).
- HHD is not substituted: it hard-conflicts with
  inputplumber 0.86.1 at the packaging level.

## Spike verification (Dec 23, 2026)

Built out-of-tree against kernel-devel 7.3.10-200.fc44: module
vermagic matches the shipped kernel exactly, aliases cover
0b05:1abe and 0b05:1b4c, all 59 undefined symbols resolve against
the shipped Module.symvers, and the guarded hid-asus differs from
stock only by the two removed Ally aliases. Module dependencies:
ff-memless, led-class-multicolor (both asserted in the image by
the handheld workflow's verify step).
