# Sandbox plan for 2.5.0

Purpose: limit the damage a model's mistakes can do. On by default for every persona.
Not a goal: containing hostile code. Malware stays in a disposable VM; hostile content is planned for 3.1.0.

## What the model can reach

| Area | Access |
|---|---|
| Working directory and allowed directories | read and write |
| `.git/hooks`, `.git/config`, `.config/mycli` inside them | read only: code there would later run outside the sandbox |
| `/tmp` | private directory, kept for the session, shared by all commands |
| System files, `/opt`, wordlists | read only |
| Tool directories in home (`~/.local/bin`, uv tools, `~/go/bin`, `~/.cargo`, `~/.rustup`) | read only, credential files hidden |
| Rest of home | hidden; a private directory for the session takes its place, so tools can keep state |
| `.env` files under `/opt` and paths in `hide` | appear empty |
| Environment variables that look like secrets | removed |
| Other processes, desktop and D-Bus sockets | hidden |

Network: the host's network, VPN included, for all personas except `blueteam`, which has none by default.
Starting mycli directly in the home directory would expose everything, so it asks for a project directory or `--no-sandbox`.

## Configuration (global config only)

```toml
[sandbox]
enabled = true
write = ["~/htb"]
read = ["~/wordlists"]
hide = ["/opt/cc-proxy-router/config.toml"]

[sandbox.personas.redteam]
write = ["~/.nxc", "~/.msf4"]

[sandbox.personas.blueteam]
network = false
```

`--no-sandbox` and `/sandbox off` turn it off for one session; `--allow DIR` and `/sandbox allow DIR` add a directory. The status line shows when it is off. The model cannot change any of this.

## Leaving the sandbox

Raw sockets and sudo do not work inside (`nmap -sS`, `responder`). The Bash tool gets an `unsandboxed` flag with a reason. It always raises an approval dialog showing the command, also after "allow for session". With `-y` there is nobody to ask, so it is refused.

## How

- **Linux:** each command starts in `bwrap`. **macOS:** `sandbox-exec` with a generated profile. It has no private mounts, so hidden files give errors instead of appearing empty, `/tmp` stays shared, and `TMPDIR` points to the session directory.
- **Fail closed:** without a working backend, commands are refused with a message naming the fix.
- **One policy, two users:** Bash and background commands go through one spawn function. Read, Write, Edit, Glob, Grep and NotebookEdit check resolved paths, symlinks included, against the same policy.
- **MCP servers and hooks** run outside: you configured them and they often need keys. `/sandbox` lists them, and `sandbox = true` on a server puts it inside.
- The audit release reuses the spawn function.

## Order of work

1. Policy: config, path decisions, unit tests.
2. Linux backend with Bash and background commands.
3. File tools.
4. Approval path, `/sandbox`, flags, status line, denial messages the model can act on.
5. macOS backend, tested on the Mac.
6. Docs. The benchmarks pass `--no-sandbox`, so scores stay comparable.

## Checked on Kali

`bwrap` 0.12 runs unprivileged. With home hidden, git, python, cargo, `nmap -sT`, DNS, `nxc` and `uv` work, `~/.ssh` is absent, masked `.env` files are empty, `/tmp` persists between commands and host processes are invisible. `nmap -sS` and `sudo` fail as described. `ping` works unless the network is off. macOS is untested.

## Known limits

- A command cannot see or signal a process that another command started; background jobs are managed with the existing tools.
- With network on, a command can still send readable files anywhere. The audit release makes that visible.
