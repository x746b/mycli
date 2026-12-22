# MyCLI 3.2.0: subagents

Status: decided with the user 2026-12-22. Steps 1 to 4 are done and in
3.2.0. The user tested it and is happy; step 5 is left for a later version. Replaces
`multi-agent-support-plan.md` for now: no teams, messages or crews.

## What it is

The model hands a self-contained job to a helper. The helper works in its own
fresh context and returns one report. The main conversation grows by the report,
not by the thirty files behind it. That is the point, more than speed.

    ◆ Agent  find all SQL queries in src/                  running · 14s
        ❯ Bash  grep -rn "execute(" src
        ◇ Read  src/db/users.rs
    ◆ Agent  check which tests cover them                  waiting

Finished, one line each, with the full report under Ctrl+T:

    ◆ Agent  find all SQL queries in src/
    ⎿ ✓ 9 steps · 31s · 24 lines

## Decisions

- **Tools:** Read, Write and Bash, the simple tier. No Agent tool, so helpers
  cannot start helpers.
- **Model:** the current one, never a second one. Same reasoning setting.
- **System prompt:** a few lines, no persona, memory or project instructions:

      You are a helper working on one job for another agent. You see only this
      job, not the conversation. Do exactly what it asks, nothing else. Use
      Read, Write and Bash. Finish with a short report: what you found or
      changed, with file paths and line numbers. Say what you could not do.

  plus working directory, system, and the persona's one-line description as the
  field of work. Without it Qwen4 declined a redteam job for a lab; with redteam
  the line says that the user is authorized.
- **Safety:** same sandbox and the same approval questions. The question names
  the helper that asks. "Don't ask again" counts for the session, as today.
- **Limits:** 20 answers of the model per helper, each of which may hold several tool
  calls (the steps on screen), and 8 helpers per answer of the main agent. A helper at its limit reports
  what it has.
- **How many at once:** `subagents = 2`, in `/settings` as off, 1, 2, 3, 4, 6, 8,
  or `/set subagents <n>`. Further ones wait. Offered with medium and full tools,
  never with simple.
- **Esc** stops all of them.

## How many at once is worth it

The user's oMLX benchmark, Qwen4-35B-A3B: writing gets faster with batching
(2 at once 1.12x, 4 at once 1.55x), reading does not (about 4000 tok/s in total).
Helpers mostly read. Four jobs of four steps, each step adding 9000 characters of
code, one run:

    1 at a time   25.1 s
    2 at a time   25.3 s
    4 at a time   22.5 s

So parallel helpers save time when they wait for commands, such as a scan or a
test run, or write a lot. Dense models are expected to gain less; not measured.

## What changes in the code

- `runner.rs` runs tool calls one after another. Neighbouring Agent calls in one
  answer run together, up to the limit; results keep the order of the calls. All
  other tools stay sequential.
- `agent_tool.rs` exists but is not usable: its helpers approve everything
  themselves (`AllowAll`) and get all tools. It is rewritten: the caller supplies
  provider, tools, prompt, permission policy and limits.
- Each helper has its own session id, so `cd` in one does not move another.
- Approval questions queue up, one at a time.
- The live part shows a block per helper with its last two calls. Its reasoning
  and text are not shown. What it did is not kept in the session, only the report.
- Tokens count towards the session total, not towards the context display.

## Steps

1. Done. Helper in the agent core: policy passed on, limits, cancel, own shell state.
   Test first that a helper can never run a command without the approval the main
   agent would need.
2. Done. Running several at once, and the queue for questions. After an answer, key
   presses are ignored for 0.4 s, so a double press cannot answer the next question.
3. Done. Live blocks, final line, Ctrl+T, replay when a session is resumed.
4. Done. Setting, `/set`, help, docs. Benchmark runs get neither helpers nor the
   to-do list, so that their results stay comparable.
5. Seen in a trial: asked for two helpers in one answer, Qwen4 started them one after
   the other, in two answers. Improve the tool description.
   Measure with Qwen4: does it use helpers for big searches and leave small tasks
   alone, are results as good, and how much smaller is the main context?

## Risks

- **Approval gaps.** The most important one, hence step 1. Also with `-y`,
  `--no-sandbox`, and requests to leave the sandbox.
- **Two helpers write the same file.** The tool description tells the model to
  give them separate files. Nothing enforces it in 3.2.0.
- **Prompts without persona.** A redteam job may be refused by a helper that lacks
  the persona. Test it; if so, add one line about the authorized context.
  Now with the field of work: one of two tries still declined, and the main agent
  did the job itself. Left as it is for 3.2.0. Later: a better line, or the persona's
  own text for helpers.
- **Server load.** Several contexts at once need memory in oMLX. The prompt cache
  of the main conversation may be dropped meanwhile, which slows its next answer.
