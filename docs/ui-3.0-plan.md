# MyCLI 3.0.0: live, modern UI

Status: agreed 2026-12-22, steps 1 to 6 done.

Changed after trying steps 1 and 2: the user likes the look with frames and keeps
it. There is no second style and no style setting. The "modern" sketches below
stay as a record of the first idea; what holds is one block per tool call, live
output and folded thinking.

## Goals

1. A modern style without frames around tools and code. The current look stays available.
2. A live UI: code, file writes and commands appear while the model generates them.
3. Same syntax colours, tables and typeset LaTeX as now.
4. Thinking folds to one line when the model is done thinking.
5. The model's to-do list is visible and updates in place.
6. Small: no new dependencies, binary under 12 MB (2.8.0: 10.8 MB, already stripped).

Clean look, in contrast to omp: one accent colour, grey for everything
secondary, green and red only for results and diffs. Syntax colours only in code.
No emoji, no filled backgrounds, no nested boxes.

Not in 3.0.0: typing predictions and prompt suggestions
(see 3.1.0 below), full-screen mode, mouse in the conversation, themes, a new line editor.

## How it looks

Modern, while the model writes a file:

    ✻ Thought for 8s · ctrl+o

    ● I'll add a greeting script.

    ✎ Write  hello.py                                  writing · 42 lines
        38  def greet(name):
        39      return f"Hello, {name}!"
        40
        41  if __name__ == "__main__":
        42      print(greet("wor▌

    ────────────────────────────────────────────────────────────────────
     ›
    ────────────────────────────────────────────────────────────────────

The same block, waiting for approval. The question belongs to the block:

    ✎ Write  hello.py                                        43 lines
         1  #!/usr/bin/env python3
         …  +41 lines · ctrl+t
        43      print(greet("world"))

      Create this file?   Yes    Yes, don't ask again    No

And finished:

    ✎ Write  hello.py   ✓ 43 lines

Today an approved call is on screen twice: once as the dialog, once as the
result. In 3.0.0 it is one block that changes state.

Code in an answer: the language in grey, two columns of indent, no frame.
Tables keep their borders. Nerd style: today's frames, on the same live engine.

To-do list, above the input while there is open work. One line per item, the
current one bright, at most five rows; it disappears when all is done:

      ✓ Read the parser
      ▸ Add the new option
        Update the tests                                             1 of 3

## How it works

The screen has three parts, the approach omp uses:

- **History**: finished blocks, in the terminal's own scrollback. Scrolling,
  selecting and copying work as they do now. Never repainted, except by the
  full redraw 2.8.0 introduced for resizes.
- **Live**: the block being generated. Repainted at most 30 times a second,
  only rows that changed.
- **Dock**: input and footer, always at the bottom. Text typed while the model
  works is visible there; today it is kept but not shown.

Rows that have scrolled away cannot be changed, which sets the rules:

- A live tool or thinking block shows its last rows (thinking 6, writes 15,
  less on a small terminal). It gets its final form when it moves to history.
- Code in an answer goes to history line by line, so any length works.
- A table grows row by row in the live part and is final when it ends.
- Ctrl+O shows or hides all thinking by redrawing the transcript.

## What changes in the code

- `cersei-agent`: pass tool input on as it arrives. The providers already
  deliver it and `runner.rs` drops it. Two new events: tool input started, and
  tool input delta. Execution still waits for the complete, validated input.
- `partial.rs`, new: reads `content`, `new_string` or `command` out of
  unfinished JSON. For display only.
- `blocks.rs`, new: answer, code, table, thinking, tool, notice. Each block has
  a state and draws itself for a width and a style.
- `live.rs`, new: the live part and the dock.
- `transcript.rs`: holds blocks instead of closures.
- `repl.rs`: the approval dialog moves into the tool block. Commands stay.
- Kept as they are: `latex*.rs`, tables, links, sandbox, audit, settings menu.

Style is one setting, `tui = "modern"` or `"nerd"`: in `/settings`, or `/tui nerd`.
Switching redraws the conversation at once.

## Steps

Each step is a commit that works and passes all tests.

0. **Check first.** Done. oMLX: see Risks. The answer line at the right edge (Mac
   screenshot 2): the first line is wrapped without counting the `● ` marker, so
   it can fill the last column. The new layout indents the whole answer by two
   columns and counts them.
1. **Blocks.** Done. Move drawing into `blocks.rs`; output stays identical to 2.8.0.
2. **Live part and dock**, with streaming code and tables. Done.
3. **Live tool input**, approval inside the block. Done.
   With oMLX, which sends calls in one piece: a "working · 12s" clock.
4. **Thinking** folds; empty thinking blocks are not shown. Done.
5. **To-do list.** Done. Measured with Qwen4-35B: used for a six-step job only, same
   results with and without it. `TodoWrite` exists in `cersei-tools` but no tool tier offers it.
   Add it to medium and full, never to simple, with a switch in `/settings`
   (`todos`, on by default). Compare benchmark results before and after:
   one more tool can distract a small model.
6. Readable summaries for background tools instead of raw JSON. Done. (The modern
   style and its setting are dropped, see above.)
7. Trial on Kali and Mac, screenshots, README, release.

## Risks

- **oMLX holds tool calls back.** Measured on 0.8.7 with
  Qwen_Qwen4-35B-A3B-oQ8e-mtp: a 3067-character write arrived in one piece after
  3.5 s of silence, on the chat, messages and responses endpoints alike. By
  default mycli can only show a running "working · 12s" clock.
  omp 19.8.9 has the same limit: with the same model its write arrived in one
  piece after 5.4 s. What streams there is the thinking, where the model often
  drafts the code first.
  Decided: mycli keeps the normal way and shows the clock. Rejected: sending the
  tools in `chat_template_kwargs`, which makes oMLX stream the raw call. It is
  undocumented, needs a parser per call format, and changes the prompt slightly.
- **Flicker or stray lines** in tmux, Konsole or iTerm2. Every state is tested
  in a real terminal with resizes, as in `tests/test_resize.py`.
- **Piped output and `mycli "prompt"`** must not change; compared byte for byte
  with 2.8.0.
- **Approval safety.** The dialog shows the final validated input, never the
  partial preview, and keys pressed before it opens never answer it.

## After 3.0.0: typing help (3.1.0)

Both show grey text after the cursor. Tab or → accepts it, typing on ignores it.

- **Word prediction** while typing. Done, 2 MB and 12 MB of memory. Local and without a model: omp ranks words by
  the user's own earlier prompts plus an English word-pair list, in microseconds.
  mycli would build this from its existing prompt history at start and store
  nothing new. A list like omp's adds 2.6 MB to the binary, which the
  user accepts for the comfort. Watch the memory (omp's model takes about 50 MB)
  and use word data with a clear licence.
- **Next prompt suggestion** when a turn ends. Done. This is an extra request to the
  current model, which writes the user's likely next message. On by default for
  local models. Off for cloud providers, where every suggestion costs money. It
  is cancelled as soon as the user types.
