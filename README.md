<p align="center">
  <img src="assets/niello-logo.png" alt="Niello" width="280">
</p>

<h1 align="center">Niello</h1>

<p align="center">
  An immutable, keyboard-driven Fedora Atomic desktop — Niri, Noctalia, and a suite of Rust tools built for it.
</p>

<p align="center">
  <a href="https://github.com/Akinus21/niello/actions/workflows/build.yml"><img src="https://github.com/Akinus21/niello/actions/workflows/build.yml/badge.svg" alt="Build status"></a>
  <a href="https://github.com/Akinus21/niello/pkgs/container/niello"><img src="https://img.shields.io/badge/image-ghcr.io%2Fakinus21%2Fniello-6B3FA0" alt="Container image"></a>
</p>

---

Niello is a custom [Fedora bootc](https://docs.fedoraproject.org/en-US/bootc/) image based on `fedora-bootc:44`. The operating system is a container image: it is built in CI, shipped to GHCR, and applied atomically with `bootc`. If an update ever misbehaves, the previous deployment is one rollback away.

Where Bluefin asks "what should a Linux desktop be for everyone?", Niello asks the same question for one person: a system that is operated from the keyboard, themed end to end from a single palette, and surrounded by small, sharp Rust tools that do one job each. Most of those tools are Niello's own, and they ship with the OS.

## Highlights

- **Immutable by design** — the root filesystem is read-only and versioned as an OCI image. No package drift, no half-applied updates, no layered packages in normal use.
- **Niri + Noctalia** — a scrolling-tiling Wayland compositor with the Noctalia v5 shell (bar, launcher, control center, notifications, lock screen, and greeter) built from source and pinned in the image.
- **Keyboard first** — the shell, the compositor, the browser, and even the pointer are all driven from the keyboard. See [Keyboard](#keyboard).
- **Purple Haze, everywhere** — one palette (`#0C070D`, `#A8E000`, `#6B3FA0`) drives the shell, GTK 3/4, the terminal, the boot splash, and the greeter. Change the palette and Noctalia's template engine re-renders every surface live.
- **A Rust tool suite of its own** — browser, file tagging, clipboard, theming, AI desktop admin, and a Muse client, all written in Rust and delivered through one Homebrew tap. See [The Niello tools](#the-niello-tools).
- **Provisioned, not configured** — `niello-init` sets up the user environment (Homebrew, shell, tools, plugins, wallpaper) on first login and re-syncs it after every image update. A fresh install converges to the full setup on its own.

## The desktop

- **Compositor:** [Niri](https://github.com/YaLTeR/niri), configured for keyboard operation — workspaces, window cycling, and the overview all work without touching the mouse, and the session is launched properly through `niri-session` so every user service starts with the desktop.
- **Shell:** [Noctalia](https://github.com/noctalia-dev/noctalia) v5 — bar, app launcher (type-to-launch from the overview), control center, notification center, media and brightness controls, lock screen, and session menu.
- **Greeter:** greetd with the Noctalia greeter, themed to the same palette.
- **Boot:** a custom Plymouth theme with the Niello emblem, and an automatic boot-time upgrade service that stages new images in the background.
- **Theming engine:** Noctalia user templates render the active palette into GTK 4 (`~/.config/gtk-4.0/gtk.css`), GTK 3, Niri colors, and AKSprayPaint on every palette change, so native apps, the browser shell, and the Muse client all follow the theme dynamically. Nothing is hard-coded per app.

## Keyboard

Niello is built to be driven without the mouse:

| Keys | Action |
| --- | --- |
| `Mod` + type (overview) | Launch apps by typing |
| `Mod+S` | Control center |
| `Mod+Shift+,` | Noctalia settings |
| `Mod+N` | Notifications |
| `Alt+Tab` | Window switcher |
| `Mod+Alt+P` | wl-kbptr — drive the pointer from the keyboard |
| `Mod+Alt+A` | Apprentice quick chat |
| `Mod+Shift+Return` | Wallpaper panel |

Media and brightness keys work as expected, and Iron (below) continues the same philosophy inside the browser with vim-style keys and hint modes.

## The Niello tools

Niello's own projects are named for metals, alloys, and metalworking — niello itself is the black sulfur alloy inlaid into engraved metal. They are installed and kept current by `niello-init` from the `akinus21/tap` Homebrew tap.

| Tool | What it is |
| --- | --- |
| [Iron](https://github.com/Akinus21/Iron) | A Rust/GTK4 web browser with vim keys, hint modes, and a Chromium handoff list for sites that need it. |
| [Ingot](https://github.com/Akinus21/ingot) | The web-apps manager: installs websites as standalone desktop apps (launcher, icon, isolated profile), with Iron as the runtime. |
| [Corten](https://github.com/Akinus21/corten) | A tag-based filesystem: tag files, query them with boolean expressions, and browse the tag hierarchy as folders through a 9P mount. |
| [Patina](https://github.com/Akinus21/patina) | The native GTK4 front end for Corten — a file browser that navigates tags instead of folders. |
| [Flux](https://github.com/Akinus21/flux) | An MCP server that lets an AI assistant administer the desktop: run commands, manage services, read logs, take screenshots, and drive the GUI — with elevation only ever through polkit, on the machine, with the user present. |
| [Apprentice](https://github.com/Akinus21/apprentice) | A native Linux desktop client for Muse (GTK4 + WebKitGTK), with a resident background mode and a quick-chat window. Its chrome follows the system theme live. |
| [Slag](https://github.com/Akinus21/slag) | Clipboard over OSC 52 — copy and paste seamlessly across terminals, tmux, and SSH sessions. |
| [Anvil](https://github.com/Akinus21/Anvil) | A Rust toolkit with a Rhai plugin system, including the pieces Niello's automation is built from. |
| AKSprayPaint | Takes the active color palette from Noctalia and recolors the current wallpaper to match it, with a Noctalia plugin for control from the panel. |

## Under the hood

- **Base:** `quay.io/fedora/fedora-bootc:44`, with RPM Fusion and Terra repositories, the full codec stack, and curated hardware enablement (Wi-Fi/WWAN firmware including Intel BE200, Bluetooth, bolt, CUPS, switcheroo-control) found by diffing against a working install on the target hardware.
- **Performance:** a deliberate memory policy (full-RAM zram with a resident limit plus its companion sysctls, tuned earlyoom as the one OOM killer), systemd cgroup weights and MemoryLow protecting the session while background update work is contained and AC-only, power-profiles-daemon owning the platform profile, capped journal/coredumps, and gaming sysctls in the NVIDIA variant. The Surface variant adds the Intel VAAPI driver and an explicit 120 Hz + VRR panel config.
- **Networking:** NetworkManager exclusively, firewalld enabled with the Tailscale interface trusted, and **Tailscale baked into the image** from its official Fedora repo — `sudo tailscale up` just works, no layering.
- **Input automation:** ydotool is installed with its daemon configured for a shared socket, which is what lets Flux operate GUI elements.
- **Smart cards:** pcscd and the OpenSC stack are present, with `just` recipes for CAC status and certificates.
- **Shell:** zsh with Oh My Zsh and powerlevel10k, templated in the image. The user session PATH includes Homebrew by default via an `environment.d` drop-in, so session services and plugins can find brew-installed tools.
- **Apps:** Flatpak with Flathub, and a curated default set installed system-wide at build time (VS Code, Flatseal, Loupe, Papers, File Roller, DistroShelf, Déjà Dup, Spotify, Equibop, LibreOffice, and GNOME utilities). Shell-critical CLI (fzf, eza, bat, zoxide, ripgrep, dust, yazi) is baked in once; Homebrew delivers the Niello tools plus gh, jq, neovim, and openconnect, provisioned by `niello-init`. Everything else is a distrobox away, on demand rather than auto-installed.
- **Containers:** distrobox is a first-class citizen — on an immutable OS, anything that would traditionally be layered goes in a box instead.

## Images

| Image | Tag | For |
| --- | --- | --- |
| `ghcr.io/akinus21/niello` | `stable` | Standard image — the default, recommended channel |
| `ghcr.io/akinus21/niello` | `stable-surface` | Surface variant — linux-surface kernel, iptsd touch/pen |
| `ghcr.io/akinus21/niello` | `stable-nvidia` | NVIDIA variant — akmod drivers, Vulkan ICD, gaming tweaks, gamemode group |
| `ghcr.io/akinus21/niello` | `nightly` / `nightly-surface` / `nightly-nvidia` | Testing channel — the same variants, built from the latest `main` |

Builds come in two channels. **Stable** is the default: it only moves when a tested nightly is promoted. **Nightly** is built on every push to `main` by GitHub Actions. Promotion is manual — the *Promote nightly to stable* workflow re-tags the exact nightly image digest as `stable` (plus a dated `stable-<version>` tag), with no rebuild, so stable is always an image that was actually built and tested as nightly. The legacy `latest`, `surface`, and `nvidia` tags are frozen at the last pre-split build and are no longer updated.

## Getting started

Niello installs by rebasing an existing Fedora Atomic (Silverblue-style) system onto the image:

```bash
rpm-ostree rebase ostree-unverified-registry:ghcr.io/akinus21/niello:stable
systemctl reboot
```

For the NVIDIA variant, use the `:stable-nvidia` tag instead. On a system already running a bootc image, `bootc switch ghcr.io/akinus21/niello:stable` does the same thing. To test the nightly channel, switch to the matching nightly tag instead (e.g. `bootc switch ghcr.io/akinus21/niello:nightly-surface` on a Surface), and switch back to the stable tag when you're done.

On first login, `niello-init` runs and provisions the user environment: Homebrew and the Niello tools, the zsh setup, Noctalia plugins and the default wallpaper, distrobox, and service health checks. It runs again after image updates to sync anything the new image changed, so the setup is self-healing rather than a one-time script.

## Updates and rollback

Updates are image updates. A systemd service checks on boot and stages new images automatically; apply one manually any time:

```bash
bootc upgrade
```

User-facing recipes are provided as a `justfile` in the home directory:

```bash
just update          # update the system
just update-status   # what's deployed, what's staged
just rollback        # go back to the previous deployment
just image-diff      # what changed between deployments
```

Rollback is a first-class feature: the previous deployment stays available at boot, so a bad update is an inconvenience, not a reinstall.

## Repository layout

```
Containerfile            The image definition — the whole OS is described here
config/
  niri/                  Compositor config and Noctalia keybind layer
  noctalia/              Shell config, palettes, color schemes, templates, default wallpaper
  plymouth/niello/       Boot splash theme
  greetd/                Greeter theme
  niello-init/           First-login provisioning and per-update sync
  zsh/                   Shell templates (zshrc, p10k)
  just/                  User justfile (update, rollback, CAC, …)
  systemd/               Image services (boot upgrade, networking, flatpak setup)
usr/lib/os-release       OS identity
.github/workflows/       CI: builds and pushes both images to GHCR
```

## Building locally

```bash
just build     # build the image
just test      # build and smoke-test
just check     # lint and validate
just ship      # build and push
```

## Acknowledgements

Niello stands on Fedora and the Fedora bootc project, the Universal Blue community (whose Bluefin image set the bar for what a polished Atomic desktop looks like), Niri, and Noctalia. The design language — one palette, keyboard first, small Rust tools with metal names — is its own.

<!-- ci: trigger v3 --> 
