//! What the user sends while the model works.
//!
//! Enter queues a prompt for after the turn. Ctrl+X puts it into the agent's
//! inbox, which the model reads before its next step. `/btw` is answered beside
//! the conversation. Nothing here interrupts the model.

use crate::ui::{self, ACCENT, DIM, RESET};
use cersei_agent::Inbox;
use parking_lot::Mutex;
use tokio::sync::mpsc::UnboundedSender;

/// Rows of unsent messages in the live part.
const ROWS: usize = 4;

/// The turn that is running.
struct Turn { inbox: Inbox, questions: UnboundedSender<String> }

static TURN: Mutex<Option<Turn>> = Mutex::new(None);
/// Prompts for after the turn.
static QUEUED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A turn takes messages until this is dropped.
pub struct Open(());
pub fn open(inbox: Inbox, questions: UnboundedSender<String>) -> Open {
    *TURN.lock() = Some(Turn { inbox, questions });
    Open(())
}
impl Drop for Open {
    fn drop(&mut self) {
        // What the model did not get to read comes before what was queued.
        if let Some(turn) = TURN.lock().take() { QUEUED.lock().splice(0..0, turn.inbox.take()); }
    }
}

/// The question in a `/btw` command.
pub fn side_question(text: &str) -> Option<&str> {
    text.strip_prefix("/btw").filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace)).map(str::trim)
}

/// The user sent `text`; `now` with Ctrl+X instead of Enter.
pub fn send(text: &str, now: bool) {
    let text = text.trim();
    let turn = TURN.lock();
    match &*turn {
        Some(turn) if text.is_empty() && now => {
            let mut queued = QUEUED.lock();
            // Commands are for mycli, not for the model.
            let (commands, prompts) = queued.drain(..).partition(|text: &String| text.starts_with('/'));
            *queued = commands;
            for prompt in prompts { turn.inbox.push(prompt); }
        }
        _ if text.is_empty() => {}
        Some(turn) if side_question(text).is_some() => {
            let question = side_question(text).unwrap_or_default();
            // The turn has just ended: ask at the prompt.
            if !question.is_empty() && turn.questions.send(question.into()).is_err() { QUEUED.lock().push(text.into()); }
        }
        Some(turn) if now && !text.starts_with('/') => turn.inbox.push(text.into()),
        _ => QUEUED.lock().push(text.into()),
    }
}

/// Take the last unsent message back.
pub fn recall() -> Option<String> {
    let turn = TURN.lock();
    let last = QUEUED.lock().pop();
    last.or_else(|| turn.as_ref()?.inbox.pop())
}

/// Everything unsent, once the turn is over.
pub fn take() -> Vec<String> { std::mem::take(&mut *QUEUED.lock()) }

/// Keep a question that nobody will answer any more.
pub fn keep_question(question: &str) { QUEUED.lock().push(format!("/btw {question}")); }

/// One line without anything that could move the cursor.
pub fn one_line(text: &str) -> String {
    crate::output_view::safe_text(text).trim().replace('\n', " ⏎ ").replace('\t', " ")
}

/// The unsent messages for the live part.
pub fn rows() -> Vec<String> {
    let turn = TURN.lock();
    let steering = turn.as_ref().map(|turn| turn.inbox.waiting()).unwrap_or_default();
    let queued = QUEUED.lock().clone();
    let all: Vec<(&str, &str, String)> = steering.into_iter().map(|text| (ACCENT, "next step", text))
        .chain(queued.into_iter().map(|text| (DIM, "queued   ", text))).collect();
    let shown = if all.len() > ROWS { ROWS - 1 } else { all.len() };
    let mut rows: Vec<String> = all.iter().take(shown)
        .map(|(color, label, text)| format!("  {color}{label}{RESET}  {}", ui::truncate(&one_line(text), ui::panel_width().saturating_sub(13)))).collect();
    if shown < all.len() { rows.push(format!("  {DIM}… {} more{RESET}", all.len() - shown)); }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test, because the state is shared.
    #[test]
    fn every_message_goes_to_one_place() {
        let (questions, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let inbox = Inbox::default();
        let turn = open(inbox.clone(), questions);
        send("later", false);
        send("/compact", true);
        send("now", true);
        send("/btw how far?", true);
        send("/btw  and now?", false);
        send("/btw", false);
        send("  ", false);
        assert_eq!(inbox.waiting(), ["now"]);
        assert_eq!((asked.try_recv().unwrap(), asked.try_recv().unwrap()), ("how far?".into(), "and now?".into()));
        assert!(asked.try_recv().is_err());
        assert_eq!(rows().len(), 3);

        send("", true);
        assert_eq!(inbox.waiting(), ["now", "later"], "commands stay queued");
        assert_eq!(recall().as_deref(), Some("/compact"));
        assert_eq!(recall().as_deref(), Some("later"));
        send("after", false);
        drop(turn);
        assert_eq!(take(), ["now", "after"], "undelivered messages come first");
        assert!(take().is_empty() && inbox.waiting().is_empty() && recall().is_none());

        send("one\n\x1b[2Jtwo", false);
        let row = ui::strip_ansi(&rows()[0]);
        assert!(row.ends_with("one ⏎ two"), "{row}");
        take();
        assert_eq!(side_question("/btwx y"), None);

        let (questions, asked) = tokio::sync::mpsc::unbounded_channel();
        let turn = open(Inbox::default(), questions);
        drop(asked);
        send("/btw too late", false);
        drop(turn);
        assert_eq!(take(), ["/btw too late"]);
    }
}
