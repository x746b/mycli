# Writing a skill for mycli

The reader is a model, often a local one, that sees only this text and the user's arguments.

## The header

```
---
name: weekly-triage
description: Sort the week's error logs by cause and write a report. For log folders of the web shop.
argument-hint: "<log folder> [since=<date>]"
requires-tier: medium
requires-mcp: tracker
---
```

- `description`: what it does and when to use it, one or two sentences.
- `argument-hint`: only when there are arguments. The text gets them as `$ARGUMENTS`, or one by one:
  `$0` is the first, `$1` the second. That is one less than in a shell script.
- `requires-tier`: `medium` for Edit, Glob, Grep, TodoWrite, Agent and the Background tools, `full`
  for WebFetch and MCP tools. Leave it out when Read, Write and Bash are enough.
- `requires-mcp`: names of MCP servers. Leave it out when there are none.

## The text

- **An argument that was not given is empty.** Do not write `$1` into a sentence that needs it. Write
  once at the top: "Output: `$1`. If this is empty: `report.md`", and say "the output" from there on.
- **Name files of the skill** in SKILL.md as `${CLAUDE_SKILL_DIR}/scripts/<name>.py`. Start a script with
  `python3` or `sh` in front, so it needs no permission to run.
- **Begin with the goal** and how one sees that it is reached.
- **Number the steps.** One action each. After a step that can fail, say what success looks like and
  what to do otherwise.
- **Give the exact command**, not a description of it. Say what its output means if that is not
  obvious.
- **Give the reason** for a rule in half a sentence. A model that knows why also gets the cases right
  that the rule does not name.
- **Say what to do**, more than what not to do. Keep "never" for the few things that do damage.
- **Name the points where a person decides:** before something is deleted, sent, published or paid.
- **One example** of the result is worth more than a paragraph about it.
- **Details go into `references/`**, with the step that needs them: "Read
  `${CLAUDE_SKILL_DIR}/references/<topic>.md` before step 3." What is in SKILL.md is read every time and takes room from the work.

## What mycli has

- Read, Write, Bash always; Edit, Glob, Grep with medium tools.
- A long command: BackgroundStart, then BackgroundWait with the task ID. With a `pattern` it returns at
  each line that matches. No `sleep`, no asking again and again.
- Agent: a helper for one self-contained job. It sees only its job, has Read, Write and Bash, no MCP
  tools, and returns one report.
- TodoWrite: a list the user sees, for work with four or more steps.
- Commands run in a sandbox: the project and `/tmp` can be written, most of the home directory is not
  visible. A step that needs more should say so.
- There is no tool to ask the user. Ask in the answer and end the turn.
- In an awk program in SKILL.md write `$(1)`: mycli replaces `$1` by an argument. Files in `scripts/` and
  `references/` are not touched.

## An example

```
---
name: release-notes
description: Write the notes for a release from the commits since the last tag.
argument-hint: "<version>"
---

# Release notes for $0

Goal: `docs/releases/$0.md`, which a user understands without knowing the code.

1. Find the last tag: `git describe --tags --abbrev=0`. No tag: ask which commit to start from, and
   end the turn.
2. List the commits: `git log --oneline <tag>..HEAD`. None: say so and stop.
3. Leave out what a user does not notice, such as tests and refactoring. If a commit is unclear, read
   it with `git show --stat <hash>`.
4. Write the file with the parts New, Changed and Fixed. One line each, in words of the user:
   "Search finds umlauts", not "fix unicode normalization in query.rs".
5. Show the file and ask whether anything is missing. Do not commit: the user does that after reading.
```
