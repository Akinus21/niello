#!/bin/sh
# Niello Handheld login story (spec 4.2): greetd autologin into the
# niri session for the primary human user, with the Noctalia lock
# as the security boundary. Runs as root before greetd, only on
# handheld images (/etc/niello-handheld gates the unit).
#
# Idempotent: once an [initial_session] exists in the greetd
# config, this script changes nothing, so a per-machine choice made
# with niello-settings afterwards is never stomped.
set -eu
CONF=/etc/greetd/config.toml
[ -f "$CONF" ] || exit 0
if grep -q '^\[initial_session\]' "$CONF"; then
    exit 0
fi
# Primary human user: lowest uid >= 1000 with a real shell.
USER_NAME=$(getent passwd | awk -F: '$3 >= 1000 && $3 < 60000 && $7 !~ /nologin|false/ {print $1; exit}')
[ -n "$USER_NAME" ] || exit 0
cat >> "$CONF" <<EOS

[initial_session]
command = "niri-session"
user = "$USER_NAME"
EOS
