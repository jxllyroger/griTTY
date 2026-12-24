use arboard::{Clipboard, GetExtLinux, LinuxClipboardKind, SetExtLinux};
use fontdue::{Font, FontSettings, Metrics};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde::Deserialize;
use softbuffer::{Context, Surface};
use std::{
    collections::{HashMap, VecDeque},
    env, fs,
    io::{Read, Write},
    num::NonZeroU32,
    path::PathBuf,
    process::Command,
    rc::Rc,
    sync::{atomic::{AtomicBool, Ordering}, mpsc::{self, SyncSender}, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use vte::{Params, Parser, Perform};
use winit::{
    application::ApplicationHandler,
    event::{ElementState, Modifiers, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    keyboard::{Key, NamedKey},
    window::{CursorIcon, Icon, Window, WindowId},
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_BG: u32 = 0x111318;
const DEFAULT_FG: u32 = 0xe5e7eb;
const DEFAULT_CURSOR: u32 = 0xa1a1aa;
const DEFAULT_ANSI: [u32; 16] = [
    0x1e2028, 0xef4444, 0x22c55e, 0xeab308,
    0x3b82f6, 0xa855f7, 0x06b6d4, 0xd1d5db,
    0x6b7280, 0xf87171, 0x4ade80, 0xfacc15,
    0x60a5fa, 0xc084fc, 0x22d3ee, 0xffffff,
];

#[derive(Clone, Default)]
struct LaunchOpts {
    workdir: Option<PathBuf>,
    exec_cmd: Option<Vec<String>>,
}

fn parse_cli() -> LaunchOpts {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut opts = LaunchOpts::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "griTTY {VERSION} - Lightweight Rust terminal emulator\n\n\
                     USAGE:\n  gritty [OPTIONS] [-e COMMAND [ARGS...]]\n\n\
                     OPTIONS:\n  \
                       -e, --command CMD...       Execute command instead of default shell\n  \
                       --working-directory DIR    Start shell in DIR\n  \
                       -h, --help                 Show this help message\n  \
                       -v, --version              Show version\n\n\
                     SHORTCUTS:\n  \
                       Ctrl+Shift+E / O           Split vertical / horizontal\n  \
                       Ctrl+Shift+W               Close active pane\n  \
                       Ctrl+Shift+Arrows          Focus adjacent pane\n  \
                       Ctrl+Shift+C / V           Copy / Paste clipboard\n  \
                       Ctrl+Shift+R               Reload config & theme\n  \
                       Ctrl++ / Ctrl+- / Ctrl+0   Zoom font in / out / reset"
                );
                std::process::exit(0);
            }
            "-v" | "--version" => {
                println!("griTTY {VERSION}");
                std::process::exit(0);
            }
            "--working-directory" | "-d" if i + 1 < args.len() => {
                opts.workdir = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "-e" | "--command" if i + 1 < args.len() => {
                opts.exec_cmd = Some(args[i + 1..].to_vec());
                break;
            }
            _ => {}
        }
        i += 1;
    }
    opts
}

#[derive(Clone, Copy, PartialEq)]
enum CursorStyle {
    Block,
    Underline,
    Bar,
}

impl CursorStyle {
    fn from_str(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "bar" | "beam" | "line" => CursorStyle::Bar,
            "underline" | "under" => CursorStyle::Underline,
            _ => CursorStyle::Block,
        }
    }
}

#[derive(Deserialize, Default)]
struct RawConfig {
    font_size: Option<f32>,
    font_path: Option<String>,
    padding: Option<usize>,
    scrollback_lines: Option<usize>,
    cursor_style: Option<String>,
    background: Option<String>,
    foreground: Option<String>,
    cursor: Option<String>,
    palette: Option<Vec<String>>,
}

#[derive(Clone)]
struct Theme {
    font_size: f32,
    base_font_size: f32,
    font_path: Option<String>,
    padding: usize,
    scrollback_lines: usize,
    cursor_style: CursorStyle,
    bg: u32,
    fg: u32,
    cursor: u32,
    ansi: [u32; 16],
}

fn parse_hex(s: &str) -> Option<u32> {
    let clean = s.trim().trim_start_matches('#').trim_start_matches("0x");
    if clean.len() == 6 {
        u32::from_str_radix(clean, 16).ok()
    } else {
        None
    }
}

fn load_xresources() -> HashMap<String, u32> {
    let mut map = HashMap::new();
    if let Ok(out) = Command::new("xrdb").arg("-query").output() {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some((k, v)) = line.split_once(':') {
                if let Some(col) = parse_hex(v) {
                    if let Some(key) = k.trim().rsplit('.').next() {
                        map.insert(key.to_lowercase(), col);
                    }
                }
            }
        }
    }
    map
}

fn load_theme() -> Theme {
    let xres = load_xresources();
    let mut theme = Theme {
        font_size: 16.0,
        base_font_size: 16.0,
        font_path: None,
        padding: 8,
        scrollback_lines: 10_000,
        cursor_style: CursorStyle::Block,
        bg: *xres.get("background").unwrap_or(&DEFAULT_BG),
        fg: *xres.get("foreground").unwrap_or(&DEFAULT_FG),
        cursor: *xres.get("cursorcolor").unwrap_or(&DEFAULT_CURSOR),
        ansi: DEFAULT_ANSI,
    };
    for i in 0..16 {
        if let Some(&c) = xres.get(&format!("color{i}")) {
            theme.ansi[i] = c;
        }
    }

    let cfg_dir = env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(env::var("HOME").unwrap_or_default()).join(".config")
        })
        .join("gritty");
    let cfg_file = cfg_dir.join("gritty.toml");

    if !cfg_file.exists() {
        let _ = fs::create_dir_all(&cfg_dir);
        let sample = concat!(
            "# griTTY Terminal Config (overrides ~/.Xresources)\n",
            "font_size = 16.0\n",
            "padding = 8\n",
            "scrollback_lines = 10000\n",
            "# cursor_style = \"block\" # block | bar | underline\n",
            "# background = \"#111318\"\n",
            "# foreground = \"#e5e7eb\"\n",
            "# cursor = \"#a1a1aa\"\n",
        );
        let _ = fs::write(&cfg_file, sample);
    }

    if let Ok(text) = fs::read_to_string(&cfg_file) {
        if let Ok(raw) = toml::from_str::<RawConfig>(&text) {
            if let Some(fs) = raw.font_size {
                let clamped = fs.clamp(8.0, 48.0);
                theme.font_size = clamped;
                theme.base_font_size = clamped;
            }
            if raw.font_path.is_some() {
                theme.font_path = raw.font_path;
            }
            if let Some(p) = raw.padding {
                theme.padding = p.min(64);
            }
            if let Some(sb) = raw.scrollback_lines {
                theme.scrollback_lines = sb;
            }
            if let Some(cs) = raw.cursor_style.as_deref() {
                theme.cursor_style = CursorStyle::from_str(cs);
            }
            if let Some(c) = raw.background.as_deref().and_then(parse_hex) {
                theme.bg = c;
            }
            if let Some(c) = raw.foreground.as_deref().and_then(parse_hex) {
                theme.fg = c;
            }
            if let Some(c) = raw.cursor.as_deref().and_then(parse_hex) {
                theme.cursor = c;
            }
            if let Some(pal) = raw.palette {
                for (i, hex) in pal.iter().take(16).enumerate() {
                    if let Some(c) = parse_hex(hex) {
                        theme.ansi[i] = c;
                    }
                }
            }
        }
    }
    theme
}

fn color_256(idx: u16, ansi: &[u32; 16]) -> u32 {
    match idx {
        0..=15 => ansi[idx as usize],
        16..=231 => {
            let n = idx - 16;
            let r = if n / 36 == 0 { 0 } else { (n / 36) * 40 + 55 } as u32;
            let g = if (n % 36) / 6 == 0 { 0 } else { ((n % 36) / 6) * 40 + 55 } as u32;
            let b = if n % 6 == 0 { 0 } else { (n % 6) * 40 + 55 } as u32;
            (r << 16) | (g << 8) | b
        }
        232..=255 => {
            let v = ((idx - 232) * 10 + 8) as u32;
            (v << 16) | (v << 8) | v
        }
        _ => ansi[7],
    }
}

fn rgb_u32(r: u16, g: u16, b: u16) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[derive(Clone, Copy)]
struct Cell {
    ch: char,
    fg: u32,
    bg: u32,
    attrs: u8,
}

fn char_width(ch: char) -> usize {
    let u = ch as u32;
    if u < 0x1100 {
        return 1;
    }
    if matches!(
        u,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23EC | 0x23F0 | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615 | 0x2648..=0x2653 | 0x267F | 0x2693 | 0x26A1
            | 0x26AA..=0x26AB | 0x26BD..=0x26BE | 0x26C4..=0x26C5 | 0x26CE | 0x26D4
            | 0x26EA | 0x26F2..=0x26F3 | 0x26F5 | 0x26FA | 0x26FD | 0x2705
            | 0x270A..=0x270B | 0x2728 | 0x274C | 0x274E | 0x2753..=0x2755 | 0x2757
            | 0x2795..=0x2797 | 0x27B0 | 0x27BF
            | 0x2934..=0x2935
            | 0x2B05..=0x2B07
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x2E80..=0x303E
            | 0x3040..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F000..=0x1FAFF
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    ) {
        2
    } else {
        1
    }
}

struct TermState {
    cols: usize,
    rows: usize,
    grid: Vec<Vec<Cell>>,
    alt_grid: Option<Vec<Vec<Cell>>>,
    saved_cursor: (usize, usize),
    scroll_top: usize,
    scroll_bottom: usize,
    scrollback: VecDeque<Vec<Cell>>,
    scroll_offset: usize,
    cx: usize,
    cy: usize,
    fg: u32,
    bg: u32,
    inverse: bool,
    attrs: u8,
    focus_events: bool,
    bracketed_paste: bool,
    app_cursor: bool,
    main_cursor: (usize, usize),
    reply: Vec<u8>,
    last_char: Option<char>,
    cursor_visible: bool,
    cursor_style: CursorStyle,
    title: Option<String>,
    bell_until: Option<Instant>,
    mouse_mode: u16,
    mouse_sgr: bool,
    prompt_rows: VecDeque<usize>,
    kitty_kbd_stack: Vec<u16>,
    theme: Theme,
}

impl TermState {
    fn kitty_kbd_flags(&self) -> u16 {
        self.kitty_kbd_stack.last().copied().unwrap_or(0)
    }

    fn blank(&self) -> Cell {
        Cell { ch: ' ', fg: self.theme.fg, bg: self.theme.bg, attrs: 0 }
    }

    fn new(cols: usize, rows: usize, theme: Theme) -> Self {
        let blank = Cell { ch: ' ', fg: theme.fg, bg: theme.bg, attrs: 0 };
        let (fg, bg, cursor_style) = (theme.fg, theme.bg, theme.cursor_style);
        Self {
            cols,
            rows,
            grid: vec![vec![blank; cols]; rows],
            alt_grid: None,
            saved_cursor: (0, 0),
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            scrollback: VecDeque::new(),
            scroll_offset: 0,
            cx: 0,
            cy: 0,
            fg,
            bg,
            inverse: false,
            attrs: 0,
            focus_events: false,
            bracketed_paste: false,
    app_cursor: false,
    main_cursor: (0, 0),
    reply: Vec::new(),
            last_char: None,
            cursor_visible: true,
            cursor_style,
            bell_until: None,
            mouse_mode: 0,
            mouse_sgr: false,
            prompt_rows: VecDeque::new(),
            kitty_kbd_stack: Vec::new(),
            title: None,
            theme,
        }
    }

    fn visible_to_abs(&self, vis_row: usize) -> usize {
        let sb = if self.alt_grid.is_some() { 0 } else { self.scrollback.len() };
        (sb + vis_row).saturating_sub(self.scroll_offset)
    }

    fn abs_line(&self, abs_row: usize) -> Option<&Vec<Cell>> {
        if self.alt_grid.is_some() {
            self.grid.get(abs_row)
        } else if abs_row < self.scrollback.len() {
            self.scrollback.get(abs_row)
        } else {
            self.grid.get(abs_row - self.scrollback.len())
        }
    }

    fn visible_line(&self, r: usize) -> Option<&Vec<Cell>> {
        if self.alt_grid.is_some() || self.scroll_offset == 0 {
            self.grid.get(r)
        } else if r < self.scroll_offset {
            self.scrollback
                .len()
                .checked_sub(self.scroll_offset - r)
                .and_then(|idx| self.scrollback.get(idx))
        } else {
            self.grid.get(r - self.scroll_offset)
        }
    }

    fn word_bounds(&self, col: usize, row: usize) -> Option<((usize, usize), (usize, usize))> {
        let line = self.visible_line(row)?;
        if col >= line.len() {
            return None;
        }
        let is_word = |ch: char| ch.is_alphanumeric() || "_-./~:@".contains(ch);
        if !is_word(line[col].ch) {
            return Some(((col, row), (col, row)));
        }
        let mut c0 = col;
        while c0 > 0 && is_word(line[c0 - 1].ch) {
            c0 -= 1;
        }
        let mut c1 = col;
        while c1 + 1 < line.len() && is_word(line[c1 + 1].ch) {
            c1 += 1;
        }
        Some(((c0, row), (c1, row)))
    }

    fn url_at(&self, col: usize, row: usize) -> Option<(usize, usize, String)> {
        let line = self.visible_line(row)?;
        if col >= line.len() {
            return None;
        }
        let chars: Vec<char> = line.iter().map(|c| c.ch).collect();
        let mut start = 0;
        while start < chars.len() {
            let is_url = ["http://", "https://"]
                .iter()
                .any(|p| chars[start..].iter().copied().take(p.len()).eq(p.chars()));
            if !is_url {
                start += 1;
                continue;
            }
            let len = chars[start..]
                .iter()
                .take_while(|c| !c.is_whitespace() && !"\"'<>()[]{}".contains(**c))
                .count();
            let end = start + len - 1;
            if col >= start && col <= end {
                let url: String = chars[start..=end].iter().filter(|&&c| c != '\0').collect();
                return Some((start, end, url));
            }
            start = end + 1;
        }
        None
    }
fn extract_selection(&self, a: (usize, usize), b: (usize, usize)) -> String {
        let (start, end) = if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) };
        let max_row = if self.alt_grid.is_some() { self.rows } else { self.scrollback.len() + self.rows };
        let mut lines = Vec::new();
        for r in start.1..=end.1.min(max_row.saturating_sub(1)) {
            let Some(line) = self.abs_line(r) else { continue };
            let c0 = if r == start.1 { start.0 } else { 0 };


let c1 = if r == end.1 {
end.0.min(line.len().saturating_sub(1))
} else {
line.len().saturating_sub(1)
};
if c0 <= c1 && c0 < line.len() {
let s: String = line[c0..=c1].iter().filter(|cell| cell.ch != '\0').map(|cell| cell.ch).collect();
lines.push(s.trim_end().to_string());
}
}
lines.join("\n")
}
fn push_scrollback(&mut self, line: Vec<Cell>) {
    if self.theme.scrollback_lines == 0 {
        return;
    }
    while self.scrollback.len() >= self.theme.scrollback_lines {
        self.scrollback.pop_front();
        while self.prompt_rows.front().copied() == Some(0) {
            self.prompt_rows.pop_front();
        }
        for r in &mut self.prompt_rows {
            *r = r.saturating_sub(1);
        }
    }
    self.scrollback.push_back(line);
}
// Resizes one screen. Returns the lines pushed off the top.
fn fit(grid: &mut Vec<Vec<Cell>>, cy: usize, cols: usize, rows: usize, blank: Cell) -> Vec<Vec<Cell>> {
    let drop = (cy + 1).saturating_sub(rows).min(grid.len());
    let removed: Vec<Vec<Cell>> = grid.drain(..drop).collect();
    grid.resize(rows, vec![blank; cols]);
    for row in grid.iter_mut() {
        row.resize(cols, blank);
    }
    removed
}
fn resize(&mut self, cols: usize, rows: usize) {
    let (cols, rows) = (cols.max(2), rows.max(2));
    if cols == self.cols && rows == self.rows {
        return;
    }
    let blank = self.blank();
    let removed = Self::fit(&mut self.grid, self.cy, cols, rows, blank);
    self.cy = self.cy.saturating_sub(removed.len()).min(rows - 1);
    if let Some(mut main) = self.alt_grid.take() {
        let lines = Self::fit(&mut main, self.main_cursor.1, cols, rows, blank);
        self.main_cursor.1 = self.main_cursor.1.saturating_sub(lines.len());
        for line in lines {
            self.push_scrollback(line);
        }
        self.alt_grid = Some(main);
    } else {
        for line in removed {
            self.push_scrollback(line);
        }
    }
    self.cols = cols;
    self.rows = rows;
    self.scroll_top = 0;
    self.scroll_bottom = rows - 1;
    self.cx = self.cx.min(cols - 1);
}
fn newline(&mut self) {
let bot = self.scroll_bottom.min(self.rows - 1);
let top_idx = self.scroll_top.min(bot);
if self.cy == bot {
    let removed = self.grid.remove(top_idx);
    if top_idx == 0 && self.alt_grid.is_none() && self.theme.scrollback_lines > 0 {
        if self.scrollback.len() >= self.theme.scrollback_lines {
            self.scrollback.pop_front();
            while self.prompt_rows.front().copied() == Some(0) {
                self.prompt_rows.pop_front();
            }
            for r in &mut self.prompt_rows {
                *r = r.saturating_sub(1);
            }
        }
        self.scrollback.push_back(removed);
    }
    self.grid.insert(bot, vec![self.blank(); self.cols]);
} else if self.cy + 1 < self.rows {
    self.cy += 1;
}
}
}
impl Perform for TermState {
    fn print(&mut self, c: char) {
        self.last_char = Some(c);
        self.scroll_offset = 0;
        let w = char_width(c);
        if self.cx + w > self.cols {
            if self.cx < self.cols {
                self.grid[self.cy][self.cx] = self.blank();
            }
            self.cx = 0;
            self.newline();
        }
        let (fg, bg) = if self.inverse { (self.bg, self.fg) } else { (self.fg, self.bg) };
        self.grid[self.cy][self.cx] = Cell { ch: c, fg, bg, attrs: self.attrs };
        if w == 2 && self.cx + 1 < self.cols {
            self.grid[self.cy][self.cx + 1] = Cell { ch: '\0', fg, bg, attrs: self.attrs };
        }
        self.cx += w;
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x07 => self.bell_until = Some(Instant::now() + Duration::from_millis(120)),
            b'\n' => self.newline(),
            b'\r' => self.cx = 0,
            0x08 => self.cx = self.cx.saturating_sub(1),
            b'\t' => self.cx = ((self.cx / 8 + 1) * 8).min(self.cols - 1),
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _: bool, byte: u8) {
        if intermediates.is_empty() {
            match byte {
                b'7' => self.saved_cursor = (self.cx, self.cy),
                b'8' => {
                    self.cx = self.saved_cursor.0.min(self.cols - 1);
                    self.cy = self.saved_cursor.1.min(self.rows - 1);
                }
                b'M' => {
                    let top = self.scroll_top.min(self.rows - 1);
                    let bot = self.scroll_bottom.min(self.rows - 1);
                    if self.cy == top {
                        self.grid.remove(bot);
                        self.grid.insert(top, vec![self.blank(); self.cols]);
                    } else if self.cy > 0 {
                        self.cy -= 1;
                    }
                }
                _ => {}
            }
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _: bool) {
        if params.len() >= 2 && (params[0] == b"0" || params[0] == b"2") {
            if let Ok(t) = std::str::from_utf8(params[1]) {
                self.title = Some(t.to_string());
            }
        } else if params.len() >= 2 && params[0] == b"133" && params[1].starts_with(b"A") {
            let abs_r = self.visible_to_abs(self.cy);
            if self.prompt_rows.back().copied() != Some(abs_r) {
                self.prompt_rows.push_back(abs_r);
            }
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _: bool, action: char) {
        let p: Vec<u16> = params.iter().map(|s| s[0]).collect();
        let first = p.first().copied().unwrap_or(0);
        let blank = self.blank();

        if intermediates == [b'>'] && action == 'u' {
            self.kitty_kbd_stack.push(first);
            return;
        }
        if intermediates == [b'<'] && action == 'u' {
            let count = (first.max(1) as usize).min(self.kitty_kbd_stack.len());
            for _ in 0..count {
                self.kitty_kbd_stack.pop();
            }
            return;
        }
        if intermediates == [b'='] && action == 'u' {
            let mode = p.get(1).copied().unwrap_or(1);
            let cur = self.kitty_kbd_stack.last().copied().unwrap_or(0);
            let next = match mode {
                2 => cur | first,
                3 => cur & !first,
                _ => first,
            };
            if let Some(top) = self.kitty_kbd_stack.last_mut() {
                *top = next;
            } else {
                self.kitty_kbd_stack.push(next);
            }
            return;
        }
        if intermediates == [b' '] && action == 'q' {
            self.cursor_style = match first {
                0 => self.theme.cursor_style,
                1 | 2 => CursorStyle::Block,
                3 | 4 => CursorStyle::Underline,
                5 | 6 => CursorStyle::Bar,
                _ => self.cursor_style,
            };
            return;
        }

        if intermediates == [b'?'] {
            if action == 'h' || action == 'l' {
                let on = action == 'h';
                for &mode in &p {
                    match mode {
                        1 => self.app_cursor = on,
                        25 => self.cursor_visible = on,
                        1000 | 1002 | 1003 => {
                            if on {
                                self.mouse_mode = mode;
                            } else if self.mouse_mode == mode {
                                self.mouse_mode = 0;
                            }
                        }
                        1004 => self.focus_events = on,
                        1006 => self.mouse_sgr = on,
                        2004 => self.bracketed_paste = on,
                        47 | 1047 | 1049 => {
                            if on && self.alt_grid.is_none() {
                                let fresh = vec![vec![blank; self.cols]; self.rows];
                                self.alt_grid = Some(std::mem::replace(&mut self.grid, fresh));
                                self.main_cursor = (self.cx, self.cy);
                                self.cx = 0;
                                self.cy = 0;
                                self.scroll_offset = 0;
                            } else if !on {
                                if let Some(orig) = self.alt_grid.take() {
                                    self.grid = orig;
                                    self.cx = self.main_cursor.0.min(self.cols - 1);
                                    self.cy = self.main_cursor.1.min(self.rows - 1);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            return;
        }
match action {
            'A' => self.cy = self.cy.saturating_sub(first.max(1) as usize),
            'B' => self.cy = (self.cy + first.max(1) as usize).min(self.rows - 1),
            'C' => self.cx = (self.cx + first.max(1) as usize).min(self.cols - 1),
            'D' => self.cx = self.cx.saturating_sub(first.max(1) as usize),
            'G' => self.cx = (first.max(1) as usize - 1).min(self.cols - 1),
            'H' | 'f' => {
                let r = p.first().copied().unwrap_or(1).max(1) as usize - 1;
                let c = p.get(1).copied().unwrap_or(1).max(1) as usize - 1;
                self.cy = r.min(self.rows - 1);
                self.cx = c.min(self.cols - 1);
            }
            'J' => match first {
                0 => {
                    for c in self.cx..self.cols {
                        self.grid[self.cy][c] = blank;
                    }
                    for r in (self.cy + 1)..self.rows {
                        self.grid[r] = vec![blank; self.cols];
                    }
                }
                1 => {
                    for r in 0..self.cy {
                        self.grid[r] = vec![blank; self.cols];
                    }
                    for c in 0..=self.cx.min(self.cols - 1) {
                        self.grid[self.cy][c] = blank;
                    }
                }
                2 => self.grid = vec![vec![blank; self.cols]; self.rows],
                3 => {
                    let gone = self.scrollback.len();
                    self.scrollback.clear();
                    self.scroll_offset = 0;
                    self.prompt_rows.retain(|&r| r >= gone);
                    for r in &mut self.prompt_rows {
                        *r -= gone;
                    }
                }
                _ => {}
            },
'K' => match first {
                0 => for c in self.cx..self.cols {
                    self.grid[self.cy][c] = blank;
                },
                1 => for c in 0..=self.cx.min(self.cols - 1) {
                    self.grid[self.cy][c] = blank;
                },
                2 => self.grid[self.cy] = vec![blank; self.cols],
                _ => {}
            },
            'd' => {
                let r = first.max(1) as usize - 1;
                self.cy = r.min(self.rows - 1);
            }
            'r' if intermediates.is_empty() => {
                let top = p.first().copied().unwrap_or(1).max(1) as usize - 1;
                let bot = p.get(1).copied().unwrap_or(self.rows as u16).max(1) as usize - 1;
                if top < bot && bot < self.rows {
                    self.scroll_top = top;
                    self.scroll_bottom = bot;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows - 1;
                }
                self.cx = 0;
                self.cy = 0;
            }
            's' if intermediates.is_empty() => {
                self.saved_cursor = (self.cx, self.cy);
            }
            'u' if intermediates.is_empty() => {
                self.cx = self.saved_cursor.0.min(self.cols - 1);
                self.cy = self.saved_cursor.1.min(self.rows - 1);
            }
            '@' => {
                let n = (first.max(1) as usize).min(self.cols - self.cx);
                let row = &mut self.grid[self.cy];
                row.drain((self.cols - n)..self.cols);
                for _ in 0..n {
                    row.insert(self.cx, blank);
                }
            }
            'P' => {
                let n = (first.max(1) as usize).min(self.cols - self.cx);
                let row = &mut self.grid[self.cy];
                row.drain(self.cx..(self.cx + n));
                row.resize(self.cols, blank);
            }
            'X' => {
                let n = (first.max(1) as usize).min(self.cols - self.cx);
                for c in self.cx..(self.cx + n) {
                    self.grid[self.cy][c] = blank;
                }
            }
            'L' => {
                let bot = self.scroll_bottom.min(self.rows - 1);
                if self.cy <= bot {
                    let n = (first.max(1) as usize).min(bot - self.cy + 1);
                    for _ in 0..n {
                        self.grid.remove(bot);
                        self.grid.insert(self.cy, vec![blank; self.cols]);
                    }
                }
            }
            'M' => {
                let bot = self.scroll_bottom.min(self.rows - 1);
                if self.cy <= bot {
                    let n = (first.max(1) as usize).min(bot - self.cy + 1);
                    for _ in 0..n {
                        self.grid.remove(self.cy);
                        self.grid.insert(bot, vec![blank; self.cols]);
                    }
                }
            }
            'S' => {
                let bot = self.scroll_bottom.min(self.rows - 1);
                let top = self.scroll_top.min(bot);
                for _ in 0..(first.max(1) as usize).min(bot - top + 1) {
                    let line = self.grid.remove(top);
                    if top == 0 && self.alt_grid.is_none() {
                        self.push_scrollback(line);
                    }
                    self.grid.insert(bot, vec![blank; self.cols]);
                }
            }
            'T' => {
                let bot = self.scroll_bottom.min(self.rows - 1);
                let top = self.scroll_top.min(bot);
                for _ in 0..(first.max(1) as usize).min(bot - top + 1) {
                    self.grid.remove(bot);
                    self.grid.insert(top, vec![blank; self.cols]);
                }
            }
            'b' if intermediates.is_empty() => {
                if let Some(c) = self.last_char {
                    // capped at one screenful, so a huge count can't hang the parser
                    for _ in 0..(first.max(1) as usize).min(self.cols * self.rows) {
                        self.print(c);
                    }
                }
            }
            'n' if intermediates.is_empty() => match first {
                5 => self.reply.extend_from_slice(b"\x1b[0n"),
                6 => {
                    let col = self.cx.min(self.cols - 1) + 1;
                    let pos = format!("\x1b[{};{}R", self.cy + 1, col);
                    self.reply.extend_from_slice(pos.as_bytes());
                }
                _ => {}
            },
'm' if intermediates.is_empty() => {
                if p.is_empty() {
                    self.fg = self.theme.fg;
                    self.bg = self.theme.bg;
                    self.inverse = false;
                    self.attrs = 0;
                    return;
                }
                let mut i = 0;
                while i < p.len() {
                    match p[i] {
                        0 => {
                            self.fg = self.theme.fg;
                            self.bg = self.theme.bg;
                            self.inverse = false;
                            self.attrs = 0;
                        }
                        1 => self.attrs |= 1,
                        2 => self.attrs |= 2,
                        4 => self.attrs |= 4,
                        7 => self.inverse = true,
                        9 => self.attrs |= 8,
                        22 => self.attrs &= !3,
                        24 => self.attrs &= !4,
                        27 => self.inverse = false,
                        29 => self.attrs &= !8,
                        30..=37 => self.fg = self.theme.ansi[(p[i] - 30) as usize],
                        38 if p.get(i + 1) == Some(&5) && p.len() > i + 2 => {
                            self.fg = color_256(p[i + 2], &self.theme.ansi);
                            i += 2;
                        }
                        38 if p.get(i + 1) == Some(&2) && p.len() > i + 4 => {
                            self.fg = rgb_u32(p[i + 2], p[i + 3], p[i + 4]);
                            i += 4;
                        }
                        39 => self.fg = self.theme.fg,
                        40..=47 => self.bg = self.theme.ansi[(p[i] - 40) as usize],
                        48 if p.get(i + 1) == Some(&5) && p.len() > i + 2 => {
                            self.bg = color_256(p[i + 2], &self.theme.ansi);
                            i += 2;
                        }
                        48 if p.get(i + 1) == Some(&2) && p.len() > i + 4 => {
                            self.bg = rgb_u32(p[i + 2], p[i + 3], p[i + 4]);
                            i += 4;
                        }
                        49 => self.bg = self.theme.bg,
                        90..=97 => self.fg = self.theme.ansi[(p[i] - 90 + 8) as usize],
                        100..=107 => self.bg = self.theme.ansi[(p[i] - 100 + 8) as usize],
                        _ => {}
                    }
                    i += 1;
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

struct Pane {
    id: usize,
    state: Arc<Mutex<TermState>>,
    tx: SyncSender<Vec<u8>>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    rect: Rect,
    sel_start: Option<(usize, usize)>,
    sel_end: Option<(usize, usize)>,
}

impl Drop for Pane {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Pane {
    fn write_bytes(&self, data: &[u8]) {
        if !data.is_empty() {
            let _ = self.tx.try_send(data.to_vec());
        }
    }
}

impl Pane {
    fn spawn(id: usize, cols: usize, rows: usize, theme: &Theme, opts: &LaunchOpts, proxy: EventLoopProxy<(usize, bool)>) -> Self {
        let pty_sys = native_pty_system();
        let sz = PtySize { rows: rows as u16, cols: cols as u16, pixel_width: 0, pixel_height: 0 };
        let pair = pty_sys.openpty(sz).unwrap();

        let mut cmd = if let Some(args) = &opts.exec_cmd {
            let mut c = CommandBuilder::new(&args[0]);
            for a in &args[1..] {
                c.arg(a);
            }
            c
        } else {
            let shell = env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into());
            CommandBuilder::new(shell)
        };
        if let Some(dir) = &opts.workdir {
            cmd.cwd(dir);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        let child = pair.slave.spawn_command(cmd).unwrap();

        let state = Arc::new(Mutex::new(TermState::new(cols, rows, theme.clone())));
        let st_bg = state.clone();
        let mut reader = pair.master.try_clone_reader().unwrap();
        let mut writer = pair.master.take_writer().unwrap();
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(256);

        thread::spawn(move || {
            while let Ok(chunk) = rx.recv() {
                if writer.write_all(&chunk).is_err() || writer.flush().is_err() {
                    break;
                }
            }
        });

        let reply_tx = tx.clone();
        thread::spawn(move || {
            let mut parser = Parser::new();
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                {
                    let mut st = st_bg.lock().unwrap();
                    for &b in &buf[..n] {
                        parser.advance(&mut *st, b);
                    }
                    let reply = std::mem::take(&mut st.reply);
                    if !reply.is_empty() {
                        let _ = reply_tx.try_send(reply);
                    }
                }
                let _ = proxy.send_event((id, false));
            }
            let _ = proxy.send_event((id, true));
        });

        Self {
            id,
            state,
            tx,
            master: pair.master,
            child,
            rect: Rect { x: 0, y: 0, w: 800, h: 500 },
            sel_start: None,
            sel_end: None,
        }
    }
}

enum Node {
    Empty,
    Leaf(Pane),
    Split {
        vertical: bool,
        ratio: f32,
        a: Box<Node>,
        b: Box<Node>,
    },
}

impl Node {
    fn layout(&mut self, r: Rect, pad: usize, cw: usize, ch: usize) {
        match self {
            Node::Empty => {}
            Node::Leaf(p) => {
                p.rect = r;
                let cols = (r.w.saturating_sub(pad * 2) / cw).max(2);
                let rows = (r.h.saturating_sub(pad * 2) / ch).max(2);
                let mut st = p.state.lock().unwrap();
                if st.cols != cols || st.rows != rows {
                    st.resize(cols, rows);
                    let _ = p.master.resize(PtySize {
                        rows: rows as u16,
                        cols: cols as u16,
                        pixel_width: 0,
                        pixel_height: 0,
                    });
                }
            }
            Node::Split { vertical, ratio, a, b } => {
                let gap = 2;
                if *vertical {
                    let avail = r.w.saturating_sub(gap);
                    let w1 = ((avail as f32 * *ratio).round() as usize).clamp(20, avail.saturating_sub(20).max(20));
                    let w2 = avail.saturating_sub(w1);
                    a.layout(Rect { x: r.x, y: r.y, w: w1, h: r.h }, pad, cw, ch);
                    b.layout(Rect { x: r.x + w1 + gap, y: r.y, w: w2, h: r.h }, pad, cw, ch);
                } else {
                    let avail = r.h.saturating_sub(gap);
                    let h1 = ((avail as f32 * *ratio).round() as usize).clamp(20, avail.saturating_sub(20).max(20));
                    let h2 = avail.saturating_sub(h1);
                    a.layout(Rect { x: r.x, y: r.y, w: r.w, h: h1 }, pad, cw, ch);
                    b.layout(Rect { x: r.x, y: r.y + h1 + gap, w: r.w, h: h2 }, pad, cw, ch);
                }
            }
        }
    }

    fn find_mut(&mut self, id: usize) -> Option<&mut Pane> {
        match self {Node::Leaf(p) if p.id == id => Some(p),
Node::Empty | Node::Leaf(_) => None,
Node::Split { a, b, .. } => a.find_mut(id).or_else(|| b.find_mut(id)),
}
}
fn collect_panes<'a>(&'a self, out: &mut Vec<&'a Pane>) {
match self {
Node::Empty => {}
            Node::Leaf(p) => out.push(p),
Node::Split { a, b, .. } => {
a.collect_panes(out);
b.collect_panes(out);
}
}
}
fn split_pane(
&mut self,
target: usize,
vertical: bool,
new_id: usize,
theme: &Theme,
proxy: &EventLoopProxy<(usize, bool)>,
) -> bool {
if let Node::Leaf(p) = self {
if p.id == target {
                let old = std::mem::replace(self, Node::Empty);
                let second = Node::Leaf(Pane::spawn(new_id, 80, 24, theme, &LaunchOpts::default(), proxy.clone()));
*self = Node::Split { vertical, ratio: 0.5, a: Box::new(old), b: Box::new(second) };
return true;
}
return false;
}
if let Node::Split { a, b, .. } = self {
return a.split_pane(target, vertical, new_id, theme, proxy)
|| b.split_pane(target, vertical, new_id, theme, proxy);
}
false
}
fn first_id(&self) -> usize {
match self {
Node::Empty => 0,
            Node::Leaf(p) => p.id,
Node::Split { a, .. } => a.first_id(),
}
}
}
impl Node {
    fn contains(&self, id: usize) -> bool {
        match self {
            Node::Leaf(p) => p.id == id,
            Node::Split { a, b, .. } => a.contains(id) || b.contains(id),
            Node::Empty => false,
        }
    }

    fn resize_split(&mut self, target: usize, vertical: bool, delta: f32) -> bool {
        if let Node::Split { vertical: v, ratio, a, b } = self {
            if a.resize_split(target, vertical, delta) || b.resize_split(target, vertical, delta) {
                return true;
            }
            if *v == vertical && (a.contains(target) || b.contains(target)) {
                let sign = if a.contains(target) { 1.0 } else { -1.0 };
                *ratio = (*ratio + delta * sign).clamp(0.15, 0.85);
                return true;
            }
        }
        false
    }
}

fn close_pane(node: Node, target: usize) -> (Option<Node>, bool) {
match node {
Node::Leaf(p) if p.id == target => (None, true),
Node::Empty => (None, false),
        Node::Leaf(p) => (Some(Node::Leaf(p)), false),
Node::Split { vertical, ratio, a, b } => {
let (na, done_a) = close_pane(*a, target);
if done_a {
return match na {
Some(left) => (Some(Node::Split { vertical, ratio, a: Box::new(left), b }), true),
None => (Some(*b), true),
};
}
let (nb, done_b) = close_pane(*b, target);
if done_b {
return match nb {
Some(right) => (Some(Node::Split { vertical, ratio, a: na.map(Box::new).unwrap(), b: Box::new(right) }), true),
None => (na, true),
};
}
(Some(Node::Split { vertical, ratio, a: Box::new(na.unwrap()), b: Box::new(nb.unwrap()) }), false)
}
}
}
fn send_sgr_mouse(p: &mut Pane, btn: u8, col: usize, row: usize, pressed: bool) {
    let sgr = p.state.lock().unwrap().mouse_sgr;
    if sgr {
        let suffix = if pressed { 'M' } else { 'm' };
        let seq = format!("\x1b[<{};{};{}{}", btn, col + 1, row + 1, suffix);
        p.write_bytes(seq.as_bytes());
    } else if col < 223 && row < 223 {
        let b = if pressed { btn } else { 3 };
        p.write_bytes(&[0x1b, b'[', b'M', b + 32, col as u8 + 33, row as u8 + 33]);
    }
}
fn paste_to_pane(p: &mut Pane, data: &[u8]) {
    if data.is_empty() {
        return;
    }
    let bp = {
        let mut st = p.state.lock().unwrap();
        st.scroll_offset = 0;
        st.bracketed_paste
    };
    let mut out = Vec::with_capacity(data.len() + 12);
    if bp {
        out.extend_from_slice(b"\x1b[200~");
    }
    if bp {
        out.extend(data.iter().copied().filter(|&b| b != 0x1b));
    } else {
        out.extend_from_slice(data);
    }
    if bp {
        out.extend_from_slice(b"\x1b[201~");
    }
    p.write_bytes(&out);
}

fn set_xclip(selection: &str, text: &str) {
    if text.is_empty() {
        return;
    }
    static CLIP_TX: std::sync::OnceLock<SyncSender<(LinuxClipboardKind, String)>> = std::sync::OnceLock::new();
    let tx = CLIP_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<(LinuxClipboardKind, String)>(8);
        thread::spawn(move || {
            if let Ok(mut cb) = Clipboard::new() {
                while let Ok((kind, val)) = rx.recv() {
                    let _ = cb.set().clipboard(kind).text(val);
                }
            }
        });
        tx
    });
    let kind = if selection == "primary" {
        LinuxClipboardKind::Primary
    } else {
        LinuxClipboardKind::Clipboard
    };
    let _ = tx.try_send((kind, text.to_string()));
}

fn get_xclip(selection: &str) -> Option<Vec<u8>> {
    let kind = if selection == "primary" {
        LinuxClipboardKind::Primary
    } else {
        LinuxClipboardKind::Clipboard
    };
    let mut cb = Clipboard::new().ok()?;
    cb.get().clipboard(kind).text().ok().map(|s| s.into_bytes())
}

fn load_fonts(custom: Option<&str>) -> Vec<Font> {
    let defaults = [
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
        "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
    ];
    let mut fonts = Vec::new();
    for path in custom.into_iter().chain(defaults) {
        if let Ok(bytes) = fs::read(path) {
            if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                fonts.push(font);
                break;
            }
        }
    }
    if fonts.is_empty() {
        const EMBEDDED_FONT: &[u8] = include_bytes!("../assets/fallback.ttf");
        if let Ok(font) = Font::from_bytes(EMBEDDED_FONT, FontSettings::default()) {
            fonts.push(font);
        }
    }
    let fallbacks = [
        "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansSymbols-Regular.ttf",
        "/usr/share/fonts/truetype/ancient-scripts/Symbola_hint.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    for path in fallbacks {
        if let Ok(bytes) = fs::read(path) {
            if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                fonts.push(font);
            }
        }
    }
    fonts
}

fn make_window_icon() -> Option<Icon> {
    let (w, h) = (32u32, 32u32);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let border = x < 2 || x >= w - 2 || y < 2 || y >= h - 2;
            let chevron = (x >= 7 && x <= 13)
                && ((y as i32 - 16).abs() == (x as i32 - 13).abs());
            let bar = (y >= 20 && y <= 22) && (x >= 16 && x <= 24);
            let col = if border {
                [0x71, 0x71, 0x7a, 0xff]
            } else if chevron {
                [0xa1, 0xa1, 0xaa, 0xff]
            } else if bar {
                [0xe5, 0xe7, 0xeb, 0xff]
            } else {
                [0x11, 0x13, 0x18, 0xff]
            };
            rgba[idx..idx + 4].copy_from_slice(&col);
        }
    }
    Icon::from_rgba(rgba, w, h).ok()
}

fn is_sel(a: Option<(usize, usize)>, b: Option<(usize, usize)>, c: usize, r: usize) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return false };
    if a == b {
        return false;
    }
    let (start, end) = if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) };
    (r, c) >= (start.1, start.0) && (r, c) <= (end.1, end.0)
}

struct CtxMenu {
    x: usize,
    y: usize,
    hover: Option<usize>,
}

struct Tab {
    root: Node,
    active_id: usize,
    title: String,
    custom_title: Option<String>,
    pinned: bool,
    sel_start: Option<(usize, usize)>,
    sel_end: Option<(usize, usize)>,
}

struct TabMenu {
    tab_idx: usize,
    x: usize,
    y: usize,
    hover: Option<usize>,
}

struct TabRename {
    tab_idx: usize,
    buf: String,
    selected: bool,
}

const TAB_BAR_H: usize = 28;
const MENU_ITEMS: [(&str, &str); 8] = [
    ("Toggle Tab Bar", "Right-Click"),
    ("New Tab", "Ctrl+Shift+T"),
    ("Copy", "Ctrl+Shift+C"),
    ("Paste", "Ctrl+Shift+V"),
    ("Find...", "Ctrl+Shift+F"),
    ("Split Vertical", "Ctrl+Shift+E"),
    ("Split Horizontal", "Ctrl+Shift+O"),
    ("Close Pane", "Ctrl+Shift+W"),
];
const MENU_W: usize = 215;
const MENU_ROW_H: usize = 26;

struct SearchState {
    query: String,
    matches: Vec<(usize, usize, usize)>,
    current: usize,
}

struct App {
    opts: LaunchOpts,
    created_at: Instant,
    tabs: Vec<Tab>,
    active_tab: usize,
    show_tabs: bool,
    tab_hover: Option<usize>,
    tab_close_hover: Option<usize>,
    plus_hover: bool,
    tab_menu: Option<TabMenu>,
    tab_rename: Option<TabRename>,
    last_tab_click: Option<(Instant, usize)>,
    next_id: usize,
    proxy: EventLoopProxy<(usize, bool)>,
    fonts: Vec<Font>,
    glyph_cache: HashMap<(char, u32), (Metrics, Vec<u8>)>,
    hovered_url: Option<(usize, usize, usize, String)>,
    theme: Theme,
    cell_w: usize,
    cell_h: usize,
    mods: Modifiers,
    cursor_px: (usize, usize),
    cursor_y_signed: isize,
    selecting: bool,
    is_selecting: Arc<AtomicBool>,
    scrollbar_drag: bool,
    mouse_down: bool,
    mouse_cell: Option<(usize, usize)>,
    sel_start: Option<(usize, usize)>,
    sel_end: Option<(usize, usize)>,
    last_click: Option<(Instant, usize, usize, u8)>,
    last_title: String,
    last_win_size: (u32, u32),
    menu: Option<CtxMenu>,
    search: Option<SearchState>,
    window: Option<Rc<Window>>,
    surface: Option<Surface<Rc<Window>, Rc<Window>>>,
}

impl App {
    fn with_active_pane<F: FnOnce(&mut Pane)>(&mut self, f: F) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            if let Some(p) = tab.root.find_mut(tab.active_id) {
                f(p);
            }
        }
    }

    fn active_root(&self) -> Option<&Node> { self.tabs.get(self.active_tab).map(|t| &t.root) }
    fn active_root_mut(&mut self) -> Option<&mut Node> { self.tabs.get_mut(self.active_tab).map(|t| &mut t.root) }
    fn active_pane_id(&self) -> usize { self.tabs.get(self.active_tab).map(|t| t.active_id).unwrap_or(0) }
    fn set_active_pane_id(&mut self, id: usize) {
        if let Some(t) = self.tabs.get_mut(self.active_tab) {
            if let Some(old_p) = t.root.find_mut(t.active_id) {
                old_p.sel_start = self.sel_start;
                old_p.sel_end = self.sel_end;
            }
            t.active_id = id;
            if let Some(new_p) = t.root.find_mut(id) {
                self.sel_start = new_p.sel_start;
                self.sel_end = new_p.sel_end;
            }
        }
    }

    fn tab_rects(tabs: &[Tab], win_w: usize) -> Vec<(usize, usize, bool)> {
        let avail_w = win_w.saturating_sub(36);
        let pin_w = 54usize;
        let pinned_cnt = tabs.iter().filter(|t| t.pinned).count();
        let unpinned_cnt = tabs.len().saturating_sub(pinned_cnt);
        let used_pin_w = pinned_cnt * (pin_w + 2);
        let rem_w = avail_w.saturating_sub(used_pin_w);
        let norm_w = if unpinned_cnt > 0 { (rem_w / unpinned_cnt).clamp(90, 210) } else { 140 };
        let mut out = Vec::with_capacity(tabs.len());
        let mut x = 4usize;
        for t in tabs {
            let w = if t.pinned { pin_w } else { norm_w };
            let x1 = (x + w).min(avail_w);
            out.push((x, x1, t.pinned));
            x = x1 + 2;
        }
        out
    }

    fn toggle_pin_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() { return; }
        let was_active = idx == self.active_tab;
        self.tabs[idx].pinned = !self.tabs[idx].pinned;
        let tab = self.tabs.remove(idx);
        let insert_at = if tab.pinned {
            self.tabs.iter().position(|t| !t.pinned).unwrap_or(self.tabs.len())
        } else {
            self.tabs.len()
        };
        self.tabs.insert(insert_at, tab);
        if was_active {
            self.active_tab = insert_at;
        } else if idx < self.active_tab && insert_at >= self.active_tab {
            self.active_tab = self.active_tab.saturating_sub(1);
        } else if idx > self.active_tab && insert_at <= self.active_tab {
            self.active_tab += 1;
        }
    }

    fn new_tab(&mut self) {
        let Some(win) = &self.window else { return };
        let sz = win.inner_size();
        let top_y = if self.show_tabs { TAB_BAR_H } else { 0 };
        let h = (sz.height as usize).saturating_sub(top_y);
        let pad2 = self.theme.padding * 2;
        let cols = ((sz.width as usize).saturating_sub(pad2) / self.cell_w).max(2);
        let rows = (h.saturating_sub(pad2) / self.cell_h).max(2);
        let id = self.next_id;
        self.next_id += 1;
        let pane = Pane::spawn(id, cols, rows, &self.theme, &LaunchOpts::default(), self.proxy.clone());
        self.tabs.push(Tab { root: Node::Leaf(pane), active_id: id, title: "griTTY".into(), custom_title: None, pinned: false, sel_start: None, sel_end: None });
        self.active_tab = self.tabs.len() - 1;
        self.sel_start = None;
        self.sel_end = None;
        self.relayout();
    }

    fn close_tab(&mut self, idx: usize, event_loop: &ActiveEventLoop) {
        if idx >= self.tabs.len() { return; }
        self.selecting = false;
        self.is_selecting.store(false, Ordering::Relaxed);
        self.tab_rename = None;
        if let Some(cur) = self.tabs.get_mut(self.active_tab) {
            cur.sel_start = self.sel_start;
            cur.sel_end = self.sel_end;
        }
        self.tabs.remove(idx);
        if self.tabs.is_empty() { event_loop.exit(); return; }
        if idx < self.active_tab { self.active_tab -= 1; }
        if self.active_tab >= self.tabs.len() { self.active_tab = self.tabs.len() - 1; }
        self.sel_start = self.tabs[self.active_tab].sel_start;
        self.sel_end = self.tabs[self.active_tab].sel_end;
        self.relayout();
    }

    fn switch_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() || idx == self.active_tab { return; }
        self.selecting = false;
        self.is_selecting.store(false, Ordering::Relaxed);
        if let Some(cur) = self.tabs.get_mut(self.active_tab) { cur.sel_start = self.sel_start; cur.sel_end = self.sel_end; }
        self.active_tab = idx;
        self.sel_start = self.tabs[idx].sel_start;
        self.sel_end = self.tabs[idx].sel_end;
        self.search = None;
        self.relayout();
    }

    fn rebuild_search(&mut self) {
        let aid = self.active_pane_id();
        let Some(q) = self.search.as_ref().map(|s| s.query.to_lowercase()) else { return };
        if let Some(s) = &mut self.search { s.matches.clear(); s.current = 0; }
        if q.is_empty() { return; }
        if self.active_root().is_none() { return; }
        let mut panes = Vec::new();
        self.tabs[self.active_tab].root.collect_panes(&mut panes);
        let Some(p) = panes.into_iter().find(|p| p.id == aid) else { return };
        let mut st = p.state.lock().unwrap();
        let total = if st.alt_grid.is_some() { st.rows } else { st.scrollback.len() + st.rows };
        let qc: Vec<char> = q.chars().collect();
        let ql = qc.len();
        for abs_r in 0..total {
            let Some(line) = st.abs_line(abs_r) else { continue };
            let rc: Vec<char> = line.iter().map(|c| c.ch.to_lowercase().next().unwrap_or(c.ch)).collect();
            if rc.len() < ql { continue; }
            let mut c = 0;
            while c + ql <= rc.len() {
                if rc[c..c + ql] == qc[..] {
                    if let Some(s) = &mut self.search { s.matches.push((abs_r, c, c + ql - 1)); }
                    c += ql;
                } else {
                    c += 1;
                }
            }
        }
        if let Some(search) = &mut self.search {
            if !search.matches.is_empty() {
                search.current = search.matches.len() - 1;
                let tgt = search.matches[search.current].0;
                if st.alt_grid.is_none() {
                    let sb = st.scrollback.len();
                    let top = tgt.saturating_sub(st.rows / 2);
                    st.scroll_offset = sb.saturating_sub(top).min(sb);
                }
            }
        }
    }

    fn open_search(&mut self) {
        let aid = self.active_pane_id();
        let prefill = if let (Some(a), Some(b), Some(root)) = (self.sel_start, self.sel_end, self.active_root()) {
            if a != b {
                let mut panes = Vec::new();
                root.collect_panes(&mut panes);
                panes.into_iter().find(|p| p.id == aid)
                    .map(|p| p.state.lock().unwrap().extract_selection(a, b).lines().next().unwrap_or("").to_string())
                    .unwrap_or_default()
            } else { String::new() }
        } else { String::new() };
        self.search = Some(SearchState { query: prefill, matches: Vec::new(), current: 0 });
        self.rebuild_search();
    }

    fn step_search(&mut self, delta: isize) {
        let Some(search) = &mut self.search else { return };
        if search.matches.is_empty() { return; }
        let len = search.matches.len() as isize;
        search.current = (search.current as isize + delta).rem_euclid(len) as usize;
        let tgt = search.matches[search.current].0;
        let aid = self.active_pane_id();
        if self.active_root().is_none() { return; }
        let mut panes = Vec::new();
        self.tabs[self.active_tab].root.collect_panes(&mut panes);
        if let Some(p) = panes.into_iter().find(|p| p.id == aid) {
            let mut st = p.state.lock().unwrap();
            if st.alt_grid.is_none() {
                let sb = st.scrollback.len();
                let top = tgt.saturating_sub(st.rows / 2);
                st.scroll_offset = sb.saturating_sub(top).min(sb);
            }
        }
    }

fn rasterize_glyph(fonts: &[Font], ch: char, size: f32) -> (Metrics, Vec<u8>) {
    for f in fonts {
        if f.lookup_glyph_index(ch) != 0 {
            return f.rasterize(ch, size);
        }
    }
    fonts[0].rasterize(ch, size)
}

    fn set_zoom(&mut self, new_size: f32) {
        self.theme.font_size = new_size.clamp(8.0, 48.0);
        self.glyph_cache.clear();
        let (metrics, _) = self.fonts[0].rasterize('M', self.theme.font_size);
        self.cell_w = metrics.advance_width.ceil() as usize;
        self.cell_h = (self.theme.font_size * 1.25).ceil() as usize;
        self.relayout();
    }

    fn reload_config(&mut self) {
        let new_theme = load_theme();
        self.fonts = load_fonts(new_theme.font_path.as_deref());
        self.glyph_cache.clear();
        self.theme = new_theme.clone();
        self.set_zoom(self.theme.font_size);
        for tab in &self.tabs {
            let mut panes = Vec::new();
            tab.root.collect_panes(&mut panes);
            for p in panes {
                let mut st = p.state.lock().unwrap();
                let old_fg = st.theme.fg;
                let old_bg = st.theme.bg;
                for row in &mut st.grid {
                    for cell in row {
                        if cell.fg == old_fg { cell.fg = new_theme.fg; }
                        if cell.bg == old_bg { cell.bg = new_theme.bg; }
                    }
                }
                for row in &mut st.scrollback {
                    for cell in row {
                        if cell.fg == old_fg { cell.fg = new_theme.fg; }
                        if cell.bg == old_bg { cell.bg = new_theme.bg; }
                    }
                }
                if st.fg == old_fg { st.fg = new_theme.fg; }
                if st.bg == old_bg { st.bg = new_theme.bg; }
                st.cursor_style = new_theme.cursor_style;
                st.theme = new_theme.clone();
            }
        }
    }

    fn relayout(&mut self) {
        let Some(win) = &self.window else { return };
        let sz = win.inner_size();
        let top_y = if self.show_tabs { TAB_BAR_H } else { 0 };
        let h = (sz.height as usize).saturating_sub(top_y);
        let (pad, cw, ch) = (self.theme.padding, self.cell_w, self.cell_h);
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.root.layout(Rect { x: 0, y: top_y, w: sz.width as usize, h }, pad, cw, ch);
        }
    }

    fn render(&mut self) {
        if self.tabs.is_empty() {
            if let Some(win) = &self.window {
                let sz = win.inner_size();
                if sz.width > 0 && sz.height > 0 {
                    if self.created_at.elapsed().as_millis() < 50 { win.request_redraw(); return; }
                    let pad2 = self.theme.padding * 2;
                    let cols = ((sz.width as usize).saturating_sub(pad2) / self.cell_w).max(2);
                    let rows = ((sz.height as usize).saturating_sub(pad2) / self.cell_h).max(2);
                    let first = Pane::spawn(0, cols, rows, &self.theme, &self.opts, self.proxy.clone());
                    self.tabs.push(Tab { root: Node::Leaf(first), active_id: 0, title: "griTTY".into(), custom_title: None, pinned: false, sel_start: None, sel_end: None });
                    self.relayout();
                }
            }
        }
        if self.tabs.is_empty() { return; }
        let cur_active_id = self.active_pane_id();
        let (Some(win), Some(surf)) = (&self.window, &mut self.surface) else { return; };
        let size = win.inner_size();
        let (w, h) = (size.width as usize, size.height as usize);
        if w == 0 || h == 0 {
            return;
        }
        let (Some(nw), Some(nh)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return;
        };
        let _ = surf.resize(nw, nh);
        let Ok(mut buf) = surf.buffer_mut() else { return };
        buf.fill(0x27272a);
        if w < MENU_W + 2 || h < MENU_ITEMS.len() * MENU_ROW_H + 10 {
            self.menu = None;
        }
        if w < 132 || h < 80 {
            self.tab_menu = None;
        }

        let mut panes = Vec::new();
        self.tabs[self.active_tab].root.collect_panes(&mut panes);
        let multi = panes.len() > 1;
        let pad = self.theme.padding;

        let mut bell_active = false;
        let mut new_tab_title = None;
        for p in panes {
            let active = p.id == cur_active_id;
            let r = p.rect;
            let st = p.state.lock().unwrap();
            let ringing = st.bell_until.map(|t| Instant::now() < t).unwrap_or(false);
            if ringing {
                bell_active = true;
            }
            for py in r.y..(r.y + r.h).min(h) {
                for px in r.x..(r.x + r.w).min(w) {
                    let is_edge = px < r.x + 2 || px + 2 >= r.x + r.w || py < r.y + 2 || py + 2 >= r.y + r.h;
                    let is_border = multi && (px == r.x || px + 1 == r.x + r.w || py == r.y || py + 1 == r.y + r.h);
                    buf[py * w + px] = if ringing && is_edge {
                        self.theme.cursor
                    } else if is_border && active {
                        0x71717a
                    } else {
                        self.theme.bg
                    };
                }
            }
            if active {
                let desired = st.title.clone().unwrap_or_else(|| "griTTY".into());
                new_tab_title = Some(desired.clone());
                if desired != self.last_title {
                    win.set_title(&desired);
                    self.last_title = desired;
                }
            }

            let sb_len = st.scrollback.len();
            if st.alt_grid.is_none() && sb_len > 0 && r.w > 12 && r.h > 12 {
                let sb_w = 6;
                let sb_x = r.x + r.w - sb_w - 2;
                let track_y = r.y + 2;
                let track_h = r.h - 4;
                let total = sb_len + st.rows;
                let thumb_h = ((st.rows * track_h) / total).max(20).min(track_h);
                let travel = track_h - thumb_h;
                let thumb_y = track_y + ((sb_len - st.scroll_offset) * travel) / sb_len.max(1);
                for py in track_y..(track_y + track_h).min(h) {
                    for px in sb_x..(sb_x + sb_w).min(w) {
                        let in_thumb = py >= thumb_y && py < thumb_y + thumb_h;
                        buf[py * w + px] = if in_thumb { 0x71717a } else { 0x27272a };
                    }
                }
            }

            for row in 0..st.rows {
                let Some(line) = st.visible_line(row) else { continue };
                let abs_row = st.visible_to_abs(row);
                for col in 0..st.cols.min(line.len()) {
                    let cell = line[col];
                    let selected = active && is_sel(self.sel_start, self.sel_end, col, abs_row);
                    let search_hit = if active {
                        self.search.as_ref().and_then(|s| {
                            s.matches.iter().enumerate()
                                .find(|(_, (mr, c0, c1))| *mr == abs_row && col >= *c0 && col <= *c1)
                                .map(|(idx, _)| idx == s.current)
                        })
                    } else { None };
                    let is_cursor = active && st.cursor_visible && st.scroll_offset == 0 && row == st.cy && col == st.cx;
                    let is_block_cursor = is_cursor && st.cursor_style == CursorStyle::Block;
                    let bg = if selected { 0x52525b }
                        else if let Some(c) = search_hit { if c { 0xfacc15 } else { 0x92400e } }
                        else if is_block_cursor { self.theme.cursor } else { cell.bg };
                    let mut base_fg = cell.fg;
                    if (cell.attrs & 1) != 0 {
                        if let Some(idx) = self.theme.ansi[..8].iter().position(|&c| c == base_fg) {
                            base_fg = self.theme.ansi[idx + 8];
                        }
                    }
                    if (cell.attrs & 2) != 0 {
                        base_fg = blend(bg, base_fg, 140);
                    }
                    let fg = if selected { 0xffffff }
                        else if let Some(c) = search_hit { if c { 0x111318 } else { 0xffffff } }
                        else if is_block_cursor { self.theme.bg } else { base_fg };
                    let px0 = r.x + pad + col * self.cell_w;
                    let py0 = r.y + pad + row * self.cell_h;

                    if bg != self.theme.bg {
                        for dy in 0..self.cell_h {
                            for dx in 0..self.cell_w {
                                if px0 + dx < r.x + r.w && py0 + dy < r.y + r.h {
                                    buf[(py0 + dy) * w + (px0 + dx)] = bg;
                                }
                            }
                        }
                    }
                    if cell.ch != ' ' && cell.ch != '\0' {
                        let key = (cell.ch, self.theme.font_size.to_bits());
let (metrics, bitmap) = self.glyph_cache.entry(key).or_insert_with(|| Self::rasterize_glyph(&self.fonts, cell.ch, self.theme.font_size));
                        let gx = px0 as i32 + metrics.xmin;
                        let gy = py0 as i32 + (self.cell_h as i32 - 4)
                            - metrics.height as i32
                            - metrics.ymin;
                        for by in 0..metrics.height {
                            for bx in 0..metrics.width {
                                let a = bitmap[by * metrics.width + bx] as u32;
                                if a == 0 {
                                    continue;
                                }
                                let (tx, ty) = (gx + bx as i32, gy + by as i32);
                                if tx >= 0 && ty >= 0 && (tx as usize) < (r.x + r.w).min(w) && (ty as usize) < (r.y + r.h).min(h) {
                                    let idx = (ty as usize) * w + (tx as usize);
                                    buf[idx] = blend(buf[idx], fg, a);
                                    if (cell.attrs & 1) != 0 && (tx as usize + 1) < (r.x + r.w).min(w) {
                                        buf[idx + 1] = blend(buf[idx + 1], fg, a / 2);
                                    }
                                }
                            }
                        }
                    }
                    if is_cursor && !is_block_cursor {
                        match st.cursor_style {
                            CursorStyle::Bar => {
                                let bar_w = 2usize;
                                for dy in 0..self.cell_h {
                                    for dx in 0..bar_w {
                                        if px0 + dx < (r.x + r.w).min(w) && py0 + dy < (r.y + r.h).min(h) {
                                            buf[(py0 + dy) * w + (px0 + dx)] = self.theme.cursor;
                                        }
                                    }
                                }
                            }
                            CursorStyle::Underline => {
                                let uh = 2usize;
                                let uy0 = py0 + self.cell_h.saturating_sub(uh);
                                for dy in 0..uh {
                                    for dx in 0..self.cell_w {
                                        if px0 + dx < (r.x + r.w).min(w) && uy0 + dy < (r.y + r.h).min(h) {
                                            buf[(uy0 + dy) * w + (px0 + dx)] = self.theme.cursor;
                                        }
                                    }
                                }
                            }
                            CursorStyle::Block => {}
                        }
                    }
                    if (cell.attrs & 4) != 0 {
                        let uy = (py0 + self.cell_h.saturating_sub(2)).min(r.y + r.h - 1).min(h - 1);
                        for dx in 0..self.cell_w {
                            if px0 + dx < (r.x + r.w).min(w) {
                                buf[uy * w + (px0 + dx)] = fg;
                            }
                        }
                    }
                    if (cell.attrs & 8) != 0 {
                        let sy = (py0 + self.cell_h / 2).min(r.y + r.h - 1).min(h - 1);
                        for dx in 0..self.cell_w {
                            if px0 + dx < (r.x + r.w).min(w) {
                                buf[sy * w + (px0 + dx)] = fg;
                            }
                        }
                    }
                    if let Some((uid, u0, u1, _)) = &self.hovered_url {
                        if *uid == p.id && self.cursor_px.1 >= r.y + pad && row == (self.cursor_px.1 - (r.y + pad)) / self.cell_h && col >= *u0 && col <= *u1 {
                            let uy = (py0 + self.cell_h.saturating_sub(2)).min(r.y + r.h - 1).min(h - 1);
                            for dx in 0..self.cell_w {
                                if px0 + dx < (r.x + r.w).min(w) {
                                    buf[uy * w + (px0 + dx)] = fg;
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(t) = new_tab_title { if self.tabs[self.active_tab].custom_title.is_none() { self.tabs[self.active_tab].title = t; } }
        if self.show_tabs {
            for py in 0..TAB_BAR_H.min(h) {
                for px in 0..w { buf[py * w + px] = if py + 1 == TAB_BAR_H { 0x3f3f46 } else { 0x18181b }; }
            }
            let rects = Self::tab_rects(&self.tabs, w);
            let avail_w = w.saturating_sub(36);
            for (i, ((tx0, tx1, is_pin), tab)) in rects.iter().zip(self.tabs.iter()).enumerate() {
                let (tx0, tx1, is_pin) = (*tx0, *tx1, *is_pin);
                if tx0 + 16 >= avail_w { break; }
                let is_act = i == self.active_tab;
                let is_renaming = self.tab_rename.as_ref().map(|r| r.tab_idx == i).unwrap_or(false);
                let fill = if is_renaming { 0x27272a } else if is_act { self.theme.bg } else if self.tab_hover == Some(i) { 0x27272a } else { 0x1e2028 };
                let top_accent = if is_pin { 0xf59e0b } else { 0x60a5fa };
                for py in 3..TAB_BAR_H.min(h) {
                    for px in tx0..tx1 {
                        let bdr = px == tx0 || px + 1 == tx1 || py == 3 || (is_renaming && py + 2 == TAB_BAR_H);
                        buf[py * w + px] = if is_renaming && bdr { 0x60a5fa } else if bdr { 0x3f3f46 } else if (is_act || is_pin) && py <= 4 { top_accent } else { fill };
                    }
                }
                let raw_text = if let Some(r) = self.tab_rename.as_ref().filter(|r| r.tab_idx == i) { format!("{}|", r.buf) } else { tab.title.clone() };
                let right_pad = if is_pin || is_renaming { 8 } else { 24 };
                let max_chars = (tx1.saturating_sub(tx0 + right_pad) / 8).max(1);
                let lbl: String = if is_renaming { raw_text.chars().rev().take(max_chars).collect::<Vec<_>>().into_iter().rev().collect() } else { raw_text.chars().take(max_chars).collect() };
                if let Some(r) = self.tab_rename.as_ref().filter(|r| r.tab_idx == i && r.selected && !r.buf.is_empty()) {
                    let sel_w = (r.buf.chars().count() * 8).min(tx1.saturating_sub(tx0 + 10));
                    for py in 6..(TAB_BAR_H - 4).min(h) {
                        for px in (tx0 + 6)..(tx0 + 6 + sel_w).min(tx1 - 2) {
                            buf[py * w + px] = 0x2563eb;
                        }
                    }
                }
                let mut cx = tx0 + 7;
                for ch in lbl.chars() {
                    if ch != ' ' {
                        let (met, bmp) = self.glyph_cache.entry((ch, 12.5f32.to_bits())).or_insert_with(|| Self::rasterize_glyph(&self.fonts, ch, 12.5));
                        let (gx, gy) = (cx as i32 + met.xmin, 20 - met.height as i32 - met.ymin);
                        for by_i in 0..met.height {
                            for bx_i in 0..met.width {
                                let a = bmp[by_i * met.width + bx_i] as u32;
                                if a > 0 && gx + bx_i as i32 >= 0 && gy + by_i as i32 >= 0 {
                                    let idx = (gy as usize + by_i) * w + (gx as usize + bx_i);
                                    if idx < buf.len() { buf[idx] = blend(buf[idx], if is_act || is_renaming { 0xffffff } else { 0xa1a1aa }, a); }
                                }
                            }
                        }
                    }
                    cx += 8;
                }
                if !is_pin && !is_renaming {
                    let close_col = if self.tab_close_hover == Some(i) { 0xf87171 } else { 0x9ca3af };
                    let (met, bmp) = self.glyph_cache.entry(('x', 12.0f32.to_bits())).or_insert_with(|| Self::rasterize_glyph(&self.fonts, 'x', 12.0));
                    let (gx, gy) = (tx1.saturating_sub(18) as i32 + met.xmin, 19 - met.height as i32 - met.ymin);
                    for by_i in 0..met.height {
                        for bx_i in 0..met.width {
                            let a = bmp[by_i * met.width + bx_i] as u32;
                            if a > 0 && gx + bx_i as i32 >= 0 && gy + by_i as i32 >= 0 {
                                let idx = (gy as usize + by_i) * w + (gx as usize + bx_i);
                                if idx < buf.len() { buf[idx] = blend(buf[idx], close_col, a); }
                            }
                        }
                    }
                }
            }
            let plus_x = rects.last().map(|(_, x1, _)| *x1 + 4).unwrap_or(4).min(w.saturating_sub(30));
            if self.plus_hover {
                for py in 4..(TAB_BAR_H - 3).min(h) { for px in plus_x..(plus_x + 24).min(w) { buf[py * w + px] = 0x3f3f46; } }
            }
            let (met, bmp) = self.glyph_cache.entry(('+', 15.0f32.to_bits())).or_insert_with(|| Self::rasterize_glyph(&self.fonts, '+', 15.0));
            let (gx, gy) = ((plus_x + 7) as i32 + met.xmin, 20 - met.height as i32 - met.ymin);
            for by_i in 0..met.height {
                for bx_i in 0..met.width {
                    let a = bmp[by_i * met.width + bx_i] as u32;
                    if a > 0 && gx + bx_i as i32 >= 0 && gy + by_i as i32 >= 0 {
                        let idx = (gy as usize + by_i) * w + (gx as usize + bx_i);
                        if idx < buf.len() { buf[idx] = blend(buf[idx], 0xe5e7eb, a); }
                    }
                }
            }
        }

        if let Some(tm) = &self.tab_menu {
            let is_pinned = self.tabs.get(tm.tab_idx).map(|t| t.pinned).unwrap_or(false);
            let items = [if is_pinned { "Unpin Tab" } else { "Pin Tab" }, "Rename Tab", "Close Tab"];
            let (mw, mh) = (130usize, items.len() * 24 + 6);
            let mx = tm.x.min(w.saturating_sub(mw + 2));
            let my = tm.y.min(h.saturating_sub(mh + 2));
            for dy in 0..mh {
                for dx in 0..mw {
                    let bdr = dx == 0 || dx + 1 == mw || dy == 0 || dy + 1 == mh;
                    buf[(my + dy) * w + (mx + dx)] = if bdr { 0x71717a } else { 0x18181b };
                }
            }
            for (idx, label) in items.iter().enumerate() {
                let ry = my + 3 + idx * 24;
                if tm.hover == Some(idx) {
                    for dy in 0..24 { for dx in 2..(mw - 2) { buf[(ry + dy) * w + (mx + dx)] = 0x3f3f46; } }
                }
                let mut cx = mx + 10;
                for ch in label.chars() {
                    if ch != ' ' {
                        let (met, bmp) = self.glyph_cache.entry((ch, 13.0f32.to_bits())).or_insert_with(|| Self::rasterize_glyph(&self.fonts, ch, 13.0));
                        let (gx, gy) = (cx as i32 + met.xmin, ry as i32 + 17 - met.height as i32 - met.ymin);
                        for by_i in 0..met.height {
                            for bx_i in 0..met.width {
                                let a = bmp[by_i * met.width + bx_i] as u32;
                                if a > 0 && gx + bx_i as i32 >= 0 && gy + by_i as i32 >= 0 {
                                    let idx = (gy as usize + by_i) * w + (gx as usize + bx_i);
                                    if idx < buf.len() { buf[idx] = blend(buf[idx], 0xffffff, a); }
                                }
                            }
                        }
                    }
                    cx += 8;
                }
            }
        }

        if let Some(s) = &self.search {
            let bar_h = 30usize;
            let bar_w = 340usize.min(w.saturating_sub(16));
            let bx = w.saturating_sub(bar_w + 12);
            let by = h.saturating_sub(bar_h + 10);
            for dy in 0..bar_h {
                for dx in 0..bar_w {
                    let bdr = dx == 0 || dx + 1 == bar_w || dy == 0 || dy + 1 == bar_h;
                    buf[(by + dy) * w + (bx + dx)] = if bdr { 0x71717a } else { 0x18181b };
                }
            }
            let status = if s.query.is_empty() { "Find...".to_string() }
                else if s.matches.is_empty() { "0/0".to_string() }
                else { format!("{}/{}", s.current + 1, s.matches.len()) };
            let mut sx = bx + bar_w - 10 - status.len() * 7;
            for ch in status.chars() {
                let (met, bmp) = self.glyph_cache.entry((ch, 12.0f32.to_bits())).or_insert_with(|| Self::rasterize_glyph(&self.fonts, ch, 12.0));
                let gx = sx as i32 + met.xmin;
                let gy = by as i32 + 20 - met.height as i32 - met.ymin;
                for by_i in 0..met.height {
                    for bx_i in 0..met.width {
                        let a = bmp[by_i * met.width + bx_i] as u32;
                        if a > 0 && gx + bx_i as i32 >= 0 && gy + by_i as i32 >= 0 {
                            let idx = (gy as usize + by_i) * w + (gx as usize + bx_i);
                            buf[idx] = blend(buf[idx], 0x9ca3af, a);
                        }
                    }
                }
                sx += 7;
            }
            let prompt = format!("Find: {}", s.query);
            let max_c = (bar_w.saturating_sub(24 + status.len() * 7)) / 8;
            let vis: String = prompt.chars().rev().take(max_c).collect::<Vec<_>>().into_iter().rev().collect();
            let mut cx = bx + 10;
            for ch in vis.chars() {
                if ch != ' ' {
                    let (met, bmp) = self.glyph_cache.entry((ch, 13.5f32.to_bits())).or_insert_with(|| Self::rasterize_glyph(&self.fonts, ch, 13.5));
                    let gx = cx as i32 + met.xmin;
                    let gy = by as i32 + 20 - met.height as i32 - met.ymin;
                    for by_i in 0..met.height {
                        for bx_i in 0..met.width {
                            let a = bmp[by_i * met.width + bx_i] as u32;
                            if a > 0 && gx + bx_i as i32 >= 0 && gy + by_i as i32 >= 0 {
                                let idx = (gy as usize + by_i) * w + (gx as usize + bx_i);
                                buf[idx] = blend(buf[idx], 0xffffff, a);
                            }
                        }
                    }
                }
                cx += 8;
            }
        }

        if let Some(m) = &self.menu {
            let mh = MENU_ITEMS.len() * MENU_ROW_H + 8;
            let mx = m.x.min(w.saturating_sub(MENU_W + 2));
            let my = m.y.min(h.saturating_sub(mh + 2));
            for dy in 0..mh {
                for dx in 0..MENU_W {
                    let border = dx == 0 || dx + 1 == MENU_W || dy == 0 || dy + 1 == mh;
                    buf[(my + dy) * w + (mx + dx)] = if border { 0x71717a } else { 0x18181b };
                }
            }
            for (idx, (label, shortcut)) in MENU_ITEMS.iter().enumerate() {
                let ry = my + 4 + idx * MENU_ROW_H;
                if m.hover == Some(idx) {
                    for dy in 0..MENU_ROW_H {
                        for dx in 2..(MENU_W - 2) {
                            buf[(ry + dy) * w + (mx + dx)] = 0x3f3f46;
                        }
                    }
                }
                let mut cx = mx + 10;
                for ch in label.chars() {
                    if ch != ' ' {let (met, bmp) = self.glyph_cache.entry((ch, 13.5f32.to_bits())).or_insert_with(|| Self::rasterize_glyph(&self.fonts, ch, 13.5));
let gx = cx as i32 + met.xmin;
let gy = ry as i32 + 18 - met.height as i32 - met.ymin;
for by in 0..met.height {
for bx in 0..met.width {
let a = bmp[by * met.width + bx] as u32;
if a > 0 && gx + bx as i32 >= 0 && gy + by as i32 >= 0 {
let p = (gy as usize + by) * w + (gx as usize + bx);
buf[p] = blend(buf[p], 0xffffff, a);
}
}
}
}
cx += 8;
}
let mut sx = mx + MENU_W - 10 - shortcut.len() * 7;
for ch in shortcut.chars() {
let (met, bmp) = self.glyph_cache.entry((ch, 11.5f32.to_bits())).or_insert_with(|| Self::rasterize_glyph(&self.fonts, ch, 11.5));
let gx = sx as i32 + met.xmin;
let gy = ry as i32 + 17 - met.height as i32 - met.ymin;
for by in 0..met.height {
for bx in 0..met.width {
let a = bmp[by * met.width + bx] as u32;
if a > 0 && gx + bx as i32 >= 0 && gy + by as i32 >= 0 {
let p = (gy as usize + by) * w + (gx as usize + bx);
buf[p] = blend(buf[p], 0x9ca3af, a);
}
}
}
sx += 7;
}
}
}
let _ = buf.present();
if bell_active {
    let wake_proxy = self.proxy.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(125));
        let _ = wake_proxy.send_event((usize::MAX - 1, false));
    });
}
}
}
fn blend(bg: u32, fg: u32, a: u32) -> u32 {
let inv = 255 - a;
let r = (((fg >> 16) & 0xff) * a + ((bg >> 16) & 0xff) * inv) / 255;
let g = (((fg >> 8) & 0xff) * a + ((bg >> 8) & 0xff) * inv) / 255;
let b = ((fg & 0xff) * a + (bg & 0xff) * inv) / 255;
(r << 16) | (g << 8) | b
}
impl ApplicationHandler<(usize, bool)> for App {
fn resumed(&mut self, event_loop: &ActiveEventLoop) {
if self.window.is_none() {
let attrs = Window::default_attributes()
.with_title("griTTY")
.with_window_icon(make_window_icon())
.with_inner_size(winit::dpi::LogicalSize::new(920.0, 560.0));
let win = Rc::new(event_loop.create_window(attrs).unwrap());
let ctx = Context::new(win.clone()).unwrap();
let surf = Surface::new(&ctx, win.clone()).unwrap();
self.window = Some(win);
self.surface = Some(surf);
self.relayout();
}
}
fn user_event(&mut self, event_loop: &ActiveEventLoop, (id, exited): (usize, bool)) {
if id == usize::MAX - 1 {
    if let Some(w) = &self.window {
        w.request_redraw();
    }
    return;
}
if id == usize::MAX {
    if self.selecting {
        let (px, py) = self.cursor_px;
        let (aid, sy, pad, cw, ch) = (self.active_pane_id(), self.cursor_y_signed, self.theme.padding, self.cell_w, self.cell_h);
        let mut new_end = None;
        if let Some(root) = self.active_root_mut() {
            if let Some(p) = root.find_mut(aid) {
                let zone = (pad + ch * 2) as isize;
                let top_zone = p.rect.y as isize + zone;
                let bot_zone = (p.rect.y + p.rect.h) as isize - zone;
                if sy < top_zone || sy >= bot_zone {
                    let mut st = p.state.lock().unwrap();
                    if st.alt_grid.is_none() && !st.scrollback.is_empty() {
                        let prev = st.scroll_offset;
                        let dist = if sy < top_zone { (top_zone - sy) as usize } else { (sy - bot_zone) as usize };
                        let step = (1 + dist / (ch * 3)).min(5);
                        if sy < top_zone {
                            st.scroll_offset = (st.scroll_offset + step).min(st.scrollback.len());
                        } else {
                            st.scroll_offset = st.scroll_offset.saturating_sub(step);
                        }
                        if st.scroll_offset != prev {
                            let c = (px.saturating_sub(p.rect.x + pad) / cw).min(st.cols - 1);
                            let r = (py.saturating_sub(p.rect.y + pad) / ch).min(st.rows - 1);
                            new_end = Some((c, st.visible_to_abs(r)));
                        }
                    }
                }
            }
        }
        if let Some(ep) = new_end {
            self.sel_end = Some(ep);
            if let Some(w) = &self.window { w.request_redraw(); }
        }
    }
    return;
}
if exited {
    let ti = self.tabs.iter().position(|t| { let mut ps = Vec::new(); t.root.collect_panes(&mut ps); ps.iter().any(|p| p.id == id) });
    if let Some(ti) = ti {
        let old_root = std::mem::replace(&mut self.tabs[ti].root, Node::Empty);
        let (next_root, _) = close_pane(old_root, id);
        match next_root {
            Some(nr) => { if self.tabs[ti].active_id == id { self.tabs[ti].active_id = nr.first_id(); } self.tabs[ti].root = nr; self.relayout(); }
            None => { self.close_tab(ti, event_loop); if self.tabs.is_empty() { return; } }
        }
    }
}
if let Some(w) = &self.window {
w.request_redraw();
}
}
fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
match event {
WindowEvent::CloseRequested => event_loop.exit(),
WindowEvent::Focused(focused) => {
    self.with_active_pane(|p| {
        if p.state.lock().unwrap().focus_events {
            let seq: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
            p.write_bytes(seq);
        }
    });
}
WindowEvent::ModifiersChanged(m) => self.mods = m,
WindowEvent::Resized(sz) => {
if (sz.width, sz.height) == self.last_win_size { return; }
self.last_win_size = (sz.width, sz.height);
self.relayout();
if let Some(w) = &self.window {
w.request_redraw();
}
}
WindowEvent::CursorMoved { position, .. } => {
let (px, py) = (position.x.max(0.0) as usize, position.y.max(0.0) as usize);
self.cursor_px = (px, py);
if self.show_tabs {
    let old = (self.tab_hover, self.tab_close_hover, self.plus_hover);
    (self.tab_hover, self.tab_close_hover, self.plus_hover) = (None, None, false);
    if py < TAB_BAR_H {
        if let Some(win) = &self.window {
            let w = win.inner_size().width as usize;
            let rects = Self::tab_rects(&self.tabs, w);
            for (i, (tx0, tx1, is_pin)) in rects.iter().enumerate() {
                if px >= *tx0 && px < *tx1 {
                    self.tab_hover = Some(i);
                    if !*is_pin && px >= tx1.saturating_sub(22) { self.tab_close_hover = Some(i); }
                    break;
                }
            }
            let plus_x = rects.last().map(|(_, x1, _)| *x1 + 4).unwrap_or(4).min(w.saturating_sub(30));
            if px >= plus_x && px < plus_x + 26 { self.plus_hover = true; }
        }
    }
    if old != (self.tab_hover, self.tab_close_hover, self.plus_hover) { if let Some(w) = &self.window { w.request_redraw(); } }
}
if let (Some(tm), Some(win)) = (&mut self.tab_menu, &self.window) {
    let sz = win.inner_size();
    let (mw, mh) = (130usize, 3 * 24 + 6);
    let mx = tm.x.min((sz.width as usize).saturating_sub(mw + 2));
    let my = tm.y.min((sz.height as usize).saturating_sub(mh + 2));
    let old = tm.hover;
    if px >= mx && px < mx + mw && py >= my + 3 && py < my + 3 + 3 * 24 {
        tm.hover = Some((py - (my + 3)) / 24);
    } else {
        tm.hover = None;
    }
    if old != tm.hover { win.request_redraw(); }
    return;
}
self.cursor_y_signed = position.y as isize;
let mut new_hover = None;
if let Some(root) = self.active_root() {
    let mut panes = Vec::new();
    root.collect_panes(&mut panes);
    for p in panes {
        if px >= p.rect.x && px < p.rect.x + p.rect.w && py >= p.rect.y && py < p.rect.y + p.rect.h {
            let st = p.state.lock().unwrap();
            let c = (px.saturating_sub(p.rect.x + self.theme.padding) / self.cell_w).min(st.cols - 1);
            let r = (py.saturating_sub(p.rect.y + self.theme.padding) / self.cell_h).min(st.rows - 1);
            if let Some((u0, u1, url)) = st.url_at(c, r) {
                new_hover = Some((p.id, u0, u1, url));
            }
            break;
        }
    }
}
if new_hover != self.hovered_url {
    let is_link = new_hover.is_some();
    self.hovered_url = new_hover;
    if let Some(w) = &self.window {
        w.set_cursor(if is_link { CursorIcon::Pointer } else { CursorIcon::Text });
        w.request_redraw();
    }
}
if self.scrollbar_drag {
self.with_active_pane(|p| {
let mut st = p.state.lock().unwrap();
let sb_len = st.scrollback.len();
if sb_len > 0 && p.rect.h > 12 {
let track_y = p.rect.y + 2;
let track_h = p.rect.h - 4;
let rel_y = py.saturating_sub(track_y).min(track_h);
let frac = 1.0 - (rel_y as f32 / track_h as f32);
st.scroll_offset = ((frac * sb_len as f32).round() as usize).min(sb_len);
}
});
if let Some(w) = &self.window { w.request_redraw(); }
return;
}
if let (Some(m), Some(win)) = (&mut self.menu, &self.window) {
let sz = win.inner_size();
let mh = MENU_ITEMS.len() * MENU_ROW_H + 8;
let mx = m.x.min((sz.width as usize).saturating_sub(MENU_W + 2));
let my = m.y.min((sz.height as usize).saturating_sub(mh + 2));
let old = m.hover;
if px >= mx && px < mx + MENU_W && py >= my + 4 && py < my + 4 + MENU_ITEMS.len() * MENU_ROW_H {
m.hover = Some((py - (my + 4)) / MENU_ROW_H);
} else {
m.hover = None;
}
if old != m.hover { win.request_redraw(); }
return;
}
if !self.selecting && !self.mods.state().shift_key() {
    let (pad, cw, ch) = (self.theme.padding, self.cell_w, self.cell_h);
    let (down, last) = (self.mouse_down, self.mouse_cell);
    let mut moved = None;
    self.with_active_pane(|p| {
        let r_ = p.rect;
        if px < r_.x || px >= r_.x + r_.w || py < r_.y || py >= r_.y + r_.h {
            return;
        }
        let (mm, c, r) = {
            let st = p.state.lock().unwrap();
            let c = (px.saturating_sub(r_.x + pad) / cw).min(st.cols - 1);
            let r = (py.saturating_sub(r_.y + pad) / ch).min(st.rows - 1);
            (st.mouse_mode, c, r)
        };
        if (mm == 1003 || (mm == 1002 && down)) && last != Some((c, r)) {
            send_sgr_mouse(p, if down { 32 } else { 35 }, c, r, true);
            moved = Some((c, r));
        }
    });
    if moved.is_some() {
        self.mouse_cell = moved;
    }
}
if self.selecting {
let (pad, cw, ch) = (self.theme.padding, self.cell_w, self.cell_h);
let mut new_end = None;
self.with_active_pane(|p| {
let st = p.state.lock().unwrap();
let c = (px.saturating_sub(p.rect.x + pad) / cw).min(st.cols - 1);
let r = (py.saturating_sub(p.rect.y + pad) / ch).min(st.rows - 1);
new_end = Some((c, st.visible_to_abs(r)));
});
if let Some(ep) = new_end { self.sel_end = Some(ep); }
if let Some(w) = &self.window {
w.request_redraw();
}
}
}
WindowEvent::MouseInput { state, button, .. } => match (button, state) {
(MouseButton::Right, ElementState::Pressed) => {
let (px, py) = self.cursor_px;
self.menu = None;
self.tab_menu = None;
if self.show_tabs && py < TAB_BAR_H {
    if let Some(ti) = self.tab_hover {
        self.tab_menu = Some(TabMenu { tab_idx: ti, x: px, y: py, hover: None });
    } else {
        self.menu = Some(CtxMenu { x: px, y: py, hover: None });
    }
} else {
    self.menu = Some(CtxMenu { x: px, y: py, hover: None });
}
if let Some(w) = &self.window { w.request_redraw(); }
}
(MouseButton::Left, ElementState::Pressed) => {
if let Some(tm) = self.tab_menu.take() {
    if let Some(idx) = tm.hover {
        match idx {
            0 => { self.toggle_pin_tab(tm.tab_idx); }
            1 => {
                if let Some(title) = self.tabs.get(tm.tab_idx).map(|t| t.title.clone()) {
                    self.switch_tab(tm.tab_idx);
                    self.tab_rename = Some(TabRename { tab_idx: tm.tab_idx, buf: title, selected: true });
                }
            }
            2 => { self.close_tab(tm.tab_idx, event_loop); }
            _ => {}
        }
    }
    if let Some(w) = &self.window { w.request_redraw(); }
    return;
}
if self.show_tabs && self.cursor_px.1 < TAB_BAR_H && self.menu.is_none() {
    if let Some(ci) = self.tab_close_hover {
        self.tab_rename = None;
        self.close_tab(ci, event_loop);
    } else if let Some(ti) = self.tab_hover {
        let now = Instant::now();
        let is_dbl = matches!(self.last_tab_click, Some((t, li)) if li == ti && now.duration_since(t).as_millis() < 400);
        self.last_tab_click = Some((now, ti));
        self.switch_tab(ti);
        if is_dbl {
            if let Some(t) = self.tabs.get(ti) {
                self.tab_rename = Some(TabRename { tab_idx: ti, buf: t.title.clone(), selected: true });
            }
        } else {
            self.tab_rename = None;
        }
    } else if self.plus_hover {
        self.tab_rename = None;
        self.new_tab();
    }
    if let Some(w) = &self.window { w.request_redraw(); }
    return;
}
self.tab_rename = None;
if let Some(m) = self.menu.take() {
if let Some(idx) = m.hover {
match idx {
0 => { self.show_tabs = !self.show_tabs; self.relayout(); }
1 => { self.new_tab(); }
2 => {
if let (Some(a), Some(b)) = (self.sel_start, self.sel_end) {
if a != b {
self.with_active_pane(|p| {
let txt = p.state.lock().unwrap().extract_selection(a, b);
set_xclip("clipboard", &txt);
});
}
}
}
3 => {
if let Some(data) = get_xclip("clipboard") {
let aid = self.active_pane_id();
if let Some(root) = self.active_root_mut() {
if let Some(p) = root.find_mut(aid) {
paste_to_pane(p, &data);
}
}
}
}
4 => {
self.open_search();
}
5 | 6 => {
let vert = idx == 5;
let new_id = self.next_id;
self.next_id += 1;
let aid = self.active_pane_id();
let mut split_ok = false;
if let Some(tab) = self.tabs.get_mut(self.active_tab) {
split_ok = tab.root.split_pane(aid, vert, new_id, &self.theme, &self.proxy);
}
if split_ok {
self.set_active_pane_id(new_id);
self.sel_start = None;
self.sel_end = None;
}
self.relayout();
}
7 => {
if let Some(tab) = self.tabs.get_mut(self.active_tab) {
    let old_root = std::mem::replace(&mut tab.root, Node::Empty);
    let (next_root, _) = close_pane(old_root, tab.active_id);
    match next_root {
        Some(nr) => { tab.active_id = nr.first_id(); tab.root = nr; self.sel_start = None; self.sel_end = None; self.relayout(); }
        None => { self.close_tab(self.active_tab, event_loop); }
    }
}
}
_ => {}
}
}
if let Some(w) = &self.window { w.request_redraw(); }
return;
}
if self.mods.state().control_key() {
    if let Some((_, _, _, ref url)) = self.hovered_url {
        let _ = open::that_detached(url);
        return;
    }
}
if !self.mods.state().shift_key() {
    let (px, py) = self.cursor_px;
    let (pad, cw, ch) = (self.theme.padding, self.cell_w, self.cell_h);
    let mut sgr_redraw = false;
    if let Some(tab) = self.tabs.get_mut(self.active_tab) {
        let mut panes = Vec::new();
        tab.root.collect_panes(&mut panes);
        if let Some(hit_id) = panes.iter().find(|p| px >= p.rect.x && px < p.rect.x + p.rect.w && py >= p.rect.y && py < p.rect.y + p.rect.h).map(|p| p.id) {
            tab.active_id = hit_id;
            if let Some(p) = tab.root.find_mut(hit_id) {
                let (mm, c, r) = {
                    let st = p.state.lock().unwrap();
                    let c = (px.saturating_sub(p.rect.x + pad) / cw).min(st.cols - 1);
                    let r = (py.saturating_sub(p.rect.y + pad) / ch).min(st.rows - 1);
                    (st.mouse_mode, c, r)
                };
                if mm != 0 {
                    send_sgr_mouse(p, 0, c, r, true);
                    sgr_redraw = true;
                    self.mouse_down = true;
                }
            }
        }
    }
    if sgr_redraw {
        if let Some(w) = &self.window { w.request_redraw(); }
        return;
    }
}
let (px, py) = self.cursor_px;
if let Some(tab) = self.tabs.get_mut(self.active_tab) {
let mut panes = Vec::new();
tab.root.collect_panes(&mut panes);
for p in panes {
if px >= p.rect.x && px < p.rect.x + p.rect.w && py >= p.rect.y && py < p.rect.y + p.rect.h {
tab.active_id = p.id;
let mut st = p.state.lock().unwrap();
if st.alt_grid.is_none() && !st.scrollback.is_empty() && px + 10 >= p.rect.x + p.rect.w {
self.scrollbar_drag = true;
let track_y = p.rect.y + 2;
let track_h = p.rect.h.saturating_sub(4).max(1);
let rel_y = py.saturating_sub(track_y).min(track_h);
let frac = 1.0 - (rel_y as f32 / track_h as f32);
let sb_len = st.scrollback.len();
st.scroll_offset = ((frac * sb_len as f32).round() as usize).min(sb_len);
break;
}
let c = (px.saturating_sub(p.rect.x + self.theme.padding) / self.cell_w).min(st.cols - 1);
let r = (py.saturating_sub(p.rect.y + self.theme.padding) / self.cell_h).min(st.rows - 1);
let now = Instant::now();
let count = match self.last_click {
Some((t, lc, lr, cnt)) if now.duration_since(t).as_millis() < 400 && lc == c && lr == r => (cnt % 3) + 1,
_ => 1,
};
self.last_click = Some((now, c, r, count));
if count == 2 {
if let Some((a, b)) = st.word_bounds(c, r) {
let a = (a.0, st.visible_to_abs(a.1));
let b = (b.0, st.visible_to_abs(b.1));
self.sel_start = Some(a);
self.sel_end = Some(b);
set_xclip("primary", &st.extract_selection(a, b));
}
} else if count == 3 {
let abs_r = st.visible_to_abs(r);
let (a, b) = ((0, abs_r), (st.cols - 1, abs_r));
self.sel_start = Some(a);
self.sel_end = Some(b);
set_xclip("primary", &st.extract_selection(a, b));
} else {
self.selecting = true;
self.is_selecting.store(true, Ordering::Relaxed);
let abs_pos = (c, st.visible_to_abs(r));
self.sel_start = Some(abs_pos);
self.sel_end = Some((c, st.visible_to_abs(r)));
}
break;
}
}
}
if let Some(w) = &self.window {
w.request_redraw();
}
}
(MouseButton::Left, ElementState::Released) => {
self.mouse_down = false;
if !self.selecting && !self.mods.state().shift_key() {
    let (px, py) = self.cursor_px;
    let (pad, cw, ch) = (self.theme.padding, self.cell_w, self.cell_h);
    let mut sgr_sent = false;
    self.with_active_pane(|p| {
            let (mm, c, r) = {
                let st = p.state.lock().unwrap();
                let c = (px.saturating_sub(p.rect.x + pad) / cw).min(st.cols - 1);
                let r = (py.saturating_sub(p.rect.y + pad) / ch).min(st.rows - 1);
                (st.mouse_mode, c, r)
            };
            if mm != 0 {
                send_sgr_mouse(p, 0, c, r, false);
                sgr_sent = true;
            }
        });
    if sgr_sent { return; }
}
self.selecting = false;
self.is_selecting.store(false, Ordering::Relaxed);
self.scrollbar_drag = false;
if let (Some(a), Some(b)) = (self.sel_start, self.sel_end) {
if a != b {
self.with_active_pane(|p| {
let txt = p.state.lock().unwrap().extract_selection(a, b);
set_xclip("primary", &txt);
});
}
}
}
(MouseButton::Middle, ElementState::Pressed) => {
if self.show_tabs && self.cursor_px.1 < TAB_BAR_H {
    if let Some(ti) = self.tab_hover {
        if !self.tabs.get(ti).map(|t| t.pinned).unwrap_or(false) {
            self.close_tab(ti, event_loop);
            if let Some(w) = &self.window { w.request_redraw(); }
        }
    }
    return;
}
if let Some(data) = get_xclip("primary") {
self.with_active_pane(|p| {
paste_to_pane(p, &data);
});
}
}
_ => {}
},
WindowEvent::MouseWheel { delta, .. } => {
let lines = match delta {
MouseScrollDelta::LineDelta(_, y) => y as isize * 3,
MouseScrollDelta::PixelDelta(p) => (p.y / 12.0) as isize,
};
let (selecting, (px, py), pad, cw, ch) = (self.selecting, self.cursor_px, self.theme.padding, self.cell_w, self.cell_h);
let mut new_end = None;
self.with_active_pane(|p| {
let is_alt = {
let mut st = p.state.lock().unwrap();
if st.alt_grid.is_none() {
let max_sb = st.scrollback.len() as isize;
st.scroll_offset = (st.scroll_offset as isize + lines).clamp(0, max_sb) as usize;
if selecting {
    let c = (px.saturating_sub(p.rect.x + pad) / cw).min(st.cols - 1);
    let r = (py.saturating_sub(p.rect.y + pad) / ch).min(st.rows - 1);
    new_end = Some((c, st.visible_to_abs(r)));
}
false
} else {
true
}
};
let (mm, mc, mr) = {
let st = p.state.lock().unwrap();
let c = (px.saturating_sub(p.rect.x + pad) / cw).min(st.cols - 1);
let r = (py.saturating_sub(p.rect.y + pad) / ch).min(st.rows - 1);
(st.mouse_mode, c, r)
};
if mm != 0 && lines != 0 {
let btn = if lines > 0 { 64 } else { 65 };
for _ in 0..lines.unsigned_abs().min(10) {
send_sgr_mouse(p, btn, mc, mr, true);
}
} else if is_alt && lines != 0 {
let seq: &[u8] = if lines > 0 { b"\x1b[A" } else { b"\x1b[B" };
for _ in 0..lines.unsigned_abs().min(10) {
p.write_bytes(seq);
}
}
});
if let Some(ep) = new_end { self.sel_end = Some(ep); }
if let Some(w) = &self.window {
w.request_redraw();
}
}
WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
let ctrl = self.mods.state().control_key();
let shift = self.mods.state().shift_key();
if let Some(mut ren) = self.tab_rename.take() {
    match &event.logical_key {
        Key::Named(NamedKey::Escape) => {}
        Key::Named(NamedKey::Enter) => {
            if let Some(t) = self.tabs.get_mut(ren.tab_idx) {
                let trimmed = ren.buf.trim().to_string();
                if trimmed.is_empty() {
                    t.custom_title = None;
                    t.title = "griTTY".into();
                } else {
                    t.custom_title = Some(trimmed.clone());
                    t.title = trimmed;
                }
            }
        }
        Key::Named(NamedKey::Backspace | NamedKey::Delete) => {
            if ctrl || ren.selected { ren.buf.clear(); } else { ren.buf.pop(); }
            ren.selected = false;
            self.tab_rename = Some(ren);
        }
        Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight | NamedKey::Home | NamedKey::End) => {
            ren.selected = false;
            self.tab_rename = Some(ren);
        }
        Key::Named(NamedKey::Space) => {
            if ren.selected { ren.buf.clear(); ren.selected = false; }
            ren.buf.push(' ');
            self.tab_rename = Some(ren);
        }
        Key::Character(txt) if ctrl && txt.eq_ignore_ascii_case("a") => {
            ren.selected = true;
            self.tab_rename = Some(ren);
        }
        Key::Character(txt) if !ctrl => {
            if ren.selected { ren.buf.clear(); ren.selected = false; }
            ren.buf.push_str(txt.as_str());
            self.tab_rename = Some(ren);
        }
        _ => {
            self.tab_rename = Some(ren);
        }
    }
    if let Some(w) = &self.window { w.request_redraw(); }
    return;
}
if ctrl {
if let Key::Character(ref s) = event.logical_key {
match s.as_str() {
"=" | "+" => { self.set_zoom(self.theme.font_size + 1.5); if let Some(w) = &self.window { w.request_redraw(); } return; }
"-" | "_" => { self.set_zoom(self.theme.font_size - 1.5); if let Some(w) = &self.window { w.request_redraw(); } return; }
"0" | ")" => { self.set_zoom(self.theme.base_font_size); if let Some(w) = &self.window { w.request_redraw(); } return; }
_ => {}
}
}
}
if ctrl && matches!(event.logical_key, Key::Named(NamedKey::Tab)) {
    if !self.tabs.is_empty() {
        let len = self.tabs.len();
        let next = if shift { (self.active_tab + len - 1) % len } else { (self.active_tab + 1) % len };
        self.switch_tab(next);
        if let Some(w) = &self.window { w.request_redraw(); }
    }
    return;
}
if ctrl && shift {
match &event.logical_key {
Key::Character(s) => match s.to_lowercase().as_str() {
"e" | "o" => {
let vert = s.eq_ignore_ascii_case("e");
let new_id = self.next_id;
self.next_id += 1;
let aid = self.active_pane_id();
let mut split_ok = false;
if let Some(tab) = self.tabs.get_mut(self.active_tab) {
split_ok = tab.root.split_pane(aid, vert, new_id, &self.theme, &self.proxy);
}
if split_ok {
self.set_active_pane_id(new_id);
self.sel_start = None;
self.sel_end = None;
}
self.relayout();
if let Some(w) = &self.window { w.request_redraw(); }
return;
}
"t" => { if !self.show_tabs { self.show_tabs = true; } self.new_tab(); if let Some(w) = &self.window { w.request_redraw(); } return; }
"w" => {
if let Some(tab) = self.tabs.get_mut(self.active_tab) {
    let old_root = std::mem::replace(&mut tab.root, Node::Empty);
    let (next_root, _) = close_pane(old_root, tab.active_id);
    match next_root {
        Some(nr) => { tab.active_id = nr.first_id(); tab.root = nr; self.sel_start = None; self.sel_end = None; self.relayout(); if let Some(w) = &self.window { w.request_redraw(); } }
        None => { self.close_tab(self.active_tab, event_loop); if let Some(w) = &self.window { w.request_redraw(); } }
    }
}
return;
}
"v" => {
if let Some(data) = get_xclip("clipboard") {
self.with_active_pane(|p| {
paste_to_pane(p, &data);
});
}
return;
}
"r" => {
self.reload_config();
if let Some(w) = &self.window { w.request_redraw(); }
return;
}
"f" | "\u{6}" => {
self.open_search();
if let Some(w) = &self.window { w.request_redraw(); }
return;
}
"c" => {
if let (Some(a), Some(b)) = (self.sel_start, self.sel_end) {
if a != b {
self.with_active_pane(|p| {
let txt = p.state.lock().unwrap().extract_selection(a, b);
set_xclip("clipboard", &txt);
});
}
}
return;
}
_ => {}
},
Key::Named(NamedKey::PageUp | NamedKey::PageDown) => {
let up = matches!(event.logical_key, Key::Named(NamedKey::PageUp));
let mut jumped = false;
self.with_active_pane(|p| {
let mut st = p.state.lock().unwrap();
if st.alt_grid.is_none() && !st.prompt_rows.is_empty() {
let sb = st.scrollback.len();
let curr_top = sb.saturating_sub(st.scroll_offset);
let target = if up {
st.prompt_rows.iter().rev().find(|&&r| r < curr_top).copied()
} else {
st.prompt_rows.iter().find(|&&r| r > curr_top).copied()
};
if let Some(t) = target {
st.scroll_offset = sb.saturating_sub(t).min(sb);
} else if !up {
st.scroll_offset = 0;
}
jumped = true;
}
});
if jumped { if let Some(w) = &self.window { w.request_redraw(); } }
return;
}
Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown) => {
if let Some(root) = self.active_root() {
let mut panes = Vec::new();
root.collect_panes(&mut panes);
if let Some(idx) = panes.iter().position(|p| p.id == self.active_pane_id()) {
self.set_active_pane_id(panes[(idx + 1) % panes.len()].id);
if let Some(w) = &self.window { w.request_redraw(); }
}
}
return;
}
Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp) => {
if let Some(root) = self.active_root() {
let mut panes = Vec::new();
root.collect_panes(&mut panes);
if let Some(idx) = panes.iter().position(|p| p.id == self.active_pane_id()) {
self.set_active_pane_id(panes[(idx + panes.len() - 1) % panes.len()].id);
if let Some(w) = &self.window { w.request_redraw(); }
}
}
return;
}
_ => {}
}
}
if self.search.is_some() {
    match &event.logical_key {
        Key::Named(NamedKey::Escape) => { self.search = None; }
        Key::Named(NamedKey::Enter) | Key::Named(NamedKey::ArrowUp)
            if shift || matches!(event.logical_key, Key::Named(NamedKey::ArrowUp)) => { self.step_search(-1); }
        Key::Named(NamedKey::Enter) | Key::Named(NamedKey::ArrowDown) => { self.step_search(1); }
        Key::Named(NamedKey::Backspace) => {
            if let Some(s) = &mut self.search { if ctrl { s.query.clear(); } else { s.query.pop(); } }
            self.rebuild_search();
        }
        Key::Named(NamedKey::Space) => {
            if let Some(s) = &mut self.search { s.query.push(' '); }
            self.rebuild_search();
        }
        Key::Character(txt) if !ctrl => {
            if let Some(s) = &mut self.search { s.query.push_str(txt.as_str()); }
            self.rebuild_search();
        }
        _ => {}
    }
    if let Some(w) = &self.window { w.request_redraw(); }
    return;
}
if ctrl && self.mods.state().alt_key() && !shift {
    let resize_args = match event.logical_key {
        Key::Named(NamedKey::ArrowLeft) => Some((true, -0.05)),
        Key::Named(NamedKey::ArrowRight) => Some((true, 0.05)),
        Key::Named(NamedKey::ArrowUp) => Some((false, -0.05)),
        Key::Named(NamedKey::ArrowDown) => Some((false, 0.05)),
        _ => None,
    };
    if let Some((vert, delta)) = resize_args {
        let aid = self.active_pane_id();
        if let Some(root) = self.active_root_mut() {
            if root.resize_split(aid, vert, delta) {
                self.relayout();
                if let Some(w) = &self.window { w.request_redraw(); }
            }
        }
        return;
    }
}
if ctrl && !shift && event.logical_key == Key::Named(NamedKey::Insert) {
    if let (Some(a), Some(b)) = (self.sel_start, self.sel_end) {
        if a != b {
            self.with_active_pane(|p| {
                let txt = p.state.lock().unwrap().extract_selection(a, b);
                set_xclip("clipboard", &txt);
            });
        }
    }
    return;
}
if shift && !ctrl && event.logical_key == Key::Named(NamedKey::Insert) {
    if let Some(data) = get_xclip("clipboard") {
        self.with_active_pane(|p| {
            paste_to_pane(p, &data);
        });
    }
    return;
}
if shift && !ctrl {
    let sb_action = match event.logical_key {
        Key::Named(NamedKey::PageUp) => Some(0i8),
        Key::Named(NamedKey::PageDown) => Some(1i8),
        Key::Named(NamedKey::Home) => Some(2i8),
        Key::Named(NamedKey::End) => Some(3i8),
        _ => None,
    };
    if let Some(act) = sb_action {
        self.with_active_pane(|p| {
            let mut st = p.state.lock().unwrap();
            if st.alt_grid.is_none() {
                let half = (st.rows / 2).max(1);
                let max_sb = st.scrollback.len();
                st.scroll_offset = match act {
                    0 => (st.scroll_offset + half).min(max_sb),
                    1 => st.scroll_offset.saturating_sub(half),
                    2 => max_sb,
                    _ => 0,
                };
            }
        });
        if let Some(w) = &self.window {
            w.request_redraw();
        }
        return;
    }
}
let kbd_flags = self.active_root().and_then(|r| {
    let mut panes = Vec::new();
    r.collect_panes(&mut panes);
    panes.into_iter().find(|p| p.id == self.active_pane_id()).map(|p| p.state.lock().unwrap().kitty_kbd_flags())
}).unwrap_or(0);
let alt = self.mods.state().alt_key();
let csi_mod = 1u8 + if shift { 1 } else { 0 } + if alt { 2 } else { 0 } + if ctrl { 4 } else { 0 };

let bytes: Option<Vec<u8>> = if kbd_flags != 0 && csi_mod > 1 {
    match &event.logical_key {
        Key::Named(NamedKey::Enter) => Some(format!("\x1b[13;{csi_mod}u").into_bytes()),
        Key::Named(NamedKey::Tab) => Some(format!("\x1b[9;{csi_mod}u").into_bytes()),
        Key::Named(NamedKey::Backspace) => Some(format!("\x1b[127;{csi_mod}u").into_bytes()),
        Key::Named(NamedKey::Escape) => Some(format!("\x1b[27;{csi_mod}u").into_bytes()),
        Key::Character(s) if ctrl || alt => {
            if let Some(ch) = s.chars().next() {
                let code = ch.to_lowercase().next().unwrap_or(ch) as u32;
                Some(format!("\x1b[{code};{csi_mod}u").into_bytes())
            } else {
                None
            }
        }
        _ => None,
    }
} else {
    None
}.or_else(|| match event.logical_key {
Key::Named(NamedKey::Enter) => Some(b"\r".to_vec()),
Key::Named(NamedKey::Backspace) if alt => Some(b"\x1b\x7f".to_vec()),
Key::Named(NamedKey::Backspace) if ctrl => Some(b"\x17".to_vec()),
Key::Named(NamedKey::Backspace) => Some(b"\x7f".to_vec()),
Key::Named(NamedKey::Tab) if shift => Some(b"\x1b[Z".to_vec()),
Key::Named(NamedKey::Tab) => Some(b"\t".to_vec()),
Key::Named(NamedKey::Space) if ctrl => Some(vec![0]),
Key::Named(NamedKey::Space) if alt => Some(b"\x1b ".to_vec()),
Key::Named(NamedKey::Space) => Some(b" ".to_vec()),
Key::Named(NamedKey::Escape) => Some(b"\x1b".to_vec()),
Key::Named(NamedKey::ArrowUp) if alt => Some(b"\x1b[1;3A".to_vec()),
Key::Named(NamedKey::ArrowUp) => Some(b"\x1b[A".to_vec()),
Key::Named(NamedKey::ArrowDown) if alt => Some(b"\x1b[1;3B".to_vec()),
Key::Named(NamedKey::ArrowDown) => Some(b"\x1b[B".to_vec()),
Key::Named(NamedKey::ArrowRight) if ctrl => Some(b"\x1b[1;5C".to_vec()),
Key::Named(NamedKey::ArrowRight) if alt => Some(b"\x1b[1;3C".to_vec()),
Key::Named(NamedKey::ArrowRight) => Some(b"\x1b[C".to_vec()),
Key::Named(NamedKey::ArrowLeft) if ctrl => Some(b"\x1b[1;5D".to_vec()),
Key::Named(NamedKey::ArrowLeft) if alt => Some(b"\x1b[1;3D".to_vec()),
Key::Named(NamedKey::ArrowLeft) => Some(b"\x1b[D".to_vec()),
Key::Named(NamedKey::Home) => Some(b"\x1b[H".to_vec()),
Key::Named(NamedKey::End) => Some(b"\x1b[F".to_vec()),
Key::Named(NamedKey::Insert) => Some(b"\x1b[2~".to_vec()),
Key::Named(NamedKey::Delete) => Some(b"\x1b[3~".to_vec()),
Key::Named(NamedKey::PageUp) => Some(b"\x1b[5~".to_vec()),
Key::Named(NamedKey::PageDown) => Some(b"\x1b[6~".to_vec()),
Key::Named(NamedKey::F1) => Some(b"\x1bOP".to_vec()),
Key::Named(NamedKey::F2) => Some(b"\x1bOQ".to_vec()),
Key::Named(NamedKey::F3) => Some(b"\x1bOR".to_vec()),
Key::Named(NamedKey::F4) => Some(b"\x1bOS".to_vec()),
Key::Named(NamedKey::F5) => Some(b"\x1b[15~".to_vec()),
Key::Named(NamedKey::F6) => Some(b"\x1b[17~".to_vec()),
Key::Named(NamedKey::F7) => Some(b"\x1b[18~".to_vec()),
Key::Named(NamedKey::F8) => Some(b"\x1b[19~".to_vec()),
Key::Named(NamedKey::F9) => Some(b"\x1b[20~".to_vec()),
Key::Named(NamedKey::F10) => Some(b"\x1b[21~".to_vec()),
Key::Named(NamedKey::F11) => Some(b"\x1b[23~".to_vec()),
Key::Named(NamedKey::F12) => Some(b"\x1b[24~".to_vec()),
Key::Character(ref s) if ctrl && matches!(s.as_str(), "[" | "\\" | "]") => Some(vec![s.as_bytes()[0] - 0x40]),
Key::Character(ref s) if ctrl && !shift => {
let b = s.as_bytes().first().copied().unwrap_or(0).to_ascii_lowercase();
if (b'a'..=b'z').contains(&b) { Some(vec![b - b'a' + 1]) } else { None }
}
Key::Character(ref s) if alt && !ctrl => {
let mut out = vec![0x1b];
out.extend_from_slice(s.as_bytes());
Some(out)
}
Key::Character(ref s) => Some(s.as_bytes().to_vec()),
_ => None,
});
if let Some(b) = bytes {
self.selecting = false;
self.is_selecting.store(false, Ordering::Relaxed);
self.sel_start = None;
self.sel_end = None;
self.with_active_pane(|p| {
let app_cursor = {
    let mut st = p.state.lock().unwrap();
    st.scroll_offset = 0;
    st.app_cursor
};
let mut out = b.clone();
if app_cursor && out.len() == 3 && out.starts_with(b"\x1b[") && b"ABCDHF".contains(&out[2]) {
    out[1] = b'O';
}
p.write_bytes(&out);
});
}
}
WindowEvent::RedrawRequested => self.render(),
_ => {}
}
}
}
fn main() {
let opts = parse_cli();
let theme = load_theme();
let fonts = load_fonts(theme.font_path.as_deref());
let (metrics, _) = fonts[0].rasterize('M', theme.font_size);
let cell_w = metrics.advance_width.ceil() as usize;
let cell_h = (theme.font_size * 1.25).ceil() as usize;
let event_loop = EventLoop::<(usize, bool)>::with_user_event().build().unwrap();
let proxy = event_loop.create_proxy();
let is_selecting = Arc::new(AtomicBool::new(false));
let sel_flag = is_selecting.clone();
let tick_proxy = proxy.clone();
thread::spawn(move || loop {
    thread::sleep(Duration::from_millis(16));
    if sel_flag.load(Ordering::Relaxed) {
        let _ = tick_proxy.send_event((usize::MAX, false));
    }
});
let mut app = App {
opts,
        created_at: Instant::now(),
        tabs: Vec::new(),
        active_tab: 0,
        show_tabs: false,
        tab_hover: None,
        tab_close_hover: None,
        plus_hover: false,
        tab_menu: None,
        tab_rename: None,
        last_tab_click: None,
        next_id: 1,
proxy,
fonts,
        glyph_cache: HashMap::new(),
        hovered_url: None,
theme,
cell_w,
cell_h,
mods: Modifiers::default(),
cursor_px: (0, 0),
        cursor_y_signed: 0,
selecting: false,
        is_selecting,
scrollbar_drag: false,
        mouse_down: false,
        mouse_cell: None,
sel_start: None,
sel_end: None,
last_click: None,
last_title: String::new(),
        last_win_size: (0, 0),
menu: None,
        search: None,
window: None,
surface: None,
};
event_loop.run_app(&mut app).unwrap();
}

