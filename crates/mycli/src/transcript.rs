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
//! - a full-screen view or a child process [`hold`]s the screen meanwhile;
//! - otherwise the thread started by [`watch`] does it, with the input line the
//!   editor last reported.
//!
//! While the model works, the last rows are the *live part*: what is being
//! generated, a clock, and the input line. It is repainted in place. Finished
//! output is printed above it and then belongs to the terminal's scrollback.

use crate::blocks::{Block, Todo};
use crate::status;
use parking_lot::Mutex;
use crate::ui::{DIM, RESET};
use std::collections::VecDeque;
use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

/// Oldest output is dropped beyond this many bytes of text.
const MAX_BYTES: usize = 4 * 1024 * 1024;
/// How often the live part is repainted at most.
const TICK: Duration = Duration::from_millis(33);
/// Rows of unfinished output shown at most.
const LIVE_ROWS: usize = 15;

/// What the line editor has on screen.
struct Prompt {
    prompt: String,
    line: String,
    /// Byte offset of the cursor in `line`.
    pos: usize,
    /// Grey text after the line.
    hint: String,
    /// The thread it reads on.
    thread: usize,
    /// Blank rows above the frame, which are not part of the transcript.
    pad: usize,
    /// Reads a prompt for the model, not a name or a Y/n.
    main: bool,
}

impl Prompt {
    /// The prompt, the line, and the cursor back at its place. Counts rows the
    /// way the editor does, which later moves relative to them.
    fn text(&self, cols: usize) -> String {
        let before = format!("{}{}", crate::ui::strip_ansi(&self.prompt), &self.line[..self.pos]);
        let cursor = place(&before, (0, 0), cols);
        // On an empty line the editor may not know about it, so it must not wrap.
        let hint = if self.line.is_empty() { crate::ui::truncate(&self.hint, cols.saturating_sub(4)) } else { self.hint.clone() };
        let end = place(&format!("{}{hint}", &self.line[self.pos..]), cursor, cols);
        let hint = if hint.is_empty() { hint } else { format!("{DIM}{hint}{RESET}") };
        let mut out = format!("{}{}{hint}", self.prompt, self.line);
        // A full last row: the terminal has not wrapped yet, the editor has.
        if end.1 == 0 && end.0 > 0 && (!self.line.ends_with('\n') || !self.hint.is_empty()) { out.push('\n'); }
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

struct Item {
    id: u64,
    block: Block,
    /// The last drawing and the width it was made for; 0 when out of date.
    /// Plain text is not copied here.
    drawn: String,
    width: usize,
}

impl Item {
    fn text(&mut self, now: usize) -> &str {
        if let Block::Text(text) = &self.block { return text; }
        if self.width != now { self.drawn = self.block.draw(); self.width = now; }
        &self.drawn
    }
    fn len(&self) -> usize { self.block.len().max(self.drawn.len()) }
}

/// The rows below the finished output while the model works.
struct Live {
    since: Instant,
    /// What is being generated.
    block: Option<Block>,
    /// A question to the user, instead of the clock, and what it is about,
    /// which hides `block` meanwhile.
    dialog: Option<Block>,
    about: Option<Block>,
    /// The user interrupted; the clock says so until the turn has ended.
    stopping: bool,
    /// Typed ahead for the next prompt.
    typed: String,
    /// `/btw` questions and answers that are not printed yet.
    asides: Vec<Block>,
    /// The rows on screen, and the clock they show.
    painted: Vec<String>,
    clock: u64,
    changed: bool,
}

struct Transcript {
    /// Only an interactive session records and redraws.
    on: bool,
    items: VecDeque<Item>,
    bytes: usize,
    dropped: bool,
    /// A line that is still being overwritten, outside the live part.
    line: String,
    live: Option<Live>,
    /// The size everything on screen was laid out for.
    size: (u16, u16),
    holds: usize,
    /// Blank rows left below the cursor when the live part went away, down to
    /// where its input line was. The next input line goes to the same row.
    spare: usize,
    todos: Vec<Todo>,
    prompt: Option<Prompt>,
    next_id: u64,
}

static TRANSCRIPT: Mutex<Transcript> = Mutex::new(Transcript {
    on: false, items: VecDeque::new(), bytes: 0, dropped: false, line: String::new(), live: None,
    size: (0, 0), holds: 0, spare: 0, todos: Vec::new(), prompt: None, next_id: 0,
});

/// Some terminals do not report a size, or report zero.
fn size() -> (u16, u16) {
    crossterm::terminal::size().ok().filter(|&(cols, rows)| cols > 0 && rows > 0).unwrap_or((80, 24))
}

impl Transcript {
    fn push(&mut self, block: Block, drawn: String) -> u64 {
        if !self.on { return 0; }
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.push(Block::Text(line), String::new());
        }
        self.bytes += block.len().max(drawn.len());
        // Many small prints make one line; keep them together.
        if let (Block::Text(new), Some(Item { block: Block::Text(last), .. })) = (&block, self.items.back_mut()) {
            if last.len() < 4096 { last.push_str(new); return 0; }
        }
        self.next_id += 1;
        self.items.push_back(Item { id: self.next_id, block, drawn, width: size().0 as usize });
        while self.bytes > MAX_BYTES && self.items.len() > 1 {
            self.bytes -= self.items.pop_front().map_or(0, |item| item.len());
            self.dropped = true;
        }
        self.next_id
    }

    /// Print finished output.
    fn show(&mut self, text: &str, stderr: bool) {
        if self.live.is_some() {
            let text = self.emit(text);
            write(&mut io::stdout(), &text);
            return;
        }
        if self.spare > 0 {
            self.spare = self.spare.saturating_sub(place(&crate::ui::strip_ansi(text), (0, 0), size().0.into()).0);
        }
        if stderr { write(&mut io::stderr(), text) } else { write(&mut io::stdout(), text) }
    }

    fn resized(&self) -> bool {
        let now = size();
        self.on && now != self.size
    }

    /// Clear everything and draw it for the current size. The cursor ends where
    /// the next output belongs. Also correct in raw mode, hence the \r.
    fn redraw(&mut self) -> String {
        self.size = size();
        self.spare = 0;
        if let Some(prompt) = &mut self.prompt { prompt.pad = 0; }
        let width = self.size.0 as usize;
        let mut body = String::new();
        if self.dropped { body.push_str("  … earlier output is no longer kept\n"); }
        for item in &mut self.items { body.push_str(item.text(width)); }
        self.bytes = self.items.iter().map(Item::len).sum();
        body.push_str(&self.line);
        if self.live.is_some() {
            // An unfinished last line is part of the live rows.
            let unfinished = body.split_off(body.rfind('\n').map_or(0, |at| at + 1));
            let rows = self.live_rows(&unfinished, 0);
            body.push_str(&rows.join("\n"));
            if let Some(live) = &mut self.live { live.painted = rows; live.changed = false; }
        }
        let body = body.replace("\r\n", "\n").replace('\n', "\r\n");
        // 2026: supporting terminals show the result in one step, without flicker.
        format!("\x1b[?2026h\x1b[r\x1b[H\x1b[2J\x1b[3J{}\x1b[H{body}{}\x1b[?2026l", status::region(), status::frame())
    }
}

impl Transcript {
    /// Text after the last finished line.
    fn unfinished(&self) -> String {
        match self.items.back() {
            Some(Item { block: Block::Text(text), .. }) => text[text.rfind('\n').map_or(0, |at| at + 1)..].to_string(),
            _ => String::new(),
        }
    }

    /// The live rows for the current size, at least `height` of them so that
    /// the input line does not jump up when something gets shorter.
    fn live_rows(&self, unfinished: &str, height: usize) -> Vec<String> {
        let Some(live) = &self.live else { return Vec::new() };
        let (cols, rows) = size();
        let cols = (cols as usize).max(2);
        // One row stays free, so painting never scrolls live rows away.
        let room = status::free_rows(rows).saturating_sub(1).max(1);

        let mut dock = Vec::new();
        match &live.dialog {
            Some(dialog) => dock.extend(dialog.draw().trim_end_matches('\n').split('\n').map(String::from)),
            None => {
                let done = self.todos.iter().filter(|todo| todo.done()).count();
                let mut clock = format!("{} · {}", if live.stopping { "stopping" } else { "working" }, crate::ui::duration(live.since.elapsed().as_secs()));
                if done < self.todos.len() {
                    // Dropped first when there is little room.
                    dock.push(String::new());
                    dock.extend(crate::blocks::todo_rows(&self.todos));
                    clock.push_str(&format!(" · {done} of {} done", self.todos.len()));
                }
                if !live.typed.trim().is_empty() && !live.stopping { clock.push_str(" · enter queues · ctrl+x sends into the work"); }
                dock.push(String::new());
                dock.push(format!("  {DIM}{clock}{RESET}"));
                dock.extend(crate::steer::rows());
            }
        }
        dock.push(format!("{DIM}{}{RESET}", "─".repeat(crate::ui::text_width())));
        dock.push(format!("{}{}", crate::ui::PROMPT, last_columns(&typed_line(&live.typed), cols.saturating_sub(4))));
        if live.dialog.is_none() && !live.asides.is_empty() {
            // Half of what is left, so that the work stays visible. An answer
            // that does not fit is printed in full a little later.
            let most = room.saturating_sub(dock.len()) / 2;
            let mut asides: Vec<String> = live.asides.iter().flat_map(|aside| aside.draw().trim_matches('\n').split('\n').map(String::from).collect::<Vec<_>>()).collect();
            if asides.len() > most {
                asides.truncate(most.saturating_sub(1));
                if most > 0 { asides.push(format!("  {DIM}… all of it follows below{RESET}")); }
            }
            dock.splice(0..0, asides);
        }
        fit_dock(&mut dock, live.dialog.is_some(), room);

        let block = if live.dialog.is_some() { &live.about } else { &live.block };
        let drawn = block.as_ref().map(|block| block.draw().replace("\r\n", "\n")).unwrap_or_default();
        let mut out: Vec<String> = Vec::new();
        if !unfinished.is_empty() { out.push(unfinished.to_string()); }
        out.extend(drawn.trim_end_matches('\n').split('\n').filter(|_| !drawn.is_empty()).map(String::from));
        let limit = if live.dialog.is_some() { room - dock.len() } else { LIVE_ROWS.min(room - dock.len()) };
        if out.len() > limit {
            let hidden = out.len() - limit;
            out.drain(..hidden);
            // Never let someone approve a command they cannot see all of.
            if live.dialog.is_some() {
                if let Some(first) = out.first_mut() {
                    *first = format!("  {}… {} rows above are hidden, make the window larger{RESET}", crate::ui::YELLOW, hidden + 1);
                }
            }
        }
        out.resize((height.min(room)).saturating_sub(dock.len()).max(out.len()), String::new());
        out.extend(dock);
        for row in &mut out { *row = crate::ui::truncate(row, cols); }
        out
    }

    /// Print finished output above the live part.
    fn emit(&mut self, text: &str) -> String {
        let Some(live) = &self.live else { return String::new() };
        let (cols, old) = (size().0 as usize, live.painted.len());
        let before = self.unfinished();
        let text = (before + text).replace("\r\n", "\n");
        let (done, unfinished) = text.split_at(text.rfind('\n').map_or(0, |at| at + 1));
        let printed = place(&crate::ui::strip_ansi(done), (0, 0), cols).0;
        let height = old.max(std::mem::take(&mut self.spare)).saturating_sub(printed);
        let rows = self.live_rows(unfinished, height);
        let mut out = String::from("\x1b[?2026h");
        out.push_str(&erase(old));
        out.push_str(&done.replace('\n', "\r\n"));
        out.push_str(&rows.join("\r\n"));
        out.push_str("\x1b[?2026l");
        if let Some(live) = &mut self.live { live.painted = rows; live.changed = false; }
        out
    }

    /// Bring the live rows up to date; empty when nothing changed.
    fn paint(&mut self) -> String {
        let unfinished = self.unfinished();
        let Some(live) = &mut self.live else { return String::new() };
        let clock = live.since.elapsed().as_secs();
        if !live.changed && live.clock == clock { return String::new(); }
        live.clock = clock;
        live.changed = false;
        let old = std::mem::take(&mut live.painted);
        let rows = self.live_rows(&unfinished, old.len());
        let mut out = String::new();
        if rows != old {
            out.push_str("\x1b[?2026h\r");
            if old.len() > 1 { out.push_str(&format!("\x1b[{}A", old.len() - 1)); }
            for (at, row) in rows.iter().enumerate() {
                if at > 0 { out.push_str("\r\n"); }
                // Cleared first: after a full row it would erase the last column.
                if old.get(at) != Some(row) || at + 1 == rows.len() { out.push_str("\x1b[K"); out.push_str(row); }
            }
            out.push_str("\x1b[?2026l");
        }
        if let Some(live) = &mut self.live { live.painted = rows; }
        out
    }
}

/// In a very small window the input line matters most, unless there is a
/// question: keys answer it, so it must be visible.
fn fit_dock(dock: &mut Vec<String>, question: bool, room: usize) {
    if dock.len() <= room { return; }
    if question {
        dock.truncate(dock.len() - 2);
        dock.drain(..dock.len().saturating_sub(room));
    } else {
        dock.drain(..dock.len() - room);
    }
}

/// Clear `rows` rows, the last of which has the cursor, and go to the first.
fn erase(rows: usize) -> String {
    let mut out = String::from("\r\x1b[K");
    for _ in 1..rows { out.push_str("\x1b[A\x1b[K"); }
    out
}

/// Typed text on one line; a space at the end stays visible as the cursor moves.
fn typed_line(text: &str) -> String {
    if text.contains(char::is_control) { crate::output_view::safe_text(text).replace('\n', " ⏎ ").replace('\t', " ") } else { text.into() }
}

/// The end of `text` that fits into `cols` columns.
fn last_columns(text: &str, cols: usize) -> String {
    let mut used = 0;
    let kept: Vec<char> = text.chars().rev()
        .take_while(|c| { used += unicode_width::UnicodeWidthChar::width(*c).unwrap_or(0); used <= cols }).collect();
    kept.into_iter().rev().collect()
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
    t.show(&text, stderr);
    t.push(Block::Text(text), String::new());
}

/// Print a block. The id is for [`grow`].
pub fn block(block: Block) -> u64 {
    let mut t = TRANSCRIPT.lock();
    let drawn = block.draw();
    t.show(&drawn, block.stderr());
    t.push(block, drawn)
}

/// Print `shown`, the next piece of a block, and add it to its content with
/// `update`. Under one lock, so a redraw sees either both or neither.
pub fn grow(id: u64, shown: &str, update: impl FnOnce(&mut Block)) {
    let mut t = TRANSCRIPT.lock();
    let stderr = t.items.iter().rev().find(|item| item.id == id).is_none_or(|item| item.block.stderr());
    if !shown.is_empty() { t.show(shown, stderr); }
    let mut added = 0;
    if let Some(item) = t.items.iter_mut().rev().find(|item| item.id == id) {
        added = item.block.len();
        update(&mut item.block);
        added = item.block.len() - added;
        item.width = 0;
    }
    t.bytes += added;
}

/// Overwrite the current line.
pub fn line(text: String) {
    let mut t = TRANSCRIPT.lock();
    write(&mut io::stderr(), &format!("\r\x1b[K{text}"));
    if t.on { t.line = text; }
}

/// The model starts to work: show the live part until the result is dropped.
/// None outside an interactive session.
pub struct Working(());
pub fn work() -> Option<Working> {
    let mut t = TRANSCRIPT.lock();
    if !t.on { return None; }
    t.live = Some(Live { since: Instant::now(), block: None, dialog: None, about: None, stopping: false, typed: crate::keys::typed(), asides: Vec::new(), painted: Vec::new(), clock: u64::MAX, changed: true });
    let text = t.emit("");
    write(&mut io::stdout(), &text);
    Some(Working(()))
}
impl Drop for Working {
    fn drop(&mut self) {
        let mut t = TRANSCRIPT.lock();
        let unfinished = t.unfinished();
        if let Some(live) = t.live.take() {
            write(&mut io::stdout(), &format!("{}{unfinished}", erase(live.painted.len())));
            t.spare = live.painted.len();
        }
    }
}

/// An interactive session on a terminal.
pub fn interactive() -> bool { TRANSCRIPT.lock().on }

pub fn working() -> bool {
    TRANSCRIPT.lock().live.is_some()
}

fn change(update: impl FnOnce(&mut Live)) {
    if let Some(live) = &mut TRANSCRIPT.lock().live { update(live); live.changed = true; }
}

/// Show what is being generated; it is not part of the transcript yet.
pub fn generating(block: Option<Block>) { change(|live| live.block = block); }

/// Change what is being generated without copying it.
pub fn regenerate(update: impl FnOnce(&mut Block)) {
    change(|live| if let Some(block) = &mut live.block { update(block); });
}

/// Draw everything again, because blocks now look different. While the line
/// editor reads, it has to repaint its prompt for this to happen.
pub fn refresh() {
    let mut t = TRANSCRIPT.lock();
    for item in &mut t.items { item.width = 0; }
    t.size = (0, 0);
}

/// Would `block` and a question fit into the live part?
pub fn fits(block: &Block) -> bool {
    let rows = block.draw().trim_end_matches('\n').lines().count();
    working() && rows + 3 <= status::free_rows(size().1).saturating_sub(1)
}

/// Ask something in the live part, or end that. On screen when this returns, so
/// no key can answer a question that is not visible yet.
///
/// `about` is what the question is about, unless it is already printed.
pub fn dialog(about: Option<Block>, block: Option<Block>) {
    let mut t = TRANSCRIPT.lock();
    let Some(live) = &mut t.live else { return };
    if block.is_none() {
        // The call runs from now on, not since it was asked about.
        if let Some(Block::Calls(calls)) = &mut live.block {
            for call in calls { if let Some(since) = &mut call.since { *since = Instant::now(); } }
        }
    }
    live.about = about;
    live.dialog = block;
    live.changed = true;
    let text = t.paint();
    write(&mut io::stdout(), &text);
}

/// The model's new to-do list.
pub fn todos(todos: Vec<Todo>) {
    let mut t = TRANSCRIPT.lock();
    t.todos = todos;
    if let Some(live) = &mut t.live { live.changed = true; }
}

/// The turn is being interrupted. False without a live part.
pub fn stopping() -> bool {
    let mut t = TRANSCRIPT.lock();
    let Some(live) = &mut t.live else { return false };
    live.stopping = true;
    live.changed = true;
    true
}

/// Show the text typed for the next prompt.
pub fn typed(text: &str) { change(|live| live.typed = text.into()); }

/// Show `/btw` questions that are open and answers that must wait.
pub fn asides(blocks: Vec<Block>) { change(|live| live.asides = blocks); }

/// Unsent messages changed.
pub fn touch() { change(|_| {}); }

/// Empty the screen and forget what was on it.
pub fn clear() {
    let mut t = TRANSCRIPT.lock();
    t.items.clear();
    t.spare = 0;
    t.line.clear();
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

/// For a dialog outside the live part: after a resize, draw the transcript
/// again and return true. The dialog then draws itself below.
pub fn redraw() -> bool {
    let mut t = TRANSCRIPT.lock();
    if t.live.is_some() || !t.resized() { return false; }
    let text = t.redraw();
    write(&mut io::stdout(), &text);
    true
}

/// The line editor is about to read, on this thread. `frame` is the rule above
/// the input line.
pub fn prompt_opened(prompt: &str, frame: Option<Block>) {
    let thread = nix::sys::pthread::pthread_self() as usize;
    let mut t = TRANSCRIPT.lock();
    let mut pad = 0;
    let main = frame.is_some();
    if let Some(block) = frame {
        let drawn = block.draw();
        let rows = place(&crate::ui::strip_ansi(&drawn), (0, 0), size().0.into()).0 + 1;
        pad = std::mem::take(&mut t.spare).saturating_sub(rows);
        write(&mut io::stdout(), &format!("{}{drawn}", "\n".repeat(pad)));
        t.push(block, drawn);
    }
    t.prompt = Some(Prompt { prompt: prompt.into(), line: String::new(), pos: 0, hint: String::new(), thread, pad, main });
}

/// The line or its cursor changed.
pub fn prompt_edited(line: &str, pos: usize) {
    if let Some(prompt) = TRANSCRIPT.lock().prompt.as_mut() {
        prompt.line.clear();
        prompt.line.push_str(line);
        prompt.pos = pos;
    }
}

/// The grey text after the line changed.
pub fn prompt_hinted(hint: &str) {
    if let Some(prompt) = TRANSCRIPT.lock().prompt.as_mut() { prompt.hint = hint.into(); }
}

/// Whether a suggestion was drawn behind the editor's back. It then has to draw
/// its whole line at the next change, which removes the suggestion.
static SUGGESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn take_suggested() -> bool { SUGGESTED.swap(false, std::sync::atomic::Ordering::Relaxed) }

/// Show `text` on the input line, if it is still empty.
pub fn suggested(text: &str) {
    let mut t = TRANSCRIPT.lock();
    let resized = t.resized();
    let holds = t.holds;
    let Some(prompt) = t.prompt.as_mut().filter(|prompt| prompt.main && prompt.line.is_empty()) else { return };
    prompt.hint = text.into();
    // Otherwise the coming redraw shows it.
    if holds > 0 || resized { return; }
    let drawn = prompt.text(size().0.into());
    SUGGESTED.store(true, std::sync::atomic::Ordering::Relaxed);
    write(&mut io::stdout(), &format!("\r\x1b[K{drawn}"));
}

/// The line editor is done and left `text` on screen.
pub fn prompt_closed(text: String) {
    let mut t = TRANSCRIPT.lock();
    let pad = t.prompt.take().map_or(0, |prompt| prompt.pad);
    let (cols, rows) = size();
    let frame = t.items.back_mut().map(|item| item.text(cols.into()).to_string()).unwrap_or_default();
    let shown = frame + &text;
    let used = pad + place(&crate::ui::strip_ansi(&shown), (0, 0), cols.into()).0;
    // Move the frame up over the blank rows, unless its top has scrolled away.
    if pad > 0 && used < status::free_rows(rows) {
        write(&mut io::stdout(), &format!("\x1b[?2026h{}{shown}\x1b[?2026l", erase(used + 1)));
        t.spare = pad;
    }
    t.push(Block::Text(text), String::new());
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
            if t.holds > 0 { continue; }
            if !t.resized() {
                let text = t.paint();
                if !text.is_empty() { write(&mut io::stdout(), &text); }
                continue;
            }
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
        Transcript { on: true, items: VecDeque::new(), bytes: 0, dropped: false, line: String::new(), live: None,
            size: (0, 0), holds: 0, spare: 0, todos: Vec::new(), prompt: None, next_id: 0 }
    }

    #[test]
    fn redraw_keeps_order_and_raw_mode_line_ends() {
        let mut t = transcript();
        t.push(Block::Text("one\n".into()), String::new());
        t.push(Block::Error("new layout".into()), "old layout\n".into());
        t.items[1].width = usize::MAX;
        t.line = "thinking 1".into();
        t.push(Block::Text("\nthree\r\n".into()), String::new());
        t.line = "working".into();
        let drawn = crate::ui::strip_ansi(&t.redraw());
        let at = |text| drawn.find(text).unwrap_or_else(|| panic!("no {text:?} in {drawn:?}"));
        assert!(at("one\r\n") < at("new layout") && at("new layout") < at("thinking 1\r\nthree\r\nworking"));
        assert!(!drawn.contains("old layout"));
    }

    #[test]
    fn the_input_line_is_drawn_with_the_cursor_in_place() {
        let prompt = |line: &str, pos| Prompt { prompt: "\x1b[36m›\x1b[0m ".into(), line: line.into(), pos, hint: String::new(), thread: 0, pad: 0, main: true };
        assert!(prompt("abc", 3).text(10).ends_with("abc\r\x1b[5C"));
        assert!(prompt("abc", 0).text(10).ends_with("abc\r\x1b[2C"));
        // Two columns of prompt: the line fills row 0 and ends on row 1.
        assert!(prompt("abcdefghij", 1).text(10).ends_with("abcdefghij\x1b[1A\r\x1b[3C"));
        assert!(prompt("abcdefgh", 8).text(10).ends_with("abcdefgh\n\r"));
        // The hint wraps, the cursor stays where typing continues.
        let hinted = Prompt { hint: "ghijkl".into(), ..prompt("abcdef", 6) };
        assert!(hinted.text(10).ends_with(&format!("abcdef{DIM}ghijkl{RESET}\x1b[1A\r\x1b[8C")));
    }

    #[test]
    fn live_rows_keep_the_input_line_last_and_do_not_jump() {
        let mut t = transcript();
        t.live = Some(Live { since: Instant::now(), block: Some(Block::Text("a\nb\nc\n".into())), dialog: None, about: None, stopping: false, asides: Vec::new(),
            typed: "next".into(), painted: Vec::new(), clock: 0, changed: true });
        let rows = |t: &Transcript, height| t.live_rows("", height).iter().map(|row| crate::ui::strip_ansi(row)).collect::<Vec<_>>();
        let first = rows(&t, 0);
        assert_eq!(first[..5], ["a", "b", "c", "", "  working · 0s · enter queues · ctrl+x sends into the work"]);
        assert_eq!(first.last().unwrap(), " › next");
        t.live.as_mut().unwrap().block = None;
        let shorter = rows(&t, first.len());
        assert_eq!((shorter.len(), shorter.last()), (first.len(), first.last()));
        t.live.as_mut().unwrap().block = Some(Block::Text((0..99).map(|n| format!("{n}\n")).collect()));
        let long = rows(&t, 0);
        assert!(long.len() <= LIVE_ROWS + 4 && long.contains(&"98".to_string()) && !long.contains(&"1".to_string()));
        let dock = |question, room| {
            let mut dock: Vec<String> = ["question", "rule", "input"].map(String::from).into();
            fit_dock(&mut dock, question, room);
            dock.join(" ")
        };
        assert_eq!([dock(true, 1), dock(true, 2), dock(false, 1), dock(true, 3)], ["question", "question", "input", "question rule input"]);
        assert_eq!(last_columns("ab漢字", 3), "字");
    }

    #[test]
    fn old_output_is_dropped_and_that_is_said() {
        let mut t = transcript();
        for n in 0..6 { t.push(Block::Text(format!("{n}{}", "x".repeat(1024 * 1024))), String::new()); }
        assert!(t.bytes <= MAX_BYTES && t.items.len() == 3);
        assert!(t.redraw().contains("no longer kept"));
    }
}
