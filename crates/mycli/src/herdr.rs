//! Tell herdr, the terminal workspace, what mycli is doing: working, idle, or
//! waiting for a decision. herdr shows it in its sidebar, notifies the user, and
//! after a restart opens the same session again.
//!
//! A thread of its own runs the `herdr` command, so nothing here ever waits or
//! fails for the user. Only the latest state is sent.

use parking_lot::{Condvar, Mutex};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const NAME: &str = "mycli";
/// herdr answers in milliseconds, or it hangs.
const PATIENCE: Duration = Duration::from_secs(2);

#[derive(Clone, PartialEq, Debug)]
enum State { Idle, Working, Blocked(String) }

#[derive(Clone, PartialEq, Debug)]
struct Report { state: State, session: String }

struct Shared {
    next: Option<Report>,
    session: String,
    state: Option<State>,
    /// mycli ends: the thread takes its reports back and stops.
    closing: bool,
    closed: bool,
}
static SHARED: Mutex<Shared> = Mutex::new(Shared { next: None, session: String::new(), state: None, closing: false, closed: false });
static WAKE: Condvar = Condvar::new();
static CLOSED: Condvar = Condvar::new();
static ON: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
struct Pane { herdr: String, id: String }

fn pane() -> Option<Pane> {
    let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    (var("HERDR_ENV")? == "1").then_some(())?;
    Some(Pane { herdr: var("HERDR_BIN_PATH")?, id: var("HERDR_PANE_ID")? })
}

/// For the system prompt: inside the sandbox herdr looks as if it were not
/// running, and a model then gives up or starts one of its own.
///
/// herdr stays hidden on purpose. Who reaches it can type into every pane, also
/// into one where another agent works without a sandbox.
pub fn about(sandboxed: bool) -> Option<String> {
    let pane = pane()?;
    let reach = if sandboxed { " The sandbox hides herdr: there it looks as if no server were running, which is wrong. Run a `herdr` command with unsandboxed=true and a reason; the user approves it." } else { "" };
    Some(format!("herdr: this terminal is pane {} of the herdr workspace, next to panes with other agents.{reach} \
Use it only when the user asks for something in another pane. `herdr agent list` shows the agents and their pane IDs, `herdr agent prompt <pane ID> \"<text>\"` sends one a message, `herdr pane run <pane ID> \"<text>\"` if it answers agent_not_ready. Say in the message that it comes from mycli in this pane.\n", pane.id))
}

/// An interactive session begins. Does nothing outside herdr.
pub fn start(session: &str) {
    let Some(pane) = pane() else { return };
    // Also with input from a pipe the terminal of the pane would be the same.
    if !crate::transcript::interactive() || ON.swap(true, Ordering::SeqCst) { return; }
    SHARED.lock().session = session.into();
    std::thread::spawn(move || {
        // The variables are inherited by everything started in the pane. A mycli
        // below tmux or another agent must not speak for the whole pane.
        if at_the_pane(std::process::id(), process) { work(&pane); } else { ON.store(false, Ordering::SeqCst); }
        SHARED.lock().closed = true;
        CLOSED.notify_all();
    });
}

/// Send reports one after the other. The last one takes them back, so that none
/// can arrive after it.
fn work(pane: &Pane) {
    let mut sent = None;
    loop {
        let report = {
            let mut shared = SHARED.lock();
            while shared.next.is_none() && !shared.closing { WAKE.wait(&mut shared); }
            if shared.closing { break; }
            shared.next.take()
        };
        if report == sent { continue; }
        if let Some(report) = &report { run(&pane.herdr, &arguments(&pane.id, report, number())); }
        sent = report;
    }
    if sent.is_some() {
        run(&pane.herdr, &["pane", "release-agent", &pane.id, "--source", NAME, "--agent", NAME, "--seq", &number().to_string()].map(String::from));
    }
}

/// The session changed.
pub fn session(id: &str) { if ON.load(Ordering::SeqCst) { SHARED.lock().session = id.into(); } }

fn tell(state: State) {
    if !ON.load(Ordering::SeqCst) { return; }
    let mut shared = SHARED.lock();
    shared.state = Some(state.clone());
    shared.next = Some(Report { state, session: shared.session.clone() });
    WAKE.notify_one();
}

pub fn working() { tell(State::Working); }

/// Ready for input, in this session.
pub fn idle(session: &str) {
    if !ON.load(Ordering::SeqCst) { return; }
    SHARED.lock().session = session.into();
    tell(State::Idle);
}

/// The user has to decide something, until this is dropped.
pub struct Blocked(Option<State>);
pub fn blocked(why: &str) -> Blocked {
    let before = SHARED.lock().state.clone();
    tell(State::Blocked(why.into()));
    Blocked(before)
}
impl Drop for Blocked {
    fn drop(&mut self) {
        // Unless something newer was said meanwhile.
        if !matches!(SHARED.lock().state, Some(State::Blocked(_))) { return; }
        if let Some(state) = self.0.take() { tell(state); }
    }
}

/// mycli ends. Waits a moment, since nobody would send it later.
pub fn release() {
    if !ON.swap(false, Ordering::SeqCst) { return; }
    let mut shared = SHARED.lock();
    shared.closing = true;
    WAKE.notify_one();
    let until = Instant::now() + PATIENCE;
    while !shared.closed && !CLOSED.wait_until(&mut shared, until).timed_out() {}
}

/// Grows with every report, also from one mycli to the next.
fn number() -> u64 {
    static LAST: Mutex<u64> = Mutex::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_micros() as u64);
    let mut last = LAST.lock();
    *last = now.max(*last + 1);
    *last
}

fn arguments(pane: &str, report: &Report, number: u64) -> Vec<String> {
    let (state, message) = match &report.state { State::Idle => ("idle", None), State::Working => ("working", None), State::Blocked(why) => ("blocked", Some(why)) };
    let mut out: Vec<String> = ["pane", "report-agent", pane, "--source", NAME, "--agent", NAME, "--state", state, "--seq"].map(String::from).into();
    out.push(number.to_string());
    if let Some(message) = message { out.extend(["--message".into(), message.clone()]); }
    if !report.session.is_empty() {
        out.extend(["--agent-session-id".into(), report.session.clone()]);
        // The session knows its model and persona. `-y` and `--no-sandbox` are
        // left out: nobody may be there when herdr starts it again.
        out.extend(["--", NAME, "--resume", &report.session].map(String::from));
    }
    out
}

fn run(herdr: &str, arguments: &[String]) {
    let Ok(mut child) = Command::new(herdr).args(arguments).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return };
    let until = Instant::now() + PATIENCE;
    while Instant::now() < until {
        if !matches!(child.try_wait(), Ok(None)) { return; }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Parent, terminal and program of a process. `ps`, because macOS has no /proc;
/// there everything after the first `=` of an option is a title.
fn process(id: u32) -> Option<(u32, String, String)> {
    let output = Command::new("ps").args(["-o", "ppid=", "-o", "tty=", "-o", "comm=", "-p", &id.to_string()]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let mut words = text.split_whitespace();
    let (parent, terminal) = (words.next()?.parse().ok()?, words.next()?.to_string());
    let program = words.collect::<Vec<_>>().join(" ");
    Some((parent, terminal, program.rsplit('/').next().unwrap_or_default().to_string()))
}

/// Whether process `id` is on the terminal that herdr opened for the pane: the
/// one of herdr's own child among its ancestors.
fn at_the_pane(id: u32, process: impl Fn(u32) -> Option<(u32, String, String)>) -> bool {
    let Some((mut parent, ours, _)) = process(id) else { return false };
    let mut above = ours.clone();
    for _ in 0..40 {
        let Some((next, terminal, program)) = process(parent) else { return false };
        if program.eq_ignore_ascii_case("herdr") { return ours == above && ours.chars().any(char::is_alphanumeric); }
        (parent, above) = (next, terminal);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_session_directly_in_the_pane_reports() {
        let tree = |id: u32| match id {
            1 => Some((0, "?".to_string(), "systemd".to_string())),
            10 => Some((1, "?".into(), "herdr".into())),
            20 => Some((10, "pts/3".into(), "zsh".into())),
            30 => Some((20, "pts/3".into(), "mycli".into())),
            // Another agent runs it in a terminal of its own.
            40 => Some((20, "pts/3".into(), "claude".into())),
            50 => Some((40, "pts/9".into(), "mycli".into())),
            // tmux: the server is no child of the pane.
            60 => Some((1, "?".into(), "tmux: server".into())),
            70 => Some((60, "pts/5".into(), "zsh".into())),
            80 => Some((70, "pts/5".into(), "mycli".into())),
            // Started without a terminal.
            90 => Some((10, "?".into(), "mycli".into())),
            _ => None,
        };
        assert!(at_the_pane(30, tree));
        for id in [50, 80, 90, 99] { assert!(!at_the_pane(id, tree), "{id}"); }
        assert!(process(std::process::id()).is_some_and(|(parent, _, program)| parent > 0 && !program.is_empty()));
    }

    #[test]
    fn a_report_can_resume_the_session_but_not_without_questions() {
        let report = Report { state: State::Blocked("Bash asks".into()), session: "abc-1".into() };
        let words = arguments("w1:p2", &report, 7);
        assert_eq!(words[..11], ["pane", "report-agent", "w1:p2", "--source", "mycli", "--agent", "mycli", "--state", "blocked", "--seq", "7"]);
        assert_eq!(words[11..], ["--message", "Bash asks", "--agent-session-id", "abc-1", "--", "mycli", "--resume", "abc-1"]);
        let (first, second) = (number(), number());
        assert!(second > first && first > 1_700_000_000_000_000);
    }
}
