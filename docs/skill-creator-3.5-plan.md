# MyCLI 3.5.0: skill-creator, and a place for plugins

Status: built, 2026-12-30. How it works in the end is in skill-creator.md.

## What it is for

Someone did a task that will come back: a release, a triage, a report. The skill-creator turns
that work into a skill, so that next time one line starts it.

    /skill skill-creator                          from the work in this conversation
    /skill skill-creator notes/release.md         from a document, such as a writeup or runbook
    /skill skill-creator "weekly log triage"      from an idea, by asking questions

## What others do

- **Anthropic's skill-creator** (Apache 2.0): capture the intent, interview, draft, try with and
  without the skill, improve. Good order. But 33 KB of instructions plus graders, benchmarks and a
  browser viewer: too much for a local model.
- **oh-my-pi** (MIT): `manage_skill` and "autolearn". The model hands over name, description and
  body; code writes the header, checks the name and limits the size. Skills made by the agent are
  kept apart from the user's own and note where they came from. "One strong lesson instead of
  several vague ones."

Taken over as ideas, not as text: that order, made short, and code for whatever code can do.

## How it works

1. **Collect.** The model lists what it has: goal, inputs, steps, commands that worked, dead ends,
   corrections by the user, how one sees that it is done. In a conversation it takes them from
   there, since that is where the best material is.
2. **Ask.** At most five questions, only what is still open: what changes from time to time (these
   become arguments), what must never happen, what needs a person's decision.
3. **Draft** in the project, `skill-drafts/<name>/`: a short SKILL.md with steps and a check after
   each, details in `references/`, repeated commands as a script in `scripts/`.
4. **Check by script:** `mycli --check-skill <folder>`. Header and name; size for local models;
   files that are mentioned but missing; tools and MCP servers that mycli does not have; secrets,
   addresses, dates and home paths left over from this one time.
5. **Try.** A helper gets only the draft and an example task, and reports where it had to guess.
   It has a new context, so it sees what the text really says.
6. **Install:** `/skill add <folder>`. mycli checks again, shows the text or the diff, and asks
   `Install this skill? [y/N]`. The model cannot install anything: the sandbox keeps it out of
   `~/.config/mycli`, and a skill steers later sessions.

Leftovers of one job (step 4) matter most in a lab: a skill made from a solved machine must not
carry its passwords, addresses or answers.

## Where it lives: plugins/

    plugins/
      skill-creator/
        SKILL.md              short: the steps above
        references/writing.md how to write for local models, a good example
        references/checks.md  what the check says and how to fix it

Internal skills are single entries in a TOML file today, which cannot have files next to them.
A plugin is a folder in the repo that is built into the binary and unpacked to
`~/.config/mycli/plugins/<name>/`, where the model can read it. It is unpacked again when the
version changes; a file the user has edited is kept and named. `/skill` shows it as `[plugin]`.

For now a plugin holds one skill. Tools, personas or MCP servers in plugins can follow when there
is a second one that needs them.

## Not planned

- Learning by itself after each task. The user starts it.
- Benchmarks and viewers. `/bench` is there for models.

## Order

`--check-skill` and `/skill add` (the importer has most of the code), plugins folder, the skill,
docs, trial with a local model: once from a conversation, once from a document.
