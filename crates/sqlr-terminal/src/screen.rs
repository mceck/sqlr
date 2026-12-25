//! The terminal parser and the snapshot the UI paints.

use parking_lot::Mutex;
use std::num::NonZeroU16;

/// A terminal colour: the theme default, an ANSI index, or true colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermColor {
    Default,
    Idx(u8),
    Rgb(u8, u8, u8),
}

impl From<vt100::Color> for TermColor {
    fn from(value: vt100::Color) -> Self {
        match value {
            vt100::Color::Default => Self::Default,
            vt100::Color::Idx(i) => Self::Idx(i),
            vt100::Color::Rgb(r, g, b) => Self::Rgb(r, g, b),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellView {
    pub text: String,
    pub fg: TermColor,
    pub bg: TermColor,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    /// The first half of a wide character; the next cell is its continuation.
    pub wide: bool,
}

impl Default for CellView {
    fn default() -> Self {
        Self {
            text: " ".into(),
            fg: TermColor::Default,
            bg: TermColor::Default,
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            inverse: false,
            wide: false,
        }
    }
}

impl CellView {
    fn from_cell(cell: &vt100::Cell) -> Self {
        Self {
            text: cell.contents().to_string(),
            fg: cell.fgcolor().into(),
            bg: cell.bgcolor().into(),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
            wide: cell.is_wide(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Bar,
}

pub use vt100::{MouseProtocolEncoding, MouseProtocolMode};

/// One painted screen, with the scrollback position already applied.
#[derive(Clone, Debug, Default)]
pub struct ScreenSnapshot {
    pub rows: u16,
    pub cols: u16,
    /// Row-major cells, `rows * cols`.
    pub cells: Vec<CellView>,
    pub cursor: (u16, u16),
    pub cursor_visible: bool,
    pub cursor_shape: CursorShape,
    pub alternate: bool,
    pub bracketed_paste: bool,
    pub application_cursor: bool,
    /// How the application asked for mouse reports; `None` means the terminal keeps the mouse.
    pub mouse_mode: MouseProtocolMode,
    pub mouse_encoding: MouseProtocolEncoding,
    /// The kitty keyboard protocol flags the application pushed.
    pub kitty_flags: u16,
    pub scrollback_len: usize,
    pub scrollback_offset: usize,
}

impl ScreenSnapshot {
    pub fn cell(&self, row: u16, col: u16) -> Option<&CellView> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        self.cells
            .get(usize::from(row) * usize::from(self.cols) + usize::from(col))
    }

    /// The text between two cell positions, `end` exclusive; rows joined with `\n`.
    pub fn text_between(&self, start: (u16, u16), end: (u16, u16)) -> String {
        let (start, end) = ordered(start, end);
        let mut out = String::new();
        let mut row = start.0;
        let mut col = start.1;
        loop {
            if row > end.0 || (row == end.0 && col >= end.1) {
                break;
            }
            if let Some(cell) = self.cell(row, col) {
                let continuation = col > 0
                    && self
                        .cell(row, col - 1)
                        .is_some_and(|previous| previous.wide);
                if continuation {
                    // The second half of a wide character adds no text. A selection that
                    // starts on it still takes the character it belongs to.
                    if (row, col) == start
                        && let Some(previous) = self.cell(row, col - 1)
                    {
                        out.push_str(&previous.text);
                    }
                } else if cell.wide {
                    out.push_str(&cell.text);
                } else if cell.text.is_empty() {
                    out.push(' ');
                } else {
                    out.push_str(&cell.text);
                }
            }
            col += 1;
            if col >= self.cols {
                col = 0;
                row += 1;
                if row <= end.0 {
                    out.push('\n');
                }
            }
        }
        // The grid pads every line; drop it from the end of each line.
        out.split('\n')
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn ordered(a: (u16, u16), b: (u16, u16)) -> ((u16, u16), (u16, u16)) {
    if (a.0, a.1) <= (b.0, b.1) {
        (a, b)
    } else {
        (b, a)
    }
}

/// The parser plus its lock: the reader thread feeds it and the UI snapshots it.
pub struct Emulator {
    parser: Mutex<vt100::Parser>,
    /// The scrollback rows the session was configured with; `clear` rebuilds the parser.
    scrollback: usize,
    kitty: Mutex<KittyKeyboard>,
    bell: std::sync::atomic::AtomicBool,
    bell_scan: Mutex<BellScan>,
}

impl Emulator {
    pub fn new(rows: u16, cols: u16, scrollback: usize) -> Self {
        Self {
            parser: Mutex::new(vt100::Parser::new(nz(rows), nz(cols), scrollback)),
            scrollback,
            kitty: Mutex::new(KittyKeyboard::default()),
            bell: std::sync::atomic::AtomicBool::new(false),
            bell_scan: Mutex::new(BellScan::default()),
        }
    }

    pub fn feed(&self, bytes: &[u8]) {
        if self.bell_scan.lock().rings(bytes) {
            self.bell.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.parser.lock().process(bytes);
        self.kitty.lock().feed(bytes);
    }

    /// Replies the application asked for while it fed bytes (the kitty keyboard query).
    pub fn take_responses(&self) -> Vec<u8> {
        self.kitty.lock().take_responses()
    }

    /// Takes the visual bell raised since the last call.
    pub fn take_bell(&self) -> bool {
        self.bell.swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    /// The number of rows kept above the live screen.
    pub fn scrollback_len(&self) -> usize {
        self.parser.lock().screen().scrollback_len()
    }

    pub fn resize(&self, rows: u16, cols: u16) {
        self.parser.lock().set_size(nz(rows), nz(cols));
    }

    pub fn clear(&self) {
        let mut parser = self.parser.lock();
        let (rows, cols) = parser.screen().size();
        *parser = vt100::Parser::new(rows, cols, self.scrollback);
    }

    /// A snapshot at `scrollback_offset` (0 is the live screen), without disturbing the
    /// screen's own scroll position.
    pub fn snapshot(&self, scrollback_offset: usize) -> ScreenSnapshot {
        let mut parser = self.parser.lock();
        let screen = parser.screen_mut();
        let previous = screen.scrollback();
        screen.set_scrollback(scrollback_offset);
        let mut snapshot = read_screen(screen);
        screen.set_scrollback(previous);
        snapshot.kitty_flags = self.kitty.lock().flags;
        snapshot
    }
}

/// Finds the real bells in the output. BEL (0x07) also terminates OSC strings such as the
/// window title, which full-screen agents rewrite on every frame; those are not bells.
#[derive(Debug, Default)]
struct BellScan {
    state: BellState,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum BellState {
    #[default]
    Ground,
    Escape,
    /// Inside an OSC, DCS, SOS, PM or APC string.
    String,
    StringEscape,
}

impl BellScan {
    fn rings(&mut self, bytes: &[u8]) -> bool {
        let mut rang = false;
        for &byte in bytes {
            self.state = match (self.state, byte) {
                (BellState::Ground, 0x07) => {
                    rang = true;
                    BellState::Ground
                }
                (BellState::Ground, 0x1b) => BellState::Escape,
                (BellState::Escape, b']' | b'P' | b'X' | b'^' | b'_') => BellState::String,
                (BellState::Escape, 0x1b) => BellState::Escape,
                (BellState::Escape, _) => BellState::Ground,
                (BellState::String, 0x07 | 0x18 | 0x1a) => BellState::Ground,
                (BellState::String, 0x1b) => BellState::StringEscape,
                (BellState::String, _) => BellState::String,
                (BellState::StringEscape, b'\\') => BellState::Ground,
                (BellState::StringEscape, 0x1b) => BellState::StringEscape,
                (BellState::StringEscape, _) => BellState::String,
                (state, _) => state,
            };
        }
        rang
    }
}

/// The kitty keyboard protocol: the flags an application pushes and the terminal's reply
/// to its support query (`CSI ? u`).
#[derive(Debug, Default)]
struct KittyKeyboard {
    scan: Scan,
    flags: u16,
    stack: Vec<u16>,
    responses: Vec<u8>,
}

#[derive(Debug, Default)]
enum Scan {
    #[default]
    Ground,
    Escape,
    Csi(Vec<u8>),
}

impl KittyKeyboard {
    fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            match &mut self.scan {
                Scan::Ground => {
                    if byte == 0x1b {
                        self.scan = Scan::Escape;
                    }
                }
                Scan::Escape => {
                    self.scan = if byte == b'[' {
                        Scan::Csi(Vec::new())
                    } else if byte == 0x1b {
                        Scan::Escape
                    } else {
                        Scan::Ground
                    };
                }
                Scan::Csi(body) => {
                    if (0x40..=0x7e).contains(&byte) {
                        let body = std::mem::take(body);
                        self.sequence(&body, byte);
                        self.scan = Scan::Ground;
                    } else if body.len() < 32 {
                        body.push(byte);
                    } else {
                        self.scan = Scan::Ground;
                    }
                }
            }
        }
    }

    fn take_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.responses)
    }

    fn sequence(&mut self, body: &[u8], final_byte: u8) {
        if final_byte != b'u' {
            return;
        }
        match body.split_first() {
            Some((b'?', [])) => {
                // The support query: answer with the current flags; the reply itself tells
                // the application the protocol is supported.
                self.responses
                    .extend_from_slice(format!("\x1b[?{}u", self.flags).as_bytes());
            }
            Some((b'>', rest)) => {
                let flags = parse_flags(rest);
                self.stack.push(self.flags);
                if self.stack.len() > 16 {
                    self.stack.remove(0);
                }
                self.flags = flags;
            }
            Some((b'<', rest)) => {
                let count = parse_flags(rest).max(1);
                for _ in 0..count {
                    self.flags = self.stack.pop().unwrap_or(0);
                }
            }
            Some((b'=', rest)) => {
                let mut parts = rest.split(|b| *b == b';');
                let flags = parse_flags(parts.next().unwrap_or_default());
                let mode = parse_flags(parts.next().unwrap_or_default()).max(1);
                self.flags = match mode {
                    2 => self.flags | flags,
                    3 => self.flags & !flags,
                    _ => flags,
                };
            }
            _ => {}
        }
    }
}

fn parse_flags(bytes: &[u8]) -> u16 {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(0)
}

fn nz(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value).unwrap_or(NonZeroU16::MIN)
}

fn read_screen(screen: &vt100::Screen) -> ScreenSnapshot {
    let (rows, cols) = screen.size();
    let (rows, cols) = (rows.get(), cols.get());
    let mut cells = Vec::with_capacity(usize::from(rows) * usize::from(cols));
    for row in 0..rows {
        for col in 0..cols {
            cells.push(
                screen
                    .cell(row, col)
                    .map(CellView::from_cell)
                    .unwrap_or_default(),
            );
        }
    }
    // The cursor moves down with its line while the history is on screen.
    let (row, col) = screen.cursor_position();
    let row = usize::from(row) + screen.scrollback();
    let on_screen = row < usize::from(rows);
    let row = u16::try_from(row).unwrap_or(u16::MAX);
    ScreenSnapshot {
        rows,
        cols,
        cells,
        cursor: (row, col),
        cursor_visible: on_screen && !screen.hide_cursor(),
        cursor_shape: match screen.cursor_style() {
            vt100::CursorStyle::BlinkUnderline | vt100::CursorStyle::SteadyUnderline => {
                CursorShape::Underline
            }
            vt100::CursorStyle::BlinkVerticalBar | vt100::CursorStyle::SteadyVerticalBar => {
                CursorShape::Bar
            }
            _ => CursorShape::Block,
        },
        alternate: screen.alternate_screen(),
        bracketed_paste: screen.bracketed_paste(),
        application_cursor: screen.application_cursor(),
        mouse_mode: screen.mouse_protocol_mode(),
        mouse_encoding: screen.mouse_protocol_encoding(),
        kitty_flags: 0,
        scrollback_len: screen.scrollback_len(),
        scrollback_offset: screen.scrollback(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emulator() -> Emulator {
        Emulator::new(4, 20, 100)
    }

    #[test]
    fn clearing_keeps_the_scrollback_capacity() {
        let em = Emulator::new(2, 10, 100);
        for _ in 0..10 {
            em.feed(b"line\r\n");
        }
        assert!(em.scrollback_len() > 0);
        em.clear();
        for _ in 0..10 {
            em.feed(b"line\r\n");
        }
        assert!(
            em.scrollback_len() > 0,
            "clear must not disable the configured scrollback"
        );
    }

    #[test]
    fn bell_rings_only_outside_strings() {
        let em = emulator();
        em.feed(b"\x1b]0;title\x07");
        assert!(!em.take_bell());
        em.feed(b"\x1b]0;spl");
        em.feed(b"it\x07\x1b]2;x\x1b\\");
        assert!(!em.take_bell());
        em.feed(b"\x07");
        assert!(em.take_bell());
        em.feed(b"\x1b]0;t\x07\x07");
        assert!(em.take_bell());
    }

    #[test]
    fn plain_text_and_cursor() {
        let em = emulator();
        em.feed(b"hello");
        let s = em.snapshot(0);
        assert_eq!(s.cell(0, 0).unwrap().text, "h");
        assert_eq!(s.cursor, (0, 5));
        assert!(s.cursor_visible);
        assert_eq!(s.text_between((0, 0), (0, 5)), "hello");
    }

    #[test]
    fn ansi_colours_16_256_and_truecolour() {
        let em = emulator();
        em.feed(b"\x1b[31mred\x1b[0m \x1b[38;5;196mpink\x1b[0m \x1b[38;2;1;2;3mrgb\x1b[0m");
        let s = em.snapshot(0);
        assert_eq!(s.cell(0, 0).unwrap().fg, TermColor::Idx(1));
        assert_eq!(s.cell(0, 4).unwrap().fg, TermColor::Idx(196));
        assert_eq!(s.cell(0, 9).unwrap().fg, TermColor::Rgb(1, 2, 3));
    }

    #[test]
    fn bold_underline_and_reverse() {
        let em = emulator();
        em.feed(b"\x1b[1;4;7mx\x1b[0m");
        let cell = em.snapshot(0).cell(0, 0).unwrap().clone();
        assert!(cell.bold && cell.underline && cell.inverse);
    }

    #[test]
    fn wide_and_combining_characters() {
        let em = emulator();
        em.feed("界e\u{301}".as_bytes());
        let s = em.snapshot(0);
        assert_eq!(s.cell(0, 0).unwrap().text, "界");
        assert!(s.cell(0, 0).unwrap().wide);
        assert_eq!(s.cell(0, 2).unwrap().text, "e\u{301}");
        assert_eq!(s.cursor, (0, 3));
    }

    #[test]
    fn alternate_screen_and_resize() {
        let em = emulator();
        em.feed(b"main");
        em.feed(b"\x1b[?1049h");
        assert!(em.snapshot(0).alternate);
        em.feed(b"\x1b[?1049l");
        assert!(!em.snapshot(0).alternate);
        assert_eq!(em.snapshot(0).cell(0, 0).unwrap().text, "m");
        em.resize(6, 30);
        let s = em.snapshot(0);
        assert_eq!((s.rows, s.cols), (6, 30));
        assert_eq!(s.cells.len(), 6 * 30);
    }

    #[test]
    fn scrollback_keeps_history() {
        let em = Emulator::new(2, 10, 100);
        for line in 0..5 {
            em.feed(format!("line{line}\r\n").as_bytes());
        }
        let live = em.snapshot(0);
        assert!(live.scrollback_len >= 4);
        let back = em.snapshot(2);
        assert_eq!(back.scrollback_offset, 2);
        // The cursor stays on its own line, which is now below the visible ones.
        assert!(live.cursor_visible && !back.cursor_visible);
        // The live screen is unchanged after a scrolled snapshot.
        assert_eq!(em.snapshot(0).scrollback_offset, 0);
    }

    #[test]
    fn bracketed_paste_and_application_cursor_modes() {
        let em = emulator();
        em.feed(b"\x1b[?2004h\x1b[?1h");
        let s = em.snapshot(0);
        assert!(s.bracketed_paste && s.application_cursor);
    }

    #[test]
    fn mouse_reporting_modes_follow_the_application() {
        let em = emulator();
        assert_eq!(em.snapshot(0).mouse_mode, MouseProtocolMode::None);
        // What opencode sets: any-motion tracking with SGR coordinates.
        em.feed(b"\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h");
        let s = em.snapshot(0);
        assert_eq!(s.mouse_mode, MouseProtocolMode::AnyMotion);
        assert_eq!(s.mouse_encoding, MouseProtocolEncoding::Sgr);
        em.feed(b"\x1b[?1003l\x1b[?1006l");
        let s = em.snapshot(0);
        assert_eq!(s.mouse_mode, MouseProtocolMode::None);
        assert_eq!(s.mouse_encoding, MouseProtocolEncoding::Default);
    }

    #[test]
    fn kitty_keyboard_queries_are_answered_and_flags_pushed() {
        let em = emulator();
        assert_eq!(em.snapshot(0).kitty_flags, 0);
        em.feed(b"\x1b[?u");
        assert_eq!(em.take_responses(), b"\x1b[?0u".to_vec());
        em.feed(b"\x1b[>5u");
        assert_eq!(em.snapshot(0).kitty_flags, 5);
        em.feed(b"\x1b[?u");
        assert_eq!(em.take_responses(), b"\x1b[?5u".to_vec());
        em.feed(b"\x1b[<u");
        assert_eq!(em.snapshot(0).kitty_flags, 0);
        // `CSI = flags ; mode u`: mode 2 adds, mode 3 removes.
        em.feed(b"\x1b[=7;2u");
        assert_eq!(em.snapshot(0).kitty_flags, 7);
        em.feed(b"\x1b[=2;3u");
        assert_eq!(em.snapshot(0).kitty_flags, 5);
    }

    #[test]
    fn kitty_sequences_can_arrive_in_pieces() {
        let em = emulator();
        em.feed(b"\x1b[>");
        em.feed(b"5u");
        assert_eq!(em.snapshot(0).kitty_flags, 5);
    }

    #[test]
    fn text_selection_does_not_insert_a_space_for_wide_continuations() {
        let em = Emulator::new(3, 10, 10);
        em.feed("界e".as_bytes());
        let s = em.snapshot(0);
        // The cell after a wide character is its continuation, not a blank column.
        assert_eq!(s.cell(0, 1).unwrap().text, "");
        assert_eq!(s.text_between((0, 0), (0, 3)), "界e");
        // Starting on the continuation still takes the character it belongs to.
        assert_eq!(s.text_between((0, 1), (0, 3)), "界e");
    }

    #[test]
    fn text_selection_joins_lines() {
        let em = Emulator::new(3, 10, 10);
        em.feed(b"abc\r\ndef");
        let s = em.snapshot(0);
        assert_eq!(s.text_between((0, 1), (1, 2)), "bc\nde");
        assert_eq!(s.text_between((1, 2), (0, 1)), "bc\nde");
    }
}
