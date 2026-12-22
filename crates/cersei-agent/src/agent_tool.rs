//! AgentTool: hand a self-contained job to a helper with a context of its own.
//!
//! The caller decides what a helper is: its builder supplies provider, model,
//! tools and prompt. What keeps helpers in check is decided here and cannot be
//! configured away: they ask the *calling* agent's permission policy, they
//! cannot start helpers, they stop with the call, and they end after a number
//! of steps.

use crate::{Agent, AgentBuilder, AgentEvent};
use async_trait::async_trait;
use cersei_tools::permissions::{PermissionDecision, PermissionPolicy, PermissionRequest};
use cersei_tools::{PermissionLevel, Tool, ToolContext, ToolResult};
use cersei_types::Usage;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub const NAME: &str = "Agent";
/// Helpers for one answer of the model; more get an error to read.
pub const MAX_PER_ANSWER: u32 = 8;
/// Tokens for the report of a helper that ran out of steps.
const LAST_WORDS: u32 = 2000;

pub struct AgentTool {
    helper: Arc<dyn Fn() -> AgentBuilder + Send + Sync>,
    max_steps: u32,
    at_once: usize,
}

impl AgentTool {
    /// `helper` returns a builder for one helper. Its permission policy,
    /// session, cancellation and step limit are replaced. `at_once` helpers of
    /// one answer work at the same time, the others wait.
    pub fn new(max_steps: u32, at_once: usize, helper: impl Fn() -> AgentBuilder + Send + Sync + 'static) -> Self {
        Self { helper: Arc::new(helper), max_steps, at_once }
    }
}

#[derive(Debug, Deserialize)]
struct Job {
    description: String,
    prompt: String,
}

/// The calling agent's policy, told who is asking.
struct AskCaller {
    policy: Arc<dyn PermissionPolicy>,
    helper: String,
}

#[async_trait]
impl PermissionPolicy for AskCaller {
    async fn check(&self, request: &PermissionRequest) -> PermissionDecision {
        self.policy.check(&PermissionRequest { helper: Some(self.helper.clone()), ..request.clone() }).await
    }
}

/// How the calling agent reasons right now; it can change between turns.
#[derive(Clone)]
pub(crate) struct CallerReasoning { pub effort: Option<String>, pub thinking: Option<bool> }

/// Where the calling agent reports what happens.
pub(crate) struct CallerEvents(pub tokio::sync::mpsc::Sender<AgentEvent>);

/// Forgets the shell state of a helper, also when its call is dropped.
struct Session(String);
impl Drop for Session {
    fn drop(&mut self) { cersei_tools::clear_session_shell_state(&self.0); }
}

#[async_trait]
impl Tool for AgentTool {
    fn name(&self) -> &str { NAME }

    fn description(&self) -> &str {
        "Give a self-contained job to a helper agent with its own fresh context and get back a short report. \
         Use it when a job means reading many files or much output of which you only need the conclusion. \
         The helper sees nothing of this conversation: name files, goal and what to report. \
         Not for small tasks. Independent jobs can go into one answer as several calls; two helpers must not write the same file."
    }

    /// Starting a helper changes nothing; what it does is asked for one by one.
    fn permission_level(&self) -> PermissionLevel { PermissionLevel::None }

    fn at_once(&self) -> usize { self.at_once }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "description": { "type": "string", "description": "The job in 3 to 8 words, shown to the user" },
                "prompt": { "type": "string", "description": "The complete job, with everything the helper needs to know" }
            },
            "required": ["description", "prompt"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult {
        self.execute_call("", input, ctx).await
    }

    async fn execute_call(&self, id: &str, input: Value, ctx: &ToolContext) -> ToolResult {
        let job: Job = match serde_json::from_value(input) {
            Ok(job) => job,
            Err(e) => return ToolResult::error(format!("Invalid input: {e}")),
        };
        let session = Session(uuid::Uuid::new_v4().to_string());
        let cancel = tokio_util::sync::CancellationToken::new();
        // Dropping this call, which is how the caller cancels, ends the helper.
        let _guard = cancel.clone().drop_guard();
        let built = (self.helper)()
            .shared_permission_policy(Arc::new(AskCaller { policy: ctx.permissions.clone(), helper: job.description.clone() }))
            .session_id(session.0.clone())
            .cancel_token(cancel)
            .max_turns(self.max_steps)
            .build();
        let mut agent = match built {
            Ok(agent) => agent,
            Err(e) => return ToolResult::error(format!("Could not start the helper: {e}")),
        };
        agent.tools.retain(|tool| tool.name() != NAME);
        if let Some(caller) = ctx.extensions.get::<CallerReasoning>() {
            agent.reasoning_effort = caller.effort.clone();
            agent.thinking_enabled = caller.thinking;
        }

        let caller = ctx.extensions.get::<CallerEvents>();
        let mut step = 0;
        let result = run(&agent, &job.prompt, |event| {
            let AgentEvent::ToolStart { name, input, .. } = event else { return };
            step += 1;
            // Never wait for a screen that does not keep up.
            if let Some(caller) = &caller { let _ = caller.0.try_send(AgentEvent::HelperStep { id: id.into(), step, name, input }); }
        }).await;
        let (steps, tool_calls, outcome) = match result {
            Ok(output) if output.turns > self.max_steps => {
                let report = agent.aside("You have used all your steps. Do not call tools. Report now what you found or changed, \
                    and what is left to do.", LAST_WORDS, (None, None)).await;
                let report = report.map(|text| format!("[Stopped after {} steps; this may be incomplete.]\n{text}", self.max_steps));
                (self.max_steps, output.tool_calls.len(), report)
            }
            Ok(output) => (output.turns, output.tool_calls.len(), Ok(output.text().to_string())),
            Err(e) => (0, 0, Err(e)),
        };
        let usage: Usage = agent.usage();
        let metadata = json!({ "steps": steps, "tool_calls": tool_calls, "helper_usage": usage });
        match outcome {
            Ok(text) if text.trim().is_empty() => ToolResult::error("The helper ended without a report."),
            Ok(text) => ToolResult::success(text),
            Err(e) => ToolResult::error(format!("The helper failed: {e}")),
        }.with_metadata(metadata)
    }
}

/// Run to the end, reading the events: the agent waits when nobody does.
async fn run(agent: &Agent, prompt: &str, mut seen: impl FnMut(AgentEvent) + Send) -> cersei_types::Result<crate::AgentOutput> {
    let (events, mut received) = tokio::sync::mpsc::channel::<AgentEvent>(64);
    let (_control, control) = tokio::sync::mpsc::channel(1);
    let work = crate::runner::run_agent_streaming(agent, prompt, events, control);
    tokio::pin!(work);
    loop {
        tokio::select! {
            result = &mut work => return result,
            Some(event) = received.recv() => seen(event),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cersei_provider::{CompletionRequest, CompletionStream, Provider, ProviderCapabilities};
    use cersei_tools::permissions::AllowAll;
    use cersei_tools::{CostTracker, Extensions};
    use cersei_types::*;
    use parking_lot::Mutex;
    use tokio::sync::mpsc;

    /// Answers with the next step of a script: a tool call or a text.
    #[derive(Clone)]
    enum Step { Call(&'static str, Value), Say(String) }
    struct Script { steps: Mutex<Vec<Step>>, seen: Arc<Mutex<Vec<CompletionRequest>>> }

    #[async_trait]
    impl Provider for Script {
        fn name(&self) -> &str { "script" }
        fn context_window(&self, _: &str) -> u64 { 200_000 }
        fn capabilities(&self, _: &str) -> ProviderCapabilities {
            ProviderCapabilities { streaming: true, tool_use: true, ..Default::default() }
        }
        async fn complete(&self, request: CompletionRequest) -> Result<CompletionStream> {
            self.seen.lock().push(request);
            let step = { let mut steps = self.steps.lock(); if steps.len() > 1 { steps.remove(0) } else { steps[0].clone() } };
            let (tx, rx) = mpsc::channel(16);
            tokio::spawn(async move {
                let _ = tx.send(StreamEvent::MessageStart { id: "1".into(), model: "m".into() }).await;
                let stop = match step {
                    Step::Say(text) => {
                        let _ = tx.send(StreamEvent::ContentBlockStart { index: 0, block_type: "text".into(), id: None, name: None }).await;
                        for word in text.split_inclusive(' ') { let _ = tx.send(StreamEvent::TextDelta { index: 0, text: word.into() }).await; }
                        StopReason::EndTurn
                    }
                    Step::Call(name, input) => {
                        let _ = tx.send(StreamEvent::ContentBlockStart { index: 0, block_type: "tool_use".into(), id: Some("t".into()), name: Some(name.into()) }).await;
                        let _ = tx.send(StreamEvent::InputJsonDelta { index: 0, partial_json: input.to_string() }).await;
                        StopReason::ToolUse
                    }
                };
                let _ = tx.send(StreamEvent::ContentBlockStop { index: 0 }).await;
                let usage = Usage { input_tokens: 10, output_tokens: 5, ..Default::default() };
                let _ = tx.send(StreamEvent::MessageDelta { stop_reason: Some(stop), usage: Some(usage) }).await;
                let _ = tx.send(StreamEvent::MessageStop).await;
            });
            Ok(CompletionStream::new(rx))
        }
    }

    /// Records every question and gives one answer to all.
    struct Judge { allow: bool, asked: Mutex<Vec<PermissionRequest>> }
    #[async_trait]
    impl PermissionPolicy for Judge {
        async fn check(&self, request: &PermissionRequest) -> PermissionDecision {
            self.asked.lock().push(request.clone());
            if self.allow { PermissionDecision::Allow } else { PermissionDecision::Deny("no".into()) }
        }
    }

    type Seen = Arc<Mutex<Vec<CompletionRequest>>>;

    /// A tool whose helpers follow `steps`, with every built-in tool and a
    /// builder that tries to approve everything by itself.
    fn tool(max_steps: u32, steps: Vec<Step>) -> (AgentTool, Seen) {
        let seen: Seen = Default::default();
        let log = seen.clone();
        let tool = AgentTool::new(max_steps, 2, move || {
            let mut tools = cersei_tools::all();
            tools.push(Box::new(AgentTool::new(9, 1, || Agent::builder())));
            Agent::builder().provider(Script { steps: Mutex::new(steps.clone()), seen: log.clone() }).model("m")
                .tools(tools).permission_policy(AllowAll).max_turns(999).working_dir(std::env::temp_dir())
        });
        (tool, seen)
    }

    fn context(policy: Arc<dyn PermissionPolicy>) -> ToolContext {
        ToolContext { working_dir: std::env::temp_dir(), session_id: "main".into(), permissions: policy,
            cost_tracker: Arc::new(CostTracker::new()), mcp_manager: None, extensions: Extensions::default() }
    }

    fn job() -> Value { json!({ "description": "look around", "prompt": "Look." }) }

    #[tokio::test]
    async fn a_helper_runs_nothing_the_caller_has_not_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("made");
        let steps = vec![
            Step::Call("Bash", json!({ "command": format!("touch {}", file.display()) })),
            Step::Call("Write", json!({ "file_path": file, "content": "x" })),
            Step::Call("Bash", json!({ "command": format!("touch {}", file.display()), "unsandboxed": true, "reason": "please" })),
            Step::Say("done".into()),
        ];
        for allow in [false, true] {
            let judge = Arc::new(Judge { allow, asked: Default::default() });
            let (tool, seen) = tool(9, steps.clone());
            let result = tool.execute(job(), &context(judge.clone())).await;
            assert!(!result.is_error, "{}", result.content);
            let asked = judge.asked.lock();
            assert_eq!(asked.iter().map(|r| r.tool_name.as_str()).collect::<Vec<_>>(), ["Bash", "Write", "Bash"]);
            assert!(asked.iter().all(|r| r.helper.as_deref() == Some("look around")), "the question must say who asks");
            assert_eq!(asked[2].tool_input["unsandboxed"], true, "leaving the sandbox must stay visible to the policy");
            assert_eq!(file.exists(), allow);
            if !allow { assert!(format!("{:?}", seen.lock()[1].messages).contains("Permission denied")); }
        }
    }

    #[tokio::test]
    async fn helpers_cannot_start_helpers() {
        let (tool, seen) = tool(9, vec![Step::Call(NAME, job()), Step::Say("ok".into())]);
        let result = tool.execute(job(), &context(Arc::new(AllowAll))).await;
        assert_eq!(result.content, "ok");
        assert!(seen.lock().iter().all(|request| request.tools.iter().all(|tool| tool.name != NAME)));
        assert!(format!("{:?}", seen.lock()[1].messages).contains("Unknown tool: Agent"));
    }

    #[tokio::test]
    async fn the_step_limit_ends_with_a_report() {
        let looping = vec![Step::Call("Bash", json!({ "command": "true" })), Step::Call("Bash", json!({ "command": "true" })),
            Step::Call("Bash", json!({ "command": "true" })), Step::Say("half of it".into())];
        let (tool, seen) = tool(3, looping);
        let result = tool.execute(job(), &context(Arc::new(AllowAll))).await;
        assert!(!result.is_error && result.content.starts_with("[Stopped after 3 steps") && result.content.ends_with("half of it"), "{}", result.content);
        assert_eq!(seen.lock().len(), 4);
        let metadata = result.metadata.unwrap();
        assert_eq!((metadata["steps"].as_u64(), metadata["tool_calls"].as_u64()), (Some(3), Some(3)));
        assert_eq!(metadata["helper_usage"]["input_tokens"], 40);
    }

    #[tokio::test]
    async fn steps_are_reported_and_never_waited_for() {
        let step = Step::Call("Bash", json!({ "command": "true" }));
        let (tool, _) = tool(9, vec![step.clone(), step.clone(), step, Step::Say("ok".into())]);
        let context = context(Arc::new(AllowAll));
        let (events, mut received) = mpsc::channel(2);
        context.extensions.insert(CallerEvents(events));
        let call = tool.execute_call("call7", job(), &context);
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), call).await.expect("a full channel must not block");
        assert_eq!(result.metadata.unwrap()["tool_calls"], 3);
        for n in 1..=2 {
            let Some(AgentEvent::HelperStep { id, step, name, .. }) = received.recv().await else { panic!("no step {n}") };
            assert_eq!((id.as_str(), step, name.as_str()), ("call7", n, "Bash"));
        }
        assert!(received.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_long_report_does_not_block() {
        let (tool, _) = tool(3, vec![Step::Say("word ".repeat(5000))]);
        let context = context(Arc::new(AllowAll));
        let result = tokio::time::timeout(std::time::Duration::from_secs(20), tool.execute(job(), &context)).await.expect("must not hang");
        assert_eq!(result.content.split_whitespace().count(), 5000);
    }

    #[tokio::test]
    async fn dropping_the_call_stops_its_command() {
        let dir = tempfile::tempdir().unwrap();
        let (began, ended) = (dir.path().join("began"), dir.path().join("ended"));
        let command = format!("touch {}; sleep 1; touch {}", began.display(), ended.display());
        let (tool, _) = tool(3, vec![Step::Call("Bash", json!({ "command": command })), Step::Say("ok".into())]);
        let context = context(Arc::new(AllowAll));
        {
            let call = tool.execute(job(), &context);
            tokio::pin!(call);
            while !began.exists() {
                tokio::select! { _ = &mut call => panic!("ended early"), _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {} }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(1400)).await;
        assert!(!ended.exists());
    }

    #[tokio::test]
    async fn changing_directory_stays_inside_the_helper() {
        let dir = tempfile::tempdir().unwrap();
        let (tool, seen) = tool(5, vec![Step::Call("Bash", json!({ "command": format!("cd {}", dir.path().display()) })),
            Step::Call("Bash", json!({ "command": "pwd" })), Step::Say("ok".into())]);
        let context = context(Arc::new(AllowAll));
        tool.execute(job(), &context).await;
        let name = dir.path().file_name().unwrap().to_string_lossy().to_string();
        assert!(format!("{:?}", seen.lock()[2].messages.last()).contains(&name), "cd lasts within the helper");
        let main = cersei_tools::bash::BashTool.execute(json!({ "command": "pwd" }), &context).await;
        assert!(!main.content.contains(&name));
    }
}
