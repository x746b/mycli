//! Clickable file links.
//!
//! mycli prints ordinary scrollback, so the terminal owns mouse clicks. Paths
//! are therefore wrapped in OSC 8 hyperlinks with our own `mycli://` scheme,
//! and the desktop hands a clicked link back to `mycli --open`, which picks the
//! program by file type. `mycli --setup-links` registers that handler; no link
//! is printed before it has run.
//!
//! Anything on the machine may invoke the handler, and models can print links
//! too. It only ever passes an existing file or directory to a program chosen
//! in the *global* config. It never runs the target.

use crate::config::OpenConfig;
use anyhow::{bail, ensure, Context, Result};
use std::ffi::{OsStr, OsString};
use std::io::{IsTerminal, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

const PREFIX: &str = "mycli://open";
const SCHEME: &str = "mycli://";
/// Name of the Konsole profile whose command is `mycli --open-here`.
const KONSOLE_PROFILE: &str = "mycli-links";

// ─── Targets ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
struct Target {
    path: PathBuf,
    line: Option<u32>,
    col: Option<u32>,
    /// Konsole D-Bus service and window that printed the link.
    konsole: Option<(String, String)>,
}

fn encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode(text: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let hex = |b: Option<u8>| b.and_then(|b| (b as char).to_digit(16));
        match (hex(bytes.next()), hex(bytes.next())) {
            (Some(h), Some(l)) => out.push((h * 16 + l) as u8),
            _ => bail!("malformed link"),
        }
    }
    Ok(out)
}

/// `:1.71` and `/Windows/1`, as Konsole exports them; anything else is refused.
fn konsole_ref(service: &str, window: &str) -> Option<(String, String)> {
    let service_ok = service.strip_prefix(':').is_some_and(|s| {
        !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '.')
    });
    let window_ok = window.strip_prefix("/Windows/").is_some_and(|s| {
        !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
    });
    (service_ok && window_ok).then(|| (service.into(), window.into()))
}

impl Target {
    fn url(&self) -> String {
        let mut url = format!("{PREFIX}{}", encode(self.path.as_os_str().as_bytes()));
        let mut sep = '?';
        let mut add = |key: &str, value: String| {
            url.push_str(&format!("{sep}{key}={value}"));
            sep = '&';
        };
        if let Some(line) = self.line { add("line", line.to_string()); }
        if let Some(col) = self.col { add("col", col.to_string()); }
        if let Some((service, window)) = &self.konsole {
            add("konsole", encode(format!("{service}{window}").as_bytes()));
        }
        url
    }

    /// Accept a `mycli://` link or, for use from a shell, a plain path.
    fn parse(text: &str) -> Result<Self> {
        let mut target = Target { path: PathBuf::new(), line: None, col: None, konsole: None };
        if let Some(rest) = text.strip_prefix(PREFIX) {
            let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
            target.path = PathBuf::from(OsString::from_vec(decode(path)?));
            for (key, value) in query.split('&').filter_map(|pair| pair.split_once('=')) {
                match key {
                    "line" => target.line = value.parse().ok(),
                    "col" => target.col = value.parse().ok(),
                    "konsole" => {
                        let value = String::from_utf8(decode(value)?).unwrap_or_default();
                        target.konsole = value.find('/').and_then(|i| konsole_ref(&value[..i], &value[i..]));
                    }
                    _ => {}
                }
            }
        } else {
            ensure!(!text.starts_with(SCHEME), "unsupported link");
            target.path = std::path::absolute(text)?;
        }
        ensure!(target.path.is_absolute(), "link path is not absolute");
        ensure!(!target.path.as_os_str().as_bytes().iter().any(u8::is_ascii_control), "link path contains control characters");
        let kind = std::fs::metadata(&target.path)
            .with_context(|| format!("cannot open {}", target.path.display()))?;
        // Opening a FIFO or device could block or have side effects.
        ensure!(kind.is_file() || kind.is_dir(), "{} is not a file or directory", target.path.display());
        Ok(target)
    }

    fn is_markdown(&self) -> bool {
        self.path.extension().and_then(OsStr::to_str)
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown"))
    }
}

// ─── Printing links ─────────────────────────────────────────────────────────

struct Printer {
    base: PathBuf,
    konsole: Option<(String, String)>,
}
static PRINTER: OnceLock<Option<Printer>> = OnceLock::new();

/// Decide once per process whether links are printed. Off until this is called.
pub fn init(config: &OpenConfig, base: &Path) {
    let set = |name: &str| std::env::var(name).is_ok_and(|v| !v.is_empty() && v != "0");
    let usable = config.links
        && installed()
        && std::io::stdout().is_terminal()
        && std::io::stderr().is_terminal()
        && std::env::var("TERM").as_deref() != Ok("dumb")
        && !set("MYCLI_RAW")
        // The click would be handled on the machine in front of the user,
        // where these paths mean something else.
        && !set("SSH_CONNECTION");
    let _ = PRINTER.set(usable.then(|| Printer {
        base: std::path::absolute(base).unwrap_or_else(|_| base.to_path_buf()),
        konsole: std::env::var("KONSOLE_DBUS_SERVICE").ok()
            .zip(std::env::var("KONSOLE_DBUS_WINDOW").ok())
            .and_then(|(service, window)| konsole_ref(&service, &window))
            .filter(|(service, _)| owns_us(service)),
    }));
}

fn printer() -> Option<&'static Printer> {
    PRINTER.get().and_then(Option::as_ref)
}

/// Link `label` to `path`, which may be relative or not exist yet.
pub fn path(label: &str, path: &str) -> String {
    match printer() {
        Some(p) if !path.is_empty() => p.wrap(label, p.absolute(path), None, None),
        _ => label.to_string(),
    }
}

/// Link every path in already-styled `text` that exists on disk.
pub fn linkify(text: &str) -> String {
    printer().map(|p| p.linkify(text)).unwrap_or_else(|| text.to_string())
}

impl Printer {
    fn absolute(&self, path: &str) -> PathBuf {
        match path.strip_prefix("~/").zip(dirs::home_dir()) {
            Some((rest, home)) => home.join(rest),
            None => self.base.join(path),
        }
    }

    fn wrap(&self, label: &str, path: PathBuf, line: Option<u32>, col: Option<u32>) -> String {
        let url = Target { path, line, col, konsole: self.konsole.clone() }.url();
        format!("\x1b]8;;{url}\x1b\\{label}\x1b]8;;\x1b\\")
    }

    fn linkify(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut token = String::new();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                self.finish(&mut token, &mut out);
                out.push(c);
                copy_escape(&mut chars, &mut out);
            } else if c.is_whitespace() || c.is_control() || "\"'`()[]{}<>|,;=│".contains(c) {
                self.finish(&mut token, &mut out);
                out.push(c);
            } else {
                token.push(c);
            }
        }
        self.finish(&mut token, &mut out);
        out
    }

    fn finish(&self, token: &mut String, out: &mut String) {
        let token = std::mem::take(token);
        match self.find(&token) {
            Some((len, path, line, col)) => {
                out.push_str(&self.wrap(&token[..len], path, line, col));
                out.push_str(&token[len..]);
            }
            None => out.push_str(&token),
        }
    }

    /// The existing path at the start of `token`: its length including any
    /// `:line:col` suffix, and where it points.
    fn find(&self, token: &str) -> Option<(usize, PathBuf, Option<u32>, Option<u32>)> {
        // A bare word is far more often prose than a file name.
        if !token.contains(['/', '.']) || token.contains("://") || token.len() > 4096 { return None; }
        let exists = |name: &str| {
            if name.chars().all(|c| c == '.' || c == '/') { return None; }
            let path = self.absolute(name);
            path.exists().then_some(path)
        };
        let trimmed = token.trim_end_matches(['.', ':', '!', '?', '*']);
        if let Some(path) = exists(trimmed) { return Some((trimmed.len(), path, None, None)); }
        // `file:12`, `file:12:5`, and grep's `file:12:matched text`.
        let (name, rest) = token.split_once(':')?;
        let number = |s: &str| {
            let digits = s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let ends = s[digits..].chars().next().is_none_or(|c| !c.is_alphanumeric());
            (digits > 0 && ends).then(|| s[..digits].parse::<u32>().ok().map(|n| (digits, n))).flatten()
        };
        let (digits, line) = number(rest)?;
        let mut len = name.len() + 1 + digits;
        let col = rest[digits..].strip_prefix(':').and_then(number).map(|(digits, col)| {
            len += 1 + digits;
            col
        });
        Some((len, exists(name)?, Some(line), col))
    }
}

/// Copy the remainder of an escape sequence whose ESC was already consumed.
fn copy_escape(chars: &mut std::str::Chars, out: &mut String) {
    let Some(kind) = chars.next() else { return };
    out.push(kind);
    match kind {
        '[' => for c in chars.by_ref() {
            out.push(c);
            if ('\x40'..='\x7e').contains(&c) { break; }
        },
        ']' => while let Some(c) = chars.next() {
            out.push(c);
            if c == '\x07' { break; }
            if c == '\x1b' {
                out.extend(chars.next());
                break;
            }
        },
        _ => {}
    }
}

// ─── Opening ────────────────────────────────────────────────────────────────

/// `mycli --open`: runs without a terminal, so failures also go to the desktop.
///
/// An empty `text` means herdr runs this for a clicked link.
pub fn open(text: &str, config: &OpenConfig) -> Result<()> {
    let clicked = std::env::var("HERDR_PLUGIN_CLICKED_URL").unwrap_or_default();
    let result = Target::parse(if text.is_empty() { &clicked } else { text }).and_then(|target| open_target(&target, config));
    if let Err(error) = &result { notify(&format!("{error:#}")); }
    result
}

fn open_target(target: &Target, config: &OpenConfig) -> Result<()> {
    if target.path.is_dir() {
        if config.dir_in_tab { return open_tab(target); }
        let result = launch(&config.dir, target);
        // Commander One is only our default; without it, Finder will do.
        if result.is_err() && cfg!(target_os = "macos") && config.dir == OpenConfig::default().dir {
            return launch(&["open".into(), "{path}".into()], target);
        }
        return result;
    }
    if target.is_markdown() {
        if config.markdown.is_empty() { return open_tab(target); }
        return launch(&config.markdown, target);
    }
    launch(&config.file, target)
}

fn arguments(command: &[String], target: &Target) -> Vec<OsString> {
    let path = target.path.as_os_str();
    let mut position = path.to_owned();
    if let Some(line) = target.line {
        position.push(format!(":{line}"));
        if let Some(col) = target.col { position.push(format!(":{col}")); }
    }
    command.iter().map(|arg| match arg.as_str() {
        "{path}" => path.to_owned(),
        "{target}" => position.clone(),
        "{line}" => target.line.unwrap_or(1).to_string().into(),
        other => other.into(),
    }).collect()
}

/// Desktop launchers start with a minimal PATH, particularly on macOS.
fn search_path() -> OsString {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/Applications/Sublime Text.app/Contents/SharedSupport/bin"].map(PathBuf::from));
    std::env::join_paths(dirs).unwrap_or_default()
}

fn command(argv: &[OsString]) -> Result<Command> {
    let (program, args) = argv.split_first().context("empty command in [open] config")?;
    let path = search_path();
    let resolved = if program.as_bytes().contains(&b'/') { Some(PathBuf::from(program)) } else {
        std::env::split_paths(&path).map(|dir| dir.join(program)).find(|p| p.is_file())
    }.with_context(|| format!("{} not found", program.to_string_lossy()))?;
    let mut command = Command::new(resolved);
    command.args(args).env("PATH", path);
    Ok(command)
}

fn launch(argv: &[String], target: &Target) -> Result<()> {
    let argv = arguments(argv, target);
    let status = command(&argv)?.stdin(Stdio::null()).status()?;
    ensure!(status.success(), "{} failed: {status}", argv[0].to_string_lossy());
    Ok(())
}

fn notify(message: &str) {
    let mut command = if cfg!(target_os = "macos") {
        let mut c = Command::new("osascript");
        c.args(["-e", "on run argv", "-e", "display notification (item 1 of argv) with title \"mycli\"", "-e", "end run", message]);
        c
    } else {
        let mut c = Command::new("notify-send");
        c.args(["--app-name=mycli", "--", "mycli", message]);
        c
    };
    let _ = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

fn open_tab(target: &Target) -> Result<()> {
    if std::env::var("HERDR_PLUGIN_ID").as_deref() == Ok(HERDR_PLUGIN) { return herdr_tab(target); }
    let exe = std::env::current_exe()?;
    if cfg!(target_os = "macos") {
        let line = format!("{} --open-here {}", shell_quote(&exe.to_string_lossy()), shell_quote(&target.url()));
        let status = Command::new("osascript").args([
            "-e", "on run argv", "-e", "tell application \"iTerm2\"", "-e", "activate",
            "-e", "if (count of windows) is 0 then", "-e", "create window with default profile command (item 1 of argv)",
            "-e", "else", "-e", "tell current window to create tab with default profile command (item 1 of argv)",
            "-e", "end if", "-e", "end tell", "-e", "end run", &line,
        ]).stdin(Stdio::null()).stdout(Stdio::null()).status()?;
        ensure!(status.success(), "iTerm2 did not open a tab");
        return Ok(());
    }
    if konsole_tab(target).is_some() { return Ok(()); }
    command(&["konsole".into(), "-e".into(), exe.into(), "--open-here".into(), target.url().into()])?
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .process_group(0).spawn().context("starting konsole")?;
    Ok(())
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

// ─── herdr ──────────────────────────────────────────────────────────────────

// herdr takes the clicks itself, opens only web links, and offers all others to
// its plugins. Ours has one action, `mycli --open`, and one kind of tab,
// `mycli --open-here`, which herdr closes when the command ends.

const HERDR_PLUGIN: &str = "mycli.links";
/// Hands the link to the command in the new tab.
const HERDR_LINK: &str = "MYCLI_OPEN_LINK";

fn herdr() -> OsString { std::env::var_os("HERDR_BIN_PATH").filter(|path| Path::new(path).is_file()).unwrap_or_else(|| "herdr".into()) }

fn herdr_tab(target: &Target) -> Result<()> {
    let dir = if target.path.is_dir() { &target.path } else { target.path.parent().unwrap_or(&target.path) };
    let output = command(&[herdr(), "plugin".into(), "pane".into(), "open".into(), "--plugin".into(), HERDR_PLUGIN.into(),
        "--entrypoint".into(), "open".into(), "--focus".into(), "--cwd".into(), dir.into(),
        "--env".into(), format!("{HERDR_LINK}={}", target.url()).into()])?
        .stdin(Stdio::null()).output().context("starting herdr")?;
    ensure!(output.status.success(), "herdr did not open a tab: {}", String::from_utf8_lossy(&output.stderr).trim());
    // `--focus` does not reach the window the user looks at (herdr 0.9.5).
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    if let Some(tab) = reply.pointer("/result/plugin_pane/pane/tab_id").and_then(serde_json::Value::as_str) {
        let _ = command(&[herdr(), "tab".into(), "focus".into(), tab.into()])?.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    Ok(())
}

fn herdr_manifest(exe: &str) -> String {
    let exe = toml::Value::String(exe.into());
    format!(r#"id = "{HERDR_PLUGIN}"
name = "MyCLI Links"
version = "{}"
min_herdr_version = "0.9.0"
description = "Open files and directories clicked in mycli"
platforms = ["linux", "macos"]

[[actions]]
id = "open"
title = "Open a mycli link"
command = [{exe}, "--open"]

[[link_handlers]]
id = "mycli"
title = "Open in mycli"
pattern = "^mycli://open/"
action = "open"

[[panes]]
id = "open"
title = "mycli"
placement = "tab"
command = [{exe}, "--open-here"]
"#, env!("CARGO_PKG_VERSION"))
}

/// Without herdr there is nothing to do.
fn setup_herdr(exe: &Path) -> Result<()> {
    let Ok(mut link) = command(&[herdr(), "plugin".into(), "link".into()]) else { return Ok(()) };
    let exe = exe.to_str().context("mycli's own path is not valid UTF-8")?;
    let dir = dirs::data_dir().context("no home directory")?.join("mycli/herdr-plugin");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("herdr-plugin.toml"), herdr_manifest(exe))?;
    let output = link.arg(&dir).stdin(Stdio::null()).output().context("running herdr")?;
    ensure!(output.status.success(), "herdr did not accept the plugin in {}: {}", dir.display(), String::from_utf8_lossy(&output.stderr).trim());
    println!("Linked the herdr plugin {HERDR_PLUGIN}. In herdr, Ctrl+click a path to open it, also on macOS.\nRemove it with: herdr plugin unlink {HERDR_PLUGIN}");
    Ok(())
}

// ─── Konsole tabs ───────────────────────────────────────────────────────────

// `konsole --new-tab` starts a separate window unless Konsole runs in
// single-process mode, and Konsole refuses D-Bus runCommand by default. Asking
// the window for a session with our own profile needs neither: the profile runs
// `mycli --open-here`, which collects its target from a private file.

fn pending_file() -> Option<PathBuf> {
    dirs::runtime_dir().map(|dir| dir.join("mycli-open-link"))
}

fn konsole_call(service: &str, window: &str, args: &[&OsStr]) -> Option<String> {
    let output = Command::new("busctl")
        .args(["--user", "--timeout=3", "call", service, window, "org.kde.konsole.Window"])
        .args(args).stdin(Stdio::null()).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A Konsole started from another Konsole's shell passes on the *outer* window's
/// variables, and links must not open tabs there. Without a Konsole ancestor
/// (tmux) there is nothing to compare with, so the variables are trusted.
fn owns_us(service: &str) -> bool {
    let Some(ancestor) = konsole_ancestor() else { return true };
    let output = Command::new("busctl")
        .args(["--user", "--timeout=3", "call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
            "org.freedesktop.DBus", "GetConnectionUnixProcessID", "s", service])
        .stdin(Stdio::null()).stderr(Stdio::null()).output();
    output.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == format!("u {ancestor}"))
}

fn konsole_ancestor() -> Option<u32> {
    let mut pid = std::os::unix::process::parent_id();
    while pid > 1 {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // "pid (name) state ppid ...", where the name may itself contain ")".
        let (head, tail) = stat.rsplit_once(')')?;
        if head.ends_with("(konsole") { return Some(pid); }
        pid = tail.split_whitespace().nth(1)?.parse().ok()?;
    }
    None
}

fn konsole_tab(target: &Target) -> Option<()> {
    let (service, window) = target.konsole.as_ref()?;
    // An unknown profile name silently yields a plain shell. Konsole started
    // before --setup-links does not know ours yet.
    let profiles = konsole_call(service, window, &["profileList".as_ref()])?;
    if !profiles.contains(&format!("\"{KONSOLE_PROFILE}\"")) { return None; }

    let pending = pending_file()?;
    let mut file = tempfile::NamedTempFile::new_in(pending.parent()?).ok()?;
    file.write_all(target.url().as_bytes()).ok()?;
    file.persist(&pending).ok()?;
    let dir = if target.path.is_dir() { &target.path } else { target.path.parent()? };
    let reply = konsole_call(service, window, &["newSession".as_ref(), "ss".as_ref(), KONSOLE_PROFILE.as_ref(), dir.as_os_str()]);
    let Some(reply) = reply else {
        let _ = std::fs::remove_file(&pending);
        return None;
    };
    if let Some(id) = reply.trim().strip_prefix("i ") {
        konsole_call(service, window, &["setCurrentSession".as_ref(), "i".as_ref(), id.as_ref()]);
    }
    Some(())
}

/// `mycli --open-here`: runs inside the new tab. An empty `text` means the
/// target is in the environment, from [`herdr_tab`], or was left in the pending
/// file by [`konsole_tab`].
pub fn open_here(text: &str, config: &OpenConfig) -> Result<()> {
    let result = (|| {
        let target = if let (true, Ok(url)) = (text.is_empty(), std::env::var(HERDR_LINK)) {
            Target::parse(&url)?
        } else if text.is_empty() {
            let pending = pending_file().context("no runtime directory")?;
            let url = std::fs::read_to_string(&pending).context("no link is waiting to be opened")?;
            let _ = std::fs::remove_file(&pending);
            Target::parse(&url)?
        } else {
            Target::parse(text)?
        };
        if !target.path.is_dir() { return crate::view::show(&target.path); }
        let argv = arguments(&config.dir, &target);
        // exec: the tab then belongs to mc or the shell and closes with it.
        Err(command(&argv)?.current_dir(&target.path).exec().into())
    })();
    if let Err(error) = &result { notify(&format!("{error:#}")); }
    result
}

// ─── Setup ──────────────────────────────────────────────────────────────────

fn handler_path() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        dirs::home_dir().map(|d| d.join("Applications/MyCLI Links.app"))
    } else {
        dirs::data_dir().map(|d| d.join("applications/mycli-links.desktop"))
    }
}

fn installed() -> bool {
    handler_path().is_some_and(|p| p.exists())
}

fn run(program: &str, args: &[&OsStr]) -> Result<()> {
    let status = Command::new(program).args(args).stdin(Stdio::null()).status()
        .with_context(|| format!("running {program}"))?;
    ensure!(status.success(), "{program} failed: {status}");
    Ok(())
}

/// `mycli --setup-links`: register the link handler for the current user.
pub fn setup() -> Result<()> {
    let exe = std::env::current_exe()?;
    let handler = handler_path().context("no home directory")?;
    std::fs::create_dir_all(handler.parent().context("no handler directory")?)?;
    if cfg!(target_os = "macos") { setup_macos(&exe, &handler)?; } else { setup_linux(&exe, &handler)?; }
    // The other terminals work without it.
    if let Err(error) = setup_herdr(&exe) { println!("herdr: {error:#}"); }
    if std::env::var_os("TMUX").is_some() {
        println!("tmux drops links unless ~/.tmux.conf has: set -as terminal-features ',xterm*:hyperlinks'");
    }
    println!("Links open with {}. Run --setup-links again if you move it.", exe.display());
    Ok(())
}

fn setup_macos(exe: &Path, app: &Path) -> Result<()> {
    // macOS delivers clicked URLs as Apple events, which a plain executable
    // never sees; a tiny AppleScript applet does.
    let literal = exe.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        "on open location link\n  do shell script quoted form of \"{literal}\" & \" --open \" & quoted form of link & \" >/dev/null 2>&1 &\"\nend open location\n");
    let plist = app.join("Contents/Info.plist");
    run("osacompile", &["-o".as_ref(), app.as_os_str(), "-e".as_ref(), script.as_ref()])?;
    for (key, kind, value) in [
        ("CFBundleIdentifier", "-string", "local.mycli.links"),
        ("CFBundleURLTypes", "-json", r#"[{"CFBundleURLName":"mycli link","CFBundleURLSchemes":["mycli"]}]"#),
        ("LSUIElement", "-bool", "true"),
    ] {
        run("plutil", &["-replace".as_ref(), key.as_ref(), kind.as_ref(), value.as_ref(), plist.as_os_str()])?;
    }
    // Editing Info.plist invalidated the applet's signature.
    run("codesign", &["--force".as_ref(), "--sign".as_ref(), "-".as_ref(), app.as_os_str()])?;
    run("/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister",
        &["-f".as_ref(), app.as_os_str()])?;
    println!("Installed {}\nCmd+click a path in iTerm2 to open it. macOS asks once whether mycli may control iTerm2.", app.display());
    Ok(())
}

fn setup_linux(exe: &Path, desktop: &Path) -> Result<()> {
    let exe = exe.to_str().context("mycli's own path is not valid UTF-8")?;
    ensure!(!exe.contains(['"', '\\', '$', '`', '%', '\n']), "mycli's own path contains characters a .desktop file cannot hold");
    std::fs::write(desktop, format!(
        "[Desktop Entry]\nType=Application\nName=MyCLI Links\nComment=Open files and directories clicked in mycli\nExec=\"{exe}\" --open %u\nNoDisplay=true\nMimeType=x-scheme-handler/mycli;\n"))?;
    println!("Installed {}", desktop.display());
    // xdg-mime complains about optional Qt helpers even when it succeeds.
    let output = Command::new("xdg-mime").args(["default", "mycli-links.desktop", "x-scheme-handler/mycli"])
        .stdin(Stdio::null()).output().context("running xdg-mime")?;
    ensure!(output.status.success(), "xdg-mime failed: {}", String::from_utf8_lossy(&output.stderr).trim());

    let manual = format!("In Konsole, edit your profile > Mouse > Miscellaneous: allow escape sequences for links and add {SCHEME} to the schemes.");
    let Some(profile) = konsole_default_profile() else {
        println!("No personal default Konsole profile found. {manual}");
        return Ok(());
    };
    let text = std::fs::read_to_string(&profile)?;
    let updated = allow_links(&text);
    if updated != text {
        let mut backup = profile.clone().into_os_string();
        backup.push(".before-mycli");
        if !Path::new(&backup).exists() { std::fs::copy(&profile, &backup)?; }
        std::fs::write(&profile, &updated)?;
        println!("Allowed {SCHEME} links in {} (original: {})", profile.display(), backup.to_string_lossy());
    }
    let own = set_key(&set_key(&updated, "General", "Name", KONSOLE_PROFILE), "General", "Command", &format!("\"{exe}\" --open-here"));
    let own_path = profile.with_file_name(format!("{KONSOLE_PROFILE}.profile"));
    std::fs::write(&own_path, own)?;
    println!("Installed {}\nClose all Konsole windows and start Konsole again, then Ctrl+click a path to open it.", own_path.display());
    Ok(())
}

fn konsole_default_profile() -> Option<PathBuf> {
    let rc = std::fs::read_to_string(dirs::config_dir()?.join("konsolerc")).ok()?;
    let name = get_key(&rc, "Desktop Entry", "DefaultProfile")?;
    let path = dirs::data_dir()?.join("konsole").join(Path::new(&name).file_name()?);
    path.is_file().then_some(path)
}

fn allow_links(profile: &str) -> String {
    const GROUP: &str = "Interaction Options";
    let schemes = get_key(profile, GROUP, "EscapedLinksSchema").unwrap_or_else(|| "http://;https://;file://".into());
    let schemes = if schemes.split(';').any(|s| s == SCHEME) { schemes } else {
        format!("{};{SCHEME}", schemes.trim_end_matches(';'))
    };
    set_key(&set_key(profile, GROUP, "AllowEscapedLinks", "true"), GROUP, "EscapedLinksSchema", &schemes)
}

fn get_key(ini: &str, group: &str, key: &str) -> Option<String> {
    let header = format!("[{group}]");
    ini.lines().skip_while(|l| l.trim() != header).skip(1)
        .take_while(|l| !l.starts_with('['))
        .find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == key).map(|(_, v)| v.trim().to_string()))
}

fn set_key(ini: &str, group: &str, key: &str, value: &str) -> String {
    let header = format!("[{group}]");
    let entry = format!("{key}={value}");
    let mut lines: Vec<String> = ini.lines().map(String::from).collect();
    match lines.iter().position(|l| l.trim() == header) {
        Some(start) => {
            let end = lines[start + 1..].iter().position(|l| l.starts_with('[')).map_or(lines.len(), |i| start + 1 + i);
            match (start + 1..end).find(|&i| lines[i].split_once('=').is_some_and(|(k, _)| k.trim() == key)) {
                Some(i) => lines[i] = entry,
                None => lines.insert(start + 1, entry),
            }
        }
        None => lines.extend([String::new(), header, entry]),
    }
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Printer) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "").unwrap();
        std::fs::write(dir.path().join("a b?#%é.md"), "").unwrap();
        let printer = Printer { base: dir.path().into(), konsole: None };
        (dir, printer)
    }

    #[test]
    fn links_survive_a_round_trip() {
        let (dir, _) = fixture();
        let target = Target { path: dir.path().join("a b?#%é.md"), line: Some(12), col: Some(3),
            konsole: Some((":1.71".into(), "/Windows/1".into())) };
        assert!(target.url().is_ascii());
        assert_eq!(Target::parse(&target.url()).unwrap(), target);
        assert!(target.is_markdown());
    }

    #[test]
    fn unsafe_or_missing_targets_are_refused() {
        for bad in ["mycli://open/nonexistent-mycli", "mycli://run/bin/sh", "mycli://openrelative", "mycli://open/tmp%0Ax", "mycli://open/%G1", "mycli://open/dev/null"] {
            assert!(Target::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(konsole_ref("org.evil", "/Windows/1"), None);
        assert_eq!(konsole_ref(":1.7", "/Windows/1/../x"), None);
    }

    #[test]
    fn existing_paths_are_linked_and_visible_text_is_unchanged() {
        let (dir, p) = fixture();
        let url = |suffix: &str| format!("{PREFIX}{}{suffix}\x1b\\", encode(dir.path().join("src/main.rs").as_os_str().as_bytes()));
        for (text, label, suffix) in [
            ("see src/main.rs.", "src/main.rs", ""),
            ("at \x1b[36msrc/main.rs:12:5\x1b[39m, then", "src/main.rs:12:5", "?line=12&col=5"),
            ("src/main.rs:12:fn main", "src/main.rs:12", "?line=12"),
            ("src/main.rs:12:    fn", "src/main.rs:12", "?line=12"),
        ] {
            let linked = p.linkify(text);
            assert!(linked.contains(&format!("{}{label}\x1b]8;;", url(suffix))), "{linked:?}");
            assert_eq!(crate::ui::strip_ansi(&linked), crate::ui::strip_ansi(text));
        }
        assert!(p.linkify("in src/ here").contains("\x1b]8;;"));
    }

    #[test]
    fn prose_urls_and_missing_files_stay_plain() {
        let (_dir, p) = fixture();
        for text in ["and/or e.g. 2.4.5 ... / .. src", "https://example.com/src/main.rs", "src/gone.rs:4", "\x1b]0;src/main.rs\x07"] {
            assert_eq!(p.linkify(text), text);
        }
    }

    #[test]
    fn commands_receive_paths_as_single_arguments() {
        let target = Target { path: "/tmp/a b;c".into(), line: Some(7), col: None, konsole: None };
        let argv = ["subl", "{target}", "{path}", "{line}"].map(String::from);
        assert_eq!(arguments(&argv, &target), ["subl", "/tmp/a b;c:7", "/tmp/a b;c", "7"]);
    }

    #[test]
    fn the_herdr_manifest_holds_any_path() {
        let exe = "/home/o'neil/my \"cli\"\\x";
        let manifest: toml::Value = toml::from_str(&herdr_manifest(exe)).unwrap();
        assert_eq!(manifest["actions"][0]["command"][0].as_str(), Some(exe));
        assert_eq!(manifest["panes"][0]["command"][0].as_str(), Some(exe));
        assert_eq!(manifest["link_handlers"][0]["action"], manifest["actions"][0]["id"]);
    }

    #[test]
    fn konsole_profile_edits_are_minimal_and_idempotent() {
        let original = "[General]\nName=me\n\n[Interaction Options]\nAutoCopySelectedText=true\n\n[Scrolling]\nHistoryMode=2\n";
        let once = allow_links(original);
        assert_eq!(get_key(&once, "Interaction Options", "EscapedLinksSchema").unwrap(), "http://;https://;file://;mycli://");
        assert_eq!(get_key(&once, "Interaction Options", "AllowEscapedLinks").unwrap(), "true");
        assert!(original.lines().all(|line| once.contains(line)));
        assert_eq!(allow_links(&once), once);
        assert!(allow_links("[General]\nName=x\n").contains("[Interaction Options]\n"));
        assert_eq!(get_key(&set_key(original, "General", "Name", "n"), "General", "Name").unwrap(), "n");
    }
}
