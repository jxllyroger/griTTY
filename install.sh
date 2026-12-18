#!/usr/bin/env bash
set -euo pipefail

echo "==> Building griTTY (release)..."
cargo build --release

echo "==> Installing binary to /usr/local/bin/gritty..."
sudo install -m 755 target/release/gritty /usr/local/bin/gritty

echo "==> Installing desktop entry and icon..."
ICON_DIR="${HOME}/.local/share/icons/hicolor/48x48/apps"
APP_DIR="${HOME}/.local/share/applications"
mkdir -p "${ICON_DIR}" "${APP_DIR}"

python3 - << 'PY'
import os, struct, zlib

w, h = 48, 48
raw = bytearray()
for y in range(h):
    raw.append(0)
    for x in range(w):
        border = x < 3 or x >= w - 3 or y < 3 or y >= h - 3
        chev = (10 <= x <= 19) and (abs(y - 24) == abs(x - 19))
        bar = (30 <= y <= 33) and (23 <= x <= 36)
        col = (0x71, 0x71, 0x7a, 0xff) if border else \
              (0xa1, 0xa1, 0xaa, 0xff) if chev else \
              (0xe5, 0xe7, 0xeb, 0xff) if bar else \
              (0x11, 0x13, 0x18, 0xff)
        raw.extend(col)

def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xffffffff)

png = b"\x89PNG\r\n\x1a\n" + \
      chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)) + \
      chunk(b"IDAT", zlib.compress(bytes(raw), 9)) + \
      chunk(b"IEND", b"")

out = os.path.expanduser("~/.local/share/icons/hicolor/48x48/apps/gritty.png")
with open(out, "wb") as f:
    f.write(png)
PY

cp /usr/share/icons/hicolor/index.theme "${HOME}/.local/share/icons/hicolor/" 2>/dev/null || true
gtk-update-icon-cache -f -t "${HOME}/.local/share/icons/hicolor" 2>/dev/null || true

cat << 'DESKTOP' > "${APP_DIR}/gritty.desktop"
[Desktop Entry]
Type=Application
Name=griTTY
Comment=Lightweight Rust terminal emulator for X11
Exec=gritty
Icon=gritty
Terminal=false
Categories=System;TerminalEmulator;
StartupWMClass=gritty
DESKTOP

update-desktop-database "${APP_DIR}" 2>/dev/null || true

if command -v update-alternatives >/dev/null 2>&1; then
    if [[ "$(readlink -f /usr/bin/x-terminal-emulator 2>/dev/null)" == "/usr/local/bin/gritty" ]]; then
        echo "==> griTTY is already set as default x-terminal-emulator."
    else
        read -rp "Set griTTY as default x-terminal-emulator? [y/N] " ans
        if [[ "${ans,,}" == "y" ]]; then
            sudo update-alternatives --install /usr/bin/x-terminal-emulator x-terminal-emulator /usr/local/bin/gritty 60
            sudo update-alternatives --set x-terminal-emulator /usr/local/bin/gritty
        fi
    fi
fi

echo "==> Done! Launch 'griTTY' from your application menu or run 'gritty'."
