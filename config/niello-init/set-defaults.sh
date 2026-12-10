#!/usr/bin/env bash
# set-defaults.sh — Declare XDG default applications for Niello
# Rewritten Dec 10, 2026: the old version still made qutebrowser the
# browser, yazi the file manager, imv the viewer, and grim the PNG
# handler, fighting Iron, Patina, and Loupe on every login. Directory
# handling is Patina's (niello-init sets it when its desktop entry
# exists); this script only owns browser and images, and only when the
# target desktop entry is actually present.

# Browser — Iron
if [[ -f "$HOME/.local/share/applications/iron.desktop" ]]; then
    xdg-mime default iron.desktop x-scheme-handler/http 2>/dev/null || true
    xdg-mime default iron.desktop x-scheme-handler/https 2>/dev/null || true
    xdg-mime default iron.desktop text/html 2>/dev/null || true
fi

# Images — Loupe (baked Flatpak)
for t in image/png image/jpeg image/gif image/webp; do
    xdg-mime default org.gnome.Loupe.desktop "$t" 2>/dev/null || true
done
