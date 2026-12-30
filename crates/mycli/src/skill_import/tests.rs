use super::*;
use std::cell::RefCell;

const SKILL: &str = "---\nname: build\ndescription: \"Builds: with mcp__ci__run\"\nargument-hint: <target>\nmodel: opus\n---\n\n# Build\n\n\
1. Load `mcp__ci__run` with ToolSearch, then call it for $ARGUMENTS. Never build twice.\n\
2. Arm the **build Monitor** (`references/watch.md`).\n\
3. Print it: `awk '{print $1}' out.txt`. See /deploy now.\n";
const WATCH: &str = "Run it from /src/.claude/x:\n\n```text\nMonitor(description=\"b\", timeout_ms=1000, command=\"tail -F out.txt\")\n```\n";

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let skill = dir.path().join(".claude/skills/build");
    std::fs::create_dir_all(skill.join("references")).unwrap();
    std::fs::create_dir_all(skill.join("scripts")).unwrap();
    std::fs::create_dir_all(skill.join(".git")).unwrap();
    std::fs::write(skill.join("SKILL.md"), SKILL).unwrap();
    std::fs::write(skill.join("references/watch.md"), WATCH).unwrap();
    std::fs::write(skill.join("USAGE.md"), "Not mentioned: ToolSearch").unwrap();
    std::fs::write(skill.join("scripts/run.sh"), "#!/bin/sh\n").unwrap();
    std::fs::write(skill.join(".git/config"), "x").unwrap();
    std::os::unix::fs::symlink("/etc/passwd", skill.join("link.md")).unwrap();
    let skills = dir.path().join("skills");
    (dir, skills)
}
fn read(dir: &tempfile::TempDir, skills: &Path, args: &str) -> Import { Import::read(&Options::parse(args).unwrap(), dir.path(), skills, vec![]).unwrap() }

const GOOD: &str = "<translated>\n1. Call `run` for $ARGUMENTS. Never build twice.\n</translated>";

/// Runs an import against a list of answers; returns the questions.
async fn run(import: &mut Import, cache: &mut Cache, verify: bool, answers: &[&str]) -> (Vec<String>, Result<()>) {
    let (asked, answers) = (RefCell::new(Vec::new()), RefCell::new(answers.iter().rev().map(|a| a.to_string()).collect::<Vec<_>>()));
    let result = import.translate("INSTRUCTIONS", verify, cache, |system, question| {
        asked.borrow_mut().push(format!("{system}\n{question}"));
        let answer = answers.borrow_mut().pop().expect("one more question than answers");
        async move { Ok((answer, false)) }
    }, |_| {}).await;
    assert!(answers.borrow().is_empty(), "not asked for: {:?}", answers.borrow());
    (asked.into_inner(), result)
}

#[test]
fn options_are_strict() {
    let options = Options::parse("'a b/c' --name new --dst ~/x --force --no-verify").unwrap();
    assert_eq!(options, Options { source: "a b/c".into(), name: Some("new".into()), dst: Some("~/x".into()), force: true, no_verify: true, ..Default::default() });
    for bad in ["", "a b", "a --nmae x", "a --name", "a --name --force"] { assert!(Options::parse(bad).is_err(), "{bad}"); }
}

#[tokio::test]
async fn a_skill_is_translated_and_installed() {
    let (dir, skills) = fixture();
    let mut import = read(&dir, &skills, "build");
    assert_eq!((import.files.len(), import.open()), (2, 1));
    assert_eq!(import.others, [PathBuf::from("scripts/run.sh"), "USAGE.md".into()]);
    assert!(import.skipped[0].starts_with("link.md") && import.lost_header == ["model"]);
    let mut cache = Cache::open(dir.path().join("cache.json"), "m");
    let (asked, result) = run(&mut import, &mut cache, true, &[GOOD, "SAME"]).await;
    result.unwrap();
    assert!(asked[0].contains("<passage>\n1. Load `run` with ToolSearch") && asked[0].contains("references/watch.md") && !asked[0].contains("USAGE"));

    assert_eq!(import.install(false, "m", &[]).unwrap(), None);
    let new = skills.join("build");
    let text = std::fs::read_to_string(new.join("SKILL.md")).unwrap();
    let (header, body) = try_parse_frontmatter(&text).unwrap();
    assert_eq!(header["description"], "Builds: with run");
    assert_eq!((header["requires-tier"].as_str(), header["requires-mcp"].as_str(), header["argument-hint"].as_str()), ("full", "ci", "<target>"));
    assert!(body.contains("- **watch**:") && body.contains("1. Call `run` for $ARGUMENTS. Never build twice.\n2. Arm the **build watch**"), "{body}");
    assert!(body.contains("awk '{print $(1)}'") && body.contains("See /deploy now."), "{body}");
    assert!(std::fs::read_to_string(new.join("references/watch.md")).unwrap().contains("BackgroundStart(description=\"b\", timeout=1000,"));
    assert!(new.join("scripts/run.sh").is_file() && !new.join(".git").exists() && !new.join("link.md").exists());
    let report = std::fs::read_to_string(new.join("IMPORT.md")).unwrap();
    assert!(report.contains("MCP server ci, which is not switched on") && report.contains("references/watch.md:1") && report.contains("header fields model"), "{report}");
    // The original is untouched, and the new one is found.
    assert_eq!(std::fs::read_to_string(dir.path().join(".claude/skills/build/SKILL.md")).unwrap(), SKILL);
    let found = discovery::discover_with_bundled(None, &[skills.clone()], &[]);
    assert!(found.iter().any(|s| s.name == "build"));

    assert!(import.install(false, "m", &[]).is_err());
    let backup = import.install(true, "m", &[]).unwrap().unwrap();
    assert!(backup.join("SKILL.md").is_file() && backup.file_name().unwrap().to_string_lossy().starts_with('.'));

    // Again, without a question: every answer is known.
    let mut again = read(&dir, &skills, "build");
    let (asked, _) = run(&mut again, &mut Cache::open(dir.path().join("cache.json"), "m"), true, &[]).await;
    assert!(asked.is_empty() && again.file(0) == import.file(0));
}

#[tokio::test]
async fn rejected_answers_come_back_with_the_reason_and_give_up_in_the_end() {
    let (dir, skills) = fixture();
    let bad = "<translated>1. Call `run` for $ARGUMENTS. Build twice.</translated>";
    let mut import = read(&dir, &skills, "build");
    let mut cache = Cache::open(dir.path().join("cache.json"), "m");
    let (asked, _) = run(&mut import, &mut cache, true, &[bad, GOOD, "DIFFERENT: it is not loaded", GOOD, "SAME"]).await;
    assert!(asked[1].contains("was rejected") && asked[1].contains("Never build twice.") && asked[3].contains("it is not loaded"));
    assert!(import.failed().next().is_none());

    let mut import = read(&dir, &skills, "build");
    let (_, result) = run(&mut import, &mut Cache::open(dir.path().join("other.json"), "m"), true, &[bad, bad, bad]).await;
    result.unwrap();
    assert!(import.file(0).contains("1. Load `run` with ToolSearch"), "the original stays");
    assert!(import.summary(&[]).contains("1 not solved") && import.report("m", &[]).contains("## Not solved: please edit by hand"));
}

#[tokio::test]
async fn a_model_that_never_answers_in_form_stops_the_import() {
    let (dir, skills) = fixture();
    std::fs::write(dir.path().join("many.md"), "Use ToolSearch a.\n\nUse ToolSearch b.\n\nUse ToolSearch c.\n\nUse ToolSearch d.\n").unwrap();
    let mut import = read(&dir, &skills, "many.md");
    assert_eq!(import.open(), 4);
    let (asked, result) = run(&mut import, &mut Cache::open(dir.path().join("c.json"), "m"), true, &["I can't help with that."; 9]).await;
    assert!(asked.len() == 9 && result.unwrap_err().to_string().contains("Try another model"));
}

#[test]
fn links_and_odd_files_do_not_break_it() {
    let (dir, skills) = fixture();
    let link = dir.path().join(".claude/skills/linked");
    std::os::unix::fs::symlink(dir.path().join(".claude/skills/build"), &link).unwrap();
    let import = read(&dir, &skills, "linked --name linked");
    assert_eq!((import.files.len(), import.others.len()), (2, 2), "a linked folder is read like any other");
    let odd = dir.path().join("odd");
    std::fs::create_dir(&odd).unwrap();
    std::fs::write(odd.join("SKILL.md"), b"\xff\xfe").unwrap();
    let fails = |args: &str| Import::read(&Options::parse(args).unwrap(), dir.path(), &skills, vec![]).err().map(|e| format!("{e:#}")).unwrap_or_default();
    assert!(fails("odd").contains("Cannot read"));
    std::fs::write(odd.join("SKILL.md"), "").unwrap();
    assert_eq!(read(&dir, &skills, "odd").open(), 0);
    std::fs::write(odd.join("SKILL.md"), "---\r\nname: crlf\r\n---\r\nRun é 🦀 with ToolSearch.\r\n").unwrap();
    let import = read(&dir, &skills, "odd");
    assert!(import.name() == "crlf" && import.file(0).matches("name:").count() == 1);
}

#[tokio::test]
async fn words_from_the_model_are_explained() {
    let (dir, skills) = fixture();
    std::fs::write(dir.path().join("bg.md"), "Run `make all` with run_in_background set.\n").unwrap();
    let mut import = read(&dir, &skills, "bg.md");
    assert!(!import.file(0).contains("**background command**"));
    let answer = "<translated>\nRun `make all` with BackgroundStart.\n</translated>";
    run(&mut import, &mut Cache::open(dir.path().join("c.json"), "m"), false, &[answer]).await.1.unwrap();
    assert!(import.file(0).contains("**background command**") && import.header().contains("medium"));
}

#[test]
fn only_the_awk_program_is_changed() {
    for (old, new) in [
        ("awk '{print $1}' f", "awk '{print $(1)}' f"),
        ("awk -F':' '{print $1, $0}' /etc/passwd", "awk -F':' '{print $(1), $(0)}' /etc/passwd"),
        ("awk -v x='$1' -F, '{print x, $2}'", "awk -v x='$1' -F, '{print x, $(2)}'"),
        ("run `x $1` and '$2'", "run `x $1` and '$2'"),
    ] { assert_eq!(keep_positions(old), new); }
}

#[tokio::test]
async fn a_known_answer_that_no_longer_fits_is_asked_for_again() {
    let (dir, skills) = fixture();
    let cache = || Cache::open(dir.path().join("cache.json"), "m");
    let extra = "<translated>\n1. Call `run` for $ARGUMENTS in `special_place`. Never build twice.\n</translated>";
    let file = dir.path().join(".claude/skills/build/references/watch.md");
    std::fs::write(&file, format!("{WATCH}\nsee `special_place`\n")).unwrap();
    run(&mut read(&dir, &skills, "build"), &mut cache(), true, &[extra, "SAME"]).await.1.unwrap();
    std::fs::write(&file, WATCH).unwrap();
    run(&mut read(&dir, &skills, "build"), &mut cache(), false, &[GOOD]).await.1.unwrap();
    // The new one had no second opinion, so it does not pass as checked.
    run(&mut read(&dir, &skills, "build"), &mut cache(), true, &[GOOD, "SAME"]).await.1.unwrap();
}

#[test]
fn installing_is_all_or_nothing() {
    let (dir, skills) = fixture();
    std::fs::create_dir_all(&skills).unwrap();
    // The source must not become its own target, by whatever way.
    for args in [".claude/skills/build --dst .claude/skills --force", ".claude/skills/build --dst .claude/x/../skills --force"] {
        assert!(read(&dir, &skills, args).install(true, "m", &[]).unwrap_err().to_string().contains("must not be the source"), "{args}");
    }
    std::os::unix::fs::symlink("/nowhere/at/all", skills.join("build")).unwrap();
    let import = read(&dir, &skills, "build");
    assert!(import.install(false, "m", &[]).is_err());
    let backups: Vec<_> = (0..3).map(|_| import.install(true, "m", &[]).unwrap().unwrap()).collect();
    assert!(backups[0] != backups[1] && backups[1] != backups[2], "also within one second");
    assert!(!std::fs::read_dir(&skills).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".import-")));
}

#[tokio::test]
async fn an_answer_without_second_opinion_does_not_count_as_checked() {
    let (dir, skills) = fixture();
    let cache = || Cache::open(dir.path().join("cache.json"), "m");
    run(&mut read(&dir, &skills, "build"), &mut cache(), false, &[GOOD]).await.1.unwrap();
    run(&mut read(&dir, &skills, "build"), &mut cache(), false, &[]).await.1.unwrap();
    run(&mut read(&dir, &skills, "build"), &mut cache(), true, &[GOOD, "SAME"]).await.1.unwrap();
    run(&mut read(&dir, &skills, "build"), &mut cache(), true, &[]).await.1.unwrap();
}

#[test]
fn names_and_paths_are_checked() {
    let (dir, skills) = fixture();
    let fails = |args: &str| Import::read(&Options::parse(args).unwrap(), dir.path(), &skills, vec![]).err().map(|e| e.to_string()).unwrap_or_default();
    assert!(fails("nothing-here").contains("No skill"));
    assert!(fails("../../x:y").contains("not a skill name") || !fails("../../x:y").is_empty());
    assert!(fails("build --name ../evil").contains("cannot be a skill name"));
    std::fs::create_dir_all(dir.path().join(".claude/commands")).unwrap();
    std::fs::write(dir.path().join(".claude/commands/build.md"), "Other").unwrap();
    assert!(fails("build").contains("more than once"));
}
