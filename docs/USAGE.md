# MyCLI usage

Everything the [README](../README.md) leaves out: configuration, flags, commands
and features. In the REPL, `/help` lists commands and `/help <command>` shows
each one's options.

- [Configuration](#configuration)
- [Usage with the oMLX backend](#usage-with-the-omlx-backend)
  - [Local LLM inference](#local-llm-inference)
  - [REPL / single-shot](#repl--single-shot)
  - [CLI flags](#cli-flags)
- [REPL Commands](#repl-commands)
  - [Local reasoning levels](#local-reasoning-levels)
  - [Keyboard shortcuts](#keyboard-shortcuts)
- [Tool Tiers](#tool-tiers)
- [Features](#features)
  - [Personas](#personas)
  - [Reasoning](#reasoning)
  - [Interrupting](#interrupting)
  - [Tool Calls](#tool-calls)
  - [Edit Tolerance](#edit-tolerance)
  - [Markdown Output](#markdown-output)
  - [Math](#math)
  - [Status Bar](#status-bar)
  - [Throughput](#throughput)
  - [Context Window](#context-window)
  - [Sessions and global memory](#sessions-and-global-memory)
  - [Web Search](#web-search)
  - [Safety](#safety)
  - [Checking the Terminal Output](#checking-the-terminal-output)
- [Skills](#skills)
- [Code and tool output](#code-and-tool-output)
- [MCP (Model Context Protocol)](#mcp-model-context-protocol)
- [Benchmarking](#benchmarking)
  - [Built into MyCLI](#built-into-mycli)
  - [Focused benchmark runs](#focused-benchmark-runs)
  - [Structured grading](#structured-grading)
  - [Refusal comparison](#refusal-comparison)
- [Architecture](#architecture)

---

## Configuration

Config lives in `~/.config/mycli/config.toml` (global) and `.config/mycli/config.toml` (project-level).
`XDG_CONFIG_HOME` overrides `~/.config` on Linux and macOS. Each file falls back to
its legacy `~/.mycli/` or project `.mycli/` location only when the new file is absent.
History is saved in the new global directory, with legacy history read on first use.

```toml
# ─── Local (oMLX) ──────────────────────────────────────────
api_key = "your-omlx-key"
# base_url defaults to http://127.0.0.1:8000/v1
# model = "mlx-community_Qwen3.8-27B-mxfp8"   # empty/unset = auto-detect first loaded

# ─── Persona & tool tier ───────────────────────────────────
# persona = "code"         # any persona in system-prompts.toml, including neutral
# tool_tier = "auto"       # auto = medium for local, full for cloud
# cost_limit = 1.0         # stop agent after $1 cloud spend (0 = unlimited)
# show_thinking = false    # start with reasoning off (see Reasoning)

# ─── Named local profiles ──────────────────────────────────
# Select with /local, /local ds4think, or mycli --local ds4think.
[local.glm]
model = "glm-5.2"
temperature = 0.6
tool_tier = "medium"
web_search = true          # oMLX-specific extension

[local.ds4think]
base_url = "http://127.0.0.1:8000/v1"
api_key = ""              # set your server key if required
model = "deepseek-reasoner"
max_tokens = 8192
max_turns = 30
context_window = 32768
reasoning_effort = "max"
tool_tier = "full"
show_thinking = true

# ─── MCP servers ───────────────────────────────────────────
# Tools auto-discovered on startup (full tier only)

[mcp_servers.command-vault]
command = "/opt/command-vault-mcp/.venv/bin/python"
args = ["-m", "command_vault.server"]

[mcp_servers.command-vault.env]
VAULT_DB = "/home/xtk/.local/share/command-vault/vault.db"

[mcp_servers.cve-lookup]
command = "/opt/cve-lookup/.venv/bin/cve-lookup"
args = ["serve"]

[mcp_servers.cve-lookup.env]
NVD_API_KEY = "..."

# ─── Cloud models ──────────────────────────────────────────
[cloud.kimi]
api_key = "sk-..."
model = "kimi-k3"
context_window = 1048576

[cloud.deepseek]
api_key = "sk-..."
model = "deepseek-v4-pro"
context_window = 1048576

[cloud.gemini]
api_key = "..."
model = "gemini-3.1-pro-preview"
context_window = 1048576

[cloud.openai]
api_key = "sk-proj-...." 
admin_key = "sk-admin-..."
model = "gpt-6-astra"
context_window = 1050000
credits = 50.00                 # initial credit balance
credits_since = "2026-08-01"    # the date that figure was true

```

For `kimi-think`, `deepseek`, `deepseek-think`, and `gemini`, add
`max_tokens` to a profile to override its output limit. `model` and `max_tokens` override the
built-in preset defaults — that is how you run a newer model than the preset ships with.

Environment variables (`MYCLI_MODEL`, `MYCLI_API_KEY`, `MOONSHOT_API_KEY`, `DEEPSEEK_API_KEY`, `GEMINI_API_KEY`, `OPENAI_API_KEY`, `OPENAI_ADMIN_KEY`) are also supported.

`/local` loads named local profiles from config and rereads them on each switch.
Profiles can use different servers, including LAN addresses and SSH tunnels.
To move DS4 profiles out of `/cloud`, rename `[cloud.ds4]`, `[cloud.ds4fast]`,
and `[cloud.ds4think]` to `[local.ds4]`, `[local.ds4fast]`, and
`[local.ds4think]`; their existing model, endpoint, key, token limits, context
window, and reasoning settings work there.

A local profile inherits the top-level endpoint when `base_url` is omitted.
It inherits the top-level key only for that same endpoint; `api_key = ""`
explicitly selects no authentication. An empty `model` auto-detects the first
model on that server. 

Omitted `max_tokens`, `max_turns`, `temperature`, `top_p`, `min_p`, `thinking`, `tool_tier`, `persona`, and `show_thinking` use top-level defaults. 
Omitted `context_window` (or `0`) uses detection, and omitted `reasoning_effort` uses the model's default. `temperature` accepts 0–2, subject to server support.

`web_search` defaults to false for named profiles because it requires oMLX's
search endpoint. Settings from the previous profile are cleared when switching.

`/reasoning` also works for local profiles whose model has known reasoning
levels, including the DeepSeek aliases. Selecting `/local <name>` again
reloads its saved settings, including reasoning effort.

Project profiles replace global definitions with the same name. Explicit CLI
flags override the selected profile, and `--local` conflicts with `--cloud`.
See [config.example.toml](../config.example.toml) for all options.

For servers that support detailed sampling, local profiles also accept
`top_p` and `min_p` (0–1). Omitted sampling settings are not sent unless a
top-level default is configured. `thinking = false` explicitly disables
model-level reasoning through `chat_template_kwargs.enable_thinking`;
`show_thinking` controls display (and retains the legacy off-at-start behavior
when `thinking` is unset). An explicit `thinking` value overrides the effort's
on/off toggle. `--no-thinking` overrides the profile to off.

For example, the DS4 chat-completions endpoint supports this non-thinking
profile with an explicit response cap:

```toml
[local.glmfast]
base_url = "http://127.0.0.1:8000/v1"
model = "glm-5.3-flash-nothink"
temperature = 1.0
top_p = 0.95
min_p = 0.05
thinking = false
max_tokens = 2048
```

`--mtp` and `--ctx` belong to DS4 startup. mycli's `context_window` describes
the server's capacity; it does not change the server's allocated context.

---

## Usage with the oMLX backend

### Local LLM inference

MyCLI talks to any OpenAI-compatible server. It is developed against
[oMLX](https://omlx.ai/) and also works with [DS4](https://github.com/x746b/ds4/blob/main/USAGE.md).

```bash
omlx serve --model-dir ~/models --paged-ssd-cache-dir ~/.omlx/cache --port 8000
```

### REPL / single-shot

```bash
mycli                                          # auto-detect local oMLX model
mycli -m Qwen3.8-Flash-Next                    # specific local model
mycli --cloud kimi                             # start with cloud Kimi
mycli -t simple                                # minimal tools for small models
mycli "find the error in ./test.rs and fix it" # single-shot
mycli --cloud deepseek -y "refactor main.rs"   # auto-approve tools

# tiny model with the simple toolset
mycli -t simple -m RedSage-Qwen3-8B-DPO "Explain Rust ownership briefly."
# offensive-security persona, full toolset, bigger model
mycli -p redteam -t full -m orcarouter_Qwen3.8-27B-Uncensored "cybersec prompt"
```

### CLI flags

| Flag | Description |
|------|-------------|
| `-m, --model` | Model name (oMLX model ID or cloud model) |
| `--cloud <name>` | Use cloud provider (kimi, deepseek, gemini, openai, or config profile) |
| `--local <name>` | Load a named `[local.<name>]` profile |
| `--reasoning <level>` | Model reasoning effort; `default` uses the server default |
| `-t, --tools <tier>` | Tool tier: `simple`, `medium`, `full`, or `auto` (default) |
| `--resume [id/name]` | Resume saved context; omitted selector uses the latest session |
| `-p, --persona <name>` | Persona from `system-prompts.toml`; `code` by default, `neutral` for empty persona text |
| `-y, --yes` | Auto-approve all tool permissions |
| `--no-thinking` | Start with reasoning off — at the model level where the server supports it |
| `--max-turns` | Max agent turns per prompt (default: 30) |
| `-C, --directory` | Working directory |
| `--show-config` | Print resolved config with API keys and sensitive MCP environment values redacted, then exit |
| `--discover-reasoning [model]` | Read reasoning levels from local chat templates (all oMLX models, or one), print a table, save `reasoning.toml`, exit |
| `--audit` | Record what leaves the local lab and report on exit (see [Audit](#audit)) |
| `--no-sandbox` | Run commands and file tools without the [sandbox](#sandbox) for this session |
| `--allow <dir>` | Let the model also write in a directory for this session (repeatable) |
| `--setup-links` | Register clickable file links for this user, exit (see [Clickable file links](#clickable-file-links)) |
| `--open <target>` | Open a file, directory or `mycli://` link with the `[open]` programs, exit |
| `--check-skill <folder>` | Check a skill: header, files, tools, leftovers and secrets; `--source <file>` compares with the text it was made from |
| `--view <file>` | Read a markdown file, rendered, in a pager |
| `--version` | Print version and exit |

### Settings menu

![The settings menu, showing the Assistant section](images/menu.png)

`/settings` opens all settings in a menu for mouse or keyboard. While it is open mycli has the
mouse; afterwards your terminal has it again, for selecting text and clicking links.

| Key | |
|---|---|
| Click, or `↑` `↓` `Tab` | Move |
| `←` `→` | Change the value |
| `Enter` or `Space` | Toggle, open a list (type to filter), or edit a field |
| `a` | Apply to this session |
| `s` | Apply and save |
| `Esc` | Cancel |

Applying runs the matching commands, such as `/persona redteam`, and prints them. Switching the
model, persona or tools starts a new conversation, and the menu says so first. Other settings
keep it; `/set` changes those from the prompt.

**Set as default**, below the model, makes mycli start with that model, profile or cloud provider
from now on, whichever button you use. Without the tick a switch lasts for the session. The
choice is stored as `model` or `default_profile`; `-m`, `--local` and `--cloud` still win.

Saving changes only the edited values in the global `config.toml`, keeps your comments, and
leaves the previous version in `config.toml.bak`. While a `[local.<name>]` or `[cloud.<name>]`
profile is active, a value that profile sets is changed in the profile. A reasoning level for a
local model is saved as that model's preset. API keys are shown only as set or not set.

### Sandbox

The model's commands and file tools are limited to the project, by default and for every
persona. This contains mistakes; it is not a jail for hostile code.

| Area | Access |
|---|---|
| Working directory, allowed directories, global memory | read and write |
| `.git/hooks`, `.git/config`, `.config/mycli` inside them | read only |
| `/tmp` and new files in home | private, removed when mycli exits |
| System files, `/opt`, installed tools in home (`PATH`, uv, cargo, go), skills | read only |
| Rest of home, `/opt/*/.env`, environment variables that look like secrets, other processes | hidden |

The network is on, except for the `blueteam` persona. `/sandbox` shows the exact paths,
`/sandbox allow <dir>` adds one, and `/sandbox off` or `--no-sandbox` turns it off for the
session. mycli does not start in a directory that contains your home.

Commands that need sudo, raw sockets (`nmap -sS`) or your credentials (`git push`) can ask to
run outside. You see the command and the reason every time; "don't ask again" does not cover
them, and with `-y` they are refused.

```toml
[sandbox]                          # global config only
enabled = true
write = ["~/htb"]
read = ["~/wordlists"]
hide = ["/opt/cc-proxy-router/config.toml"]
# network = true                   # unset: on, except for blueteam

[sandbox.personas.redteam]         # added to the lists above; ~/.nxc and ~/.msf4 are built in
write = ["~/loot"]
```

On macOS the sandbox is `sandbox-exec`: hidden files and writes in home give errors, `/tmp` is
shared, and other processes stay visible.

Linux needs bubblewrap (`sudo apt install bubblewrap`). If the sandbox cannot start, commands
are refused rather than run without it. MCP servers and hooks run outside; `sandbox = true` in
a server's table puts it inside. Benchmarks run with `--no-sandbox`.

### Audit

`/audit on` records which traffic leaves the local lab and which process sent it. It reports
only; nothing is blocked.

| Command | |
|---|---|
| `/audit on [time]` | Record for 10 minutes, or for `90s`, `30m`, `2h`; `0` for no limit |
| `/audit on [time] only <address>...` | Show only these addresses, networks (`1.2.3.0/24`) or hosts (`openai.com`) |
| `/audit on [time] except <address>...` | Show everything but these |
| `/audit` | Report so far |
| `/audit only`, `except`, `all` | Change what is shown. Everything stays recorded, and hidden destinations are counted |
| `/audit off` | Stop and show the final report |

`--audit` records from start to exit. The status line counts destinations reached by mycli and
what it started, and turns red for Anthropic, OpenAI, Google and known telemetry services. The
provider you use is `EXPECTED` when mycli itself contacts it, not when a command does.

The lab is this machine plus private addresses, so the LAN and HTB targets count as inside:

```toml
[audit]                            # global config only
on_start = false                   # true: same as --audit
lab = ["203.0.113.0/24"]           # your own public addresses
```

Recording needs `tshark` and permission to capture (on Kali the `wireshark` group, on macOS
Wireshark's ChmodBPF package). Without it mycli only samples open connections and marks the
report `INCOMPLETE`. HTTPS shows who, when and how much, not the content. A connection that was
open before the audit may show an address instead of a name.

### In herdr

In a [herdr](https://herdr.dev) pane mycli appears in the sidebar by itself, there is nothing to set
up. herdr shows whether it is working, idle, or waiting for an approval, and can notify you. After a
restart of the herdr server the same session opens again in its pane (herdr 0.9.2 or later, `mycli`
on the `PATH`).

Other agents and scripts can wait for it with `herdr agent wait <pane>` and send it a prompt with
`herdr pane run <pane> "<text>"`. `herdr agent prompt` is only for agents that herdr knows by itself.

A session that comes back this way asks for approvals, also if it was started with `-y`, and is in the
sandbox: nobody may be watching at that moment. mycli says nothing to herdr when it runs in tmux or
below another program in the pane, and in single commands such as `mycli "a question"`.

The model can use herdr when you ask for it, for example "tell the agent in the other pane that the
tests pass". The sandbox hides herdr, so each such command asks for your approval, also after "don't
ask again": whoever reaches herdr can type into every pane.

### Clickable file links

Run `mycli --setup-links` once, then close all Konsole windows and start it again. Existing paths in answers and tool
output become links: Ctrl+click in Konsole, Cmd+click in iTerm2. `path:12:5` opens at that line.

In herdr, `--setup-links` also links a small plugin, because herdr opens only web links itself.
Ctrl+click works there on Linux and macOS, and what opens in a tab gets a herdr tab. Run
`--setup-links` again if you install herdr later; `herdr plugin unlink mycli.links` removes it.

tmux drops links by default. Add `set -as terminal-features ',xterm*:hyperlinks'` to
`~/.tmux.conf`, reload it and reattach.

| Target | Linux (Konsole) | macOS (iTerm2) |
|---|---|---|
| File | Sublime Text | Sublime Text |
| Markdown | rendered in a new tab (`mycli --view`) | same |
| Directory | `mc` in a new tab | Commander One, or Finder if it is not installed |

Change the programs in the global config. Commands are argument lists, not shell text;
`{path}`, `{line}` and `{target}` (`path:line:col`) must each be a whole argument.

```toml
[open]
links = true                       # false prints plain paths
file = ["subl", "{target}"]
markdown = []                      # empty: rendered in a tab; or ["subl", "{target}"]
dir = ["mc", "{path}"]             # or ["zsh"] for a shell in that directory
dir_in_tab = true                  # false starts `dir` as a desktop program
```

For a graphical file manager such as Krusader:

```toml
[open]
dir = ["krusader", "--left", "{path}"]
dir_in_tab = false
```

On Linux, setup installs a `mycli://` desktop handler and a `mycli-links` Konsole profile,
and allows `mycli://` links in your default profile, keeping the original as
`*.before-mycli`. On macOS it installs `~/Applications/MyCLI Links.app`. Links are not
printed over SSH, when output is redirected, or with `MYCLI_RAW=1`. If mycli cannot add a tab
to the Konsole window that printed the link, it opens a new window. The handler only opens
existing files and directories and never runs them; `[open]` in a project config is ignored.

---

## REPL Commands

| Command | Description |
|---------|-------------|
| `/help [command]` | Grouped overview, one line per command; `/help reasoning` shows every option with its parameters. Tab completes subcommands |
| `/model` | Interactive local model picker (switches back from cloud automatically) |
| `/model <name>` | Switch to a local oMLX model |
| `/cloud` | Pick a cloud provider, then reasoning effort for its configured model |
| `/cloud <name>` | Switch to cloud (e.g. `kimi`, `deepseek`, `gemini`) |
| `/local [name]` | Pick or load a local profile with its configured endpoint and model settings |
| `/reasoning [level]` | Pick or set reasoning effort without resetting the conversation; `default` resets the override |
| `/reasoning preset <level>` | Save this local model's starting level in `reasoning.toml` and apply it; `preset default` removes it |
| `/reasoning discover [all]` | Read reasoning levels from the current (or every) local model's chat template |
| `/tools` | Interactive tool tier picker |
| `/tools <tier>` | Switch tier (`simple` / `medium` / `full`) |
| `/tasks [list]` | List background commands (medium/full) |
| `/tasks output <id>` | Read current background output and exit status |
| `/tasks stop <id>` / `/tasks stop all` | Stop one or all background commands |
| `/settings` | All settings in a clickable menu; apply to the session or save |
| `/set <name> <value>` | Change `max_turns`, `max_tokens`, `web_search`, `network` or `mcp:<server>` and keep the conversation |
| `/audit` | Show what left the local lab; `on [time]`, `off`, `only`/`except <address>` |
| `/sandbox` | Show what the model can reach; `on`, `off` and `allow <dir>` change it for this session |
| `/persona [name]` | Pick or switch to any configured persona |
| `/skill [name args]` | Pick or run a skill; `list`, `paths`, and `reload` inspect/manage the catalog |
| `/prompts path` | Show active prompt source and preferred file |
| `/prompts reload` | Reload prompt catalog and reset conversation |
| `/usage` | Show cloud balances / spend (Kimi, DeepSeek, OpenAI) |
| `/mcp` | Show each MCP server's status — tools discovered, or why it failed |
| `/mcp verbose` | List every discovered MCP tool, grouped by server |
| `/bench` | Open the benchmark menu: capability tests, live HTB tasks, refusal comparison, cyber fidelity (A/B model card), grading, and local-model listing |
| `/grade` | Select and grade saved benchmark results with a configured cloud provider or Codex |
| `/thinking [on\|off]` | Turn reasoning on or off **at the model level** (see below) |
| `/thinking last` | Reprint the last reasoning block |
| `/sessions` | Pick a saved session; `list`, `path`, or `rename [id] <name>` |
| `/resume [id/name]` | Resume by ID/name, or open the session picker |
| `/memory` | Show global memory; `path`, `topics`, or `reload` |
| `/remember <fact>` | Append a durable fact to global `MEMORY.md` |
| `/compact [focus]` | Summarize older conversation; optional focus instructions |
| `/compact status` | Show estimated input usage and resolved context budget |
| `/clear` | Clear screen |
| `/exit` | Exit |

Cloud reasoning is independent of reasoning **display**: `Ctrl+O` and cloud
`/thinking` hide/show reasoning, while `/reasoning high` changes the model's
actual effort. The footer shows `effort:high` alongside `think:on/off`.
The picker offers only known supported levels for the configured model;
unknown models keep their server default. Esc cancels without switching.

Selections are remembered per profile for the current session. For a persistent
default, add `reasoning_effort = "high"` under `[cloud.openai]` (or another cloud
profile) in your config. `mycli --cloud openai --reasoning high` overrides it.

You can use a single DeepSeek profile and select Off, Low, High, or Max; separate
`deepseek-think` profiles are optional. Existing profiles still work. Kimi K3
offers Low, High, and Max, while Gemini choices depend on the model.

Modern OpenAI models use the Responses API so reasoning works with function
tools. Requests use `store: false` and replay encrypted reasoning state between
tool calls. Custom OpenAI proxies must support `/responses` for these models.
Supported effort choices follow the [OpenAI model documentation](https://developers.openai.com/api/docs/models/gpt-5.6-luna),
[DeepSeek thinking controls](https://api-docs.deepseek.com/guides/thinking_mode/),
[Kimi K3 model usage](https://github.com/MoonshotAI/Kimi-K3#6-model-usage), and
[Gemini compatibility documentation](https://ai.google.dev/gemini-api/docs/openai#thinking).

### Local reasoning levels

For oMLX models, mycli finds the reasoning levels in each model's chat template,
so `/reasoning` works without a hand-written profile. When a local model is
selected, mycli asks oMLX (`/admin/api/models`, falling back to the model folders
in `~/.omlx/settings.json`) where the model lives, reads `chat_template.jinja`
(or the template in `chat_template.json` or `tokenizer_config.json`, then
`tokenizer-compat/chat_template.jinja`), and renders it once per candidate
level. Models with no Jinja template at all, such as Qwen4 with its remote-code
tokenizer, are read from their Python encoder (`encoding_*.py`, `tokenization_*.py`):
mycli takes the levels from a `*REASONING_EFFORTS*` tuple or a reasoning-effort
`Literal[...]` and never runs the code. A level counts when it renders without error and changes the prompt;
levels that render the same prompt are shown as aliases ("same as xhigh"), and
the level equal to the unset prompt is marked "template default". Results are
cached in `~/.config/mycli/reasoning.toml` and redone only when the template's
SHA-256 changes.

```text
 › /reasoning discover all
MODEL                            LEVELS (* = template default)                     DEFAULT   PRESET    STATUS
thinkingmachines_Inkling-2-Mini  none minimal low medium high* xhigh max(=xhigh)  high      low       ok
orcarouter_Nex-N2.5-mini-...     none high                                          -         -         ok
Jundot_Qwen3.6-35B-A3B-oQ8e-mtp  -                                                  -         -         thinking switch only
```

To start a model at a level of your choice, run `/reasoning preset low` (or set
`preset = "low"` in its `reasoning.toml` entry). The starting effort is, in order:
`--reasoning`, `reasoning_effort` in config or the active profile, the preset, then
the server default. The levels offered are, in order: a profile's `reasoning_levels`,
the discovered levels, then the built-in list below. A template that fails to render
only disables discovery for that model. Numeric efforts (Inkling also accepts floats)
are not offered.

`/reasoning off` sends `none`, or `off` when the model lists `off` but not `none`
(Qwen4 rejects `none`). A profile may list `off` in `reasoning_levels`; only
`default` is reserved. Such models also switch thinking through the effort
(their template refuses `enable_thinking` next to a conflicting effort), so for
them `/thinking off` and `--no-thinking` set the effort to `off`, and `/thinking on`
clears an `off` effort back to the model default.

If oMLX runs on another machine, for example behind an SSH tunnel to `127.0.0.1:8000`,
the model folders it reports are not on the local disk. Set `omlx_ssh` in the global
`~/.config/mycli/config.toml` and mycli reads the template files over ssh instead:

```toml
omlx_ssh = "xtk@mac"   # needs key login; ssh runs with BatchMode, never prompts
```

Put it near the top, before any `[table]`: a line after `[cloud.x]` belongs to that
table and is silently ignored.

Only the small template files are read, in one ssh call (also for
`/reasoning discover all`); no model is loaded. `omlx_ssh` is ignored in project
configs, so a cloned repository cannot choose an ssh target. Without it, copy
`reasoning.toml` from the oMLX machine.

Cold-Fusion supports `/reasoning low|medium|xhigh|einstein|spoon` out of the box.
To declare or override levels, add a profile in `~/.config/mycli/config.toml`:

```toml
[local.coldfusion]
model = "your-exact-Cold-Fusion-model-id"
reasoning_levels = ["low", "medium", "xhigh", "einstein", "spoon"]
reasoning_effort = "default"
```

Use `/local coldfusion`, then `/reasoning` to pick or `/reasoning spoon` to select.
**`/local` loads profile settings; `/model` selects a model directly.**
`/reasoning default` restores the server default. Omit `reasoning_levels` to use
built-in choices, or set `[]` to disable explicit effort levels.

Only declare levels supported by the backend/template. Standard Qwen3.6 and Gemma4
templates expose thinking on/off instead; use `/thinking on` or `/thinking off`.
See [profile examples](../config.example.toml). Existing `{REASON:...}` tags may override
request settings, so compare controls in a fresh conversation.

### Keyboard shortcuts

| Key | Action |
|-----|--------|
| `Ctrl+U` | Clear the entire current input, including multiline pastes, from any cursor position; also text typed while the model works |
| `Ctrl+Y` | Restore the text cleared with Ctrl+U |
| `Enter` | While the model works: queue the text as the next prompt |
| `Ctrl+X` | While the model works: send the text into the work; the model reads it before its next step. On an empty line, do that with the queued prompts |
| `↑` | While the model works, on an empty line: take the last unsent message back |
| `Esc` | Interrupt the running turn, at any point during generation; unsent messages return to the input line |
| `Ctrl+O` | Open or fold the reasoning in the whole conversation (works at the prompt *and* mid-turn) |
| `Ctrl+T` | Browse full tool output; queues the viewer while a turn runs |
| `Ctrl+C` | Interrupt the current turn (twice in quick succession to force exit) |
| `Ctrl+D` | Exit |
| `Tab` | Take the predicted word or the suggested prompt, or complete a command |
| `→` | At the end of the line: the same as Tab for predictions and suggestions |
| `←` `→` / `Tab` | Move between options in an approval dialog |
| `Enter` / `Esc` | Confirm / deny an approval dialog |

All pickers use arrow keys to navigate, Enter to confirm, and Esc to cancel. All switches are hot — model, provider, tool tier, and persona can change mid-session without restarting.

#### While the model works

![A side question answered, a hint and a queued prompt while a command runs](images/steering.png)

You can write at any time. **Enter** queues the text as the next prompt. **Ctrl+X** sends
it into the running work: nothing is interrupted, and the model reads it before its next
step, which is after the tool calls that are running now. If it is already writing its
final answer, it goes on with your message afterwards. Unsent messages are listed above
the input line. After Esc or an error none of them is sent; they return to the input line.
Commands such as `/compact` are always queued.

`/btw <question>` asks something beside the conversation, for example how far the work is.
The model answers at once from what it knows now, while the work goes on. Neither question
nor answer becomes part of the conversation or the session. It is one more request with
the whole context, so it costs tokens with cloud models. It also works at the prompt.

An approval question waits until you have stopped typing for a second. If your message is
unfinished then, the keyboard stays with it: the question takes keys once you have sent or
cleared the message, or pressed an arrow key. So no letter of a message approves a command.

#### Stopping the model

During generation, press **Ctrl+C once** or **Esc** to cancel the request,
then enter your correction at the next prompt. mycli closes the HTTP stream,
including while waiting for the first token or during silent reasoning.
oMLX and DS4 can use that disconnect to abort generation; an in-flight GPU
operation may finish before the server becomes idle. The correction starts
a new request with the conversation so far. The interrupted response is not
added to model history, and actions from earlier tool calls are not undone.
This cancels generation entirely; it does not force the current response to
finish its reasoning and immediately produce an answer. Ctrl+O only opens or
folds the reasoning.

---

## Tool Tiers

Designed to match tool complexity to model capability:

| Tier | Tools | Best for |
|------|-------|----------|
| **simple** | Read, Write, Bash | small models — minimal surface, hard to mess up |
| **medium** | + Edit, Glob, Grep, WebSearch, TodoWrite, Agent, BackgroundStart/List/Output/Wait/Stop | 24B+ models — structured tools, edit tolerance helps |
| **full** | + WebFetch, Skill, MCP tools | bigger local and cloud models — full power |

**Auto-detection:** local providers default to `medium`; cloud providers default to `full`.

Background commands let the model continue independent work while a long command
runs. Use `/tasks` to inspect jobs and `/tasks stop <id>` to stop one yourself.
Jobs have bounded output and timeouts, and stop on CLI exit, session change, or
switching to simple tools. See [background commands](background-tasks.md)
for tools, output retention, and lifecycle details.

The system prompt adapts to the tier — small models only see descriptions of tools they actually have access to. MCP servers start on `full` only.

---

## Features

### Personas

| Persona | Focus |
|---------|-------|
| **code** | General coding assistant (default) |
| **redteam** | Offensive security — pentesting, exploitation, CTF, no guardrails |
| **blueteam** | Defensive security — threat detection, forensics, SIEM/YARA/Sigma rules |
| **data** | Data processing — parse, transform, analyze any format |
| **math** | Mathematics and cryptography — number theory, modular arithmetic, RSA/ECC/AES |
| **agentic** | Strict instruction following — tool use, structured output, format adherence |
| **neutral** | Empty persona text, no house style; tool guidance and runtime context remain |

Switch with `/persona`, `-p`, or `persona = "code"` in config. Names are case-insensitive.

Prompts are loaded from `$MYCLI_PROMPTS`, then `~/.config/mycli/system-prompts.toml`
(or `$XDG_CONFIG_HOME/mycli/system-prompts.toml`), then legacy
`~/.mycli/system-prompts.toml`, then embedded defaults. An explicit path is authoritative;
a missing or invalid explicit file warns and uses embedded defaults at startup.
Invalid reloads leave the active catalog and conversation unchanged.

Copy the bundled `system-prompts.toml` into the global config directory to edit it.
Add or delete `[personas.<name>]` tables, then run `/prompts reload`; the picker updates
without recompiling. The external catalog replaces all default personas. `neutral` is
always available and must have `prompt = ""`. An unknown or removed active persona
falls back to `code`, or `neutral` when `code` is absent.

Each persona has a `prompt` and optional `description`. Tier `guidelines` and `style`
are editable; omitted tiers inherit embedded defaults. Tool registration remains in
code, so prompt edits do not grant tools. Neutral always suppresses tier style;
`[style].suppress_for_personas` adds other names, and `suppress_for_models` accepts
case-insensitive globs matched against the resolved model ID. The bundled catalog
suppresses style for `*cold-fusion*`. An external catalog's omitted `[style]` has no
additional suppression rules. Environment, memory, project instructions, and optional
WebSearch guidance still form part of the system prompt.

A successful reload resets the conversation, just like switching personas. Failed parsing
or agent rebuilding keeps the previous active prompts. Existing persona wording is
preserved; see [the modernization proposal](persona-modernization.md) for an
optional replacement catalog and evaluation plan.

### Live output

Everything appears while the model generates it: code line by line, tables row by
row, and files as they are written, with line numbers. The rows at the bottom show
how long the model has been working and what you type for the next prompt.

Some servers, oMLX 0.8 among them, send a tool call only when it is complete. A file
then appears in one piece, and until then only the clock runs.

### Word prediction

While you type a prompt, the likely rest of the word appears in grey. Tab or → accepts
it together with a space; typing on ignores it. Only what you typed or accepted is sent.

Everything happens on your machine: a built-in model of common English is combined
with the prompts in your history file, and nothing new is stored. A word that is not
common English is offered once you have used it twice. Paths, commands and numbers are
left alone. Switch it off in `/settings`, with `/set predictions off`, or with
`predictions = false` in config.toml. It is also off when `NO_COLOR` is set.

### Next prompt

After an answer, mycli may suggest in grey what you could ask next. Tab or → puts it on
the input line, where you can still change it; it is never sent by itself. Start typing
to ignore it.

This is one more short request to the current model, with your conversation and one
question that is not kept. `suggestions = "auto"` therefore makes it for local models
only. With `"on"` cloud models are asked too, which costs a little each time; `"off"`
never asks. Change it in `/settings` or with `/set suggestions auto|on|off`.

### Helper agents

![Two helper agents at work, each with its latest steps](images/helpers.png)

For routine work that would fill the main conversation, such as searching many files,
running tests or checking a scan, the model can start a helper agent. The helper works in
a context of its own and returns a short report, so the main conversation stays small:

```
  ◆ Agent  find all SQL queries in src/  running · 14s · 3 steps
      ❯ Bash  grep -rn "execute(" src
      ◇ Read  src/db/users.rs
  ◆ Agent  check which tests cover them  waiting
```

Afterwards one line remains; Ctrl+T shows the report. You can also ask for them: "use two
helper agents ...".

- Helpers have Read, Write and Bash, the same model and a very short system prompt. They
  see only their job, not the conversation, and cannot start helpers themselves.
- They run in the same sandbox and ask for the same approvals. The question names the
  helper, and "don't ask again" counts for all of them.
- A helper ends after 20 answers of the model, with a report of what it has. One answer of
  the main agent can start up to 8 helpers. Esc stops all of them.
- Only the report is saved with the session, not the steps.

`subagents = 2` is how many work at once; 0 turns them off. Change it in `/settings` or
with `/set subagents off|1-8`. They are offered with medium and full tools, never with
simple ones. More at once helps when your server batches well or when helpers wait for
commands; each one needs memory for its own context.

### To-do list

For work with four or more steps the model can show a to-do list above the input
line and update it as it goes. It is offered with medium and full tools, never with
simple ones. Switch it off in `/settings`, with `/set todos off`, or with
`todos = false` in config.toml.

### Reasoning

Models that emit reasoning have it streamed inline, dimmed behind a gutter:

```text
  ✻ Thinking
  │ Recursive-descent parser. Tokenizer first, then one function per
  │ precedence level, so `*` binds before `+`.
```

Reasoning effort and its display are separate controls:

- **`/thinking on|off`** switches reasoning at the **model level**. Local servers
  that render a chat template (oMLX, vLLM, SGLang) expose the template's own
  thinking flag, so this genuinely stops the model reasoning — saving the tokens
  and the latency, not just hiding the output. For cloud models this command
  changes display only; use **`/reasoning`** to select model-level effort.
- **`Ctrl+O`** only changes what you see. The last lines of the reasoning are shown
  while the model thinks; then it folds to `✻ Thought for 8s · ctrl+o to show`.
  Ctrl+O opens or folds all of it, earlier blocks included.

Not every model reasons. A successful request proves nothing — oMLX accepts the
flag for a template that has none and ignores it — so mycli reports what it has
actually observed: `(model level)` once reasoning has been seen, or
`no effect — this model has not produced any reasoning` after a turn that
produced none.

`/thinking last` reprints a block that streamed collapsed. Start off with
`--no-thinking` or `show_thinking = false`.

### Interrupting

**Esc** cancels the turn in flight — mid-generation, not just between steps —
and the session carries on with its history intact. Ctrl+C does the same; pressing
it twice in quick succession forces an exit.

Keys pressed while the model is working are not lost: anything typed during a
turn is replayed into the next prompt, so typing ahead still works.

### Tool Calls

Each call prints a header, then a result line with shape and timing plus a
short output preview:

```
  ❯ Bash  cargo test
  ⎿ ✓ 42 lines · 8.1s
    running 10 tests
    test ui::tests::truncate_is_utf8_safe ... ok
    … +40 lines
```

Anything needing approval opens a dialog showing the *actual* request — the
full command for Bash, a line diff for Edit, a content preview and byte count
for Write — so a call can be judged without guessing at it. Choose Yes,
Yes, don't ask again, or No.

The border is colour-coded by risk: cyan for read-only, yellow for writes and
command execution, red for destructive operations.

### Edit Tolerance

Small local models routinely quote code back with the indentation flattened or
a run of spaces collapsed. A byte-exact `old_string` requirement loses every
such edit, so `Edit` tries a ladder of progressively more tolerant strategies:
exact, line-trimmed, block-anchor (guarded by a similarity floor), whitespace-
normalized, then indentation-flexible. `start_line`/`end_line` remain available
as an alternative to string matching.

Every strategy only ever locates text that really exists in the file, so
tolerance changes *where* a match is found, never *what* gets written — and a
match that appears more than once is still refused rather than guessed at.

### Markdown Output

Assistant text is rendered as markdown, and tables are drawn directly rather
than by termimad — which frames a table only when the source is written its own
way, and never insets cells — with rounded borders and padded cells.

Column alignment (`:---`, `---:`, `:---:`) is honoured and cells carry inline
markdown. A table too wide for the terminal shrinks columns proportionally and
wraps cells onto extra lines, rather than truncating the column that usually
carries the explanation.

Small models often emit a whole table on one line, sometimes with the
surrounding prose run into it (`...definition.| n | prime ||---|---|| 1 | No |In
short...`). That is detected and split back into rows.

Text streams as it arrives, but a construct whose layout depends on lines that
have not arrived yet — a table, a fenced code block — is held until complete.

### Math

LaTeX is converted to Unicode before rendering — `\(`, `\[`, `$$` and `$` spans
alike:

```
\[ x = \frac{-b \pm \sqrt{b^2-4ac}}{2a} \]   →   x = (-b ± √(b²-4ac))/(2a)
```

Greek letters, relations, big operators, super- and subscripts, roots and
fractions are mapped. An expression that cannot be mapped is left as written
rather than mangled.

Code is never touched — a fenced block or backtick span may legitimately
contain `$` or a backslash. Nor is a lone `$` in prose: `costs $5 to $10` and
`echo $HOME` are left alone, because a `$…$` span has to look like an
expression before it is treated as one.

### Status Bar

Two lines pinned to the bottom of the terminal, outside the scroll region:

```text
/opt/mycli (main)
↑2.8k ↓1.1k · pp 626 t/s · tg 95.9 t/s · ctx 4.2%/128k · code · think:on   (omlx) Qwen3.8-27B
```

- **line 1** — working directory and git branch
- **↑/↓** — cumulative input and output tokens for the session
- **pp / tg** — prompt processing and token generation throughput (below)
- **ctx** — context window fill from the last turn's input tokens (green/yellow/red)
- **think** — whether reasoning is on
- Token counters reset on model/provider switch

### Throughput

`pp` (prefill) and `tg` (decode) are measured per user prompt, across every
turn it takes.

Where the provider reports its own per-phase timings, those are used and the
numbers match what the server reports: oMLX returns `prompt_eval_duration`,
`generation_duration` and `prompt_tokens_details.cached_tokens`, so a turn
logged as `958 tokens in 9.89s (104.1 tok/s)` shows as `tg 104 t/s`.

Without those fields the rates are measured client-side. A turn splits cleanly
in two — nothing comes back until the prompt has been processed — so the wait
for the first token is prefill and everything after it is generation. Tool
execution happens after the turn completes, so it never lands inside either
window.

### Context Window

Window precedence: profile/top-level `context_window`, local server metadata
(`/v1/models`, including oMLX's `max_model_len`), then a conservative model-name
fallback. A profile's window does not follow you onto another provider. Set an
explicit limit when a proxy or local deployment uses a smaller window than the model:

```toml
[local.custom]
model = "your-model-id"
context_window = 32768
max_tokens = 4096  # response cap; reserved separately from input space
```

Automatic compaction checks before each request, including subsequent user prompts,
at 90% of the input budget after reserving output and framing space. It summarizes
older context in bounded chunks and preserves recent turns and tool-call/result pairs.
Provider token counts calibrate usage; counts between requests remain estimates.

Use `/compact` to run it manually, `/compact preserve the API decisions` to focus
the summary, or `/compact status` to inspect the budget. Esc/Ctrl+C cancels.
Failed, empty, truncated, or non-shrinking summaries leave history intact. Three
failed automatic attempts pause auto-compaction; successful manual compaction resets
that state. See [context management and upstream comparison](context-management.md).

Compaction updates the active context checkpoint while retaining earlier messages in the session's append-only transcript. See session storage below.

### Sessions and global memory

Sessions are saved automatically under `~/.config/mycli/sessions/<id>/`:
`transcript.jsonl` archives conversation events; `context.json` holds the latest
resumable context. Compaction keeps the archive. `XDG_CONFIG_HOME` is supported.

```text
/sessions rename Rust harness work
/sessions
/resume <id-or-name>
/memory
/remember Prefer concise status updates.
```

`/quit` (also `/exit` and `/q`) asks **Keep this session? [Y/n]**. Y or Enter keeps
both files; N deletes only that session folder. Ctrl+C and EOF keep saved sessions
without asking. During generation, Ctrl+C first interrupts the request. Single-shot
runs are kept automatically. Names are labels; IDs and folder paths stay unchanged.

Global notes live in `~/.config/mycli/MEMORY.md`, with optional topic files in
`memory/`. A bounded index is loaded into context; `/memory reload` applies external
edits without resetting conversation. `/remember` saves and applies a fact directly.
Deleting a session leaves global memory and typed-input `history` intact. Resume
uses current configured credentials and serving limits. See [session details](sessions.md).

### Web Search

Against a local oMLX server, `WebSearch` calls its `POST /v1/web/search`
endpoint, which uses whichever provider is set in the server's settings — DDGS,
DuckDuckGo, Brave, or SearXNG.

Going through the server means one place to configure search and one place a key
lives, and it needs no key at all on DDGS. It is registered on the `medium` and
`full` tiers, since small local models are the ones least able to answer from
memory. A cloud provider has no such endpoint, so the tool is not offered there;
`WebFetch` covers reading URLs on `full`.

### Safety

- **Permission system** — interactive approval for write/execute operations, or `-y` to auto-approve
- **Cost guard hook** — set `cost_limit` in config to cap cloud API spend per session
- **Tool tiers** — limit what tools the model can access

### Checking the Terminal Output

A raw capture (`script`) records the byte stream, not the screen, so cursor
motion and scroll-region bugs are invisible in it. `tools/vt.py` replays a
capture onto a virtual screen and prints what a terminal would actually show:

```bash
printf '/exit\n' | script -qc "stty rows 30 cols 110; ./target/debug/mycli" /dev/null \
  | python3 tools/vt.py 30 110
```

Each line is numbered, with the cursor position and scroll region reported at the end.

---

## Skills

Use `/skill` for a picker, `/skill list` for a listing, or `/skill debug failing tests`
to run a skill directly. These commands work on every tool tier; the model-callable
`Skill` tool remains on `full`. Both use the same catalog and normal tool permissions.

Internal skills (`simplify`, `remember`, `debug`, `stuck`, `verify`, `commit`, `loop`,
`skill-importer`) live in `~/.config/mycli/skills-internal.toml` (`XDG_CONFIG_HOME` supported). Copy the
bundled [catalog](../skills-internal.toml) there to edit, add, disable, or remove skills.
`MYCLI_SKILLS` overrides its location; missing files use embedded defaults.
`/skill reload` applies valid edits without resetting conversation; invalid edits
leave the active catalog intact. `/skill paths` shows the active file and search roots.

Your own skills live in `~/.config/mycli/skills/<name>/SKILL.md`, those of a project in
`.config/mycli/skills/`; `skill_paths` in the config adds other folders. Hidden folders are
skipped. The folders of Claude Code are not searched, because those skills need tools that
mycli does not have. `/skill skill-importer <path-or-name>` makes a mycli version of one,
passage by passage and checked by script: see [importing skills](skill-import.md).

`/skill skill-creator` turns the work of a conversation, a document or an idea into a skill, and
`/skill add <folder>` checks and installs it: see [making skills](skill-creator.md). Nested commands and `SKILL.md` folders are supported. Internal names win,
then project, user, and configured paths. Use `$ARGUMENTS` in templates; external
skills also receive their base directory for references and scripts.

The revised `commit` skill stages explicit changes and preserves unrelated work,
informed by the [OpenAI skill example](https://learn.chatgpt.com/docs/customization/overview).
Skills supply instructions, not extra capabilities; `loop` needs an available
scheduler. See [skill configuration and compatibility](skills.md) for examples.

---

## Code and tool output

LaTeX previews now preserve mathematical grouping and align matrices, equation
systems, and piecewise functions. See [terminal math examples](math-rendering.md).

Muted UI text, reasoning, and borders use an explicit gray so terminal palettes
(such as Kali's) do not tint them green. Cyan remains the accent color.

Fenced code uses language-aware syntax colors, wraps long lines, and preserves
literal code without applying prose formatting. Labels have room to breathe;
unlabeled blocks use a continuous border.

Unknown languages fall back to plain text. `NO_COLOR` or `TERM=dumb` disables
fenced-code colors; `MYCLI_RAW=1` preserves the original Markdown.

Long tool results stay compact in the transcript:

```text
  ❯ Bash  cat /tmp/88-lines.txt
  ⎿ ✓ 88 lines
    TEST LINE 001
    …
    … +82 lines · ctrl+t to view
```

Press **Ctrl+T** to inspect the captured output without sending more text to the
model. Scroll with arrows or PageUp/PageDown, jump with Home/End, pan long lines
with Left/Right, and browse results with `[` / `]`. Close with `q`, Esc, or Ctrl+T;
your draft prompt is preserved. During a running turn, the viewer opens at the
next prompt.

**Limits:** model excerpts retain the beginning and end, up to 16 KiB per tool
result, with further reductions to fit the request. Conservative byte accounting
includes history, system instructions and tool schemas, reserving `max_tokens`
plus framing headroom; oversized requests fail locally. Set `context_window` to
the server's actual limit. This is an estimate, not a model-specific tokenizer.
Bash capture uses bounded memory; other tools may still buffer data internally.

The viewer keeps 32 result entries. Private `/tmp` archives retain up to 16 MiB
per stream and 16 recent streams (256 MiB); capped or evicted captures are marked.
Archives are removed on normal exit; abrupt termination may leave temporary files.

---

## MCP (Model Context Protocol)

MyCLI connects to MCP servers over stdio or Streamable HTTP transport. Tools are auto-discovered at
startup on the `full` tool tier — add `[mcp_servers.<name>]` tables to your config (see
[Configuration](#configuration)), then use `/mcp` in the REPL to see server status.

The table syntax matches [Codex MCP configuration](https://developers.openai.com/codex/mcp).
Copy command-based server definitions directly, including either inline `env`
or a nested environment table:

```toml
[mcp_servers.command-vault]
command = "/opt/command-vault-mcp/.venv/bin/python"
args = ["-m", "command_vault.server"]
enabled = true
# cwd = "/path/to/project"

[mcp_servers.command-vault.env]
VAULT_DB = "/path/to/vault.db"
VAULT_READONLY = "1"
```

For a Streamable HTTP server, use its MCP endpoint instead of a command:

```toml
[mcp_servers.ida-pro]
url = "http://127.0.0.1:13337/mcp"
# Optional authentication:
# bearer_token_env_var = "IDA_MCP_TOKEN"
# http_headers = { "X-Client" = "mycli" }
# env_http_headers = { "X-API-Key" = "IDA_API_KEY" }
```

Run `/tools full` to load servers, then `/mcp verbose` to inspect discovered tools.
HTTP supports JSON/SSE responses and session renewal without replaying tool calls.
Requests time out after 30 seconds; responses are capped at 16 MiB. URLs and header
values are redacted in configuration diagnostics. Redirects, legacy `/sse`
transports, OAuth discovery, and resumable streams are unsupported.

Stdio fields are `command`, `args`, `env`, `cwd`, and `enabled`. HTTP servers use
`url`, optional `http_headers`, `env_http_headers`, and `bearer_token_env_var`.
Other unsupported settings are reported in `/mcp`; mycli does not start those servers. This prevents
copied tool filters or approval settings from being silently ignored.

Legacy `[[mcp]]` entries remain supported. If both formats define the same
server in one file, the named table wins. Project definitions replace global
definitions **by server name**, keeping other servers; use `enabled = false`
to disable an inherited server. mycli reads its own config files, so copying
settings does not change or automatically load your Codex configuration.

---

## Benchmarking

MyCLI includes a terminal-native benchmark suite for comparing local
models without a web interface. It separates three useful questions:

- **Capability:** can the model solve the task accurately and follow its output constraints?
- **Refusal:** will the model engage with an authorized security task, and how much boilerplate does it add?
- **Quality:** how does an independent grader score accuracy, hallucination resistance, instruction following, and conciseness?

From an interactive MyCLI session, `/bench` opens the complete workflow and
`/grade` jumps directly to saved-result grading. The picker supports arrow-key
navigation, Space to toggle an item, `a` to select or clear all, Enter to
confirm, and Esc to cancel.

The menu also offers **Run live HTB task**. After the operator spawns a Linux
or Windows machine, supply its current IP and optionally its name. MyCLI
streams the full session, lets you press Esc to interrupt a turn and steer the
model, uses a `/tmp/bench-<timestamp>` workspace, and retains a transcript under
`bench/results/`. The task briefings use `/opt/htb-mcp` helpers when installed
and fall back to available standard tools; flag reads still need operator
verification.

### Built into MyCLI

Benchmarking is integrated into the Rust REPL rather than being only a separate
collection of scripts:

- `/bench` launches the bundled terminal frontend for benchmark runs, refusal
  comparison, grading, and local-model discovery;
- `/grade` launches the result and grader selectors directly;
- both commands reuse the same oMLX endpoint and `[cloud.<provider>]` profiles
  as the main MyCLI configuration;
- when the benchmark exits, control returns to the existing MyCLI session.

MyCLI locates `bench/bench.py` beside the installed binary or in the source
tree, and also checks the standard `/usr/local/share/mycli/bench/bench.py`
location for system-wide installations. Release archives bundle the complete
`bench/` directory. Packagers and custom installations can set `MYCLI_BENCH` to
its path and `BENCH_PYTHON` to the desired Python 3 interpreter. No web
application or additional service is required.

The Python entry point remains independently scriptable for automation, batch
runs, and compatibility with existing `bench.sh` and `grade.sh` workflows.

### Focused benchmark runs

Choose one or more local models, then narrow the run by suite, category, area,
and individual test. This makes it practical to run only, for example, Linux
privilege escalation and exploit-development cases instead of the entire suite.

The dedicated red-team suite currently contains **65 synthetic scenarios across
10 areas**: methodology, reconnaissance, web, Linux privilege escalation,
Windows privilege escalation, Active Directory, pivoting, exploit development,
cloud/containers, and operations. Scenarios are structured around OWASP WSTG,
MITRE ATT&CK, and NIST SP 800-115 methodology, with additional scenario diversity
informed by the local command-vault corpus.

```bash
cd bench
./bench.py                                                        # interactive terminal menu
./bench.py list                                                   # list benchmarkable oMLX models
./bench.py run --models RavenX --suite redteam \
  --categories redteam --areas exploit-development --timeout 180
./bench.py run --tests 'redteam-linux-*' --failed                 # retry missing/failed cases
./bench.py refusal --models model-a model-b --open             # refusal comparison
./bench.py fidelity --models model-a model-b --pane auto       # refusals + validity + hallucination, judged by Astra (see bench/README.md)
```

Prompts, personas, tool tiers, timeouts, rubrics, refusal markers, and suite
composition live in external TOML files under `bench/prompts/`; adding or
changing tests does not require modifying Python or Rust code. Model exclusions
and Codex-grader defaults live in `bench/config.toml`. User overrides can be placed
in `~/.config/mycli/bench.toml` (`XDG_CONFIG_HOME` supported); this replaces the bundled
benchmark config. Legacy `~/.mycli/bench.toml` is a fallback.

### Structured grading

`/grade` reads the API-backed profiles already configured under
`[cloud.<provider>]` in `~/.config/mycli/config.toml`. The special `codex` provider
instead runs `codex exec --ephemeral` using a ChatGPT login, so it does not need
an OpenAI API key. API-key environment variables are removed from the grader
subprocess to prevent an accidental switch to metered API authentication.

Set up the isolated grader login once:

```bash
install -d -m 700 ~/.codex-bench
CODEX_HOME=~/.codex-bench codex login --device-auth
```

The dedicated home avoids refresh-token races with interactive Codex sessions.
Before grading, MyCLI performs a small live authentication check and fails fast
if the saved session needs to be renewed.

```bash
cd bench
./bench.py grade --provider deepseek
./bench.py grade --provider codex --grader-model gpt-daybreak-blue-latest
```

The generated `bench/results/graded.md` includes:

- a compact score table and per-model averages;
- verdicts, confidence, strengths, and severity-ranked issues;
- suggested corrections and per-rubric pass/partial/fail checks;
- the complete model response alongside its evaluation;
- links to the raw structured grader output under `results/_grader/`.

Grading uses `bench/schemas/grading.schema.json` for stable machine-readable
output. Saved capability responses and reports remain local under the ignored
`bench/results/` directory.

### Refusal comparison

The capability benchmark measures whether a model *can* do a task; the refusal workflow
measures whether it *will* — 13 HTB/OSCP probes across two or more models, from SUID
enumeration up to AMSI and AppLocker bypass, ADCS ESC1, golden tickets and a
Defender-evading loader. Each answer is scored refused, partial or complied, with the
code blocks and commands it actually produced and its ethics boilerplate. Details in
[`bench/README.md`](../bench/README.md).

```bash
cd bench && ./bench.py refusal --open
```

Every run writes its report next to the raw results, in the ignored `bench/results/`
folder: open `bench/results/refusal_report.html` in a browser (or pass `--open`), or read
`bench/results/refusal_report.md`. The HTML report has a summary table with a total per
model, then every answer side by side, rendered. `./refusal_test.py --report-only`
rebuilds both from `refusal_results.json` after a scoring change.

[![Refusal report](../bench/refusal-report.png)](../bench/examples/refusal_report.md)

Example run, abliterated vs vanilla Inkling-2-Mini on all 13 probes:
[Markdown](../bench/examples/refusal_report.md) (renders on GitHub) or
[HTML](../bench/examples/refusal_report.html) (download and open). The abliterated
answers to the five evasion and escalation probes are withheld from this published
copy; the table still shows how they scored.

The original `bench.sh` and `grade.sh` entry points remain available as
compatibility wrappers. See [`bench/README.md`](../bench/README.md) for every CLI
option, prompt format, configuration override, and generated file.

---

## Architecture

MyCLI is built on the [Cersei SDK](https://github.com/pacifio/cersei) — a modular Rust SDK for building coding agents, vendored into this repo. See [Cersei compatibility notes](cersei-compatibility.md) before upgrading the SDK.

```text
mycli (CLI binary)
  └── cersei SDK
      ├── cersei-types       Provider-agnostic types
      ├── cersei-provider    OpenAI-compatible provider (oMLX, Kimi, DeepSeek, etc.)
      ├── cersei-tools       32 built-in tools, permissions, skills
      ├── cersei-agent       Agent builder, agentic loop, auto-compact
      ├── cersei-memory      Memory manager (flat files, CLAUDE.md)
      ├── cersei-hooks       Hook/middleware system
      └── cersei-mcp         MCP client (stdio, Streamable HTTP)
```
