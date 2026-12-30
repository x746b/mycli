//! Cuts Markdown into the smallest pieces that can be reworded alone.

use regex::Regex;
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq)]
pub enum Kind { Blank, Heading, Item, Row, Fence, Text }

#[derive(Debug, Clone)]
pub struct Unit {
    pub kind: Kind,
    /// Without the line end of its last line.
    pub text: String,
    /// First line in the file, from 1.
    pub line: usize,
    /// The headings above it.
    pub section: String,
}

static ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*([-*+]|\d+[.)])\s").unwrap());

/// Without indentation and quote marks.
fn quoted(line: &str) -> &str { line.trim_start_matches(|c: char| c.is_whitespace() || c == '>') }

fn depth(line: &str) -> usize { line[..line.len() - quoted(line).len()].matches('>').count() }

/// The marker that opens or closes a code fence: the character and how many.
fn fence(line: &str) -> Option<(char, usize)> {
    let line = quoted(line);
    let mark = line.chars().next().filter(|c| "`~".contains(*c))?;
    let count = line.chars().take_while(|c| *c == mark).count();
    // ```code``` on one line opens nothing.
    (count >= 3 && !(mark == '`' && line[count..].contains('`'))).then_some((mark, count))
}

/// The header, which is YAML, and the rest. Both keep every byte.
pub fn split_header(text: &str) -> (&str, &str) {
    let start = if text.starts_with("---\n") { 4 } else if text.starts_with("---\r\n") { 5 } else { return ("", text); };
    let mut at = start;
    for line in text[start..].split_inclusive('\n') {
        at += line.len();
        if line.trim_end() == "---" { return text.split_at(at); }
    }
    ("", text)
}

/// `first` is the line number of the first line of `text`.
pub fn split(text: &str, first: usize) -> Vec<Unit> {
    let mut units: Vec<Unit> = Vec::new();
    // The fence that is open, and how deep in quotes.
    let mut open: Option<((char, usize), usize)> = None;
    let mut headings: Vec<(usize, String)> = Vec::new();
    for (at, line) in text.split('\n').enumerate() {
        let trimmed = line.trim_start();
        let mark = fence(line);
        let kind = if open.is_some() || mark.is_some() { Kind::Fence }
            else if trimmed.is_empty() { Kind::Blank }
            else if line.starts_with('#') { Kind::Heading }
            else if ITEM.is_match(line) { Kind::Item }
            else if trimmed.starts_with('|') { Kind::Row }
            else { Kind::Text };
        let joins = match &kind {
            Kind::Fence => open.is_some(),
            // A line below an item or a paragraph goes on with it.
            Kind::Text => units.last().is_some_and(|unit| matches!(unit.kind, Kind::Item | Kind::Text)),
            _ => false,
        };
        match (open, mark) {
            (None, Some(mark)) => open = Some((mark, depth(line))),
            (Some(((c, n), quotes)), Some((mark, count))) if quotes == depth(line) && c == mark && count >= n && quoted(line).trim_end().chars().all(|x| x == c) => open = None,
            _ => {}
        }
        if joins {
            if let Some(unit) = units.last_mut() { unit.text.push('\n'); unit.text.push_str(line); }
            continue;
        }
        if kind == Kind::Heading {
            let level = line.chars().take_while(|c| *c == '#').count();
            headings.retain(|(other, _)| *other < level);
            headings.push((level, line.trim_start_matches('#').trim().to_string()));
        }
        let section = headings.iter().map(|(_, text)| text.as_str()).collect::<Vec<_>>().join(" > ");
        units.push(Unit { kind, text: line.into(), line: first + at, section });
    }
    units
}

pub fn join(units: &[Unit]) -> String {
    units.iter().map(|unit| unit.text.as_str()).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "Intro line\nsecond line\n\n## A\n\n1. first\n   goes on\n   - nested\n2. second\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```sh\n# no heading\n\n- no item\n```\n### B\nafter";

    #[test]
    fn pieces_are_small_and_nothing_is_lost() {
        let units = split(TEXT, 5);
        assert_eq!(join(&units), TEXT);
        let of = |kind| units.iter().filter(|u| u.kind == kind).map(|u| u.text.as_str()).collect::<Vec<_>>();
        assert_eq!(of(Kind::Item), ["1. first\n   goes on", "   - nested", "2. second"]);
        assert_eq!(of(Kind::Row).len(), 3);
        assert_eq!(of(Kind::Fence), ["```sh\n# no heading\n\n- no item\n```"]);
        assert_eq!(of(Kind::Heading), ["## A", "### B"]);
        let last = units.last().unwrap();
        assert_eq!((last.section.as_str(), last.line), ("A > B", 25));
        for text in ["", "\n", "a\n", "```\nnever closed\n\n", "a\r\nb"] { assert_eq!(join(&split(text, 1)), text); }
    }

    #[test]
    fn fences_end_in_quotes_and_do_not_begin_in_a_line() {
        let kinds = |text: &str| split(text, 1).into_iter().map(|unit| unit.kind).collect::<Vec<_>>();
        assert_eq!(kinds("> ```sh\n> echo hi\n> ```\n## Next"), [Kind::Fence, Kind::Heading]);
        assert_eq!(kinds("```foo``` is code\n## Next"), [Kind::Text, Kind::Heading]);
        assert_eq!(kinds("```text\n> ```\nfoo\n```\n## Next"), [Kind::Fence, Kind::Heading]);
        assert_eq!(kinds("````md\n```\nx\n```\n````\n## Next"), [Kind::Fence, Kind::Heading]);
    }

    #[test]
    fn the_header_is_kept_apart() {
        assert_eq!(split_header("---\na: 1\n---\nBody"), ("---\na: 1\n---\n", "Body"));
        assert_eq!(split_header("---\r\na: 1\r\n---\r\nBody"), ("---\r\na: 1\r\n---\r\n", "Body"));
        assert_eq!(split_header("Body\n---\n"), ("", "Body\n---\n"));
        assert_eq!(split_header("---\nopen"), ("", "---\nopen"));
    }
}
