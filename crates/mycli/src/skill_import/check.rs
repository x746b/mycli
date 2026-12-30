//! Checks an answer of the model without understanding it: nothing lost,
//! nothing made up, nothing foreign left.

use super::rules::Rules;
use super::units::{Kind, Unit};
use regex::Regex;
use std::sync::LazyLock;

/// Tools a skill may name, besides those of MCP servers.
pub const TOOLS: [&str; 16] = ["Read", "Write", "Bash", "Edit", "Glob", "Grep", "TodoWrite", "Agent", "WebSearch", "WebFetch", "Skill",
    "BackgroundStart", "BackgroundList", "BackgroundOutput", "BackgroundWait", "BackgroundStop"];
/// Their arguments and words that go with them.
const WORDS: [&str; 14] = ["id", "pattern", "timeout", "command", "description", "prompt", "task", "ID", "unsandboxed", "reason", "mycli", "true", "false", "todos"];

/// An answer in the form the instructions ask for.
#[derive(Debug, PartialEq)]
pub enum Answer {
    Text { text: String, dropped: Vec<(String, String)> },
    Unchanged(String),
}

pub fn parse(answer: &str) -> Result<Answer, String> {
    let inside = |tag: &str| -> Option<&str> {
        let start = answer.rfind(&format!("<{tag}>"))? + tag.len() + 2;
        let end = answer[start..].find(&format!("</{tag}>"))? + start;
        Some(&answer[start..end])
    };
    if let Some(text) = inside("translated") {
        let dropped = inside("dropped").unwrap_or("").lines().filter_map(|line| {
            let (what, why) = line.trim().trim_start_matches("- ").split_once(" :: ")?;
            let (what, why) = (what.trim().trim_matches('`'), why.trim());
            (!what.is_empty() && !why.is_empty()).then(|| (what.to_string(), why.to_string()))
        }).collect();
        // Only the line ends next to the tags; the indentation is part of the text.
        let text = text.strip_prefix('\n').unwrap_or(text);
        return Ok(Answer::Text { text: text.trim_end().to_string(), dropped });
    }
    match inside("unchanged").map(str::trim) {
        Some(reason) if !reason.is_empty() => Ok(Answer::Unchanged(reason.into())),
        _ => Err("The answer must have <translated>...</translated>, or <unchanged>reason</unchanged>.".into()),
    }
}

static TOKENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(concat!(
    r"`[^`\n]+`", r"|https?://[^\s)>\]`]+", r"|(?:~|\.{1,2}|\$\w+|<[\w -]+>)?/[\w.*<>{}$/-]*[\w>}*]",
    r"|--?[A-Za-z][\w-]+", r"|\$\{?\w+\}?", r"|<[A-Za-z][\w |-]*>", r"|\b\d[\d.,:/]*\d\b", r"|\b[A-Z][A-Z0-9]*_[A-Z0-9_*]+\b",
    r"|\b[a-z][a-z0-9]*(?:_[a-z0-9]+)+\b")).unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\w.-]*\w").unwrap());
static CAMEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(?:Background|Task|Cron|Todo|Tool|Web|Ask|Send|Notebook|Multi|Enter|Exit)[A-Z]\w+\b").unwrap());
static STRICT: LazyLock<[(&str, Regex); 6]> = LazyLock::new(|| [
    ("never", Regex::new(r"(?i)\bnever\b").unwrap()), ("must", Regex::new(r"(?i)\bmust\b").unwrap()),
    ("only", Regex::new(r"(?i)\bonly\b").unwrap()), ("unless", Regex::new(r"(?i)\bunless\b").unwrap()), ("until/before", Regex::new(r"(?i)\b(until|before)\b").unwrap()), ("not", Regex::new(r"(?i)\b(not|no|don't|doesn't|cannot|can't|without|isn't|aren't)\b").unwrap())]);

/// Commands, paths, numbers and names that must survive.
pub fn tokens(text: &str, rules: &Rules) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for found in TOKENS.find_iter(text) {
        let token = found.as_str().trim_matches('`');
        if rules.find(token).is_empty() && !rules.is_name(token) && !out.iter().any(|known| known == token) { out.push(token.into()); }
    }
    out
}

/// Told to the model, before and after a mistake.
pub const MCP: &str = "This passage is about MCP tools. Helpers and BackgroundStart cannot use them. Say that the main thread calls them directly, several in one answer if they are independent.";
/// Whether `text` gives work to a helper.
pub fn delegates(text: &str) -> bool { WORKER.is_match(&NO_WORKER.replace_all(text, "")) }
static WORKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bhelpers?\b|\bAgent\b|BackgroundStart").unwrap());
static NO_WORKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(never|not|no|without)\b[^.,;:|\n]{0,40}").unwrap());

/// Sentences of `text` that no rule is about. They have no reason to change.
pub fn untouched(text: &str, rules: &Rules) -> Vec<String> {
    static END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[.!?;](?:\*\*|[)`])*\s+|\n\s*\n|\s+→\s+|\s\|\s").unwrap());
    let mut from = 0;
    let mut out = Vec::new();
    for to in END.find_iter(text).map(|end| end.end()).chain([text.len()]) {
        if ["e.g.", "i.e.", "etc.", "vs."].iter().any(|short| text[from..to].trim_end().ends_with(short)) && to < text.len() { continue; }
        let sentence = flat(&text[from..to]);
        let sentence = sentence.trim_matches(|c: char| c == '|' || c == '→' || c.is_whitespace());
        if sentence.split(' ').count() > 3 && rules.find(&text[from..to]).is_empty() { out.push(sentence.to_string()); }
        from = to;
    }
    out
}

fn flat(text: &str) -> String { text.split_whitespace().collect::<Vec<_>>().join(" ") }

fn marker(line: &str) -> &str {
    static MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(#+ |\s*(?:[-*+]|\d+[.)])\s+|\s*\|)?\s*").unwrap());
    MARKER.find(line).map_or("", |found| found.as_str())
}

fn cells(row: &str) -> usize { row.replace("\\|", "").matches('|').count() }

/// Why `new` cannot replace `old`. `known` is everything the model may take
/// names from: the skill and the rules it was given.
/// With `mcp` the passage is about MCP tools, which only the main thread has.
pub fn problems(old: &Unit, new: &str, dropped: &[(String, String)], known: &str, mcp: bool, rules: &Rules) -> Vec<String> {
    let mut out = Vec::new();
    if new.trim().is_empty() { return vec!["The text is empty.".into()]; }
    let plain = |text: &str| text.replace(['`', '*'], "");
    let bare = plain(new);

    // What was there, word for word, and is no path or address.
    let excused: Vec<String> = dropped.iter().filter(|(what, _)| old.text.contains(what.as_str()))
        .flat_map(|(what, _)| tokens(what, rules).into_iter().chain([what.clone()])).filter(|token| !token.contains('/')).collect();
    let lost: Vec<_> = tokens(&old.text, rules).into_iter()
        .filter(|token| !new.contains(token.as_str()) && !bare.contains(&plain(token)))
        .filter(|token| !excused.contains(token)).collect();
    if !lost.is_empty() { out.push(format!("Missing, though not listed in <dropped>: {}", lost.join(" , "))); }
    let flat_new = flat(new);
    // A rule may be about the passage as a whole; then there is no such sentence.
    for sentence in untouched(&old.text, rules) {
        // "Never for shell commands." after a worker that is gone.
        if mcp && sentence.split(' ').count() < 6 && STRICT[0].1.is_match(&sentence) { continue; }
        if !flat_new.contains(&sentence) { out.push(format!("This part has nothing to do with the rules and must stay word for word: {sentence}")); }
    }
    if dropped.len() > 6 { out.push("Too much was dropped. Keep what still makes sense.".into()); }
    for (what, _) in dropped {
        // A description instead of a quote excuses nothing, and harms nothing.
        if !old.text.contains(what.as_str()) { continue; }
        if what.contains('/') && rules.find(what).is_empty() { out.push(format!("A path or address must not be dropped: {what}")); }
        else if new.contains(what.as_str()) { out.push(format!("<dropped> names something that is still there: {what}")); }
    }

    let mut invented: Vec<String> = Vec::new();
    for token in tokens(new, rules) {
        if known.contains(&token) || TOOLS.contains(&token.as_str()) { continue; }
        for word in WORD.find_iter(&token).map(|word| word.as_str()) {
            let fine = word.len() < 2 || known.contains(word) || TOOLS.contains(&word) || WORDS.contains(&word);
            if !fine && !invented.iter().any(|known| known == word) { invented.push(word.into()); }
        }
    }
    if !invented.is_empty() { out.push(format!("Not in the original: {}", invented.join(" , "))); }
    let unknown: Vec<_> = CAMEL.find_iter(new).map(|name| name.as_str()).filter(|name| !TOOLS.contains(name) && !old.text.contains(name)).collect();
    if !unknown.is_empty() { out.push(format!("mycli has no tool named {}", unknown.join(", "))); }
    for rule in rules.find(new) { out.push(format!("Still written for Claude Code ({}). {}", rule.name, rule.meaning)); }

    for (word, pattern) in STRICT.iter() {
        let (before, after) = (pattern.find_iter(&old.text).count(), pattern.find_iter(new).count());
        // "Not" has many forms, and a removed step takes its own along.
        // "Only for slow MCP calls" was about a worker that is gone.
        let gone: usize = dropped.iter().filter(|(what, _)| old.text.contains(what.as_str())).map(|(what, _)| pattern.find_iter(what).count()).sum();
        let allowed = usize::from(*word == "not" || *word == "only" && mcp) + gone;
        if after + allowed < before { out.push(format!("A rule got weaker: \"{word}\" was there {before} times, now {after}.")); }
    }

    if mcp && delegates(new) { out.push(MCP.into()); }

    let (first, start) = (old.text.lines().next().unwrap_or(""), new.lines().next().unwrap_or(""));
    if marker(first) != marker(start) { out.push(format!("The first line must begin exactly like the original: {:?}", marker(first))); }
    match old.kind {
        Kind::Row if new.lines().count() != 1 || cells(new) != cells(&old.text) => out.push(format!("This is one table row with {} \"|\"; the answer must be, too.", cells(&old.text))),
        Kind::Heading if new.lines().count() != 1 => out.push("This is a heading; answer with one line.".into()),
        Kind::Item | Kind::Text if new.contains("\n\n") => out.push("Do not add blank lines.".into()),
        _ => {}
    }
    if old.text.matches("```").count() != new.matches("```").count() { out.push("The number of code fences changed.".into()); }

    let (before, after) = (old.text.split_whitespace().count(), new.split_whitespace().count());
    if after > before * 5 / 2 + 40 { out.push(format!("Too long: {after} words instead of {before}. Change only what the rules name.")); }
    if after * 5 / 2 + 8 < before { out.push(format!("Too short: {after} words instead of {before}. Do not summarize.")); }
    out
}

#[cfg(test)]
mod tests {
    use super::super::{rules::sample, units};
    use super::*;

    fn check(old: &str, answer: &str) -> Vec<String> {
        let rules = sample();
        let unit = units::split(old, 1).remove(0);
        let Ok(Answer::Text { text, dropped }) = parse(answer) else { panic!("{answer}") };
        problems(&unit, &text, &dropped, &format!("{old} more/of/it.txt"), old.contains("MCP"), &rules)
    }
    const OLD: &str = "3. Load `get_issue` with ToolSearch(\"select:get_issue\"), then read issue 4711 in `out/log.txt`. Never skip --all, and only once.";

    #[test]
    fn a_good_answer_passes() {
        assert_eq!(check(OLD, "Sure.\n<translated>\n3. Read issue 4711 with `get_issue` in `out/log.txt`. Never skip --all, and only once.\n</translated>"), Vec::<String>::new());
        assert_eq!(check("Load tools with ToolSearch once (`max_results`), then go.", "<translated>All tools are loaded, go.</translated><dropped>\n- `max_results` :: belongs to ToolSearch\n</dropped>"), Vec::<String>::new());
        assert_eq!(check("| Stream | Bash `run_in_background` | x |", "<translated>| Stream | `BackgroundStart`, then `BackgroundWait(id, pattern=\"x\")` | x |</translated>"), Vec::<String>::new());
    }

    #[test]
    fn every_kind_of_damage_is_named() {
        let text = |text: &str| format!("<translated>{text}</translated>");
        for (answer, says) in [
            ("3. Read issue with `get_issue` in `out/log.txt`. Never skip --all, and only once.", "4711"),
            ("3. Read issue 4711 with `get_issue` in `out/log.txt`. Do skip --all, and only once.", "\"never\""),
            ("3. Read issue 4711 with `get_issue` in `out/log.txt` and `/etc/shadow`. Never skip --all, and only once.", "shadow"),
            ("3. Read issue 4711 with `get_issue` in `out/log.txt` with BackgroundPoll. Never skip --all, and only once.", "BackgroundPoll"),
            ("3. ToolSearch `get_issue`, read issue 4711 in `out/log.txt`. Never skip --all, and only once.", "Still written"),
            ("Read issue 4711 with `get_issue` in `out/log.txt`. Never skip --all, and only once.", "begin exactly"),
            ("3. `get_issue` 4711 `out/log.txt` never only --all", ""),
        ] {
            let found = check(OLD, &text(answer)).join("\n");
            assert!(says.is_empty() || found.contains(says), "{answer}: {found}");
        }
        // <dropped> is no way around the checks.
        let links = "Load with ToolSearch, then fetch https://a.example/v1 and /etc/x.conf, never twice.";
        for dropped in ["https :: unused", "https://a.example/v1 :: unused", "removed https://a.example/v1 /etc/x.conf :: unused"] {
            let found = check(links, &format!("{}<dropped>\n{dropped}\n</dropped>", text("Fetch it.")))
                .join("");
            assert!(found.contains("a.example/v1") && found.contains("\"never\""), "{dropped}: {found}");
        }
        assert!(check("| a | b ToolSearch |", &text("| a |")).join("").contains("table row"));
        // A helper cannot do this, however well it reads.
        let slow = "- **Haiku agents**: ONLY for slow MCP calls (e.g. registry_search). Never for shell commands.";
        assert!(check(slow, &text("- **Helpers**: ONLY for slow MCP calls (e.g. registry_search). Never for shell commands.")).join("").contains("main thread"));
        assert_eq!(check(slow, &text("- **Slow MCP calls** (e.g. registry_search): directly in the main thread, never by a helper. Never for shell commands.")), Vec::<String>::new());
        assert_eq!(check(slow, &text("- **Slow MCP calls** (e.g. registry_search): directly in the main thread, never by a helper.")), Vec::<String>::new());
        // Names of models and workers may go without a word.
        assert_eq!(check("Hand the triage to `ccpr:ds-t0-flash` (a `claude-hub` session), otherwise a haiku/sonnet agent.", &text("Hand the triage to a helper.")), Vec::<String>::new());
        assert!(parse("Here is the text: 3. Read").is_err() && parse("<unchanged></unchanged>").is_err());
        assert_eq!(parse("<unchanged>a program's name</unchanged>"), Ok(Answer::Unchanged("a program's name".into())));
    }

    #[test]
    fn indentation_is_kept() {
        assert_eq!(parse("<translated>\n   - x\n</translated>"), Ok(Answer::Text { text: "   - x".into(), dropped: vec![] }));
    }
}
