# griTTY

A lightweight, single-binary Rust terminal emulator built for X11 and Openbox.

## Features
- **Pane splitting** (`Ctrl+Shift+E` vertical, `Ctrl+Shift+O` horizontal, `Ctrl+Shift+W` close, auto-closes on shell `exit`)
- **Unlimited scrollback** with a draggable scrollbar (reclaimed on `clear`)
- **X11 selection & clipboard** (highlight-to-copy + middle-click primary paste, double/triple-click selection, `Ctrl+Shift+C`/`V`)
- **Built-in right-click context menu**
- **256-color & 24-bit TrueColor**, alternate-screen TUI support (`htop`, `nvim`, `less`), and dynamic window titles
- **Glyph caching & clickable URLs** (`Ctrl + Left-Click` opens links in your browser)
- **Font zoom** (`Ctrl++` / `Ctrl+-` / `Ctrl+0`)
- **Theming** via `~/.config/gritty/gritty.toml` with automatic `~/.Xresources` fallback
- **CLI compatibility** (`gritty -e <cmd>`, `gritty --working-directory <dir>`)

## Quick Install
```bash
git clone https://github.com
cd griTTY
./install.sh
```
