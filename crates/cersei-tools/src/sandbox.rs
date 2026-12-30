//! Limits what the model's commands and file tools can reach.
//!
//! A mistake guard, not a jail for hostile code. One ordered rule list decides
//! everything: it becomes the mounts of a `bwrap` namespace (a Seatbelt profile
//! on macOS) for processes, and the same longest-prefix lookup answers for file
//! tools that run inside this process.
//!
//! Without an active policy, which is the SDK default, nothing changes.

use parking_lot::RwLock;
use serde_json::Value;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access { Read, Write }

#[derive(Debug, Clone, PartialEq, Eq)]
enum Rule {
    /// The real path, writable.
    Write,
    /// The real path, read only.
    Read,
    /// Appears empty.
    Hidden,
    /// Replaced by a session directory with this name.
    Private(&'static str),
}

/// What to allow, before it is turned into rules.
#[derive(Debug, Clone, Default)]
pub struct Limits {
    pub cwd: PathBuf,
    pub home: PathBuf,
    pub write: Vec<PathBuf>,
    pub read: Vec<PathBuf>,
    pub hide: Vec<PathBuf>,
    pub network: bool,
}

pub struct Policy {
    rules: Vec<(PathBuf, Rule)>,
    cwd: PathBuf,
    network: bool,
    session: tempfile::TempDir,
    /// Why commands cannot be sandboxed here; they are then refused.
    broken: Option<String>,
}

static ACTIVE: RwLock<Option<Arc<Policy>>> = RwLock::new(None);

pub fn active() -> Option<Arc<Policy>> { ACTIVE.read().clone() }

pub fn deactivate() { *ACTIVE.write() = None; }

/// Install a policy. The private directories survive a change of policy.
pub fn activate(limits: Limits) -> Result<Arc<Policy>, String> {
    let mut active = ACTIVE.write();
    let session = match active.take().and_then(Arc::into_inner) {
        Some(policy) => policy.session,
        None => new_session()?,
    };
    let policy = Arc::new(Policy::new(limits, session)?);
    *active = Some(policy.clone());
    Ok(policy)
}

/// Where captured output goes: readable, but not writable, by the model.
pub fn archive_dir() -> PathBuf {
    active().map_or_else(unsandboxed_dir, |p| p.session.path().join("out"))
}

/// The same without a sandbox: one directory per process, so that a later run
/// can tell whether it is still needed.
static UNSANDBOXED: parking_lot::Mutex<Option<tempfile::TempDir>> = parking_lot::Mutex::new(None);
const UNSANDBOXED_PREFIX: &str = "mycli-output-";

fn unsandboxed_dir() -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let mut dir = UNSANDBOXED.lock();
    if dir.is_none() {
        remove_stale_in(Path::new("/tmp"), UNSANDBOXED_PREFIX);
        *dir = tempfile::Builder::new().prefix(&format!("{UNSANDBOXED_PREFIX}{}-", std::process::id()))
            .permissions(std::fs::Permissions::from_mode(0o700)).tempdir_in("/tmp").ok();
    }
    dir.as_ref().map_or_else(|| "/tmp".into(), |dir| dir.path().to_path_buf())
}

/// At start: remove what earlier processes could not, because they crashed or
/// were killed.
pub fn remove_leftovers() {
    remove_stale();
    remove_stale_in(Path::new("/tmp"), UNSANDBOXED_PREFIX);
    remove_old_files(Path::new("/tmp"), std::time::Duration::from_secs(24 * 3600));
}

/// Versions before 3.1 put single files into /tmp, without a process id. One
/// that has not changed for a day belongs to no session anyone still uses.
fn remove_old_files(dir: &Path, age: std::time::Duration) {
    use std::os::unix::fs::MetadataExt;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let random = name.to_str().and_then(|n| n.strip_prefix("mycli-output-").or_else(|| n.strip_prefix("mycli-task-")));
        if !random.is_some_and(|r| r.len() == 6 && r.bytes().all(|b| b.is_ascii_alphanumeric())) { continue; }
        // Does not follow links.
        let old = entry.metadata().is_ok_and(|m| m.is_file() && m.uid() == nix::unistd::getuid().as_raw()
            && m.modified().ok().and_then(|at| at.elapsed().ok()).is_some_and(|since| since > age));
        if old { let _ = std::fs::remove_file(entry.path()); }
    }
}

fn new_session() -> Result<tempfile::TempDir, String> {
    // Not under /tmp, which the sandbox replaces.
    use std::os::unix::fs::PermissionsExt;
    remove_stale();
    // A link on macOS; rules compare resolved paths.
    let base = Path::new("/var/tmp").canonicalize().unwrap_or_else(|_| "/var/tmp".into());
    let make = || -> std::io::Result<tempfile::TempDir> {
        let dir = tempfile::Builder::new().prefix(&format!("{SESSION_PREFIX}{}-", std::process::id()))
            .permissions(std::fs::Permissions::from_mode(0o700)).tempdir_in(&base)?;
        for name in ["tmp", "home", "run", "out", "empty-dir"] { std::fs::create_dir(dir.path().join(name))?; }
        std::fs::write(dir.path().join("empty-file"), "")?;
        Ok(dir)
    };
    make().map_err(|e| format!("cannot create the sandbox directory: {e}"))
}

const SESSION_PREFIX: &str = "mycli-sandbox-";

/// Remove directories of this user's mycli processes that were killed.
fn remove_stale() { remove_stale_in(Path::new("/var/tmp"), SESSION_PREFIX); }

fn remove_stale_in(dir: &Path, prefix: &str) {
    use std::os::unix::fs::MetadataExt;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let pid = name.to_str().and_then(|n| n.strip_prefix(prefix)).and_then(|n| n.split_once('-')).map(|(pid, _)| pid)
            .and_then(|pid| pid.parse::<i32>().ok()).filter(|pid| *pid > 0);
        let Some(pid) = pid else { continue };
        let ours = entry.metadata().is_ok_and(|m| m.is_dir() && m.uid() == nix::unistd::getuid().as_raw());
        let gone = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None) == Err(nix::errno::Errno::ESRCH);
        if ours && gone { let _ = std::fs::remove_dir_all(entry.path()); }
    }
}

fn depth(path: &Path) -> usize { path.components().count() }

/// Remove `.` and `..` without touching the filesystem.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => { out.pop(); }
            part => out.push(part),
        }
    }
    out
}

/// Resolve symlinks in the part of `path` that exists.
fn real(path: &Path) -> PathBuf { real_within(path, 40) }

fn real_within(path: &Path, links: u32) -> PathBuf {
    let mut rest = Vec::new();
    let mut current = path;
    loop {
        if let Ok(found) = current.canonicalize() {
            return lexical(&rest.iter().rev().fold(found, |path, part| path.join(part)));
        }
        // A dangling link still points somewhere: a write would follow it.
        if let Ok(target) = std::fs::read_link(current) {
            let target = current.parent().unwrap_or(Path::new("/")).join(target);
            let target = lexical(&rest.iter().rev().fold(target, |path, part| path.join(part)));
            return if links == 0 { target } else { real_within(&target, links - 1) };
        }
        match (current.parent(), current.components().next_back()) {
            (Some(parent), Some(part)) => { rest.push(part.as_os_str().to_owned()); current = parent; }
            _ => return lexical(path),
        }
    }
}

/// Environment variables that name a secret, or a desktop service outside.
fn withheld(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSW", "CREDENTIAL", "AUTH", "COOKIE"].iter().any(|s| name.contains(s))
        || matches!(name.as_str(), "DBUS_SESSION_BUS_ADDRESS" | "DISPLAY" | "WAYLAND_DISPLAY")
}

const MACOS: bool = cfg!(target_os = "macos");

impl Policy {
    fn new(limits: Limits, session: tempfile::TempDir) -> Result<Self, String> {
        let cwd = limits.cwd.canonicalize().map_err(|e| format!("{}: {e}", limits.cwd.display()))?;
        let home = limits.home.canonicalize().unwrap_or(limits.home);
        if home.starts_with(&cwd) {
            return Err(format!("the working directory {} contains your whole home directory", cwd.display()));
        }
        let existing = |paths: Vec<PathBuf>| paths.into_iter().filter_map(|p| p.canonicalize().ok());
        let mut writable: Vec<PathBuf> = existing(limits.write).collect();
        writable.push(cwd.clone());

        let mut rules = vec![(PathBuf::from("/"), Rule::Read), (home.clone(), Rule::Private("home"))];
        let runtime = PathBuf::from(format!("/run/user/{}", nix::unistd::getuid()));
        if MACOS {
            // Seatbelt cannot substitute directories, so /tmp stays shared.
            rules.push(("/private/tmp".into(), Rule::Write));
            rules.push((session.path().join("tmp"), Rule::Write));
        } else {
            rules.push(("/tmp".into(), Rule::Private("tmp")));
            if runtime.is_dir() { rules.push((runtime, Rule::Private("run"))); }
        }
        // Root-equivalent for members of the docker group.
        for socket in existing(vec!["/run/docker.sock".into()]) { rules.push((socket, Rule::Hidden)); }
        rules.extend(existing(limits.read).map(|p| (p, Rule::Read)));
        for root in &writable {
            // Contents here run later, outside the sandbox.
            for name in [".git/hooks", ".git/config", ".config/mycli", ".mycli"] {
                rules.extend(existing(vec![root.join(name)]).map(|p| (p, Rule::Read)));
            }
        }
        rules.extend(existing(limits.hide).map(|p| (p, Rule::Hidden)));
        rules.extend(writable.into_iter().map(|p| (p, Rule::Write)));
        // Shallow first, so deeper mounts land on top of the ones around them.
        // The sort is stable: for one path, the last rule wins in both uses.
        rules.sort_by_key(|(path, _)| depth(path));

        let mut policy = Self { rules, cwd, network: limits.network, session, broken: None };
        policy.broken = policy.probe().err();
        Ok(policy)
    }

    fn probe(&self) -> Result<(), String> {
        let (program, args) = self.wrap("true".as_ref(), &[], &self.cwd)?;
        let install = if MACOS { "" } else { " Install it with: sudo apt install bubblewrap." };
        let output = std::process::Command::new(&program).args(args)
            .stdin(std::process::Stdio::null()).output()
            .map_err(|e| format!("{} cannot run: {e}.{install}", program.to_string_lossy()))?;
        if output.status.success() { return Ok(()); }
        Err(format!("{} failed: {}", program.to_string_lossy(), String::from_utf8_lossy(&output.stderr).trim()))
    }

    pub fn broken(&self) -> Option<&str> { self.broken.as_deref() }
    pub fn network(&self) -> bool { self.network }

    /// Paths with the given access, for display.
    pub fn roots(&self, access: Access) -> Vec<&Path> {
        let want = if access == Access::Write { Rule::Write } else { Rule::Read };
        self.rules.iter().filter(|(p, r)| *r == want && p != Path::new("/")).map(|(p, _)| p.as_path()).collect()
    }
    pub fn hidden(&self) -> Vec<&Path> {
        self.rules.iter().filter(|(_, r)| *r == Rule::Hidden).map(|(p, _)| p.as_path()).collect()
    }

    fn rule(&self, path: &Path) -> &(PathBuf, Rule) {
        self.rules.iter().rev().find(|(root, _)| path.starts_with(root)).unwrap_or(&self.rules[0])
    }

    /// The host path behind `path` as the model names it, if `access` is allowed.
    fn host_path(&self, path: &Path, access: Access) -> Result<PathBuf, String> {
        let refuse = |why: &str| Err(format!(
            "{} is {why} by the sandbox. The user can allow a directory with /sandbox allow DIR.", path.display()));
        let mut current = lexical(path);
        // Each round follows links; private directories may link back out.
        for _ in 0..8 {
            let found = real(&current);
            for name in ["tmp", "home"] {
                if found.starts_with(self.session.path().join(name)) { return Ok(found); }
            }
            let (root, rule) = self.rule(&found);
            match rule {
                Rule::Write => return Ok(found),
                Rule::Read if access == Access::Read => return Ok(found),
                Rule::Read => return refuse("kept read only"),
                Rule::Hidden => return refuse("hidden"),
                Rule::Private(_) if MACOS => return refuse("hidden"),
                Rule::Private(name) => {
                    let inside = self.session.path().join(name).join(found.strip_prefix(root).unwrap_or(Path::new("")));
                    // Commands may keep state in the private home, but a file the
                    // user is told about must not vanish with the session.
                    let missing = std::fs::symlink_metadata(&inside).is_err();
                    if *name != "tmp" && (access == Access::Write || missing) { return refuse("hidden"); }
                    current = inside;
                    if missing { return Ok(current); }
                }
            }
        }
        refuse("hidden")
    }

    /// How a host path is called inside the sandbox.
    fn inside(&self, path: &Path) -> PathBuf {
        self.rules.iter().find_map(|(root, rule)| match rule {
            Rule::Private(name) => path.strip_prefix(self.session.path().join(name)).ok().map(|rest| root.join(rest)),
            _ => None,
        }).unwrap_or_else(|| path.to_path_buf())
    }

    fn wrap(&self, program: &OsStr, args: &[OsString], cwd: &Path) -> Result<(OsString, Vec<OsString>), String> {
        let cwd = self.host_path(cwd, Access::Read).ok().filter(|p| p.is_dir())
            .map_or_else(|| self.cwd.clone(), |p| self.inside(&p));
        let mut out: Vec<OsString> = Vec::new();
        if MACOS {
            out.extend(["-p".into(), self.seatbelt()?.into(), program.to_owned()]);
            out.extend_from_slice(args);
            return Ok(("/usr/bin/sandbox-exec".into(), out));
        }
        fn bind(out: &mut Vec<OsString>, kind: &str, from: &Path, to: &Path) {
            out.extend([kind.into(), from.into(), to.into()]);
        }
        for (index, (path, rule)) in self.rules.iter().enumerate() {
            match rule {
                Rule::Write => bind(&mut out, "--bind", path, path),
                Rule::Read => bind(&mut out, "--ro-bind", path, path),
                Rule::Private(name) => bind(&mut out, "--bind", &self.session.path().join(name), path),
                Rule::Hidden if path.is_dir() => bind(&mut out, "--ro-bind", &self.session.path().join("empty-dir"), path),
                Rule::Hidden => bind(&mut out, "--ro-bind", &self.session.path().join("empty-file"), path),
            }
            if index == 0 { out.extend(["--dev", "/dev", "--proc", "/proc"].map(OsString::from)); }
        }
        // No --new-session: callers stop a command by killing its process
        // group, and with it the first process of the PID namespace.
        out.extend(["--unshare-pid", "--unshare-ipc"].map(OsString::from));
        if !self.network { out.push("--unshare-net".into()); }
        out.extend(["--chdir".into(), cwd.into(), "--".into(), program.to_owned()]);
        out.extend_from_slice(args);
        Ok(("bwrap".into(), out))
    }

    /// Later rules win in Seatbelt too, so the order carries over.
    fn seatbelt(&self) -> Result<String, String> {
        let mut profile = String::from("(version 1)\n(allow default)\n(deny file-write*)\n");
        let mut add = |action: &str, path: &Path| -> Result<(), String> {
            let path = path.to_str().ok_or("sandbox paths must be valid UTF-8")?;
            profile.push_str(&format!("({action} (subpath \"{}\"))\n", path.replace('\\', "\\\\").replace('"', "\\\"")));
            Ok(())
        };
        add("allow file-write*", Path::new("/dev"))?;
        add("allow file-write*", &self.session.path().join("tmp").canonicalize().map_err(|e| e.to_string())?)?;
        for (path, rule) in &self.rules[1..] {
            match rule {
                Rule::Write => add("allow file-read* file-write*", path)?,
                Rule::Read => { add("allow file-read*", path)?; add("deny file-write*", path)?; }
                Rule::Hidden | Rule::Private(_) => {
                    add("deny file-read* file-write*", path)?;
                    // Needed to walk through to allowed directories below.
                    add("allow file-read-metadata", path)?;
                }
            }
        }
        if !self.network { profile.push_str("(deny network*)\n"); }
        Ok(profile)
    }
}

/// A command confined by the active policy, or a plain one without a policy.
pub fn command(program: &str, args: &[&str], cwd: &Path) -> Result<Command, String> {
    let Some(policy) = active() else {
        let mut command = Command::new(program);
        command.args(args).current_dir(cwd);
        return Ok(command);
    };
    if let Some(reason) = &policy.broken {
        return Err(format!("The sandbox does not work, so the command was not run. {reason} The user can turn the sandbox off with /sandbox off."));
    }
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (program, args) = policy.wrap(program.as_ref(), &args, cwd)?;
    let mut command = Command::new(program);
    command.args(args).current_dir("/");
    if MACOS {
        command.current_dir(policy.host_path(cwd, Access::Read).unwrap_or_else(|_| policy.cwd.clone()));
        command.env("TMPDIR", policy.session.path().join("tmp"));
        // Apple's Python otherwise caches bytecode in ~/Library/Caches.
        command.env("PYTHONPYCACHEPREFIX", policy.session.path().join("tmp/pycache"));
    }
    for (name, _) in std::env::vars_os() {
        if withheld(&name.to_string_lossy()) { command.env_remove(name); }
    }
    Ok(command)
}

/// Program and arguments that start a long-running server inside the policy.
pub fn wrap_server(program: &str, args: &[String], cwd: Option<&str>) -> Result<(String, Vec<String>), String> {
    let Some(policy) = active() else { return Ok((program.into(), args.to_vec())) };
    if let Some(reason) = &policy.broken { return Err(reason.clone()); }
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (program, args) = policy.wrap(program.as_ref(), &args, cwd.map_or(policy.cwd.as_path(), Path::new))?;
    let text = |s: OsString| s.into_string().map_err(|_| "sandbox paths must be valid UTF-8".to_string());
    Ok((text(program)?, args.into_iter().map(text).collect::<Result<_, _>>()?))
}

/// `sh -c` for the Bash tools. `escape` runs outside; the permission policy has
/// already put that to the user, see [`wants_escape`].
pub fn shell(script: &str, cwd: &Path, escape: bool) -> Result<Command, String> {
    if escape {
        let mut command = Command::new("sh");
        command.args(["-c", script]).current_dir(cwd);
        return Ok(command);
    }
    command("sh", &["-c", script], cwd)
}

/// Remove the private directories. For exits that skip destructors.
pub fn cleanup() {
    if let Some(policy) = ACTIVE.write().take() {
        let _ = std::fs::remove_dir_all(policy.session.path());
    }
    if let Some(dir) = UNSANDBOXED.lock().take() { let _ = dir.close(); }
}

/// The path a file tool should use on the host.
pub fn resolve(path: &str, base: &Path, access: Access) -> Result<PathBuf, String> {
    match active() {
        Some(policy) => policy.host_path(&base.join(path), access),
        None => Ok(path.into()),
    }
}

/// Undo [`resolve`] for display to the model.
pub fn display_path(path: &Path) -> PathBuf {
    active().map_or_else(|| path.to_path_buf(), |p| p.inside(path))
}

/// Does this tool call ask to run outside? Permission policies and the tools
/// share this one reading, so a malformed value cannot be approved as one thing
/// and executed as another.
pub fn wants_escape(input: &Value) -> bool {
    active().is_some() && match input.get("unsandboxed") {
        Some(Value::Bool(value)) => *value,
        Some(Value::String(value)) => value.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// Add the escape request to a shell tool's schema while a policy is active.
pub fn extend_schema(schema: &mut Value) {
    let Some(policy) = active() else { return };
    let writable: Vec<String> = policy.roots(Access::Write).iter().map(|p| p.display().to_string()).collect();
    schema["properties"]["unsandboxed"] = serde_json::json!({
        "type": "boolean",
        "description": format!("Commands run in a sandbox. Writable: {} and a temporary /tmp. Most of the home directory is hidden, and files created there are discarded.{} Set true only when the command cannot work inside (sudo, raw sockets such as nmap -sS, git push): the user is then asked to approve running it outside.",
            writable.join(", "), if policy.network { "" } else { " There is no network." })
    });
    schema["properties"]["reason"] = serde_json::json!({
        "type": "string", "description": "With unsandboxed: why the command must run outside the sandbox"
    });
}

/// Explain a failure the sandbox probably caused.
pub fn hint(output: &str) -> Option<&'static str> {
    const SIGNS: [&str; 5] = ["Operation not permitted", "Read-only file system", "no new privileges", "missing cap_net_raw", "Couldn't open a raw socket"];
    const OFFLINE: [&str; 6] = ["Could not resolve host", "Network is unreachable", "name resolution", "Name or service not known", "missing cap_net_raw", "Failed to resolve"];
    if active().is_some_and(|p| !p.network) && OFFLINE.iter().any(|sign| output.contains(sign)) {
        return Some("\n[The network is off in this sandbox, whatever the error above says. If the command needs it, retry with unsandboxed=true and a reason; the user will be asked.]");
    }
    if active().is_some() && (output.contains("server_not_running") || output.contains("no herdr server")) {
        return Some("\n[herdr is running, but this sandbox hides it. Do not start another one. Retry the command with unsandboxed=true and a reason; the user will be asked.]");
    }
    (active().is_some() && SIGNS.iter().any(|sign| output.contains(sign))).then_some(
        "\n[This may be the sandbox. If the command needs to run outside it, retry with unsandboxed=true and a reason; the user will be asked.]")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // Policies are tested directly: the active one is global to the process,
    // and other tests in this crate rely on there being none.
    #[test]
    fn leftovers_go_and_everything_else_stays() {
        let root = tempfile::tempdir().unwrap();
        let path = |name: &str| root.path().join(name);
        let gone = (1..).map(|n| 4_000_000 + n).find(|pid| nix::sys::signal::kill(nix::unistd::Pid::from_raw(*pid), None).is_err()).unwrap();
        let (dead, alive) = (format!("mycli-output-{gone}-abc"), format!("mycli-output-{}-abc", std::process::id()));
        for name in [&dead, &alive] { std::fs::create_dir(path(name)).unwrap(); std::fs::write(path(name).join("x"), "x").unwrap(); }
        for name in ["mycli-output-aB3dE9", "mycli-task-aB3dE9", "mycli-output-notes.txt", "other-aB3dE9"] { std::fs::write(path(name), "x").unwrap(); }
        std::os::unix::fs::symlink(path("other-aB3dE9"), path("mycli-output-LinkLn")).unwrap();
        remove_stale_in(root.path(), UNSANDBOXED_PREFIX);
        assert!(!path(&dead).exists() && path(&alive).exists() && path("mycli-output-aB3dE9").exists());
        remove_old_files(root.path(), std::time::Duration::from_secs(3600));
        assert!(path("mycli-output-aB3dE9").exists(), "too new");
        std::thread::sleep(std::time::Duration::from_millis(20));
        remove_old_files(root.path(), std::time::Duration::ZERO);
        assert!(!path("mycli-output-aB3dE9").exists() && !path("mycli-task-aB3dE9").exists());
        assert!(path("mycli-output-notes.txt").exists() && path("other-aB3dE9").exists() && path("mycli-output-LinkLn").is_symlink() && path(&alive).exists());
    }

    struct Fixture { _dir: tempfile::TempDir, home: PathBuf, project: PathBuf, policy: Policy }

    fn fixture(network: bool) -> Fixture {
        let dir = tempfile::tempdir_in("/var/tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (home, project) = (root.join("home"), root.join("home/project"));
        for d in ["project/.git/hooks", "tools", "extra/keep", ".ssh"] { std::fs::create_dir_all(home.join(d)).unwrap(); }
        for f in ["project/a.txt", "tools/run", ".ssh/id", "extra/token", "project/.git/config"] { std::fs::write(home.join(f), "data").unwrap(); }
        std::os::unix::fs::symlink(home.join(".ssh/id"), project.join("link")).unwrap();
        std::os::unix::fs::symlink(home.join("new"), project.join("dangling")).unwrap();
        let limits = Limits { cwd: project.clone(), home: home.clone(), network,
            write: vec![home.join("extra"), home.join("missing")], read: vec![home.join("tools")], hide: vec![home.join("extra/token")] };
        let policy = Policy::new(limits, new_session().unwrap()).unwrap();
        Fixture { _dir: dir, home, project, policy }
    }

    #[test]
    fn file_tools_follow_the_rules() {
        let Fixture { home, project, policy, .. } = &fixture(true);
        let can = |path: PathBuf, access| policy.host_path(&path, access).is_ok();
        use Access::*;
        for path in [project.join("a.txt"), project.join("new/deep.txt"), home.join("extra/x")] { assert!(can(path, Write)); }
        for path in [home.join("tools/run"), project.join(".git/config"), project.join(".git/hooks/x"), "/etc/hosts".into()] {
            assert!(can(path.clone(), Read), "{path:?}");
            assert!(!can(path.clone(), Write), "{path:?}");
        }
        for path in [home.join(".ssh/id"), project.join("link"), project.join("../.ssh/id"), home.join("extra/token"), home.join("nothing")] {
            assert!(!can(path.clone(), Read), "{path:?}");
            assert!(!can(path.clone(), Write), "{path:?}");
        }
        assert!(!can(project.join("dangling"), Write));
        // A dangling link whose target itself passes through a link.
        std::os::unix::fs::symlink(home.join(".ssh"), project.join("dir")).unwrap();
        std::os::unix::fs::symlink(project.join("dir/new"), project.join("twice")).unwrap();
        assert!(!can(project.join("twice"), Write));
        std::os::unix::fs::symlink(project.join("loop"), project.join("loop")).unwrap();
        let _ = can(project.join("loop"), Read);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn temporary_files_are_private_and_links_cannot_leave() {
        let Fixture { home, policy, .. } = &fixture(true);
        let tmp = policy.host_path(Path::new("/tmp/x/y"), Access::Write).unwrap();
        assert_eq!(tmp, policy.session.path().join("tmp/x/y"));
        assert_eq!(policy.inside(&tmp), Path::new("/tmp/x/y"));
        std::os::unix::fs::symlink(home.join(".ssh"), policy.session.path().join("tmp/out")).unwrap();
        assert!(policy.host_path(Path::new("/tmp/out/id"), Access::Read).is_err());
        assert!(policy.host_path(Path::new("/tmp/out/id"), Access::Write).is_err());
        // Tool state in the private home can be read back, not written by tools.
        std::fs::write(policy.session.path().join("home/state"), "x").unwrap();
        assert!(policy.host_path(&home.join("state"), Access::Read).is_ok());
        assert!(policy.host_path(&home.join("state"), Access::Write).is_err());
    }

    #[cfg(target_os = "linux")]
    fn run(policy: &Policy, script: &str) -> (bool, String) {
        let (program, args) = policy.wrap("sh".as_ref(), &["-c".into(), script.into()], &policy.cwd).unwrap();
        let output = std::process::Command::new(program).args(args).output().unwrap();
        (output.status.success(), String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn commands_follow_the_same_rules() {
        let Fixture { home, project, policy, .. } = &fixture(false);
        if let Some(reason) = policy.broken() {
            // CI containers may forbid namespaces; that must be reported, not ignored.
            eprintln!("skipped: {reason}");
            return;
        }
        let h = home.display();
        assert_eq!(run(policy, "pwd; echo ok > b.txt; cat b.txt").1, format!("{}\nok", project.display()));
        assert!(project.join("b.txt").exists());
        assert!(run(policy, &format!("echo x > {h}/extra/new && cat {h}/tools/run")).0);
        for script in [format!("cat {h}/.ssh/id"), "cat link".into(), "echo x > .git/config".into(), "touch .git/hooks/x".into(),
            format!("touch {h}/tools/x"), "touch /etc/mycli-test".into()] {
            assert!(!run(policy, &script).0, "{script}");
        }
        assert_eq!(run(policy, &format!("cat {h}/extra/token")), (true, String::new()));
        // Private directories persist between commands and stay off the host.
        assert!(run(policy, "echo 1 > /tmp/mycli-kept").0);
        assert_eq!(run(policy, "cat /tmp/mycli-kept").1, "1");
        assert!(!Path::new("/tmp/mycli-kept").exists());
        // Neither host processes nor, with network off, other interfaces.
        assert_eq!(run(policy, &format!("kill -0 {} 2>/dev/null || echo gone", std::process::id())).1, "gone");
        assert_eq!(run(policy, "tail -n +3 /proc/net/dev | grep -vc lo:").1, "0");
    }

    #[test]
    fn a_directory_holding_home_is_refused() {
        let Fixture { home, .. } = &fixture(true);
        for cwd in [home.clone(), home.parent().unwrap().into(), "/".into()] {
            let limits = Limits { cwd, home: home.clone(), ..Default::default() };
            assert!(Policy::new(limits, new_session().unwrap()).is_err());
        }
    }

    #[test]
    fn seatbelt_profile_orders_rules_and_quotes_paths() {
        let Fixture { home, project, policy, .. } = &fixture(false);
        let profile = policy.seatbelt().unwrap();
        let at = |text: String| profile.find(&text).unwrap_or_else(|| panic!("{text} not in\n{profile}"));
        let hidden = at(format!("(deny file-read* file-write* (subpath \"{}\"))", home.display()));
        assert!(hidden < at(format!("(allow file-read* file-write* (subpath \"{}\"))", project.display())));
        assert!(profile.ends_with("(deny network*)\n"));
    }

    #[test]
    fn secrets_and_desktop_services_are_withheld() {
        for name in ["OPENAI_API_KEY", "SSH_AUTH_SOCK", "github_token", "DISPLAY"] { assert!(withheld(name)); }
        for name in ["PATH", "HOME", "LANG", "TERM", "CARGO_HOME"] { assert!(!withheld(name)); }
    }
}
