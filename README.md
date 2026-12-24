# griTTY

A lightweight, single-binary Rust terminal emulator built for X11 and Openbox.

## Features
- **Pane splitting & resizing** (`Ctrl+Shift+E` vertical, `Ctrl+Shift+O` horizontal, `Ctrl+Shift+W` close, `Ctrl+Shift+Arrows` focus, `Ctrl+Alt+Arrows` resize, independent per-pane selections, auto-closes on shell `exit`)
- **Scrollback & search** (configurable history cap, draggable scrollbar, `Shift+PgUp`/`PgDn`/`Home`/`End`, `Ctrl+Shift+F` live scrollback search, and smooth edge auto-scroll during selection)
- **X11 selection & clipboard** (highlight-to-copy + middle-click primary paste, double/triple-click selection, `Ctrl+Shift+C`/`V`, `Ctrl+Insert`/`Shift+Insert`, and bracketed paste mode)
- **Modern terminal protocols** (SGR mouse reporting for `htop`/`nvim`/`tmux` with `Shift+Click` selection bypass, `OSC 133` prompt jumping via `Ctrl+Shift+PgUp`/`PgDn`, `CSI u` enhanced keyboard protocol, `DECSTBM` scroll regions, and window focus reporting)
- **Rich text & multi-font fallback** (256-color & 24-bit TrueColor, Bold/Dim/Underline/Strikethrough attributes, `DECSCUSR` cursor styles, double-width Unicode/emoji alignment, and automatic symbol font fallbacks)
- **Built-in right-click context menu & clickable URLs** (`Ctrl + Left-Click` opens links in your browser)
- **Font zoom & live config reload** (`Ctrl++` / `Ctrl+-` / `Ctrl+0`, `Ctrl+Shift+R` hot-reloads `~/.config/gritty/gritty.toml` and `~/.Xresources`)
- **CLI compatibility** (`gritty -e <cmd>`, `gritty --working-directory <dir>`)

## Browser-Style Tabs (v1.8.0+)

griTTY includes a lightweight, toggleable browser-style tab bar that stays hidden by default to keep the terminal minimal until you need multiple workspaces. Each tab maintains its own independent binary split-pane layout, selection state, and title.

- **Toggle Tab Bar:** Right-click anywhere in the terminal and choose **Toggle Tab Bar**, or press `Ctrl+Shift+T` to open a new tab and reveal the bar automatically.
- **Tab Controls:** Click any tab pill to switch workspaces, click `+` to open a new tab, and click `×` or middle-click a tab to close it.
- **Double-Click Rename:** Double-click any tab (or right-click and select **Rename Tab**) to edit its label inline with auto-highlighting (`Enter` to save and lock the name, `Escape` to cancel, or submit an empty name to restore automatic shell titles).
- **Right-Click Pinning:** Right-click a tab and choose **Pin Tab** to dock it as a compact tab on the left side of the bar with close protection.
- **Tab Shortcuts:**
  - `Ctrl+Shift+T` — Open a new tab
  - `Ctrl+Tab` / `Ctrl+Shift+Tab` — Cycle forward / backward through tabs
  - `Ctrl+Shift+W` — Close the active pane (or close the tab if it is the last pane)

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
git clone https://github.com/jxllyroger/gritty.git
cd gritty
./install.sh
```
