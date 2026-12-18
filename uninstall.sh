#!/usr/bin/env bash
set -euo pipefail

echo "==> Removing griTTY..."

if command -v update-alternatives >/dev/null 2>&1; then
    sudo update-alternatives --remove x-terminal-emulator /usr/local/bin/gritty 2>/dev/null || true
fi

sudo rm -f /usr/local/bin/gritty
rm -f "${HOME}/.local/share/icons/hicolor/48x48/apps/gritty.png"
rm -f "${HOME}/.local/share/applications/gritty.desktop"

gtk-update-icon-cache -f -t "${HOME}/.local/share/icons/hicolor" 2>/dev/null || true
update-desktop-database "${HOME}/.local/share/applications" 2>/dev/null || true

CFG_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/gritty"
if [[ -d "${CFG_DIR}" ]]; then
    read -rp "Remove config directory (${CFG_DIR})? [y/N] " ans
    if [[ "${ans,,}" == "y" ]]; then
        rm -rf "${CFG_DIR}"
        echo "==> Removed ${CFG_DIR}"
    fi
fi

echo "==> griTTY uninstalled."
