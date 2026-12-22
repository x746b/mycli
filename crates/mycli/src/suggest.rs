//! The next prompt, suggested in grey on the empty input line.
//!
//! After an answer the model is asked, beside the conversation, what the user
//! may write next. Tab puts that on the input line; nothing is ever sent by
//! itself. Typing or sending something ends a request that is still running.

use parking_lot::Mutex;

const QUESTION: &str = "Predict the next message I will send you. Judge from what I asked for so far and what is still open, \
and write it the way I write. One line, at most 12 words, no quotes, no explanation. It is a request or reply from me to you, \
never an answer from you. Do not call tools. If nothing is likely, write NONE.";

static CURRENT: Mutex<Option<String>> = Mutex::new(None);
static REQUEST: Mutex<Option<tokio::task::AbortHandle>> = Mutex::new(None);

/// Ask for a suggestion in the background.
pub fn ask(agent: &cersei::Agent, reasoning: (Option<String>, Option<bool>)) {
    forget();
    let answer = agent.aside(QUESTION, 60, reasoning);
    let task = tokio::spawn(async move {
        let text = tokio::time::timeout(std::time::Duration::from_secs(15), answer).await;
        if let Some(text) = text.ok().and_then(Result::ok).and_then(|text| clean(&text)) {
            *CURRENT.lock() = Some(text.clone());
            crate::transcript::suggested(&text);
        }
    });
    *REQUEST.lock() = Some(task.abort_handle());
}

/// The user is busy with something else.
pub fn cancel() {
    if let Some(request) = REQUEST.lock().take() { request.abort(); }
}

pub fn forget() {
    cancel();
    *CURRENT.lock() = None;
}

pub fn current() -> Option<String> { CURRENT.lock().clone() }

/// One plain line, or nothing.
fn clean(answer: &str) -> Option<String> {
    let line = crate::output_view::safe_text(answer);
    let line = line.lines().map(str::trim).find(|line| !line.is_empty())?;
    let line = line.trim_matches(|c| "\"'`*“”›>".contains(c) || char::is_whitespace(c));
    // Text direction marks could make a line look like something else.
    let odd = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}');
    let usable = !line.is_empty() && line.chars().count() <= 120 && !line.contains(['<', '{']) && !line.contains(odd)
        && !line.trim_end_matches('.').eq_ignore_ascii_case("none") && !line.starts_with(['/', '!']);
    usable.then(|| line.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_short_plain_line_is_offered() {
        for (answer, line) in [("\n\"add tests\"\nBecause ...", "add tests"), ("› run it", "run it"), ("  ok, now step 2 ", "ok, now step 2")] {
            assert_eq!(clean(answer).as_deref(), Some(line));
        }
        for answer in ["", "NONE", "None.", "<tool_call>", "{\"a\": 1}", "/quit", "!rm x", "a\u{202e}b", &"long ".repeat(40)] {
            assert_eq!(clean(answer), None, "{answer:?}");
        }
    }
}
