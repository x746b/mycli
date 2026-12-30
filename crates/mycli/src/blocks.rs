//! What the conversation is made of. Each block knows its content and draws
//! itself for the current terminal width, so the transcript can print it again
//! after a resize.

use crate::ui::{self, ACCENT, BOLD, DIM, GREEN, ITALIC, RED, RESET, YELLOW};
use cersei_tools::permissions::PermissionRequest;
use cersei_tools::PermissionLevel;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How many lines of a successful tool's output to echo inline.
const RESULT_PREVIEW: usize = 6;
/// How many lines of a failed tool's output to echo inline.
const ERROR_PREVIEW: usize = 10;
/// Columns kept of a line that is cut to the terminal width later: more than
/// any layout shows, without keeping whole files around.
const KEPT_COLUMNS: usize = 400;

pub enum Block {
    /// Needs no layout.
    Text(String),
    /// A line of the input frame; `gap` puts a blank row above it.
    Rule { gap: bool },
    /// Markdown from the model; `first` opens the answer with its marker.
    Answer { text: String, first: bool },
    /// A code block that arrives line by line.
    Code { language: String, text: String, first: bool, closed: bool },
    /// Answers to choose from, and which is selected.
    /// With `typing` the keys still go to the input line.
    Choice { labels: Vec<&'static str>, selected: usize, typing: bool },
    /// Reasoning, which grows while it streams.
    Thinking { title: bool, text: String },
    /// Reasoning in the live part: its last rows.
    Reasoning { text: String, since: Instant },
    /// Finished reasoning: one line, or all of it while [`open_thoughts`].
    Thought { text: String, secs: Option<u64> },
    /// Tool calls that have not finished: being written, waiting or running.
    Calls(Vec<Call>),
    /// The to-do list as it was when a turn ended.
    Todos(Vec<Todo>),
    /// Reasoning printed again on request.
    Recall(String),
    ToolCall { name: String, summary: String, path: Option<String>, input: Option<String> },
    ToolResult { head: String, lines: Vec<String>, more: usize, is_error: bool, whole: bool },
    Approval(PermissionRequest),
    /// A message the model read during its work.
    Steering(String),
    /// A `/btw` question and its answer, None while it is open.
    Aside { question: String, answer: Option<Result<String, String>> },
    Error(String),
}

/// An item of the model's to-do list.
#[derive(Clone, PartialEq)]
pub struct Todo {
    pub text: String,
    pub status: cersei_tools::todo_write::TodoStatus,
}

impl Todo {
    pub fn done(&self) -> bool { self.status == cersei_tools::todo_write::TodoStatus::Completed }

    /// The list in a `TodoWrite` call.
    pub fn list(input: &Value) -> Vec<Todo> {
        let Some(items) = input.get("todos").and_then(Value::as_array) else { return Vec::new() };
        items.iter().filter_map(|item| Some(Todo {
            text: crate::output_view::safe_text(item.get("content")?.as_str()?).split_whitespace().collect::<Vec<_>>().join(" "),
            status: serde_json::from_value(item.get("status")?.clone()).ok()?,
        })).collect()
    }

    fn row(&self) -> String {
        use cersei_tools::todo_write::TodoStatus::*;
        let text = ui::truncate(&self.text, ui::panel_width().saturating_sub(6));
        match self.status {
            Completed => format!("  {GREEN}✓{RESET} {DIM}{text}{RESET}"),
            InProgress => format!("  {ACCENT}▸{RESET} {text}"),
            Pending => format!("    {DIM}{text}{RESET}"),
        }
    }
}

/// Rows of the to-do list in the live part.
const TODO_ROWS: usize = 5;

/// The part of the list around the current item.
pub fn todo_rows(todos: &[Todo]) -> Vec<String> {
    let current = todos.iter().position(|todo| !todo.done()).unwrap_or(0);
    let first = current.saturating_sub(1).min(todos.len().saturating_sub(TODO_ROWS));
    todos.iter().skip(first).take(TODO_ROWS).map(Todo::row).collect()
}

/// A tool call in the live part.
#[derive(Clone)]
pub struct Call {
    pub id: String,
    pub name: String,
    /// The input so far, as unfinished JSON.
    pub json: String,
    /// Set when it runs.
    pub since: Option<Instant>,
    /// What a helper agent does: its latest calls and how many there were.
    pub doing: Vec<(String, String)>,
    pub steps: u32,
}

impl Call {
    pub fn step(&mut self, step: u32, name: &str, input: &Value) {
        self.steps = step;
        self.doing.push((name.into(), ui::tool_summary(name, input, KEPT_COLUMNS)));
        if self.doing.len() > 2 { self.doing.remove(0); }
    }
}

/// Whether finished reasoning is shown in full. Ctrl+O changes it for the whole
/// conversation at once.
static THOUGHTS_OPEN: AtomicBool = AtomicBool::new(false);

pub fn open_thoughts() -> bool { THOUGHTS_OPEN.load(Ordering::Relaxed) }

pub fn toggle_thoughts() {
    THOUGHTS_OPEN.fetch_xor(true, Ordering::Relaxed);
    crate::transcript::refresh();
}

impl Block {
    pub fn tool_call(name: &str, input: &Value) -> Self {
        Block::ToolCall {
            name: name.into(),
            summary: ui::tool_summary(name, input, KEPT_COLUMNS),
            path: ui::tool_path(name, input).map(str::to_string),
            input: full_tool_output().then(|| input.to_string()),
        }
    }

    /// The report of a helper agent: one line, the text is under Ctrl+T. The
    /// steps are not known for a resumed session.
    pub fn helper_report(result: &str, steps: Option<u64>, duration: Option<Duration>) -> Self {
        let mut head = match steps {
            Some(steps) => format!("{steps} step{} · ", if steps == 1 { "" } else { "s" }),
            None => String::new(),
        };
        head.push_str(&summarize_result("Agent", result, result.lines().count(), false, duration));
        head.push_str(" · ctrl+t for the report");
        Block::ToolResult { head, lines: Vec::new(), more: 0, is_error: false, whole: false }
    }

    pub fn tool_result(name: &str, result: &str, is_error: bool, duration: Option<Duration>) -> Self {
        let whole = full_tool_output();
        if let (false, false, Some((head, lines))) = (whole, is_error, crate::background::summary(result)) {
            let more = lines.len().saturating_sub(RESULT_PREVIEW);
            // The end of the output is what tells how a job is doing.
            let lines = lines.into_iter().skip(more).map(|line| ui::truncate(&line, KEPT_COLUMNS)).collect();
            return Block::ToolResult { head, lines, more, is_error, whole };
        }
        let total = result.lines().count();
        let take = if whole { usize::MAX } else if is_error { ERROR_PREVIEW } else { RESULT_PREVIEW };
        let lines: Vec<String> = result.lines()
            .skip_while(|line| line.trim().is_empty())
            .take(take)
            .map(|line| if whole { line.to_string() } else { ui::truncate(line, KEPT_COLUMNS) })
            .collect();
        let more = if lines.is_empty() { 0 } else { total - lines.len() };
        Block::ToolResult { head: summarize_result(name, result, total, is_error, duration), lines, more, is_error, whole }
    }

    /// Only the answer and the input frame go to stdout, so a pipe gets just
    /// what the model said.
    pub fn stderr(&self) -> bool {
        !matches!(self, Block::Answer { .. } | Block::Code { .. } | Block::Rule { .. })
    }

    /// Roughly how much memory the content takes.
    pub fn len(&self) -> usize {
        match self {
            Block::Text(text) | Block::Recall(text) | Block::Error(text) | Block::Steering(text)
            | Block::Answer { text, .. } | Block::Code { text, .. } | Block::Thinking { text, .. }
            | Block::Reasoning { text, .. } | Block::Thought { text, .. } => text.len(),
            Block::Calls(calls) => calls.iter().map(|call| call.json.len()).sum(),
            Block::Todos(todos) => todos.iter().map(|todo| todo.text.len()).sum(),
            Block::ToolCall { summary, input, .. } => summary.len() + input.as_ref().map_or(0, String::len),
            Block::ToolResult { lines, .. } => lines.iter().map(String::len).sum(),
            Block::Approval(request) => request.tool_input.to_string().len(),
            Block::Aside { question, answer } => question.len() + answer.as_ref().map_or(0, |a| match a { Ok(text) | Err(text) => text.len() }),
            Block::Rule { .. } | Block::Choice { .. } => 0,
        }
    }

    pub fn draw(&self) -> String {
        match self {
            Block::Text(text) => text.clone(),
            Block::Rule { gap } => format!("{}{DIM}{}{RESET}\n", if *gap { "\n" } else { "" }, "─".repeat(ui::text_width())),
            Block::Answer { text, first } => draw_answer(text, *first),
            Block::Code { language, text, first, closed } => {
                let width = ui::wrap_width();
                let mut view = crate::markdown::Code::new(language);
                let mut out = if *first { format!("\n{ACCENT}●{RESET}\n") } else { String::new() };
                out.push_str(&view.top(width));
                for line in text.split_inclusive('\n') { out.push_str(&view.line(line, width)); }
                if *closed { out.push_str(&view.bottom(width)); }
                out
            }
            Block::Choice { labels, selected, typing } => draw_choice(labels, *selected, *typing),
            Block::Thinking { title, text } => {
                let title = if *title { format!("  {DIM}{ITALIC}✻ Thinking{RESET}\n") } else { String::new() };
                format!("\n{title}{}", thinking_rows(text, thinking_width()))
            }
            Block::Reasoning { text, since } => draw_reasoning(text, since.elapsed().as_secs()),
            Block::Thought { text, secs } => {
                let title = match secs {
                    Some(secs) => format!("\n  {DIM}{ITALIC}✻ Thought for {}{RESET}", ui::duration((*secs).max(1))),
                    None => format!("\n  {DIM}{ITALIC}✻ Thought{RESET}"),
                };
                if open_thoughts() {
                    format!("{title}\n{}", thinking_rows(text, thinking_width()))
                } else {
                    format!("{title}{DIM} · ctrl+o to show{RESET}\n")
                }
            }
            Block::Calls(calls) => draw_calls(calls),
            Block::Todos(todos) => format!("\n{}\n", todos.iter().map(Todo::row).collect::<Vec<_>>().join("\n")),
            Block::Recall(text) => {
                let rows: String = ui::wrap(text, thinking_width()).iter().map(|line| format!("  {DIM}│ {line}{RESET}\n")).collect();
                format!("\n  {DIM}{ITALIC}✻ Thinking (replay){RESET}\n{rows}")
            }
            Block::ToolCall { name, summary, path, input } => draw_tool_call(name, summary, path.as_deref(), input.as_deref()),
            Block::ToolResult { head, lines, more, is_error, whole } => draw_tool_result(head, lines, *more, *is_error, *whole),
            Block::Approval(request) => draw_approval(request),
            Block::Steering(text) => {
                let rows: Vec<String> = ui::wrap(&crate::output_view::safe_text(text), ui::panel_width().saturating_sub(4));
                format!("\n {ACCENT}{BOLD}›{RESET} {}\n   {DIM}sent into the work{RESET}\n", rows.join("\n   "))
            }
            Block::Aside { question, answer } => draw_aside(question, answer.as_ref()),
            Block::Error(message) => {
                let mut panel = ui::Panel::new("Error", RED);
                panel.text(message, RED);
                format!("\n{}", panel.render())
            }
        }
    }
}

fn full_tool_output() -> bool {
    std::env::var("MYCLI_FULL_TOOL_OUTPUT")
        .map(|value| !value.is_empty() && value != "0")
        .unwrap_or(false)
}

// ─── Answer ─────────────────────────────────────────────────────────────────

/// The markdown laid out for this width, links included.
pub fn markdown(text: &str) -> String {
    crate::links::linkify(&crate::markdown::render(text, ui::wrap_width()))
}

fn draw_answer(text: &str, first: bool) -> String {
    let rendered = markdown(text);
    if !first { return rendered; }
    // A block element — a table, a code fence — starts with its own frame, so
    // the marker goes on the line above rather than butting up against it.
    let framed = ui::strip_ansi(&rendered).trim_start().starts_with(|c| "╭┌├└╰│─".contains(c));
    format!("\n{ACCENT}●{RESET}{}{rendered}", if framed { "\n" } else { " " })
}

fn draw_aside(question: &str, answer: Option<&Result<String, String>>) -> String {
    let question = crate::steer::one_line(question);
    let Some(answer) = answer else {
        return format!("\n  {ACCENT}btw{RESET}  {} {DIM}· asking{RESET}\n", ui::truncate(&question, ui::panel_width().saturating_sub(18)));
    };
    let mut panel = ui::Panel::new(format!("btw · {question}"), ACCENT);
    match answer {
        Ok(text) => for line in crate::markdown::render(text.trim(), panel.inner_width()).trim_end().lines() { panel.row(line.trim_end_matches('\r')); },
        Err(error) => { panel.text(error, RED); }
    }
    format!("\n{}", panel.render())
}

// ─── Reasoning ──────────────────────────────────────────────────────────────

pub fn thinking_width() -> usize {
    ui::panel_width().saturating_sub(4).max(20)
}

/// Reasoning as it streams: no blank rows at the ends, one for any gap.
fn thinking_rows(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut gap = false;
    for line in ui::wrap(text, width) {
        if line.trim().is_empty() { gap = !out.is_empty(); continue; }
        if std::mem::take(&mut gap) { out.push_str(&format!("  {DIM}│{RESET}\n")); }
        out.push_str(&format!("  {DIM}│ {line}{RESET}\n"));
    }
    out
}

/// Rows of reasoning shown while the model thinks.
const REASONING_ROWS: usize = 6;

fn draw_reasoning(text: &str, secs: u64) -> String {
    let title = format!("\n  {DIM}{ITALIC}✻ Thinking{RESET}{DIM} · {}{RESET}\n", ui::duration(secs));
    if !crate::render::thinking_visible() && !open_thoughts() { return title; }
    let rows = thinking_rows(text, thinking_width());
    let keep = if open_thoughts() { usize::MAX } else { REASONING_ROWS };
    let skip = rows.lines().count().saturating_sub(keep);
    title + &rows.split_inclusive('\n').skip(skip).collect::<String>()
}

// ─── Tools ──────────────────────────────────────────────────────────────────

fn draw_tool_call(name: &str, summary: &str, path: Option<&str>, input: Option<&str>) -> String {
    let (icon, color) = ui::tool_style(name);
    let mut out = format!("\r\n  {color}{BOLD}{icon} {name}{RESET}");
    if !summary.is_empty() {
        let summary = ui::truncate(summary, ui::panel_width().saturating_sub(name.len() + 6));
        let summary = match path {
            Some(path) => crate::links::path(&summary, path),
            None => summary,
        };
        out.push_str(&format!("  {DIM}{summary}{RESET}"));
    }
    out.push_str("\r\n");
    if let Some(input) = input { out.push_str(&format!("    input: {input}\r\n")); }
    out
}

/// Rows of a file shown while the model writes it.
const WRITING_ROWS: usize = 12;

fn draw_calls(calls: &[Call]) -> String {
    let mut out = String::new();
    // Nothing runs before the answer with all calls is complete.
    let written = calls.iter().any(|call| call.since.is_some());
    let working = calls.iter().filter(|call| call.since.is_some()).count();
    for (at, call) in calls.iter().enumerate() {
        let (icon, color) = ui::tool_style(&call.name);
        let content = ["content", "new_string"].iter().find_map(|key| crate::partial::field(&call.json, key));
        let state = match (&call.since, &content) {
            (Some(since), _) => {
                let steps = match call.steps { 0 => String::new(), 1 => " · 1 step".into(), n => format!(" · {n} steps") };
                format!("running · {}{steps}", ui::duration(since.elapsed().as_secs()))
            }
            (None, _) if written || at + 1 < calls.len() => "waiting".to_string(),
            (None, Some(content)) => format!("writing · {} lines", content.lines().count()),
            (None, None) => "writing".to_string(),
        };
        let target = ["file_path", "command", "pattern", "url", "description"].iter()
            .find_map(|key| crate::partial::field(&call.json, key)).unwrap_or_default();
        let target = target.split_whitespace().collect::<Vec<_>>().join(" ");
        let room = ui::panel_width().saturating_sub(ui::display_width(&call.name) + state.len() + 9);
        out.push_str(&format!("{}  {color}{BOLD}{icon} {}{RESET}  {DIM}{}  {state}{RESET}\n",
            if at == 0 { "\n" } else { "" }, call.name,
            ui::truncate(&crate::output_view::safe_text(&target), room)));
        // With many helpers at once there is room for the latest call only.
        for (name, summary) in call.doing.iter().skip(if working > 4 { call.doing.len().saturating_sub(1) } else { 0 }) {
            let (icon, _) = ui::tool_style(name);
            let summary = ui::truncate(&crate::output_view::safe_text(summary), ui::panel_width().saturating_sub(name.len() + 12));
            out.push_str(&format!("      {DIM}{icon} {name}  {summary}{RESET}\n"));
        }
        if let (None, Some(content), true) = (&call.since, &content, !written && at + 1 == calls.len()) {
            out.push_str(&last_lines(content, &target, WRITING_ROWS));
        }
    }
    out
}

/// The end of a file, numbered and coloured.
fn last_lines(content: &str, path: &str, rows: usize) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let first = lines.len().saturating_sub(rows);
    let language = std::path::Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("");
    let mut view = crate::markdown::Code::new(language);
    let width = ui::wrap_width().saturating_sub(9);
    let mut out = String::new();
    // Start a little earlier, so that colours have some context.
    for (at, line) in lines.iter().enumerate().skip(first.saturating_sub(100)) {
        let drawn = view.bare(&format!("{line}\n"), width);
        if at >= first { out.push_str(&format!("  {DIM}{:>5}{RESET}  {drawn}\n", at + 1)); }
    }
    out
}

fn draw_tool_result(head: &str, lines: &[String], more: usize, is_error: bool, whole: bool) -> String {
    let (color, icon) = if is_error { (RED, "✗") } else { (GREEN, "✓") };
    let body = if is_error { RED } else { DIM };
    let width = ui::panel_width().saturating_sub(6);
    let mut out = format!("  {color}⎿ {icon}{RESET} {DIM}{head}{RESET}\r\n");
    for line in lines {
        let line = if whole { line.clone() } else { ui::truncate(line, width) };
        out.push_str(&format!("    {body}{}{RESET}\r\n", crate::links::linkify(&line)));
    }
    if more > 0 {
        out.push_str(&format!("    {DIM}… +{more} line{} · ctrl+t to view{RESET}\r\n", if more == 1 { "" } else { "s" }));
    }
    out
}

/// One-line outcome for a finished tool: what it produced and how long it took.
fn summarize_result(name: &str, result: &str, lines: usize, is_error: bool, duration: Option<Duration>) -> String {
    // Not known for a resumed session.
    let took = duration.map_or_else(String::new, |duration| {
        let secs = duration.as_secs_f64();
        if secs >= 1.0 { format!(" · {secs:.1}s") } else { format!(" · {}ms", duration.as_millis()) }
    });
    if is_error {
        return format!("{name} failed{took}");
    }
    let shape = if result.trim().is_empty() {
        "no output".to_string()
    } else if lines <= 1 {
        format!("{} chars", result.chars().count())
    } else {
        format!("{lines} lines")
    };
    format!("{shape}{took}")
}

// ─── Approval ───────────────────────────────────────────────────────────────

/// Risk colour and verb for a permission level, used to tint the dialog.
fn risk_style(level: PermissionLevel) -> (&'static str, &'static str) {
    match level {
        PermissionLevel::Dangerous => (RED, "destructive"),
        PermissionLevel::Execute => (YELLOW, "runs a command"),
        PermissionLevel::Write => (YELLOW, "modifies files"),
        _ => (ACCENT, "reads only"),
    }
}

/// The approval dialog: a panel showing the *actual* request (command text,
/// file diff, content preview) rather than just the tool name.
fn draw_approval(request: &PermissionRequest) -> String {
    let (icon, _) = ui::tool_style(&request.tool_name);
    let (color, verb) = risk_style(request.permission_level);
    let mut panel = ui::Panel::new(format!("{icon}  {}", request.tool_name), color);
    let inner = panel.inner_width();
    for row in ui::tool_detail(&request.tool_name, &request.tool_input, inner) {
        panel.row(row);
    }
    panel.blank();
    if let Some(helper) = &request.helper {
        let helper = crate::output_view::safe_text(helper).split_whitespace().collect::<Vec<_>>().join(" ");
        panel.row(format!("{DIM}asked by the helper: {RESET}{helper}"));
    }
    panel.row(format!("{DIM}{verb} · approval required{RESET}"));
    format!("\r\n{}", panel.render())
}

fn draw_choice(labels: &[&str], selected: usize, typing: bool) -> String {
    let mut out = String::from("  ");
    for (at, label) in labels.iter().enumerate() {
        out.push_str(&if at == selected { format!(" \x1b[{}m {label} \x1b[0m", if typing { 4 } else { 7 }) } else { format!(" {DIM} {label} {RESET}") });
    }
    // The line is redrawn in place, so it must never wrap.
    let hint = if typing { "   typing · ←→ choose · esc deny" } else { "   ←→ move · enter confirm · esc deny" };
    if ui::display_width(&out) + ui::display_width(hint) < ui::term_width() { out.push_str(&format!("{DIM}{hint}{RESET}")); }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redrawn_reasoning_wraps_again_without_stray_gaps() {
        let rows = |width| ui::strip_ansi(&thinking_rows("\n\none two three\n\n\nfour\n\n", width));
        assert_eq!(rows(40), "  │ one two three\n  │\n  │ four\n");
        assert_eq!(rows(8), "  │ one two\n  │ three\n  │\n  │ four\n");
    }

    #[test]
    fn the_todo_list_shows_the_part_that_matters() {
        let todos = |done: usize| Todo::list(&serde_json::json!({ "todos": (0..9).map(|n| serde_json::json!({
            "content": format!("step\n{n}"), "status": if n < done { "completed" } else if n == done { "in_progress" } else { "pending" } })).collect::<Vec<_>>() }));
        let rows = |done| todo_rows(&todos(done)).iter().map(|row| ui::strip_ansi(row)).collect::<Vec<_>>();
        assert_eq!(rows(0), ["  ▸ step 0", "    step 1", "    step 2", "    step 3", "    step 4"]);
        assert_eq!(rows(4)[..2], ["  ✓ step 3", "  ▸ step 4"]);
        assert_eq!(rows(8).last().unwrap(), "  ▸ step 8");
        assert_eq!(rows(9).len(), 5);
        assert!(Todo::list(&serde_json::json!({ "todos": "x" })).is_empty());
    }

    #[test]
    fn a_call_being_written_shows_its_end() {
        let content: String = (1..=30).map(|n| format!("x = {n}\n")).collect();
        let json = format!(r#"{{"file_path": "a.py", "content": {}}}"#, serde_json::json!(content));
        let call = |json: &str, since| Call { id: "1".into(), name: "Write".into(), json: json.into(), since, doing: Vec::new(), steps: 0 };
        let drawn = ui::strip_ansi(&draw_calls(&[call(&json[..json.len() - 8], None)]));
        assert!(drawn.contains("Write  a.py  writing · 30 lines") && drawn.contains("   29  x = 29") && !drawn.contains("x = 5\n"), "{drawn}");
        let drawn = ui::strip_ansi(&draw_calls(&[call(&json, Some(Instant::now())), call("{", None)]));
        assert!(drawn.contains("a.py  running · 0s") && !drawn.contains("x = 29") && drawn.contains("Write    waiting"), "{drawn}");
    }

    #[test]
    fn helpers_show_their_latest_steps() {
        let mut call = Call { id: "1".into(), name: "Agent".into(), json: r#"{"description": "find it", "prompt": "secret"}"#.into(),
            since: Some(Instant::now()), doing: Vec::new(), steps: 0 };
        let drawn = |calls: &[Call]| ui::strip_ansi(&draw_calls(calls));
        assert_eq!(drawn(&[call.clone()]), "\n  ◆ Agent  find it  running · 0s\n");
        for n in 1..=3 { call.step(n, "Bash", &serde_json::json!({ "command": format!("echo {n}") })); }
        assert_eq!(drawn(&[call.clone()]), "\n  ◆ Agent  find it  running · 0s · 3 steps\n      ❯ Bash  echo 2\n      ❯ Bash  echo 3\n");
        let many = drawn(&vec![call; 5]);
        assert!(!many.contains("echo 2") && many.matches("echo 3").count() == 5);
        let report = ui::strip_ansi(&Block::helper_report("a\nb", Some(9), Some(Duration::from_secs(31))).draw());
        assert_eq!(report, "  ⎿ ✓ 9 steps · 2 lines · 31.0s · ctrl+t for the report\r\n");
    }

    #[test]
    fn result_summary_reports_shape_and_timing() {
        let d = Some(Duration::from_millis(120));
        assert_eq!(summarize_result("Bash", "", 0, false, d), "no output · 120ms");
        assert_eq!(summarize_result("Bash", "hi", 1, false, None), "2 chars");
        assert_eq!(summarize_result("Bash", "hi", 1, false, d), "2 chars · 120ms");
        assert_eq!(summarize_result("Bash", "a\nb\nc", 3, false, d), "3 lines · 120ms");
        assert_eq!(
            summarize_result("Bash", "boom", 1, true, Some(Duration::from_millis(2500))),
            "Bash failed · 2.5s"
        );
    }

    #[test]
    fn result_previews_skip_leading_blanks_and_count_the_rest() {
        let result = format!("\n\n{}", (1..=9).map(|n| format!("line {n}\n")).collect::<String>());
        let drawn = ui::strip_ansi(&Block::tool_result("Bash", &result, false, Some(Duration::ZERO)).draw());
        assert!(drawn.contains("⎿ ✓ 11 lines · 0ms\r\n    line 1\r\n") && drawn.contains("line 6") && !drawn.contains("line 7"));
        assert!(drawn.contains("… +5 lines · ctrl+t"));
        let empty = ui::strip_ansi(&Block::tool_result("Bash", "\n\n", false, Some(Duration::ZERO)).draw());
        assert_eq!(empty, "  ⎿ ✓ no output · 0ms\r\n");
    }
}
