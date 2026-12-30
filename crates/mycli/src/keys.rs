//! Reading single keypresses while the model is working.
//!
//! Esc has to cancel a running turn, which means reading the keyboard *during*
//! streaming. The obvious route — crossterm's `enable_raw_mode` — is wrong
//! here for two reasons: raw mode clears `ISIG`, so Ctrl+C stops raising
//! SIGINT and the existing cancel handler goes dead, and it clears `OPOST`, so
//! every `\n` the renderer writes stops returning the carriage and the whole
//! transcript stair-steps down the screen.
//!
//! What is actually needed is only "deliver keys without waiting for Enter":
//! clear `ICANON` and `ECHO` and leave everything else — signals, output
//! processing — alone. That is a direct termios change, so it is done here
//! rather than through crossterm. crossterm still decodes the bytes.

use crate::render;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[cfg(unix)]
use nix::sys::termios::{self, LocalFlags, SetArg};

/// Nesting depth of [`enter`] calls, and the terminal settings to restore.
#[cfg(unix)]
static SAVED: Mutex<Option<(usize, termios::Termios)>> = Mutex::new(None);

/// A watcher is running, so [`park`] has someone to wait for.
static WATCHING: AtomicBool = AtomicBool::new(false);
/// Someone else wants the keyboard; the watcher should stop reading.
static PARK_REQUESTED: AtomicBool = AtomicBool::new(false);
/// The watcher has observed [`PARK_REQUESTED`] and is no longer reading.
static PARKED: AtomicBool = AtomicBool::new(false);

/// Characters typed while the model was working.
///
/// Reading the keyboard during a turn consumes those keystrokes, which would
/// otherwise have sat in the terminal buffer and appeared at the next prompt.
/// They are collected here and seeded back into the next input line, so typing
/// ahead still works.
static TYPEAHEAD: Mutex<String> = Mutex::new(String::new());

/// Longest text kept. A key held down should not grow without bound.
const TYPEAHEAD_CAP: usize = 256 * 1024;

/// The last key press that was meant as text.
static TYPED_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Whether the user is in the middle of typing. A question that appears now
/// would be answered by the next letter.
pub fn typing() -> bool {
    TYPED_AT.lock().is_some_and(|at| at.elapsed() < Duration::from_secs(1))
}

/// Put text on the next input line, before what was typed ahead.
pub fn restore(texts: Vec<String>) {
    let mut buf = TYPEAHEAD.lock();
    let typed = std::mem::take(&mut *buf);
    // A command in front would take the prompts after it as its arguments.
    let (commands, prompts): (Vec<_>, Vec<_>) = texts.into_iter().chain((!typed.is_empty()).then_some(typed))
        .partition(|text| text.trim_start().starts_with('/'));
    *buf = prompts.into_iter().chain(commands).collect::<Vec<_>>().join("\n");
}

pub fn typed() -> String { TYPEAHEAD.lock().clone() }

/// Whether an unfinished message is on the input line.
pub fn drafting() -> bool { !TYPEAHEAD.lock().trim().is_empty() }

/// How long after an answer a key press still belongs to it.
pub const SETTLE: Duration = Duration::from_millis(400);

/// When the last approval question was answered, and the key that did it.
static ANSWERED: Mutex<Option<(Instant, char)>> = Mutex::new(None);
pub fn answered(key: char) { *ANSWERED.lock() = Some((Instant::now(), key)); }
pub fn since_answer() -> Option<Duration> { ANSWERED.lock().map(|(at, _)| at.elapsed()) }

/// The second half of a double key press on a question is not a message.
/// Anything else is kept, however soon it comes.
fn leftover(c: char) -> bool {
    let mut last = ANSWERED.lock();
    let same = last.is_some_and(|(at, key)| at.elapsed() < SETTLE && key == c.to_ascii_lowercase());
    // Once: the third one is meant. The time still counts for the next question.
    if same { if let Some((_, key)) = &mut *last { *key = '\0'; } }
    same
}

/// Have the terminal mark pasted text, so its line ends do not send it.
fn mark_pastes(on: bool) {
    use std::io::Write;
    if !crate::transcript::interactive() { return; }
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(if on { b"\x1b[?2004h" } else { b"\x1b[?2004l" });
    let _ = out.flush();
}

/// Take everything typed during the last turn, clearing the buffer.
pub fn take_typeahead() -> String {
    std::mem::take(&mut *TYPEAHEAD.lock())
}

pub fn stdin_is_tty() -> bool {
    #[cfg(unix)]
    {
        nix::unistd::isatty(0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Put the terminal in character-at-a-time mode. Reference counted, so nested
/// users (the watcher and an approval dialog) do not fight over it.
pub fn enter() {
    #[cfg(unix)]
    {
        if !stdin_is_tty() {
            return;
        }
        let mut saved = SAVED.lock();
        if let Some((depth, _)) = saved.as_mut() {
            *depth += 1;
            return;
        }
        let stdin = std::io::stdin();
        let Ok(original) = termios::tcgetattr(&stdin) else {
            return;
        };
        let mut raw = original.clone();
        // Only these two. ISIG stays on so Ctrl+C still raises SIGINT, and
        // OPOST stays on so "\n" still returns the carriage.
        raw.local_flags.remove(LocalFlags::ICANON | LocalFlags::ECHO);
        if termios::tcsetattr(&stdin, SetArg::TCSANOW, &raw).is_ok() {
            *saved = Some((1, original));
        }
    }
}

/// Undo one [`enter`]; the terminal is restored when the last one exits.
pub fn exit() {
    #[cfg(unix)]
    {
        let mut saved = SAVED.lock();
        let Some((depth, original)) = saved.as_mut() else {
            return;
        };
        if *depth > 1 {
            *depth -= 1;
            return;
        }
        let _ = termios::tcsetattr(&std::io::stdin(), SetArg::TCSANOW, original);
        *saved = None;
    }
}

/// Ask the watcher to stop reading, and wait until it has.
///
/// Used by the approval dialog, which needs the keyboard for itself. Bounded:
/// a missed handshake must not hang the prompt.
pub fn park() {
    if !WATCHING.load(Ordering::SeqCst) {
        return;
    }
    PARK_REQUESTED.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_millis(300);
    while !PARKED.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Hand the keyboard back to the watcher.
pub fn unpark() {
    PARK_REQUESTED.store(false, Ordering::SeqCst);
}

/// Watches the keyboard for the duration of one model turn.
///
/// Dropping it stops the thread and restores the terminal, so it cannot be
/// leaked by an early return or an error path.
pub struct KeyWatcher {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl KeyWatcher {
    /// Start watching. Returns `None` when there is no terminal to read.
    pub fn start(cancel: CancellationToken) -> Option<Self> {
        if !stdin_is_tty() {
            return None;
        }
        enter();
        mark_pastes(true);
        let stop = Arc::new(AtomicBool::new(false));
        WATCHING.store(true, Ordering::SeqCst);
        PARK_REQUESTED.store(false, Ordering::SeqCst);
        PARKED.store(false, Ordering::SeqCst);

        let thread_stop = Arc::clone(&stop);
        let join = std::thread::spawn(move || watch(thread_stop, cancel));
        Some(Self {
            stop,
            join: Some(join),
        })
    }
}

impl Drop for KeyWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        WATCHING.store(false, Ordering::SeqCst);
        PARKED.store(false, Ordering::SeqCst);
        mark_pastes(false);
        exit();
    }
}

/// Edit or send the text typed while the model works. Without a session on
/// screen Enter does nothing: nobody would send what is queued.
pub fn type_ahead(code: crossterm::event::KeyCode, modifiers: crossterm::event::KeyModifiers) {
    use crossterm::event::{KeyCode, KeyModifiers};
    let session = crate::transcript::interactive();
    let mut buf = TYPEAHEAD.lock();
    match code {
        KeyCode::Enter if session => crate::steer::send(&std::mem::take(&mut *buf), false),
        KeyCode::Char('x' | 'X') if session && modifiers.contains(KeyModifiers::CONTROL) =>
            crate::steer::send(&std::mem::take(&mut *buf), true),
        KeyCode::Up if session && buf.is_empty() => {
            if let Some(text) = crate::steer::recall() { *buf = text; }
        }
        KeyCode::Char(c) if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
            if buf.is_empty() && leftover(c) { return; }
            if buf.len() < TYPEAHEAD_CAP { buf.push(c); }
        }
        KeyCode::Backspace => { buf.pop(); }
        KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => buf.clear(),
        _ => return,
    }
    show(buf);
}

fn show(buf: parking_lot::MutexGuard<'_, String>) {
    *TYPED_AT.lock() = Some(Instant::now());
    let text = buf.clone();
    drop(buf);
    crate::transcript::typed(&text);
}

pub fn paste(text: &str) {
    // It is shown and later edited, so it must not control the terminal.
    let text = crate::output_view::safe_text(&text.replace("\r\n", "\n").replace('\r', "\n"));
    let mut buf = TYPEAHEAD.lock();
    let room = TYPEAHEAD_CAP.saturating_sub(buf.len());
    buf.extend(text.chars().scan(0, |used, c| { *used += c.len_utf8(); (*used <= room).then_some(c) }));
    show(buf);
}

/// Move keys that were already typed into the type-ahead buffer.
///
/// crossterm reads everything available at once and queues it where only
/// crossterm looks. Left there, the keys are lost to the line editor, or answer
/// a dialog that was not on screen when they were typed.
pub fn stash_pending() {
    use crossterm::event::{self, Event};
    if !stdin_is_tty() { return; }
    while let Ok(true) = event::poll(Duration::ZERO) {
        match event::read() {
            Ok(Event::Key(key)) => type_ahead(key.code, key.modifiers),
            Ok(Event::Paste(text)) => paste(&text),
            Ok(_) => {}
            Err(_) => return,
        }
    }
}

fn watch(stop: Arc<AtomicBool>, cancel: CancellationToken) {
    use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};

    let mut cancelled = false;
    while !stop.load(Ordering::SeqCst) {
        if PARK_REQUESTED.load(Ordering::SeqCst) {
            PARKED.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(3));
            continue;
        }
        PARKED.store(false, Ordering::SeqCst);

        // A short poll, so a park request or a finished turn is noticed
        // promptly rather than blocking on the next keystroke.
        match event::poll(Duration::from_millis(30)) {
            Ok(true) => {}
            _ => continue,
        }
        // The park flag may have been set while we were polling.
        if PARK_REQUESTED.load(Ordering::SeqCst) {
            continue;
        }
        let (code, modifiers) = match event::read() {
            Ok(Event::Key(KeyEvent { code, modifiers, .. })) => (code, modifiers),
            Ok(Event::Paste(text)) => { paste(&text); continue; }
            _ => continue,
        };

        match code {
            KeyCode::Esc if !cancelled => {
                cancelled = true;
                cancel.cancel();
                render::interrupt_notice();
            }
            KeyCode::Char('t') | KeyCode::Char('T')
                if modifiers.contains(KeyModifiers::CONTROL) =>
            {
                crate::output_view::request();
            }
            KeyCode::Char('o') | KeyCode::Char('O')
                if modifiers.contains(KeyModifiers::CONTROL) =>
            {
                crate::blocks::toggle_thoughts();
            }
            _ => type_ahead(code, modifiers),
        }
    }
    stash_pending();
}
