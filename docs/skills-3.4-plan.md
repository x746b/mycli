# MyCLI 3.4.0: own skills, and a way to bring Claude Code skills over

Status: decided with the user on 2026-12-30. Built; what the importer
does in the end is in skill-import.md, which differs from this plan where reviews found better ways.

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

## Decisions

- **Own folder.** Skills come from `skills-internal.toml`, `~/.config/mycli/skills/` and a
  project's `.config/mycli/skills/`. The folders of Claude Code are not searched any more.
  `skill_paths` can add any folder. Hidden folders are skipped.
- **BackgroundWait** (medium and full tools) replaces Claude Code's Monitor: it returns when a
  job prints a line that matches, or ends. Each call goes on after the lines of the last one.
  It returns early when the user sends a message with Ctrl+X.
- **Translation by the model that is active**, normally a large local one. mycli never
  switches to a cloud model by itself. OpenAI models are a poor choice for security skills,
  since they may refuse.

## The importer

    /skill skill-importer <path-or-name> [--check] [--name N] [--dst DIR] [--force] [--yes] [--no-verify]

mycli runs the import and the model answers small questions; not the other way round. A skill is
a set of instructions, so a model with tools might follow it instead of translating it. In 1 to
5 % of the lines something is specific to Claude Code; only those are touched.

1. **Read.** SKILL.md and the Markdown files it refers to, directly or indirectly, are
   translated. All other files are copied as they are. Links that leave the skill are not
   followed.
2. **Fix by script.** `mcp__server__tool` becomes `tool`; the skill's own folder becomes the new
   one; `/other_skill` becomes `/skill other_skill`.
3. **Find.** A table of rules (pattern, meaning in mycli) marks what is left: Monitor,
   ToolSearch, SendMessage, workers, run_in_background, AskUserQuestion and so on. Text is cut
   into the smallest units that stand alone: a list item, a paragraph, a table row, a code fence.
4. **Ask,** one unit per request, in a fresh context, without tools or history. The request has
   the system text of the `skill-importer` skill (the user can edit it), the rules that match,
   the tools of mycli, the text around the unit marked as read-only, the unit, and a list of what
   must stay. The answer has a fixed form: `<translated>`, optionally `<dropped>` with one
   reason per item, or `<unchanged>` with a reason.
5. **Check by script.** Rejected, with the reason sent back, up to three tries:
   - a command, path, address, number, option or placeholder is missing and not in `<dropped>`
   - code, a path, an address or an option that is in neither the skill nor the rules
   - a tool that mycli does not have, or a Claude Code construct that is still there
   - fewer "never", "must", "only", "not" than before
   - another list marker, heading level, number of table columns or code fences
   - much longer or shorter
6. **Second opinion.** A separate request sees both versions and the rules and says SAME or
   DIFFERENT with the difference. DIFFERENT counts as rejected.
7. **Give up honestly.** After three tries the original text stays and the place is listed. When
   the first three units bring no usable answer, the import stops: wrong model.
8. **Show and ask.** Summary and diff, then `Install? [y/N]`. Nothing is written to the skills
   folder before that. An existing skill needs `--force` and is kept as a hidden backup.

Accepted units are cached by content, rules, instructions and model, so an import that was
interrupted, or a skill that changed later, asks only about what is new.

The new SKILL.md says in its header what it needs (`requires-tier`, `requires-mcp`), and mycli
says so before the skill starts. `IMPORT.md` next to it lists source, model, what was dropped and
why, and the places to look at.

## Not in 3.4.0

`htb_win_new` and `htb_linux_new` steer up to six workers that report back during the work.
mycli's helpers do one job and return one report. That needs another workflow, not other words.

## Trial

sherlock (light), chall_web (MCP), htb_win_blue (heavy), with the user's large local model.
