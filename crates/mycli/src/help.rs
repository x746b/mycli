//! `/help`: one line per command, `/help <command>` for its options.
//!
//! The table below is the single source for the overview, the detail pages
//! and subcommand tab completion, so they cannot drift apart.

use crate::ui::{ACCENT, BOLD, DIM, RESET};

pub struct Usage {
    /// Full form as typed, e.g. `/reasoning preset <level|default>`.
    pub form: &'static str,
    pub what: &'static str,
}

pub struct Command {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub summary: &'static str,
    pub usages: &'static [Usage],
    /// Extra lines shown on the detail page.
    pub notes: &'static [&'static str],
}

pub struct Group {
    pub title: &'static str,
    pub commands: &'static [Command],
}

macro_rules! usage {
    ($form:expr, $what:expr) => { Usage { form: $form, what: $what } };
}

pub const GROUPS: &[Group] = &[
    Group { title: "Models & reasoning", commands: &[
        Command { name: "model", aliases: &["models"], summary: "Pick or switch the local oMLX model",
            usages: &[
                usage!("/model", "Pick from the models oMLX serves"),
                usage!("/model <name>", "Switch to a local model by id (uses the default local endpoint)"),
            ],
            notes: &["Switching resets model settings to config defaults; a reasoning preset is applied."] },
        Command { name: "local", aliases: &[], summary: "Load a [local.<name>] profile from config.toml",
            usages: &[
                usage!("/local", "Pick a configured local profile"),
                usage!("/local <name>", "Load that profile: endpoint, model, levels, sampling, tools"),
            ], notes: &[] },
        Command { name: "cloud", aliases: &[], summary: "Switch to a cloud provider",
            usages: &[
                usage!("/cloud", "Pick a provider, then its reasoning level"),
                usage!("/cloud <name>", "Switch to kimi, deepseek, gemini, openai or a [cloud.<name>] profile"),
                usage!("/cloud omlx", "Back to the local server"),
            ], notes: &[] },
        Command { name: "reasoning", aliases: &["effort"], summary: "Reasoning effort for the current model",
            usages: &[
                usage!("/reasoning", "Pick a level; marks the template default, aliases and preset"),
                usage!("/reasoning <level>", "Set the level now, e.g. low or high (off = none)"),
                usage!("/reasoning default", "Use the model's own default"),
                usage!("/reasoning preset <level>", "Save this local model's starting level in reasoning.toml"),
                usage!("/reasoning preset default", "Remove the saved preset"),
                usage!("/reasoning discover", "Read levels from the current model's chat template"),
                usage!("/reasoning discover all", "Read levels for every oMLX model and print a table"),
            ],
            notes: &["Starting level: --reasoning, then reasoning_effort in config/profile, then the preset."] },
        Command { name: "thinking", aliases: &["think"], summary: "Show, hide or switch model thinking",
            usages: &[
                usage!("/thinking", "Turn reasoning on or off (ctrl+o only folds it)"),
                usage!("/thinking on|off", "Turn thinking on or off at the model level where supported"),
                usage!("/thinking last", "Reprint the last reasoning block"),
            ], notes: &[] },
    ]},
    Group { title: "Tools", commands: &[
        Command { name: "tools", aliases: &[], summary: "Show or switch the tool tier",
            usages: &[
                usage!("/tools", "Pick a tier"),
                usage!("/tools <tier>", "simple (Read/Write/Bash), medium (+ Edit/Glob/Grep/tasks), full (+ WebFetch/Skills/MCP)"),
            ], notes: &[] },
        Command { name: "sandbox", aliases: &[], summary: "What the model's commands can reach",
            usages: &[
                usage!("/sandbox", "Show writable, readable and hidden paths"),
                usage!("/sandbox allow <dir>", "Also let the model write in a directory, for this session"),
                usage!("/sandbox on|off", "Switch it for this session"),
            ], notes: &["Commands that need sudo or raw sockets can ask you to run them outside."] },
        Command { name: "audit", aliases: &[], summary: "What traffic left the local lab",
            usages: &[
                usage!("/audit on", "Record for 10 minutes; the status line counts what left"),
                usage!("/audit on <time>", "Record for 90s, 30m or 2h; 0 for no limit"),
                usage!("/audit on only <address>", "Start, showing only these addresses, networks or hosts"),
                usage!("/audit on except <address>", "Start, showing everything but these"),
                usage!("/audit", "Report so far"),
                usage!("/audit only|except <address>", "Change what is shown; everything stays recorded"),
                usage!("/audit all", "Show everything again"),
                usage!("/audit off", "Stop and show the final report"),
            ], notes: &["Reports only; nothing is blocked. HTTPS shows who, when and how much, not the content."] },
        Command { name: "tasks", aliases: &[], summary: "Background commands (medium/full tiers)",
            usages: &[
                usage!("/tasks [list]", "List background commands"),
                usage!("/tasks output <id>", "Show current output and exit status"),
                usage!("/tasks stop <id|all>", "Stop one or all background commands"),
            ], notes: &[] },
        Command { name: "mcp", aliases: &[], summary: "MCP server status",
            usages: &[
                usage!("/mcp", "Show each server's status"),
                usage!("/mcp verbose", "Also list every tool, grouped by server"),
            ], notes: &[] },
        Command { name: "skill", aliases: &[], summary: "Run or manage skills",
            usages: &[
                usage!("/skill", "Pick a skill to run"),
                usage!("/skill <name> [args]", "Run a skill with optional arguments"),
                usage!("/skill skill-creator [source]", "Turn this conversation, a document or an idea into a skill"),
                usage!("/skill add <folder>", "Check a skill, show it and install it"),
                usage!("/skill skill-importer <path>", "Bring a Claude Code skill over; --check only shows what would change"),
                usage!("/skill list", "List available skills"),
                usage!("/skill paths", "Show where skills are loaded from"),
                usage!("/skill reload", "Reload the skill catalog (conversation kept)"),
            ], notes: &[] },
    ]},
    Group { title: "Sessions & memory", commands: &[
        Command { name: "sessions", aliases: &[], summary: "Saved sessions",
            usages: &[
                usage!("/sessions", "Pick a saved session to resume"),
                usage!("/sessions <id|name>", "Resume that session"),
                usage!("/sessions list", "List saved sessions"),
                usage!("/sessions rename [id] <name>", "Rename this (or another) session"),
                usage!("/sessions path", "Show this session's folder"),
            ], notes: &[] },
        Command { name: "resume", aliases: &[], summary: "Resume a saved session",
            usages: &[
                usage!("/resume", "Pick a saved session"),
                usage!("/resume <id|name>", "Resume that session"),
            ], notes: &[] },
        Command { name: "compact", aliases: &[], summary: "Summarize older context",
            usages: &[
                usage!("/compact", "Compact now (Esc or ctrl+c cancels)"),
                usage!("/compact <focus>", "Compact, keeping details about <focus>"),
                usage!("/compact status", "Show context usage and auto-compaction state"),
            ], notes: &[] },
        Command { name: "memory", aliases: &[], summary: "Global memory (MEMORY.md)",
            usages: &[
                usage!("/memory [show]", "Show global memory"),
                usage!("/memory path", "Show the memory file and topics folder"),
                usage!("/memory topics", "List topic files"),
                usage!("/memory reload", "Reload memory into the system prompt (conversation kept)"),
            ], notes: &[] },
        Command { name: "remember", aliases: &[], summary: "Add a fact to global memory",
            usages: &[usage!("/remember <fact>", "Append a durable fact to MEMORY.md")], notes: &[] },
    ]},
    Group { title: "Persona & prompts", commands: &[
        Command { name: "persona", aliases: &[], summary: "Show or switch the persona",
            usages: &[
                usage!("/persona", "Pick a persona from system-prompts.toml"),
                usage!("/persona <name>", "Switch persona (resets the conversation)"),
            ], notes: &[] },
        Command { name: "prompts", aliases: &[], summary: "system-prompts.toml",
            usages: &[
                usage!("/prompts path", "Show which prompts file is in use"),
                usage!("/prompts reload", "Reload it (resets the conversation)"),
            ], notes: &[] },
    ]},
    Group { title: "Benchmarks & usage", commands: &[
        Command { name: "bench", aliases: &[], summary: "Benchmark menu",
            usages: &[
                usage!("/bench", "Open the benchmark menu"),
                usage!("/bench <args>", "Pass arguments straight to bench.py"),
            ], notes: &[] },
        Command { name: "grade", aliases: &[], summary: "Grade saved benchmark results",
            usages: &[
                usage!("/grade", "Pick a cloud grader"),
                usage!("/grade <provider>", "Grade with that provider"),
            ], notes: &[] },
        Command { name: "usage", aliases: &["balance"], summary: "Cloud provider balances",
            usages: &[usage!("/usage", "Show balances for configured cloud providers")], notes: &[] },
    ]},
    Group { title: "Session control", commands: &[
        Command { name: "btw", aliases: &[], summary: "Ask beside the conversation, also while the model works",
            usages: &[usage!("/btw <question>", "Answered at once from what the model knows now; not added to the conversation")],
            notes: &["The work goes on meanwhile and does not see the question."] },
        Command { name: "settings", aliases: &[], summary: "All settings in a clickable menu",
            usages: &[usage!("/settings", "Change settings for this session, or save them to config.toml")],
            notes: &["Mouse or keyboard: arrows and Tab move, left/right change, Enter edits, a applies, s saves, Esc cancels."] },
        Command { name: "set", aliases: &[], summary: "Change one setting, keeping the conversation",
            usages: &[
                usage!("/set max_turns <n>", "Steps the model may take for one prompt"),
                usage!("/set max_tokens <n>", "Tokens per answer"),
                usage!("/set web_search on|off", "Offer the local server's web search"),
                usage!("/set todos on|off", "Let the model show a to-do list (medium/full tiers)"),
                usage!("/set subagents off|1-8", "Helper agents that may work at once (medium/full tiers)"),
                usage!("/set predictions on|off", "Predict the word being typed (Tab accepts it)"),
                usage!("/set suggestions auto|on|off", "Suggest the next prompt (auto: local models only)"),
                usage!("/set network auto|on|off", "Network inside the sandbox"),
                usage!("/set mcp:<server> on|off", "Load an MCP server (full tools only)"),
            ], notes: &[] },
        Command { name: "help", aliases: &["h"], summary: "This overview",
            usages: &[
                usage!("/help", "List commands"),
                usage!("/help <command>", "Show a command's options and parameters"),
            ], notes: &[] },
        Command { name: "clear", aliases: &["cls"], summary: "Clear the screen",
            usages: &[usage!("/clear", "Clear the screen")], notes: &[] },
        Command { name: "exit", aliases: &["quit", "q"], summary: "Exit mycli",
            usages: &[usage!("/exit", "Exit; asks whether to keep the session")], notes: &[] },
    ]},
];

const SHORTCUTS: &[(&str, &str)] = &[
    ("enter", "While the model works: queue the text as the next prompt"),
    ("ctrl+x", "While the model works: send the text into the work, read at its next step"),
    ("up", "While the model works: take the last unsent message back"),
    ("ctrl+u", "Clear the entire input (ctrl+y restores it)"),
    ("ctrl+o", "Show or fold the model's thinking"),
    ("ctrl+t", "Browse full tool output (queued while a turn runs)"),
    ("ctrl+c", "Interrupt the current turn (twice to force exit)"),
    ("ctrl+d", "Exit"),
    ("tab", "Take the predicted word or suggested prompt, or complete a command"),
];

pub fn find(name: &str) -> Option<&'static Command> {
    let name = name.trim().trim_start_matches('/').to_ascii_lowercase();
    GROUPS.iter().flat_map(|g| g.commands.iter())
        .find(|c| c.name == name || c.aliases.contains(&name.as_str()))
}

/// Literal words after the command in its usages: `preset`, `discover`, …
pub fn subcommands(command: &Command) -> Vec<&'static str> {
    let mut words = Vec::new();
    for usage in command.usages {
        let Some(token) = usage.form.split_whitespace().nth(1) else { continue };
        if token.starts_with(['<', '[']) {
            continue;
        }
        for word in token.split('|') {
            if !words.contains(&word) {
                words.push(word);
            }
        }
    }
    words
}

/// Compact hint for the overview, e.g. `[level] · preset · discover`.
fn hint(command: &Command) -> String {
    let mut parts: Vec<String> = Vec::new();
    for usage in command.usages {
        let Some(first) = usage.form.split_whitespace().nth(1) else { continue };
        let part = if first.starts_with('<') {
            format!("[{}]", first.trim_matches(['<', '>']))
        } else {
            first.to_string()
        };
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    parts.join(" · ")
}

/// Word-wrap `text` to `width`, continuation lines indented by `indent`.
fn wrap(text: &str, width: usize, indent: usize) -> String {
    let width = width.max(indent + 20);
    let mut out = String::new();
    let mut column = indent;
    for word in text.split_whitespace() {
        let len = word.chars().count();
        if column > indent && column + 1 + len > width {
            out.push('\n');
            out.push_str(&" ".repeat(indent));
            column = indent;
        } else if column > indent {
            out.push(' ');
            column += 1;
        }
        out.push_str(word);
        column += len;
    }
    out
}

pub fn overview(width: usize) -> String {
    let commands = GROUPS.iter().flat_map(|g| g.commands.iter());
    let name_width = commands.clone().map(|c| c.name.len() + 1).max().unwrap_or(8) + 2;
    let hint_width = commands.map(|c| hint(c).chars().count()).max().unwrap_or(0).min(40) + 2;
    let mut out = String::new();
    for group in GROUPS {
        out.push_str(&format!("{ACCENT}{}{RESET}\n", group.title));
        for c in group.commands {
            let name = format!("/{}", c.name);
            // Whole words only; /help <command> has them all.
            let mut h = hint(c);
            while h.chars().count() > hint_width {
                let Some((shorter, _)) = h.trim_end_matches(" · …").rsplit_once(" · ") else { break };
                h = format!("{shorter} · …");
            }
            let h_len = h.chars().count();
            let pad = hint_width.saturating_sub(h_len).max(2);
            let start = 2 + name_width + h_len + pad;
            out.push_str(&format!(
                "  {BOLD}{name:<name_width$}{RESET}{DIM}{h}{RESET}{}{}\n",
                " ".repeat(pad), wrap(c.summary, width, start)
            ));
        }
        out.push('\n');
    }
    out.push_str(&format!("{ACCENT}Shortcuts{RESET}\n"));
    for (key, what) in SHORTCUTS {
        out.push_str(&format!("  {BOLD}{key:<name_width$}{RESET}{what}\n"));
    }
    out.push_str(&format!("\n{DIM}Type /help <command> for its options and parameters, e.g. /help reasoning. Tab completes subcommands.{RESET}\n"));
    out
}

/// Detail page for one command. `extra` is live context (e.g. current levels).
pub fn detail(command: &Command, width: usize, extra: &[String]) -> String {
    let form_width = command.usages.iter().map(|u| u.form.chars().count()).max().unwrap_or(10) + 3;
    let indent = 2 + form_width;
    let mut out = format!("{ACCENT}/{}{RESET} — {}\n", command.name, command.summary);
    for usage in command.usages {
        out.push_str(&format!("  {BOLD}{:<form_width$}{RESET}{}\n", usage.form, wrap(usage.what, width, indent)));
    }
    for note in command.notes.iter().map(|s| s.to_string()).chain(extra.iter().cloned()) {
        out.push_str(&format!("  {DIM}{}{RESET}\n", wrap(&note, width, 2)));
    }
    if !command.aliases.is_empty() {
        let aliases: Vec<String> = command.aliases.iter().map(|a| format!("/{a}")).collect();
        out.push_str(&format!("  {DIM}Also: {}{RESET}\n", aliases.join(", ")));
    }
    out
}

/// Tab completion: `/help <command>` and `/<command> <subcommand>`.
pub fn complete(line: &str) -> Option<Vec<String>> {
    let (cmd, rest) = line.strip_prefix('/')?.split_once(' ')?;
    if rest.contains(' ') {
        return None;
    }
    let candidates: Vec<String> = if cmd == "help" || cmd == "h" {
        GROUPS.iter().flat_map(|g| g.commands.iter()).map(|c| c.name.to_string()).collect()
    } else {
        subcommands(find(cmd)?).into_iter().map(str::to_string).collect()
    };
    let matches: Vec<String> = candidates.into_iter()
        .filter(|c| c.starts_with(rest))
        .map(|c| format!("/{cmd} {c}"))
        .collect();
    Some(matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c in chars.by_ref() { if c.is_ascii_alphabetic() { break; } }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn every_command_has_one_overview_line_and_a_detail_page() {
        let text = plain(&overview(120));
        for command in GROUPS.iter().flat_map(|g| g.commands.iter()) {
            let lines = text.lines().filter(|l| l.trim_start().starts_with(&format!("/{} ", command.name))).count();
            assert_eq!(lines, 1, "/{}", command.name);
            assert!(!command.usages.is_empty());
            assert!(command.usages.iter().all(|u| u.form.starts_with(&format!("/{}", command.name))), "/{}", command.name);
        }
        let line = text.lines().find(|l| l.trim_start().starts_with("/reasoning ")).unwrap();
        assert!(line.contains("[level] · default · preset · discover"), "{line}");
    }

    #[test]
    fn find_accepts_aliases_and_slashes() {
        assert_eq!(find("/effort").unwrap().name, "reasoning");
        assert_eq!(find("Q").unwrap().name, "exit");
        assert!(find("nope").is_none());
        let page = plain(&detail(find("reasoning").unwrap(), 100, &["Levels for m: low, high".into()]));
        assert!(page.contains("/reasoning preset <level>"));
        assert!(page.contains("Levels for m: low, high"));
        assert!(page.contains("Also: /effort"));
    }

    #[test]
    fn completion_offers_help_topics_and_subcommands() {
        assert_eq!(complete("/help reas"), Some(vec!["/help reasoning".to_string()]));
        assert_eq!(complete("/reasoning p"), Some(vec!["/reasoning preset".to_string()]));
        assert_eq!(complete("/thinking "), Some(vec!["/thinking on".to_string(), "/thinking off".to_string(), "/thinking last".to_string()]));
        assert_eq!(complete("/tasks s"), Some(vec!["/tasks stop".to_string()]));
        assert_eq!(complete("/reasoning preset l"), None);
        assert_eq!(complete("/reasoning"), None);
    }

    #[test]
    fn wrap_keeps_lines_within_width() {
        let text = wrap(&"word ".repeat(40), 40, 10);
        assert!(text.lines().all(|l| l.chars().count() <= 40));
        assert!(text.lines().skip(1).all(|l| l.starts_with(&" ".repeat(10))));
    }
}
