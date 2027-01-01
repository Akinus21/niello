FROM quay.io/fedora/fedora-bootc:44

# ── Container Registry Policy ─────────────────────────────────
COPY config/containers/policy.json /etc/containers/policy.json

# ── RPMFusion + Full Codec Stack (uBlue hardware enablement) ───
# Disable fedora-cisco-openh264 — its metalink is unreachable from CI runners
# and openh264 isn't needed for this image
RUN dnf config-manager --disable fedora-cisco-openh264 2>/dev/null || \
    dnf config-manager --set-disabled fedora-cisco-openh264 2>/dev/null || \
    true
RUN dnf install -y --setopt=retries=5 --setopt=timeout=120 --disablerepo=fedora-cisco-openh264 \
    https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm \
    https://mirrors.rpmfusion.org/nonfree/fedora/rpmfusion-nonfree-release-$(rpm -E %fedora).noarch.rpm \
    && dnf install -y --skip-broken --setopt=retries=5 --setopt=timeout=120 --disablerepo=fedora-cisco-openh264 \
    mesa-va-drivers-freeworld \
    ffmpeg \
    pipewire-codec-aptx \
    && dnf clean all

# ── Metadata ────────────────────────────────────────────────
# Source revision of this build, passed by CI (the git SHA); local
# builds stay "unknown". Stamped as an image label and as a file
# so niello-boot-upgrade can tell a real source change from a
# same-source rebuild without pulling anything.
ARG NIELLO_REVISION=unknown
LABEL org.opencontainers.image.title="Niello"
LABEL org.opencontainers.image.revision="${NIELLO_REVISION}"
RUN printf '%s\n' "${NIELLO_REVISION}" > /usr/lib/niello-revision

# Build-id stamp: lets niello-init detect that the underlying OS image
# changed (e.g. via `bootc switch`), since $HOME persists across
# deployments but this file lives in /usr and is fresh every build.
# Without this, niello-init's sync-interval skip would see a recent
# marker in $HOME from the PREVIOUS deployment and never run at all
# after switching images.
RUN mkdir -p /usr/share/niello && date -u +%Y%m%d%H%M%S%N > /usr/share/niello/build-id
LABEL org.opencontainers.image.description="Immutable Fedora Atomic — Niri + Noctalia + Rust toolchain"
LABEL org.opencontainers.image.source="https://github.com/Akinus21/niello"
LABEL org.opencontainers.image.vendor="akinus"

# ══════════════════════════════════════════════════════════════
# CORE SYSTEM ESSENTIALS — guaranteed present, not assumed from base image
# ══════════════════════════════════════════════════════════════

# Locale data — without this, LANG/LC_* being set to en_US.UTF-8 (or
# similar) with no matching locale actually generated produces
# "Cannot set LC_* to default locale" warnings from every locale-aware
# tool (Homebrew, git, etc.) on this minimal base image.
RUN dnf install -y glibc-langpack-en

# sudo — explicitly installed and wheel group granted, rather than trusting
# the base image already has this configured correctly.
RUN dnf install -y sudo && \
    mkdir -p /etc/sudoers.d && \
    printf '%%wheel ALL=(ALL) ALL\n' > /etc/sudoers.d/10-wheel && \
    chmod 0440 /etc/sudoers.d/10-wheel

# Root account: LOCKED, not blank-password. A blank password would let
# anyone log in as root with no credentials — locking disables password
# login entirely (root is still reachable via sudo from a wheel-group user).
RUN passwd -l root

# Hostname — default, user can change post-boot via hostnamectl.
RUN echo 'niello' > /etc/hostname

# SSH server — enabled for remote access/debugging.
RUN dnf install -y openssh-server && \
    systemctl enable sshd

# Time sync — required for TLS/HTTPS repo access and OIDC auth to work
# correctly; not assumed from the base image.
RUN dnf install -y chrony && \
    systemctl enable chronyd

# Firewall — explicitly installed and enabled rather than assumed.
RUN dnf install -y firewalld && \
    systemctl enable firewalld

# tailscale0 belongs in the trusted zone. The tailnet is Akinus21's own
# machines; while the interface sat in the default public zone, services
# bound to the Tailscale IP (Flux on 8377) were unreachable from the
# tailnet — found Dec 5, 2026 while wiring Flux up, fixed by hand on
# the running system, baked in here so it is never a manual step again.
RUN firewall-offline-cmd --zone=trusted --add-interface=tailscale0

# systemd-remount-fs.service — masked. On bootc/composefs roots, "/" is an
# overlay mount that doesn't support in-place remount (fsconfig() fails
# with "No changes allowed in reconfigure"). This unit tries to remount
# filesystems to match fstab options at boot and is a no-op/failure on
# this class of system — root mount state is managed by ostree/composefs,
# not classic fstab remounting. Masking avoids a permanently-failed unit
# cluttering `systemctl --failed` on every boot for something that was
# never going to succeed here.
RUN systemctl mask systemd-remount-fs.service

# ── OS Identity ──────────────────────────────────────────────
COPY usr/lib/os-release /usr/lib/os-release

# ── Terra repo ───────────────────────────────────────────────
# Needed by ananicy-cpp/cachyos-ananicy-rules further down. Noctalia
# itself is no longer installed from here — Terra's noctalia-shell
# package tracks the old v4/Quickshell architecture and doesn't
# resolve; Noctalia v5 is built from source below instead.
RUN dnf install -y --skip-broken --nogpgcheck --repofrompath 'terra,https://repos.fyralabs.com/terra$releasever' terra-release

# terra-gpg-keys (now a hard dependency of terra-release) moved the
# Terra keys from /etc/pki/rpm-gpg to /usr/share/pki/rpm-gpg in 44-7,
# ahead of Fedora's own relocation of packaged keys — but the
# terra.repo terra-release ships still points gpgkey at the old
# /etc/pki/rpm-gpg/RPM-GPG-KEY-terra$releasever path. With no file
# there, every later dnf run dies opening the key. Bridge the two
# with symlinks until upstream aligns the repo config; the glob
# fails the build if the keys ever vanish from the new home too.
RUN mkdir -p /etc/pki/rpm-gpg && \
    ln -s /usr/share/pki/rpm-gpg/RPM-GPG-KEY-terra* /etc/pki/rpm-gpg/

# ── Desktop Stack ────────────────────────────────────────────
# gtk2 — provides libgdk-x11-2.0.so.0 (GTK2 GDK X11 backend)
# gcr — provides gcr-prompter, the GTK dialog gnome-keyring D-Bus-activates
# (org.gnome.keyring.SystemPrompter) to show unlock/create-collection
# prompts. Was previously only present transitively; pinned explicitly
# so it can't silently disappear from a future minimal image.
RUN dnf install -y \
    niri \
    alacritty \
    earlyoom \
    okular \
    android-tools \
    gnome-keyring \
    gcr \
    pipewire \
    wireplumber \
    polkit \
    zsh \
    git \
    just \
    xdg-user-dirs \
    xdg-utils \
    newt \
    adw-gtk3-theme \
    gtk2

# earlyoom — userspace OOM mitigator, kills the worst offender before the
# kernel OOM-killer has to step in under memory/swap pressure. Installed
# above; explicitly enabled here rather than relying on the package's
# default post-install state, since that's not guaranteed across Fedora
# packaging changes.
RUN systemctl enable earlyoom

# tailscale — mesh VPN (WireGuard-based). This is Victoria's network
# path into the machine: Flux binds the host's Tailscale IP, since the
# desktop sits behind Starlink CGNAT with no public inbound route.
# Baked into the image rather than layered or dropped in /usr/local
# (read-only on this image): the daemon is base infrastructure.
# Installed from Tailscale's official Fedora repo; the unit is
# enabled here following the earlyoom pattern above. Sign-in state
# lives in /var/lib/tailscale, which persists across image updates.
RUN curl -fsSL https://pkgs.tailscale.com/stable/fedora/tailscale.repo \
        -o /etc/yum.repos.d/tailscale.repo && \
    dnf install -y tailscale && \
    systemctl enable tailscaled

# ydotool — uinput input injection via the ydotoold system daemon.
# This is the backend for Flux's GUI input tools (pointer_move,
# pointer_click, type_text, key_press), so an AI working through
# Flux can operate GUI elements directly. The package unit runs
# the daemon as root with a 0600 socket the desktop user cannot
# reach; the drop-in restarts it with a world-writable socket.
# Single-user desktop and a local-only socket, so the tradeoff is
# deliberate.
RUN dnf install -y ydotool && \
    systemctl enable ydotool && \
    mkdir -p /etc/systemd/system/ydotool.service.d && \
    printf '[Service]\nExecStart=\nExecStart=/usr/bin/ydotoold --socket-path=/tmp/.ydotool_socket --socket-perm=0666\n' \
        > /etc/systemd/system/ydotool.service.d/socket-perm.conf

# ananicy-cpp + CachyOS rules: REMOVED Dec 10, 2026. A daemon
# renicing by process name underneath systemd cgroup weights is two
# unmodelled policy layers; the CachyOS ruleset also demotes compilers
# (nice 9) and leaves Niello's own tools (Iron, Flux, Patina) unlisted
# at nice 0 while listed competitors get boosted. The one policy layer
# is now the cgroup weights/MemoryLow in config/optimization. (Terra
# repo stays: other packages may resolve from it.)

# ══════════════════════════════════════════════════════════════
# ZRAM SWAP — this system runs with zero physical swap (confirmed via
# earlyoom logs: "swap total: 0 MiB"), which gave earlyoom no cushion
# under memory pressure — observed directly killing OnlyOffice's CEF
# helper process at 3.97% mem available with nowhere to page out to.
# zram-generator creates a compressed-RAM swap device via a systemd
# generator (no fstab entry, no physical swapfile, no disk wear) —
# the standard fix for this on immutable/bootc systems.
#
# zram-size = ram with zram-resident-limit = ram/2 (Dec 10, 2026; see
# the conf). Half of RAM was smaller than Fedora's own default on the
# confirmed 8 GB Surface, and none of the sysctls zram needs shipped
# with it — those are in config/optimization (60-niello-zram.conf).
# zstd trades a bit more CPU for better compression ratio than lz4;
# capacity, not ratio, was the measured constraint.
# swap-priority = 100 makes it the preferred swap device (irrelevant
# here since it's the only one, but correct if a physical swapfile is
# ever added later).
# ══════════════════════════════════════════════════════════════
RUN dnf install -y zram-generator
COPY config/systemd/zram-generator.conf /etc/systemd/zram-generator.conf

# ── Optimization policy (Dec 10, 2026 Surface pass) ─────────────
# config/optimization mirrors its destinations: zram + inotify sysctls,
# cgroup weights/MemoryLow for session and shell, containment drop-ins
# for bootc fetch / niello-init / corten daemon / flatpak setup, AC-only
# fstrim, journal (1G, a month) and coredump caps, and the tuned
# earlyoom policy in /etc/default/earlyoom (live-verified comm names;
# renderers and compilers die, the session does not; soffice.bin is not
# a preferred victim). Values are RAM-relative where the mechanism
# allows, so non-Surface variants stay sane.
COPY config/optimization/usr/ /usr/
COPY config/optimization/etc/ /etc/
# systemd-oomd masked: verified live running but inert (zero monitored
# cgroups, 0 kills) next to earlyoom. Masking stops a base update that
# adds ManagedOOMMemoryPressure=kill to a slice from silently arming a
# second, whole-cgroup SIGKILL policy. One OOM killer: earlyoom.
# raid-check masked: single-NVMe machines, weekly mdadm wakeup for
# arrays that do not exist.
RUN systemctl mask systemd-oomd.service raid-check.timer

# xremap removed Dec 10, 2026: cargo-compiled on every image build,
# zero history, no config, no unit, no caller. Distrobox if ever wanted.

# ══════════════════════════════════════════════════════════════
# NETWORKING + BLUETOOTH — Noctalia is UI-only, needs real daemons
# ══════════════════════════════════════════════════════════════
RUN dnf install -y \
    NetworkManager \
    bluez \
    linux-firmware \
    microcode_ctl \
    thermald \
    power-profiles-daemon
# qemu-guest-agent dropped Dec 10, 2026 (bare metal, enabled but
# inactive). irqbalance dropped: managed MSI-X queues already spread
# NVMe/WiFi/i915, and a 10s daemon with no P/E-core awareness can wake
# parked cores. thermald stays pending a measured sustained-build A/B
# with the user present. power-profiles-daemon is the one power-profile
# owner: it drives the ACPI platform_profile (on Surface, the SAM
# firmware fan curve and power limits) and intel_pstate EPP together,
# with a D-Bus API Noctalia can surface. No tuned/TLP stack.
RUN systemctl enable power-profiles-daemon.service 2>/dev/null || true

# ── Direct firmware fetch for iwlwifi-so-a0-gf-a0 (Intel Wi-Fi 7 BE200)
# linux-firmware package does not ship this chip family at all (confirmed
# empty on live system) — files are in intel/iwlwifi/ subdirectory. Fetched
# from upstream as plain/uncompressed; Fedora's actual packaged firmware
# ships everything .xz-compressed (confirmed on a working Bluefin install
# with the same chip) — compress here to match exactly what a real,
# working Fedora firmware package produces.
# ══════════════════════════════════════════════════════════════
# WIRELESS/WWAN FIRMWARE — Fedora splits these OUT of the base
# linux-firmware package into separate sub-packages. The iwlwifi ucode
# files (including this exact chip's iwlwifi-so-a0-gf-a0-* family) live
# in iwlwifi-mvm-firmware/iwlwifi-mld-firmware, not linux-firmware itself
# — confirmed by diffing package lists against a known-working Bluefin
# install on identical hardware. wireless-regdb (regulatory.db) is
# likewise a separate package. Installing all of them rather than
# guessing exactly one, since they're small and this eliminates the
# ambiguity around which generation (mvm vs mld) this chip needs.
# ══════════════════════════════════════════════════════════════
RUN dnf install -y --skip-broken \
    iwlwifi-dvm-firmware \
    iwlwifi-mvm-firmware \
    iwlwifi-mld-firmware \
    iwlegacy-firmware \
    wireless-regdb

# Ensure network kernel modules are loaded at boot
RUN echo 'iwlwifi' >> /etc/modules-load.d/niello-networking.conf && \
    echo 'iwlmvm' >> /etc/modules-load.d/niello-networking.conf && \
    echo 'btusb' >> /etc/modules-load.d/niello-networking.conf

# ══════════════════════════════════════════════════════════════
# HARDWARE / NETWORK / MEDIA ENABLEMENT — found missing via direct
# package-list diff against a working Bluefin install on the same
# hardware. Curated: excludes anything GNOME/KDE-specific (Bluefin's own
# desktop-shell dependency tree) and systemd-networkd (would conflict
# with NetworkManager, which Niello already uses exclusively).
# ══════════════════════════════════════════════════════════════
RUN dnf install -y --skip-broken \
    zenity \
    plymouth \
    plymouth-plugin-two-step \
    plymouth-plugin-label \
    plymouth-theme-spinner \
    NetworkManager-bluetooth \
    NetworkManager-wifi \
    NetworkManager-openvpn \
    NetworkManager-openconnect \
    NetworkManager-ssh \
    NetworkManager-vpnc \
    alsa-ucm \
    bluez-obexd \
    bolt \
    cups \
    cups-filters \
    cups-browsed \
    pciutils \
    geoclue2-libs \
    switcheroo-control \
    pipewire-utils \
    pipewire-gstreamer \
    LibRaw \
    SDL3_image \
    SDL3_ttf \
    ffmpegthumbnailer \
    gstreamer1-plugins-good \
    gstreamer1-plugins-bad-free \
    gstreamer1-plugins-ugly-free \
    gstreamer1-plugin-libav \
    gstreamer1-plugin-dav1d
# Dropped Dec 10, 2026 (zero history/caller, distrobox on demand):
# ModemManager + NetworkManager-wwan (no WWAN), alsa-utils (PipeWire/
# wpctl is the live path), avahi-tools (avahi DAEMON stays - printer
# mDNS discovery), ImageMagick. autoconf/automake/bison/flex/libtool
# moved to the build-deps block and removed with the toolchain.

# ══════════════════════════════════════════════════════════════
# ── XDG DESKTOP PORTAL — required for Flatpak sandboxing, screen share,
# file picker in browsers/ Electron apps, and wayland screen share ─────
# Note: binary lives at /usr/libexec (not in PATH) — add it to PATH via
# profile.d so portals work without needing /usr/local to be writable.
RUN dnf install -y \
    xdg-desktop-portal \
    xdg-desktop-portal-wlr

COPY config/profile.d/xdg-portal-path.sh /etc/profile.d/xdg-portal-path.sh
RUN chmod +x /etc/profile.d/xdg-portal-path.sh

# ══════════════════════════════════════════════════════════════
# FLATPAK — runtime + Flathub remote
# ══════════════════════════════════════════════════════════════
RUN dnf install -y flatpak

COPY config/systemd/niello-flatpak-setup.service /etc/systemd/system/niello-flatpak-setup.service
# NetworkManager-wait-online disabled Dec 10, 2026, replacing the old
# 120s drop-in: nothing at boot truly needs network-online (no NFS, no
# remote unlock), the flatpak/bootc/init consumers all retry, and live
# critical-chain had it eating 14.4s of an 18.9s userspace boot.
# Masked, not disabled (Dec 10, 2026, verified live): the disable
# never landed on the existing machine - bootc /etc merge kept the
# local network-online.target.wants symlink, and a local Aug 2026
# /etc drop-in on niello-flatpak-setup re-added Wants=/After=
# network-online.target, so wait-online still ate 14.6s of boot.
# A mask in the image wins over the stale want; network-online.target
# itself still activates instantly for anything that wants it.
RUN systemctl mask NetworkManager-wait-online.service
# Noctalia spawns launcher apps with its own environment. environment.d
# cannot fix its PATH: systemd only applies environment.d values that
# are not already set, and the user manager always inherits a PATH —
# so 90-linuxbrew.conf's PATH is silently ignored (FILETAGGER_* etc.
# apply because nothing pre-sets them). Without the brew prefix,
# launcher activations of brew-installed apps (iron, patina) fail with
# "No such file or directory". Give the unit the full PATH directly.
COPY config/systemd/noctalia-path.conf /usr/lib/systemd/user/noctalia.service.d/path.conf
RUN systemctl enable niello-flatpak-setup 2>/dev/null || true

# ══════════════════════════════════════════════════════════════
# DEFAULT FLATPAK APPS — installed system-wide at build time so every
# fresh account has a baseline app set with zero post-install steps.
# Explicitly listed (no --if-not-exists needed; -y handles reinstall
# no-ops). Requires network access at build time to reach Flathub.
# ══════════════════════════════════════════════════════════════
RUN flatpak remote-add --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo && \
    flatpak install -y --system flathub \
    io.github.kolunmi.Bazaar \
    org.gnome.Calculator \
    org.gnome.Calendar \
    org.gnome.Snapshot \
    org.gnome.Characters \
    org.gnome.clocks \
    org.gnome.Connections \
    org.gnome.Contacts \
    org.gnome.baobab \
    org.gnome.SimpleScan \
    com.github.finefindus.eyedropper \
    org.fedoraproject.MediaWriter \
    org.gnome.font-viewer \
    org.gnome.Firmware \
    it.mijorus.gearlever \
    org.gimp.GIMP \
    io.github.flattool.Ignition \
    io.gitlab.adhami3310.Impression \
    org.gnome.Logs \
    org.gnome.Maps \
    io.missioncenter.MissionCenter \
    com.github.PintaProject.Pinta \
    it.mijorus.smile \
    org.libreoffice.LibreOffice \
    org.gnome.SoundRecorder \
    io.bassi.Amberol \
    io.github.plrigaux.sysd-manager \
    org.gnome.TextEditor \
    org.gnome.Totem \
    io.github.flattool.Warehouse \
    org.gnome.Weather \
    com.github.tchx84.Flatseal \
    org.gnome.Loupe \
    org.gnome.Papers \
    org.gnome.FileRoller \
    com.ranfdev.DistroShelf \
    org.gnome.DejaDup \
    org.equicord.equibop
# Bazaar is Niello's built-in Flatpak manager on EVERY variant
# (Gabriel, Dec 31, 2026). It sits in the shared list above, before
# any variant block, and no variant block removes Flatpaks — assert
# it anyway, in the HANDHELD block's prove-it idiom, so a future edit
# to the list cannot silently drop the store itself.
RUN test -d /var/lib/flatpak/app/io.github.kolunmi.Bazaar || { echo "ERROR: Bazaar (io.github.kolunmi.Bazaar) missing from the system Flatpak installation" >&2; exit 1; }
# NOTE: "extra-data" flatpaks are deliberately NOT baked in here.
# Apps like com.spotify.Client and com.visualstudio.code deliver
# their payload via an apply_extra script that runs in a bubblewrap
# sandbox, and bwrap cannot create user namespaces inside the image
# build — the install fails and takes the whole build with it (this
# broke every build from 1200f30 until they were moved out).
# niello-init installs extra-data apps per-user on first login
# instead, where the sandbox works. Do not add one back here.

# ══════════════════════════════════════════════════════════════
# DISTROBOX — podman-backed container tool + host command/app export.
# podman is the required backend; distrobox-export (bundled with the
# distrobox package) handles surfacing a container's binaries and
# .desktop entries onto the host so they behave like native apps.
# No extra permission flags are needed on the host side beyond having
# podman + distrobox installed — export works out of the box once a
# container is created and `distrobox-export --app <name>` (or
# `--bin <path>`) is run from inside it. Enabling the user-level podman
# socket so exported entries/binaries keep working across reboots
# without the user needing to manually start it first.
# ══════════════════════════════════════════════════════════════
RUN dnf install -y podman distrobox

RUN mkdir -p /etc/skel/.config/systemd/user/default.target.wants && \
    ln -sf /usr/lib/systemd/user/podman.socket \
        /etc/skel/.config/systemd/user/default.target.wants/podman.socket 2>/dev/null || true

# niello-networking.service deleted Dec 10, 2026: its multi-line
# ExecStart had unbalanced quoting, systemd called it a fatal unit
# error, and it never ran once (verified live: bad-setting, dead).
# NetworkManager and bluetooth were enabled and active without it.
# Enable them explicitly here instead of trusting presets, and do not
# wait for association at boot - consumers retry on their own.
RUN systemctl enable NetworkManager.service bluetooth.service

# ══════════════════════════════════════════════════════════════
# FILE MANAGER — keyboard-driven, Rust, fits ecosystem until
# Corten's frontend (Corten Patina) exists
# yazi is not packaged in Fedora/RPMFusion/Terra — install prebuilt
# binary directly from upstream GitHub releases instead.
# ══════════════════════════════════════════════════════════════
RUN curl -fsSL -o /tmp/yazi.zip \
    "https://github.com/sxyazi/yazi/releases/latest/download/yazi-x86_64-unknown-linux-gnu.zip" && \
    unzip -o /tmp/yazi.zip -d /tmp/yazi-extract && \
    install -m 755 /tmp/yazi-extract/*/yazi /usr/local/bin/yazi && \
    install -m 755 /tmp/yazi-extract/*/ya /usr/local/bin/ya && \
    rm -rf /tmp/yazi.zip /tmp/yazi-extract

# ══════════════════════════════════════════════════════════════
# GUI FILE MANAGER — Nemo (https://github.com/linuxmint/nemo),
# replacing SpaceFM (unmaintained since ~2016, wasn't cutting it).
# GTK-native, inherits Purple Haze via config/gtk-3.0 + gtk-4.0
# settings.ini automatically — no separate theming pass needed,
# unlike a Qt file manager (e.g. Dolphin) would require.
# ══════════════════════════════════════════════════════════════
RUN dnf install -y --skip-broken nemo

# ══════════════════════════════════════════════════════════════
# WEBKITGTK 6.0 — required by Iron (GTK4-native browser, built
# against the webkit6 crate / webkitgtk-6.0 API). This is a
# SEPARATE Fedora package from webkit2gtk4.1 (the GTK3-era API,
# already pulled in transitively by other packages) — Iron will
# fail at launch with "libwebkitgtk-6.0.so.4: cannot open shared
# object file" if only the 4.1 package is present.
# Baked into the base image here rather than left to rpm-ostree
# layering on the live system: layered packages require a reboot
# to take effect and are easy to forget/lose track of on an
# atomic system. Deliberately NOT --skip-broken — this is a hard
# requirement for Iron, not an optional extra, so the build
# should fail loudly if Fedora 44 ever renames/drops the package
# rather than silently shipping an image where Iron can't run.
# ══════════════════════════════════════════════════════════════
RUN dnf install -y webkitgtk6.0

# qutebrowser removed Dec 10, 2026: zero history, QtWebEngine weight,
# still the stale shipped MIME default while Iron is the real browser
# (Firefox Flatpak is the live backup). Defaults now point at Iron.

# grim/slurp/cliphist/swayidle/swaylock/swaybg removed Dec 10, 2026:
# Noctalia owns clipboard, lock, session and wallpaper; these had no
# keybinds, no units, zero history.

# ══════════════════════════════════════════════════════════════
# USB AUTOMOUNT / IMAGE VIEWER
# ══════════════════════════════════════════════════════════════
RUN dnf install -y udiskie
# imv removed Dec 10, 2026: zero history; Loupe Flatpak is the viewer.

# ══════════════════════════════════════════════════════════════
# FONTS — Nerd Font for Noctalia/Waybar icon glyphs
# ══════════════════════════════════════════════════════════════
RUN dnf install -y --skip-broken \
    google-noto-fonts-common \
    google-noto-sans-fonts

RUN mkdir -p /usr/share/fonts/nerd-fonts && \
    curl -fsSL -o /tmp/jbm.zip \
    https://github.com/ryanoasis/nerd-fonts/releases/latest/download/JetBrainsMono.zip && \
    unzip -o /tmp/jbm.zip -d /usr/share/fonts/nerd-fonts && \
    rm /tmp/jbm.zip && \
    fc-cache -f

# ── CAC Smart Card Support ───────────────────────────────────
RUN dnf install -y --skip-broken \
    pcsc-lite \
    pcsc-lite-ccid \
    pcsc-tools \
    opensc \
    nss-tools \
    p11-kit \
    p11-kit-server \
    openssl \
    unzip && \
    mkdir -p /etc/pkcs11/modules && \
    printf 'module: /usr/lib64/pkcs11/opensc-pkcs11.so\ncritical: no\n' \
        > /etc/pkcs11/modules/opensc.module

RUN mkdir -p /etc/opensc && \
    printf 'app default {\n    card_drivers = cac;\n    force_card_driver = cac;\n}\n' \
    > /etc/opensc/opensc.conf.new && \
    if [ -f /etc/opensc/opensc.conf ]; then \
        grep -q "force_card_driver" /etc/opensc/opensc.conf || \
        cat /etc/opensc/opensc.conf >> /etc/opensc/opensc.conf.new; \
    fi && \
    mv /etc/opensc/opensc.conf.new /etc/opensc/opensc.conf

RUN mkdir -p /etc/udev/rules.d && \
    printf '# CAC/PCSC smart card readers\n' \
    'SUBSYSTEM=="usb", ATTR{idVendor}=="04e6", ATTR{idProduct}=="e003", MODE="0660", GROUP="pcscd"\n' \
    'SUBSYSTEM=="usb", ATTR{idVendor}=="04e6", ATTR{idProduct}=="e004", MODE="0660", GROUP="pcscd"\n' \
    'SUBSYSTEM=="usb", ATTR{idVendor}=="04e6", ATTR{idProduct}*="*scr*", MODE="0660", GROUP="pcscd"\n' \
    'SUBSYSTEM=="usb", ATTR{idVendor}=="0dc3", MODE="0660", GROUP="pcscd"\n' \
    'SUBSYSTEM=="usb", ATTR{idVendor}=="0b97", ATTR{idProduct}=="7762", MODE="0660", GROUP="pcscd"\n' \
    'SUBSYSTEM=="usb", ATTR{idVendor}=="0b97", ATTR{idProduct}=="7761", MODE="0660", GROUP="pcscd"\n' \
    'SUBSYSTEM=="usb", ATTR{idVendor}=="1a34", MODE="0660", GROUP="pcscd"\n' \
    'SUBSYSTEM=="usb", ATTR{idVendor}=="0a5c", MODE="0660", GROUP="pcscd"\n' \
    'KERNEL=="pcsc*", SUBSYSTEM=="usbmisc", MODE="0660", GROUP="pcscd"\n' \
    > /etc/udev/rules.d/92-cac-reader.rules && \
    printf 'SUBSYSTEM=="usb", ENV{ID_SMARTCARD}=="1", MODE="0660", GROUP="pcscd"\n' \
    >> /etc/udev/rules.d/92-cac-reader.rules

RUN systemctl enable pcscd.service && \
    systemctl enable pcscd.socket 2>/dev/null || true

# No manual modutil -add OpenSC anywhere (proven Dec 10, 2026):
# Fedora NSS refuses it - modutil prompts that p11-kit is enabled,
# then fails rc 22 even with -force and a piped newline, because
# the p11-kit proxy already exposes OpenSC from
# /etc/pkcs11/modules/opensc.module (verified: p11-kit list-modules
# shows opensc, fresh NSSDBs carry p11-kit-proxy). The old build-time
# add had been failing silently behind a || true for months; making
# it loud failed CI, which is how this was found. The proxy is the
# registration.
RUN mkdir -p /etc/pki/nssdb && \
    if [ ! -f /etc/pki/nssdb/cert9.db ]; then \
        certutil -d sql:/etc/pki/nssdb -N --empty-password; \
    fi && \
    chmod 644 /etc/pki/nssdb/* && \
    chown -R root:root /etc/pki/nssdb

RUN printf 'export NSS_USE_SHARED_DB=1\nexport PKCS11_MODULE=/usr/lib64/opensc-pkcs11.so\n' \
    > /etc/profile.d/niello-cac.sh && \
    chmod +x /etc/profile.d/niello-cac.sh

# System CAC repair oneshot. The build-time NSSDB above never reaches
# existing machines (/etc is merged on bootc upgrade, and the old
# manual modutil was never the right mechanism anyway - see above). This root oneshot, ordered after
# multi-user.target, does the system work that used to wedge logins
# behind sudo in the user init pass.
COPY config/cac/niello-cac-system /usr/local/bin/niello-cac-system
COPY config/systemd/niello-cac-system.service /usr/lib/systemd/system/niello-cac-system.service
RUN chmod +x /usr/local/bin/niello-cac-system && systemctl enable niello-cac-system.service

# ── Shell Tooling + Python ───────────────────────────────────
# No starship here: niello-init installs it via Homebrew, and the
# F44 mirrors lost starship-1.27.0-3.fc44 on 2026-12-06 (two image
# builds failed with "All mirrors were tried" on that one RPM).
RUN dnf install -y \
    fzf \
    eza \
    bat \
    zoxide \
    ripgrep \
    python3 \
    python3-pip \
    dust
# Cut Dec 10, 2026 on history evidence (8,273 lines, no callers in live
# config or aktools; distrobox/brew on demand): btop, fd-find (rg is
# used, fd is not), python3-virtualenv (python3 -m venv is built in),
# tesseract + eng, poppler-utils, odt2txt, npm + pnpm (pnpm's only job
# was pake-cli, also cut; Node lives in distrobox), procs,
# uutils-coreutils (never put ahead of GNU), vim-common (neovim is the
# editor). Kept on evidence: pip (used), ripgrep, dust (sole disk tool),
# and the shell-critical fzf/eza/bat/zoxide - image copies only now,
# niello-init no longer brew-duplicates them.

# pake-cli cut Dec 10, 2026: tried, no app kept, sole reason pnpm existed.

RUN sed -i 's|^SHELL=.*|SHELL=/bin/zsh|' /etc/default/useradd 2>/dev/null || \
    echo 'SHELL=/bin/zsh' >> /etc/default/useradd

# ── Oh-My-Zsh + Powerlevel10k + Plugins ────────────────────
RUN git clone --depth=1 https://github.com/ohmyzsh/ohmyzsh.git /etc/skel/.oh-my-zsh

RUN git clone --depth=1 https://github.com/romkatv/powerlevel10k.git \
    /etc/skel/.oh-my-zsh/custom/themes/powerlevel10k

RUN git clone --depth=1 https://github.com/zsh-users/zsh-autosuggestions.git \
        /etc/skel/.oh-my-zsh/custom/plugins/zsh-autosuggestions && \
    git clone --depth=1 https://github.com/zsh-users/zsh-syntax-highlighting.git \
        /etc/skel/.oh-my-zsh/custom/plugins/zsh-syntax-highlighting && \
    git clone --depth=1 https://github.com/zsh-users/zsh-completions.git \
        /etc/skel/.oh-my-zsh/custom/plugins/zsh-completions

COPY config/zsh/p10k.zsh /etc/skel/.p10k.zsh
COPY config/zsh/zshrc    /etc/skel/.zshrc

# ── just recipes ─────────────────────────────────────────────
COPY config/just/justfile /etc/skel/justfile

# ── Opt-in 1Password setup ───────────────────────────────────
# Proprietary and personal, so never baked and never auto-installed:
# this is only the one-step recipe (official GUI + CLI together in the
# cli distrobox, host wrapper). The script header records why the
# Homebrew op cask must never be used — it is not setgid, the app
# rejects it, and its daemon poisons the shared socket.
COPY config/niello/niello-1password-setup /usr/local/bin/niello-1password-setup
RUN chmod +x /usr/local/bin/niello-1password-setup

# ── bootc Update Config ──────────────────────────────────────
# Pad update surface (P1-6): narrow passwordless sudo for the
# three bootc subcommands the handheld quick-settings panel
# drives. bootc has no polkit action (it checks for root
# directly), so polkit cannot authorize it; see the file header.
COPY config/sudoers/niello-bootc /etc/sudoers.d/20-niello-bootc
RUN chmod 0440 /etc/sudoers.d/20-niello-bootc
COPY config/systemd/bootc-fetch-wrapper.sh /usr/local/bin/bootc-fetch-wrapper.sh
COPY config/systemd/rpm-ostree-countme-wrapper.sh /usr/local/bin/rpm-ostree-countme-wrapper.sh
RUN chmod +x /usr/local/bin/bootc-fetch-wrapper.sh /usr/local/bin/rpm-ostree-countme-wrapper.sh && \
    mkdir -p /etc/systemd/system/bootc-fetch-apply-updates.service.d && \
    printf '[Service]\nExecStart=\nExecStart=/usr/local/bin/bootc-fetch-wrapper.sh\n' \
    > /etc/systemd/system/bootc-fetch-apply-updates.service.d/retry.conf && \
    mkdir -p /etc/systemd/system/rpm-ostree-countme.service.d && \
    printf '[Service]\nExecStart=\nExecStart=/usr/local/bin/rpm-ostree-countme-wrapper.sh\n' \
    > /etc/systemd/system/rpm-ostree-countme.service.d/retry.conf

# (No boot-time upgrade check: removed Dec 7, 2026 at Akinus21's
# direction. Updates are manual until his custom update app and
# service replace it. The image revision stamp above stays — the
# future updater can use it the same way.)

# ── Homebrew Update Timer ─────────────────────────────────────
COPY config/systemd/brew-update.service /etc/systemd/system/brew-update.service
COPY config/systemd/brew-update.timer  /etc/systemd/system/brew-update.timer
RUN systemctl enable brew-update.timer

# ── Native source builds, one layer, toolchain removed ──────────
# noctalia-greeter, noctalia v5.6.0, Duo Unix, wl-kbptr, and the
# pinned Flux/Apprentice attempts all compile in config/build/
# build-native.sh, in a single layer that removes meson/ninja/cmake/
# cargo/autotools and every -devel package before it ends, then proves
# with ldd that the shipped binaries still link. Before Dec 10, 2026
# these were nine RUN blocks and the whole toolchain (109 -devel
# packages live) shipped in the runtime image. gcc-c++/make/pkgconf
# stay until Homebrew source-build need is disproven.
#
# ── Fingerprint PAM module ─────────────────────────────────────
# The base image's authselect profile enables with-fingerprint, which
# writes pam_fprintd.so references into /etc/pam.d/system-auth and
# /etc/pam.d/fingerprint-auth — but nothing installs the module, so
# every PAM conversation (sudo, polkit) logged "PAM adding faulty
# module: pam_fprintd.so" and tried a nonexistent path before falling
# through to the password/Duo stack. Install fprintd + fprintd-pam
# (Fedora Workstation's default state) so the referenced module
# exists; with no fingerprint enrolled it stays inert.
RUN dnf install -y fprintd fprintd-pam

# ── Duo Unix — Duo Push as the primary sudo/polkit/login factor ──────────
# pam_duo (Duo Security's own PAM module, pinned release, built from the
# official source tarball) is wired as a SUFFICIENT first auth step in
# /etc/pam.d/sudo, /etc/pam.d/sudo-i and /etc/pam.d/polkit-1 (privilege
# escalation) and in /etc/pam.d/greetd and /etc/pam.d/login (greeter
# login and screen unlock — Noctalia's lock screen authenticates
# against the `login` PAM service, its build-time pam_service default,
# so unlock observes the login wiring; that service is shared with
# console VT logins, which therefore follow the same choice): a request
# fires a Duo Push, and approving it completes authentication with no
# password. If pam_duo fails (push denied, Duo unreachable), PAM falls
# through to the stock password stack — password is the fallback, never
# the primary. The shipped /etc/duo/pam_duo.conf is a TEMPLATE
# (failmode=secure + autopush=yes, placeholder keys): with placeholder
# keys pam_duo always fails, so an unprovisioned machine behaves exactly
# as stock. The real config (ikey/skey/host from a "Duo Unix" protected
# application in the Duo admin panel) is provisioned per-machine at
# /etc/duo/pam_duo.conf (root:root 0600) and is never committed anywhere.
# Fedora's polkit package ships its PAM service file as a vendor default
# at /usr/lib/pam.d/polkit-1 with no /etc/pam.d/polkit-1, so the build
# materializes the /etc override from the vendor file before editing it
# (same guard for greetd). The niello-settings CLI switches each group
# between duo/password (and none: passwordless sudo artifacts, or
# greetd autologin) per-machine. No [initial_session] is shipped in
# greetd's config — password stays the image default for login;
# autologin is a per-machine niello-settings choice.
COPY config/build/build-native.sh /tmp/build-native.sh
# Tongs source is vendored in the repo (config/build/tongs, mirrored
# from ~/workspace/niello-handheld/tongs) and compiled by
# build-native.sh only when HANDHELD=true.
COPY config/build/tongs/ /tmp/tongs-src/
# asus-ally-hid source is vendored in the repo (config/build/
# asus-ally-hid, Luke Jones's ROG Ally gamepad driver, pinned commit
# in its PROVENANCE.md) and compiled by build-native.sh, together
# with a guard-patched hid-asus, only when HANDHELD=true.
COPY config/build/asus-ally-hid/ /tmp/asus-ally-hid-src/
ARG HANDHELD=false
RUN HANDHELD=$HANDHELD bash /tmp/build-native.sh && rm -f /tmp/build-native.sh && rm -rf /tmp/tongs-src /tmp/asus-ally-hid-src

# ── Tool icon family ─────────────────────────────────────────
# Letter-mark icons derived from the Niello emblem (assets/icons/
# masters): Iron "I", Flux "F", Corten "C", Patina "P", Slag "S",
# Anvil "An", Apprentice "Ap", AKSprayPaint "Ak", Niello "N".
# Installed under each tool's desktop icon name; Iron answers to
# two names (the niello-init entry and the packaged entry).
COPY assets/icons/ /tmp/niello-icons/
RUN mkdir -p /usr/share/icons/hicolor/512x512/apps && \
    cp /tmp/niello-icons/iron.png /usr/share/icons/hicolor/512x512/apps/iron.png && \
    cp /tmp/niello-icons/iron.png /usr/share/icons/hicolor/512x512/apps/org.blueak.iron.png && \
    cp /tmp/niello-icons/flux.png /usr/share/icons/hicolor/512x512/apps/flux.png && \
    cp /tmp/niello-icons/corten.png /usr/share/icons/hicolor/512x512/apps/corten.png && \
    cp /tmp/niello-icons/patina.png /usr/share/icons/hicolor/512x512/apps/patina.png && \
    cp /tmp/niello-icons/slag.png /usr/share/icons/hicolor/512x512/apps/slag.png && \
    cp /tmp/niello-icons/anvil.png /usr/share/icons/hicolor/512x512/apps/anvil.png && \
    cp /tmp/niello-icons/apprentice.png /usr/share/icons/hicolor/512x512/apps/apprentice.png && \
    cp /tmp/niello-icons/akspraypaint.png /usr/share/icons/hicolor/512x512/apps/akspraypaint.png && \
    cp /tmp/niello-icons/niello.png /usr/share/icons/hicolor/512x512/apps/niello.png && \
    rm -rf /tmp/niello-icons

# ── Noctalia config ──────────────────────────────────────────
# config.toml / wallpaper.toml / user-templates.toml are auto-merged by
# Noctalia (every *.toml in the config dir, alphabetical).
#
# Akinus21/noctalia-plugins has been ported to the v5 format
# (plugin.toml manifest + Luau entry scripts). config/noctalia/
# plugins.toml registers the "Akinus" source and enables Niello's
# default plugins (niello-settings, spraypaint,
# niello-startup-manager, autofill, displays); Noctalia materializes them per-user from
# the source, and a user disabling one in Settings -> Plugins records
# a state override that wins over the shipped enable list.
RUN mkdir -p /etc/skel/.config/noctalia /etc/skel/.cache/noctalia
COPY config/noctalia/ /etc/skel/.config/noctalia/

# Homebrew's bin must be on the systemd user session PATH, not just
# in interactive shells (which source brew's shellenv). Without
# this, session processes — niri spawn-at-startup, Noctalia and
# its plugins — cannot find brew-installed tools such as
# akspraypaint or matugen by name.
COPY config/environment.d/ /etc/skel/.config/environment.d/

# ── Niello Noctalia templates ────────────────────────────────
# Clones Akinus21/noctalia-templates (github.com) into
# ~/.config/niello/noctalia-templates at build time. This is the
# reproducible pattern for baking templates into Niello going
# forward: this clone provides the raw <id>/template.toml +
# input files, and enabling one is just adding the matching
# [theme.templates.user.<id>] block to user-templates.toml
# (config/noctalia/user-templates.toml here) pointing at the
# relevant file under this clone. Only akspraypaint is enabled
# for now — future templates land in the same repo and just need
# their own block added below, no new clone step required.
# Fixed at whatever commit is HEAD at image build time; use
# `bootc upgrade` (which rebuilds the image) to pick up template
# updates, rather than a runtime git pull.
RUN git clone --depth=1 https://github.com/Akinus21/noctalia-templates.git \
    /etc/skel/.config/niello/noctalia-templates && \
    rm -rf /etc/skel/.config/niello/noctalia-templates/.git
# Overlay GTK3/4 theme templates (gtk3-theme/, gtk4-theme/) not yet in
# the upstream repo — copy from the local source tree. Once those land
# upstream, this COPY can be removed.
COPY config/niello/noctalia-templates/gtk3-theme \
     /etc/skel/.config/niello/noctalia-templates/gtk3-theme
COPY config/niello/noctalia-templates/gtk4-theme \
     /etc/skel/.config/niello/noctalia-templates/gtk4-theme

# ── greetd + noctalia-greeter setup ──────────────────────────────────────
RUN dnf install -y --skip-broken greetd || true && \
    mkdir -p /etc/greetd

# Create greeter user dirs. The greeter state dir is the standard
# /var/lib/noctalia-greeter: Noctalia's constrained appearance sync requires
# that exact location (it ignores NOCTALIA_GREETER_STATE_DIR), so it is not
# redirected into the greeter home.
RUN printf 'u greeter - "Greeter" /var/lib/greeter /usr/bin/nologin\nm greeter video\nm greeter input\nm greeter render\n' \
        > /usr/lib/sysusers.d/greeter.conf && \
    printf 'd /var/lib/greeter 0750 greeter greeter\nd /var/lib/noctalia-greeter 0750 greeter greeter\n' \
        > /usr/lib/tmpfiles.d/greeter.conf

# Create the standard greeter state dir (owned by greeter user)
RUN mkdir -p /var/lib/noctalia-greeter && \
    chown 955:955 /var/lib/noctalia-greeter && \
    chmod 0750 /var/lib/noctalia-greeter

# Declarative greeter config: Purple Haze palette (Synced scheme) + HiDPI.
# Root-owned and read-only for the greeter by design — greeter.toml is the
# admin layer and is never rewritten by appearance sync (sync.toml is).
COPY config/greetd/greeter.toml /var/lib/noctalia-greeter/greeter.toml

# PAM for greetd
RUN printf 'session required pam_systemd.so\n' >> /etc/pam.d/greetd

# niello-greeter (from the niello-settings release): greetd's
# default_session. It reads the login method niello-settings
# maintains — for duo it runs the greetd auth conversation itself
# so the Duo push fires with no keystroke at the machine; for
# every other method, and on any Duo failure, it execs the
# Noctalia greeter launch script below, unchanged.
RUN curl -fsSL -o /tmp/niello-settings.tar.gz \
      https://github.com/Akinus21/niello-settings/releases/download/v0.2.0/niello-settings-v0.2.0.tar.gz && \
    echo "489e21fd8f32d99de3efe6e9a8e03bbeb26c5959c36cb815d763b958f75d6d3f  /tmp/niello-settings.tar.gz" | sha256sum -c - && \
    tar -xzf /tmp/niello-settings.tar.gz -C /tmp && \
    install -m 0755 /tmp/niello-greeter /usr/local/bin/niello-greeter && \
    rm -f /tmp/niello-settings.tar.gz /tmp/niello-greeter /tmp/niello-settings

# greetd config: the method-aware niello-greeter is the default
# session; it hands over to the Noctalia greeter wrapper script
# whenever the login method is not duo.
RUN printf '[terminal]\nvt = 1\n\n[default_session]\ncommand = "/usr/local/bin/niello-greeter"\nuser = "greeter"\n' > /etc/greetd/config.toml

COPY config/greetd/noctalia-greeter-launch.sh /etc/greetd/noctalia-greeter-launch.sh
RUN chmod +x /etc/greetd/noctalia-greeter-launch.sh

RUN systemctl disable gdm 2>/dev/null || true
RUN systemctl enable greetd 2>/dev/null || true

# nirinit removed Dec 10, 2026: curl'd in, never invoked anywhere.

# ══════════════════════════════════════════════════════════════
# FIRST-BOOT USER CREATION WIZARD
# Root is locked (no password login). On first boot, if no real user
# exists yet, prompt to create one with sudo/wheel access before greetd
# starts. Safe to re-run — no-ops once a user exists or it has completed.
# Users can be created afterward as normal via `useradd`/`sudo useradd`.
# ══════════════════════════════════════════════════════════════
COPY config/niello-init/niello-firstboot.sh /usr/local/bin/niello-firstboot.sh
RUN chmod +x /usr/local/bin/niello-firstboot.sh

COPY config/systemd/niello-firstboot.service /etc/systemd/system/niello-firstboot.service
RUN systemctl enable niello-firstboot.service 2>/dev/null || true

# ── niello-init bootstrap ─────────────────────────────────────
COPY config/niello-init/niello-init /tmp/niello-init
RUN mkdir -p /usr/local/bin && \
    install -m 755 /tmp/niello-init /usr/local/bin/niello-init && \
    rm -f /tmp/niello-init

# ── System Updates Manager adapters ──────────────────────────
# Homebrew adapter for the tordex/system-updater Noctalia plugin
# (https://noctalia.dev/plugins/community/system-updater). This only
# delivers the adapter files — the plugin itself must be installed via
# Noctalia's plugin browser, and its `adapters_folder` setting pointed
# at ~/.config/niello/system-updater-adapters (that setting lives in
# Noctalia's GUI-managed settings.json, not something safe to inject
# here).
RUN mkdir -p /etc/skel/.config/niello/system-updater-adapters
COPY config/niello/system-updater-adapters/ /etc/skel/.config/niello/system-updater-adapters/
RUN chmod +x /etc/skel/.config/niello/system-updater-adapters/brew/check.py \
             /etc/skel/.config/niello/system-updater-adapters/brew/update.py

# niello-init is triggered via niello-init.service (login) and
# niello-init.timer (midnight nightly) — see below. Previously also
# triggered from /etc/zshenv and .zshrc, but zshenv fires on EVERY zsh
# invocation (every subshell, command substitution, prompt-theme helper —
# not just interactive logins), which caused many overlapping concurrent
# runs racing on a non-atomic lock check and at least one observed
# "Argument list too long" crash. Removed in favor of the systemd triggers
# only, which fire at controlled, predictable points.

COPY config/profile.d/PS1-fix.sh /etc/profile.d/PS1-fix.sh
RUN chmod +x /etc/profile.d/PS1-fix.sh

COPY config/niello-init/set-defaults.sh /etc/profile.d/niello-defaults.sh
RUN chmod +x /etc/profile.d/niello-defaults.sh

RUN mkdir -p /etc/skel/.config/systemd/user /etc/skel/.local/bin
COPY config/systemd/niello-init.service /etc/skel/.config/systemd/user/niello-init.service
COPY config/systemd/user/niello-init.timer /etc/skel/.config/systemd/user/niello-init.timer

# niello-init.service goes in graphical-session.target.wants ONLY,
# never default.target.wants: the unit is ordered
# After=graphical-session.target so the install pass can never block
# session startup (see the unit file; two live wedges, Dec 7 and
# Dec 10, 2026, came from the implicit Before=target ordering).
# Bake the enablement directly into skel — this is what `systemctl --user
# enable` actually does under the hood (create these symlinks). Without
# this, nothing starts niello-init.service on its own on a fresh account,
# since the self-enable logic lives inside the script itself, which
# nothing then triggers in the first place (chicken-and-egg).
RUN mkdir -p /etc/skel/.config/systemd/user/default.target.wants \
             /etc/skel/.config/systemd/user/timers.target.wants \
             /etc/skel/.config/systemd/user/graphical-session.target.wants && \
    ln -sf ../niello-init.service \
        /etc/skel/.config/systemd/user/graphical-session.target.wants/niello-init.service && \
    ln -sf ../niello-init.timer \
        /etc/skel/.config/systemd/user/timers.target.wants/niello-init.timer && \
    ln -sf ../noctalia.service \
        /etc/skel/.config/systemd/user/graphical-session.target.wants/noctalia.service && \
    ln -sf ../flux.service \
        /etc/skel/.config/systemd/user/graphical-session.target.wants/flux.service && \
    ln -sf ../flux-tray.service \
        /etc/skel/.config/systemd/user/graphical-session.target.wants/flux-tray.service && \
    ln -sf ../apprentice.service \
        /etc/skel/.config/systemd/user/graphical-session.target.wants/apprentice.service
COPY config/systemd/user/niello-keyring.service /etc/skel/.config/systemd/user/niello-keyring.service
COPY config/systemd/user/noctalia.service /etc/skel/.config/systemd/user/noctalia.service
COPY config/systemd/user/flux.service /etc/skel/.config/systemd/user/flux.service
COPY config/systemd/user/flux-tray.service /etc/skel/.config/systemd/user/flux-tray.service
COPY config/systemd/user/apprentice.service /etc/skel/.config/systemd/user/apprentice.service
COPY config/cac/cac-setup /etc/skel/.local/bin/cac-setup
RUN chmod +x /etc/skel/.local/bin/cac-setup

# ── Session units in the image, not only in skel ─────────────────
# The three units above also ship as image units in
# /usr/lib/systemd/user, globally enabled. Skel alone is not enough:
# a home that Niello's skel never seeded (a bootc switch from another
# OS, a restored home, a user created without skel) has no
# niello-init.service and no noctalia.service at all, so first-run
# provisioning never fires and the shell never starts — exactly the
# Ally's first boot on nightly-handheld (Dec 22, 2026, Bazzite
# carryover home). Tongs/wvkbd already ship as image units in
# /etc/systemd/user and worked on that same unseeded home. A copy in
# ~/.config/systemd/user still overrides these, so the skel copies
# above stay. niello-init.service's ordering contract
# (After=graphical-session.target, see the unit file) is untouched;
# the [Install] sections drive the enablement, same targets as the
# skel symlinks.
COPY config/systemd/niello-init.service /usr/lib/systemd/user/niello-init.service
COPY config/systemd/user/niello-init.timer /usr/lib/systemd/user/niello-init.timer
COPY config/systemd/user/noctalia.service /usr/lib/systemd/user/noctalia.service
RUN systemctl --global enable niello-init.service niello-init.timer noctalia.service && \
    test -f /usr/lib/systemd/user/niello-init.service && \
    test -f /usr/lib/systemd/user/niello-init.timer && \
    test -f /usr/lib/systemd/user/noctalia.service && \
    test -L /etc/systemd/user/graphical-session.target.wants/niello-init.service && \
    test -L /etc/systemd/user/graphical-session.target.wants/noctalia.service && \
    test -L /etc/systemd/user/timers.target.wants/niello-init.timer

# niello-init-boot.service deliberately removed — it ran niello-init as
# root, before display-manager.service (before any graphical session or
# XDG_RUNTIME_DIR setup), via fragile nested bash -c string interpolation,
# as a third uncoordinated trigger alongside niello-init.service and
# niello-init.timer. Fully redundant with those two, and the likely
# source of an observed "Argument list too long" crash.

# ── niri session + wayland sessions ──────────────────────────
RUN mkdir -p /usr/share/wayland-sessions
COPY config/wayland-sessions/niri.desktop /usr/share/wayland-sessions/niri.desktop
COPY config/niri/ /etc/skel/.config/niri/

# ── GTK theming (Eldritch) ────────────────────────────────────
RUN mkdir -p /etc/skel/.config/gtk-3.0 /etc/skel/.config/gtk-4.0
COPY config/gtk-3.0/settings.ini /etc/skel/.config/gtk-3.0/settings.ini
COPY config/gtk-4.0/settings.ini /etc/skel/.config/gtk-4.0/settings.ini

# ── Gaming (conditional) ─────────────────────────────────────
# GAMING carries no vendor GPU drivers (Niello Handheld spec
# Section 3.1, Dec 22, 2026): gamescope/mangohud/goverlay/gamemode,
# steam-devices, the Vulkan/Mesa stack and the gaming sysctls only.
# NVIDIA packaging lives in the NVIDIA block below so AMD handhelds
# and other GAMING consumers do not inherit NVIDIA drivers.
ARG GAMING=false
# mesa-vdpau-drivers-freeworld is deliberately NOT in the list: the
# name has no match in the Fedora 44 repos (RPMFusion dropped the
# VDPAU freeworld build when Mesa dropped VDPAU), and its presence
# was fatal — dnf5's --skip-broken does not cover unavailable
# packages (that is --skip-unavailable), so the whole transaction
# failed to resolve and the trailing || true (removed below) hid it.
# CI run 52140917996 (Dec 27, 2026, the build of the shipped
# 44.20261227.0 handheld image) shows this step installing NOTHING:
# gamemode, steam-devices, mangohud, goverlay, vulkan-tools,
# libva-utils and mesa-va-drivers were all silently absent from the
# image while the block's sysctl/group/marker side effects still
# ran. gamescope survived only because the HANDHELD block's
# InputPlumber install pulls it as a dependency. The rpm -q gate
# below fails the build if a core gaming package ever goes missing
# again — the same prove-it pattern as the HANDHELD block's
# test -x gates.
RUN if [ "$GAMING" = "true" ]; then \
        echo "GAMING=true — installing gaming packages..."; \
        dnf install -y --skip-broken \
            gamemode gamescope mangohud goverlay \
            vulkan-tools vulkan-loader mesa-vulkan-drivers \
            mesa-dri-drivers libva libva-utils mesa-va-drivers \
            steam-devices; \
        for pkg in gamemode steam-devices gamescope mangohud goverlay; do \
            rpm -q "$pkg" > /dev/null || { echo "ERROR: $pkg missing after GAMING install" >&2; exit 1; }; \
        done; \
        test -x /usr/bin/gamemoderun || { echo "ERROR: gamemoderun missing after GAMING install" >&2; exit 1; }; \
        # wine and lutris removed — lutris ships its own Wine; install lutris as Flatpak instead
        printf '# Gaming tweaks\nvm.max_map_count=2147483642\nkernel.split_lock_mitigate=0\n' > /etc/sysctl.d/99-gaming.conf; \
        groupadd -f gamemode; \
        touch /etc/niello-gaming; \
    fi

# ── NVIDIA (conditional) ─────────────────────────────────────
# NVIDIA=true carries the akmod-nvidia install and the NVIDIA
# Vulkan ICD generation, moved verbatim out of the GAMING block
# (Dec 22, 2026, Handheld spec Section 3.1). Set only by the
# NVIDIA workflow, which also sets GAMING=true.
ARG NVIDIA=false
RUN if [ "$NVIDIA" = "true" ]; then \
        echo "NVIDIA=true — installing NVIDIA packages..."; \
        dnf install -y --skip-broken akmod-nvidia xorg-x11-drv-nvidia-cuda || true; \
        printf '#!/bin/sh\nexport __NV_PRIME_RENDER_OFFLOAD=1\nexport __GLX_VENDOR_LIBRARY_NAME=nvidia\nexport VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/nvidia_icd.x86_64.json:/usr/share/vulkan/icd.d/nvidia_icd.i686.json\n' > /etc/profile.d/niello-nvidia-gaming.sh; \
        if [ -f /usr/lib64/libnvidia-vulkan.so.* ]; then \
            NVIDIA_VULKAN_LIB=$(ls /usr/lib64/libnvidia-vulkan.so.* 2>/dev/null | head -1); \
            NVIDIA_VULKAN_VERSION=$(echo "$NVIDIA_VULKAN_LIB" | sed 's/.*libnvidia-vulkan.so.\(.*\)/\1/'); \
            mkdir -p /etc/vulkan/icd.d /usr/share/vulkan/icd.d; \
            printf '{\n    "file_format_version": "1.0.0",\n    "ICD": {\n        "library_path": "/usr/lib64/libnvidia-vulkan.so.%s",\n        "api_version": "1.3.293",\n        "is_portability_driver": false\n    }\n}\n' "$NVIDIA_VULKAN_VERSION" > /etc/vulkan/icd.d/nvidia_icd.x86_64.json; \
            cp /etc/vulkan/icd.d/nvidia_icd.x86_64.json /usr/share/vulkan/icd.d/; \
            echo "Created NVIDIA Vulkan ICD for libnvidia-vulkan.so.${NVIDIA_VULKAN_VERSION}"; \
        fi; \
    fi

# ── Microsoft Surface (conditional) ─────────────────────────
# SURFACE=true swaps the stock Fedora kernel for the linux-surface
# kernel and adds the userspace pieces for touch and pen: iptsd (the
# Intel Precise Touch / Touch Host Controller daemon) and
# libwacom-surface. Only the surface kernel ships in this variant —
# the stock kernel packages are removed so /usr/lib/modules holds
# exactly one kernel and neither the bootloader nor the dracut step
# below can pick the wrong one. This block must stay ABOVE the
# Plymouth/dracut step, which builds the initramfs for whatever
# kernel remains in /usr/lib/modules.
# Touch modules: the F44 surface kernel ships ipts.ko, ithc.ko,
# i2c-hid*.ko and hid-multitouch.ko (verified in the repo metadata).
# Akinus21's Surface Pro 9 talks to its PixelSense panel through ITHC,
# not legacy IPTS. The dracut invocation below is --no-hostonly (a
# generic initramfs with all modules included) and no dracut config
# in this image omits drivers, so the touch modules are embedded
# without an explicit add_drivers list.
# iptsd needs no systemctl enable: its package's udev rules
# (50-iptsd.rules) match the touch hidraw device and pull in
# iptsd@<device>.service via SYSTEMD_WANTS — that mechanism ships
# with the package and works unchanged in a bootc image.
# surface-secureboot ships the linux-surface signing cert
# (/usr/share/surface-secureboot/surface.cer). The surface kernel is
# signed with the project key, not Fedora's, so on a Secure Boot
# machine the cert has to be enrolled once with mokutil before this
# kernel will boot — enrollment writes to firmware NVRAM, which no
# image build can do on the device's behalf.
COPY config/niri-surface/surface-display.kdl /usr/share/niello/surface-display.kdl
ARG SURFACE=false
RUN if [ "$SURFACE" = "true" ]; then \
        echo "SURFACE=true — installing linux-surface kernel..."; \
        curl -fsSL https://pkg.surfacelinux.com/fedora/linux-surface.repo -o /etc/yum.repos.d/linux-surface.repo && \
        dnf install -y --allowerasing kernel-surface iptsd libwacom-surface surface-secureboot && \
        dnf remove -y $(rpm -qa --queryformat '%{NAME}\n' | grep -Ex 'kernel(-core|-modules|-modules-core|-modules-extra)?' | sort -u) && \
        test "$(ls /usr/lib/modules | wc -l)" = "1" && \
        ls /usr/lib/modules | grep -q surface && \
        dnf install -y intel-media-driver libva-utils && \
        mkdir -p /usr/lib/environment.d && \
        printf 'LIBVA_DRIVER_NAME=iHD\n' > /usr/lib/environment.d/60-niello-surface.conf && \
        touch /etc/niello-surface && \
        mkdir -p /etc/skel/.config/niri && \
        cp /usr/share/niello/surface-display.kdl /etc/skel/.config/niri/surface-display.kdl; \
    fi
# intel-media-driver (Dec 10, 2026): the only VAAPI driver in the image
# was mesa-va-drivers-freeworld, which is AMD's - verified live, Iris Xe
# had no VA driver at all and GStreamer loaded 0 va features, so Iron/
# WebKitGTK software-decoded all video. iHD is set via environment.d in
# this variant only, so NVIDIA machines are untouched. Verify after
# boot: vainfo, and gst-inspect-1.0 va should list decoders.
# Display: surface-display.kdl (2880x1920@120.000, scale 2, VRR
# on-demand, eDP-1 only) goes to skel here; config.kdl includes it
# optionally, and niello-init installs it once for existing accounts
# when /etc/niello-surface exists. i915.enable_psr=0 is deliberately
# NOT baked: documented SP9 stutter fix, battery cost, A/B at 120 Hz
# with the user at the keyboard first.

# ── Niello Handheld (conditional) ────────────────────────────
# HANDHELD=true requires GAMING=true and fails loudly otherwise
# (Handheld spec Section 3.1). Everything handheld-specific is
# gated on this block or on the /etc/niello-handheld marker at
# runtime; the desktop, Surface and NVIDIA variants are untouched.
# Files are staged under /usr/share/niello/handheld and installed
# into their live locations by the RUN below, the same pattern as
# the Surface display config, so the COPY steps stay unconditional
# and inert on other variants.
COPY config/handheld/niri/handheld.kdl /usr/share/niello/handheld.kdl
COPY config/handheld/niri/tongs-chords.kdl /usr/share/niello/handheld/tongs-chords.kdl
COPY config/handheld/inputplumber/profiles/ /usr/share/niello/handheld/inputplumber-profiles/
COPY config/handheld/inputplumber/capability_maps/ally_type1.yaml /usr/share/niello/handheld/ally_type1.yaml
COPY config/handheld/hardware-devices.toml /usr/share/niello/handheld/hardware-devices.toml
COPY config/handheld/tongs-defaults.toml /usr/share/niello/handheld/tongs-defaults.toml
COPY config/noctalia-handheld/plugins.toml /usr/share/niello/handheld-plugins.toml
COPY config/handheld/systemd/ /usr/share/niello/handheld/systemd/
COPY config/handheld/niello-handheld-login.sh /usr/libexec/niello-handheld-login
COPY config/handheld/niello-wvkbd-retheme /usr/local/bin/niello-wvkbd-retheme
COPY config/handheld/power/sleep.conf /usr/share/niello/handheld/sleep.conf
COPY config/handheld/power/logind.conf /usr/share/niello/handheld/logind.conf
COPY config/handheld/udev/70-niello-handheld.rules /usr/share/niello/handheld/70-niello-handheld.rules
RUN chmod +x /usr/libexec/niello-handheld-login /usr/local/bin/niello-wvkbd-retheme
RUN if [ "$HANDHELD" = "true" ]; then \
        set -e; \
        echo "HANDHELD=true — installing handheld stack..."; \
        if [ "$GAMING" != "true" ]; then \
            echo "ERROR: HANDHELD=true requires GAMING=true" >&2; exit 1; \
        fi; \
        test -x /usr/bin/tongs || { echo "ERROR: Tongs missing (build-native HANDHELD gate failed)" >&2; exit 1; }; \
        dnf install -y --exclude=steam inputplumber-0.86.1 powerstation brightnessctl; \
        curl -fsSL -o /etc/yum.repos.d/charlieqle-wvkbd.repo https://copr.fedorainfracloud.org/coprs/charlieqle/wvkbd/repo/fedora-44/charlieqle-wvkbd-fedora-44.repo; \
        dnf install -y wvkbd-mobintl; \
        test -x /usr/bin/wvkbd-mobintl || { echo "ERROR: wvkbd-mobintl missing after COPR install" >&2; exit 1; }; \
        dnf install -y wtype; \
        test -x /usr/bin/wtype || { echo "ERROR: wtype missing after install" >&2; exit 1; }; \
        test -x /usr/bin/inputplumber || { echo "ERROR: inputplumber missing after install" >&2; exit 1; }; \
        test -x /usr/bin/powerstation || { echo "ERROR: powerstation missing after install" >&2; exit 1; }; \
        ! rpm -q steam > /dev/null 2>&1 || { echo "ERROR: native steam RPM present — handheld ships the Steam Flatpak only (spec 10.1); it arrives via InputPlumber's Recommends, excluded above" >&2; exit 1; }; \
        KVER="$(ls /usr/lib/modules | head -n1)"; \
        KV="${KVER%.x86_64}"; \
        dnf install -y "https://kojipkgs.fedoraproject.org/packages/kernel/${KV%%-*}/${KV#*-}/x86_64/kernel-modules-extra-${KV}.x86_64.rpm" || dnf install -y "kernel-modules-extra-${KV}"; \
        ls /usr/lib/modules/"${KVER}"/kernel/drivers/input/joystick/xpad.ko* > /dev/null || { echo "ERROR: xpad.ko missing after kernel-modules-extra install" >&2; exit 1; }; \
        systemctl enable inputplumber.service powerstation.service; \
        mkdir -p /usr/share/inputplumber/profiles; \
        cp /usr/share/niello/handheld/inputplumber-profiles/*.yaml /usr/share/inputplumber/profiles/; \
        cp /usr/share/niello/handheld/ally_type1.yaml /usr/share/inputplumber/capability_maps/ally_type1.yaml; \
        cp /usr/share/niello/handheld/systemd/tongs.service /etc/systemd/user/tongs.service; \
        cp /usr/share/niello/handheld/systemd/tongs-watchdog.service /etc/systemd/user/tongs-watchdog.service; \
        cp /usr/share/niello/handheld/systemd/wvkbd.service /etc/systemd/user/wvkbd.service; \
        cp /usr/share/niello/handheld/systemd/wvkbd-retheme.service /etc/systemd/user/wvkbd-retheme.service; \
        cp /usr/share/niello/handheld/systemd/wvkbd-retheme.path /etc/systemd/user/wvkbd-retheme.path; \
        systemctl --global enable tongs.service tongs-watchdog.service wvkbd.service wvkbd-retheme.path; \
        cp /usr/share/niello/handheld/systemd/niello-handheld-login.service /etc/systemd/system/niello-handheld-login.service; \
        systemctl enable niello-handheld-login.service; \
        cp /usr/share/niello/handheld/systemd/niello-hw-perms.service /etc/systemd/system/niello-hw-perms.service; \
        systemctl enable niello-hw-perms.service; \
        mkdir -p /etc/systemd/sleep.conf.d /etc/systemd/logind.conf.d; \
        cp /usr/share/niello/handheld/sleep.conf /etc/systemd/sleep.conf.d/niello-handheld.conf; \
        cp /usr/share/niello/handheld/logind.conf /etc/systemd/logind.conf.d/niello-handheld.conf; \
        cp /usr/share/niello/handheld/70-niello-handheld.rules /etc/udev/rules.d/70-niello-handheld.rules; \
        cp /usr/share/niello/handheld.kdl /etc/skel/.config/niri/handheld.kdl; \
        cp /usr/share/niello/handheld/tongs-chords.kdl /etc/skel/.config/niri/tongs-chords.kdl; \
        cp /usr/share/niello/handheld-plugins.toml /etc/skel/.config/noctalia/plugins.toml; \
        mkdir -p /etc/skel/.local/share/keyrings; \
        printf '[keyring]\ndisplay-name=Default keyring\nctime=%s\nmtime=0\nlock-on-idle=false\nlock-after=false\n' "$(date +%s)" > /etc/skel/.local/share/keyrings/Default_keyring.keyring; \
        printf 'Default_keyring\n' > /etc/skel/.local/share/keyrings/default; \
        chmod 700 /etc/skel/.local/share/keyrings; \
        chmod 600 /etc/skel/.local/share/keyrings/Default_keyring.keyring; \
        chmod 644 /etc/skel/.local/share/keyrings/default; \
        touch /etc/niello-handheld; \
    fi
# Keyring seed (handheld only, gap audit row 22): greetd autologin
# never runs a PAM password conversation, so pam_gnome_keyring.so in
# /etc/pam.d/greetd can neither create nor unlock a login keyring —
# the first app to touch the Secret Service made gnome-keyring
# D-Bus-activate gcr-prompter to demand a keyring password, stealing
# focus on a pad-driven console at every login (a gcr-prompter was
# still resident from the Dec 28 19:12 login when this was written).
# The desktop variant answers autologin with niello-init's
# once-per-session zenity unlock prompt; a console gets the standard
# autologin-console answer instead: a default keyring with an EMPTY
# password, which gnome-keyring stores unencrypted (the plaintext
# keyfile seeded above — exactly the file the daemon itself writes
# when the create dialog is accepted with blank password fields)
# and therefore unlocks silently, no prompt, ever. Verified on the
# Ally Dec 28, 2026 in a throwaway HOME: daemon started the
# niello-keyring.service way (plain --start), secret-tool
# store/lookup/clear round-trip all succeed, prompter never runs.
# Tradeoff: secrets later stored in this keyring sit UNENCRYPTED in
# ~/.local/share/keyrings on a single-user autologin handheld whose
# security boundary is the Noctalia lock screen, not disk
# encryption — anyone with the raw disk reads them, same as the
# session itself. That is the accepted Steam-Deck-class console
# tradeoff; the desktop image does NOT seed this (password logins
# there keep the PAM-unlocked encrypted login keyring). Skel only:
# an existing home's keyring is never touched — Gabriel's Ally
# already has a password-protected Default keyring with a stored
# item, which this cannot and must not migrate.
# InputPlumber pin (spec 6.2): v0.69.0 is the first release fixing
# CVE-2025-66005 and CVE-2025-14338 (SUSE audit of v0.67.0; the fix
# commits are in the v0.69.0 changelog); 0.86.1 is the current
# upstream stable (Dec 16, 2026) and the version Terra 44 carries.
# The exact-version install above fails the build if Terra moves
# past it, which is deliberate: the pin is reviewed, never floated.
# PowerStation is the hardware layer primary (spec 9.1, Terra
# 0.10.3); HHD is the documented fallback if the on-device M2
# checklist fails PowerStation. wvkbd has no Fedora package; the
# charlieqle/wvkbd COPR carries the Fedora 44 build of 0.19.4.
# wvkbd postmortem (Dec 22, 2026): nightly-handheld run 51173642831
# shipped without wvkbd-mobintl while reporting success. Two layers:
# (1) its log shows dnf5 rejecting the step outright — Unknown
# argument "copr" — because the dnf5 plugins package was never
# installed, and the failure was invisible because the old line
# chained the enable and the install with &&, and a non-final
# command in an && list is exempt from set -e. (2) Even with the
# plugin, `dnf copr enable` derives its chroot from /etc/os-release,
# and this image brands ID=niello (COPYd early, above) — the chroot
# would be niello-44-x86_64, which the COPR does not publish; the
# same derivation failure was observed on device with the hhd COPR.
# The install above therefore skips the plugin entirely and writes
# the COPR .repo file directly: it pins fedora-$releasever
# explicitly, immune to the image branding, and the test -x gates
# fail the build if any of the three handheld binaries is absent.
# kernel-modules-extra (xpad.ko for docked/generic Xbox pads) is
# installed for the EXACT shipped kernel: the Koji URL is primary
# because the live repos only carry the newest kernel build, and
# the bare package name would drag in a second kernel; the repo
# name-version form is the fallback, and the xpad gate fails loud.
# ROG Ally gamepad driver status (Dec 23, 2026): no hid-asus-rog
# driver exists in any public tree — that claim was checked and
# corrected Dec 22. What ships now is Luke Jones's standalone
# asus-ally-hid driver, vendored at config/build/asus-ally-hid
# (pinned commit in its PROVENANCE.md) and compiled in
# build-native.sh against the shipped kernel, together with a
# guard-patched hid-asus that no longer claims the Ally IDs
# (0b05:1abe / 0b05:1b4c), so the ally driver binds the pad.
# Stock hid-asus alone never gives a working gamepad: its Ally
# support is QUIRK_ROG_ALLY_XPAD, the MCU xpad-mode/suspend path —
# and the ROG_ALLY_MIN_MCU 319 constant in it is a suspend-warning
# threshold only, NOT a gate on gamepad support (an earlier note
# here claimed otherwise; it was wrong). Denis Benato's upstream
# series is this same driver being folded into hid-asus; it
# targets linux-next and does not apply to the shipped 7.3
# kernel, so the vendored driver carries the pad until Fedora's
# kernel picks the series up. Bazzite never shipped this driver
# (its patchwork removes the Ally quirk and relies on the MCU
# xpad-mode path). Do not substitute HHD: it hard-conflicts with
# inputplumber 0.86.1 at the packaging level.
# wvkbd follows the Noctalia theme via niello-wvkbd-retheme: the
# script reads the active palette out of colors.json and rewrites
# wvkbd's ExecStart drop-in with the palette colors; the
# wvkbd-retheme.path user unit reruns it on every palette change.
# Both were verified live on the Ally (Dec 22, 2026) before being
# baked in here.

# Corten is installed at first login via niello-init (brew_ensure "corten"),
# not baked into the image — Homebrew categorically refuses to run as root,
# and building it here duplicates what niello-init already does as the
# real logged-in user with a real $HOME. See niello-init's Homebrew section.

# ── Copy udiskie user service ──────────────────────────────────────
COPY config/systemd/user/niello-udiskie.service /etc/systemd/user/

# ── Plymouth boot splash ───────────────────────────────────────────
# Bluefin's approach: keep Fedora's stock splash and only replace the
# watermark image. bgrt and spinner are the same two-step theme with
# the same assets (bgrt.plymouth points ImageDir at the spinner dir);
# bgrt is Fedora's default and the variant that keeps the firmware
# (ACPI BGRT) logo on screen, with the theme's watermark.png shown
# below it — ublue's branding package ships nothing more than a
# watermark.png dropped into the spinner theme dir. The emblem here is
# circular-cropped with transparent corners so it sits cleanly as a
# watermark instead of a dark square tile. The initramfs is
# regenerated so the theme is actually embedded; without this step the
# prebuilt initramfs keeps the old theme.
# The custom niello two-step theme (config/plymouth/niello) never
# rendered on the target machine — plymouth fell back to the text
# splash even with label-pango.so and its full pango stack present in
# the initramfs (verified by lsinitrd on the booted 44.20261206.0
# image) — so its files stay installed but it is no longer the
# selected default.
COPY config/plymouth/niello/ /usr/share/plymouth/themes/niello/
COPY config/plymouth/spinner/watermark.png /usr/share/plymouth/themes/spinner/watermark.png
# --install label-pango.so: dracut's plymouth module bundles only the
# freetype label plugin, but plymouth (24.x) loads label-pango for the
# two-step theme's fonts — without it in the initramfs, two-step aborts
# and plymouth silently falls back to the text splash (diagnosed via a
# plymouth.debug boot, 2026-12-06: "Could not load module
# label-pango.so" → "Could not start default splash screen").
RUN plymouth-set-default-theme bgrt && \
    kver="$(ls /usr/lib/modules | head -n1)" && \
    dracut --no-hostonly --reproducible --force --add ostree \
      --install "/usr/lib64/plymouth/label-pango.so" \
      "/usr/lib/modules/${kver}/initramfs.img" "${kver}"

# ══════════════════════════════════════════════════════════════
# SELINUX RELABEL — files placed via curl/install (firmware, yazi, ya,
# nirinit) don't get correct SELinux contexts the way dnf-installed files
# do. Relabel explicitly so they aren't silently denied under enforcing.
# ══════════════════════════════════════════════════════════════
# Manually-placed binaries (yazi, etc.) still need a relabel pass — RPM-
# installed files (including the firmware packages above) get correct
# SELinux contexts automatically and don't need this.
RUN restorecon -Rv /usr/local/bin 2>/dev/null || true

# ── Cleanup ─────────────────────────────────────────────────
RUN dnf clean all && rm -rf /var/cache/dnf/*
