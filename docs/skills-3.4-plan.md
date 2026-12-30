# MyCLI 3.4.0: own skills, and a way to bring Claude Code skills over

Status: proposal, not started. Needs the user's decisions below.

## The problem

mycli loads skills from Claude Code's folders. They show up in `/skill`, but they are
written for Claude Code's tools. Measured on the user's skills in /opt/htb-mcp (2026-12-30):

| Skill | Size | What mycli lacks or names differently |
|---|---|---|
| htb_win_blue | 72 KB with references | Monitor 21x, ToolSearch 3x, SendMessage/TaskStop 2x |
| htb_win_new | 151 KB | Monitor 19x, workers 23x, SendMessage/TaskStop 13x |
| chall_* | 13 to 59 KB | mostly plain instructions; `.claude/` paths, few worker mentions |
| sherlock* | 11 to 35 KB | nearly as they are; one or two tool names |

So most skills need a light edit, and four need a real rewrite. The picker also lists
deleted skills from `~/.claude/skills/.trash`.

## Proposal

**1. Own folder.** Skills come from `skills-internal.toml`, `~/.config/mycli/skills/` and a
project's `.config/mycli/skills/`. `.claude/commands`, `.claude/skills` and `.agents/skills`
are no longer searched. `skill_paths` stays, so anyone can add a folder back. Hidden
folders are skipped everywhere.

**2. `/skill import [name]`** lists the Claude Code skills found in the old places and
translates one, in three steps:

1. *Check, by script.* Copies the skill to a new folder and lists what does not fit, with
   file and line: unknown tools, MCP servers that are not configured, workers, `.claude/`
   paths, other skills it calls, and its size against the model's context window.
2. *Rewrite, by the model.* A new internal skill, `translate-skill`, gets that list, a table
   of equivalents and the tools of the current tier. It works file by file and changes only
   what the list names. The original is never touched.
3. *Check again, by script.* What is left is shown. The user sees the diff and accepts it;
   only then is the skill installed.

`/skill check <name>` runs step 1 alone, also for skills written by hand.

**3. Equivalents**

| Claude Code | mycli |
|---|---|
| Agent/Task with a named worker | `Agent`: 20 steps, Read/Write/Bash, no memory of the conversation, so the job text must hold everything |
| Bash `run_in_background`, TaskOutput, TaskStop | BackgroundStart, BackgroundOutput, BackgroundStop |
| Monitor (wakes the model on an event) | nothing today, see decision 2 |
| ToolSearch | drop it: MCP tools are loaded from the start, with full tools only |
| `mcp__server__tool` | the tool's own name |
| TaskCreate/TaskUpdate | TodoWrite |
| SendMessage to a worker | not possible; start a new helper with the result |
| AskUserQuestion | ask in the text and end the turn |

A skill can state what it needs in its header (`requires: tier, mcp servers, persona`).
mycli then says before the start what is missing instead of failing half way.

## Decisions for the user

1. **Old folders:** no longer searched at all (proposed), or kept behind a setting?
2. **Waiting for events:** the blue and red lanes live from Monitor. Proposed: a small
   `BackgroundWait` tool that returns when a job ends or prints a line that matches a
   pattern, or after a time limit. Without it, translated skills must poll.
3. **Who translates:** the current model (proposed; a cloud model can be chosen with
   `/cloud` first), or always a cloud model? htb_win_new is about 40k tokens, a lot of careful
   editing for a 35B model.

## Order

Own folder and `/skill check`, then BackgroundWait, then import. Trial with sherlock
(light), chall_web (MCP) and htb_win_blue (heavy).
