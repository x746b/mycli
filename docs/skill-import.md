# Importing Claude Code skills

A skill written for Claude Code names tools that mycli does not have, so running it as it is
ends in a fight with missing tools. The importer makes a mycli version of it. Your original is
only read, never changed.

    /skill skill-importer <path-or-name> [options]

    /skill skill-importer /opt/work/.claude/skills/release --check
    /skill skill-importer /opt/work/.claude/skills/release
    /skill skill-importer sherlock

The source is a skill folder, its `SKILL.md`, or a command file (`.md`). A bare name is looked up
where Claude Code keeps skills: `.claude/skills`, `.claude/commands` and `.agents/skills`, in the
project and in your home. mycli itself does not offer skills from there any more.

| Option | |
|---|---|
| `--check` | Only show what would change and what the skill needs. No model, nothing written |
| `--name NAME` | Another name for the new skill |
| `--dst DIR` | Another folder than `~/.config/mycli/skills`. Add it to `skill_paths` to use it |
| `--force` | Replace an installed skill. The old one stays as a hidden folder next to it |
| `--yes` | Install without asking, for `mycli '/skill skill-importer … --yes'` in a script |
| `--no-verify` | Leave out the second opinion; about twice as fast |

![An import: two passages reworded, the diff and the question](images/skill-import.png)

## Step by step

1. **Look first:** `--check` lists how many passages a script changes, which ones need the
   model, and what the skill needs.
2. **Pick the model:** the one that is active does the work, so `/model` first if you want a
   larger one. For security skills avoid models that decline such texts; OpenAI's often do. With a
   cloud model the passages are sent to that provider.
3. **Run it.** A line per passage: `✓` reworded, `·` left as it is, `✗` not solved. Esc stops;
   finished passages are kept, and the same command goes on from there.
4. **Read the diff** and answer `Install this skill? [y/N]`. Nothing is written before that.
5. **Finish by hand** what is listed as not solved or "please read", in
   `~/.config/mycli/skills/<name>/`. `IMPORT.md` in that folder has the whole list. Then
   `/skill reload`.
6. **Try it** on something harmless.

When the original changes, import it again with `--force`. Only new and changed passages are
asked for. Your own edits are in the backup, not in the new version.

## What happens inside

mycli leads and the model answers small questions. A skill is a set of instructions; a model that
gets a whole one, with tools in reach, may start to follow it. So the model sees one passage at a
time, in a new context, without tools.

1. **By script.** What has exactly one answer is replaced without a model:

   | Claude Code | mycli |
   |---|---|
   | `mcp__server__tool` | `tool` |
   | `Monitor(…, timeout_ms=N, command=…)` | `BackgroundStart(…, timeout=N, command=…)` and `BackgroundWait(…)` |
   | the Monitor, Monitors | the watch, watches; explained at the top of the skill |
   | `TaskStop`, `TaskOutput` | `BackgroundStop`, `BackgroundOutput` |
   | `TaskCreate`, `TaskUpdate` | `TodoWrite` |
   | sub-agents, Task tool | helpers, Agent tool |
   | the skill's own folder | its new folder |
   | `/other`, if mycli has that skill | `/skill other` |
   | `$1` in an awk program in SKILL.md | `$(1)`, the same for awk; mycli would put an argument for `$1` |

2. **By the model:** loading tools with ToolSearch, events that arrive by themselves, named
   workers and models, messages to workers, `run_in_background`, questions through a tool, plan
   mode and schedules. Each has a rule that says what to write instead.

3. **Checks by script** on every answer:
   - every command, path, address, number, option and placeholder is still there, or named as
     dropped with a reason; paths can never be dropped
   - no command, path or tool that is not in the original, the rules or mycli
   - sentences no rule is about are word for word the same
   - as many "never", "must", "only", "unless", "until" and "before" as before
   - the same list marker, heading, table columns and code fences, and about the same length
   - nothing left that only Claude Code has

4. **Second opinion.** A new request sees both versions and names any difference in meaning.

5. A rejected answer goes back with the reasons, at most three times in all. After that the
   original passage stays and is listed as not solved. If the first three passages bring nothing in
   the required form, the import stops: that model is not suitable.

What the model is told is the prompt of `skill-importer` in `skills-internal.toml`. If your own
file has no such entry, the built-in one is used. Copy it there to change it.

## What the new skill has

- `SKILL.md` with `requires-tier` and `requires-mcp` in its header. When you start the skill, mycli
  says what is missing.
- a short list of the words the import introduced (watch, background command, helper)
- all other files, unchanged. Markdown files the skill never mentions are copied, not translated.
  Links and hidden files are left out.
- `IMPORT.md`: source, date, model, needs, what was dropped and why, what to read

## Limits

- Words can be translated, a different way of working cannot. mycli's helpers do one job and
  return one report. They cannot be messaged and have no MCP tools. A skill built around several
  workers that report back needs a new workflow by hand.
- Scripts are copied, not checked. One that calls `claude` still does.
- The checks compare text. They cannot know whether the new instructions work. That is why you
  see the diff, and why the first run should be on something harmless.
