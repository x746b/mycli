//! What a skill for Claude Code says differently from one for mycli.
//!
//! [`Rules::fix`] changes what has one right answer. [`Rules::find`] names what
//! is left, for the model.

use regex::{Captures, Regex};
use std::collections::BTreeSet;

/// Something only a rewording can solve.
pub struct Rule {
    pub name: &'static str,
    pattern: Regex,
    /// Told to the model.
    pub meaning: &'static str,
}

/// Words the script puts in place of Claude Code's, explained once at the top.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Term { Watch, Background, Helper }

impl Term {
    pub fn note(self) -> &'static str {
        match self {
            Term::Watch => "- **watch**: a background job whose output lines are events. Start it with BackgroundStart and keep the task ID. \
Events do not arrive by themselves: call BackgroundWait with the ID and a `pattern` (`.` for any line), handle the line it returns, and call it again. \
Without an ID it covers all watches at once. Between other steps, look with a short `timeout`. `finished` means that the watch has ended: start it again if it is still needed. \
Stop it with BackgroundStop and the ID. At most 4 background jobs run at once.",
            Term::Background => "- **background command**: BackgroundStart returns a task ID at once. BackgroundWait waits for the end, BackgroundOutput reads the output, BackgroundStop ends it.",
            Term::Helper => "- **helper**: the Agent tool. A helper gets one complete job, knows nothing of this conversation, has only Read, Write and Bash, \
takes at most 20 steps and returns one report. It cannot be messaged; start another one with what is known by then.",
        }
    }
}

/// What the script did to a text.
#[derive(Default)]
pub struct Fixed {
    pub text: String,
    /// MCP servers whose tools it names.
    pub servers: BTreeSet<String>,
    /// And those tools.
    pub tools: BTreeSet<String>,
    pub terms: BTreeSet<Term>,
}

pub struct Rules {
    model: Vec<Rule>,
    fixes: Vec<(Regex, String, Option<Term>)>,
    /// Old folder names of the skill, longest first, and the new one.
    folder: (Vec<String>, String),
    skills: Option<Regex>,
    mcp: Regex,
    mcp_all: Regex,
    call: Regex,
    watch: Regex,
}

/// Programs that are really called so.
const OTHER_MONITORS: [&str; 7] = ["Process", "Performance", "Resource", "Activity", "Network", "System", "Reliability"];

fn regex(pattern: &str) -> Regex { Regex::new(pattern).expect("valid rule") }

fn any_of(names: &[String]) -> String {
    let mut names: Vec<_> = names.iter().map(|name| regex::escape(name)).collect();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    names.join("|")
}

impl Rules {
    /// `skills` are those mycli has, `workers` the agents of Claude Code.
    pub fn new(old: Vec<String>, new: String, skills: &[String], workers: &[String]) -> Self {
        let mut model = Vec::new();
        let mut rule = |name, pattern: &str, meaning| model.push(Rule { name, pattern: regex(pattern), meaning });
        rule("ToolSearch", r"ToolSearch|(?i:deferred tools?)|(?i:load (the )?(mcp )?(tools?|schemas?) (schemas? )?(with|before))",
            "mycli has no deferred tools: every tool is loaded from the start. Remove the loading step and keep everything else, for example what to do when a server does not answer.");
        rule("events that arrive", r"(?i)\b(watch(es)?|monitors?|events?)\b[^.\n]*\b(notifications?|notif(y|ies)|wakes?|expiry|expires?|re-invoke[sd]?)\b|\bas (they|events) arrive\b",
            "Events do not arrive by themselves in mycli. After a watch was started, BackgroundWait has to be called with its task ID to get the next event, and again for each further one. A watch ends after its `timeout`, at most 24 hours.");
        rule("AskUserQuestion", r"AskUserQuestion", "There is no question tool. Ask the user in the answer and end the turn; the reply comes as the next message.");
        rule("SendMessage", r"SendMessage|(?i:message (the|a|your) (worker|sub-?agent|teammate))",
            "A helper cannot be messaged. Start a new helper with the Agent tool and put what is known by now into its job.");
        rule("run_in_background", r"run_in_background", "Bash has no such option. A command for the background is started with BackgroundStart; BackgroundWait waits for its end.");
        rule("plan mode or schedule", r"\b(EnterPlanMode|ExitPlanMode|EnterWorktree|ExitWorktree|ScheduleWakeup|Cron(Create|List|Delete)|RemoteTrigger|PushNotification)\b",
            "mycli does not have this. Say what to do without it: write the plan in the answer, or do the check now. Do not invent a tool.");
        rule("another editor tool", r"\b(NotebookEdit|MultiEdit|NotebookRead|LSP)\b", "mycli does not have this tool. Use Read, Edit or Write.");
        let mut worker = r"subagent_type|\bccpr:[\w-]+|\b(Agent|Task) list\b|(?i:\b(haiku|sonnet|opus) (sub-?)?agents?\b)|\b(Agent|Task)\([^)]".to_string();
        if !workers.is_empty() { worker.push_str(&format!(r"|\b({})\b", any_of(workers))); }
        rule("named worker", &worker,
            "mycli has one kind of helper, started with the Agent tool: `description` and `prompt`. No types, names or models to choose. It knows nothing of the conversation, so its job must hold all it needs. It has only Read, Write and Bash: work with MCP tools is done directly in the main thread, never by a helper and never with BackgroundStart, which runs shell commands only.");

        let fixes = [
            (r"`mcp__([A-Za-z0-9-]+)__\*`(?: tools?\b)?", "the `$1` MCP tools", None),
            (r"\bmcp__([A-Za-z0-9-]+)__\*(?: tools?\b)?", "$1 MCP tools", None),
            (r"Bash(?: tool)?(?: with)? `run_in_background(?:\s*[=:]\s*true)?`", "`BackgroundStart`", Some(Term::Background)),
            (r"\b(TaskStop|KillShell|KillBash)\b", "BackgroundStop", Some(Term::Background)),
            (r"\b(TaskOutput|BashOutput)\b", "BackgroundOutput", Some(Term::Background)),
            (r"\b(TaskCreate|TaskUpdate|TaskList|TaskGet)\b", "TodoWrite", None),
            (r"\bTask tool\b", "Agent tool", Some(Term::Helper)),
            (r"\b[Ss]ub-?agents\b", "helpers", Some(Term::Helper)),
            (r"\b[Ss]ub-?agent\b", "helper", Some(Term::Helper)),
            (r"\bClaude Code\b", "mycli", None),
        ].map(|(pattern, to, term)| (regex(pattern), to.to_string(), term)).into();
        let mut old = old;
        old.sort_by_key(|dir| std::cmp::Reverse(dir.len()));
        Self {
            model, fixes, folder: (old, new),
            // Not a path like /name/x, and not a part of one.
            skills: (!skills.is_empty()).then(|| regex(&format!(r"(^|[^\w/.~<-])/({})($|[^\w/.-]|[.](?:\s|$))", any_of(skills)))),
            mcp: regex(r"\bmcp__([A-Za-z0-9-]+(?:_[A-Za-z0-9-]+)*)__([A-Za-z]\w*)"),
            mcp_all: regex(r"\bmcp__([A-Za-z0-9-]+)__"),
            call: regex(r"(?s)\bMonitor\((.*)\)"),
            watch: regex(r"(\w+ )?\bMonitor(s?)\b"),
        }
    }

    pub fn fix(&self, text: &str) -> Fixed {
        let mut out = Fixed::default();
        let mut text = text.to_string();
        for old in &self.folder.0 { text = text.replace(old, &self.folder.1); }
        for found in self.mcp_all.captures_iter(&text) { out.servers.insert(found[1].to_string()); }
        for found in self.mcp.captures_iter(&text) { out.tools.insert(found[2].to_string()); }
        text = self.mcp.replace_all(&text, "$2").into_owned();
        for (pattern, to, term) in &self.fixes {
            if !pattern.is_match(&text) { continue; }
            out.terms.extend(*term);
            text = pattern.replace_all(&text, to.as_str()).into_owned();
        }
        if let Some(skills) = &self.skills { text = skills.replace_all(&text, "$1/skill $2$3").into_owned(); }
        if self.call.is_match(&text) {
            out.terms.insert(Term::Watch);
            text = self.call.replace(&text, |call: &Captures<'_>| {
                let args = regex(r"\btimeout_ms\s*=").replace_all(&call[1], "timeout=").into_owned();
                let args = regex(r"\s*\bpersistent\s*=\s*(true|false)\s*,?").replace_all(&args, "").into_owned();
                format!("BackgroundStart({})\nBackgroundWait(id=\"<task id>\", pattern=\".\")", args.trim_end().trim_end_matches(','))
            }).into_owned();
        }
        let before = text.clone();
        text = self.watch.replace_all(&before, |found: &Captures<'_>| {
            let word = found.get(1).map_or("", |m| m.as_str());
            if OTHER_MONITORS.contains(&word.trim()) { return found[0].to_string(); }
            out.terms.insert(Term::Watch);
            let whole = found.get(0).map_or(0, |m| m.start());
            // The first word keeps its capital.
            let first = word.is_empty() && !before[..whole].chars().any(char::is_alphanumeric);
            format!("{word}{}{}", if first { "Watch" } else { "watch" }, if found[2].is_empty() { "" } else { "es" })
        }).into_owned();
        out.text = text;
        out
    }

    /// What is still foreign in `text`.
    pub fn find(&self, text: &str) -> Vec<&Rule> {
        self.model.iter().filter(|rule| rule.pattern.is_match(text)).collect()
    }

    /// A name of a model or worker, which a translation leaves out.
    pub fn is_name(&self, token: &str) -> bool {
        static NAMES: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| regex(r"(?i)\b(claude|haiku|sonnet|opus|ccpr|codex)\b"));
        NAMES.is_match(token)
    }

    /// The new folder of the skill, which may appear in a translation.
    pub fn folder(&self) -> &str { &self.folder.1 }
}

#[cfg(test)]
pub fn sample() -> Rules {
    Rules::new(vec!["/old/.claude/skills/build".into()], "/new/build".into(), &["deploy_all".into(), "deploy".into()], &["log-worker".into()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_changes_what_has_one_answer() {
        let rules = sample();
        for (old, new) in [
            ("`mcp__cve-lookup__cve_search(live=false)` then mcp__my_srv__get_x", "`cve_search(live=false)` then get_x"),
            ("Caido MCP (`mcp__caido__*`), Burp", "Caido MCP (the `caido` MCP tools), Burp"),
            ("lane: `mcp__zword__*` tools (load)", "lane: the `zword` MCP tools (load)"),
            ("SKILL=/old/.claude/skills/build  # x", "SKILL=/new/build  # x"),
            ("Arm the **recon event Monitor** and other Monitors.", "Arm the **recon event watch** and other watches."),
            ("- Monitor the log", "- Watch the log"),
            ("Open Process Monitor or Performance Monitor", "Open Process Monitor or Performance Monitor"),
            ("Stop it with `TaskStop`.", "Stop it with `BackgroundStop`."),
            ("One completion → Bash `run_in_background`. Go", "One completion → `BackgroundStart`. Go"),
            ("continue with `/deploy <Box> mode=x`, /deploy_all.", "continue with `/skill deploy <Box> mode=x`, /skill deploy_all."),
            ("see /opt/deploy and /deploy/x and a/deploy", "see /opt/deploy and /deploy/x and a/deploy"),
            ("delegate to sub-agents, a Subagent", "delegate to helpers, a helper"),
        ] { assert_eq!(rules.fix(old).text, new); }
        let fixed = rules.fix("mcp__a__b mcp__c-d__e with a Monitor");
        assert_eq!((fixed.servers.into_iter().collect::<Vec<_>>(), fixed.terms.into_iter().collect::<Vec<_>>()), (vec!["a".to_string(), "c-d".into()], vec![Term::Watch]));
    }

    #[test]
    fn a_monitor_call_becomes_start_and_wait() {
        let old = "```text\nMonitor(description=\"events (all)\", timeout_ms=1800000, persistent=true,\n  command=\"tail -F <w>/a.jsonl | awk '{print $0; f()}'\")\n```";
        assert_eq!(sample().fix(old).text, "```text\nBackgroundStart(description=\"events (all)\", timeout=1800000,\n  command=\"tail -F <w>/a.jsonl | awk '{print $0; f()}'\")\nBackgroundWait(id=\"<task id>\", pattern=\".\")\n```");
    }

    #[test]
    fn the_rest_is_found_and_ordinary_text_is_not() {
        let rules = sample();
        let names = |text: &str| rules.find(&rules.fix(text).text).iter().map(|rule| rule.name).collect::<Vec<_>>();
        assert_eq!(names("Load MCP tools with ToolSearch before first use."), ["ToolSearch"]);
        assert_eq!(names("Stream each with one Monitor so events arrive as notifications."), ["events that arrive"]);
        assert_eq!(names("Give it to `ccpr:ds-t0-flash`, else a haiku/sonnet agent."), ["named worker"]);
        assert_eq!(names("spawn log-worker"), ["named worker"]);
        for text in ["Run the event loop.", "Use the Agent tool for it.", "Arm the Monitor on `x`.", "The event ID 4624", "notify the user", "Read the task list"] {
            assert_eq!(names(text), Vec::<&str>::new(), "{text}");
        }
    }
}
