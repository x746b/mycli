//! Show a resumed conversation the way it looked when it took place.

use crate::blocks::{Block, Todo};
use crate::transcript::{self, block};
use crate::ui::{DIM, PROMPT, RESET, YELLOW};
use cersei_types::{ContentBlock, Message, Role, ToolResultContent};
use serde_json::Value;

/// Longer prompts are mostly pasted text or the instructions of a skill.
const PROMPT_LINES: usize = 30;
/// What the agent adds to an answer that was stopped.
const INTERRUPTED: &str = "\n[Response interrupted]";

/// Print `messages`, which is what the model knows. After `/compact` the older
/// part is a summary, and that is said instead of shown.
pub fn show(messages: &[Message]) {
    if messages.is_empty() || !transcript::interactive() { return; }
    let messages: Vec<_> = messages.iter().map(|message| (message.role == Role::User, message.content_blocks())).collect();
    let mut calls: Vec<(&str, &str, &Value)> = Vec::new();
    let mut todos = Vec::new();
    let mut began = false;
    for (from_user, blocks) in &messages {
        for content in blocks {
            match content {
                ContentBlock::Text { text } if *from_user => {
                    if text.starts_with("<context_summary>") {
                        block(Block::Text(format!("\n  {DIM}… the conversation before this was compacted to a summary{RESET}\n")));
                        continue;
                    }
                    if let Some(text) = text.strip_prefix(cersei_agent::STEERING_NOTE) {
                        block(Block::Steering(text.into()));
                        continue;
                    }
                    if std::mem::replace(&mut began, true) { end_turn(&mut calls, &mut todos); }
                    prompt(text);
                }
                ContentBlock::Text { text } => answer(text),
                ContentBlock::Thinking { thinking, .. } if !thinking.trim().is_empty() => {
                    block(Block::Thought { text: thinking.trim_matches('\n').into(), secs: None });
                }
                ContentBlock::ToolUse { id, name, input } => calls.push((id, name, input)),
                ContentBlock::ToolResult { tool_use_id, content, is_error } => {
                    let Some(at) = calls.iter().position(|(id, ..)| id == tool_use_id) else { continue };
                    let (_, name, input) = calls.remove(at);
                    let is_error = is_error.unwrap_or(false);
                    if name == crate::render::TODO_TOOL && !is_error { todos = Todo::list(input); continue; }
                    let result = match content {
                        ToolResultContent::Text(text) => text.clone(),
                        ToolResultContent::Blocks(blocks) => blocks.iter()
                            .filter_map(|b| if let ContentBlock::Text { text } = b { Some(text.as_str()) } else { None })
                            .collect::<Vec<_>>().join("\n"),
                    };
                    // So that Ctrl+T works for these, too.
                    crate::output_view::record(name, &result, None, is_error, std::time::Duration::ZERO);
                    block(Block::tool_call(name, input));
                    block(if name == cersei_agent::agent_tool::NAME && !is_error {
                        Block::helper_report(&result, None, None)
                    } else {
                        Block::tool_result(name, &result, is_error, None)
                    });
                }
                _ => {}
            }
        }
    }
    let open = if todos.iter().all(Todo::done) { Vec::new() } else { todos.clone() };
    end_turn(&mut calls, &mut todos);
    transcript::todos(open);
}

/// A prompt of the user in its frame.
pub fn prompt(text: &str) {
    let text = crate::output_view::safe_text(text.trim_end());
    let more = text.lines().count().saturating_sub(PROMPT_LINES);
    let mut shown: String = text.lines().take(PROMPT_LINES).collect::<Vec<_>>().join("\n");
    if more > 0 { shown.push_str(&format!("\n{DIM}… +{more} line{}{RESET}", if more == 1 { "" } else { "s" })); }
    block(Block::Rule { gap: true });
    block(Block::Text(format!("{PROMPT}{shown}\n")));
    block(Block::Rule { gap: false });
}

fn answer(text: &str) {
    let (text, stopped) = text.strip_suffix(INTERRUPTED).map_or((text, false), |text| (text, true));
    if !text.trim().is_empty() {
        // Without the last newline the next output would continue its line.
        block(Block::Answer { text: format!("{}\n", text.trim_matches('\n')), first: true });
    }
    if stopped { block(Block::Text(format!("\n  {YELLOW}✘ interrupted{RESET}\n"))); }
}

/// Calls without a result were stopped; the to-do list closes a turn.
fn end_turn(calls: &mut Vec<(&str, &str, &Value)>, todos: &mut Vec<Todo>) {
    for (_, name, input) in calls.drain(..) { block(Block::tool_call(name, input)); }
    if !todos.is_empty() { block(Block::Todos(std::mem::take(todos))); }
    block(Block::Text("\n".into()));
}
