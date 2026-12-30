# Making your own skills

A skill is a folder with instructions for a task that comes back. `/skill <name>` starts it.
There are three ways to get one: let the skill-creator write it, write it by hand, or bring one
over from Claude Code with the [importer](skill-import.md).

## With the skill-creator

    /skill skill-creator                          from the work in this conversation
    /skill skill-creator notes/release.md         from a document, such as a writeup or runbook
    /skill skill-creator "weekly log triage"      from an idea

The first way is the best one. Do the task once with mycli, correct it where it goes wrong, and
start the skill-creator in the same conversation: your corrections become the rules.

1. It **collects** the goal, the steps, the commands that worked and what went wrong.
2. It **asks** at most five questions and waits. What differs each time becomes an argument.
3. It **writes a draft** to `skill-drafts/<name>/` in your project.
4. It **checks** the draft with `mycli --check-skill`.
5. A helper **tries** it as a dry run, knowing only the text, and says where it had to guess.
6. You **install** it: `/skill add skill-drafts/<name>`.

With `/compact` in between, the details of the work are gone from the model's memory. Make the
skill before that.

## Checking and installing

| | |
|---|---|
| `/skill add <folder>` | Check, show the whole text or what is different, ask `Install this skill? [y/N]`, install to `~/.config/mycli/skills` |
| `/skill add <folder> --check` | Only check |
| `/skill add <folder> --force` | Replace an installed skill. The old one stays as a hidden folder next to it |
| `/skill add <folder> --yes` | Without asking, if there is no error; for scripts |
| `mycli --check-skill <folder>` | The check from the shell. `--source <file>`: none of the secrets in that file may be in the skill |

Only you can install. The model cannot reach the folder with the skills, because a skill steers
later sessions. What is installed is exactly what was checked and shown.

The check finds

- **what cannot work:** no name or description, files that are named and missing, tools of Claude Code
- **what gives something away:** passwords, keys, hashes and flags. It compares the skill with the
  conversation, or with `--source`, too. A secret is shown with its first three characters only
- **what belongs to one job:** addresses, dates and home directories
- **what makes it hard to follow:** a very long SKILL.md, files nobody mentions, open ends

It compares text and does not understand it. A secret that looks like an ordinary word and is not
named as one ("the door code is rosebud") is not found. **Read a skill before you install or share
it**, above all one made from a writeup.

## By hand

```
~/.config/mycli/skills/release-notes/
  SKILL.md             the header and the steps
  references/          details that one step needs
  scripts/             commands that are the same each time
```

[writing.md](../plugins/skill-creator/references/writing.md) says what a local model can follow, and
has an example. `/skill reload` after changes in that folder.

## Plugins

The skill-creator is a plugin: a skill that comes with mycli and has several files. In the
repository they are in `plugins/<name>/`; mycli unpacks them to `~/.config/mycli/plugins/`. You can
change them there. A file you have changed is not replaced by a newer mycli, which says so once;
delete it to get the new one. A skill of your own with the same name wins.

To add one to mycli: put the folder into `plugins/`, add its files to the list in
`crates/mycli/src/plugins.rs`. A test makes sure that none is forgotten and that it passes the check.
