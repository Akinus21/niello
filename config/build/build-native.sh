#!/usr/bin/env bash
# build-native.sh — everything Niello compiles from source, in ONE
# image layer, with the toolchain removed before the layer ends.
#
# Why one layer (Dec 10, 2026): these were nine RUN blocks. The build
# deps (meson/ninja/cmake, autotools, 109 -devel packages live, 167 MB,
# /usr/include 92 MB) stayed in the runtime image forever, and removing
# them in a later layer would not have reclaimed the pull size. A full
# multi-stage build would also work but risks silently losing runtime
# libraries the -devel packages pulled in; here the runtime libraries
# stay exactly as they were, only headers and tools go, and ldd proves
# it at the end of the layer.
#
# Kept in runtime on purpose: gcc-c++, make, pkgconf (Homebrew source
# builds may need a compiler; cut only when that is disproven) — and
# glibc-devel + libstdc++-devel + libxcrypt-devel, the compiler's
# -devel requirement closure: gcc Requires glibc-devel, gcc-c++
# Requires libstdc++-devel, and glibc-devel Requires libxcrypt-devel.
# Sweeping any of them with the other -devel packages takes the
# compiler out as a reverse dependency (this actually happened,
# twice, see the removal block below).
set -euo pipefail

# ── Build deps: noctalia-greeter + noctalia + Duo + wl-kbptr ──────
# greetd/dbus-daemon/polkit/just in this list are runtime, not deps.
dnf install -y --skip-broken \
    meson ninja-build cmake gcc-c++ make cargo \
    autoconf automake bison flex libtool \
    wlroots-devel libinput-devel libEGL-devel mesa-libGLES-devel \
    freetype-devel fontconfig-devel cairo-devel pango-devel \
    harfbuzz-devel libxkbcommon-devel glib2-devel libwebp-devel \
    librsvg2-devel tomlplusplus-devel json-devel \
    greetd dbus-daemon polkit polkit-devel pkgconf-pkg-config \
    wayland-devel wayland-protocols-devel just \
    libsecret-devel libsodium-devel sdbus-cpp-devel pipewire-devel \
    wireplumber-devel pam-devel openssl-devel libcurl-devel \
    libjxl-devel libsndfile-devel libqalculate-devel libxml2-devel \
    md4c-devel libical-devel stb_image_resize2-devel \
    stb_image_write-devel jemalloc-devel

# ── noctalia-greeter ──────────────────────────────────────────────
git clone --depth=1 https://github.com/noctalia-dev/noctalia-greeter.git \
    /tmp/noctalia-greeter
cd /tmp/noctalia-greeter
meson setup build --prefix=/usr
ninja -C build
ninja -C build install
cd / && rm -rf /tmp/noctalia-greeter

# Runtime deps: noctalia-greeter (explicit, so the devel removal below
# can never take a library the greeter links)
dnf install -y --skip-broken \
    mesa-libGLES libxkbcommon cairo pango harfbuzz libwebp \
    librsvg2 greetd || true

# ── noctalia (v5, native C++/OpenGL ES, pinned tag) ──────────────
# Pinned to a release tag (not floating HEAD) so the shipped build is
# a known version — the [keybinds]/IPC surface in config/noctalia and
# config/niri is written against the v5.5-v5.6 docs. Bump deliberately.
git clone --depth=1 --branch v5.6.0 \
    https://github.com/noctalia-dev/noctalia.git /tmp/noctalia
cd /tmp/noctalia
just configure release
just build release
just install release
cd / && rm -rf /tmp/noctalia

# Runtime deps: noctalia
dnf install -y --skip-broken \
    libsecret libsodium sdbus-cpp pipewire wireplumber pam libcurl \
    libjxl libsndfile libqalculate libxml2 md4c libical jemalloc || true

# ── Duo Unix ──────────────────────────────────────────────────────
# The full rationale (PAM wiring, template config, per-machine
# provisioning, never committed keys) is in the Containerfile comment
# above the COPY of this script. This block is that build, unchanged.
curl -fsSL https://dl.duosecurity.com/duo_unix-2.4.0.tar.gz -o /tmp/duo_unix.tar.gz
tar -xzf /tmp/duo_unix.tar.gz -C /tmp
cd /tmp/duo_unix-2.4.0
./configure --with-pam=/usr/lib64/security --prefix=/usr --sysconfdir=/etc
make && make install
cd / && rm -rf /tmp/duo_unix-2.4.0 /tmp/duo_unix.tar.gz
mkdir -p /etc/duo
printf '[duo]\nikey = PROVISION_ME\nskey = PROVISION_ME\nhost = PROVISION_ME\nfailmode = secure\nautopush = yes\nprompts = 1\n' > /etc/duo/pam_duo.conf
chmod 600 /etc/duo/pam_duo.conf
test -f /usr/lib64/security/pam_duo.so
[ -f /etc/pam.d/polkit-1 ] || cp /usr/lib/pam.d/polkit-1 /etc/pam.d/polkit-1
[ -f /etc/pam.d/greetd ] || cp /usr/lib/pam.d/greetd /etc/pam.d/greetd
sed -i '1a auth sufficient pam_duo.so conf=/etc/duo/pam_duo.conf' \
    /etc/pam.d/sudo /etc/pam.d/sudo-i /etc/pam.d/polkit-1 \
    /etc/pam.d/greetd /etc/pam.d/login
grep -l pam_duo /etc/pam.d/sudo /etc/pam.d/sudo-i /etc/pam.d/polkit-1 \
    /etc/pam.d/greetd /etc/pam.d/login

# ── wl-kbptr (add-on: failure warns, never takes the image down) ──
if git clone --depth=1 --branch v0.4.1 \
        https://github.com/moverest/wl-kbptr.git /tmp/wl-kbptr \
    && cd /tmp/wl-kbptr && meson setup build --prefix=/usr \
    && ninja -C build && ninja -C build install; then
    cd / && rm -rf /tmp/wl-kbptr
else
    cd / && rm -rf /tmp/wl-kbptr
    echo "WARNING: wl-kbptr build failed - keyboard pointer will be unavailable"
fi

# ── Flux + Apprentice (pinned tags) ───────────────────────────────
# HONEST STATE, Dec 10, 2026: neither baked binary exists on the live
# machine and cargo was still installed — the old
# `build && ... && dnf remove cargo || true` chains failed somewhere
# and masked it, so the removal never ran either. The live versions
# come from Homebrew and are far newer. These attempts stay tolerant
# (a stale pinned tag must not block the OS image) but are loud now,
# and cargo is removed below regardless. Fix or delete the baked
# copies as their own decision; do not trust them until a build log
# shows them landing.
if git clone --depth=1 --branch v0.1.0 \
        https://github.com/Akinus21/flux.git /tmp/flux \
    && cd /tmp/flux && cargo build --release \
    && install -m 755 target/release/flux /usr/local/bin/flux; then
    echo "flux: baked binary installed"
else
    echo "WARNING: baked flux build failed - Homebrew flux is the live one"
fi
cd / && rm -rf /tmp/flux

if git clone --depth=1 --branch v0.0.1 \
        https://github.com/Akinus21/apprentice.git /tmp/apprentice \
    && cd /tmp/apprentice && cargo build --release \
    && install -m 755 target/release/apprentice /usr/local/bin/apprentice \
    && install -Dm 644 apprentice.desktop /usr/share/applications/apprentice.desktop \
    && install -Dm 644 apprentice.svg /usr/share/icons/hicolor/scalable/apps/apprentice.svg; then
    echo "apprentice: baked binary installed"
else
    echo "WARNING: baked apprentice build failed - Homebrew apprentice is the live one"
fi
cd / && rm -rf /tmp/apprentice

# ── Tongs (Niello Handheld only, core component: failure is fatal) ──
# Tongs is vendored in the niello repo (config/build/tongs) and built
# here because this layer owns the cargo toolchain. Unlike the
# flux/apprentice attempts above, a Tongs build failure on a
# HANDHELD image must fail the image: a handheld without its
# arbitration daemon is a misbuild (spec 3.1 fail-loud rule).
if [ "${HANDHELD:-false}" = "true" ]; then
    echo "HANDHELD=true: building Tongs from vendored source"
    cp -r /tmp/tongs-src /tmp/tongs
    # The Fedora base image ships /root/.cargo as a non-directory, so
    # every cargo build in this layer fails with "failed to create
    # directory /root/.cargo: File exists" (the flux/apprentice
    # attempts above tolerate it; Tongs must not). Give cargo a
    # private, writable CARGO_HOME instead.
    if ! (cd /tmp/tongs && CARGO_HOME=/tmp/cargo-home cargo build --release --locked); then
        echo "ERROR: Tongs cargo build failed; failing the handheld image" >&2
        exit 1
    fi
    install -m 755 /tmp/tongs/target/release/tongs /usr/bin/tongs
    test -x /usr/bin/tongs
    rm -rf /tmp/tongs /tmp/cargo-home
fi

# ── ASUS Ally HID (Niello Handheld only, core component: fatal) ───
# The ROG Ally gamepad (USB 0b05:1abe) speaks a vendor HID protocol
# that stock hid-asus only half-claims: QUIRK_ROG_ALLY_XPAD gives it
# the MCU suspend hack, not a gamepad, so the pad is dead under the
# shipped kernel. The full gamepad driver is Luke Jones's standalone
# asus-ally-hid, vendored in config/build/asus-ally-hid (pinned
# commit, see PROVENANCE.md there). Denis Benato's in-review
# upstream series is the same work being folded into hid-asus; it
# targets linux-next and does not apply to this kernel. Like Tongs,
# a failure here must fail the handheld image (spec 3.1 fail-loud).
#
# Two modules are built against the EXACT shipped kernel:
#   asus-ally-hid.ko — Jones's driver, upstream Makefile, built with
#     CONFIG_ASUS_ALLY_HID=m on the make line so its obj- line fires.
#   hid-asus.ko — the shipped kernel's own hid-asus.c (fetched from
#     the stable tree at the matching tag; Fedora's redhat patch
#     touches zero drivers/hid files, byte-identical for 7.3.10)
#     plus Jones's IS_REACHABLE guard patch, so hid-asus stops
#     claiming the Ally IDs and the ally driver binds instead.
# kernel-devel is installed for the exact kernel (Koji URL primary,
# repo name-version fallback — the Containerfile's
# kernel-modules-extra pattern) and swept out again by the -devel
# removal below; `patch` is removed at the end of this block.
if [ "${HANDHELD:-false}" = "true" ]; then
    echo "HANDHELD=true: building asus-ally-hid from vendored source"
    KVER="$(ls /usr/lib/modules | head -n1)"
    KV="${KVER%.x86_64}"
    KREL="${KV%%-*}"
    dnf install -y "https://kojipkgs.fedoraproject.org/packages/kernel/${KREL}/${KV#*-}/x86_64/kernel-devel-${KV}.x86_64.rpm" \
        || dnf install -y "kernel-devel-${KV}"
    dnf install -y patch
    KTREE="/usr/src/kernels/${KVER}"
    test -f "${KTREE}/Module.symvers" \
        || { echo "ERROR: kernel-devel tree incomplete at ${KTREE}" >&2; exit 1; }
    ALLYWORK=/tmp/ally-build
    rm -rf "$ALLYWORK" && mkdir -p "$ALLYWORK/tree/asus-ally-hid" "$ALLYWORK/hidasus"
    # Stock sources for the exact kernel version (stable tree tag).
    curl -fsSL -o "$ALLYWORK/tree/hid-ids.h" \
        "https://raw.githubusercontent.com/gregkh/linux/v${KREL}/drivers/hid/hid-ids.h"
    curl -fsSL -o "$ALLYWORK/hidasus/hid-asus.c" \
        "https://raw.githubusercontent.com/gregkh/linux/v${KREL}/drivers/hid/hid-asus.c"
    grep -qE "USB_DEVICE_ID_ASUSTEK_ROG_NKEY_ALLY[[:space:]]+0x1abe" "$ALLYWORK/tree/hid-ids.h" \
        || { echo "ERROR: fetched hid-ids.h lacks the ROG Ally ID" >&2; exit 1; }
    grep -q "QUIRK_ROG_ALLY_XPAD" "$ALLYWORK/hidasus/hid-asus.c" \
        || { echo "ERROR: fetched hid-asus.c is not the expected source" >&2; exit 1; }
    cp "$ALLYWORK/tree/hid-ids.h" "$ALLYWORK/hidasus/hid-ids.h"
    # Ally driver: vendored sources (build layout mirrors
    # drivers/hid: the driver dir sits next to hid-ids.h).
    cp /tmp/asus-ally-hid-src/*.c /tmp/asus-ally-hid-src/*.h \
       /tmp/asus-ally-hid-src/Makefile "$ALLYWORK/tree/asus-ally-hid/"
    make -C "$KTREE" M="$ALLYWORK/tree/asus-ally-hid" CONFIG_ASUS_ALLY_HID=m modules
    test -f "$ALLYWORK/tree/asus-ally-hid/asus-ally-hid.ko" \
        || { echo "ERROR: asus-ally-hid.ko was not produced" >&2; exit 1; }
    # Guarded hid-asus: apply Jones's guard, then build with the
    # ally driver marked module-reachable so the guard compiles the
    # Ally device IDs out of hid-asus's table.
    (cd "$ALLYWORK/hidasus" && patch -p1 --no-backup-if-mismatch \
        < /tmp/asus-ally-hid-src/hid-asus-ally-guard.patch)
    grep -q "IS_REACHABLE(CONFIG_ASUS_ALLY_HID)" "$ALLYWORK/hidasus/hid-asus.c" \
        || { echo "ERROR: ally guard missing after patch" >&2; exit 1; }
    printf 'obj-m := hid-asus.o\n' > "$ALLYWORK/hidasus/Makefile"
    make -C "$KTREE" M="$ALLYWORK/hidasus" KCFLAGS=-DCONFIG_ASUS_ALLY_HID_MODULE modules
    test -f "$ALLYWORK/hidasus/hid-asus.ko" \
        || { echo "ERROR: guarded hid-asus.ko was not produced" >&2; exit 1; }
    # Install both modules, replacing the stock hid-asus, in the
    # module format the shipped kernel itself uses. For xz that is
    # the kernel build system's own module compression
    # (scripts/Makefile.lib, cmd_xzmisc: --check=crc32
    # --lzma2=dict=1MiB) — NOT the xz defaults. Plain `xz -T0 -c`
    # emits a CRC64 check with an 8 MiB dictionary; userspace tools
    # (modinfo, kmod) read that fine, but the in-kernel module
    # decompressor (kernel/module/decompress.c on lib/xz) accepts
    # only the None/CRC32 integrity checks, so it rejects the
    # stream header outright (XZ_OPTIONS_ERROR, logged as
    # "decompression failed with status 6") and the module cannot
    # load at all. That defect shipped in the first ally image —
    # every gate below passed on it, because they all read the
    # module through userspace — and was caught only by a live
    # modprobe on the device (Dec 23, 2026). Compressing a stock
    # module's contents with the kernel's parameters reproduces
    # Fedora's stock .ko.xz byte-for-byte (verified Dec 23, 2026).
    MODDIR="/usr/lib/modules/${KVER}/kernel/drivers/hid"
    STOCK="$(basename "$(ls "$MODDIR"/hid-asus.ko* | head -n1)")"
    case "$STOCK" in
        *.ko.xz) EXT=xz ;; *.ko.zst) EXT=zst ;; *.ko.gz) EXT=gz ;; *) EXT=none ;;
    esac
    install_ko() {
        case "$EXT" in
            xz)  xz -T0 --check=crc32 --lzma2=dict=1MiB -c "$1" > "$MODDIR/$2.xz" ;;
            zst) zstd -q -f -c "$1" > "$MODDIR/$2.zst" ;;
            gz)  gzip -c "$1" > "$MODDIR/$2.gz" ;;
            *)   install -m 0644 "$1" "$MODDIR/$2" ;;
        esac
    }
    install_ko "$ALLYWORK/tree/asus-ally-hid/asus-ally-hid.ko" asus-ally-hid.ko
    rm -f "$MODDIR"/hid-asus.ko*
    install_ko "$ALLYWORK/hidasus/hid-asus.ko" hid-asus.ko
    depmod -a "$KVER"
    # Kernel-format gate: both installed modules must be in the
    # exact stream format the in-kernel module decompressor
    # accepts (see install_ko above). The modinfo-based gates
    # below cannot see this defect — userspace decompresses a
    # CRC64/8 MiB stream happily — so assert the two stream
    # properties that differ from stock: the integrity check must
    # be CRC32, and decoding must fit the stock decoder footprint
    # (a dict=1 MiB stream needs 2 MiB; the defective dict=8 MiB
    # format needs 9 MiB, so a 3 MiB decode memlimit separates
    # them with margin in both directions).
    check_ko_xz() {
        local f="$1" check
        check="$(xz --robot --list "$f" | grep '^file' | cut -f7)"
        if [ "$check" != "CRC32" ]; then
            echo "ERROR: $f has xz check '$check'; the in-kernel module decompressor accepts only CRC32" >&2
            exit 1
        fi
        if ! xz -dc --memlimit=3145728 "$f" > /dev/null; then
            echo "ERROR: $f does not decode within 3 MiB (dictionary larger than the stock 1 MiB module format)" >&2
            exit 1
        fi
    }
    if [ "$EXT" = "xz" ]; then
        check_ko_xz "$MODDIR/asus-ally-hid.ko.xz"
        check_ko_xz "$MODDIR/hid-asus.ko.xz"
    fi
    # Fail-loud gates: the ally module exists, claims the pad, and
    # carries the gamepad-mode marker; hid-asus no longer claims
    # the pad; the ally module's dependencies are in the tree.
    ALLYKO="$(ls "$MODDIR"/asus-ally-hid.ko* | head -n1)"
    modinfo -F alias "$ALLYKO" | grep -q "00001ABE" \
        || { echo "ERROR: asus-ally-hid does not claim the ROG Ally (0b05:1abe)" >&2; exit 1; }
    if modinfo -F alias "$MODDIR"/hid-asus.ko* | grep -q "00001ABE"; then
        echo "ERROR: hid-asus still claims the ROG Ally (guard not in effect)" >&2
        exit 1
    fi
    # No grep -q on the decompression stream: under pipefail, grep
    # exiting on first match SIGPIPEs the decompressor and the
    # pipeline reports failure even when the marker is present
    # (this false-fired twice in CI). Full-scan grep instead.
    case "$ALLYKO" in
        *.xz) xz -dc "$ALLYKO" ;; *.zst) zstd -dc "$ALLYKO" ;;
        *.gz) gzip -dc "$ALLYKO" ;; *) cat "$ALLYKO" ;;
    esac | grep -a "gamepad_modes_available" > /dev/null \
        || { echo "ERROR: ally gamepad marker missing from asus-ally-hid" >&2; exit 1; }
    [ -n "$(find "/usr/lib/modules/${KVER}/kernel" -name 'ff-memless.ko*' -print -quit)" ] \
        || { echo "ERROR: ff-memless (asus-ally-hid dependency) missing" >&2; exit 1; }
    [ -n "$(find "/usr/lib/modules/${KVER}/kernel" -name 'led-class-multicolor.ko*' -print -quit)" ] \
        || { echo "ERROR: led-class-multicolor (asus-ally-hid dependency) missing" >&2; exit 1; }
    echo "asus-ally-hid: installed for kernel ${KVER} (module format: ${EXT}, kernel compression parameters)"
    dnf remove -y patch
    rm -rf "$ALLYWORK"
fi

# ── Toolchain out, same layer ─────────────────────────────────────
# clean_requirements_on_remove=False is load-bearing: the runtime
# libraries the -devel packages pulled in must stay, because the
# binaries above are not RPM-tracked and dnf cannot see them.
# Dec 25, 2026 postmortem: glibc-devel and libstdc++-devel are EXCLUDED
# from this sweep. gcc Requires glibc-devel and gcc-c++ Requires
# libstdc++-devel, so removing them removed gcc/gcc-c++ as reverse
# dependencies — while make and pkgconf (no -devel deps) survived,
# which made the loss easy to miss. Without a system compiler,
# Homebrew refuses every formula that has no bottle ("Error: No
# developer tools installed"), and most akinus21/tap formulae are
# bottle-less prebuilt-binary installs (iron, patina, ingot,
# akspraypaint, niello-settings, dykem, apprentice). Gabriel's desktop
# only looked unaffected because its brew installs predated the
# Dec 10, 2026 toolchain removal and persist in /home/linuxbrew; the
# Ally's Bazzite-carryover home ran its first Niello brew pass under
# a compiler-less image and lost the whole app set.
# Dec 26, 2026: the first exclusion attempt (c47047c) used
# `grep -vxE 'glibc-devel|libstdc++-devel'` and still shipped
# libstdc++-devel to the sweep: in an ERE pattern the name's `++`
# are quantifiers, not literal plus signs, so the pattern never
# matches the literal package name. CI proved it — libstdc++-devel
# sat in the transaction's primary remove list, dnf took gcc-c++,
# gcc and glibc-devel with it as dependents, and the survival
# assertion below (correctly) failed all four variant builds.
# Fixed strings only here (grep -F), never a regex, for any name
# containing '+'.
# The exclusion must cover the compiler's whole -devel requirement
# closure, not just the two names gcc/gcc-c++ Require directly:
# glibc-devel itself Requires libxcrypt-devel (glibc.spec, f44:
# "Requires: libxcrypt-devel >= 4.0.0"), so a sweep that removes
# libxcrypt-devel still drags glibc-devel, then gcc, then gcc-c++
# out as dependents. That is exactly what the fixed-filter build
# (251d08e) did in CI — 107 -devel removed, libstdc++-devel safe,
# glibc-devel/gcc/gcc-c++ gone as dependents. Closure of the
# installed keep-set (gcc + gcc-c++), -devel members only, verified
# against the f44 specs: glibc-devel, libstdc++-devel,
# libxcrypt-devel. (gcc-plugin-devel would add gmp/mpfr/libmpc
# -devel, but it is not in this install set.)
DEVEL=$(rpm -qa --queryformat '%{NAME}\n' | grep -- '-devel$' \
    | grep -vxF -e glibc-devel -e libstdc++-devel -e libxcrypt-devel || true)
echo "Removing toolchain and $(echo "$DEVEL" | grep -c . || true) -devel packages"
# shellcheck disable=SC2086
dnf remove -y --setopt=clean_requirements_on_remove=False \
    meson ninja-build cmake cargo autoconf automake bison flex libtool \
    $DEVEL
dnf clean all
rm -rf /root/.cargo /var/cache/dnf/*

# ── Prove the removal broke nothing that ships ────────────────────
fail=0
for bin in /usr/local/bin/noctalia /usr/bin/noctalia-greeter \
           /usr/lib64/security/pam_duo.so; do
    if [ ! -e "$bin" ]; then
        echo "MISSING after toolchain removal: $bin"; fail=1; continue
    fi
    if ldd "$bin" 2>/dev/null | grep -q 'not found'; then
        echo "UNRESOLVED libraries in $bin:"; ldd "$bin" | grep 'not found'
        fail=1
    else
        echo "ok: $bin links clean"
    fi
done
for bin in /usr/bin/wl-kbptr /usr/local/bin/flux /usr/local/bin/apprentice /usr/bin/tongs; do
    [ -e "$bin" ] && { ldd "$bin" 2>/dev/null | grep -q 'not found' \
        && { echo "UNRESOLVED libraries in $bin"; fail=1; } \
        || echo "ok: $bin links clean"; }
done
rpm -q meson cmake cargo 2>&1 | grep -q 'not installed' \
    && echo "ok: meson/cmake/cargo gone" || true
# The kept compiler must SURVIVE the sweep (Dec 25, 2026: it did not —
# see the removal block). Fail the build loudly rather than shipping
# another image whose Homebrew cannot install bottle-less formulae.
for bin in /usr/bin/gcc /usr/bin/g++ /usr/bin/make; do
    if [ -x "$bin" ]; then
        echo "ok: $bin kept for Homebrew source builds"
    else
        echo "MISSING after toolchain removal: $bin (Homebrew will refuse bottle-less formulae)"; fail=1
    fi
done
echo "Remaining -devel packages: $(rpm -qa | grep -c -- -devel || true)"
exit "$fail"
