# MyCLI

A lightweight Rust coding agent for the terminal, and a test bench for local and
cloud LLMs. Switch models and providers mid-conversation, match the toolset to
what the model can handle, plug in MCP servers, and benchmark the results.

![MyCLI showing /help](docs/images/mycli-help.png)

**Native binary · 3 tool tiers · hot-swappable models & providers · MCP · editable personas · cybersecurity benchmarks**

## Why

- **You stay in control.**
  - System prompts and personas are plain TOML you edit and reload live
  - Every tool call can need your approval
  - Commands and file tools run in a [sandbox](docs/USAGE.md#sandbox) limited to your project
  - Zero telemetry: MyCLI only talks to the servers and tools you configure
  - [`/audit`](docs/USAGE.md#audit) shows what traffic left your lab, and which command sent it
- **Tool tiers** (`simple` / `medium` / `full`) match tool complexity to the model.
- **Hot switching** between local models, local profiles and cloud providers keeps the conversation.
- **Forgiving tools** fix common slips (wrong tool-name case, aliased arguments, flattened indentation in edits).
- **Reasoning control** reads each local model's chat template to offer the levels it really supports.
- **Benchmarks** run focused capability and refusal tests and grade them with a cloud model.

## Install

Download a prebuilt binary for Linux or macOS (arm64, x86_64) from
[Releases](https://github.com/x746b/mycli/releases), or build from source
(Rust 1.85+, OpenSSL dev libraries):

```bash
git clone https://github.com/x746b/mycli && cd mycli
cargo build --release        # binary: target/release/mycli
```

## Quick start

Point MyCLI at an OpenAI-compatible server, such as [oMLX](https://omlx.ai/),
in `~/.config/mycli/config.toml`:

```toml
api_key = "your-omlx-key"            # base_url defaults to http://127.0.0.1:8000/v1

[cloud.deepseek]                     # optional: cloud providers
api_key = "sk-..."
```

```bash
mycli                                   # REPL with the first local model
mycli -m Qwen3.8-27B -t simple          # pick a model and a small toolset
mycli --cloud deepseek                  # start on a cloud provider
mycli -y "find the bug in ./test.rs"    # single-shot, auto-approve tools
```

In the REPL, `/settings` opens all settings in a clickable menu. `/help` lists
every command and `/help <command>` shows its options. Tab completes commands and subcommands.

## Documentation

| | |
|---|---|
| [Usage](docs/USAGE.md) | Configuration, CLI flags, REPL commands, reasoning, tool tiers, features, MCP, benchmarking |
| [config.example.toml](config.example.toml) | Every config option with comments |
| [Sessions](docs/sessions.md) · [Context](docs/context-management.md) | Saved sessions, global memory, compaction |
| [Skills](docs/skills.md) · [Background commands](docs/background-tasks.md) | Skill catalog, long-running commands |
| [Benchmarks](bench/README.md) | Capability, refusal and grading workflows |
| [Release notes](docs/releases/) | What changed in each version |

## Acknowledgments

MyCLI is built on the **[Cersei SDK](https://github.com/pacifio/cersei)** by
[Adib Mohsin](https://github.com/pacifio): the agent loop, tool execution,
provider abstraction, memory system and MCP client. Without it MyCLI would not
exist. Thank you. Improvements made during MyCLI development were contributed
back (tool-call streaming, message round-trips, thinking mode, Edit matching,
MCP notifications).

## License

MIT
