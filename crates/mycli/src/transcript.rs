//! Everything printed in this session, kept so it can be drawn again.
//!
//! A terminal re-wraps old lines when its size changes, which breaks rules and
//! boxes, and leaves the footer where the bottom used to be. No escape sequence
//! repairs that. So after a resize the screen and its scrollback are cleared and
//! the transcript is printed again at the new width.
//!
//! Who does that depends on who is using the terminal:
//! - the line editor redraws itself, through [`before_prompt`], when its input
//!   has to wrap differently; it ignores any other resize;
//! - a dialog calls [`redraw`] from its own loop, while it [`hold`]s the screen;
//! - otherwise the thread started by [`watch`] does it, with the input line the
//!   editor last reported.

use crate::status;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::io::{self, IsTerminal, Write};
use std::time::Duration;

/// Oldest output is dropped beyond this many bytes of text.
const MAX_BYTES: usize = 4 * 1024 * 1024;
const TICK: Duration = Duration::from_millis(50);

/// What the line editor has on screen.
struct Prompt {
    prompt: String,
    line: String,
    /// Byte offset of the cursor in `line`.
    pos: usize,
    /// The thread it reads on.
    thread: usize,
}

impl Prompt {
    /// The prompt, the line, and the cursor back at its place. Counts rows the
    /// way the editor does, which later moves relative to them.
    fn text(&self, cols: usize) -> String {
        let before = format!("{}{}", crate::ui::strip_ansi(&self.prompt), &self.line[..self.pos]);
        let cursor = place(&before, (0, 0), cols);
        let end = place(&self.line[self.pos..], cursor, cols);
        let mut out = format!("{}{}", self.prompt, self.line);
        // A full last row: the terminal has not wrapped yet, the editor has.
        if end.1 == 0 && end.0 > 0 && !self.line.ends_with('\n') { out.push('\n'); }
        if end.0 > cursor.0 { out.push_str(&format!("\x1b[{}A", end.0 - cursor.0)); }
        out.push('\r');
        if cursor.1 > 0 { out.push_str(&format!("\x1b[{}C", cursor.1)); }
        out
    }
}

/// Row and column after printing `text` from `at`.
fn place(text: &str, at: (usize, usize), cols: usize) -> (usize, usize) {
    let (mut row, mut col) = at;
    for c in text.chars() {
        if c == '\n' { row += 1; col = 0; continue; }
        let width = if c == '\t' { 8 - col % 8 } else { unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) };
        col += width;
        if col > cols { row += 1; col = width; }
    }
    if col == cols { (row + 1, 0) } else { (row, col) }
}

type Draw = Box<dyn Fn() -> String + Send>;

enum Item {
    Text(String),
    /// Laid out for the current width, with the last result and its width.
    Draw { id: u64, draw: Draw, width: usize, text: String },
}

impl Item {
    fn text(&mut self, now: usize) -> &str {
        match self {
            Item::Text(text) => text,
            Item::Draw { draw, width, text, .. } => {
                if *width != now { *text = draw(); *width = now; }
                text
            }
        }
    }
    fn len(&self) -> usize {
        match self { Item::Text(text) | Item::Draw { text, .. } => text.len() }
    }
}

struct Transcript {
    /// Only an interactive session records and redraws.
    on: bool,
    items: VecDeque<Item>,
    bytes: usize,
    dropped: bool,
    /// A line that is still being overwritten.
    live: String,
    /// The size everything on screen was laid out for.
    size: (u16, u16),
    holds: usize,
    prompt: Option<Prompt>,
    next_id: u64,
}

static TRANSCRIPT: Mutex<Transcript> = Mutex::new(Transcript {
    on: false, items: VecDeque::new(), bytes: 0, dropped: false, live: String::new(),
    size: (0, 0), holds: 0, prompt: None, next_id: 0,
});

fn size() -> (u16, u16) {
    crossterm::terminal::size().unwrap_or((0, 0))
}

impl Transcript {
    fn push(&mut self, item: Item) {
        if !self.on { return; }
        if !self.live.is_empty() {
            let live = std::mem::take(&mut self.live);
            self.bytes += live.len();
            self.items.push_back(Item::Text(live));
        }
        self.bytes += item.len();
        // Many small prints make one line; keep them together.
        if let (Item::Text(new), Some(Item::Text(last))) = (&item, self.items.back_mut()) {
            if last.len() < 4096 { last.push_str(new); return; }
        }
        self.items.push_back(item);
        while self.bytes > MAX_BYTES && self.items.len() > 1 {
            self.bytes -= self.items.pop_front().map_or(0, |item| item.len());
            self.dropped = true;
        }
    }

    fn resized(&self) -> bool {
        let now = size();
        self.on && now.0 > 0 && now.1 > 0 && now != self.size
    }

    /// Clear everything and draw it for the current size. The cursor ends where
    /// the next output belongs. Also correct in raw mode, hence the \r.
    fn redraw(&mut self) -> String {
        self.size = size();
        let width = self.size.0 as usize;
        let mut body = String::new();
        if self.dropped { body.push_str("  … earlier output is no longer kept\n"); }
        for item in &mut self.items { body.push_str(item.text(width)); }
        self.bytes = self.items.iter().map(Item::len).sum();
        body.push_str(&self.live);
        let body = body.replace("\r\n", "\n").replace('\n', "\r\n");
        // 2026: supporting terminals show the result in one step, without flicker.
        format!("\x1b[?2026h\x1b[r\x1b[H\x1b[2J\x1b[3J{}\x1b[H{body}{}\x1b[?2026l", status::region(), status::frame())
    }
}

fn write(out: &mut impl Write, text: &str) {
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// Start recording, if this is a session on a terminal.
pub fn start() {
    if !(io::stdin().is_terminal() && io::stdout().is_terminal() && io::stderr().is_terminal()) { return; }
    let mut t = TRANSCRIPT.lock();
    t.on = true;
    t.size = size();
}

/// Stop redrawing: from here on the terminal belongs to someone else.
pub fn stop() {
    TRANSCRIPT.lock().on = false;
}

/// Print text that needs no layout. Used by the print macros below.
pub fn print(text: String, stderr: bool) {
    let mut t = TRANSCRIPT.lock();
    if stderr { write(&mut io::stderr(), &text) } else { write(&mut io::stdout(), &text) }
    t.push(Item::Text(text));
}

/// Print something whose layout depends on the width.
pub fn draw(draw: impl Fn() -> String + Send + 'static) {
    record(false, draw);
}

/// The same on stderr: everything that is not the model's answer.
pub fn edraw(draw: impl Fn() -> String + Send + 'static) {
    record(true, draw);
}

fn record(stderr: bool, draw: impl Fn() -> String + Send + 'static) {
    let mut t = TRANSCRIPT.lock();
    let text = draw();
    if stderr { write(&mut io::stderr(), &text) } else { write(&mut io::stdout(), &text) }
    let width = size().0 as usize;
    t.push(Item::Draw { id: 0, draw: Box::new(draw), width, text });
}

/// Print `shown`, the start of something that arrives in pieces. `draw` must
/// return all of it so far; pass the returned id to [`grow`] for the rest.
pub fn begin(shown: &str, draw: impl Fn() -> String + Send + 'static) -> u64 {
    let mut t = TRANSCRIPT.lock();
    write(&mut io::stderr(), shown);
    t.next_id += 1;
    let id = t.next_id;
    t.push(Item::Draw { id, draw: Box::new(draw), width: 0, text: shown.into() });
    id
}

/// Print the next piece. `update` changes what the item's `draw` returns; it
/// runs under the lock, so a redraw sees either both or neither.
pub fn grow(id: u64, shown: &str, update: impl FnOnce()) {
    let mut t = TRANSCRIPT.lock();
    write(&mut io::stderr(), shown);
    update();
    for item in t.items.iter_mut().rev() {
        if let Item::Draw { id: found, width, .. } = item {
            if *found == id { *width = 0; break; }
        }
    }
}

/// Overwrite the current line.
pub fn live(text: String) {
    let mut t = TRANSCRIPT.lock();
    write(&mut io::stderr(), &format!("\r\x1b[K{text}"));
    if t.on { t.live = text; }
}

/// Empty the screen and forget what was on it.
pub fn clear() {
    let mut t = TRANSCRIPT.lock();
    t.items.clear();
    t.live.clear();
    (t.bytes, t.dropped) = (0, false);
    write(&mut io::stdout(), "\x1b[2J\x1b[1;1H");
}

/// Keeps the watcher away while a dialog, viewer or child process draws.
pub struct Hold(());
pub fn hold() -> Hold {
    TRANSCRIPT.lock().holds += 1;
    Hold(())
}
impl Drop for Hold {
    fn drop(&mut self) { TRANSCRIPT.lock().holds -= 1; }
}

/// For a dialog's own loop: after a resize, draw the transcript again and
/// return true. The dialog then draws itself below.
pub fn redraw() -> bool {
    let mut t = TRANSCRIPT.lock();
    if !t.resized() { return false; }
    let text = t.redraw();
    write(&mut io::stdout(), &text);
    true
}

/// The line editor is about to read, on this thread.
pub fn prompt_opened(prompt: &str) {
    let thread = nix::sys::pthread::pthread_self() as usize;
    TRANSCRIPT.lock().prompt = Some(Prompt { prompt: prompt.into(), line: String::new(), pos: 0, thread });
}

/// The line or its cursor changed.
pub fn prompt_edited(line: &str, pos: usize) {
    if let Some(prompt) = TRANSCRIPT.lock().prompt.as_mut() {
        prompt.line.clear();
        prompt.line.push_str(line);
        prompt.pos = pos;
    }
}

/// The line editor is done and left `text` on screen.
pub fn prompt_closed(text: String) {
    let mut t = TRANSCRIPT.lock();
    t.prompt = None;
    t.push(Item::Text(text));
}

/// What the line editor must print before its prompt. It calls this on its own
/// thread whenever it draws the prompt, after moving to the prompt's first row,
/// and places its cursor relative to whatever comes next.
pub fn before_prompt() -> Option<String> {
    let mut t = TRANSCRIPT.lock();
    (t.prompt.is_some() && t.resized()).then(|| t.redraw())
}

/// Follow size changes for the rest of the session.
pub fn watch() {
    std::thread::spawn(|| {
        let mut seen = size();
        let mut told = None;
        loop {
            std::thread::sleep(TICK);
            // Wait until the size holds still, rather than redraw all through a drag.
            let now = size();
            if std::mem::replace(&mut seen, now) != now { continue; }
            let mut t = TRANSCRIPT.lock();
            if !t.on { return; }
            if t.holds > 0 || !t.resized() { continue; }
            let mut input = String::new();
            if let Some(prompt) = &t.prompt {
                // The editor goes first, and must know the new width in any case.
                // The signal may have reached another thread, so repeat it there.
                if told.replace(now) != Some(now) {
                    let _ = nix::sys::pthread::pthread_kill(prompt.thread as nix::sys::pthread::Pthread, nix::sys::signal::Signal::SIGWINCH);
                    continue;
                }
                input = prompt.text(now.0 as usize);
            }
            let text = t.redraw() + &input;
            told = None;
            write(&mut io::stdout(), &text);
        }
    });
}

// Shadow the standard macros in the whole crate, so nothing printed is missed.
macro_rules! print {
    ($($arg:tt)*) => { $crate::transcript::print(format!($($arg)*), false) };
}
macro_rules! eprint {
    ($($arg:tt)*) => { $crate::transcript::print(format!($($arg)*), true) };
}
macro_rules! println {
    () => { $crate::transcript::print("\n".into(), false) };
    ($($arg:tt)*) => { $crate::transcript::print(format!($($arg)*) + "\n", false) };
}
macro_rules! eprintln {
    () => { $crate::transcript::print("\n".into(), true) };
    ($($arg:tt)*) => { $crate::transcript::print(format!($($arg)*) + "\n", true) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transcript() -> Transcript {
        Transcript { on: true, items: VecDeque::new(), bytes: 0, dropped: false, live: String::new(),
            size: (0, 0), holds: 0, prompt: None, next_id: 0 }
    }

    #[test]
    fn redraw_keeps_order_and_raw_mode_line_ends() {
        let mut t = transcript();
        t.push(Item::Text("one\n".into()));
        t.push(Item::Draw { id: 0, draw: Box::new(|| "new layout\n".into()), width: usize::MAX, text: "old layout\n".into() });
        t.live = "thinking 1".into();
        t.push(Item::Text("\nthree\r\n".into()));
        t.live = "working".into();
        assert!(t.redraw().contains("one\r\nnew layout\r\nthinking 1\r\nthree\r\nworking"));
    }

    #[test]
    fn the_input_line_is_drawn_with_the_cursor_in_place() {
        let prompt = |line: &str, pos| Prompt { prompt: "\x1b[36m›\x1b[0m ".into(), line: line.into(), pos, thread: 0 };
        assert!(prompt("abc", 3).text(10).ends_with("abc\r\x1b[5C"));
        assert!(prompt("abc", 0).text(10).ends_with("abc\r\x1b[2C"));
        // Two columns of prompt: the line fills row 0 and ends on row 1.
        assert!(prompt("abcdefghij", 1).text(10).ends_with("abcdefghij\x1b[1A\r\x1b[3C"));
        assert!(prompt("abcdefgh", 8).text(10).ends_with("abcdefgh\n\r"));
    }

    #[test]
    fn old_output_is_dropped_and_that_is_said() {
        let mut t = transcript();
        for n in 0..6 { t.push(Item::Text(format!("{n}{}", "x".repeat(1024 * 1024)))); }
        assert!(t.bytes <= MAX_BYTES && t.items.len() == 3);
        assert!(t.redraw().contains("no longer kept"));
    }
}
