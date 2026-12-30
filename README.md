# MyCLI

A coding agent for your terminal, built for local models and made for a security lab.
One native Rust binary for Linux and macOS. Cloud models work too.

<img src="docs/images/mycli.png" width="640" alt="MyCLI showing /help, all commands by topic">

## What makes it different

**Feels alive**

- **Watch it work.** Code, tables and files appear as the model writes them. Thinking scrolls
  by, then folds to one line. [More](docs/USAGE.md#live-output)
- **Helper agents** take on big searches in a context of their own and come back with a short
  report. [More](docs/USAGE.md#helper-agents)
- **Talk to it while it works.** Ctrl+X sends a hint into the running work, Enter queues the
  next prompt, `/btw` asks how it is going. [More](docs/USAGE.md#while-the-model-works)
- **Brings your Claude Code skills along.** The importer adapts them to mycli's tools, checks
  every change by script and shows you the diff. [More](docs/skill-import.md)
- **Finishes your words** while you type and suggests your next prompt.
  [More](docs/USAGE.md#word-prediction)

<img src="docs/images/steering.png" width="760" alt="A side question answered, a hint and a queued prompt while a command runs">

<img src="docs/images/helpers.png" width="640" alt="Two helper agents at work, each with its latest steps">

**Keeps to its place**

- **Sandboxed by default.** Commands and file tools reach your project, not your SSH keys or
  the rest of your home. Leaving takes your approval, every time. [More](docs/USAGE.md#sandbox)
- **See what leaves your lab.** `/audit` records outgoing traffic and names the command that
  sent it. MyCLI itself has no telemetry. [More](docs/USAGE.md#audit)

**Made for local models, and for you**

- **Small or large.** Three tool sets, tools that forgive common mistakes, and reasoning
  levels read from each model's own template.
- **Everything in one menu.** `/settings`, with mouse or keyboard.
  [More](docs/USAGE.md#settings-menu)
- **Clickable paths** open in your editor at the right line.
  [More](docs/USAGE.md#clickable-file-links)
- **Personas you can edit**, `redteam` and `blueteam` included, and
  [benchmarks](bench/README.md) to compare your models.

## Get started

1. Download a binary from [Releases](https://github.com/x746b/mycli/releases), or build it
   with `cargo build --release` (Rust 1.85+, OpenSSL headers). On Linux, also install the
   sandbox: `sudo apt install bubblewrap`.
2. Point it at an OpenAI-compatible server such as [oMLX](https://omlx.ai/) in
   `~/.config/mycli/config.toml`:

   ```toml
   base_url = "http://127.0.0.1:8000/v1"
   api_key = "your-key"

   [cloud.deepseek]        # optional
   api_key = "sk-..."
   ```
3. Start it in a project:

   ```bash
   mycli                          # first local model
   mycli --cloud deepseek         # a cloud model
   mycli "find the bug in main.rs"
   mycli --resume latest          # continue where you left off
   ```

`/settings` changes things, `/help` lists every command. Run `mycli --setup-links` once for
clickable paths in Konsole, iTerm2 or herdr.

![The settings menu, showing the Assistant section](docs/images/menu.png)

## Documentation

[Usage](docs/USAGE.md) · [All config options](config.example.toml) · [Sessions](docs/sessions.md) ·
[Context](docs/context-management.md) · [Skills](docs/skills.md) · [Import skills](docs/skill-import.md) ·
[Background commands](docs/background-tasks.md) · [Benchmarks](bench/README.md) ·
[Release notes](docs/releases/)

## Thanks

Built on the [Cersei SDK](https://github.com/pacifio/cersei) by
[Adib Mohsin](https://github.com/pacifio): agent loop, tools, providers, memory and MCP.
MyCLI would not exist without it, and improvements made here were contributed back.

Word prediction uses word counts from [Tatoeba](https://tatoeba.org) (CC BY 2.0 FR) and
[OASST2](https://huggingface.co/datasets/OpenAssistant/oasst2) (Apache 2.0).

MIT License
