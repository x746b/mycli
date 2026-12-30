//! Turns `[sandbox]`, the persona and this session's choices into the policy
//! that `cersei_tools::sandbox` enforces, and implements `/sandbox`.

use crate::config::{Config, SandboxConfig};
use crate::ui::{ACCENT, DIM, GREEN, RED, RESET, YELLOW};
use anyhow::{anyhow, Result};
use cersei_tools::sandbox::{self, Access, Limits};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};

/// Choices for this session. Kept apart from `Config`, which is reloaded from
/// disk when models and profiles are switched.
#[derive(Default)]
struct Session { enabled: Option<bool>, write: Vec<PathBuf> }
static SESSION: Mutex<Session> = Mutex::new(Session { enabled: None, write: Vec::new() });

/// Installed tools and settings that commands in a project commonly need.
const HOME_READ: &[&str] = &[
    ".local/bin", ".local/lib", ".local/share/uv", ".local/share/pipx", ".cargo", ".rustup", "go",
    ".gitconfig", ".config/git",
];
/// Download caches: harmless to write, and builds fail without them.
const HOME_WRITE: &[&str] = &[".cargo/registry", ".cargo/git"];
const HOME_HIDE: &[&str] = &[".cargo/credentials", ".cargo/credentials.toml", ".config/git/credentials"];
const REDTEAM_WRITE: &[&str] = &[".nxc", ".msf4"];

fn expand(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if path == "~" => home.to_path_buf(),
        None => home.join(path), // absolute paths replace the base
    }
}

fn limits(config: &Config, home: &Path, session_write: &[PathBuf]) -> Limits {
    let SandboxConfig { write, read, hide, network, personas, .. } = &config.sandbox;
    let persona = personas.get(&config.persona).cloned().unwrap_or_default();
    let all = |lists: [&[String]; 2]| lists.concat().iter().map(|p| expand(p, home)).collect::<Vec<_>>();
    let below = |names: &[&str]| names.iter().map(|name| home.join(name)).collect::<Vec<_>>();

    let mut limits = Limits {
        cwd: config.working_dir.clone(),
        home: home.to_path_buf(),
        write: all([write, &persona.write]),
        read: all([read, &persona.read]),
        hide: all([hide, &persona.hide]),
        network: persona.network.or(*network).unwrap_or(config.persona != "blueteam"),
    };
    limits.write.extend_from_slice(session_write);
    limits.write.extend(below(HOME_WRITE));
    if config.persona == "redteam" { limits.write.extend(below(REDTEAM_WRITE)); }
    // The model is asked to maintain these with its file tools.
    limits.write.extend([crate::memory::path(), crate::memory::topics()]);

    limits.read.extend(below(HOME_READ));
    // Programs on PATH should run, but `PATH=$HOME` must not reveal everything.
    limits.read.extend(std::env::var_os("PATH").iter().flat_map(std::env::split_paths)
        .filter(|dir| dir.starts_with(home) && dir != home));
    // The model may run `mycli --check-skill`.
    limits.read.extend(std::env::current_exe().ok().filter(|exe| exe.starts_with(home)));
    for dir in crate::skills::search_dirs(config) {
        // Skills are often links to a checkout elsewhere.
        limits.read.extend(std::fs::read_dir(&dir).into_iter().flatten().flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_symlink())).map(|entry| entry.path()));
        limits.read.push(dir);
    }

    limits.hide.extend(below(HOME_HIDE));
    // Other tools' keys, unless that tool is what is being worked on.
    let working = |file: &Path| limits.write.iter().chain([&limits.cwd]).any(|root| file.starts_with(root));
    let secrets: Vec<PathBuf> = glob::glob("/opt/*/.env").into_iter().flatten().flatten()
        .filter(|file| !working(file)).collect();
    limits.hide.extend(secrets);
    limits
}

/// Install the policy for this configuration. Called whenever the agent is built.
pub fn apply(config: &Config) -> Result<()> {
    let session = SESSION.lock();
    if !session.enabled.unwrap_or(config.sandbox.enabled) {
        sandbox::deactivate();
        return Ok(());
    }
    let home = dirs::home_dir().ok_or_else(|| anyhow!("no home directory; use --no-sandbox"))?;
    sandbox::activate(limits(config, &home, &session.write)).map(drop).map_err(|error| {
        sandbox::deactivate();
        anyhow!("Sandbox: {error}. Start mycli in a project directory, or use --no-sandbox.")
    })
}

/// `--no-sandbox` and `--allow`.
pub fn from_cli(off: bool, allow: &[String]) -> Result<()> {
    if off { SESSION.lock().enabled = Some(false); }
    for dir in allow { allow_dir(dir, Path::new("."))?; }
    Ok(())
}

/// A directory the user names, if it may be opened to the model.
pub fn directory(dir: &str, base: &Path) -> Result<PathBuf> {
    let home = dirs::home_dir().unwrap_or_default();
    let path = if dir == "~" || dir.starts_with("~/") { expand(dir, &home) } else { base.join(dir) };
    let path = path.canonicalize().map_err(|e| anyhow!("{dir}: {e}"))?;
    anyhow::ensure!(path.is_dir(), "{dir} is not a directory");
    anyhow::ensure!(!home.starts_with(&path), "{} contains your whole home directory; use /sandbox off instead", path.display());
    Ok(path)
}

fn allow_dir(dir: &str, base: &Path) -> Result<PathBuf> {
    let path = directory(dir, base)?;
    let mut session = SESSION.lock();
    if !session.write.contains(&path) { session.write.push(path.clone()); }
    Ok(path)
}

/// One line for startup.
pub fn summary() -> String {
    match sandbox::active() {
        None => format!("  {YELLOW}sandbox off{RESET} {DIM}· commands can reach everything you can{RESET}"),
        Some(policy) => match policy.broken() {
            Some(reason) => format!("  {RED}sandbox: commands are blocked. {reason}{RESET}\n  {DIM}/sandbox off runs them without protection{RESET}"),
            None => format!("  {DIM}sandbox on · network {} · /sandbox for details{RESET}", if policy.network() { "on" } else { "off" }),
        },
    }
}

pub fn status(config: &Config) -> String {
    let mut out = summary() + "\n";
    let Some(policy) = sandbox::active() else { return out };
    let mut list = |title: &str, color: &str, paths: Vec<&Path>| {
        for (index, path) in paths.iter().enumerate() {
            out.push_str(&format!("  {color}{:<11}{RESET} {}\n", if index == 0 { title } else { "" }, crate::ui::short_path(&path.to_string_lossy())));
        }
    };
    list("writable", GREEN, policy.roots(Access::Write));
    list("readable", ACCENT, policy.roots(Access::Read));
    list("hidden", RED, policy.hidden());
    out.push_str(&format!("  {DIM}The rest of your home directory is hidden; system files are read only.{RESET}\n"));
    let outside: Vec<String> = config.mcp_entries().into_iter()
        .filter(|entry| entry.enabled && !entry.sandbox && !entry.command.is_empty()).map(|entry| entry.name).collect();
    if !outside.is_empty() {
        out.push_str(&format!("  {DIM}MCP servers running outside: {}{RESET}\n", outside.join(", ")));
    }
    out
}

/// Run `/sandbox <args>` and return what to print.
pub fn slash(args: &str, config: &Config) -> Result<String> {
    let (verb, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    match (verb, rest.trim()) {
        ("" | "status", "") => {}
        ("on", "") => { SESSION.lock().enabled = Some(true); apply(config)?; }
        ("off", "") => { SESSION.lock().enabled = Some(false); apply(config)?; }
        ("allow", dir) if !dir.is_empty() => {
            let path = allow_dir(dir, &config.working_dir)?;
            apply(config)?;
            return Ok(format!("  {GREEN}writable for this session:{RESET} {}\n", path.display()));
        }
        _ => anyhow::bail!("Usage: /sandbox [status | on | off | allow <dir>]"),
    }
    Ok(status(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personas_and_config_shape_the_limits() {
        let home = Path::new("/home/me");
        let mut config: Config = toml::from_str("
            [sandbox]
            write = ['~/htb']
            hide = ['/srv/key']
            [sandbox.personas.redteam]
            read = ['~/lists']
        ").unwrap();
        config.working_dir = "/srv/project".into();
        let code = limits(&config, home, &["/srv/extra".into()]);
        assert!(config.sandbox.enabled && code.network);
        for path in ["/home/me/htb", "/srv/extra"] { assert!(code.write.contains(&path.into())); }
        assert!(code.hide.contains(&"/srv/key".into()));
        assert!(!code.write.contains(&"/home/me/.nxc".into()) && !code.read.contains(&"/home/me/lists".into()));

        config.persona = "redteam".into();
        let red = limits(&config, home, &[]);
        assert!(red.network && red.write.contains(&"/home/me/.nxc".into()) && red.read.contains(&"/home/me/lists".into()));

        config.persona = "blueteam".into();
        assert!(!limits(&config, home, &[]).network);
        config.sandbox.network = Some(true);
        assert!(limits(&config, home, &[]).network);
    }

    #[test]
    fn allowing_home_or_a_missing_directory_is_refused() {
        assert!(allow_dir("~", Path::new("/")).is_err());
        assert!(allow_dir("/", Path::new("/")).is_err());
        assert!(allow_dir("/nonexistent-mycli", Path::new("/")).is_err());
    }
}
