//! REPL + single-shot execution, agent construction, and event loop.

use crate::config::{self, Config};
use chrono::Datelike;
use crate::render::{self, Renderer};
use crate::keys;
use crate::status;
use crate::ui::{self, ACCENT, DIM, GREEN, RED, RESET, YELLOW};
use crate::Cli;

use cersei::Agent;
use cersei::events::AgentEvent;
use cersei_memory::manager::MemoryManager;
use cersei_provider::OpenAi;
use cersei_tools::permissions::{PermissionDecision, PermissionPolicy, PermissionRequest};
use cersei_tools::PermissionLevel;
use parking_lot::Mutex;
use futures::StreamExt;
use rustyline::completion::{Completer, Pair};
use rustyline::error::ReadlineError;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::validate::Validator;
use rustyline::{
    Cmd, ConditionalEventHandler, Config as RlConfig, Editor, EventHandler, Helper, KeyEvent,
};
use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

// ─── Permission policy ──────────────────────────────────────────────────────

/// Global flag: when true, the renderer should buffer output instead of printing.
static PERMISSION_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Bumped once per tool call, when the policy has decided. Every tool the
/// runner can execute passes through a policy, so this always advances; the
/// renderer waits on it to keep the tool header below the approval dialog.
static PERMISSION_SEQ: AtomicU64 = AtomicU64::new(0);

/// The token for the turn in flight, so the SIGINT handler can trip whichever
/// one is current. Re-armed before every turn: a `CancellationToken` is
/// one-shot, so reusing a tripped one would make the session refuse all
/// further work after a single interrupt.
static TURN_CANCEL: Mutex<Option<CancellationToken>> = Mutex::new(None);

/// Install a fresh cancellation token for the coming turn.
fn arm_turn_cancel() -> CancellationToken {
    let token = CancellationToken::new();
    *TURN_CANCEL.lock() = Some(token.clone());
    token
}

fn turn_cancelled() -> bool {
    TURN_CANCEL.lock().as_ref().is_some_and(|token| token.is_cancelled())
}

/// Trip the current turn's token, if a turn is running.
fn cancel_current_turn() {
    if let Some(token) = TURN_CANCEL.lock().as_ref() {
        token.cancel();
    }
}

/// Outcome of the last MCP connection attempt: server name, and either the
/// names of tools it exposed or why it failed.
///
/// `/mcp` runs long after the agent was built and has no handle on the
/// manager, so the result is recorded here rather than guessed at.
type McpReport = Vec<(String, std::result::Result<Vec<String>, String>)>;
static MCP_REPORT: Mutex<McpReport> = Mutex::new(Vec::new());

fn set_mcp_report(report: McpReport) {
    *MCP_REPORT.lock() = report;
}

/// Bumped by the renderer when it begins handling a `ToolStart`, after every
/// earlier event has been written. The interactive policy waits for it before
/// drawing a dialog, so an approval panel can never appear in the middle of the
/// previous tool's result block.
static TOOL_START_SEQ: AtomicU64 = AtomicU64::new(0);

/// Approve everything (`--yes`). Wraps the decision in the same handshake as
/// the interactive policy so tool headers stay ordered in both modes.
struct AutoApprove;

#[async_trait::async_trait]
impl PermissionPolicy for AutoApprove {
    async fn check(&self, request: &PermissionRequest) -> PermissionDecision {
        PERMISSION_SEQ.fetch_add(1, Ordering::SeqCst);
        if cersei_tools::sandbox::wants_escape(&request.tool_input) {
            return PermissionDecision::Deny(
                "Running outside the sandbox needs the user's approval, which -y does not give. Work inside the sandbox, or tell the user which command to run.".into());
        }
        PermissionDecision::Allow
    }
}

struct InteractivePermissions {
    questions: Arc<Questions>,
    /// Helpers may ask at the same time; the user sees one question at a time.
    queue: tokio::sync::Mutex<()>,
}

struct Questions {
    session_allowed: Mutex<HashSet<String>>,
    /// Value of [`TOOL_START_SEQ`] as of the previous decision.
    last_tool_start: Mutex<u64>,
}

impl InteractivePermissions {
    fn new() -> Self {
        let questions = Questions {
            session_allowed: Mutex::new(HashSet::new()),
            last_tool_start: Mutex::new(TOOL_START_SEQ.load(Ordering::SeqCst)),
        };
        Self { questions: Arc::new(questions), queue: tokio::sync::Mutex::new(()) }
    }
}

impl Questions {

    /// Wait (bounded) for the renderer to reach this call's `ToolStart`, so all
    /// prior output is flushed before a dialog is drawn.
    fn await_renderer(&self) {
        let mut last = self.last_tool_start.lock();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            let now = TOOL_START_SEQ.load(Ordering::SeqCst);
            if now != *last || std::time::Instant::now() >= deadline {
                *last = now;
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn decide(&self, request: &PermissionRequest) -> PermissionDecision {
        match request.permission_level {
            PermissionLevel::None | PermissionLevel::ReadOnly => return PermissionDecision::Allow,
            PermissionLevel::Forbidden => {
                return PermissionDecision::Deny("Forbidden".into());
            }
            _ => {}
        }

        // Always asked: "don't ask again" covers sandboxed commands only.
        let escape = cersei_tools::sandbox::wants_escape(&request.tool_input);
        if !escape && self.session_allowed.lock().contains(&request.tool_name) {
            return PermissionDecision::Allow;
        }

        // A helper's calls are not announced to the renderer one by one.
        if request.helper.is_none() { self.await_renderer(); }
        // Better not under the fingers of someone who is typing a message.
        while keys::typing() && !turn_cancelled() { std::thread::sleep(std::time::Duration::from_millis(20)); }
        if turn_cancelled() { return PermissionDecision::Deny("Cancelled".into()); }
        PERMISSION_ACTIVE.store(true, Ordering::SeqCst);
        let decision = {
            // Over before the turn goes on, which reports its own state.
            let _blocked = crate::herdr::blocked(&format!("{} waits for your approval", request.tool_name));
            permission_prompt(request, !escape)
        };
        PERMISSION_ACTIVE.store(false, Ordering::SeqCst);
        match decision {
            'y' => PermissionDecision::AllowOnce,
            's' if !escape => {
                self.session_allowed
                    .lock()
                    .insert(request.tool_name.clone());
                PermissionDecision::AllowForSession
            }
            _ => PermissionDecision::Deny("Denied by user".into()),
        }
    }
}

#[async_trait::async_trait]
impl PermissionPolicy for InteractivePermissions {
    async fn check(&self, request: &PermissionRequest) -> PermissionDecision {
        let _turn = self.queue.lock().await;
        // Waiting for a key must not stop the other helpers.
        let (questions, asked) = (self.questions.clone(), request.clone());
        let decision = tokio::task::spawn_blocking(move || questions.decide(&asked)).await
            .unwrap_or_else(|_| PermissionDecision::Deny("The question failed.".into()));
        PERMISSION_SEQ.fetch_add(1, Ordering::SeqCst);
        decision
    }
}

/// Interactive permission prompt with ←→ / Tab selection.
fn permission_prompt(req: &PermissionRequest, offer_session: bool) -> char {
    use crossterm::event::{self, Event, KeyCode, KeyEvent};
    use crossterm::{cursor, execute, terminal};

    // Take the keyboard from the key watcher for the duration of the dialog.
    keys::park();

    let options: &[(char, &str)] = &[
        ('y', "Yes"),
        ('s', "Yes, don't ask again"),
        ('n', "No"),
    ];
    let options: Vec<(char, &str)> = options.iter().copied().filter(|(key, _)| offer_session || *key != 's').collect();
    let options = options.as_slice();
    let mut sel: usize = 0;

    // Part of the live block, unless it is too long to be seen whole there.
    let about = || crate::blocks::Block::Approval(req.clone());
    let inside = keys::stdin_is_tty() && crate::transcript::fits(&about());
    if !inside { crate::transcript::block(about()); }

    if !keys::stdin_is_tty() {
        keys::unpark();
        eprint!("  [Y]es [N]o{}: ", if offer_session { " [S]ession-allow" } else { "" });
        let _ = io::stderr().flush();
        let mut input = String::new();
        let _ = io::stdin().read_line(&mut input);
        eprintln!();
        return input.trim().chars().next().unwrap_or('n');
    }
    keys::enter();
    // When questions follow each other closely, a second key press meant for the
    // last one must not answer this one.
    // Read them as they come, to tell them from keys pressed later.
    while keys::since_answer().is_some_and(|since| since < keys::SETTLE) {
        keys::stash_pending();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Only keys pressed from here on may answer.
    keys::stash_pending();

    let choice = |selected, typing| crate::blocks::Block::Choice { labels: options.iter().map(|(_, label)| *label).collect(), selected, typing };
    let working = crate::transcript::working();
    let mut stderr = io::stderr();
    // Single-shot mode on a terminal has no live part; the line is rewritten.
    let mut show = |selected, typing, again| {
        if working { return crate::transcript::dialog(inside.then(about), Some(choice(selected, typing))); }
        if again { let _ = execute!(stderr, cursor::MoveUp(1), terminal::Clear(terminal::ClearType::CurrentLine)); }
        let _ = write!(stderr, "{}\r\n", choice(selected, typing).draw());
        let _ = stderr.flush();
    };
    // An unfinished message keeps the keyboard until it is sent, or until an
    // arrow key says that the question is meant. Otherwise the next letter of
    // "yes, but ...", or the Enter after it, would approve.
    let mut typing = working && keys::drafting();
    show(sel, typing, false);

    let result = loop {
        // The turn may end while the question is open.
        if turn_cancelled() { break 'n'; }
        if !event::poll(RESIZE_CHECK).unwrap_or(true) { continue; }
        let read = event::read();
        if let Ok(Event::Paste(text)) = &read {
            keys::paste(text);
            if working && keys::drafting() { typing = true; show(sel, typing, true); }
            continue;
        }
        if let Ok(Event::Key(KeyEvent { code, modifiers, .. })) = read {
            if typing && !matches!(code, KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab | KeyCode::Esc) {
                keys::type_ahead(code, modifiers);
                if keys::typed().is_empty() {
                    // Sent or cleared; a key pressed right after it is no answer.
                    std::thread::sleep(keys::SETTLE);
                    keys::stash_pending();
                    typing = keys::drafting();
                    show(sel, typing, true);
                }
                continue;
            }
            typing = false;
            match code {
                KeyCode::Left | KeyCode::BackTab => {
                    sel = if sel > 0 { sel - 1 } else { options.len() - 1 };
                    show(sel, typing, true);
                }
                KeyCode::Right | KeyCode::Tab => {
                    sel = if sel < options.len() - 1 { sel + 1 } else { 0 };
                    show(sel, typing, true);
                }
                KeyCode::Enter => break options[sel].0,
                KeyCode::Char('y') | KeyCode::Char('Y') => break 'y',
                KeyCode::Char('n') | KeyCode::Char('N') => break 'n',
                KeyCode::Char('s') | KeyCode::Char('S') if offer_session => break 's',
                KeyCode::Esc => break 'n',
                _ => {}
            }
        }
    };

    keys::answered(result);
    keys::exit();
    keys::unpark();

    // Replace the options line with the outcome
    if working { crate::transcript::dialog(None, None); } else { let _ = execute!(stderr, cursor::MoveUp(1), terminal::Clear(terminal::ClearType::CurrentLine)); }
    let label = match result {
        'y' => format!("  {GREEN}✓ allowed{RESET}"),
        's' => format!(
            "  {GREEN}✓ allowed{RESET} {DIM}· {} won't ask again this session{RESET}",
            req.tool_name
        ),
        _ => format!("  {RED}✗ denied{RESET}"),
    };
    // The block of the call shows the outcome; only a lasting choice is noted.
    if !inside || result == 's' { eprintln!("{label}\r"); }

    result
}

/// How often an open dialog looks for a new terminal size.
const RESIZE_CHECK: std::time::Duration = std::time::Duration::from_millis(100);

// ─── Rustyline helper ───────────────────────────────────────────────────────

#[derive(Clone)]
struct MyHelper {
    commands: Vec<String>,
}

impl MyHelper {
    fn new() -> Self {
        Self {
            commands: vec![
                "/help",
                "/clear",
                "/compact",
                "/sessions",
                "/resume",
                "/memory",
                "/remember",
                "/model",
                "/models",
                "/cloud",
                "/local",
                "/bench",
                "/grade",
                "/tools",
                "/tasks",
                "/settings",
                "/set",
                "/sandbox",
                "/audit",
                "/mcp",
                "/usage",
                "/btw",
                "/persona",
                "/prompts",
                "/skill",
                "/thinking",
                "/reasoning",
                "/exit",
                "/quit",
            ]
                .into_iter()
                .map(String::from)
                .collect(),
        }
    }
}

impl Completer for MyHelper {
    type Candidate = Pair;
    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &rustyline::Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        if let Some(matches) = crate::help::complete(line) {
            let pairs = matches.into_iter().map(|c| Pair { display: c.clone(), replacement: c }).collect();
            return Ok((0, pairs));
        }
        if line.starts_with('/') {
            let candidates: Vec<Pair> = self
                .commands
                .iter()
                .filter(|c| c.starts_with(line))
                .map(|c| Pair {
                    display: c.clone(),
                    replacement: c.clone(),
                })
                .collect();
            return Ok((0, candidates));
        }
        Ok((pos, vec![]))
    }
}

impl Hinter for MyHelper {
    type Hint = String;
    fn hint(&self, line: &str, pos: usize, _: &rustyline::Context<'_>) -> Option<String> {
        // With a prediction on screen, inserting a letter skips `highlight_char`.
        crate::transcript::prompt_edited(line, pos);
        let hint = if !PREDICTING.load(Ordering::Relaxed) || pos < line.len() {
            None
        } else if line.is_empty() {
            crate::suggest::current().map(|text| ui::truncate(&text, ui::term_width().saturating_sub(4)))
        } else {
            crate::suggest::cancel();
            crate::predict::complete(line)
        };
        crate::transcript::prompt_hinted(hint.as_deref().unwrap_or(""));
        hint
    }
}
/// Whether the main input line is read: a prompt for the model, not a name or a Y/n.
static PREDICTING: AtomicBool = AtomicBool::new(false);

/// Tab and → take the predicted word, with the space after it, or on an empty
/// line the suggested prompt. Without either they do what they always do.
struct AcceptWord;
impl ConditionalEventHandler for AcceptWord {
    fn handle(&self, _evt: &rustyline::Event, _n: rustyline::RepeatCount, _positive: bool, ctx: &rustyline::EventContext<'_>) -> Option<Cmd> {
        if ctx.line().is_empty() && PREDICTING.load(Ordering::Relaxed) {
            return crate::suggest::current().map(|text| Cmd::Insert(1, text));
        }
        let hint = ctx.hint_text().filter(|hint| !hint.is_empty() && ctx.pos() == ctx.line().len())?;
        Some(Cmd::Insert(1, format!("{hint} ")))
    }
}

impl Highlighter for MyHelper {
    fn highlight_hint<'h>(&self, hint: &'h str) -> Cow<'h, str> {
        Cow::Owned(format!("{DIM}{hint}{RESET}"))
    }

    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(
        &'s self,
        prompt: &'p str,
        _default: bool,
    ) -> Cow<'b, str> {
        match crate::transcript::before_prompt() {
            Some(screen) => Cow::Owned(screen + prompt),
            None => Cow::Borrowed(prompt),
        }
    }

    /// Called on every edit and cursor move, before the editor draws it.
    fn highlight_char(&self, line: &str, pos: usize, kind: rustyline::highlight::CmdKind) -> bool {
        crate::transcript::prompt_edited(line, pos);
        // Moving away from the end takes the prediction off the screen.
        let leaving = matches!(kind, rustyline::highlight::CmdKind::MoveCursor) && pos < line.len();
        if leaving { crate::transcript::prompt_hinted(""); }
        crate::transcript::take_suggested() || leaving && PREDICTING.load(Ordering::Relaxed)
    }
}
impl Validator for MyHelper {}
impl Helper for MyHelper {}

/// Ctrl+O at the prompt opens or folds the reasoning in the whole conversation.
///
/// The repaint of the prompt draws the transcript again.
struct ToggleThinking;
struct ViewOutput;
impl ConditionalEventHandler for ViewOutput {
    fn handle(&self, _evt: &rustyline::Event, _n: rustyline::RepeatCount,
        _positive: bool, _ctx: &rustyline::EventContext<'_>) -> Option<Cmd> {
        crate::output_view::show();
        Some(Cmd::Repaint)
    }
}

/// Keep blank submissions inside the editor so they do not leave frames in
/// the transcript. Handle this before readline accepts (and prints) the line.
struct SubmitInput;

impl ConditionalEventHandler for SubmitInput {
    fn handle(
        &self,
        _evt: &rustyline::Event,
        _n: rustyline::RepeatCount,
        _positive: bool,
        ctx: &rustyline::EventContext<'_>,
    ) -> Option<Cmd> {
        // Elsewhere an empty line is an answer: the default, or none.
        Some(if ctx.line().trim().is_empty() && PREDICTING.load(Ordering::Relaxed) {
            Cmd::Noop
        } else {
            Cmd::AcceptLine
        })
    }
}

impl ConditionalEventHandler for ToggleThinking {
    fn handle(
        &self,
        _evt: &rustyline::Event,
        _n: rustyline::RepeatCount,
        _positive: bool,
        _ctx: &rustyline::EventContext<'_>,
    ) -> Option<Cmd> {
        crate::blocks::toggle_thoughts();
        Some(Cmd::Repaint)
    }
}

// ─── Prompt ─────────────────────────────────────────────────────────────────


/// Readline has moved below the entire submitted input, including wrapped
/// rows. Only now is the position of the closing rule known.
fn prompt_close() {
    crate::transcript::block(crate::blocks::Block::Rule { gap: false });
}

/// Read a line, starting with `initial`, and keep it in the transcript.
fn read_line(editor: &mut Editor<MyHelper, rustyline::history::DefaultHistory>, prompt: &str, initial: &str, frame: bool) -> rustyline::Result<String> {
    // Leave the rows below the prompt to the editor: prepainting a closing rule
    // there leaves fragments inside multiline input.
    crate::transcript::prompt_opened(prompt, frame.then_some(crate::blocks::Block::Rule { gap: true }));
    PREDICTING.store(frame, Ordering::Relaxed);
    let read = editor.readline_with_initial(prompt, (initial, ""));
    if let (true, Ok(line)) = (frame, &read) { crate::predict::learn(line); }
    crate::transcript::prompt_closed(format!("{prompt}{}\n", read.as_deref().unwrap_or("")));
    read
}

fn prompt_line() -> String {
    ui::PROMPT.to_string()
}

// ─── Build agent ────────────────────────────────────────────────────────────

/// Is this session pointed at a local server?
///
/// Local servers carry extensions a cloud endpoint does not — model metadata
/// on `/v1/models`, a web search endpoint — so several decisions turn on it.
fn is_local_provider(config: &Config) -> bool {
    config.is_local()
}

fn build_provider(config: &Config) -> anyhow::Result<(OpenAi, String)> {
    let api_key = if config.api_key.is_empty() {
        "mycli".to_string()
    } else {
        config.api_key.clone()
    };

    let is_local = is_local_provider(config);

    let model = if config.model.is_empty() {
        if is_local {
            // Auto-detect from oMLX
            detect_omlx_model(&config.base_url, &api_key)
                .unwrap_or_else(|| "auto".to_string())
        } else {
            "auto".to_string()
        }
    } else {
        config.model.clone()
    };

    if !is_local && api_key == "mycli" {
        anyhow::bail!(
            "No API key for cloud provider '{}'. Add it to ~/.config/mycli/config.toml under [cloud.{}]",
            config.provider, config.provider
        );
    }

    let mut builder = OpenAi::builder()
        .api_key(api_key)
        .base_url(&config.base_url)
        .model(&model);
    if let Some(profile) = config.cloud.get(&config.provider) {
        if let Some(organization) = &profile.organization {
            builder = builder.organization(organization);
        }
        if let Some(project) = &profile.project {
            builder = builder.project(project);
        }
    }
    // Discovery renders the model's chat template; cheap, and skipped when
    // the cached template hash still matches.
    if is_local {
        off_runtime(|| crate::reasoning_cache::ensure(reasoning_server(config), &model));
    }
    if let Some(levels) = config.reasoning_levels_for(&model) {
        builder = builder.reasoning_levels(levels);
    }
    let provider = builder.build()?;

    Ok((provider, model))
}

/// Run a blocking HTTP call off the async runtime.
///
/// `reqwest::blocking` builds a tokio runtime of its own and panics when that
/// runtime is dropped inside an asynchronous context — which is exactly where
/// slash commands run, so `/model` and `/usage` aborted the process. A scoped
/// thread gives it a plain thread to live and die on, and borrows still work.
fn off_runtime<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| match scope.spawn(f).join() {
        Ok(value) => value,
        Err(panic) => std::panic::resume_unwind(panic),
    })
}

/// Query oMLX /v1/models and return all available model IDs.
fn list_omlx_models(base_url: &str, api_key: &str) -> Vec<String> {
    off_runtime(|| list_omlx_models_blocking(base_url, api_key))
}

/// Context window a local server advertises for `model`, if it does.
///
/// oMLX returns `max_model_len` from `/v1/models`. Guessing the window from
/// the model name is only ever approximate — a 256k model named
/// `Qwen3.6-35B-A3B-8bit` falls through to a 32k default, an eight-fold
/// under-estimate that shows a full context bar and compacts far too early.
fn omlx_context_window(base_url: &str, api_key: &str, model: &str) -> Option<u64> {
    off_runtime(|| {
        fetch_models(base_url, api_key)?
            .iter()
            .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(model))
            .and_then(model_context_window)

    })
}

/// Prefer configured serving limits; architectural maxima are not deployment limits.
fn model_context_window(model: &serde_json::Value) -> Option<u64> {
    ["max_model_len", "context_window", "context_length", "max_context_length"]
        .iter().find_map(|key| model.get(key).and_then(|value| value.as_u64()
            .or_else(|| value.as_str().and_then(|s| s.parse().ok()))).filter(|value| *value > 0))
}

/// The `data` array from `/v1/models`, or `None` when it cannot be read.
fn fetch_models(base_url: &str, api_key: &str) -> Option<Vec<serde_json::Value>> {
    let url = format!("{}/models", base_url);
    let client = reqwest::blocking::Client::new();
    let resp = client
        .get(&url)
        .header("authorization", format!("Bearer {}", api_key))
        .timeout(std::time::Duration::from_secs(5))
        .send()
        .ok()
        .filter(|r| r.status().is_success())?;
    let json: serde_json::Value = resp.json().ok()?;
    json.get("data")?.as_array().cloned()
}

fn list_omlx_models_blocking(base_url: &str, api_key: &str) -> Vec<String> {
    let url = format!("{}/models", base_url);
    let client = reqwest::blocking::Client::new();
    let resp = match client
        .get(&url)
        .header("authorization", format!("Bearer {}", api_key))
        .timeout(std::time::Duration::from_secs(5))
        .send()
    {
        Ok(r) if r.status().is_success() => r,
        _ => return Vec::new(),
    };

    let json: serde_json::Value = match resp.json() {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };

    // OpenAI format: { "data": [ { "id": "model-name", ... }, ... ] }
    json.get("data")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Query oMLX /v1/models to find the first available (loaded) model.
fn detect_omlx_model(base_url: &str, api_key: &str) -> Option<String> {
    list_omlx_models(base_url, api_key).into_iter().next()
}

/// Interactive arrow-key model picker. Returns selected model or None if cancelled.
fn interactive_picker(models: &[String], current: &str, title: &str) -> Option<String> {
    use crossterm::event::{self, Event, KeyCode, KeyEvent};
    use crossterm::{cursor, execute, terminal};

    let initial = models.iter().position(|m| m == current).unwrap_or(0);
    let mut sel = initial;
    let count = models.len();
    if count == 0 { return None; }
    let rows = || count.min(terminal::size().map(|(_, h)| usize::from(h).saturating_sub(8)).unwrap_or(16).clamp(1, 20));
    let mut visible = rows();
    let mut total_lines = visible + 1; // header + visible rows

    if !keys::stdin_is_tty() {
        return None;
    }
    let _hold = crate::transcript::hold();
    keys::enter();

    let mut stderr = io::stderr();

    // Draw initial
    draw_picker(&mut stderr, models, sel, current, title, visible);

    let result = loop {
        if crate::transcript::redraw() {
            visible = rows();
            total_lines = visible + 1;
            draw_picker(&mut stderr, models, sel, current, title, visible);
        }
        if !event::poll(RESIZE_CHECK).unwrap_or(true) { continue; }
        if let Ok(Event::Key(KeyEvent { code, .. })) = event::read() {
            match code {
                KeyCode::Up | KeyCode::Char('k') => {
                    sel = if sel > 0 { sel - 1 } else { count - 1 };
                    let _ = execute!(stderr, cursor::MoveUp(total_lines as u16));
                    draw_picker(&mut stderr, models, sel, current, title, visible);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    sel = if sel < count - 1 { sel + 1 } else { 0 };
                    let _ = execute!(stderr, cursor::MoveUp(total_lines as u16));
                    draw_picker(&mut stderr, models, sel, current, title, visible);
                }
                KeyCode::Enter => break Some(models[sel].clone()),
                KeyCode::Esc | KeyCode::Char('q') => break None,
                _ => {}
            }
        }
    };

    keys::exit();

    // Clean up: move up and erase the picker
    for _ in 0..total_lines {
        let _ = execute!(
            stderr,
            cursor::MoveUp(1),
            terminal::Clear(terminal::ClearType::CurrentLine)
        );
    }
    let _ = stderr.flush();

    result
}

fn draw_picker(w: &mut impl io::Write, models: &[String], sel: usize, current: &str, title: &str, visible: usize) {
    let width = ui::term_width().saturating_sub(5);
    let title = ui::truncate(&format!("{} ({}/{}) · ↑↓ select, Enter confirm, Esc cancel", title, sel + 1, models.len()), width);
    let _ = write!(w, "\x1b[K  \x1b[36m{title}\x1b[0m\r\n");
    let start = sel.saturating_sub(visible.saturating_sub(1));
    for (i, model) in models.iter().enumerate().skip(start).take(visible) {
        let active = if model == current { " (active)" } else { "" };
        let flat = model.split_whitespace().collect::<Vec<_>>().join(" ");
        let label = ui::truncate(&flat, width.saturating_sub(active.len()));
        if i == sel {
            let _ = write!(w, "\x1b[K  \x1b[36;1m▸ {label}\x1b[0m{active}\r\n");
        } else {
            let _ = write!(w, "\x1b[K    {label}{active}\r\n");
        }
    }
    let _ = w.flush();
}


fn build_system_prompt(config: &Config, prompts: &crate::prompts::Prompts, model: &str, window: u64) -> String {
    let has_search = is_local_provider(config) && config::resolve_tool_tier(config) != "simple";
    let memory_manager = MemoryManager::new(&config.working_dir);
    let memory_content = memory_manager.build_context();
    let tier = config::resolve_tool_tier(config);

    let now = chrono::Local::now();

    let mut prompt = prompts.render(&config.persona, tier, model);
    prompt.push_str(&crate::memory::prompt(window, config.max_tokens));
    if config.todos && tier != "simple" {
        prompt.push_str("\n- TodoWrite: show the user a to-do list. For work with four or more steps, write the list first, then send it again each time a step is done. Not for questions or small tasks.\n");
    }
    if config.subagents > 0 && tier != "simple" {
        prompt.push_str("\n- Agent: hand a self-contained job to a helper with its own context, when it means reading a lot of which you need only the conclusion. It knows nothing of this conversation. Independent jobs go into the same answer as several Agent calls, so that they run at the same time. Do small tasks yourself.\n");
    }
    if matches!(tier, "medium" | "full") {
        prompt.push_str("\n# Background commands\nUse BackgroundStart for a long noninteractive command when independent work can continue. Keep its task ID and use BackgroundOutput to check progress and actual exit status before reporting success. Use BackgroundList to recover IDs and BackgroundStop to terminate work. When you need a result or the next event of a job before you can go on, use BackgroundWait instead of sleep or polling. These are shell jobs, not agents; they stop on CLI exit, session switch, or switching to simple tools. Foreground turn cancellation does not stop them.\n");
        if auto_background_bash_enabled() {
            prompt.push_str("Bash auto-background is enabled: commands run once, return normal results within 60 seconds, or hand off the same process with a task ID and partial output. Follow up with BackgroundOutput or BackgroundStop; never rerun merely because of handoff. Cancellation before handoff stops the command. Default total timeout is 1 hour; an explicit Bash timeout (capped at 600000ms) includes foreground and background time, and a shorter timeout is respected before handoff. BackgroundOutput exposes health including running status and time since output, with long_running flagged after 300 seconds. Silence alone does not prove a hang.\n");
        }
    }

    if has_search {
        prompt.push_str(
            " - WebSearch: search the web for current information (returns titles, URLs, snippets)\n",
        );
    }

    prompt.push_str(&format!(
        "\n# Environment\n\
         Date: {}\n\
         OS: {} {}\n\
         Shell: {}\n\
         Working directory: {}\n",
        now.format("%Y-%m-%d %H:%M"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::env::var("SHELL").unwrap_or_else(|_| "unknown".into()),
        config.working_dir.display(),
    ));

    if let Some(about) = crate::herdr::about(cersei_tools::sandbox::active().is_some()) { prompt.push_str(&about); }

    // Git info
    if let Ok(output) = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(&config.working_dir)
        .output()
    {
        if output.status.success() {
            let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
            prompt.push_str(&format!("Git branch: {branch}\n"));
        }
    }

    // Memory context
    if !memory_content.is_empty() {
        prompt.push_str(&format!("\n# Memory\n{memory_content}\n"));
    }

    // Project instructions, with legacy fallback.
    let instructions = config::project_file(&config.working_dir, "instructions.md");
    if let Ok(content) = std::fs::read_to_string(&instructions) {
        prompt.push_str(&format!("\n# Project Instructions\n{content}\n"));
    }

    prompt
}

/// Enabled by default; the environment may disable it for this process.
fn auto_background_setting_enabled(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), Some("0" | "false" | "off" | "no"))
}

fn auto_background_bash_enabled() -> bool {
    auto_background_setting_enabled(std::env::var("MYCLI_BASH_AUTO_BACKGROUND").ok().as_deref())
}

fn bash_tool(tier: &str, opt_in: bool) -> Box<dyn cersei_tools::Tool> {
    if opt_in && matches!(tier, "medium" | "full") {
        Box::new(crate::background::AutoBackgroundBash)
    } else {
        Box::new(cersei_tools::bash::BashTool)
    }
}

/// Build tools based on tier: simple, medium, or full.
fn build_tools(tier: &str, working_dir: &std::path::Path, skills: &crate::skills::Skills) -> Vec<Box<dyn cersei_tools::Tool>> {
    let mut tools: Vec<Box<dyn cersei_tools::Tool>> = Vec::new();

    // Simple: Read, Write, Bash — minimal surface for small models
    tools.push(Box::new(cersei_tools::file_read::FileReadTool));
    tools.push(Box::new(cersei_tools::file_write::FileWriteTool));
    tools.push(bash_tool(tier, auto_background_bash_enabled()));

    if tier == "simple" {
        return tools;
    }

    // Medium: + Edit, Glob, Grep — structured tools for mid-size models
    tools.push(Box::new(cersei_tools::file_edit::FileEditTool));
    tools.push(Box::new(cersei_tools::glob_tool::GlobTool));
    tools.push(Box::new(cersei_tools::grep_tool::GrepTool));

    if matches!(tier, "medium" | "full") {
        tools.extend(crate::background::tools());
    }

    if tier == "medium" {
        return tools;
    }

    // Full: + WebFetch, Skills — for capable cloud models. Live benchmark
    // tasks use self-contained briefings and exclude workflow skill loading.
    tools.push(Box::new(cersei_tools::web_fetch::WebFetchTool));
    if std::env::var_os("MYCLI_BENCH_DISABLE_SKILLS").as_deref() != Some(std::ffi::OsStr::new("1")) {
        tools.push(Box::new(
            cersei_tools::skill_tool::SkillTool::new()
                .with_project_root(working_dir)
                .with_registry(skills.registry.clone()),
        ));
    }

    tools
}

fn reasoning_server(config: &Config) -> crate::reasoning_cache::Server<'_> {
    crate::reasoning_cache::Server {
        base_url: &config.base_url,
        api_key: &config.api_key,
        ssh: config.omlx_ssh.as_deref(),
    }
}

/// Starting effort: an explicit `reasoning_effort` (profile, config, CLI or
/// this session's choice), else the model's preset from reasoning.toml.
fn apply_reasoning_preset(config: &mut Config, model: &str) {
    if config.reasoning_effort.is_none() && config.is_local() {
        if let Some(preset) = crate::reasoning_cache::preset(model) {
            if config.validate_reasoning(model, &preset).is_ok() {
                config.reasoning_effort = Some(preset);
            }
        }
    }
}

/// Steps a helper agent may take for one job.
const HELPER_STEPS: u32 = 20;

/// The simple tier. Its Bash never leaves a command running in the background.
fn helper_tools() -> Vec<Box<dyn cersei_tools::Tool>> {
    vec![Box::new(cersei_tools::file_read::FileReadTool), Box::new(cersei_tools::file_write::FileWriteTool), bash_tool("simple", false)]
}

/// Everything a helper is told besides its job. Short on purpose: it is read
/// again for every helper.
fn helper_prompt(config: &Config, field: &str) -> String {
    // Without the persona a helper would not know what kind of work this is.
    let field = match config.persona.as_str() {
        _ if field.is_empty() => String::new(),
        "redteam" => format!("\nField: {field}. The user is authorized to test the systems in the job."),
        _ => format!("\nField: {field}."),
    };
    format!("You are a helper working on one job for another agent. You see only this job, not the conversation. \
Do exactly what it asks, nothing else. Use Read, Write and Bash. Finish with a short report: what you found or changed, \
with file paths and line numbers. Say what you could not do.\n{field}\nOS: {}\nWorking directory: {}\n",
        std::env::consts::OS, config.working_dir.display())
}

/// What an agent and its helpers have in common: the model and how to run it.
#[derive(Clone)]
struct ModelSettings {
    model: String,
    max_tokens: u32,
    window: Option<u64>,
    temperature: Option<f32>,
    top_p: Option<f32>,
    min_p: Option<f32>,
    effort: Option<String>,
    thinking: Option<bool>,
    dir: PathBuf,
}

impl ModelSettings {
    fn new(config: &Config, model: &str, window: Option<u64>, effort: Option<&str>) -> Self {
        // Starting with thinking off means off at the model level too, where the
        // provider can do that — otherwise the model still pays to reason and the
        // output is merely discarded.
        let thinking = if is_local_provider(config) {
            config.thinking.or((!config.show_thinking).then_some(false))
        } else {
            None
        };
        // Qwen4-style models switch thinking through the effort and reject a
        // conflicting enable_thinking, so they get only the effort.
        let via_effort = config.thinking_via_effort(model);
        let effort = if via_effort && thinking == Some(false) { Some("off") } else { effort };
        Self {
            model: model.into(), max_tokens: config.max_tokens, window, temperature: config.temperature,
            top_p: config.top_p, min_p: config.min_p, effort: effort.map(Into::into),
            thinking: thinking.filter(|_| !via_effort), dir: config.working_dir.clone(),
        }
    }

    fn apply(&self, builder: cersei::AgentBuilder) -> cersei::AgentBuilder {
        let mut builder = builder.model(&self.model).max_tokens(self.max_tokens).auto_compact(true).working_dir(&self.dir);
        if let Some(value) = self.window { builder = builder.context_window(value); }
        if let Some(value) = self.temperature { builder = builder.temperature(value); }
        if let Some(value) = self.top_p { builder = builder.top_p(value); }
        if let Some(value) = self.min_p { builder = builder.min_p(value); }
        if let Some(value) = &self.effort { builder = builder.reasoning_effort(value); }
        if let Some(value) = self.thinking { builder = builder.thinking(value); }
        builder
    }
}

async fn build_agent(config: &mut Config, prompts: &crate::prompts::Prompts, skills: &crate::skills::Skills, cancel_token: CancellationToken) -> anyhow::Result<(Agent, String)> {
    let (provider, resolved_model) = build_provider(config)?;
    apply_reasoning_preset(config, &resolved_model);
    let config = &*config;
    let effort = config.reasoning_effort.as_deref().filter(|e| *e != "default");
    if let Some(effort) = effort {
        config.validate_reasoning(&resolved_model, effort)?;
    }

    // Context window, best source first: what the user configured, then what
    // the server states, then a guess from the model name inside the agent.
    // Only local servers are asked — a cloud `/v1/models` costs a round trip
    // and does not carry the figure anyway, which is what `context_window` in
    // the config is for.
    let is_local = is_local_provider(config);
    let api_key = if config.api_key.is_empty() { "mycli" } else { &config.api_key };
    let context_window = if config.context_window > 0 {
        Some(config.context_window)
    } else if is_local {
        omlx_context_window(&config.base_url, api_key, &resolved_model)
    } else {
        None
    };

    // Before tools and MCP servers exist: both are set up under the policy.
    crate::sandbox::apply(config)?;
    crate::audit::expect(&config.base_url);
    let system_prompt = build_system_prompt(config, prompts, &resolved_model, context_window.unwrap_or_else(|| cersei_agent::compact::context_window_for_model(&resolved_model)));
    let tier = config::resolve_tool_tier(config);
    let mut tools = build_tools(tier, &config.working_dir, skills);
    let mut report = Vec::new();
    let mcp_entries = config.mcp_entries();
    let mut mcp_configs = Vec::new();

    // Connect MCP servers and add their tools (full tier only)
    if tier == "full" && !mcp_entries.is_empty() {
        for entry in mcp_entries.iter().filter(|entry| entry.enabled) {
            if let Some(error) = entry.config_error() {
                eprintln!("  {RED}mcp {}: {error}{RESET}", entry.name);
                report.push((entry.name.clone(), Err(error)));
            } else {
                match entry.server_config() {
                    Ok(config) => mcp_configs.push(config),
                    Err(error) => {
                        eprintln!("  {RED}mcp {}: {error}{RESET}", entry.name);
                        report.push((entry.name.clone(), Err(error)));
                    }
                }
            }
        }

        match cersei_mcp::McpManager::connect(&mcp_configs).await {
            Ok(mgr) => {
                let mgr = Arc::new(mgr);
                let mcp_tools = mgr.tool_definitions().await;

                // Report each server by name. A server that failed to start
                // and one that started but exposed nothing both leave the
                // tool list empty, and they need different fixes.
                for (name, err) in mgr.failures() {
                    // The error already says it is about an MCP server.
                    let err = err.trim_start_matches("MCP error: ").to_string();
                    eprintln!("  {RED}mcp {name}: {err}{RESET}");
                    report.push((name.clone(), Err(err)));
                }
                for (name, names) in mgr.tool_names_by_server().await {
                    if names.is_empty() {
                        eprintln!(
                            "  {YELLOW}mcp {name}: started but exposed no tools{RESET}"
                        );
                    }
                    report.push((name, Ok(names)));
                }

                for tool_def in &mcp_tools {
                    tools.push(Box::new(McpToolBridge {
                        def: tool_def.clone(),
                        manager: Arc::clone(&mgr),
                    }));
                }
            }
            Err(e) => {
                eprintln!("  {RED}mcp: connection failed — {e}{RESET}");
                report.extend(mcp_configs.iter().map(|entry| (entry.name.clone(), Err(e.to_string()))));
            }
        }
    }

    if config.todos && tier != "simple" {
        tools.push(Box::new(cersei_tools::todo_write::TodoWriteTool));
    }

    // Search comes from the server's own endpoint, so it is only available on
    // a local one — and it is offered below the full tier, since the small
    // local models are exactly the ones that cannot answer from memory.
    if is_local && config.web_search && tier != "simple" {
        tools.push(Box::new(crate::web_search::OmlxWebSearch::new(
            &config.base_url,
            api_key,
        )));
    }

    let provider: Arc<dyn cersei_provider::Provider> = Arc::new(provider);
    let settings = ModelSettings::new(config, &resolved_model, context_window, effort);
    if config.subagents > 0 && tier != "simple" {
        let (provider, settings, prompt) = (provider.clone(), settings.clone(), helper_prompt(config, &prompts.description(&config.persona)));
        tools.push(Box::new(cersei_agent::agent_tool::AgentTool::new(HELPER_STEPS, config.subagents.min(8) as usize, move || {
            settings.apply(Agent::builder()).shared_provider(provider.clone())
                .tools(helper_tools()).system_prompt(prompt.clone())
        })));
    }

    let mut builder = settings.apply(Agent::builder())
        .shared_provider(provider)
        .tools(tools)
        .system_prompt(system_prompt)
        .max_turns(config.max_turns)
        .enable_broadcast(256)
        .cancel_token(cancel_token);

    if config.auto_approve {
        builder = builder.permission_policy(AutoApprove);
    } else {
        builder = builder.permission_policy(InteractivePermissions::new());
    }

    if config.cost_limit > 0.0 {
        builder = builder.hook(CostGuardHook {
            max_usd: config.cost_limit,
        });
    }

    // Pass MCP configs to builder (for ToolContext access)
    for cfg in mcp_configs {
        builder = builder.mcp_server(cfg);
    }

    let agent = builder.build()?;
    set_mcp_report(report);
    Ok((agent, resolved_model))
}

/// Wraps an MCP tool as a cersei Tool, delegating execute to McpManager.
struct McpToolBridge {
    def: cersei_types::ToolDefinition,
    manager: Arc<cersei_mcp::McpManager>,
}

#[async_trait::async_trait]
impl cersei_tools::Tool for McpToolBridge {
    fn name(&self) -> &str {
        &self.def.name
    }

    fn description(&self) -> &str {
        &self.def.description
    }

    fn input_schema(&self) -> serde_json::Value {
        self.def.input_schema.clone()
    }

    fn permission_level(&self) -> cersei_tools::PermissionLevel {
        cersei_tools::PermissionLevel::Execute
    }

    fn category(&self) -> cersei_tools::ToolCategory {
        cersei_tools::ToolCategory::Custom
    }

    async fn execute(
        &self,
        input: serde_json::Value,
        _ctx: &cersei_tools::ToolContext,
    ) -> cersei_tools::ToolResult {
        match self.manager.call_tool(&self.def.name, Some(input)).await {
            Ok(result) => cersei_tools::ToolResult::success(result),
            Err(e) => cersei_tools::ToolResult::error(format!("MCP error: {}", e)),
        }
    }
}

/// Hook that blocks further tool use when cumulative cost exceeds a limit.
struct CostGuardHook {
    max_usd: f64,
}

#[async_trait::async_trait]
impl cersei_hooks::Hook for CostGuardHook {
    fn events(&self) -> &[cersei_hooks::HookEvent] {
        &[cersei_hooks::HookEvent::PreToolUse]
    }

    fn name(&self) -> &str {
        "cost-guard"
    }

    async fn on_event(&self, ctx: &cersei_hooks::HookContext) -> cersei_hooks::HookAction {
        if ctx.cumulative_cost_usd() >= self.max_usd {
            cersei_hooks::HookAction::Block(format!(
                "Cost limit reached (${:.2} >= ${:.2}). Use /exit or increase cost_limit in config.",
                ctx.cumulative_cost_usd(),
                self.max_usd
            ))
        } else {
            cersei_hooks::HookAction::Continue
        }
    }
}

// ─── Event loop ─────────────────────────────────────────────────────────────

/// Tokens for the answer to `/btw`, reasoning included where it cannot be off.
const ASIDE_TOKENS: u32 = 4096;

type Asides = futures::stream::FuturesUnordered<futures::future::BoxFuture<'static, (usize, String, Result<String, String>)>>;

/// Ask `/btw` questions beside the conversation.
fn ask_aside(agent: &Agent, renderer: &mut Renderer, asides: &Asides, id: usize, question: String, reasoning: &Reasoning) {
    renderer.aside(id, question.clone(), None);
    let answer = agent.side_question(&question, ASIDE_TOKENS.min(agent.context_window() as u32 / 4), reasoning.clone());
    asides.push(Box::pin(async move {
        let answer = match answer.await {
            Ok(text) if text.trim().is_empty() => Err("The model gave no answer.".into()),
            Ok(text) => Ok(crate::output_view::safe_text(&text)),
            Err(error) => Err(error.to_string()),
        };
        (id, question, answer)
    }));
}

/// Effort and thinking switch of a side request.
type Reasoning = (Option<String>, Option<bool>);

/// As little reasoning as the model allows: a side request should be quick.
fn quick_reasoning(config: &Config, model: &str) -> Reasoning {
    let via_effort = config.thinking_via_effort(model);
    (via_effort.then(|| "off".into()), (!via_effort && is_local_provider(config)).then_some(false))
}

/// `/btw` while nothing else runs.
async fn answer_aside(agent: &Agent, question: String, renderer: &mut Renderer, cancel: &CancellationToken, quick: &Reasoning) {
    crate::herdr::working();
    let _live = crate::transcript::work();
    let _keys = keys::KeyWatcher::start(cancel.clone());
    let mut asides = Asides::new();
    ask_aside(agent, renderer, &asides, 0, question, quick);
    tokio::select! {
        biased;
        _ = cancel.cancelled() => renderer.stopped(),
        Some((id, question, answer)) = asides.next() => renderer.aside(id, question, Some(answer)),
    }
}

/// `/skill skill-importer`. `confirm` asks the user; None when nobody can be asked.
async fn import_skill(agent: &Agent, model: &str, config: &Config, skills: &mut crate::skills::Skills, args: &str, renderer: &mut Renderer,
    cancel: &CancellationToken, confirm: Option<&mut dyn FnMut() -> bool>) -> anyhow::Result<()> {
    use crate::skill_import::{Cache, Import, Options, NAME};
    let options = Options::parse(args)?;
    let folder = config::global_config_dir();
    let servers = config.active_mcp();
    let mut import = Import::read(&options, &config.working_dir, &folder.join("skills"),
        MCP_REPORT.lock().iter().flat_map(|(_, tools)| tools.iter().flatten().cloned()).collect())?;
    if options.check_only() { eprintln!("{}", import.findings(&servers)); return Ok(()); }
    import.may_install(options.force())?;
    // Internal skills win, so the new one could never be started.
    let taken = skills.registry.read().skills.iter().any(|skill| skill.bundled && std::iter::once(&skill.name).chain(&skill.aliases).any(|name| name.eq_ignore_ascii_case(import.name())));
    anyhow::ensure!(!taken, "mycli has an internal skill named {}. Choose another name with --name.", import.name());
    let instructions = skills.registry.read().load(NAME, true).map_err(anyhow::Error::msg)?.content;
    renderer.notice(&format!("{} → {} · {} passages for {model}. Esc stops; what is done is kept.", import.name(), import.target().display(), import.open()));
    {
        crate::herdr::working();
        let _live = crate::transcript::work();
        let _keys = keys::KeyWatcher::start(cancel.clone());
        let mut cache = Cache::open(folder.join(".skill-import").join(format!("{}.json", import.name())), model);
        let ask = |system: String, question: String| {
            let answer = agent.ask(&system, &question);
            async move { answer.await.map_err(anyhow::Error::from) }
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => { renderer.stopped(); anyhow::bail!("Import stopped, nothing installed. The same command goes on where it was."); }
            done = import.translate(&instructions, options.verify(), &mut cache, ask, |line| renderer.notice(&line)) => done?,
        }
    }
    eprintln!("\n{}\n{}", import.diff(), import.summary(&servers));
    let yes = options.yes || {
        let _blocked = crate::herdr::blocked("The import is ready: install it?");
        confirm.is_some_and(|confirm| confirm())
    };
    if !yes {
        renderer.notice("Not installed. The answers are kept: the same command shows this again at once; --yes installs without asking.");
        return Ok(());
    }
    let backup = import.install(options.force(), model, &servers)?;
    skills.reload(config)?;
    // The folder may be new, and the sandbox shows only what was there before.
    crate::sandbox::apply(config)?;
    let found = skills.registry.read().skills.iter().find(|skill| skill.name.eq_ignore_ascii_case(import.name())).and_then(|skill| skill.path.clone());
    let there = found.is_some_and(|path| std::path::Path::new(&path).parent() == import.target().canonicalize().ok().as_deref());
    renderer.notice(&format!("Installed {}. Details: IMPORT.md in that folder. {}", import.target().display(), if there { format!("Start it with /skill {}", import.name()) }
        else { "It is not offered yet: add its folder to skill_paths, or another skill has the same name (/skill paths).".into() }));
    if let Some(backup) = backup { renderer.notice(&format!("The one before is in {}", backup.display())); }
    Ok(())
}

/// All text of a conversation: what was written, what commands were given, and
/// what came back.
fn everything_said(messages: &[cersei_types::Message]) -> String {
    use cersei_types::{ContentBlock, ToolResultContent};
    fn strings(value: &serde_json::Value, out: &mut String) {
        match value {
            serde_json::Value::String(text) => { out.push_str(text); out.push('\n'); }
            serde_json::Value::Array(values) => values.iter().for_each(|value| strings(value, out)),
            // With the name: `password` is what tells what the value is.
            serde_json::Value::Object(fields) => for (name, value) in fields {
                out.push_str(&format!("{name}: "));
                strings(value, out);
            },
            _ => {}
        }
    }
    fn block(content: ContentBlock, out: &mut String) {
        match content {
            ContentBlock::Text { text } | ContentBlock::ToolResult { content: ToolResultContent::Text(text), .. } => { out.push_str(&text); out.push('\n'); }
            ContentBlock::ToolResult { content: ToolResultContent::Blocks(blocks), .. } => blocks.into_iter().for_each(|content| block(content, out)),
            ContentBlock::ToolUse { input, .. } => strings(&input, out),
            _ => {}
        }
    }
    let mut out = String::new();
    for message in messages { for content in message.content_blocks() { block(content, &mut out); } }
    out
}

/// `/skill add <folder>`: check it, show it, ask, install it.
///
/// `said` is the conversation: no secret of it may be in the skill.
fn add_skill(config: &Config, skills: &mut crate::skills::Skills, args: &str, said: &str, renderer: &mut Renderer, confirm: Option<&mut dyn FnMut() -> bool>) -> anyhow::Result<()> {
    const USAGE: &str = "Usage: /skill add <folder> [--check] [--force] [--yes]";
    let (options, folders): (Vec<_>, Vec<_>) = crate::skill_import::words(args).into_iter().partition(|word| word.starts_with("--"));
    if let Some(other) = options.iter().find(|o| !["--check", "--force", "--yes"].contains(&o.as_str())) { anyhow::bail!("Unknown option {other}. {USAGE}"); }
    let [folder] = &folders[..] else { anyhow::bail!(USAGE) };
    let has = |name: &str| options.iter().any(|option| option == name);
    let folder = match folder.strip_prefix("~/") { Some(rest) => dirs::home_dir().unwrap_or_default().join(rest), None => config.working_dir.join(folder) };
    let mut skill = crate::skill_check::Skill::read(&folder)?;
    skill.compare(said);
    if has("--check") { eprintln!("{}", skill.findings_text()); return Ok(()); }
    anyhow::ensure!(skill.usable, "{}\nNot installed: mycli could not load it.", skill.findings_text());
    let internal = skills.registry.read().skills.iter().any(|other| other.bundled && std::iter::once(&other.name).chain(&other.aliases).any(|name| name.eq_ignore_ascii_case(&skill.name)));
    anyhow::ensure!(!internal, "mycli has an internal skill named {}. Give this one another name.", skill.name);
    let target = config::global_config_dir().join("skills").join(&skill.name);
    crate::skill_import::may_place(&folder, &target, has("--force"))?;
    eprintln!("\n{}{}", skill.preview(&target), skill.findings_text());
    let errors = skill.errors().count();
    if has("--yes") { anyhow::ensure!(errors == 0, "Not installed: --yes installs only a skill without errors."); }
    else if !confirm.is_some_and(|confirm| confirm()) { renderer.notice("Not installed. In a single command, --yes installs a skill without errors."); return Ok(()); }
    let backup = skill.install(&target, has("--force"))?;
    skills.reload(config)?;
    // The folder may be new, and the sandbox shows only what was there before.
    if cersei_tools::sandbox::active().is_some() { crate::sandbox::apply(config)?; }
    renderer.notice(&format!("Installed {}. Start it with /skill {}", target.display(), skill.name));
    if let Some(backup) = backup { renderer.notice(&format!("The one before is in {}", backup.display())); }
    for missing in skills.missing(&skill.name, config) { renderer.notice(&format!("{YELLOW}{} needs {missing}{RESET}", skill.name)); }
    Ok(())
}

/// Run one turn. True when the model finished it, false after an interruption
/// or an error, which has been shown.
async fn run_prompt(
    agent: &Agent,
    prompt: &str,
    renderer: &mut Renderer,
    quick: &Reasoning,
    cancel: &CancellationToken,
) -> anyhow::Result<bool> {
    crate::herdr::working();
    let (questions, mut asked) = tokio::sync::mpsc::unbounded_channel();
    // Dropped after the keyboard is released, so no key is lost in between.
    let _open = crate::steer::open(agent.inbox(), questions);
    // Watch the keyboard for the duration of the turn so Esc can cancel it.
    // Dropped on every exit path, restoring the terminal.
    let _live = crate::transcript::work();
    let _keys = keys::KeyWatcher::start(cancel.clone());

    let mut stream = agent.run_stream(prompt);

    // Throughput. A turn splits cleanly in two: the request goes out and
    // nothing comes back until the prompt has been processed, so the wait for
    // the first token is prefill and everything after it is generation. Tool
    // execution happens after `TurnComplete`, so it never lands in either
    // window. The token accounting is in `status::record_turn`.
    status::begin_prompt();
    let mut request_at: Option<Instant> = None;
    let mut first_token_at: Option<Instant> = None;
    let mut asides = Asides::new();
    let mut aside_id = 0;
    let mut finished = false;

    loop {
        let event = tokio::select! {
            biased;
            _ = cancel.cancelled(), if finished => { renderer.stopped(); break; }
            Some(question) = asked.recv() => {
                aside_id += 1;
                ask_aside(agent, renderer, &asides, aside_id, question, quick);
                continue;
            }
            Some((id, question, answer)) = asides.next() => {
                renderer.aside(id, question, Some(answer));
                if finished && asides.is_empty() { break; }
                continue;
            }
            event = stream.next(), if !finished => match event { Some(event) => event, None => break },
        };
        match event {
            AgentEvent::Steered(text) => renderer.steered(&text),
            AgentEvent::ModelRequestStart { .. } => {
                request_at = Some(Instant::now());
                first_token_at = None;
            }
            AgentEvent::TextDelta(text) => {
                first_token_at.get_or_insert_with(Instant::now);
                renderer.push_text(&text);
            }
            AgentEvent::ThinkingDelta(text) => {
                first_token_at.get_or_insert_with(Instant::now);
                renderer.push_thinking(&text);
            }
            AgentEvent::TurnComplete { usage, .. } => {
                let timing = match (request_at, first_token_at) {
                    (Some(sent), Some(first)) => {
                        Some((first.saturating_duration_since(sent), first.elapsed()))
                    }
                    _ => None,
                };
                status::record_turn(&usage, timing);
                if usage.input_tokens == 0 { status::update_context_estimate(agent.context_estimate()); }
                request_at = None;
            }
            // Compaction rewrites the conversation and costs a model call, so
            // it is announced rather than done silently.
            AgentEvent::CompactStart { messages_before, .. } => {
                renderer.notice(&format!("context budget reached — compacting {messages_before} messages"));
            }
            AgentEvent::Status(message) => renderer.notice(&message),
            AgentEvent::CompactEnd { messages_after, tokens_freed } => {
                status::after_compaction(agent.context_estimate());
                renderer.notice(&format!(
                    "compacted to {messages_after} messages (~{tokens_freed} tokens freed)"
                ));
            }
            AgentEvent::ToolInputStart { id, name } => renderer.tool_input_start(&id, &name),
            AgentEvent::ToolInputDelta { id, partial_json } => renderer.tool_input(&id, &partial_json),
            AgentEvent::HelperStep { id, step, name, input } => renderer.helper_step(&id, step, &name, &input),
            AgentEvent::ToolStart { id, name, input } => renderer.tool_start(&id, &name, &input),
            AgentEvent::ToolEnd {
                id,
                name,
                result,
                metadata,
                is_error,
                duration,
                ..
            } => {
                crate::output_view::record(&name, &result, metadata.as_ref(), is_error, duration);
                renderer.tool_end(&id, &name, &result, metadata.as_ref(), is_error, duration);
            },
            AgentEvent::Error(msg) => {
                // An interrupted turn surfaces as an error from the runner;
                // the user already saw the interrupt notice, so don't shout.
                if msg == "Cancelled" {
                    renderer.stopped();
                } else {
                    renderer.stopped();
                    renderer.error(&msg);
                }
                break;
            }
            AgentEvent::Complete(_) => {
                renderer.complete();
                finished = true;
                // Questions that are still open get their answer.
                if asides.is_empty() { break; }
            }
            _ => {}
        }
    }
    asked.close();
    while let Ok(question) = asked.try_recv() { crate::steer::keep_question(&question); }
    // A question that was open when the turn was cancelled gives the keyboard back.
    while PERMISSION_ACTIVE.load(Ordering::SeqCst) { tokio::time::sleep(std::time::Duration::from_millis(5)).await; }

    Ok(finished)
}

// ─── Slash commands ─────────────────────────────────────────────────────────

/// Fetch and display account balances for cloud providers that support it.
/// OpenAI exposes no credit-balance endpoint at all — not to ordinary keys, and
/// not to admin keys either (every `/v1/organization/*credit*` path 404s, and the
/// legacy `/dashboard/billing/*` routes answer only to a browser session key).
/// Remaining credit therefore cannot be fetched; it can only be derived from a
/// top-up figure the user records themselves. So:
///
///   * with `credits` + `credits_since` set — show remaining = credits − spend
///   * otherwise                            — show calendar month-to-date spend
///
/// Both go through the Costs API, which needs an admin key with `api.usage.read`.
fn show_openai_spend(client: &reqwest::blocking::Client, resolved: &crate::config::ResolvedCloud) {
    const LABEL: &str = "  \x1b[36mOpenAI\x1b[0m";

    if resolved.admin_key.is_empty() {
        eprintln!(
            "{LABEL}  {DIM}needs an admin key — set admin_key in [cloud.openai] \
or OPENAI_ADMIN_KEY\x1b[0m"
        );
        return;
    }

    // Window start: the top-up date when tracking credits, else the 1st of the
    // current month. Note this is a real calendar boundary, not now-minus-N-days.
    let (start_time, since_label) = match parse_since(&resolved.credits_since) {
        Some(ts) if resolved.credits.is_some() => (ts, resolved.credits_since.clone()),
        _ => {
            let first = chrono::Utc::now()
                .date_naive()
                .with_day(1)
                .unwrap_or_else(|| chrono::Utc::now().date_naive());
            (
                first.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc().timestamp(),
                first.format("%Y-%m-%d").to_string(),
            )
        }
    };

    let url = format!(
        "https://api.openai.com/v1/organization/costs?start_time={start_time}&limit=180"
    );
    let resp = match client
        .get(&url)
        .header("authorization", format!("Bearer {}", resolved.admin_key))
        .timeout(std::time::Duration::from_secs(8))
        .send()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{LABEL}  \x1b[33m{e}\x1b[0m");
            return;
        }
    };

    match resp.status().as_u16() {
        200 => {}
        401 | 403 => {
            eprintln!("{LABEL}  \x1b[33madmin key lacks the api.usage.read scope\x1b[0m");
            return;
        }
        code => {
            eprintln!("{LABEL}  \x1b[33mHTTP {code}\x1b[0m");
            return;
        }
    }

    let json: serde_json::Value = match resp.json() {
        Ok(j) => j,
        Err(e) => {
            eprintln!("{LABEL}  \x1b[33m{e}\x1b[0m");
            return;
        }
    };

    // Buckets → results → amount.value, summed across the window.
    let buckets = json["data"].as_array();
    let spend: f64 = buckets
        .map(|bs| {
            bs.iter()
                .filter_map(|b| b["results"].as_array())
                .flatten()
                .filter_map(|r| r["amount"]["value"].as_f64())
                .sum()
        })
        .unwrap_or(0.0);
    let currency = buckets
        .and_then(|bs| bs.iter().find_map(|b| b["results"].as_array()))
        .and_then(|r| r.first())
        .and_then(|r| r["amount"]["currency"].as_str())
        .unwrap_or("usd")
        .to_uppercase();
    let sym = if currency == "USD" { "$" } else { "" };

    // The API pages; a truncated window would silently understate spend.
    let truncated = json["has_more"].as_bool().unwrap_or(false);
    let note = if truncated { "  \x1b[33m(partial — more pages)\x1b[0m" } else { "" };

    match resolved.credits {
        Some(credits) => {
            let left = credits - spend;
            let colour = if left <= 0.0 {
                "\x1b[31m"
            } else if left < credits * 0.15 {
                "\x1b[33m"
            } else {
                "\x1b[32m"
            };
            eprintln!(
                "{LABEL}  {colour}{sym}{left:.2}\x1b[0m left  \
(spent {sym}{spend:.2} of {sym}{credits:.2} since {since_label}){note}"
            );
        }
        None => {
            eprintln!(
                "{LABEL}  {sym}{spend:.2} {currency} spent since {since_label}  \
{DIM}(no balance API — set credits/credits_since for remaining)\x1b[0m{note}"
            );
        }
    }
}

/// Parse a `YYYY-MM-DD` top-up date into a UTC Unix timestamp.
fn parse_since(s: &str) -> Option<i64> {
    let d = chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()?;
    Some(d.and_hms_opt(0, 0, 0)?.and_utc().timestamp())
}

fn show_cloud_balances(config: &Config) {
    off_runtime(|| show_cloud_balances_blocking(config))
}

fn show_cloud_balances_blocking(config: &Config) {
    let client = reqwest::blocking::Client::new();
    let clouds = config.available_clouds();
    let mut found_any = false;
    let mut queried: HashSet<String> = HashSet::new();

    for name in &clouds {
        let resolved = match config.resolve_cloud(name) {
            Some(r) if !r.api_key.is_empty() => r,
            _ => continue,
        };

        match name.as_str() {
            "kimi" | "moonshot" | "kimi-think" if queried.insert("kimi".into()) => {
                found_any = true;
                let url = format!(
                    "{}/users/me/balance",
                    resolved.base_url.trim_end_matches('/')
                );
                match client
                    .get(&url)
                    .header("authorization", format!("Bearer {}", resolved.api_key))
                    .timeout(std::time::Duration::from_secs(5))
                    .send()
                {
                    Ok(resp) if resp.status().is_success() => {
                        if let Ok(json) = resp.json::<serde_json::Value>() {
                            if let Some(d) = json.get("data") {
                                let avail = d["available_balance"].as_f64().unwrap_or(0.0);
                                let cash = d["cash_balance"].as_f64().unwrap_or(0.0);
                                let voucher = d["voucher_balance"].as_f64().unwrap_or(0.0);
                                eprintln!(
                                    "  \x1b[36mKimi (Moonshot)\x1b[0m  ${:.2}  (cash: ${:.2}, credits: ${:.2})",
                                    avail, cash, voucher
                                );
                            }
                        }
                    }
                    Ok(resp) => {
                        eprintln!("  \x1b[36mKimi (Moonshot)\x1b[0m  \x1b[33mHTTP {}\x1b[0m", resp.status());
                    }
                    Err(e) => {
                        eprintln!("  \x1b[36mKimi (Moonshot)\x1b[0m  \x1b[33m{}\x1b[0m", e);
                    }
                }
            }
            "deepseek" | "deepseek-think" if queried.insert("deepseek".into()) => {
                found_any = true;
                // DeepSeek balance endpoint is /user/balance (not under /v1)
                let base = resolved
                    .base_url
                    .trim_end_matches('/')
                    .trim_end_matches("/v1");
                let url = format!("{}/user/balance", base);
                match client
                    .get(&url)
                    .header("authorization", format!("Bearer {}", resolved.api_key))
                    .timeout(std::time::Duration::from_secs(5))
                    .send()
                {
                    Ok(resp) if resp.status().is_success() => {
                        if let Ok(json) = resp.json::<serde_json::Value>() {
                            if let Some(infos) = json["balance_infos"].as_array() {
                                for info in infos {
                                    let currency = info["currency"].as_str().unwrap_or("?");
                                    let total = info["total_balance"]
                                        .as_str()
                                        .and_then(|s| s.parse::<f64>().ok())
                                        .unwrap_or(0.0);
                                    let granted = info["granted_balance"]
                                        .as_str()
                                        .and_then(|s| s.parse::<f64>().ok())
                                        .unwrap_or(0.0);
                                    let topped = info["topped_up_balance"]
                                        .as_str()
                                        .and_then(|s| s.parse::<f64>().ok())
                                        .unwrap_or(0.0);
                                    let sym = if currency == "CNY" { "¥" } else { "$" };
                                    eprintln!(
                                        "  \x1b[36mDeepSeek ({currency})\x1b[0m  {sym}{total:.2}  (topped-up: {sym}{topped:.2}, granted: {sym}{granted:.2})"
                                    );
                                }
                            }
                        }
                    }
                    Ok(resp) => {
                        eprintln!("  \x1b[36mDeepSeek\x1b[0m  \x1b[33mHTTP {}\x1b[0m", resp.status());
                    }
                    Err(e) => {
                        eprintln!("  \x1b[36mDeepSeek\x1b[0m  \x1b[33m{}\x1b[0m", e);
                    }
                }
            }
            "openai" if queried.insert("openai".into()) => {
                found_any = true;
                show_openai_spend(&client, &resolved);
            }
            _ => {} // No balance API for Gemini, etc.
        }
    }

    if !found_any {
        eprintln!("  {DIM}No cloud providers with balance API found.");
        eprintln!("  Supported: kimi/moonshot, deepseek, openai. Set API keys to enable.\x1b[0m");
    }
}

enum CommandResult {
    Continue,
    Exit,
    SwitchModel(String),
    SwitchCloud(String),
    SwitchLocal(String),
    SwitchTier(String),
    SwitchPersona(String),
    ReloadPrompts,
    Compact(String),
    Memory(String),
    Remember(String),
    Thinking(String),
    Reasoning(String),
    LaunchBenchmark(Vec<String>),
    Settings,
    Set(String),
}

fn benchmark_script() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("MYCLI_BENCH") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("bench/bench.py"));
            if let Some(prefix) = parent.parent() {
                candidates.push(prefix.join("share/mycli/bench/bench.py"));
            }
        }
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bench/bench.py"),
    );
    candidates.into_iter().find(|path| path.is_file())
}

fn launch_benchmark(args: &[String], renderer: &mut Renderer) {
    let Some(script) = benchmark_script() else {
        renderer.error("Benchmark tool not found. Set MYCLI_BENCH to bench/bench.py.");
        return;
    };
    let python = std::env::var("BENCH_PYTHON").unwrap_or_else(|_| "python3".into());
    let _hold = crate::transcript::hold();
    status::teardown();
    let result = Command::new(&python).arg(&script).args(args).status();
    status::setup();
    match result {
        Ok(status) if status.success() => {}
        Ok(status) => renderer.error(&format!("benchmark exited with {status}")),
        Err(error) => renderer.error(&format!("could not start {python}: {error}")),
    }
}

fn handle_command(cmd: &str, args: &str, config: &Config, current_model: &str, prompts: &crate::prompts::Prompts) -> CommandResult {
    match cmd {
        "help" | "h" => {
            let width = ui::text_width();
            if args.trim().is_empty() {
                eprint!("{}", crate::help::overview(width));
            } else if let Some(command) = crate::help::find(args) {
                let mut extra = Vec::new();
                if command.name == "reasoning" {
                    let levels = config.reasoning_choices(current_model);
                    extra.push(if levels.is_empty() {
                        format!("{current_model}: no reasoning levels known")
                    } else {
                        format!("Levels for {current_model}: {}", levels.join(", "))
                    });
                    if let Some(preset) = config.is_local().then(|| crate::reasoning_cache::preset(current_model)).flatten() {
                        extra.push(format!("Preset: {preset}"));
                    }
                }
                eprint!("{}", crate::help::detail(command, width, &extra));
            } else {
                eprintln!("  {DIM}Unknown command '{}'. Type /help for the list.{RESET}", args.trim());
            }
            CommandResult::Continue
        }
        "model" | "models" => {
            if args.is_empty() {
                // /model always uses the default local endpoint and its key.
                let fresh = config::load_for_dir(&config.working_dir);
                let base = &fresh.base_url;
                let api_key = if fresh.api_key.is_empty() { "mycli" } else { &fresh.api_key };
                let models = list_omlx_models(base, api_key);
                if models.is_empty() {
                    eprintln!("  {DIM}Could not fetch oMLX model list from {base}\x1b[0m");
                    return CommandResult::Continue;
                }

                match interactive_picker(&models, current_model, "Select model") {
                    Some(selected) if selected != current_model || config.provider != "omlx" => {
                        CommandResult::SwitchModel(selected)
                    }
                    _ => {
                        eprintln!("  {DIM}Cancelled\x1b[0m");
                        CommandResult::Continue
                    }
                }
            } else {
                CommandResult::SwitchModel(args.trim().to_string())
            }
        }
        "cloud" => {
            if args.is_empty() {
                // Interactive cloud picker
                let clouds = config.available_clouds();
                if clouds.is_empty() {
                    eprintln!("  {DIM}No cloud profiles. Add [cloud.<name>] to ~/.config/mycli/config.toml\x1b[0m");
                    return CommandResult::Continue;
                }
                let current_cloud = if config.provider != "omlx" { &config.provider } else { "" };
                match interactive_picker(&clouds, current_cloud, "Select cloud") {
                    Some(selected) => CommandResult::SwitchCloud(selected),
                    None => {
                        eprintln!("  {DIM}Cancelled\x1b[0m");
                        CommandResult::Continue
                    }
                }
            } else {
                CommandResult::SwitchCloud(args.trim().to_string())
            }
        }
        "local" => {
            if args.is_empty() {
                let fresh = config::load_for_dir(&config.working_dir);
                let names: Vec<String> = fresh.local.keys().cloned().collect();
                if names.is_empty() {
                    eprintln!("  No local profiles. Add [local.<name>] to ~/.config/mycli/config.toml");
                    return CommandResult::Continue;
                }
                let current = config.provider.strip_prefix("local:").unwrap_or("");
                match interactive_picker(&names, current, "Select local") {
                    Some(name) => CommandResult::SwitchLocal(name),
                    None => CommandResult::Continue,
                }
            } else {
                CommandResult::SwitchLocal(args.trim().to_string())
            }
        }
        "bench" => {
            let forwarded = args.split_whitespace().map(String::from).collect();
            CommandResult::LaunchBenchmark(forwarded)
        }
        "grade" => {
            let forwarded = if args.is_empty() {
                vec!["grade-menu".into()]
            } else {
                vec!["grade".into(), "--provider".into(), args.trim().into()]
            };
            CommandResult::LaunchBenchmark(forwarded)
        }
        "tools" => {
            if args.is_empty() {
                let tiers: Vec<String> = vec!["simple", "medium", "full"]
                    .into_iter()
                    .map(String::from)
                    .collect();
                let current_tier = config::resolve_tool_tier(config);
                match interactive_picker(&tiers, current_tier, "Select tool tier") {
                    Some(selected) if selected != current_tier => {
                        CommandResult::SwitchTier(selected)
                    }
                    _ => {
                        eprintln!("  {DIM}Cancelled\x1b[0m");
                        CommandResult::Continue
                    }
                }
            } else {
                let tier = args.trim();
                match tier {
                    "simple" | "medium" | "full" => {
                        CommandResult::SwitchTier(tier.to_string())
                    }
                    _ => {
                        eprintln!("  {DIM}Unknown tier '{tier}'. Use simple, medium, or full.\x1b[0m");
                        CommandResult::Continue
                    }
                }
            }
        }
        "mcp" => {
            let verbose = match args.trim() {
                "" => false,
                "verbose" => true,
                _ => {
                    eprintln!("  {DIM}Usage: /mcp [verbose]{RESET}");
                    return CommandResult::Continue;
                }
            };
            let entries = config.mcp_entries();
            if entries.is_empty() {
                eprintln!("  {DIM}No MCP servers configured. Add [mcp_servers.<name>] to ~/.config/mycli/config.toml{RESET}");
                return CommandResult::Continue;
            }

            let tier = config::resolve_tool_tier(config);
            eprintln!("{ACCENT}MCP servers:{RESET}");
            let report = MCP_REPORT.lock().clone();
            for entry in &entries {
                let status = report.iter().find(|(name, _)| name == &entry.name);
                let status = match status {
                    _ if !entry.enabled => format!("{DIM}disabled in config{RESET}"),
                    Some((_, Ok(names))) if names.is_empty() => format!("{YELLOW}started, no tools{RESET}"),
                    Some((_, Ok(names))) => format!("{GREEN}{} tools{RESET}", names.len()),
                    Some((_, Err(e))) => format!("{RED}{e}{RESET}"),
                    None if entry.config_error().is_some() => format!("{RED}{}{RESET}", entry.config_error().unwrap()),
                    None if tier == "full" => format!("{DIM}not connected{RESET}"),
                    // Servers are only started on the full tier, so on a lower
                    // one there is nothing to report and nothing is wrong.
                    None => format!("{DIM}not loaded — tool tier is '{tier}'{RESET}"),
                };
                if verbose {
                    eprintln!("  mcp {}: {status}", entry.name);
                    if let Some((_, Ok(names))) = report.iter().find(|(name, _)| name == &entry.name) {
                        if !names.is_empty() {
                            eprintln!("\n  {}", names.join(", "));
                        }
                    }
                    eprintln!();
                } else {
                    eprintln!("  {} {DIM}— {} {}{RESET}", entry.name, entry.command, entry.args.join(" "));
                    eprintln!("    {status}");
                }
            }
            if tier != "full" {
                eprintln!("  {DIM}MCP servers start on the full tool tier: /tools full{RESET}");
            } else {
                eprintln!("  {DIM}Servers start when the agent is built; /tools or /cloud reloads them.{RESET}");
            }
            CommandResult::Continue
        }
        "usage" | "balance" => {
            eprintln!("\x1b[36mCloud Provider Balances:\x1b[0m");
            show_cloud_balances(config);
            CommandResult::Continue
        }
        "memory" => CommandResult::Memory(args.trim().to_string()),
        "remember" => CommandResult::Remember(args.trim().to_string()),
        "compact" => CommandResult::Compact(args.trim().to_string()),
        "prompts" => match args.trim() {
            "reload" => CommandResult::ReloadPrompts,
            "path" => {
                eprintln!("{}", prompts.path_info());
                CommandResult::Continue
            }
            _ => {
                eprintln!("Usage: /prompts path|reload");
                CommandResult::Continue
            }
        },
        "persona" => {
            if args.is_empty() {
                let names = prompts.names();
                let labels: Vec<String> = names.iter().map(|name| format!("{name} — {}", prompts.description(name))).collect();
                let current = names.iter().position(|name| name == &config.persona).unwrap_or(0);
                let selected = interactive_picker(&labels, &labels[current], "Select persona")
                    .and_then(|label| labels.iter().position(|item| *item == label))
                    .map(|index| names[index].clone());
                match selected {
                    Some(selected) if selected != config.persona => {
                        CommandResult::SwitchPersona(selected)
                    }
                    _ => {
                        eprintln!("  {DIM}Cancelled\x1b[0m");
                        CommandResult::Continue
                    }
                }
            } else {
                let name = args.trim().to_lowercase();
                if prompts.contains(&name) {
                    CommandResult::SwitchPersona(name.to_string())
                } else {
                    let names = prompts.names();
                    eprintln!("{DIM}Unknown persona '{name}'. Available: {}\x1b[0m", names.join(", "));
                    CommandResult::Continue
                }
            }
        }
        "settings" => CommandResult::Settings,
        "set" => CommandResult::Set(args.trim().to_string()),
        "audit" => {
            match crate::audit::slash(args.trim(), config) {
                Ok(output) => { eprint!("{output}"); status::draw(); }
                Err(error) => eprintln!("  {RED}{error}{RESET}"),
            }
            CommandResult::Continue
        }
        "sandbox" => {
            match crate::sandbox::slash(args.trim(), config) {
                Ok(output) => { eprint!("{output}"); status::draw(); }
                Err(error) => eprintln!("  {RED}{error}{RESET}"),
            }
            CommandResult::Continue
        }
        "thinking" | "think" => CommandResult::Thinking(args.trim().to_lowercase()),
        "reasoning" | "effort" => CommandResult::Reasoning(args.trim().to_lowercase()),
        "clear" | "cls" => {
            crate::transcript::clear();
            CommandResult::Continue
        }
        "exit" | "quit" | "q" => CommandResult::Exit,
        _ => {
            eprintln!("{DIM}Unknown command: /{cmd}. Type /help.\x1b[0m");
            CommandResult::Continue
        }
    }
}

/// Apply `/thinking [on|off|last]`.
///
/// `last` exists because reasoning that already streamed in collapsed form
/// cannot be un-collapsed in place — the renderer keeps the text so it can be
/// reprinted on demand.
/// `/thinking` controls whether the model reasons at all; ctrl+o only controls
/// whether the reasoning that arrives is drawn. Turning it off at the model
/// level is what actually saves the tokens and the latency, so that is what the
/// command does — hiding the gutter follows as a consequence, not as the point.
///
/// Local models expose a chat-template switch. Cloud model effort is selected
/// independently with `/reasoning`; this command only changes their display.
fn apply_thinking_command(
    arg: &str,
    renderer: &mut Renderer,
    agent: &mut Agent,
    config: &mut Config,
    model: &str,
) {
    let switchable = is_local_provider(config);
    let via_effort = switchable && config.thinking_via_effort(model);

    let mut set = |on: bool, renderer: &mut Renderer| {
        render::set_thinking_visible(on);
        if via_effort {
            // Qwen4: the effort is the switch; enable_thinking next to a
            // conflicting effort makes the template refuse the request.
            agent.clear_thinking_enabled();
            let effort = if on {
                (config.reasoning_effort.as_deref() != Some("off")).then(|| config.reasoning_effort.clone()).flatten()
                    .filter(|e| e != "default")
            } else {
                Some("off".to_string())
            };
            agent.set_reasoning_effort(effort.clone());
            remember_reasoning(config, model, effort);
            renderer.notice(&format!(
                "reasoning {} {DIM}(model level: reasoning effort → {})\x1b[0m",
                if on { "on" } else { "off" },
                config.reasoning_effort.as_deref().unwrap_or("default")
            ));
            return;
        }
        if !switchable {
            renderer.notice(&format!(
                "reasoning {} {DIM}(display only — use /reasoning to set effort on {})\x1b[0m",
                if on { "on" } else { "off" },
                config.provider
            ));
            return;
        }
        agent.set_thinking_enabled(on);
        // The request is accepted either way; whether it does anything depends
        // on the model's chat template, and the only honest evidence for that
        // is whether this model has ever actually reasoned.
        let note = match render::model_reasons() {
            Some(true) => "model level",
            Some(false) => "no effect — this model has not produced any reasoning",
            None => "model level, if this model reasons",
        };
        renderer.notice(&format!(
            "reasoning {} {DIM}({note})\x1b[0m",
            if on { "on" } else { "off" }
        ));
    };

    match arg {
        "last" | "show" => {
            if !renderer.replay_last_thinking() {
                renderer.notice("no reasoning captured yet");
            }
        }
        "on" => set(true, renderer),
        "off" => set(false, renderer),
        "" => {
            let on = !render::thinking_visible();
            set(on, renderer);
        }
        other => renderer.notice(&format!("unknown option '{other}' — use on, off, or last")),
    }
}

async fn rebuild_agent(
    agent: &mut Agent,
    current_model: &mut String,
    config: &mut Config,
    is_first: &mut bool,
    renderer: &mut Renderer,
    prompts: &crate::prompts::Prompts,
    skills: &crate::skills::Skills,
    session: &crate::sessions::Journal,
) -> bool {
    let new_cancel = CancellationToken::new();
    match build_agent(config, prompts, skills, new_cancel).await {
        Ok((mut new_agent, resolved)) => {
            let config = &*config;
            session.attach(&mut new_agent, false);
            if let Err(error) = session.sync(&new_agent, config, &resolved) {
                renderer.error(&format!("Session checkpoint failed: {error:#}"));
                return false;
            }
            if config::resolve_tool_tier(config) == "simple" {
                crate::background::MANAGER.shutdown(Some(&session.snapshot().metadata.id)).await;
            }
            *agent = new_agent;
            render::forget_model_observations();
            crate::suggest::forget();
            crate::transcript::todos(Vec::new());
            *current_model = resolved.clone();
            *is_first = true;
            eprintln!(
                "  \x1b[32mSwitched to {resolved}\x1b[0m {DIM}({} · Tools: {})\x1b[0m",
                config.provider,
                config::tool_tier_label(config),
            );
            true
        }
        Err(e) => {
            renderer.error(&format!("Failed to switch: {e}"));
            false
        }
    }
}

fn select_session(selector: &str, current: &str) -> anyhow::Result<Option<String>> {
    if !selector.is_empty() && selector != "latest" { return crate::sessions::resolve(selector).map(Some); }
    let sessions: Vec<_> = crate::sessions::list()?.into_iter().filter(|s| s.metadata.id != current).collect();
    if selector == "latest" { return Ok(sessions.first().map(|s| s.metadata.id.clone())); }
    if sessions.is_empty() { eprintln!("No saved sessions."); return Ok(None); }
    let labels: Vec<_> = sessions.iter().map(|s| format!("{} | {} | {} | {} messages | {}",
        s.metadata.name, s.metadata.id, s.metadata.model, s.message_count, s.metadata.cwd.display())).collect();
    Ok(interactive_picker(&labels, "", "Select session to resume")
        .and_then(|label| labels.iter().position(|value| *value == label)).map(|i| sessions[i].metadata.id.clone()))
}

// ─── Main entry ─────────────────────────────────────────────────────────────

/// Outer None is cancellation; inner None means use the server default.
fn pick_reasoning(config: &Config, model: &str, current: Option<&str>) -> Option<Option<String>> {
    let levels = config.reasoning_choices(model);
    if levels.is_empty() {
        eprintln!("  {DIM}No configurable reasoning levels are known for {model}; using its default.{RESET}");
        return Some(None);
    }
    // Annotations come from discovery, which only describes local templates.
    let discovered = if config.is_local() { crate::reasoning_cache::entry(model) } else { None };
    let mut values = vec!["default"];
    values.extend(levels.iter().map(String::as_str));
    let labels: Vec<String> = values.iter().map(|value| {
        let description = match *value {
            "default" => "Default — use the model's default",
            "none" | "off" => "Off — disable reasoning",
            "on" => "On — enable reasoning",
            "minimal" => "Minimal — least reasoning",
            "low" => "Low — faster responses, lighter reasoning",
            "medium" => "Medium — balanced speed and depth",
            "high" => "High — deeper reasoning",
            "xhigh" => "Extra high — more reasoning for complex tasks",
            "max" => "Max — highest effort, more token usage",
            "ultra" => "Ultra — extended reasoning, more token usage",
            "spoon" => "Spoon — Cold-Fusion research mode",
            "einstein" => "Einstein — Cold-Fusion brainstorming mode",
            "no_think" => "No think — skip reasoning",
            _ => value,
        };
        let mut label = description.to_string();
        if let Some(entry) = &discovered {
            if entry.template_default.as_deref() == Some(*value) {
                label.push_str(" (template default)");
            }
            if let Some(canonical) = entry.aliases.get(*value) {
                label.push_str(&format!(" (same as {canonical})"));
            }
            if entry.preset.as_deref() == Some(*value) {
                label.push_str(" [preset]");
            }
        }
        label
    }).collect();
    let current_index = values.iter().position(|v| *v == current.unwrap_or("default")).unwrap_or(0);
    let selected = interactive_picker(&labels, &labels[current_index], &format!("Select reasoning level for {model}"))?;
    let value = values[labels.iter().position(|label| *label == selected)?];
    Some((value != "default").then(|| value.to_string()))
}

/// Why `/reasoning` has nothing to offer for a local model, and what to do.
fn no_levels_notice(model: &str) -> String {
    use crate::reasoning_discovery::Status;
    let entry = crate::reasoning_cache::entry(model);
    match (entry.as_ref().map(|e| e.status()), crate::reasoning_cache::last_problem(model)) {
        (_, Some(Status::NotFound(why))) | (None, Some(Status::Unrenderable(why))) => format!(
            "No reasoning levels known for {model}: {why}. Set reasoning_levels in a local profile, or use /thinking on|off where supported."),
        (Some(Status::ThinkingOnly), _) =>
            format!("{model}'s chat template has no reasoning levels, only a thinking switch: use /thinking on|off."),
        (Some(Status::NoControl), _) =>
            format!("{model}'s chat template has no reasoning control. Set reasoning_levels in a local profile if the model accepts levels anyway."),
        (Some(Status::Unrenderable(why)), _) => format!(
            "Could not read reasoning levels from {model}'s chat template ({why}). Set reasoning_levels in a local profile, or use /thinking on|off."),
        _ => "No reasoning levels known for this model. Run /reasoning discover, or set reasoning_levels in its local profile.".into(),
    }
}

/// `/reasoning discover`, `/reasoning discover all`, `/reasoning preset <level>`.
/// Returns the effort to apply now when a preset changes it.
fn reasoning_subcommand(arg: &str, config: &Config, model: &str, renderer: &mut Renderer) -> Option<Option<String>> {
    let (sub, rest) = arg.split_once(' ').map(|(a, b)| (a, b.trim())).unwrap_or((arg, ""));
    if !config.is_local() {
        renderer.notice(&format!("/reasoning {sub} reads local chat templates; it does not apply to cloud providers."));
        return None;
    }
    match sub {
        "discover" if rest == "all" => {
            match off_runtime(|| crate::reasoning_cache::discover_all(reasoning_server(config))) {
                Ok(rows) => eprint!("{}", crate::reasoning_cache::table(&rows)),
                Err(e) => renderer.error(&format!("{e:#}")),
            }
            None
        }
        "discover" if rest.is_empty() => {
            let found = off_runtime(|| crate::reasoning_cache::discover(reasoning_server(config), model));
            eprint!("{}", crate::reasoning_cache::table(&[(model.to_string(), found)]));
            if config.reasoning_levels.is_some() {
                renderer.notice("This local profile sets reasoning_levels; they take precedence over the discovered levels.");
            }
            None
        }
        "preset" if !rest.is_empty() => {
            let level = if rest == "off" { config.off_level(model) } else { rest };
            if level == "default" {
                return match crate::reasoning_cache::set_preset(model, None) {
                    Ok(()) => { renderer.notice(&format!("reasoning preset for {model} removed")); Some(None) }
                    Err(e) => { renderer.error(&format!("{e:#}")); None }
                };
            }
            if let Err(e) = config.validate_reasoning(model, level) {
                renderer.error(&e.to_string());
                return None;
            }
            match crate::reasoning_cache::set_preset(model, Some(level)) {
                Ok(()) => {
                    renderer.notice(&format!("reasoning preset for {model} → {level} (saved to {})", crate::reasoning_cache::path().display()));
                    Some(Some(level.to_string()))
                }
                Err(e) => { renderer.error(&format!("{e:#}")); None }
            }
        }
        _ => {
            renderer.notice("usage: /reasoning [level|default] · /reasoning preset <level|default> · /reasoning discover [all]");
            None
        }
    }
}

fn remember_reasoning(config: &mut Config, model: &str, effort: Option<String>) {
    // An explicit "default" keeps a later rebuild from re-applying the preset.
    let keeps_default = effort.is_none() && config.is_local() && crate::reasoning_cache::preset(model).is_some();
    config.reasoning_effort = if keeps_default { Some("default".into()) } else { effort.clone() };
    // Session-only preference; config.toml may supply a persistent default.
    // Store "default" explicitly to override an earlier profile setting.
    if let Some(name) = config.provider.strip_prefix("local:") {
        if let Some(profile) = config.local.get_mut(name) {
            profile.reasoning_effort = Some(effort.unwrap_or_else(|| "default".into()));
        }
    } else if config.provider != "omlx" {
        config.cloud.entry(config.provider.clone()).or_default().reasoning_effort =
            Some(effort.unwrap_or_else(|| "default".into()));
    }
}

pub async fn run(cli: Cli, config: Config) -> anyhow::Result<()> {
    let cancel_token = CancellationToken::new();
    let running = Arc::new(AtomicBool::new(false));

    // Signal handling
    {
        let r = running.clone();
        let last_ctrlc: Arc<Mutex<Option<std::time::Instant>>> = Arc::new(Mutex::new(None));
        let lc = last_ctrlc.clone();
        let _ = ctrlc::set_handler(move || {
            let mut last = lc.lock();
            let now = std::time::Instant::now();
            if let Some(prev) = *last {
                if now.duration_since(prev).as_millis() < 500 {
                    eprintln!("\nForce exit.");
                    crate::herdr::release();
                    crate::background::MANAGER.emergency_shutdown();
                    std::process::exit(130);
                }
            }
            *last = Some(now);
            if r.load(Ordering::Relaxed) {
                // The turn's own token, not the one the agent was built with:
                // that one is replaced before every turn, so cancelling it
                // would stop nothing.
                cancel_current_turn();
                eprintln!("\n  Cancelling... (Ctrl+C again to force exit)");
            } else {
                eprintln!("\nGoodbye.");
                crate::herdr::release();
                crate::background::MANAGER.emergency_shutdown();
                std::process::exit(0);
            }
        });
    }

    let mut config = config;
    let resumed = if let Some(selector) = &cli.resume {
        let id = crate::sessions::resolve(selector)?;
        let journal = crate::sessions::Journal::open(&id)?;
        config = crate::sessions::resume_config(&journal.snapshot().metadata)?;
        config::apply_cli_overrides(&cli, &mut config)?;
        Some(journal)
    } else { None };
    let mut prompts = crate::prompts::Prompts::startup();
    match crate::plugins::unpack(&crate::plugins::dir()) {
        Ok(kept) => for file in kept { eprintln!("  {DIM}plugins/{file}: your version is kept; delete it to get the one of this mycli{RESET}"); },
        Err(error) => eprintln!("  {YELLOW}plugins: {error:#}{RESET}"),
    }
    let mut skills = crate::skills::Skills::startup(&config);
    // These local commands need neither a provider connection nor a new session.
    match cli.prompt.as_deref().map(str::trim) {
        Some("/sessions list") => {
            for item in crate::sessions::list()? {
                println!("{} | {} | {} | {} messages", item.metadata.id, item.metadata.name, item.metadata.model, item.message_count);
            }
            return Ok(());
        }
        Some("/memory path" | "/memory paths") => {
            println!("{}\n{}", crate::memory::path().display(), crate::memory::topics().display());
            return Ok(());
        }
        _ => {}
    }
    // Catalog inspection is local and must not depend on provider availability.
    match cli.prompt.as_deref().map(str::trim) {
        Some("/skill list") => {
            println!("{}", cersei_tools::skills::discovery::format_skill_list(&skills.registry.read().list(true)));
            return Ok(());
        }
        Some("/skill paths" | "/skill path") => { println!("{}", skills.path_info()); return Ok(()); }
        Some(prompt) if prompt.split_whitespace().take(2).eq(["/skill", "add"]) => {
            let folder = prompt.trim_start_matches("/skill").trim_start().trim_start_matches("add");
            return add_skill(&config, &mut skills, folder, "", &mut Renderer::new(), None);
        }
        _ => {}
    }
    if std::env::var_os("MYCLI_BENCH_DISABLE_SKILLS").as_deref() == Some(std::ffi::OsStr::new("1")) {
        // Benchmark results stay comparable with those from before these tools.
        config.todos = false;
        config.subagents = 0;
    }
    crate::memory::initialize()?;
    cersei_tools::sandbox::remove_leftovers();
    config.persona = prompts.resolve_persona(&config.persona).to_owned();
    render::set_thinking_visible(config.show_thinking);
    if cli.prompt.is_none() { crate::transcript::start(); }
    render::logo();
    let (mut agent, mut current_model) = build_agent(&mut config, &prompts, &skills, cancel_token.clone()).await?;
    let mut session = if let Some(journal) = resumed {
        journal.attach(&mut agent, true);
        journal
    } else {
        let journal = crate::sessions::Journal::create(crate::sessions::Metadata::new(&config, &current_model, agent.context_window()))?;
        journal.attach(&mut agent, false);
        journal
    };
    session.sync(&agent, &config, &current_model)?;
    eprintln!("  {DIM}Session: {} ({}){RESET}", session.snapshot().metadata.name, session.snapshot().metadata.id);
    render::session_info(&config, &current_model);
    eprintln!("{}", crate::sandbox::summary());

    // Single-shot mode
    if let Some(prompt) = &cli.prompt {
        let expanded;
        let prompt = if let Some(args) = prompt.strip_prefix("/skill ") {
            let (name, args) = args.trim().split_once(char::is_whitespace).unwrap_or((args.trim(), ""));
            match name {
                "list" => {
                    println!("{}", cersei_tools::skills::discovery::format_skill_list(&skills.registry.read().list(true)));
                    return Ok(());
                }
                "paths" | "path" => { println!("{}", skills.path_info()); return Ok(()); }
                _ => {}
            }
            if skills.is_importer(name) {
                let cancel = arm_turn_cancel();
                running.store(true, Ordering::Relaxed);
                let done = import_skill(&agent, &current_model, &config, &mut skills, args, &mut Renderer::new(), &cancel, None).await;
                session.sync(&agent, &config, &current_model)?;
                return done;
            }
            for missing in skills.missing(name, &config) { eprintln!("  {YELLOW}{name} needs {missing}{RESET}"); }
            expanded = skills.expand(name, Some(args))?;
            &expanded
        } else { prompt };
        let mut renderer = Renderer::new();
        renderer.pause_flag = Some(&PERMISSION_ACTIVE);
        renderer.decision_seq = Some(&PERMISSION_SEQ);
        renderer.tool_start_seq = Some(&TOOL_START_SEQ);
        let steerable = std::env::var_os("MYCLI_BENCH_STEERABLE").as_deref()
            == Some(std::ffi::OsStr::new("1"));
        let mut next_prompt = prompt.to_string();
        let quick = quick_reasoning(&config, &current_model);
        loop {
            running.store(true, Ordering::Relaxed);
            let turn_cancel = arm_turn_cancel();
            agent.set_cancel_token(turn_cancel.clone());
            let result = run_prompt(&agent, &next_prompt, &mut renderer, &quick, &turn_cancel).await;
            running.store(false, Ordering::Relaxed);
            session.sync(&agent, &config, &current_model)?;
            if !steerable || result.is_err() || !turn_cancel.is_cancelled() {
                return result.map(|_| ());
            }
            // KeyWatcher has stopped and restored canonical input by this point.
            // Clear any typing captured before Esc so it cannot become a later
            // instruction without the operator deliberately submitting it.
            let _ = keys::take_typeahead();
            eprintln!("\n  Turn paused for steering. Foreground work was interrupted; tracked background tasks continue.");
            eprintln!("  Enter guidance and press Enter; empty Enter resumes. Ctrl+C stops the trial.");
            eprint!("  steer> ");
            io::stderr().flush()?;
            let mut guidance = String::new();
            if io::stdin().read_line(&mut guidance)? == 0 {
                return Ok(());
            }
            next_prompt = if guidance.trim().is_empty() {
                "Continue from the current evidence and report progress.".to_string()
            } else {
                format!("Operator steering for the current task: {}", guidance.trim())
            };
        }
    }

    // REPL mode
    let rl_config = RlConfig::builder()
        .auto_add_history(true)
        .max_history_size(1000)?
        .build();
    let mut editor = Editor::with_config(rl_config)?;
    editor.set_helper(Some(MyHelper::new()));
    crate::transcript::watch();
    // The default Ctrl+U only kills back to the start of the current line.
    // Kill the whole buffer so accidental multiline pastes can be cleared
    // from any cursor position, with Ctrl+Y available to restore the text.
    editor.bind_sequence(
        KeyEvent::ctrl('u'),
        Cmd::Kill(rustyline::Movement::WholeBuffer),
    );
    for key in [KeyEvent::from('\r'), KeyEvent::ctrl('j')] {
        editor.bind_sequence(key, EventHandler::Conditional(Box::new(SubmitInput)));
    }
    // Bind both cases: which one a terminal reports for Ctrl+O varies.
    for key in [KeyEvent::ctrl('o'), KeyEvent::ctrl('O')] {
        editor.bind_sequence(key, EventHandler::Conditional(Box::new(ToggleThinking)));
    }

    for key in [KeyEvent::from('\t'), KeyEvent(rustyline::KeyCode::Right, rustyline::Modifiers::NONE)] {
        editor.bind_sequence(key, EventHandler::Conditional(Box::new(AcceptWord)));
    }

    for key in [KeyEvent::ctrl('t'), KeyEvent::ctrl('T')] {
        editor.bind_sequence(key, EventHandler::Conditional(Box::new(ViewOutput)));
    }

    let history_path = config::history_path();
    let history_read_path = config::history_read_path();
    if history_read_path.exists() {
        let _ = editor.load_history(&history_read_path);
    }

    let mut renderer = Renderer::new();
    renderer.pause_flag = Some(&PERMISSION_ACTIVE);
    renderer.decision_seq = Some(&PERMISSION_SEQ);
    renderer.tool_start_seq = Some(&TOOL_START_SEQ);
    let mut is_first = agent.messages().is_empty();

    status::setup();
    status::set_reasoning(config.reasoning_effort.as_deref(), !is_local_provider(&config) || !config.reasoning_choices(&current_model).is_empty() || config.reasoning_effort.is_some());
    status::set_context(&current_model, &config.provider, &config.persona, &config.working_dir, agent.context_window());
    status::update_usage(&agent.usage());
    if !agent.messages().is_empty() { status::after_compaction(agent.context_estimate()); }
    status::draw();

    // Empty unless a session is resumed.
    crate::replay::show(&agent.messages());
    crate::herdr::start(&session.snapshot().metadata.id);

    // Commands chosen in /settings, run as if they had been typed.
    let mut queued = std::collections::VecDeque::<String>::new();
    // Prompts the user sent while the model worked.
    let mut waiting = std::collections::VecDeque::<String>::new();
    loop {
        crate::predict::enable(config.predictions);
        if crate::output_view::take_requested() { crate::output_view::show(); }
        for notice in crate::background::MANAGER.notices(&session.snapshot().metadata.id) {
            renderer.notice(&notice);
        }
        for notice in crate::reasoning_cache::take_notices() {
            renderer.notice(&notice);
        }
        if let Some(report) = crate::audit::take_finished() { eprint!("{report}"); }
        // Queued while something other than a turn ran, such as /compact.
        waiting.extend(crate::steer::take());
        crate::herdr::session(&session.snapshot().metadata.id);
        let command = queued.pop_front();
        let sent = if command.is_none() { waiting.pop_front() } else { None };
        // Anything typed while the model was working was consumed by the key
        // watcher; put it back so type-ahead survives.
        let pending = if command.is_none() && sent.is_none() { keys::take_typeahead() } else { String::new() };
        let from_menu = command.is_some() || sent.is_some();
        let read = if let Some(command) = command {
            eprintln!("  {DIM}{command}{RESET}");
            Ok(command)
        } else if let Some(prompt) = sent {
            // A command may ask something, or be done at once.
            if prompt.starts_with('/') { crate::herdr::idle(&session.snapshot().metadata.id); }
            crate::replay::prompt(&prompt);
            let _ = editor.add_history_entry(prompt.as_str());
            crate::predict::learn(&prompt);
            Ok(prompt)
        } else {
            crate::herdr::idle(&session.snapshot().metadata.id);
            read_line(&mut editor, &prompt_line(), &pending, true)
        };
        if !from_menu { prompt_close(); crate::suggest::cancel(); }
        let mut input = match read {
            Ok(line) => line.trim().to_string(),
            Err(ReadlineError::Eof) | Err(ReadlineError::Interrupted) => break,
            Err(_) => break,
        };

        if input.is_empty() {
            continue;
        }

        if let Some(args) = input.strip_prefix("/skill").filter(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace)) {
            let args = args.trim();
            match args {
                "list" => {
                    eprintln!("{}", cersei_tools::skills::discovery::format_skill_list(&skills.registry.read().list(true)));
                    continue;
                }
                "path" | "paths" => { eprintln!("{}", skills.path_info()); continue; }
                "reload" => {
                    let mut fresh = config::load_for_dir(&config.working_dir);
                    fresh.working_dir = config.working_dir.clone();
                    match skills.reload(&fresh) {
                        Ok(()) => { config.skill_paths = fresh.skill_paths; renderer.notice("Skills reloaded; conversation preserved."); }
                        Err(error) => renderer.error(&format!("Skills unchanged: {error:#}")),
                    }
                    continue;
                }
                _ => {}
            }
            let (name, arguments) = if args.is_empty() {
                let available = skills.registry.read().list(true);
                if available.is_empty() { renderer.notice("No user-invocable skills found. Use /skill paths."); continue; }
                let labels: Vec<String> = available.iter().map(|s| format!("{} [{}] — {}", s.name,
                    if s.bundled { "internal".into() } else if s.path.as_ref().is_some_and(|path| path.contains("/mycli/plugins/")) { "plugin".into() } else { s.path.clone().unwrap_or_else(|| "external".into()) }, s.description)).collect();
                let Some(selected) = interactive_picker(&labels, "", "Select skill (Enter runs, Esc cancels)") else { continue; };
                let index = labels.iter().position(|label| *label == selected).unwrap();
                let arguments = if let Some(hint) = &available[index].argument_hint {
                    match read_line(&mut editor, &format!("Arguments {hint} (blank for none): "), "", false) {
                        Ok(value) => value,
                        Err(_) => continue,
                    }
                } else { String::new() };
                (available[index].name.clone(), arguments)
            } else {
                let (name, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
                (name.to_string(), rest.trim().to_string())
            };
            if name == "add" {
                let mut confirm = || matches!(read_line(&mut editor, "Install this skill? [y/N] ", "", false).as_deref().map(str::trim), Ok("y" | "Y" | "yes"));
                let said = everything_said(&agent.messages());
                if let Err(error) = add_skill(&config, &mut skills, &arguments, &said, &mut renderer, Some(&mut confirm)) { renderer.error(&format!("{error:#}")); }
                continue;
            }
            if skills.is_importer(&name) {
                let cancel = arm_turn_cancel();
                running.store(true, Ordering::Relaxed);
                let mut confirm = || matches!(read_line(&mut editor, "Install this skill? [y/N] ", "", false).as_deref().map(str::trim), Ok("y" | "Y" | "yes"));
                let done = import_skill(&agent, &current_model, &config, &mut skills, &arguments, &mut renderer, &cancel, Some(&mut confirm)).await;
                running.store(false, Ordering::Relaxed);
                if let Err(error) = done { renderer.error(&format!("{error:#}")); }
                if cancel.is_cancelled() { keys::restore(waiting.drain(..).chain(crate::steer::take()).collect()); }
                status::update_usage(&agent.usage());
                session.sync(&agent, &config, &current_model)?;
                continue;
            }
            for missing in skills.missing(&name, &config) { renderer.notice(&format!("{YELLOW}{name} needs {missing}{RESET}")); }
            match skills.expand(&name, Some(&arguments)) {
                Ok(expanded) => { renderer.notice(&format!("skill → {name}")); input = expanded; }
                Err(error) => { renderer.error(&format!("{error:#}")); continue; }
            }
        }

        if let Some(question) = crate::steer::side_question(&input) {
            if question.is_empty() { renderer.notice("Usage: /btw <question>"); continue; }
            let cancel = arm_turn_cancel();
            running.store(true, Ordering::Relaxed);
            answer_aside(&agent, question.into(), &mut renderer, &cancel, &quick_reasoning(&config, &current_model)).await;
            running.store(false, Ordering::Relaxed);
            if cancel.is_cancelled() { keys::restore(waiting.drain(..).chain(crate::steer::take()).collect()); }
            session.sync(&agent, &config, &current_model)?;
            continue;
        }

        // Slash commands
        if input.starts_with('/') {
            let trimmed = input.trim_start_matches('/');
            let (cmd, args) = match trimmed.find(char::is_whitespace) {
                Some(pos) => (&trimmed[..pos], trimmed[pos..].trim()),
                None => (trimmed, ""),
            };
            if cmd == "tasks" {
                if !matches!(config::resolve_tool_tier(&config), "medium" | "full") {
                    renderer.notice("Background commands require /tools medium or /tools full.");
                } else {
                    match crate::background::slash(&session.snapshot().metadata.id, args).await {
                        Ok(output) => renderer.notice(&output),
                        Err(error) => renderer.error(&error),
                    }
                }
                continue;
            }
            if ["sessions", "resume"].contains(&cmd) {
                if cmd != "resume" && args == "list" {
                    for item in crate::sessions::list()? {
                        eprintln!("{} | {} | {} | {} messages", item.metadata.id, item.metadata.name, item.metadata.model, item.message_count);
                    }
                    continue;
                }
                if cmd != "resume" && args == "path" { eprintln!("{}", session.path().display()); continue; }
                if cmd != "resume" && (args == "rename" || args.starts_with("rename ")) {
                    let rest = args.strip_prefix("rename").unwrap().trim();
                    let (first, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                    let (id, mut name) = if uuid::Uuid::parse_str(first).is_ok() && !tail.trim().is_empty() {
                        (first.to_string(), tail.trim().to_string())
                    } else { (session.snapshot().metadata.id, rest.to_string()) };
                    if name.is_empty() {
                        let Ok(value) = read_line(&mut editor, "Session name: ", "", false) else { continue; };
                        name = value;
                    }
                    let result = if id == session.snapshot().metadata.id { session.rename(&name) }
                        else { crate::sessions::Journal::open(&id).and_then(|journal| journal.rename(&name)) };
                    match result {
                        Ok(()) => renderer.notice(&format!("Session named: {}", name.trim())),
                        Err(error) => renderer.error(&format!("Rename failed: {error:#}")),
                    }
                    continue;
                }
                let selector = args.strip_prefix("resume ").unwrap_or(args).trim();
                let resumed = async {
                    let Some(id) = select_session(selector, &session.snapshot().metadata.id)? else { return Ok::<_, anyhow::Error>(None); };
                    if id == session.snapshot().metadata.id { return Ok(None); }
                    let journal = crate::sessions::Journal::open(&id)?;
                    let mut next = crate::sessions::resume_config(&journal.snapshot().metadata)?;
                    next.persona = prompts.resolve_persona(&next.persona).to_owned();
                    let next_skills = crate::skills::Skills::startup(&next);
                    let (mut next_agent, model) = build_agent(&mut next, &prompts, &next_skills, CancellationToken::new()).await?;
                    journal.attach(&mut next_agent, true);
                    journal.sync(&next_agent, &next, &model)?;
                    Ok(Some((journal, next, next_skills, next_agent, model)))
                }.await;
                match resumed {
                    Ok(Some((journal, next, next_skills, next_agent, model))) => {
                        crate::background::MANAGER.shutdown(Some(&session.snapshot().metadata.id)).await;
                        session = journal; config = next; skills = next_skills; agent = next_agent; current_model = model;
                        is_first = agent.messages().is_empty();
                        render::forget_model_observations();
                        crate::transcript::todos(Vec::new());
                        crate::suggest::forget();
                        status::set_reasoning(config.reasoning_effort.as_deref(), !is_local_provider(&config) || !config.reasoning_choices(&current_model).is_empty() || config.reasoning_effort.is_some());
                        render::set_thinking_visible(config.show_thinking);
                        status::reset_tokens(); status::update_usage(&agent.usage());
                        status::after_compaction(agent.context_estimate());
                        status::set_context(&current_model, &config.provider, &config.persona, &config.working_dir, agent.context_window());
                        crate::replay::show(&agent.messages());
                        renderer.notice(&format!("Resumed {} ({})", session.snapshot().metadata.name, session.snapshot().metadata.id));
                    }
                    Ok(None) => {}
                    Err(error) => renderer.error(&format!("Resume failed; current session retained: {error:#}")),
                }
                continue;
            }
            match handle_command(cmd, args, &config, &current_model, &prompts) {
                CommandResult::Exit => {
                    session.sync(&agent, &config, &current_model)?;
                    let closing = session.snapshot().metadata;
                    renderer.notice(&format!("Closing {} ({})", closing.name, closing.id));
                    loop {
                        let answer = read_line(&mut editor, "Keep this session archive and resumable context? [Y/n] ", "", false);
                        match answer.as_deref().map(str::trim).map(str::to_ascii_lowercase) {
                            Ok(value) if value == "n" || value == "no" => {
                                match session.delete() {
                                    Ok(()) => renderer.notice("Session deleted. Global memory kept."),
                                    Err(error) => renderer.error(&format!("Could not delete session: {error:#}")),
                                }
                                break;
                            }
                            Ok(value) if value.is_empty() || value == "y" || value == "yes" => { renderer.notice("Session kept."); break; }
                            Err(_) => { renderer.notice("Session kept."); break; }
                            _ => renderer.notice("Please enter Y or N."),
                        }
                    }
                    break;
                },
                CommandResult::SwitchModel(new_model) => {
                    let fresh = config::load_for_dir(&config.working_dir);
                    let mut next_config = config.clone();
                    next_config.restore_model_defaults(&fresh);
                    next_config.provider = "omlx".into();
                    next_config.base_url = fresh.base_url;
                    next_config.api_key = fresh.api_key;
                    next_config.model = new_model;
                    next_config.persona = prompts.resolve_persona(&next_config.persona).to_owned();
                    if rebuild_agent(&mut agent, &mut current_model, &mut next_config, &mut is_first, &mut renderer, &prompts, &skills, &session).await {
                        config = next_config;
                        render::set_thinking_visible(config.show_thinking);
                        status::reset_tokens();
                    }
                }
                CommandResult::SwitchLocal(name) => {
                    let fresh = config::load_for_dir(&config.working_dir);
                    let mut source = config.clone();
                    source.local = fresh.local.clone();
                    match source.with_local_profile(&name, &fresh) {
                        Ok(mut next_config) => {
                            next_config.persona = prompts.resolve_persona(&next_config.persona).to_owned();
                            if rebuild_agent(&mut agent, &mut current_model, &mut next_config, &mut is_first, &mut renderer, &prompts, &skills, &session).await {
                                config = next_config;
                                render::set_thinking_visible(config.show_thinking);
                                status::reset_tokens();
                            }
                        }
                        Err(error) => renderer.error(&error.to_string()),
                    }
                }
                CommandResult::SwitchCloud(cloud_name) => {
                    // Resolve and pick on a copy: Esc must leave the active
                    // provider, credentials, effort and conversation untouched.
                    let mut next_config = config.clone();
                    next_config.restore_model_defaults(&config::load_for_dir(&config.working_dir));
                    if cloud_name == "omlx" {
                        // Back to local
                        let fresh = config::load_for_dir(&config.working_dir);
                        next_config.provider = "omlx".into();
                        next_config.base_url = fresh.base_url;
                        next_config.api_key = fresh.api_key;
                        next_config.model = String::new();
                        next_config.context_window = fresh.context_window;
                        next_config.reasoning_effort = fresh.reasoning_effort;
                    } else if let Some(resolved) = config.resolve_cloud(&cloud_name) {
                        next_config.temperature = None;
                        next_config.top_p = None;
                        next_config.min_p = None;
                        next_config.thinking = None;
                        next_config.provider = resolved.name;
                        next_config.base_url = resolved.base_url;
                        next_config.api_key = resolved.api_key;
                        next_config.model = resolved.model;
                        next_config.reasoning_effort = resolved.reasoning_effort;
                        next_config.reasoning_levels = None;
                        if let Some(mt) = resolved.max_tokens {
                            next_config.max_tokens = mt;
                        }
                        if let Some(mt) = resolved.max_turns {
                            next_config.max_turns = mt;
                        }
                        // A profile's window replaces whatever the previous
                        // provider used; without this the old model's figure
                        // would follow you across the switch.
                        next_config.context_window = resolved.context_window.unwrap_or(0);
                        if next_config.provider == config.provider {
                            next_config = config.clone();
                            next_config.model = current_model.clone();
                        }
                        let Some(effort) = pick_reasoning(&next_config, &next_config.model, next_config.reasoning_effort.as_deref()) else {
                            renderer.notice("Cancelled");
                            continue;
                        };
                        let model = next_config.model.clone();
                        remember_reasoning(&mut next_config, &model, effort);
                    } else {
                        renderer.error(&format!(
                            "Unknown cloud '{}'. Available: {}. Add [cloud.{}] to ~/.config/mycli/config.toml",
                            cloud_name,
                            config.available_clouds().join(", "),
                            cloud_name
                        ));
                        continue;
                    }
                    next_config.persona = prompts.resolve_persona(&next_config.persona).to_owned();
                    if next_config.provider == config.provider && next_config.model == current_model {
                        agent.set_reasoning_effort(next_config.reasoning_effort.clone());
                        config = next_config;
                        renderer.notice(&format!("reasoning effort → {}", config.reasoning_effort.as_deref().unwrap_or("default")));
                    } else if rebuild_agent(&mut agent, &mut current_model, &mut next_config, &mut is_first, &mut renderer, &prompts, &skills, &session).await {
                        config = next_config;
                        render::set_thinking_visible(config.show_thinking);
                        status::reset_tokens();
                    }
                }
                CommandResult::SwitchTier(tier) => {
                    let mut next_config = config.clone();
                    next_config.tool_tier = tier;
                    if rebuild_agent(&mut agent, &mut current_model, &mut next_config, &mut is_first, &mut renderer, &prompts, &skills, &session).await {
                        config = next_config;
                    }
                }
                CommandResult::SwitchPersona(persona) => {
                    let mut next_config = config.clone();
                    next_config.persona = persona;
                    if rebuild_agent(&mut agent, &mut current_model, &mut next_config, &mut is_first, &mut renderer, &prompts, &skills, &session).await {
                        config = next_config;
                        renderer.notice(&format!("persona → {}", config.persona));
                    }
                }
                CommandResult::Memory(args) => {
                    match args.as_str() {
                        "" | "show" => eprintln!("{}\n{}", crate::memory::path().display(), crate::memory::read_bounded(65536)?),
                        "path" | "paths" => eprintln!("{}\n{}", crate::memory::path().display(), crate::memory::topics().display()),
                        "topics" => {
                            for entry in std::fs::read_dir(crate::memory::topics())?.flatten() {
                                if entry.path().extension().is_some_and(|e| e == "md") { eprintln!("{}", entry.path().display()); }
                            }
                        }
                        "reload" => {
                            agent.set_system_prompt(build_system_prompt(&config, &prompts, &current_model, agent.context_window()));
                            renderer.notice("Global memory reloaded; conversation preserved.");
                        }
                        _ => renderer.notice("Usage: /memory [show|path|topics|reload]"),
                    }
                }
                CommandResult::Remember(fact) => {
                    match crate::memory::remember(&fact) {
                        Ok(added) => {
                            agent.set_system_prompt(build_system_prompt(&config, &prompts, &current_model, agent.context_window()));
                            renderer.notice(if added { "Saved to global MEMORY.md." } else { "That fact is already in MEMORY.md." });
                        }
                        Err(error) => renderer.error(&format!("Memory not updated: {error:#}")),
                    }
                }
                CommandResult::Compact(focus) => {
                    if focus == "status" {
                        renderer.notice(&format!("Context: ~{} input tokens / {} window ({} usable for input); {} messages. Auto-compaction: {}. Between-request counts are conservative estimates.",
                            agent.context_estimate(), agent.context_window(), agent.context_input_budget(), agent.messages().len(), if agent.auto_compaction_paused() { "paused; /compact retries" } else { "ready" }));
                        continue;
                    }
                    let token = arm_turn_cancel();
                    agent.set_cancel_token(token.clone());
                    running.store(true, Ordering::Relaxed);
                    renderer.notice("Compacting older context… Esc or Ctrl+C cancels; original history is retained on failure.");
                    let result = {
                        crate::herdr::working();
                        let _live = crate::transcript::work();
                        let _keys = keys::KeyWatcher::start(token);
                        agent.compact((!focus.is_empty()).then_some(focus.as_str())).await
                    };
                    running.store(false, Ordering::Relaxed);
                    if turn_cancelled() || result.is_err() { keys::restore(waiting.drain(..).chain(crate::steer::take()).collect()); }
                    status::update_usage(&agent.usage());
                    status::after_compaction(agent.context_estimate());
                    match result {
                        Ok(result) if result.messages.is_empty() => renderer.notice("Nothing compacted: no suitable older context, or the summary would not reduce it."),
                        Ok(result) => renderer.notice(&format!("Compacted {} → {} messages; ~{} tokens freed. Conversation preserved.",
                            result.messages_before, result.messages_after, result.tokens_freed_estimate)),
                        Err(error) => renderer.error(&format!("Compaction stopped; history unchanged: {error}")),
                    }
                }
                CommandResult::ReloadPrompts => {
                    match crate::prompts::Prompts::load() {
                        Ok(next_prompts) => {
                            let mut next_config = config.clone();
                            next_config.persona = next_prompts.resolve_persona(&config.persona).to_owned();
                            if rebuild_agent(&mut agent, &mut current_model, &mut next_config, &mut is_first, &mut renderer, &next_prompts, &skills, &session).await {
                                prompts = next_prompts;
                                config = next_config;
                                renderer.notice("Prompts reloaded; conversation reset (same as persona switching).");
                            }
                        }
                        Err(error) => renderer.error(&format!("Prompts unchanged: {error:#}")),
                    }
                }
                CommandResult::Thinking(arg) => {
                    apply_thinking_command(&arg, &mut renderer, &mut agent, &mut config, &current_model)
                }
                CommandResult::Reasoning(arg) if arg.starts_with("discover") || arg.starts_with("preset") => {
                    if let Some(effort) = reasoning_subcommand(&arg, &config, &current_model, &mut renderer) {
                        agent.set_reasoning_effort(effort.clone());
                        remember_reasoning(&mut config, &current_model, effort);
                        renderer.notice(&format!("reasoning effort → {}", config.reasoning_effort.as_deref().unwrap_or("default")));
                    }
                }
                CommandResult::Reasoning(arg) => {
                    if arg != "default" && is_local_provider(&config) && config.reasoning_choices(&current_model).is_empty() {
                        renderer.notice(&no_levels_notice(&current_model));
                        continue;
                    }
                    let effort = if arg.is_empty() {
                        let Some(effort) = pick_reasoning(&config, &current_model, config.reasoning_effort.as_deref()) else {
                            renderer.notice("Cancelled");
                            continue;
                        };
                        effort
                    } else if arg == "default" {
                        None
                    } else {
                        let arg = if arg == "off" { config.off_level(&current_model).to_string() } else { arg };
                        if let Err(e) = config.validate_reasoning(&current_model, &arg) {
                            renderer.error(&e.to_string());
                            continue;
                        }
                        Some(arg)
                    };
                    agent.set_reasoning_effort(effort.clone());
                    remember_reasoning(&mut config, &current_model, effort);
                    renderer.notice(&format!("reasoning effort → {}", config.reasoning_effort.as_deref().unwrap_or("default")));
                }
                CommandResult::Settings => {
                    // The local server's models, also while a cloud one is active.
                    let fresh = config::load_for_dir(&config.working_dir);
                    let key = if fresh.api_key.is_empty() { "mycli" } else { &fresh.api_key };
                    let models = list_omlx_models(&fresh.base_url, key);
                    let facts = crate::settings::Facts { config: &config, model: &current_model, models, default_model: &fresh.model, prompts: &prompts };
                    match crate::settings::open(facts) {
                        Ok(Some(changes)) => {
                            match changes.saved {
                                Some(Ok(message)) if !message.is_empty() => renderer.notice(&message),
                                Some(Err(error)) => renderer.error(&format!("Not saved: {error:#}")),
                                _ => {}
                            }
                            queued.extend(changes.commands);
                        }
                        Ok(None) => renderer.notice("Settings unchanged"),
                        Err(error) => renderer.error(&format!("{error:#}")),
                    }
                }
                CommandResult::Set(args) => {
                    let mut next_config = config.clone();
                    if let Err(error) = crate::settings::set(&mut next_config, &args) {
                        renderer.notice(&error.to_string());
                        continue;
                    }
                    match build_agent(&mut next_config, &prompts, &skills, CancellationToken::new()).await {
                        Ok((mut next_agent, _)) => {
                            session.attach(&mut next_agent, true);
                            agent = next_agent;
                            config = next_config;
                            renderer.notice(&format!("{args} {DIM}(conversation kept){RESET}"));
                        }
                        Err(error) => renderer.error(&format!("Unchanged: {error:#}")),
                    }
                }
                CommandResult::LaunchBenchmark(args) => launch_benchmark(&args, &mut renderer),
                CommandResult::Continue => {}
            }
            session.sync(&agent, &config, &current_model)?;
            status::set_reasoning(config.reasoning_effort.as_deref(), !is_local_provider(&config) || !config.reasoning_choices(&current_model).is_empty() || config.reasoning_effort.is_some());
            status::set_context(&current_model, &config.provider, &config.persona, &config.working_dir, agent.context_window());
            status::draw();
            continue;
        }

        crate::suggest::forget();
        let turn_cancel = arm_turn_cancel();
        agent.set_cancel_token(turn_cancel.clone());
        running.store(true, Ordering::Relaxed);
        render::note_turn();
        let mut finished = false;
        match run_prompt(&agent, &input, &mut renderer, &quick_reasoning(&config, &current_model), &turn_cancel).await {
            Ok(done) => {
                finished = done && !turn_cancel.is_cancelled();
                is_first = false;
                let u = agent.usage();
                status::set_context(&current_model, &config.provider, &config.persona, &config.working_dir, agent.context_window());
                status::update_usage(&u);
            }
            Err(e) => renderer.error(&e.to_string()),
        }
        running.store(false, Ordering::Relaxed);
        session.sync(&agent, &config, &current_model)?;
        waiting.extend(crate::steer::take());
        // After an interruption or an error the user decides what is still wanted.
        if !finished && !waiting.is_empty() { keys::restore(waiting.drain(..).collect()); }
        if waiting.is_empty() && config.suggests() && crate::transcript::interactive() && !turn_cancel.is_cancelled() && render::answered() {
            crate::suggest::ask(&agent, quick_reasoning(&config, &current_model));
        }
    }

    crate::suggest::forget();
    crate::transcript::stop();
    status::teardown();

    // Save history
    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = editor.save_history(&history_path);

    eprintln!("{DIM}Goodbye.{RESET}");
    Ok(())
}

#[cfg(test)]
mod balance_tests {
    use super::*;

    #[test]
    fn project_routing_is_applied_only_to_the_selected_cloud_profile() {
        let mut config: Config = toml::from_str(r#"
            provider = "luna"
            model = "gpt-6-luna"
            api_key = "test"
            base_url = "https://api.openai.com/v1"
            [cloud.luna]
            organization = "org-test"
            project = "invalid\nheader"
        "#).unwrap();
        assert!(build_provider(&config).is_err());
        config.cloud.get_mut("luna").unwrap().project = Some("proj-test".into());
        assert!(build_provider(&config).is_ok());
        config.cloud.get_mut("luna").unwrap().project = Some("invalid\nheader".into());
        config.provider = "omlx".into();
        config.model = "local-test".into();
        assert!(build_provider(&config).is_ok());
    }

    #[test]
    fn bash_auto_background_defaults_on_and_respects_disabled_setting() {
        use cersei_tools::Tool;
        assert!(auto_background_setting_enabled(None));
        assert!(auto_background_setting_enabled(Some("1")));
        for disabled in ["0", "false", "off", "no"] {
            assert!(!auto_background_setting_enabled(Some(disabled)));
        }
        for tier in ["simple", "medium", "full", "invalid"] {
            for opt_in in [false, true] {
                let tool = bash_tool(tier, opt_in);
                assert_eq!(tool.name(), "Bash");
                assert_eq!(tool.permission_level(), PermissionLevel::Execute);
                if opt_in && matches!(tier, "medium" | "full") {
                    assert!(tool.description().contains("60 seconds"));
                } else {
                    assert_eq!(tool.description(), cersei_tools::bash::BashTool.description());
                    assert_eq!(tool.input_schema(), cersei_tools::bash::BashTool.input_schema());
                }
            }
        }
    }

    #[test]
    fn background_tools_are_only_registered_for_medium_and_full() {
        let root = tempfile::tempdir().unwrap();
        let skills = crate::skills::Skills {
            registry: Arc::new(parking_lot::RwLock::new(cersei_tools::skills::registry::Registry::new(Vec::new(), root.path(), &[]))),
            source: "test".into(), paths: Vec::new(),
        };
        for tier in ["simple", "medium", "full", "invalid"] {
            let tools = build_tools(tier, root.path(), &skills);
            for name in ["BackgroundStart", "BackgroundList", "BackgroundOutput", "BackgroundWait", "BackgroundStop"] {
                assert_eq!(tools.iter().any(|t| t.name() == name), matches!(tier, "medium" | "full"), "{tier}: {name}");
            }
            if tier == "simple" { assert_eq!(tools.len(), 3); }
            if let Some(start) = tools.iter().find(|t| t.name() == "BackgroundStart") {
                assert_eq!(start.permission_level(), PermissionLevel::Execute);
            }
        }
    }

    #[test]
    fn live_benchmark_disables_skill_tool() {
        let root = tempfile::tempdir().unwrap();
        let skills = crate::skills::Skills {
            registry: Arc::new(parking_lot::RwLock::new(cersei_tools::skills::registry::Registry::new(Vec::new(), root.path(), &[]))),
            source: "test".into(), paths: Vec::new(),
        };
        std::env::set_var("MYCLI_BENCH_DISABLE_SKILLS", "1");
        let names: Vec<String> = build_tools("full", root.path(), &skills)
            .iter().map(|tool| tool.name().to_string()).collect();
        std::env::remove_var("MYCLI_BENCH_DISABLE_SKILLS");
        assert!(names.iter().any(|name| name == "WebFetch"));
        assert!(!names.iter().any(|name| name == "Skill"));
    }

    #[test]
    fn commands_and_results_belong_to_what_was_said() {
        use cersei_types::{ContentBlock, Message, ToolResultContent};
        let said = everything_said(&[Message::user("hello"), Message::assistant_blocks(vec![ContentBlock::ToolUse { id: "1".into(), name: "Bash".into(), input: serde_json::json!({"command": "login one", "more": [{"x": "two"}]}) }]),
            Message::user_blocks(vec![ContentBlock::ToolResult { tool_use_id: "1".into(), is_error: None, content: ToolResultContent::Blocks(vec![ContentBlock::Text { text: "three".into() }]) }])]);
        for word in ["hello", "command: login one", "x: two", "three"] { assert!(said.contains(word), "{word}: {said}"); }
    }

    #[test]
    fn parses_topup_date() {
        // 2026-08-01T00:00:00Z
        assert_eq!(parse_since("2026-08-01"), Some(1_785_542_400));
        assert_eq!(parse_since("  2026-08-01  "), Some(1_785_542_400));
    }

    #[test]
    fn rejects_unparseable_dates() {
        assert_eq!(parse_since(""), None);
        assert_eq!(parse_since("august"), None);
        assert_eq!(parse_since("2026-08"), None);
        assert_eq!(parse_since("01-08-2026"), None);
    }

    /// The spend window must start on the 1st of the month. An earlier version
    /// approximated it as `now - ((days_since_epoch) % 30) * 86400`, which drifts
    /// — on 2026-08-18 it started the window on Aug 5 and silently dropped the
    /// first four days of spend.
    #[test]
    fn month_start_is_the_first_not_a_rolling_window() {
        let d = chrono::NaiveDate::from_ymd_opt(2026, 8, 18).unwrap();
        let first = d.with_day(1).unwrap();
        assert_eq!(first, chrono::NaiveDate::from_ymd_opt(2026, 8, 1).unwrap());
        assert_eq!(
            first.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp(),
            parse_since("2026-08-01").unwrap()
        );
    }
}

#[cfg(test)]
mod output_view_terminal_tests {
    use super::*;
    use std::time::Duration;
    /// Run in a PTY: type `draft`, Ctrl+T, End, [, ], q, then ` text` and Enter.
    #[test]
    #[ignore = "requires an interactive PTY"]
    fn output_view_preserves_prompt() {
        crate::output_view::record("Earlier result", "earlier output", None, false, Duration::ZERO);
        let text = (1..=88).map(|i| format!("output line {i}\n")).collect::<String>();
        crate::output_view::record("Bash", &text, None, false, Duration::ZERO);
        let mut editor = rustyline::DefaultEditor::new().unwrap();
        editor.bind_sequence(KeyEvent::ctrl('t'), EventHandler::Conditional(Box::new(ViewOutput)));
        let line = editor.readline("smoke> ").unwrap();
        assert_eq!(line, "draft text");
    }
}

#[cfg(test)]
mod prompt_command_tests {
    use super::*;

    #[test]
    fn context_metadata_uses_deployment_limit_before_fallback_fields() {
        assert_eq!(model_context_window(&serde_json::json!({"max_model_len": 32768, "context_length": 262144})), Some(32768));
        assert_eq!(model_context_window(&serde_json::json!({"context_length": "262144"})), Some(262144));
        assert_eq!(model_context_window(&serde_json::json!({"context_window": 0})), None);
    }

    #[test]
    fn picker_limits_rows_and_flattens_long_labels() {
        let labels: Vec<String> = (0..55).map(|i| format!("skill-{i:02}\n{}", "long description ".repeat(30))).collect();
        let mut output = Vec::new();
        draw_picker(&mut output, &labels, 54, "", "Select skill", 5);
        let text = String::from_utf8(output).unwrap();
        assert_eq!(text.lines().count(), 6);
        assert!(text.contains("skill-54"));
        assert!(!text.contains("skill-00"));
        assert!(text.lines().all(|line| ui::display_width(line) < ui::term_width()));
    }

    #[test]
    fn neutral_selection_is_case_insensitive_and_unknown_is_rejected() {
        let prompts = crate::prompts::Prompts::embedded();
        let config = Config::default();
        assert!(matches!(handle_command("persona", "Neutral", &config, "qwen", &prompts), CommandResult::SwitchPersona(name) if name == "neutral"));
        assert!(matches!(handle_command("persona", "missing", &config, "qwen", &prompts), CommandResult::Continue));
        assert!(matches!(handle_command("prompts", "reload", &config, "qwen", &prompts), CommandResult::ReloadPrompts));
        assert!(matches!(handle_command("prompts", "path", &config, "qwen", &prompts), CommandResult::Continue));
    }
}
