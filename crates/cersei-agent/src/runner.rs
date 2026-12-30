//! Agent runner: the core agentic loop.

use crate::events::{AgentControl, AgentEvent};
use crate::{Agent, AgentOutput, ToolCallRecord};
use cersei_hooks::{HookAction, HookContext, HookEvent};
use cersei_provider::{CompletionRequest, StreamAccumulator};
use cersei_tools::permissions::{PermissionDecision, PermissionRequest};
use cersei_tools::{Tool, ToolContext, ToolResult};
use cersei_types::*;
use futures::StreamExt;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;

// ─── Tool name resolution ────────────────────────────────────────────────────

/// Some local models (e.g. flint) emit tool names in a different case than
/// advertised (`bash` for `Bash`). Rewrite a call to the advertised name when
/// exactly one tool matches case-insensitively, so history, permissions,
/// rendering and dispatch all see the real tool name.
fn resolve_tool_name<'a>(names: impl IntoIterator<Item = &'a str>, requested: &str) -> Option<&'a str> {
    let mut found = None;
    for name in names {
        if name == requested {
            return None;
        }
        if name.eq_ignore_ascii_case(requested) {
            if found.is_some() {
                return None;
            }
            found = Some(name);
        }
    }
    found
}

/// Argument names local models use instead of the advertised ones: flint
/// sends `path` for `file_path` and `old_str`/`new_str` (the common
/// str_replace editor names) for Edit's `old_string`/`new_string`.
const ARG_ALIASES: [(&str, &[&str]); 3] = [
    ("file_path", &["path", "filePath"]),
    ("old_string", &["old_str"]),
    ("new_string", &["new_str"]),
];

/// Rename an alias to its canonical argument only when the tool's schema
/// defines the canonical name but not the alias, the canonical name is absent,
/// and exactly one alias is present. Tools with a real `path` parameter
/// (Glob, Grep) are therefore untouched.
fn canonicalize_arg_names(schema: &serde_json::Value, input: &mut serde_json::Value) {
    let Some(props) = schema.get("properties").and_then(|p| p.as_object()) else { return };
    let Some(fields) = input.as_object_mut() else { return };
    for (canonical, aliases) in ARG_ALIASES {
        if !props.contains_key(canonical) || fields.contains_key(canonical) {
            continue;
        }
        let present: Vec<&str> = aliases
            .iter()
            .copied()
            .filter(|a| !props.contains_key(*a) && fields.get(*a).is_some_and(|v| v.is_string()))
            .collect();
        if let [alias] = present[..] {
            if let Some(value) = fields.remove(alias) {
                fields.insert(canonical.into(), value);
            }
        }
    }
}

/// Convert string scalars to the type the schema declares (`"30000"` for an
/// integer `timeout`). Parsers that miss the schema, e.g. because the model
/// used a different tool-name case, hand every XML argument over as a string.
/// Only exact, lossless parses are converted; anything else is left for the
/// tool to reject.
fn coerce_scalar_types(schema: &serde_json::Value, input: &mut serde_json::Value) {
    let Some(props) = schema.get("properties").and_then(|p| p.as_object()) else { return };
    let Some(fields) = input.as_object_mut() else { return };
    for (key, value) in fields.iter_mut() {
        let Some(text) = value.as_str() else { continue };
        let text = text.trim();
        let ty = props.get(key).and_then(|p| p.get("type")).and_then(|t| t.as_str());
        let coerced = match ty {
            Some("integer") => text.parse::<i64>().ok().map(serde_json::Value::from),
            Some("number") => text
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .and_then(serde_json::Number::from_f64)
                .map(serde_json::Value::Number),
            Some("boolean") => match text {
                "true" | "True" => Some(serde_json::Value::Bool(true)),
                "false" | "False" => Some(serde_json::Value::Bool(false)),
                _ => None,
            },
            _ => None,
        };
        if let Some(coerced) = coerced {
            *value = coerced;
        }
    }
}

#[cfg(test)]
#[test]
fn coerces_string_scalars_to_declared_types_only() {
    use serde_json::json;
    let schema = json!({"properties": {
        "command": {"type": "string"},
        "timeout": {"type": "integer"},
        "ratio": {"type": "number"},
        "replace_all": {"type": "boolean"},
    }});
    let mut input = json!({"command": "123", "timeout": "30000", "ratio": "0.5", "replace_all": "False"});
    coerce_scalar_types(&schema, &mut input);
    assert_eq!(input, json!({"command": "123", "timeout": 30000, "ratio": 0.5, "replace_all": false}));

    // Unparseable or undeclared values are left alone for the tool to reject.
    let mut input = json!({"timeout": "soon", "replace_all": "yes", "extra": "1"});
    coerce_scalar_types(&schema, &mut input);
    assert_eq!(input, json!({"timeout": "soon", "replace_all": "yes", "extra": "1"}));
}

/// Fix common local-model slips in tool calls before anything sees them.
fn canonicalize_tool_calls(message: &mut Message, tools: &[Box<dyn Tool>]) {
    let MessageContent::Blocks(blocks) = &mut message.content else { return };
    for block in blocks {
        if let ContentBlock::ToolUse { name, input, .. } = block {
            if let Some(canonical) = resolve_tool_name(tools.iter().map(|t| t.name()), name) {
                *name = canonical.to_string();
            }
            if let Some(tool) = tools.iter().find(|t| t.name() == name.as_str()) {
                let schema = tool.input_schema();
                canonicalize_arg_names(&schema, input);
                coerce_scalar_types(&schema, input);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn renames_arg_aliases_only_when_schema_lacks_them() {
    use serde_json::json;
    let edit = json!({"properties": {"file_path": {}, "old_string": {}, "new_string": {}}});
    let mut input = json!({"path": "a.txt", "old_str": "x", "new_str": "y"});
    canonicalize_arg_names(&edit, &mut input);
    assert_eq!(input, json!({"file_path": "a.txt", "old_string": "x", "new_string": "y"}));

    let mut input = json!({"filePath": "a.txt", "old_string": "x", "new_str": "y"});
    canonicalize_arg_names(&edit, &mut input);
    assert_eq!(input, json!({"file_path": "a.txt", "old_string": "x", "new_string": "y"}));

    // The canonical name wins; nothing is touched.
    let mut input = json!({"file_path": "a", "path": "b"});
    canonicalize_arg_names(&edit, &mut input);
    assert_eq!(input, json!({"file_path": "a", "path": "b"}));

    // Ambiguous aliases are left for the tool to reject.
    let mut input = json!({"path": "a", "filePath": "b"});
    canonicalize_arg_names(&edit, &mut input);
    assert_eq!(input, json!({"path": "a", "filePath": "b"}));

    // Glob/Grep have a real `path` parameter and no file_path.
    let glob = json!({"properties": {"pattern": {}, "path": {}}});
    let mut input = json!({"pattern": "*", "path": "src"});
    canonicalize_arg_names(&glob, &mut input);
    assert_eq!(input, json!({"pattern": "*", "path": "src"}));
}

#[cfg(test)]
#[test]
fn resolves_tool_names_case_insensitively_only_when_unambiguous() {
    let names = ["Bash", "Read", "Glob"];
    assert_eq!(resolve_tool_name(names, "bash"), Some("Bash"));
    assert_eq!(resolve_tool_name(names, "GLOB"), Some("Glob"));
    assert_eq!(resolve_tool_name(names, "Bash"), None);
    assert_eq!(resolve_tool_name(names, "write"), None);
    assert_eq!(resolve_tool_name(["Foo", "foo"], "FOO"), None);
    assert_eq!(resolve_tool_name(["Foo", "foo"], "foo"), None);
}

/// Spell out the expected and received argument names after a validation
/// error. Bare serde messages ("missing field `new_string`") leave local models
/// guessing at escaping or format problems instead of fixing the call.
fn input_hint(tool_name: &str, schema: &serde_json::Value, input: &serde_json::Value) -> String {
    let required: Vec<&str> = schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|r| r.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    let expected: Vec<String> = schema
        .get("properties")
        .and_then(|p| p.as_object())
        .map(|p| {
            p.keys()
                .map(|k| if required.contains(&k.as_str()) { format!("{k} (required)") } else { k.clone() })
                .collect()
        })
        .unwrap_or_default();
    let sent: Vec<&str> = input
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let missing: Vec<&str> = required.iter().copied().filter(|k| !sent.contains(k)).collect();
    let mut hint = format!(
        "\n{tool_name} takes these top-level arguments: {}.\nYou sent: {}.",
        expected.join(", "),
        if sent.is_empty() { "nothing".to_string() } else { sent.join(", ") },
    );
    if !missing.is_empty() {
        hint.push_str(&format!(" Missing: {}.", missing.join(", ")));
    }
    hint.push_str(" Retry with every required argument in one call.");
    hint
}

#[cfg(test)]
#[test]
fn input_hint_lists_expected_sent_and_missing() {
    use serde_json::json;
    let schema = json!({
        "properties": {"file_path": {}, "old_string": {}, "new_string": {}, "replace_all": {}},
        "required": ["file_path", "old_string", "new_string"],
    });
    let hint = input_hint("Edit", &schema, &json!({"edits": []}));
    assert!(hint.contains("file_path (required)"));
    assert!(hint.contains("replace_all"));
    assert!(hint.contains("You sent: edits."));
    assert!(hint.contains("Missing: file_path, old_string, new_string."));
    let hint = input_hint("Edit", &schema, &json!({"file_path": "a", "old_string": "x"}));
    assert!(hint.contains("Missing: new_string."));
}

// ─── Tool result budget ──────────────────────────────────────────────────────

/// Bound all tool results, including the newest batch, preserving call/result IDs.
pub fn apply_tool_result_budget(messages: &mut [Message], budget_bytes: usize) {
    let mut remaining = budget_bytes;
    for message in messages.iter_mut().rev() {
        if let MessageContent::Blocks(blocks) = &mut message.content {
            let count = blocks.iter().filter(|b| matches!(b, ContentBlock::ToolResult { .. })).count();
            let allowance = remaining.checked_div(count).unwrap_or(0).min(cersei_tools::output::MODEL_OUTPUT_BYTES);
            for block in blocks {
                if let ContentBlock::ToolResult { content, .. } = block {
                    let text = match content {
                        ToolResultContent::Text(text) => text.clone(),
                        ToolResultContent::Blocks(blocks) => serde_json::to_string(blocks).unwrap_or_default(),
                    };
                    let bounded = cersei_tools::output::excerpt(&text, allowance);
                    remaining = remaining.saturating_sub(bounded.len());
                    *content = ToolResultContent::Text(bounded);
                }
            }
        }
    }
}

/// Conservative byte-based input accounting, including schemas and system prompt.
/// Provider tokenizers differ; use one token per serialized UTF-8 byte plus
/// framing headroom instead of the unsafe prose-only chars/4 heuristic.
pub(crate) fn input_size(messages: &[Message], tools: &[ToolDefinition], system: Option<&str>) -> usize {
    serde_json::to_vec(&(messages, tools, system)).map(|v| v.len()).unwrap_or(usize::MAX)
}

#[cfg(test)]
pub(crate) fn fit_request(messages: &mut [Message], tools: &[ToolDefinition], system: Option<&str>,
    window: u64, max_output: u32) -> Result<()> {
    fit_request_measured(messages, tools, system, window, max_output, &Default::default())
}

fn fit_request_measured(messages: &mut [Message], tools: &[ToolDefinition], system: Option<&str>,
    window: u64, max_output: u32, state: &crate::compact::ContextState) -> Result<()> {
    let budget = window.saturating_sub(max_output as u64).saturating_sub(1024);
    let mut allowance = input_size(messages, tools, system);
    while state.estimate(input_size(messages, tools, system)) > budget && allowance > 0 {
        allowance /= 2;
        apply_tool_result_budget(messages, allowance);
    }
    let size = state.estimate(input_size(messages, tools, system));
    if size > budget {
        return Err(CerseiError::Config(format!(
            "Input exceeds conservative context budget (~{size} tokens, {budget} available after reserving {max_output} output tokens and framing). Try /compact, shorten the prompt, reduce max_tokens, or configure the model's actual context_window. No request sent."
        )));
    }
    Ok(())
}

async fn execute_cancellable(tool: &dyn cersei_tools::Tool, id: &str, input: serde_json::Value,
    ctx: &ToolContext, cancel: &tokio_util::sync::CancellationToken) -> ToolResult {
    tokio::select! {
        _ = cancel.cancelled() => ToolResult::error("Tool execution cancelled"),
        result = tool.execute_call(id, input, ctx) => result,
    }
}

/// Id, name, input, result and how long it took.
type FinishedCall = (String, String, serde_json::Value, ToolResult, std::time::Duration);

/// Run one tool call: permission, hooks, the tool itself.
async fn run_tool(agent: &Agent, tool_ctx: &ToolContext, turn: u32, cost: f64,
    tool_id: &str, tool_name: &str, tool_input: &serde_json::Value) -> ToolResult {
    // Find the tool
    let tool = agent.tools.iter().find(|t| t.name() == tool_name);

    let result = if let Some(tool) = tool {
        // Check permissions
        let perm_req = PermissionRequest {
            tool_name: tool_name.to_string(),
            tool_input: tool_input.clone(),
            permission_level: tool.permission_level(),
            description: format!("Execute tool '{}'", tool_name),
            id: tool_id.to_string(),
            helper: None,
        };

        let decision = agent.permission_policy.check(&perm_req).await;

        match decision {
            PermissionDecision::Allow
            | PermissionDecision::AllowOnce
            | PermissionDecision::AllowForSession => {
                // Fire PreToolUse hooks
                let hook_ctx = HookContext {
                    event: HookEvent::PreToolUse,
                    tool_name: Some(tool_name.to_string()),
                    tool_input: Some(tool_input.clone()),
                    tool_result: None,
                    tool_is_error: None,
                    turn,
                    cumulative_cost_usd: cost,
                    message_count: agent.messages.lock().len(),
                };
                let hook_action =
                    cersei_hooks::run_hooks(&agent.hooks, &hook_ctx).await;

                match hook_action {
                    HookAction::Block(reason) => {
                        ToolResult::error(format!("Blocked by hook: {}", reason))
                    }
                    HookAction::ModifyInput(new_input) => {
                        execute_cancellable(tool.as_ref(), tool_id, new_input, tool_ctx, &agent.cancel_token).await
                    }
                    _ => execute_cancellable(tool.as_ref(), tool_id, tool_input.clone(), tool_ctx, &agent.cancel_token).await,
                }
            }
            PermissionDecision::Deny(reason) => {
                ToolResult::error(format!("Permission denied: {}", reason))
            }
        }
    } else {
        ToolResult::error(format!("Unknown tool: {}", tool_name))
    };

    let mut result = result;
    if result.is_error && result.content.starts_with("Invalid input:") {
        if let Some(tool) = agent.tools.iter().find(|t| t.name() == tool_name) {
            result.content.push_str(&input_hint(tool_name, &tool.input_schema(), tool_input));
        }
    }
    result
}

async fn save_interrupted_response(agent: &Agent, text: &str, thinking: &str) -> Result<()> {
    if text.is_empty() && thinking.is_empty() { return Ok(()); }
    let mut message = Message::assistant(format!("{text}\n[Response interrupted]"));
    // Partial reasoning is archived as metadata, not replayed as a signed thinking block.
    if !thinking.is_empty() {
        message.metadata = Some(MessageMetadata { provider_data: serde_json::json!({"interrupted_reasoning": thinking}), ..Default::default() });
    }
    agent.push_written(message);
    agent.persist_context().await
}

/// Move waiting messages of the user into the conversation. Only where another
/// request follows, so that none is left without an answer.
async fn deliver(agent: &Agent, event_tx: &mpsc::Sender<AgentEvent>, turn: u32) -> Result<bool> {
    if turn >= agent.max_turns || agent.cancel_token.is_cancelled() { return Ok(false); }
    let text = {
        // Under the lock, a message is always in exactly one of the two places.
        let mut waiting = agent.inbox.0.lock();
        if waiting.is_empty() { return Ok(false); }
        let text = waiting.join("\n\n");
        agent.messages.lock().push(Message::user(format!("{}{text}", crate::STEERING_NOTE)));
        waiting.clear();
        text
    };
    agent.persist_context().await?;
    let _ = event_tx.send(AgentEvent::Steered(text.clone())).await;
    agent.emit(AgentEvent::Steered(text));
    Ok(true)
}

/// Run the agent without streaming (blocking until complete).
pub async fn run_agent(agent: &Agent, prompt: &str) -> Result<AgentOutput> {
    let (event_tx, _event_rx) = mpsc::channel(512);
    let (_control_tx, control_rx) = mpsc::channel(64);

    let prompt = prompt.to_string();

    // Run in a background task and collect events
    let result = run_agent_streaming(agent, &prompt, event_tx, control_rx).await;

    match result {
        Ok(output) => {
            agent.emit(AgentEvent::Complete(output.clone()));
            Ok(output)
        }
        Err(e) => {
            agent.emit(AgentEvent::Error(e.to_string()));
            Err(e)
        }
    }
}

/// Core agentic loop with streaming events.
pub async fn run_agent_streaming(
    agent: &Agent, prompt: &str, event_tx: mpsc::Sender<AgentEvent>, control_rx: mpsc::Receiver<AgentControl>,
) -> Result<AgentOutput> {
    let result = run_agent_streaming_inner(agent, prompt, event_tx, control_rx).await;
    *agent.writing.lock() = Default::default();
    agent.repair_interrupted_tools();
    // Also checkpoint errors/cancellation; a normal stop is not required for saving.
    agent.persist_context().await?;
    result
}

async fn run_agent_streaming_inner(
    agent: &Agent,
    prompt: &str,
    event_tx: mpsc::Sender<AgentEvent>,
    _control_rx: mpsc::Receiver<AgentControl>,
) -> Result<AgentOutput> {
    // Load session history
    if let (Some(memory), Some(session_id)) = (&agent.memory, &agent.session_id) {
        let history = if agent.messages.lock().is_empty() { memory.load(session_id).await? } else { Vec::new() };
        if !history.is_empty() {
            let count = history.len();
            agent.messages.lock().extend(history);
            let _ = event_tx
                .send(AgentEvent::SessionLoaded {
                    session_id: session_id.clone(),
                    message_count: count,
                })
                .await;
            agent.emit(AgentEvent::SessionLoaded {
                session_id: session_id.clone(),
                message_count: count,
            });
        }
    }

    agent.repair_interrupted_tools();
    // Save the user prompt before any network request can be interrupted.
    agent.messages.lock().push(Message::user(prompt));
    agent.persist_context().await?;

    let mut tool_calls: Vec<ToolCallRecord> = Vec::new();
    let mut turn: u32 = 0;
    let mut last_stop_reason = StopReason::EndTurn;
    let mut _last_usage = Usage::default();
    // Build tool context
    let tool_ctx = ToolContext {
        working_dir: agent.working_dir.clone(),
        session_id: agent
            .session_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        permissions: Arc::clone(&agent.permission_policy),
        cost_tracker: Arc::clone(&agent.cost_tracker),
        mcp_manager: agent.mcp_manager.clone(),
        extensions: cersei_tools::Extensions::default(),
    };
    tool_ctx.extensions.insert(crate::agent_tool::CallerReasoning {
        effort: agent.reasoning_effort.clone(), thinking: agent.thinking_enabled,
    });

    tool_ctx.extensions.insert(crate::agent_tool::CallerEvents(event_tx.clone()));
    // A tool that waits ends early when the user has something to say.
    tool_ctx.extensions.insert(agent.inbox());

    // Agentic loop
    loop {
        turn += 1;
        if turn > agent.max_turns {
            break;
        }

        // Check cancellation
        if agent.cancel_token.is_cancelled() {
            return Err(CerseiError::Cancelled);
        }

        let _ = event_tx.send(AgentEvent::TurnStart { turn }).await;
        agent.emit(AgentEvent::TurnStart { turn });

        let tool_defs: Vec<ToolDefinition> = agent.tools.iter().map(|t| t.to_definition()).collect();
        let input_budget = agent.context_window.saturating_sub(u64::from(agent.max_tokens) + 1024);
        if input_budget == 0 { return Err(CerseiError::Config("max_tokens plus framing reserve fills the context window; reduce max_tokens or set the actual context_window".into())); }
        let trigger = (input_budget as f64 * agent.compact_threshold) as u64;
        let disabled = agent.context_state.lock().compact.disabled;
        let current = agent.messages();
        if agent.auto_compact && !disabled && agent.context_estimate() >= trigger
            && crate::compact::split_for_compaction(&current, crate::compact::KEEP_RECENT_MESSAGES).is_some() {
            let _ = event_tx.send(AgentEvent::CompactStart {
                reason: crate::events::CompactReason::ThresholdExceeded, messages_before: current.len(),
            }).await;
            match agent.compact_history(crate::compact::KEEP_RECENT_MESSAGES, None).await {
                Ok(result) if !result.messages.is_empty() => {
                    let _ = event_tx.send(AgentEvent::CompactEnd { messages_after: result.messages_after,
                        tokens_freed: result.tokens_freed_estimate }).await;
                }
                Ok(_) => {
                    agent.context_state.lock().compact.on_failure();
                    let _ = event_tx.send(AgentEvent::Status("Compaction did not reduce context; history retained.".into())).await;
                }
                Err(CerseiError::Cancelled) => return Err(CerseiError::Cancelled),
                Err(error) => {
                    agent.context_state.lock().compact.on_failure();
                    let paused = if agent.auto_compaction_paused() { " Auto-compaction paused after three failures; use /compact to retry." } else { "" };
                    let _ = event_tx.send(AgentEvent::Status(format!("Auto-compaction failed; history retained: {error}.{paused}"))).await;
                }
            }
        }

        // Build completion request
        let mut messages = agent.messages.lock().clone();
        apply_tool_result_budget(&mut messages, agent.tool_result_budget);
        fit_request_measured(&mut messages, &tool_defs, agent.system_prompt.as_deref(), agent.context_window, agent.max_tokens, &agent.context_state.lock())?;

        let model = agent
            .model
            .clone()
            .unwrap_or_else(|| "claude-sonnet-4-6".to_string());

        let options = agent.generation_options();
        let request_bytes = input_size(&messages, &tool_defs, agent.system_prompt.as_deref());

        let request = CompletionRequest {
            model: model.clone(),
            messages: messages.clone(),
            system: agent.system_prompt.clone(),
            tools: tool_defs,
            max_tokens: agent.max_tokens,
            temperature: agent.temperature,
            stop_sequences: Vec::new(),
            options,
        };

        let _ = event_tx
            .send(AgentEvent::ModelRequestStart {
                turn,
                message_count: messages.len(),
                token_estimate: 0,
            })
            .await;

        // Send to provider
        let stream = tokio::select! {
            biased;
            _ = agent.cancel_token.cancelled() => return Err(CerseiError::Cancelled),
            result = agent.provider.complete(request) => result?,
        };
        let mut rx = stream.into_receiver();
        let mut accumulator = StreamAccumulator::new();

        let _ = event_tx
            .send(AgentEvent::ModelResponseStart {
                turn,
                model: model.clone(),
            })
            .await;

        // Retain streamed text if generation is interrupted before a complete message.
        let mut partial_text = String::new();
        let mut partial_thinking = String::new();
        let mut response_finished = false;
        let mut tool_ids = std::collections::HashMap::<usize, String>::new();
        // Process stream events
        loop {
            let event = tokio::select! {
                biased;
                _ = agent.cancel_token.cancelled() => {
                    save_interrupted_response(agent, &partial_text, &partial_thinking).await?;
                    return Err(CerseiError::Cancelled);
                },
                event = rx.recv() => match event {
                    Some(event) => event,
                    None => break,
                },
            };
            if matches!(&event, StreamEvent::MessageStop | StreamEvent::MessageDelta { stop_reason: Some(_), .. }) {
                response_finished = true;
            }
            match &event {
                StreamEvent::TextDelta { text, .. } => {
                    partial_text.push_str(text);
                    agent.writing.lock().1.push_str(text);
                    let _ = event_tx.send(AgentEvent::TextDelta(text.clone())).await;
                    agent.emit(AgentEvent::TextDelta(text.clone()));
                }
                StreamEvent::ThinkingDelta { thinking, .. } => {
                    partial_thinking.push_str(thinking);
                    agent.writing.lock().0.push_str(thinking);
                    let _ = event_tx
                        .send(AgentEvent::ThinkingDelta(thinking.clone()))
                        .await;
                    agent.emit(AgentEvent::ThinkingDelta(thinking.clone()));
                }
                StreamEvent::ContentBlockStart { index, block_type, id: Some(id), name: Some(name) } if block_type == "tool_use" => {
                    tool_ids.insert(*index, id.clone());
                    let _ = event_tx.send(AgentEvent::ToolInputStart { name: name.clone(), id: id.clone() }).await;
                }
                StreamEvent::InputJsonDelta { index, partial_json } => {
                    if let Some(id) = tool_ids.get(index) {
                        let _ = event_tx.send(AgentEvent::ToolInputDelta { id: id.clone(), partial_json: partial_json.clone() }).await;
                    }
                }
                StreamEvent::Error { message } => {
                    save_interrupted_response(agent, &partial_text, &partial_thinking).await?;
                    return Err(CerseiError::Provider(message.clone()));
                }
                _ => {}
            }
            accumulator.process_event(event);
        }

        if !response_finished {
            save_interrupted_response(agent, &partial_text, &partial_thinking).await?;
            return Err(CerseiError::Provider("Response stream ended before completion; available partial text saved".into()));
        }

        // Convert accumulated response
        let mut response = accumulator.into_response()?;
        canonicalize_tool_calls(&mut response.message, &agent.tools);
        last_stop_reason = response.stop_reason.clone();
        _last_usage = response.usage.clone();

        agent.context_state.lock().observe(response.usage.input_tokens, request_bytes);

        // Update cumulative usage
        agent.cumulative_usage.lock().merge(&response.usage);
        agent.cost_tracker.add(&response.usage);

        // Emit cost update
        let cumulative = agent.cumulative_usage.lock().clone();
        let _ = event_tx
            .send(AgentEvent::CostUpdate {
                turn_cost: response.usage.cost_usd.unwrap_or(0.0),
                cumulative_cost: cumulative.cost_usd.unwrap_or(0.0),
                input_tokens: cumulative.input_tokens,
                output_tokens: cumulative.output_tokens,
            })
            .await;
        agent.emit(AgentEvent::CostUpdate {
            turn_cost: response.usage.cost_usd.unwrap_or(0.0),
            cumulative_cost: cumulative.cost_usd.unwrap_or(0.0),
            input_tokens: cumulative.input_tokens,
            output_tokens: cumulative.output_tokens,
        });

        // Add assistant message to history
        agent.push_written(response.message.clone());
        agent.persist_context().await?;

        // Fire PostModelTurn hooks
        let hook_ctx = HookContext {
            event: HookEvent::PostModelTurn,
            tool_name: None,
            tool_input: None,
            tool_result: None,
            tool_is_error: None,
            turn,
            cumulative_cost_usd: cumulative.cost_usd.unwrap_or(0.0),
            message_count: agent.messages.lock().len(),
        };
        let hook_action = cersei_hooks::run_hooks(&agent.hooks, &hook_ctx).await;
        if let HookAction::Block(reason) = hook_action {
            return Err(CerseiError::Provider(format!("Blocked by hook: {}", reason)));
        }

        let _ = event_tx
            .send(AgentEvent::TurnComplete {
                turn,
                stop_reason: response.stop_reason.clone(),
                usage: response.usage.clone(),
            })
            .await;
        agent.emit(AgentEvent::TurnComplete {
            turn,
            stop_reason: response.stop_reason.clone(),
            usage: response.usage.clone(),
        });

        // Handle stop reason
        match &response.stop_reason {
            StopReason::EndTurn => if !deliver(agent, &event_tx, turn).await? { break },
            StopReason::ToolUse => {
                // Process tool calls
                let tool_use_blocks: Vec<(String, String, serde_json::Value)> = response
                    .message
                    .content_blocks()
                    .into_iter()
                    .filter_map(|b| {
                        if let ContentBlock::ToolUse { id, name, input } = b {
                            Some((id, name, input))
                        } else {
                            None
                        }
                    })
                    .collect();


                let mut calls = tool_use_blocks.into_iter().peekable();
                let mut helpers = 0;
                while let Some(first) = calls.next() {
                    if agent.cancel_token.is_cancelled() {
                        return Err(CerseiError::Cancelled);
                    }
                    // Neighbouring calls of a tool that allows it run together.
                    // Results are taken in the order of the calls either way.
                    let at_once = agent.tools.iter().find(|t| t.name() == first.1).map_or(1, |t| t.at_once()).max(1);
                    let mut group = vec![first];
                    while at_once > 1 {
                        let Some(next) = calls.next_if(|next| next.1 == group[0].1) else { break };
                        group.push(next);
                    }
                    let cost = cumulative.cost_usd.unwrap_or(0.0);
                    let work: Vec<futures::future::BoxFuture<'_, FinishedCall>> = group.into_iter().map(|(id, name, input)| {
                        helpers += u32::from(name == crate::agent_tool::NAME);
                        let refused = (helpers > crate::agent_tool::MAX_PER_ANSWER && name == crate::agent_tool::NAME)
                            .then(|| ToolResult::error(format!("Only {} helpers per answer. Wait for their reports first.", crate::agent_tool::MAX_PER_ANSWER)));
                        let (event_tx, tool_ctx) = (&event_tx, &tool_ctx);
                        Box::pin(async move {
                            let _ = event_tx.send(AgentEvent::ToolStart { name: name.clone(), id: id.clone(), input: input.clone() }).await;
                            agent.emit(AgentEvent::ToolStart { name: name.clone(), id: id.clone(), input: input.clone() });
                            let start = Instant::now();
                            let result = match refused {
                                Some(result) => result,
                                None => run_tool(agent, tool_ctx, turn, cost, &id, &name, &input).await,
                            };
                            (id, name, input, result, start.elapsed())
                        }) as futures::future::BoxFuture<'_, FinishedCall>
                    }).collect();
                    let mut results = futures::stream::iter(work).buffered(at_once);
                    while let Some((tool_id, tool_name, tool_input, mut result, duration)) = results.next().await {
                        // Preserve large non-Bash output for the human viewer before
                        // applying the independent model excerpt budget.
                        if result.content.len() > cersei_tools::output::MODEL_OUTPUT_BYTES
                            && result.metadata.as_ref().and_then(|m| m.get("output_files")).is_none() {
                            if let Ok(mut capture) = cersei_tools::output::Capture::new() {
                                if capture.drain(result.content.as_bytes()).await.is_ok() {
                                    let mut metadata = result.metadata.take().unwrap_or_else(|| serde_json::json!({}));
                                    if !metadata.is_object() { metadata = serde_json::json!({}); }
                                    metadata["output_files"] = serde_json::json!([capture.path]);
                                    metadata["output_bytes"] = serde_json::json!(capture.total);
                                    metadata["archive_truncated"] = serde_json::json!(capture.total > cersei_tools::output::ARCHIVE_BYTES as u64);
                                    result.metadata = Some(metadata);
                                }
                            }
                        }
                        // What helpers used counts, though it is not in this context.
                        if tool_name == crate::agent_tool::NAME {
                            let used = result.metadata.as_ref().and_then(|m| serde_json::from_value::<Usage>(m.get("helper_usage")?.clone()).ok());
                            if let Some(used) = used { agent.cumulative_usage.lock().merge(&used); }
                        }
                        result.content = cersei_tools::output::excerpt(&result.content, cersei_tools::output::MODEL_OUTPUT_BYTES);

                        agent.messages.lock().push(Message::user_blocks(vec![ContentBlock::ToolResult {
                            tool_use_id: tool_id.clone(),
                            content: ToolResultContent::Text(result.content.clone()),
                            is_error: Some(result.is_error),
                        }]));
                        agent.persist_context().await?;

                        let _ = event_tx
                            .send(AgentEvent::ToolEnd {
                                name: tool_name.clone(),
                                id: tool_id.clone(),
                                result: result.content.clone(),
                                metadata: result.metadata.clone(),
                                is_error: result.is_error,
                                duration,
                            })
                            .await;
                        agent.emit(AgentEvent::ToolEnd {
                            name: tool_name.clone(),
                            id: tool_id.clone(),
                            result: result.content.clone(),
                            metadata: result.metadata.clone(),
                            is_error: result.is_error,
                            duration,
                        });

                        tool_calls.push(ToolCallRecord {
                            name: tool_name.clone(),
                            id: tool_id.clone(),
                            input: tool_input,
                            result: result.content.clone(),
                            is_error: result.is_error,
                            duration,
                        });
                    }
                }
                deliver(agent, &event_tx, turn).await?;
            }
            StopReason::MaxTokens => {
                // Inject continuation message
                if !deliver(agent, &event_tx, turn).await? && turn < agent.max_turns && !agent.cancel_token.is_cancelled() {
                    agent
                        .messages
                        .lock()
                        .push(Message::user("Continue from where you left off."));
                }
            }
            _ => break,
        }
    }

    // Persist session
    if let (Some(memory), Some(session_id)) = (&agent.memory, &agent.session_id) {
        let messages = agent.messages.lock().clone();
        memory.checkpoint(session_id, &messages, &agent.usage()).await?;
        let _ = event_tx
            .send(AgentEvent::SessionSaved {
                session_id: session_id.clone(),
            })
            .await;
        agent.emit(AgentEvent::SessionSaved {
            session_id: session_id.clone(),
        });
    }

    // Build output
    let last_message = agent
        .messages
        .lock()
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .cloned()
        .unwrap_or_else(|| Message::assistant(""));

    let output = AgentOutput {
        message: last_message,
        usage: agent.cumulative_usage.lock().clone(),
        stop_reason: last_stop_reason,
        turns: turn,
        tool_calls,
    };

    // Notify reporters
    for reporter in &agent.reporters {
        reporter.on_complete(&output).await;
    }

    Ok(output)
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    use cersei_provider::{CompletionStream, Provider, ProviderCapabilities};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;
    use tokio::time::{timeout, Duration};
    use tokio_util::sync::CancellationToken;

    struct SilentProvider {
        wait_before_stream: bool,
        calls: AtomicUsize,
        started: Arc<Notify>,
        disconnected: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl Provider for SilentProvider {
        fn name(&self) -> &str { "silent-test" }
        fn context_window(&self, _: &str) -> u64 { 32768 }
        fn capabilities(&self, _: &str) -> ProviderCapabilities { Default::default() }

        async fn complete(&self, request: CompletionRequest) -> Result<CompletionStream> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                self.started.notify_one();
                if self.wait_before_stream {
                    return std::future::pending().await;
                }
                let (tx, rx) = mpsc::channel(1);
                let disconnected = self.disconnected.clone();
                tokio::spawn(async move {
                    tx.closed().await;
                    disconnected.notify_one();
                });
                return Ok(CompletionStream::new(rx));
            }
            // The next turn retains the original prompt and adds the correction.
            assert_eq!(request.messages.len(), 2);
            assert_eq!(request.messages[0].get_all_text(), "Original request");
            assert_eq!(request.messages[1].get_all_text(), "Correction: use another approach");
            let (tx, rx) = mpsc::channel(8);
            for event in [
                StreamEvent::MessageStart { id: "test".into(), model: "test".into() },
                StreamEvent::ContentBlockStart { index: 0, block_type: "text".into(), id: None, name: None },
                StreamEvent::TextDelta { index: 0, text: "Corrected answer".into() },
                StreamEvent::ContentBlockStop { index: 0 },
                StreamEvent::MessageDelta { stop_reason: Some(StopReason::EndTurn), usage: None },
                StreamEvent::MessageStop,
            ] {
                tx.send(event).await.unwrap();
            }
            Ok(CompletionStream::new(rx))
        }
    }

    #[tokio::test]
    async fn cancels_silent_provider_and_accepts_correction_on_next_turn() {
        for wait_before_stream in [true, false] {
            let started = Arc::new(Notify::new());
            let disconnected = Arc::new(Notify::new());
            let cancel = CancellationToken::new();
            let mut agent = Agent::builder().provider(SilentProvider {
                wait_before_stream, calls: AtomicUsize::new(0),
                started: started.clone(), disconnected: disconnected.clone(),
            }).cancel_token(cancel.clone()).build().unwrap();
            let cancel_when_started = async {
                started.notified().await;
                cancel.cancel();
            };
            let (result, ()) = timeout(Duration::from_secs(2), async {
                tokio::join!(agent.run("Original request"), cancel_when_started)
            }).await.expect("Cancellation must not wait for a provider event");
            assert!(matches!(result, Err(CerseiError::Cancelled)));
            if !wait_before_stream {
                timeout(Duration::from_secs(2), disconnected.notified()).await
                    .expect("Cancelled turn must drop the provider receiver");
            }
            agent.set_cancel_token(CancellationToken::new());
            timeout(Duration::from_secs(2), agent.run("Correction: use another approach"))
                .await.unwrap().unwrap();
        }
    }
}

#[cfg(test)]
mod output_budget_tests {
    use super::*;
    fn results(n: usize, text: &str) -> Vec<Message> {
        vec![Message::user_blocks((0..n).map(|i| ContentBlock::ToolResult {
            tool_use_id: i.to_string(), content: ToolResultContent::Text(text.into()), is_error: Some(false),
        }).collect())]
    }
    #[test]
    fn newest_batch_shares_budget_and_keeps_ids() {
        let mut messages = results(5, &"🦀".repeat(10000));
        apply_tool_result_budget(&mut messages, 1000);
        let blocks = messages[0].content_blocks();
        let mut bytes = 0;
        for (i, block) in blocks.iter().enumerate() {
            if let ContentBlock::ToolResult { tool_use_id, content: ToolResultContent::Text(text), .. } = block {
                assert_eq!(*tool_use_id, i.to_string()); bytes += text.len();
            } else { panic!("lost result"); }
        }
        assert!(bytes <= 1000);
    }
    #[test]
    fn request_accounts_for_escaping_and_output_reserve() {
        let mut messages = results(4, &"\u{0001}".repeat(10000));
        fit_request(&mut messages, &[], Some("system"), 8192, 2048).unwrap();
        assert!(input_size(&messages, &[], Some("system")) <= 8192 - 2048 - 1024);
    }
    #[test]
    fn rejects_large_user_input_or_schemas_without_dropping_them() {
        let mut messages = vec![Message::user("x".repeat(10000))];
        assert!(fit_request(&mut messages, &[], None, 8192, 2048).is_err());
        assert_eq!(messages[0].get_all_text().len(), 10000);
        let tools = vec![ToolDefinition { name: "test".into(), description: "x".repeat(10000), input_schema: serde_json::json!({}) }];
        assert!(fit_request(&mut [], &tools, None, 8192, 2048).is_err());
        assert!(fit_request(&mut [], &[], None, 1024, 2048).is_err());
    }
}

#[cfg(test)]
mod steering_tests {
    use super::*;
    use cersei_provider::{CompletionStream, Provider, ProviderCapabilities};
    use parking_lot::Mutex;

    /// Sends a message into the inbox during each request, then plays the step:
    /// a tool call for true, a final answer for false.
    struct Busy { steps: Mutex<Vec<(Option<&'static str>, bool)>>, inbox: Mutex<Option<crate::Inbox>>, seen: Arc<Mutex<Vec<Vec<Message>>>> }

    #[async_trait::async_trait]
    impl Provider for Busy {
        fn name(&self) -> &str { "busy" }
        fn context_window(&self, _: &str) -> u64 { 100_000 }
        fn capabilities(&self, _: &str) -> ProviderCapabilities { Default::default() }
        async fn complete(&self, request: CompletionRequest) -> Result<CompletionStream> {
            self.seen.lock().push(request.messages);
            let (message, call) = self.steps.lock().remove(0);
            if let Some(message) = message { self.inbox.lock().as_ref().unwrap().push(message.into()); }
            let (tx, rx) = mpsc::channel(8);
            let id = format!("call{}", self.seen.lock().len());
            let mut events = vec![StreamEvent::MessageStart { id: "m".into(), model: "m".into() }];
            if call {
                events.push(StreamEvent::ContentBlockStart { index: 0, block_type: "tool_use".into(), id: Some(id), name: Some("Nothing".into()) });
                events.push(StreamEvent::InputJsonDelta { index: 0, partial_json: "{}".into() });
            } else {
                events.push(StreamEvent::ContentBlockStart { index: 0, block_type: "text".into(), id: None, name: None });
                events.push(StreamEvent::TextDelta { index: 0, text: "answer".into() });
            }
            events.push(StreamEvent::ContentBlockStop { index: 0 });
            events.push(StreamEvent::MessageDelta { stop_reason: Some(if call { StopReason::ToolUse } else { StopReason::EndTurn }), usage: None });
            events.push(StreamEvent::MessageStop);
            for event in events { tx.send(event).await.unwrap(); }
            Ok(CompletionStream::new(rx))
        }
    }

    fn agent(max_turns: u32, steps: &[(Option<&'static str>, bool)]) -> (Agent, Arc<Mutex<Vec<Vec<Message>>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let provider = Arc::new(Busy { steps: Mutex::new(steps.to_vec()), inbox: Mutex::new(None), seen: seen.clone() });
        let agent = Agent::builder().shared_provider(provider.clone()).max_turns(max_turns).build().unwrap();
        *provider.inbox.lock() = Some(agent.inbox());
        (agent, seen)
    }

    #[tokio::test]
    async fn a_message_follows_the_tool_result_and_extends_the_final_answer() {
        let (agent, seen) = agent(10, &[(Some("first"), true), (Some("second"), false), (None, false)]);
        agent.run("task").await.unwrap();
        let seen = seen.lock();
        assert_eq!(seen.len(), 3, "a message during the final answer adds a request");
        let texts = |at: usize| seen[at].iter().map(|m| m.get_all_text()).collect::<Vec<_>>();
        assert!(matches!(seen[1][2].content_blocks()[0], ContentBlock::ToolResult { .. }));
        assert_eq!(seen[1][3].get_all_text(), format!("{}first", crate::STEERING_NOTE));
        assert_eq!(texts(2)[4..], ["answer".to_string(), format!("{}second", crate::STEERING_NOTE)]);
        assert!(agent.inbox().waiting().is_empty());
    }

    #[tokio::test]
    async fn a_message_without_a_following_request_stays_in_the_inbox() {
        let (agent, _) = agent(1, &[(Some("late"), true)]);
        agent.run("task").await.unwrap();
        assert_eq!(agent.inbox().take(), ["late"]);
        assert!(!agent.messages().iter().any(|m| m.get_all_text().contains("late")));
    }

    #[tokio::test]
    async fn a_side_question_is_valid_while_a_tool_runs_and_leaves_no_trace() {
        let (agent, seen) = agent(1, &[(None, false), (None, false)]);
        agent.messages.lock().extend([Message::user("task"), Message::assistant_blocks(vec![
            ContentBlock::ToolUse { id: "a".into(), name: "Bash".into(), input: serde_json::json!({}) }])]);
        agent.side_question("how far?", 100, (None, None)).await.unwrap();
        *agent.writing.lock() = (String::new(), "half an ans".into());
        agent.messages.lock().truncate(1);
        agent.side_question("and now?", 100, (None, None)).await.unwrap();
        let seen = seen.lock();
        assert!(matches!(&seen[0][2].content_blocks()[0], ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == "a"));
        assert!(seen[0][3].get_all_text().ends_with("how far?"));
        assert_eq!(seen[1].len(), 1, "no two user messages in a row");
        let text = seen[1][0].get_all_text();
        assert!(text.starts_with("task") && text.contains("half an ans") && text.ends_with("and now?"));
        assert_eq!(agent.messages().len(), 1);
    }
}
