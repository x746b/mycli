//! Streaming terminal renderer: assistant text, reasoning, and tool activity.
//!
//! Output is line-based rather than a full-screen TUI, so the transcript stays
//! in the scrollback and can be scrolled, selected, and piped.

use crate::markdown;
use crate::ui::{self, ACCENT, BOLD, DIM, ITALIC, RESET, YELLOW};
use crate::blocks::{self, Block, Call, Todo};
use crate::transcript;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

/// Whether reasoning is streamed to the terminal. On by default; toggled with
/// Ctrl+O at the prompt or `/thinking`.
static THINKING_VISIBLE: AtomicBool = AtomicBool::new(true);

pub fn thinking_visible() -> bool {
    THINKING_VISIBLE.load(Ordering::Relaxed)
}

pub fn set_thinking_visible(on: bool) {
    THINKING_VISIBLE.store(on, Ordering::Relaxed);
}

/// What the current model has actually been seen to do. `chat_template_kwargs`
/// is accepted and silently ignored by oMLX for a template that has no thinking
/// flag, so a successful request proves nothing — only watching whether
/// reasoning ever arrives distinguishes a model that reasons from one that
/// cannot. Reset on every model switch.
static REASONING_SEEN: AtomicBool = AtomicBool::new(false);
static TURNS_SEEN: AtomicU32 = AtomicU32::new(0);

pub fn note_reasoning() {
    REASONING_SEEN.store(true, Ordering::Relaxed);
}

/// Whether the last turn ended with an answer, not with an error.
static ANSWERED: AtomicBool = AtomicBool::new(false);
pub fn answered() -> bool { ANSWERED.load(Ordering::Relaxed) }

pub fn note_turn() {
    ANSWERED.store(false, Ordering::Relaxed);
    INTERRUPTED.store(false, Ordering::Relaxed);
    TURNS_SEEN.fetch_add(1, Ordering::Relaxed);
}

pub fn forget_model_observations() {
    REASONING_SEEN.store(false, Ordering::Relaxed);
    TURNS_SEEN.store(0, Ordering::Relaxed);
}

/// `Some(true)` if this model has produced reasoning, `Some(false)` if it has
/// completed turns and never has, `None` while there is nothing to go on.
pub fn model_reasons() -> Option<bool> {
    if REASONING_SEEN.load(Ordering::Relaxed) {
        Some(true)
    } else if TURNS_SEEN.load(Ordering::Relaxed) > 0 {
        Some(false)
    } else {
        None
    }
}

/// Emit model output verbatim instead of rendering it as markdown.
/// Enabled with MYCLI_RAW=1 (any value except empty or "0").
fn raw_mode() -> bool {
    static RAW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *RAW.get_or_init(|| {
        std::env::var("MYCLI_RAW")
            .map(|v| !v.is_empty() && v != "0")
            .unwrap_or(false)
    })
}

pub struct Renderer {
    buffer: String,
    in_thinking: bool,
    in_tool: bool,
    /// Reasoning text for the current block, kept so a hidden block can still
    /// be printed later with `/thinking`.
    think_text: String,
    /// The current reasoning block in the transcript.
    think_item: u64,
    /// Partial (unwrapped) reasoning line being accumulated.
    think_line: String,
    /// Reasoning from the most recent completed block.
    last_thinking: String,
    /// The code block being streamed, and its fence.
    code: Option<StreamedCode>,
    /// Headers of running calls by id, until their results are known.
    pending: Vec<(String, Block)>,
    /// The to-do list of a running call, and the last one of this turn.
    todos: Option<Vec<Todo>>,
    /// Tool calls that are written but not finished, in order.
    calls: Vec<Call>,
    /// `/btw` questions by number, and answers that wait for the end of the
    /// text that is being written.
    asides: Vec<(usize, Block)>,
    /// When the current reasoning began.
    think_since: std::time::Instant,
    /// Set once per turn, so the assistant's first text block gets a marker.
    text_block_open: bool,
    /// Non-blank reasoning lines emitted in the current block.
    think_emitted: usize,
    /// A blank reasoning line is held back until a non-blank one follows, so
    /// leading and trailing padding in the model's reasoning is not rendered.
    think_pending_blank: bool,
    /// When set, output is paused (permission prompt is active).
    pub pause_flag: Option<&'static AtomicBool>,
    /// Bumped by the permission policy once it has decided about a tool call.
    ///
    /// The runner emits `ToolStart` *before* consulting the policy, so without
    /// this handshake the tool header races the approval dialog and can print
    /// above it.
    pub decision_seq: Option<&'static AtomicU64>,
    /// Bumped by this renderer when it starts handling a `ToolStart`, once all
    /// earlier output is on screen. The policy waits for it before drawing an
    /// approval dialog, so a dialog can never split the previous tool's result
    /// block in half.
    pub tool_start_seq: Option<&'static AtomicU64>,
}

pub const TODO_TOOL: &str = "TodoWrite";

struct StreamedCode {
    item: u64,
    view: markdown::Code,
    marker: char,
    count: usize,
}

impl Renderer {
    pub fn new() -> Self {
        Self {
            buffer: String::new(),
            in_thinking: false,
            in_tool: false,
            think_text: String::new(),
            think_item: 0,
            think_line: String::new(),
            last_thinking: String::new(),
            code: None,
            pending: Vec::new(),
            todos: None,
            calls: Vec::new(),
            asides: Vec::new(),
            think_since: std::time::Instant::now(),
            text_block_open: false,
            think_emitted: 0,
            think_pending_blank: false,
            pause_flag: None,
            decision_seq: None,
            tool_start_seq: None,
        }
    }

    /// Check if output should be paused (permission prompt active).
    fn is_paused(&self) -> bool {
        self.pause_flag
            .map(|f| f.load(Ordering::SeqCst))
            .unwrap_or(false)
    }

    // ─── Assistant text ─────────────────────────────────────────────────────

    pub fn push_text(&mut self, delta: &str) {
        // In raw mode (benchmarks, piping to a file) we must not silently drop
        // assistant text emitted while a tool is running — doing so made whole
        // responses look empty in captured transcripts.
        if self.is_paused() || (self.in_tool && !raw_mode()) {
            return; // Drop text while permission prompt or tool execution is active
        }
        if self.in_thinking {
            self.end_thinking();
        }
        if !raw_mode() && self.is_leading_padding(delta) {
            return;
        }
        self.buffer.push_str(delta);
        if transcript::working() && !raw_mode() { return self.stream_text(); }
        // Flush only what markdown can lay out correctly without the rest —
        // prose streams line by line, tables and code fences wait for their
        // closing line. See `markdown::safe_prefix_len`.
        let cut = if raw_mode() {
            self.buffer.rfind('\n').map(|i| i + 1).unwrap_or(0)
        } else {
            markdown::safe_prefix_len(&self.buffer)
        };
        if cut > 0 {
            let to_flush = self.buffer[..cut].to_string();
            self.buffer.drain(..cut);
            self.print_markdown(&to_flush);
        }
    }

    /// With a live part: print what is final, show the rest as it stands. Code
    /// is final line by line, so a block of any length streams.
    fn stream_text(&mut self) {
        loop {
            if let Some(mut code) = self.code.take() {
                let Some(end) = self.buffer.find('\n') else { self.code = Some(code); break };
                let line: String = self.buffer.drain(..=end).collect();
                let width = ui::wrap_width();
                if markdown::closes_code(&line, code.marker, code.count) {
                    transcript::grow(code.item, &code.view.bottom(width), |block| {
                        if let Block::Code { closed, .. } = block { *closed = true; }
                    });
                } else {
                    let shown = code.view.line(&line, width);
                    transcript::grow(code.item, &shown, |block| {
                        if let Block::Code { text, .. } = block { text.push_str(&line); }
                    });
                    self.code = Some(code);
                }
                continue;
            }
            let cut = markdown::safe_prefix_len(&self.buffer);
            if cut > 0 {
                let done: String = self.buffer.drain(..cut).collect();
                self.print_markdown(&done);
            }
            let Some(end) = self.buffer.find('\n') else { break };
            let Some((marker, count, language)) = markdown::opens_code(&self.buffer[..=end]) else { break };
            self.buffer.drain(..=end);
            let first = !std::mem::replace(&mut self.text_block_open, true);
            let view = markdown::Code::new(&language);
            let item = transcript::block(Block::Code { language, text: String::new(), first, closed: false });
            self.code = Some(StreamedCode { item, view, marker, count });
        }
        let unfinished = match &self.code {
            Some(code) if !self.buffer.is_empty() => Some(Block::Text(code.view.clone().line(&self.buffer, ui::wrap_width()))),
            Some(_) => None,
            // Half a table row would only make the columns jump.
            None => {
                let end = self.buffer.rfind('\n').map_or(0, |at| at + 1);
                let text = if markdown::ends_in_table(&self.buffer[..end]) { &self.buffer[..end] } else { &self.buffer[..] };
                (!text.trim().is_empty()).then(|| Block::Answer { text: text.into(), first: !self.text_block_open })
            }
        };
        transcript::generating(unfinished);
    }

    /// Is this delta blank padding that arrived before any real content?
    ///
    /// Models routinely emit a couple of bare newlines before their first
    /// token, and rendering those leaves the transcript full of stray blank
    /// lines. Only the *leading* run qualifies: the buffer must still be empty
    /// as well. Testing `text_block_open` alone dropped every newline-only
    /// delta up to the first flush — and since a flush needs a newline in the
    /// buffer, the first flush never came and the whole response arrived as a
    /// single line, with headings glued to the prose before them and tables
    /// collapsed onto one row.
    fn is_leading_padding(&self, delta: &str) -> bool {
        !self.text_block_open && self.buffer.is_empty() && delta.trim().is_empty()
    }

    // ─── Reasoning ──────────────────────────────────────────────────────────

    pub fn push_thinking(&mut self, delta: &str) {
        note_reasoning();
        if self.is_paused() || raw_mode() {
            self.think_text.push_str(delta);
            return;
        }
        if !self.in_thinking {
            self.begin_thinking();
        }
        self.think_text.push_str(delta);
        if transcript::working() {
            return transcript::regenerate(|block| if let Block::Reasoning { text, .. } = block { text.push_str(delta); });
        }

        if !thinking_visible() {
            self.draw_collapsed_thinking();
            return;
        }

        let width = blocks::thinking_width();
        for ch in delta.chars() {
            if ch == '\r' {
                continue;
            }
            if ch == '\n' {
                self.emit_thinking_line("\n");
                continue;
            }
            self.think_line.push(ch);
            if ui::display_width(&self.think_line) >= width {
                // Prefer breaking at the last space so words stay intact.
                match self.think_line.rfind(' ') {
                    Some(pos) if pos > width / 3 => {
                        let rest = self.think_line[pos + 1..].to_string();
                        self.think_line.truncate(pos);
                        self.emit_thinking_line(" ");
                        self.think_line = rest;
                    }
                    _ => self.emit_thinking_line(""),
                }
            }
        }
    }

    fn begin_thinking(&mut self) {
        self.in_thinking = true;
        self.think_text.clear();
        self.think_line.clear();
        self.think_emitted = 0;
        self.think_pending_blank = false;
        self.flush_text_buffer();
        self.text_block_open = false;
        self.print_asides();
        if transcript::working() {
            self.think_since = std::time::Instant::now();
            return transcript::generating(Some(Block::Reasoning { text: String::new(), since: self.think_since }));
        }
        // Also when hidden: Ctrl+O may reveal the rest of the block. The
        // collapsed indicator overwrites its line, so it gets one of its own.
        self.think_item = transcript::block(Block::Thinking { title: thinking_visible(), text: String::new() });
    }

    /// Print the accumulated row. `end` is what separated it from the next one
    /// in the reasoning itself: a newline, or nothing but the wrapping.
    fn emit_thinking_line(&mut self, end: &str) {
        let line = std::mem::take(&mut self.think_line);
        let add = |block: &mut Block| {
            if let Block::Thinking { text, .. } = block { text.push_str(&line); text.push_str(end); }
        };
        if line.trim().is_empty() {
            // Hold it back: only render a gap that turns out to be interior.
            self.think_pending_blank = self.think_emitted > 0;
            transcript::grow(self.think_item, "", add);
            return;
        }
        let gap = if std::mem::take(&mut self.think_pending_blank) { format!("  {DIM}│{RESET}\n") } else { String::new() };
        transcript::grow(self.think_item, &format!("{gap}  {DIM}│ {line}{RESET}\n"), add);
        self.think_emitted += 1;
    }

    /// Single self-overwriting line shown when reasoning is hidden, so the user
    /// still sees that the model is working.
    fn draw_collapsed_thinking(&self) {
        let chars = self.think_text.chars().count();
        let text = format!("  {DIM}{ITALIC}✻ Thinking… {chars} chars · ctrl+o to show{RESET}");
        transcript::line(text);
    }

    fn end_thinking(&mut self) {
        if !self.in_thinking {
            return;
        }
        self.in_thinking = false;
        if transcript::working() {
            transcript::generating(None);
            // Some models open and close their reasoning without any.
            if !self.think_text.trim().is_empty() {
                let text = self.think_text.trim_matches('\n').to_string();
                transcript::block(Block::Thought { text, secs: Some(self.think_since.elapsed().as_secs()) });
                self.last_thinking = std::mem::take(&mut self.think_text);
            }
            return;
        }
        if thinking_visible() && !raw_mode() {
            if !self.think_line.is_empty() {
                self.emit_thinking_line("\n");
            }
            self.think_pending_blank = false;
        } else if !raw_mode() {
            self.think_line.clear();
            eprintln!();
        }
        self.last_thinking = std::mem::take(&mut self.think_text);
    }

    /// Print the most recent reasoning block. Used by `/thinking` after a block
    /// was streamed in collapsed form.
    pub fn replay_last_thinking(&self) -> bool {
        if self.last_thinking.trim().is_empty() {
            return false;
        }
        transcript::block(Block::Recall(self.last_thinking.clone()));
        true
    }

    // ─── Tools ──────────────────────────────────────────────────────────────

    /// The model begins to write a tool call.
    pub fn tool_input_start(&mut self, id: &str, name: &str) {
        if !transcript::working() || raw_mode() { return; }
        self.flush();
        if name == TODO_TOOL { return; }
        self.calls.push(Call { id: id.into(), name: name.into(), json: String::new(), since: None, doing: Vec::new(), steps: 0 });
        self.show_calls();
    }

    pub fn tool_input(&mut self, id: &str, json: &str) {
        let Some(call) = self.calls.iter_mut().find(|call| call.id == id) else { return };
        call.json.push_str(json);
        transcript::regenerate(|block| {
            if let Block::Calls(calls) = block {
                if let Some(call) = calls.iter_mut().find(|call| call.id == id) { call.json.push_str(json); }
            }
        });
    }

    /// A helper agent began its next tool call.
    pub fn helper_step(&mut self, id: &str, step: u32, name: &str, input: &serde_json::Value) {
        let Some(call) = self.calls.iter_mut().find(|call| call.id == id) else { return };
        call.step(step, name, input);
        self.show_calls();
    }

    fn show_calls(&self) {
        transcript::generating((!self.calls.is_empty()).then(|| Block::Calls(self.calls.clone())));
    }

    pub fn tool_start(&mut self, id: &str, name: &str, input: &serde_json::Value) {
        self.in_tool = true;
        // Everything the previous events produced must be on screen before the
        // policy is allowed to draw a dialog.
        self.flush();
        if let Some(seq) = self.tool_start_seq {
            seq.fetch_add(1, Ordering::SeqCst);
        }
        // With a live part the dialog has its own place and cannot collide.
        if !transcript::working() { self.await_permission_decision(); }
        self.text_block_open = false;
        self.print_asides();
        if name == TODO_TOOL && transcript::working() {
            self.todos = Some(Todo::list(input));
            return;
        }
        let header = Block::tool_call(name, input);
        if transcript::working() {
            // One block for the whole call, printed when it is done.
            self.pending.push((id.into(), header));
            let running = Call { id: id.into(), name: name.into(), json: input.to_string(), since: Some(std::time::Instant::now()), doing: Vec::new(), steps: 0 };
            match self.calls.iter_mut().find(|call| call.id == id) {
                Some(call) => *call = running,
                None => self.calls.push(running),
            }
            self.show_calls();
        } else if name == cersei_agent::agent_tool::NAME {
            // Several may run at once; the header goes with the result.
            self.pending.push((id.into(), header));
        } else {
            transcript::block(header);
        }
    }

    pub fn tool_end(&mut self, id: &str, name: &str, result: &str, metadata: Option<&serde_json::Value>, is_error: bool, duration: Duration) {
        self.in_tool = false;
        if name == TODO_TOOL && !is_error && transcript::working() {
            // The list has its own place; the call itself is not worth a line.
            return transcript::todos(self.todos.clone().unwrap_or_default());
        }
        self.calls.retain(|call| call.id != id);
        self.show_calls();
        if let Some(at) = self.pending.iter().position(|(call, _)| call == id) { transcript::block(self.pending.remove(at).1); }
        self.in_tool = !self.pending.is_empty();
        transcript::block(if name == cersei_agent::agent_tool::NAME && !is_error {
            Block::helper_report(result, metadata.and_then(|m| m.get("tool_calls")?.as_u64()), Some(duration))
        } else {
            Block::tool_result(name, result, is_error, Some(duration))
        });
    }

    // \u{2500}\u{2500}\u{2500} Diagnostics \u{2500}\u{2500}\u{2500}

    /// Block until the permission policy has ruled on the pending call, so the
    /// header always lands below any approval dialog.
    ///
    /// Two phases: wait for the policy to *reach* a decision (bounded — a tool
    /// the runner rejects as unknown never reaches the policy at all), then
    /// wait out any dialog it raised, which is only over when the user answers.
    fn await_permission_decision(&self) {
        if let Some(seq) = self.decision_seq {
            let start = seq.load(Ordering::SeqCst);
            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            while seq.load(Ordering::SeqCst) == start && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        while self.is_paused() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The model has read messages the user sent during its work.
    pub fn steered(&mut self, text: &str) {
        self.flush();
        self.text_block_open = false;
        self.print_asides();
        transcript::block(Block::Steering(text.into()));
        transcript::touch();
    }

    /// A `/btw` question, or with an answer its end.
    pub fn aside(&mut self, id: usize, question: String, answer: Option<Result<String, String>>) {
        self.asides.retain(|(other, _)| *other != id);
        self.asides.push((id, Block::Aside { question, answer }));
        self.print_asides();
    }

    /// Print answers, but never into the middle of the model's text.
    fn print_asides(&mut self) {
        let free = !self.text_block_open && self.buffer.is_empty() && self.code.is_none();
        for (id, block) in std::mem::take(&mut self.asides) {
            if free && matches!(block, Block::Aside { answer: Some(_), .. }) { transcript::block(block); } else { self.asides.push((id, block)); }
        }
        transcript::asides(self.asides.iter().map(|(_, block)| match block {
            Block::Aside { question, answer } => Block::Aside { question: question.clone(), answer: answer.clone() },
            _ => unreachable!("only asides"),
        }).collect());
    }

    pub fn error(&mut self, msg: &str) {
        self.flush();
        transcript::block(Block::Error(msg.into()));
    }

    /// A dim, single-line notice (mode switches, hints).
    pub fn notice(&mut self, msg: &str) {
        eprintln!("  {DIM}{msg}{RESET}");
    }

    // ─── Lifecycle ──────────────────────────────────────────────────────────

    /// After an interruption: what ran leaves its header, the rest is gone.
    fn drop_calls(&mut self) {
        // Where the list stood goes into the conversation once per turn.
        if let Some(todos) = self.todos.take().filter(|todos| !todos.is_empty()) {
            if todos.iter().all(Todo::done) { transcript::todos(Vec::new()); }
            transcript::block(Block::Todos(todos));
        }
        self.calls.clear();
        self.in_tool = false;
        transcript::generating(None);
        for (_, call) in self.pending.drain(..) { transcript::block(call); }
    }

    fn flush_text_buffer(&mut self) {
        if self.calls.is_empty() { transcript::generating(None); }
        if let Some(mut code) = self.code.take() {
            // The model stopped inside the block; close it as it is.
            let rest = std::mem::take(&mut self.buffer);
            let width = ui::wrap_width();
            let mut shown = if rest.is_empty() { String::new() } else { code.view.line(&rest, width) };
            shown.push_str(&code.view.bottom(width));
            transcript::grow(code.item, &shown, |block| {
                if let Block::Code { text, closed, .. } = block { text.push_str(&rest); *closed = true; }
            });
        }
        if !self.buffer.is_empty() {
            let remaining = std::mem::take(&mut self.buffer);
            self.print_markdown(&remaining);
        }
    }

    pub fn flush(&mut self) {
        self.end_thinking();
        self.flush_text_buffer();
        let _ = io::stdout().flush();
        let _ = io::stderr().flush();
    }

    /// The turn ended early.
    pub fn stopped(&mut self) {
        self.flush();
        self.text_block_open = false;
        self.drop_calls();
        // Open questions ended with the turn.
        self.print_asides();
        self.asides.clear();
        transcript::asides(Vec::new());
        print_interrupted();
    }

    pub fn complete(&mut self) {
        ANSWERED.store(true, Ordering::Relaxed);
        self.flush();
        self.text_block_open = false;
        self.drop_calls();
        self.print_asides();
        println!();
    }

    fn print_markdown(&mut self, text: &str) {
        // Raw mode emits the model's bytes verbatim. termimad rewrites markdown
        // for display, which mangles technical output: `*` is consumed as
        // emphasis (so `{{7*7}}` prints as `{{77}}`) and tables become box
        // drawing. Benchmarks and redirected output need the original text.
        if raw_mode() {
            print!("{text}");
            return;
        }
        let first = !self.text_block_open;
        if first && blocks::markdown(text).trim().is_empty() { return; }
        self.text_block_open = true;
        transcript::block(Block::Answer { text: text.into(), first });
    }
}

/// The user pressed Esc. With a live part the clock says so at once, and the
/// mark follows when the unfinished answer is printed; see [`Renderer::stopped`].
pub fn interrupt_notice() {
    INTERRUPTED.store(true, Ordering::Relaxed);
    if !transcript::stopping() { print_interrupted(); }
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

fn print_interrupted() {
    if INTERRUPTED.swap(false, Ordering::Relaxed) { eprint!("\n  {YELLOW}\u{2718} interrupted{RESET}\n"); }
}

// ─── Startup banner ─────────────────────────────────────────────────────────

/// Print the logo. Emitted before the agent is constructed so that provider
/// and MCP lines appear underneath it rather than above.
/// Spaces between the logo's descender line and the version. The descender
/// leaves the right half of that line empty, which is where the version goes —
/// flush with the logo's own right edge, so it reads as part of the block
/// rather than a line tacked underneath. At least one space always separates
/// them, however long the version string grows.
fn version_pad(logo: &str, last_line: &str, version: &str) -> usize {
    let width = logo.lines().map(|l| l.chars().count()).max().unwrap_or(0);
    width
        .saturating_sub(last_line.chars().count() + version.chars().count())
        .max(1)
}

pub fn logo() {
    const LOGO: &str = r#"                   _____ _     __
                  / ____| |   /_ |
  _ __ ___  _   _| |    | |    | |
 | '_ ` _ \| | | | |    | |    | |
 | | | | | | |_| | |____| |____| |
 |_| |_| |_|\__, |\_____|______|_|
             __/ |
            |___/"#;

    let version = format!("v{}", env!("CARGO_PKG_VERSION"));
    let mut lines: Vec<String> = LOGO.lines().map(str::to_string).collect();
    if let Some(last) = lines.pop() {
        let pad = " ".repeat(version_pad(LOGO, &last, &version));
        lines.push(format!("{last}{pad}{RESET}{DIM}{version}"));
    }

    eprint!("\n{ACCENT}{BOLD}{}{RESET}\n\n", lines.join("\n"));
}

/// Print the session context line, after the agent is built.
pub fn session_info(config: &crate::config::Config, model_display: &str) {
    let dir = config.working_dir.display().to_string();
    let cwd = crate::links::path(&ui::short_path(&dir), &dir);
    eprint!(
        "  {} · {} · Tools: {} · max_turns:{} · {}\n",
        config.provider,
        model_display,
        crate::config::tool_tier_label(config),
        config.max_turns,
        cwd,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The regression that made every response arrive as one line.
    #[test]
    fn newlines_survive_before_the_first_flush() {
        let mut r = Renderer::new();
        // Blank deltas before any content are padding.
        assert!(r.is_leading_padding("\n"));
        assert!(r.is_leading_padding("\n\n"));

        r.buffer.push_str("# Heading");
        // Now a newline-only delta is content: it is what makes the next line
        // a new block rather than a continuation of this one.
        assert!(!r.is_leading_padding("\n"));
        assert!(!r.is_leading_padding("\n\n"));
    }

    /// End to end: deltas in, buffer keeps every newline the model sent.
    #[test]
    fn streamed_deltas_keep_their_structure() {
        let mut r = Renderer::new();
        for delta in ["\n\n", "# Title", "\n", "\n", "## Part 1", "\n", "body"] {
            r.push_text(delta);
        }
        // Whatever has not flushed yet plus what has must reconstruct the
        // source; the trailing partial line is what remains buffered.
        assert!(r.buffer.ends_with("body"), "{:?}", r.buffer);
        assert!(!r.buffer.starts_with('\n'), "leading padding kept: {:?}", r.buffer);
    }

    /// These statics are process-wide, so anything touching them serialises —
    /// the alternative is a test that passes alone and fails in a full run.
    static OBSERVATION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// oMLX accepts `chat_template_kwargs` for a template with no thinking flag
    /// and ignores it, so "the request succeeded" is not evidence the switch
    /// did anything. Only observed reasoning is.
    #[test]
    fn model_reasoning_is_reported_only_once_observed() {
        let _guard = OBSERVATION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        forget_model_observations();
        assert_eq!(model_reasons(), None, "nothing seen yet is not a verdict");

        // A completed turn with no reasoning: a Gemma-style model.
        note_turn();
        assert_eq!(model_reasons(), Some(false));

        // Reasoning arriving settles it, and outweighs any number of quiet turns.
        note_reasoning();
        assert_eq!(model_reasons(), Some(true));
        note_turn();
        assert_eq!(model_reasons(), Some(true));

        // Observations belong to a model, not to the session.
        forget_model_observations();
        assert_eq!(model_reasons(), None);
    }

    /// The version sits flush with the logo's right edge, and never runs into
    /// the ASCII art no matter how long the version string gets.
    #[test]
    fn version_sits_flush_with_the_logo_edge() {
        let logo = "  aaaaaaaaaaaaaaaaaa\n bbbb";
        let width = 20;

        let pad = version_pad(logo, " bbbb", "v1.0.0");
        assert_eq!(" bbbb".len() + pad + "v1.0.0".len(), width, "right edges differ");

        // A version too long to fit still keeps a separating space.
        assert_eq!(version_pad(logo, " bbbb", "v100.200.300-rc1"), 1);
    }

}
