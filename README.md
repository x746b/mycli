# MyCLI

A coding agent for your terminal, built for local models and made for a security lab.
One native Rust binary for Linux and macOS. Cloud models work too.

<img src="docs/images/mycli.png" width="640" alt="MyCLI showing /help, all commands by topic">

## What makes it different

- **Sandboxed by default.** Commands and file tools reach your project, not your SSH keys,
  tokens or the rest of your home. Leaving the sandbox takes your approval, every time.
  [More](docs/USAGE.md#sandbox)
- **See what leaves your lab.** `/audit` records outgoing traffic and names the command that
  sent it. MyCLI itself has no telemetry. [More](docs/USAGE.md#audit)
- **Made for local models.** Three tool sets to match small and large models, tools that
  forgive common mistakes, and reasoning levels read from each model's own template.
- **Everything in one menu.** `/settings` works with mouse or keyboard, for this session or
  saved to your config. [More](docs/USAGE.md#settings-menu)
- **Live.** Code, tables and files appear while the model writes them, thinking folds to one
  line, and longer work comes with a to-do list. [More](docs/USAGE.md#live-output)
- **Helper agents.** Big searches run in a context of their own and return a short report,
  with the same sandbox and approvals. [More](docs/USAGE.md#helper-agents)
- **Finishes your words.** Predictions while you type, learned on your machine from your own
  prompts, and a suggestion for the next prompt. [More](docs/USAGE.md#word-prediction)
- **Clickable paths.** Files open in your editor at the right line, Markdown opens rendered.
  [More](docs/USAGE.md#clickable-file-links)
- **Personas you can edit**, including `redteam` and `blueteam`, as plain TOML.
- **Benchmarks** for capability, refusals and behaviour. [More](bench/README.md)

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
   ```

`/settings` changes things, `/help` lists every command. Run `mycli --setup-links` once for
clickable paths in Konsole or iTerm2.

![The settings menu with the persona list open](docs/images/menu.png)

## Documentation

[Usage](docs/USAGE.md) · [All config options](config.example.toml) · [Sessions](docs/sessions.md) ·
[Context](docs/context-management.md) · [Skills](docs/skills.md) ·
[Background commands](docs/background-tasks.md) · [Benchmarks](bench/README.md) ·
[Release notes](docs/releases/)

## Thanks

Built on the [Cersei SDK](https://github.com/pacifio/cersei) by
[Adib Mohsin](https://github.com/pacifio): agent loop, tools, providers, memory and MCP.
MyCLI would not exist without it, and improvements made here were contributed back.

Word prediction uses word counts from [Tatoeba](https://tatoeba.org) (CC BY 2.0 FR) and
[OASST2](https://huggingface.co/datasets/OpenAssistant/oasst2) (Apache 2.0).

MIT License
