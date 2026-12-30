# MyCLI 3.3.0: talk to the model while it works

Status: done, in 3.3.0. The user tested it (2026-12-30).

## What it is

    working · 41s
    next step   use the staging database, not production
    queued      then write the release notes
    ─────────────────────────────────────────────────────
     › and tell me when|

| Key or command while the model works | Effect |
|---|---|
| Enter | Queue the text as the next prompt; it runs when this turn has ended |
| Ctrl+X | Steer: the model reads it before its next step. Nothing is interrupted |
| Ctrl+X on an empty line | Turn the queued prompts into steering |
| ↑ on an empty line | Take the last unsent message back for editing |
| `/btw <question>` | Ask beside the conversation; answer at once, nothing is added to it |
| Esc | Interrupt, as today. Unsent messages go back to the input line, none is sent |

`/btw` also works at the normal prompt. Other slash commands are queued.

## Decisions

- **Steering never cancels.** A model request cannot be changed once sent, but a turn
  is many requests. Steering is added as a user message before the next one: after the
  results of the running tool calls. If the model is writing its final answer, the turn
  goes on with one more request instead of ending. So there is no need for a variant that
  stops the model; Esc does that.
- **Shape of the message.** An ordinary user message after the tool results, never text
  inside a tool result: models are trained to distrust instructions there. A short first
  line says that it was sent during the work and that the task goes on, because small
  models otherwise drop the task.
- **One owner.** The agent has an inbox (`Arc<Mutex<Vec<String>>>`). A message is either
  in the inbox or in the history, never both or neither. What is still in there when the
  turn completes (step limit, or sent in the last moment) becomes the next prompt.
- **After an error or Esc** nothing is sent by itself; everything unsent returns to the
  input line.
- **`/btw`** uses `Agent::aside`, which prompt suggestions already use: same model, same
  prefix for the server's cache, not in the history or the session file. Tool calls that
  are still running get a placeholder result, since servers reject calls without one.
  The answer is printed when that does not split a streaming answer, and until then it
  is shown in the live part.
- **A message never answers an approval.** The question waits for a typing pause of one
  second. If a message is unfinished then, it keeps the keyboard until it is sent or
  cleared, or until an arrow key or Tab. The second half of a
  double key press on the question before is dropped.
- **Pasting** several lines is one message: bracketed paste is on while the model works.

## Changes in the code

- `cersei-agent`: `Agent::inbox()`, delivery in `runner.rs` wherever another request follows, event
  `Steered(text)`. `AgentStream::inject_message`, so far without effect, uses the inbox.
  `aside` repairs a history with open tool calls.
- `keys.rs`: Enter, Ctrl+X, ↑ and paste during a turn.
- `transcript.rs`: rows for unsent messages and `/btw` in the live part.
- `repl.rs`: the queue after a turn, `/btw`.
- `replay.rs`: a resumed session shows steering without the added first line.

## Checked

- A user message right after a tool result, which some chat templates are said to reject:
  all chat models with a readable template on the user's oMLX render it (2026-12-30).

## Not in 3.3.0

- Steering helpers directly.
- Ending a long foreground command early because a message waits. Bash moves commands to
  the background after 60 seconds with medium and full tools anyway.
