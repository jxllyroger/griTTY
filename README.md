# griTTY

A lightweight, single-binary Rust terminal emulator built for X11 and Openbox.

## Features
- **Pane splitting** (`Ctrl+Shift+E` vertical, `Ctrl+Shift+O` horizontal, `Ctrl+Shift+W` close, `Ctrl+Shift+Arrows` focus, auto-closes on shell `exit`)
- **Scrollback & search** (configurable history cap, draggable scrollbar, `Shift+PgUp`/`PgDn`/`Home`/`End`, `Ctrl+Shift+F` live scrollback search, and smooth edge auto-scroll during selection)
- **X11 selection & clipboard** (highlight-to-copy + middle-click primary paste, double/triple-click selection, `Ctrl+Shift+C`/`V`, `Ctrl+Insert`/`Shift+Insert`, and bracketed paste mode)
- **Modern terminal protocols** (SGR mouse reporting for `htop`/`nvim`/`tmux` with `Shift+Click` selection bypass, `OSC 133` prompt jumping via `Ctrl+Shift+PgUp`/`PgDn`, `CSI u` enhanced keyboard protocol, `DECSTBM` scroll regions, and window focus reporting)
- **Rich text & multi-font fallback** (256-color & 24-bit TrueColor, Bold/Dim/Underline/Strikethrough attributes, `DECSCUSR` cursor styles, double-width Unicode/emoji alignment, and automatic symbol font fallbacks)
- **Built-in right-click context menu & clickable URLs** (`Ctrl + Left-Click` opens links in your browser)
- **Font zoom & live config reload** (`Ctrl++` / `Ctrl+-` / `Ctrl+0`, `Ctrl+Shift+R` hot-reloads `~/.config/gritty/gritty.toml` and `~/.Xresources`)
- **CLI compatibility** (`gritty -e <cmd>`, `gritty --working-directory <dir>`)

## Configuration (`~/.config/gritty/gritty.toml`)
```toml
font_size = 16.0
padding = 8
scrollback_lines = 10000
cursor_style = "block" # block | bar | underline
# background = "#111318"
# foreground = "#e5e7eb"
# cursor = "#a1a1aa"
```

## Quick Install
```bash
git clone https://github.com
cd griTTY
./install.sh
```
