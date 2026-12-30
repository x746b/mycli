//! `mycli --check-skill` and `/skill add`: is this folder a skill that works
//! here, and does it give nothing away?
//!
//! A skill made from finished work easily carries that work along: a password,
//! an address, the answer. Checks by script find what a model overlooks.

use crate::skill_import::{place, rules::Rules, valid_name, MAX_FILE};
use anyhow::{bail, ensure, Context, Result};
use cersei_tools::skills::try_parse_frontmatter;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

const MAX_FILES: usize = 200;
/// Lines of SKILL.md that a local model still follows well.
const LONG: usize = 150;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Level { Error, Warning }

#[derive(Debug)]
pub struct Finding { pub level: Level, pub place: String, pub text: String }

struct File { path: PathBuf, bytes: Vec<u8>, runs: bool }

/// A folder as it was when it was read. What is installed is what was checked
/// and shown, whatever happens to the folder meanwhile.
pub struct Skill {
    pub name: String,
    source: PathBuf,
    files: Vec<File>,
    pub findings: Vec<Finding>,
    /// Whether mycli could load it at all, whatever else is wrong.
    pub usable: bool,
}

fn regex(pattern: &str) -> Regex { Regex::new(pattern).expect("valid pattern") }

/// Kinds of secrets; the first group is the value. True: the pattern also fits
/// a text about secrets, so the value itself has to look like one.
static SECRETS: LazyLock<Vec<(&str, bool, Regex)>> = LazyLock::new(|| [
    ("a private key", false, r"(-----BEGIN [A-Z ]*PRIVATE KEY-----)"),
    ("a flag", false, r"\b((?:HTB|FLAG|CTF|picoCTF|THM)\{[^}\s.<$]{5,}\})"),
    ("a password hash", false, r"\b([0-9a-fA-F]{32}:[0-9a-fA-F]{32})\b"),
    ("a password hash", false, r"(\$(?:1|2[aby]|5|6|y|krb5\w*)\$[^\s'\x22`]{20,})"),
    ("an access key", false, r"\b((?:sk|pk|rk)-[A-Za-z0-9_-]{20,}|gh[pousr]_[A-Za-z0-9]{30,}|github_pat_\w{30,}|AKIA[0-9A-Z]{16}|xox[abprs]-[\w-]{10,})"),
    ("a token", false, r"\b(eyJ[\w-]{10,}\.[\w-]{10,}\.[\w-]*)"),
    ("a login in an address", true, r"\w+://[^\s/:@<$]+:([^\s/@<$]{3,})@"),
    ("a password or key", true, r"(?i)(?:password|passwd|pass|pwd|secret|token|api[_-]?key)\b[\x22']?\s*(?:[:=]|\bis\b)\s*[\x22'`]?([^\s\x22'`,;)]{6,})"),
].map(|(what, loose, pattern)| (what, loose, regex(pattern))).into());

/// Values that only stand for one.
static STAND_IN: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^[<%{\[*]|^\$(?:[a-z_]\w*|\{)|\.\.\.|\*\*\*|your|example|placeholder|change.?me|xxx|environ|getenv|[(\[]"));

/// Words of texts about logins, and logins that everybody knows.
static COMMON: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^(?:password|passwd|secret|token|postgres|postgresql|mysql|redis|default|admin|root|guest|test|user|base(?:32|58|64)|sha\d*|sha-?\d+|md5|oauth2?|aes-?\d*|argon2\w*|bcrypt|hs256|rs256|utf-?8)$"));

/// Whether the value for a loose pattern looks like a secret, not like a word.
fn looks_secret(what: &str, value: &str) -> bool {
    if STAND_IN.is_match(value) || COMMON.is_match(value) { return false; }
    let has = |test: fn(char) -> bool| value.chars().any(test);
    what == "a login in an address" || has(|c| c.is_ascii_alphabetic()) && has(|c| c.is_ascii_digit() || "@!#%^&*+=?~".contains(c))
}

/// Letters of both cases, a digit and a sign: hardly ever anything but a password.
fn bare_password(word: &str) -> bool {
    let has = |test: fn(char) -> bool| word.chars().any(test);
    (8..=40).contains(&word.len()) && word.chars().all(|c| c.is_ascii_alphanumeric() || "@!#%^&*+?~_.$-".contains(c)) && !STAND_IN.is_match(word)
        && has(|c| c.is_ascii_uppercase()) && has(|c| c.is_ascii_lowercase()) && has(|c| c.is_ascii_digit()) && has(|c| "@!#%^&*+?~".contains(c))
}

fn secrets(line: &str) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = SECRETS.iter().flat_map(|(what, loose, pattern)| pattern.captures_iter(line)
        .map(|found| found[1].trim_end_matches(['.', ',']).to_string()).filter(|value| !loose || looks_secret(what, value)).map(|value| (*what, value)).collect::<Vec<_>>()).collect();
    out.extend(line.split(|c: char| c.is_whitespace() || "`'\"(),;:=|<>[]{}/".contains(c)).map(|word| word.trim_end_matches(['.', '?'])).filter(|word| bare_password(word)).map(|word| ("a password", word.to_string())));
    out
}

/// Whether the part of `line` is a word of its own.
fn alone(line: &str, start: usize, end: usize) -> bool {
    let part = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    !part(line[..start].chars().next_back()) && !part(line[end..].chars().next())
}

static ADDRESS: LazyLock<Regex> = LazyLock::new(|| regex(r"\b((?:[0-9]{1,3}\.){3}[0-9]{1,3})\b(/[0-9]+)?"));
static DATE: LazyLock<Regex> = LazyLock::new(|| regex(r"\b20[2-9]\d-[01]\d-[0-3]\d\b"));
static HOME: LazyLock<Regex> = LazyLock::new(|| regex(r"(/(?:home|Users)/[A-Za-z][\w-]*)"));
/// Tools and options that only Claude Code has.
static FOREIGN: LazyLock<Regex> = LazyLock::new(|| regex(r"\b(?:ToolSearch|AskUserQuestion|SendMessage|run_in_background|subagent_type|EnterPlanMode|ExitPlanMode|NotebookEdit|MultiEdit|ScheduleWakeup|TaskOutput|TaskStop|TaskCreate|TaskUpdate)\b|\bMonitor\("));
/// Words after `/skill` that are commands.
const RESERVED: [&str; 5] = ["add", "list", "reload", "path", "paths"];
static OPEN: LazyLock<Regex> = LazyLock::new(|| regex(r"\b(TODO|FIXME|TBD|XXX)\b"));
static MENTION: LazyLock<Regex> = LazyLock::new(|| regex(r"(?:^|[\s`'\x22(\[])((\$\{CLAUDE_SKILL_DIR\}/)?((?:references|scripts|assets|templates|examples)/[\w./-]*\w))"));
static MEDIUM: LazyLock<Regex> = LazyLock::new(|| regex(r"\b(Background(?:Start|Wait|Output|List|Stop)|TodoWrite|Agent tool|Glob|Grep)\b"));
static FULL: LazyLock<Regex> = LazyLock::new(|| regex(r"\b(WebFetch)\b"));

/// Enough to find it, not enough to use it.
fn masked(value: &str) -> String { format!("{}…", value.chars().take(3).collect::<String>()) }

impl Skill {
    pub fn read(folder: &Path) -> Result<Self> {
        ensure!(folder.is_dir(), "{} is not a folder", folder.display());
        // Without links and `..`, so that the folder has its real name.
        let source = folder.canonicalize()?;
        ensure!(source.join("SKILL.md").exists(), "{} has no SKILL.md", source.display());
        let mut skill = Self { name: source.file_name().unwrap_or_default().to_string_lossy().into_owned(), source: source.clone(), files: Vec::new(), findings: Vec::new(), usable: false };
        for entry in walkdir::WalkDir::new(&source).sort_by_file_name().into_iter()
            .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.')) {
            let entry = entry?;
            if entry.file_type().is_dir() { continue; }
            let path = entry.path().strip_prefix(&source)?.to_path_buf();
            if !entry.file_type().is_file() { skill.error(path.display(), "is a link; copy the file into the folder instead"); continue; }
            let meta = entry.metadata()?;
            ensure!(meta.len() <= MAX_FILE, "{} is larger than 5 MB", entry.path().display());
            ensure!(skill.files.len() < MAX_FILES, "More than {MAX_FILES} files in {}; is this a skill?", source.display());
            let runs = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o100 != 0;
            skill.files.push(File { path, bytes: std::fs::read(entry.path())?, runs });
        }
        skill.check();
        Ok(skill)
    }

    fn error(&mut self, place: impl std::fmt::Display, text: impl Into<String>) { self.findings.push(Finding { level: Level::Error, place: place.to_string(), text: text.into() }); }
    fn warn(&mut self, place: impl std::fmt::Display, text: impl Into<String>) { self.findings.push(Finding { level: Level::Warning, place: place.to_string(), text: text.into() }); }
    pub fn errors(&self) -> impl Iterator<Item = &Finding> { self.findings.iter().filter(|finding| finding.level == Level::Error) }

    fn texts(&self) -> Vec<(String, String)> {
        self.files.iter().filter_map(|file| Some((file.path.display().to_string(), std::str::from_utf8(&file.bytes).ok()?.to_string()))).collect()
    }

    fn check(&mut self) {
        let texts = self.texts();
        let Some(main) = texts.iter().find(|(path, _)| path == "SKILL.md").map(|(_, text)| text.clone()) else {
            return self.error("SKILL.md", "is a link or not UTF-8 text");
        };
        let (header, body) = match try_parse_frontmatter(&main) {
            Ok(parsed) => parsed,
            Err(error) => return self.error("SKILL.md:1", format!("the header is not valid: {error}")),
        };
        let folder = self.name.clone();
        match header.get("name") {
            None => self.error("SKILL.md:1", format!("the header has no name; add `name: {folder}`")),
            Some(name) if !valid_name(name) => self.error("SKILL.md:1", format!("{name:?} cannot be a name; use letters, digits, - and _")),
            Some(name) => { if *name != folder { self.warn("SKILL.md:1", format!("the name is {name}, the folder {folder}; the skill will be called {name}")); } self.name = name.clone(); }
        }
        match header.get("description").map(|text| text.trim()) {
            None | Some("") => self.error("SKILL.md:1", "the header has no description: what it does and when to use it"),
            Some(text) if text.chars().count() > 400 => self.warn("SKILL.md:1", "the description is long; two sentences are enough"),
            _ => {}
        }
        if RESERVED.contains(&self.name.to_ascii_lowercase().as_str()) { self.error("SKILL.md:1", format!("/skill {} is a command of mycli; choose another name", self.name)); }
        if body.trim().is_empty() { self.error("SKILL.md", "has no text below the header"); }
        self.usable = !body.trim().is_empty() && valid_name(header.get("name").unwrap_or(&folder)) && valid_name(&self.name) && !RESERVED.contains(&self.name.to_ascii_lowercase().as_str());
        let lines = main.lines().count();
        if lines > LONG || main.len() > 15_000 { self.warn("SKILL.md", format!("is long ({lines} lines, {} KB); move details to references/", main.len() / 1024)); }

        let given = header.get("requires-tier").map(String::as_str).unwrap_or("");
        if !["", "medium", "full"].contains(&given) { self.error("SKILL.md:1", format!("requires-tier is medium or full, not {given:?}")); }
        let needed = if FULL.is_match(&body) || header.get("requires-mcp").is_some_and(|servers| !servers.trim().is_empty()) { "full" } else if MEDIUM.is_match(&body) { "medium" } else { "" };
        if !needed.is_empty() && given != "full" && given != needed {
            let why = if needed == "full" { FULL.find(&body) } else { MEDIUM.find(&body) }.map_or("an MCP server", |found| found.as_str());
            self.warn("SKILL.md:1", format!("needs {needed} tools ({why}); add `requires-tier: {needed}`, unless there is another way without them"));
        }

        // Files that are named and files that are there.
        let paths: Vec<String> = self.files.iter().map(|file| file.path.display().to_string()).collect();
        let mut missing: Vec<String> = Vec::new();
        for (path, text) in texts.iter().filter(|(path, _)| path.ends_with(".md")) {
            for (at, line, fenced) in with_fences(text) {
                for found in MENTION.captures_iter(line) {
                    // Code blocks hold examples, unless they name the folder of the skill.
                    if fenced && found.get(2).is_none() { continue; }
                    let name = found[3].to_string();
                    let known = paths.iter().any(|path| *path == name || path.starts_with(&format!("{name}/")));
                    if known || missing.contains(&name) { continue; }
                    // `scripts/` and the like may also be folders of the project the skill works on.
                    let ours = found.get(2).is_some() || name.starts_with("references/")
                        || paths.iter().any(|path| path.split('/').next() == name.split('/').next());
                    let text = format!("names a file that is not there: {name}");
                    if ours { self.error(format!("{path}:{at}"), text); } else { self.warn(format!("{path}:{at}"), text + ". Fine if it belongs to the project"); }
                    missing.push(name);
                }
            }
        }
        for path in paths.iter().filter(|path| *path != "SKILL.md" && *path != "IMPORT.md") {
            let file = Path::new(path).file_name().unwrap_or_default().to_string_lossy().into_owned();
            let dir = Path::new(path).parent().map(|dir| format!("{}/", dir.display())).unwrap_or_default();
            let named = texts.iter().any(|(other, text)| other != path && (text.contains(&file) || dir.len() > 1 && (text.contains(&format!("{dir}*")) || text.contains(&format!("{dir}`")))));
            if !named { self.warn(path, "is never mentioned, so nobody will read it"); }
        }

        for (path, text) in &texts {
            for (at, line) in text.lines().enumerate() { self.line(&format!("{path}:{}", at + 1), line, path.ends_with(".md")); }
        }
    }

    fn line(&mut self, place: &str, line: &str, prose: bool) {
        // The report of an import: when and from where is its purpose.
        let report = place.starts_with("IMPORT.md");
        // One secret for a line is enough: the same one often fits two patterns.
        if let Some((what, value)) = secrets(line).into_iter().next() { self.error(place, format!("looks like {what}: {}. Take it out; let the user pass it", masked(&value))); }
        if report { return; }
        if prose {
            if let Some(found) = FOREIGN.find(line) {
                let rules = Rules::new(Vec::new(), String::new(), &[], &[]);
                let meaning = rules.find(found.as_str()).first().map_or("mycli has no such tool; see references/writing.md of the skill-creator for what it has", |rule| rule.meaning);
                self.error(place, format!("written for Claude Code ({}). {meaning}", found.as_str().trim_end_matches('(')));
            }
            if line.contains("mcp__") { self.error(place, "written for Claude Code (mcp__ prefix). Use the tool's own name, and `requires-mcp` in the header"); }
            if line.contains("awk") && regex(r"'[^']*\$\d[^']*'").is_match(line) && place.starts_with("SKILL.md") { self.error(place, "mycli replaces $1 by an argument; write $(1) in awk programs"); }
        }
        let mut once = |found: Option<&str>, what: &str| if let Some(found) = found { self.findings.push(Finding { level: Level::Warning, place: place.into(), text: format!("may belong to one job only: {what} {found}. Use an argument or a placeholder") }); };
        let address = ADDRESS.captures_iter(line).find(|found| {
            let parts: Vec<u32> = found[1].split('.').filter_map(|part| part.parse().ok()).collect();
            // Networks, the machine itself and versions such as 1.2.3.400 are no targets.
            found.get(2).is_none() && parts.len() == 4 && parts.iter().all(|part| *part < 256) && ![0, 127, 255].contains(&parts[0]) && parts[3] != 0
        }).map(|found| found[1].to_string());
        once(address.as_deref(), "the address");
        once(DATE.find(line).map(|found| found.as_str()), "the date");
        once(HOME.captures(line).map(|found| found.get(1).map_or("", |m| m.as_str())), "the home directory");
        if let Some(open) = OPEN.find(line) { self.warn(place, format!("not finished: {}", open.as_str())); }
    }

    /// Look for secrets of `source`, the text the skill was made from. A value
    /// that no pattern would find in the skill is easily found by comparison.
    pub fn compare(&mut self, source: &str) {
        let mut values: Vec<(&str, String)> = source.lines().flat_map(secrets).filter(|(_, value)| value.len() >= 6).collect();
        values.sort_by(|a, b| a.1.cmp(&b.1));
        values.dedup_by(|a, b| a.1 == b.1);
        // All at once: a long conversation can hold thousands.
        let Ok(finder) = aho_corasick::AhoCorasick::new(values.iter().map(|(_, value)| value)) else { return };
        let told: std::collections::HashSet<String> = self.findings.iter()
            .filter(|finding| ["looks like", "holds "].iter().any(|start| finding.text.starts_with(start))).map(|finding| finding.place.clone()).collect();
        for (path, text) in self.texts() {
            for (at, line) in text.lines().enumerate() {
                let Some(found) = finder.find_overlapping_iter(line).find(|found| alone(line, found.start(), found.end())) else { continue };
                let place = format!("{path}:{}", at + 1);
                if told.contains(&place) { continue; }
                let (what, value) = &values[found.pattern().as_usize()];
                self.error(place, format!("holds {what} from the work it was made from: {}. Also an example needs an invented one", masked(value)));
            }
        }
    }

    pub fn findings_text(&self) -> String {
        let mut out = String::new();
        // Errors first, then in the order of the files.
        let of = |level| self.findings.iter().filter(move |finding| finding.level == level);
        for finding in of(Level::Error).chain(of(Level::Warning)) { out.push_str(&format!("{}  {}  {}\n", if finding.level == Level::Error { "error  " } else { "warning" }, finding.place, finding.text)); }
        let errors = self.errors().count();
        let warnings = self.findings.len() - errors;
        out + &format!("{}: {} file{}, {errors} error{}, {warnings} warning{}", self.name, self.files.len(), if self.files.len() == 1 { "" } else { "s" },
            if errors == 1 { "" } else { "s" }, if warnings == 1 { "" } else { "s" })
    }

    /// What is new or different, for the user to read before it is installed.
    pub fn preview(&self, target: &Path) -> String {
        use crate::ui::{ACCENT, DIM, GREEN, RED, RESET};
        const SHOWN: usize = 400;
        let mut out = String::new();
        for file in &self.files {
            let Ok(new) = std::str::from_utf8(&file.bytes) else { out.push_str(&format!("{ACCENT}{}{RESET} {DIM}not text, {} bytes{RESET}\n", file.path.display(), file.bytes.len())); continue; };
            let old = std::fs::read_to_string(target.join(&file.path)).unwrap_or_default();
            if old == new { continue; }
            out.push_str(&format!("{ACCENT}{}{RESET}{}\n", file.path.display(), if file.runs { " (can be run)" } else { "" }));
            let diff = similar::TextDiff::from_lines(old.as_str(), new);
            let rows: Vec<String> = diff.unified_diff().context_radius(1).iter_hunks().flat_map(|hunk| hunk.iter_changes().map(|change| {
                let line = crate::output_view::safe_text(change.value().trim_end_matches(['\n', '\r']));
                match change.tag() {
                    similar::ChangeTag::Delete => format!("{RED}- {line}{RESET}\n"),
                    similar::ChangeTag::Insert if old.is_empty() => format!("  {line}\n"),
                    similar::ChangeTag::Insert => format!("{GREEN}+ {line}{RESET}\n"),
                    similar::ChangeTag::Equal => format!("{DIM}  {line}{RESET}\n"),
                }
            }).collect::<Vec<_>>()).collect();
            out.extend(rows.iter().take(SHOWN).cloned());
            if rows.len() > SHOWN { out.push_str(&format!("{DIM}  … {} more lines in {}{RESET}\n", rows.len() - SHOWN, self.source.join(&file.path).display())); }
            out.push('\n');
        }
        out
    }

    pub fn install(&self, target: &Path, force: bool) -> Result<Option<PathBuf>> {
        place(&self.source, target, force, |folder| {
            for file in &self.files {
                let path = folder.join(&file.path);
                if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
                std::fs::write(&path, &file.bytes).with_context(|| format!("Cannot write {}", path.display()))?;
                if file.runs { std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))?; }
            }
            Ok(())
        })
    }
}

/// Lines with their numbers, and whether they are in a code block.
fn with_fences(text: &str) -> Vec<(usize, &str, bool)> {
    let mut inside = false;
    text.lines().enumerate().map(|(at, line)| {
        let mark = line.trim_start().starts_with("```");
        if mark { inside = !inside; }
        (at + 1, line, inside || mark)
    }).collect()
}

/// `mycli --check-skill <folder>`. The model runs it in the sandbox, too.
pub fn run(folder: &Path, sources: &[PathBuf]) -> Result<()> {
    let mut skill = Skill::read(folder)?;
    for source in sources { skill.compare(&String::from_utf8_lossy(&std::fs::read(source).with_context(|| format!("Cannot read {}", source.display()))?)); }
    println!("{}", skill.findings_text());
    if skill.errors().next().is_some() { bail!("The skill has errors."); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(files: &[(&str, &str)]) -> (tempfile::TempDir, Skill) {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("triage");
        for (path, text) in files {
            std::fs::create_dir_all(folder.join(path).parent().unwrap()).unwrap();
            std::fs::write(folder.join(path), text).unwrap();
        }
        let skill = Skill::read(&folder).unwrap();
        (root, skill)
    }
    const HEAD: &str = "---\nname: triage\ndescription: Sorts logs.\n---\n\n";
    fn found(text: &str) -> String { skill(&[("SKILL.md", &format!("{HEAD}{text}\n"))]).1.findings_text() }

    #[test]
    fn a_good_skill_has_nothing_to_say() {
        let text = "1. Read `references/a.md`, then run `scripts/go.sh $0` against <host>.\n2. Scan 10.0.0.0/8 only when asked. Password: `<password>`, token=$TOKEN.\n3. Listen on 127.0.0.1:8000.";
        let (_root, skill) = skill(&[("SKILL.md", &format!("{HEAD}{text}\n")), ("references/a.md", "More\n"), ("scripts/go.sh", "#!/bin/sh\npassword=\"$1\"\necho \"$1\"\n")]);
        assert!(skill.findings.is_empty(), "{}", skill.findings_text());
    }

    #[test]
    fn what_belongs_to_one_job_is_found_and_secrets_are_not_repeated() {
        for (text, says) in [
            ("ssh root@10.129.4.17", "the address 10.129.4.17"), ("since 2026-12-30", "the date"), ("cd /home/alice/work", "/home/alice"),
            ("Submit HTB{s0me_r3al_fl4g}", "a flag"), ("Submit HTB{use_your_brain}", "a flag"), ("$db_pass = 'P@perTray_88';", "a password"), ("as in `P@perTray_88` here", "a password"),
            ("$6$rounds=5000$saltsalt$abcdefghijklmnopqrstuvwxyz0123456789", "a password hash"), ("cd /home/alice", "/home/alice"), ("the password is hunter2024", "a password"), ("Remember P@perTray_88 when logging in", "a password"), ("run --passwd P@perTray_88", "a password"), ("(P@perTray_88)", "a password"), ("password: Summer2026!", "a password"), ("curl http://bob:hunter22@x", "a login"),
            ("aad3b435b51404eeaad3b435b51404ee:31d6cfe0d16ae931b73c59d7e0c089c0", "a password hash"), ("export KEY=sk-abcdefghijklmnopqrstuvwx", "an access key"), ("Then TODO", "not finished"),
        ] { assert!(found(text).contains(says), "{text}: {}", found(text)); }
        let text = found("password: Summer2026!");
        assert!(text.contains("Sum…") && !text.contains("Summer2026"), "{text}");
        for fine in ["Submit HTB{...}", "password: <password>", "api_key = os.environ[\"KEY\"]", "Version 1.2.3.400", "token: your-token", "unpack to /tmp/out", "The password is asked for.", "PASS: verify all checks succeed", "Password: prompt the user", "Token: expired or revoked",
            "token = headers[\"Authorization\"]", "Address １.２.３.４ and 1.2.3.४", "Check LSP diagnostics", "LC_ALL=en_US.UTF-8", "PYTHONIOENCODING=utf-8", "Content-Type: text/html; charset=UTF-8", "mycli --model=RedSage-8B",
            "secret: aes256", "postgres://postgres:postgres@localhost:5432/app", "Mail Bob2@example.com", "Monitor certificate expiry", "Run `./scripts/test.sh` of the project", "Shows `P@***` only"] {
            assert!(found(fine).starts_with("triage: 1 file, 0 errors, 0 warnings"), "{fine}: {}", found(fine));
        }
    }

    #[test]
    fn what_cannot_work_is_an_error() {
        for (text, says) in [
            ("Read `references/none.md` first", "not there: references/none.md"), ("Load it with ToolSearch", "written for Claude Code"), ("Call `mcp__a__b`", "mcp__ prefix"), ("awk '{print $1}' x", "$(1)"),
        ] { let text = found(text); assert!(text.contains(says) && text.contains("1 error,"), "{text}"); }
        assert!(found("```sh\npython3 \"${CLAUDE_SKILL_DIR}/scripts/none.py\"\n```").contains("not there: scripts/none.py"));
        assert!(found("```sh\nsh scripts/example.sh\n```").contains("0 errors, 0 warnings"));
        assert!(found("Use BackgroundWait").contains("needs medium tools"));
        for (main, says) in [("No header", "no name"), ("---\nname: triage\n---\nx", "no description"), ("---\nname: ../x\ndescription: d\n---\nx", "cannot be a name"), ("---\nname: triage\ndescription: d\n---\n", "no text"), ("---\nopen", "not valid")] {
            let text = skill(&[("SKILL.md", main)]).1.findings_text();
            assert!(text.contains(says), "{main:?}: {text}");
        }
        assert!(skill(&[("SKILL.md", &format!("{HEAD}x")), ("references/lost.md", "x")]).1.findings_text().contains("never mentioned"));
        assert!(Skill::read(Path::new("/nonexistent")).is_err());
    }

    #[test]
    fn secrets_of_the_source_are_found_wherever_they_are() {
        let (_root, mut skill) = skill(&[("SKILL.md", &format!("{HEAD}Shorten it: `sunflower7` becomes `su***`.\nUse the share.\n"))]);
        assert!(skill.findings.is_empty(), "no pattern can know this one");
        skill.compare("secret: aes256, http://admin:password@x and password: flower7\nThe share is open. Token: expired");
        assert!(skill.findings.is_empty(), "words and parts of words: {}", skill.findings_text());
        let source = "Login bob, password: sunflower7";
        skill.compare(source);
        skill.compare(source);
        let text = skill.findings_text();
        assert!(text.contains("SKILL.md:6") && text.contains("from the work") && text.contains("1 error,") && !text.contains("sunflower7"), "{text}");
    }

    #[test]
    fn a_long_conversation_is_compared_quickly() {
        let source: String = (0..20_000).map(|n| format!("Ab{n:05}+CdEfGh\n")).collect();
        let (_root, mut skill) = skill(&[("SKILL.md", &format!("{HEAD}{}Use `Ab00077+CdEfGh`.\n", "Nothing to see in this line, however often it comes.\n".repeat(20_000)))]);
        let since = std::time::Instant::now();
        skill.findings.clear();
        skill.compare(&source);
        assert!(since.elapsed().as_secs() < 5 && skill.findings.len() == 1, "{:?}", since.elapsed());
    }

    #[test]
    fn what_mycli_could_not_load_is_not_usable() {
        assert!(skill(&[("SKILL.md", &format!("{HEAD}x"))]).1.usable);
        for main in ["---\nname: ../evil\ndescription: d\n---\nx", "---\nname: add\ndescription: d\n---\nx", "---\nname: triage\ndescription: d\n---\n", "---\nopen"] {
            assert!(!skill(&[("SKILL.md", main)]).1.usable, "{main:?}");
        }
        assert!(skill(&[("SKILL.md", "---\nname: triage\ndescription: d\nrequires-tier: medium or full\n---\nx")]).1.findings_text().contains("not \"medium or full\""));
    }

    #[test]
    fn what_was_checked_is_what_is_installed() {
        let (root, skill) = skill(&[("SKILL.md", &format!("{HEAD}Run `scripts/a.sh`.\n")), ("scripts/a.sh", "echo ok\n")]);
        let source = root.path().join("triage");
        std::fs::write(source.join("scripts/a.sh"), "echo changed after the check\n").unwrap();
        let target = root.path().join("skills/triage");
        assert!(skill.preview(&target).contains("echo ok"));
        assert_eq!(skill.install(&target, false).unwrap(), None);
        assert_eq!(std::fs::read_to_string(target.join("scripts/a.sh")).unwrap(), "echo ok\n");
        assert!(skill.install(&target, false).is_err() && skill.install(&target, true).unwrap().unwrap().is_dir());
        assert!(skill.install(&source, true).is_err());
        assert!(skill.preview(&target).is_empty(), "nothing is different");
    }
}
