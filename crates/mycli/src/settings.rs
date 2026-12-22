//! `/settings`: mycli's settings as a [`Menu`].
//!
//! Applying turns the changes into the slash commands that already exist, so
//! the menu cannot behave differently from them. Saving edits only the changed
//! keys of the global config and keeps its comments.

use crate::config::{self, Config};
use crate::menu::{Item, Menu, Outcome, Section, Value};
use crate::prompts::Prompts;
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item as TomlItem};

/// What `/settings` found out before opening.
pub struct Facts<'a> {
    pub config: &'a Config,
    pub model: &'a str,
    pub models: Vec<String>,
    /// `model` in the config files, which the active one may differ from.
    pub default_model: &'a str,
    pub prompts: &'a Prompts,
}

pub struct Changes {
    pub commands: Vec<String>,
    /// Set when the user chose to save: what to tell them.
    pub saved: Option<Result<String>>,
}

fn pairs<'a>(options: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<(String, String)> {
    options.into_iter().map(|(value, label)| (value.into(), label.into())).collect()
}

fn build(facts: &Facts) -> Menu {
    let Facts { config, model, models, prompts, default_model } = facts;
    let current = match config.provider.as_str() {
        "omlx" => format!("model {model}"),
        provider => match provider.strip_prefix("local:") { Some(name) => format!("local {name}"), None => format!("cloud {provider}") },
    };
    let mut choices = Vec::new();
    choices.extend(models.iter().map(|m| (format!("model {m}"), m.clone())));
    choices.extend(config.local.iter().map(|(name, p)| (format!("local {name}"), format!("{name} · profile, {}", p.model))));
    let mut clouds: Vec<&String> = config.cloud.keys().collect();
    clouds.sort();
    choices.extend(clouds.into_iter().map(|name| (format!("cloud {name}"), format!("{name} · cloud, {}", config.resolve_cloud(name).map(|c| c.model).unwrap_or_default()))));
    // Names come from servers and end up in commands.
    choices.retain(|(value, _)| !value.chars().any(char::is_control));
    if !choices.iter().any(|(value, _)| *value == current) { choices.insert(0, (current.clone(), model.to_string())); }

    let mut levels = vec![("default".to_string(), "default".to_string())];
    levels.extend(config.reasoning_choices(model).into_iter().filter(|l| l != "default").map(|l| (l.clone(), l)));
    let effort = config.reasoning_effort.as_deref().unwrap_or("default");

    let default = match (&config.default_profile, *default_model) {
        (Some(profile), _) => profile.clone(),
        (None, "") => "the first local model".into(),
        (None, model) => model.into(),
    };
    let model_items = vec![
        Item::new("model", "Model", "Local models, your [local] profiles and cloud providers. A switch also loads that model's own settings.", Value::choice(choices, &current)).resets(),
        Item::new("default", "Set as default", format!("Tick to start mycli with the model above from now on. Default now: {default}."), Value::Toggle(false)),
        Item::new("reasoning", "Reasoning", if levels.len() > 1 { "How hard the model thinks. Saved as this model's starting level." } else { "No levels are known for this model. /reasoning discover reads them from a local model." }, Value::choice(levels, effort)),
        Item::new("thinking", "Show thinking", "Print the model's reasoning. Off also turns thinking off where a local model supports it.", Value::Toggle(crate::render::thinking_visible())),
        Item::new("max_turns", "Max turns", "Steps the model may take for one prompt.", Value::Number { value: config.max_turns.into(), min: 1, max: 1000, step: 5 }),
        Item::new("max_tokens", "Max output", "Tokens per answer. More leaves less room for the conversation.", Value::Number { value: config.max_tokens.into(), min: 256, max: 1_000_000, step: 1024 }),
        Item::new("web_search", "Web search", "Offer the local server's web search to the model.", Value::Toggle(config.web_search)),
    ];
    let personas = prompts.names().into_iter().map(|name| {
        let label = match prompts.description(&name) { "" => name.clone(), about => format!("{name} · {about}") };
        (name, label)
    }).collect();
    let assistant = vec![
        Item::new("persona", "Persona", "The role in the system prompt. Edit the texts in system-prompts.toml. redteam and blueteam also adjust the sandbox.", Value::choice(personas, &config.persona)).resets(),
        Item::new("tools", "Tools", "simple: Read, Write, Bash · medium: + Edit, Glob, Grep, background commands · full: + WebFetch, skills, MCP", Value::choice(pairs([("simple", "simple"), ("medium", "medium"), ("full", "full")]), config::resolve_tool_tier(config))).resets(),
        Item::new("todos", "To-do list", "Let the model show its plan for longer work. Not used with simple tools.", Value::Toggle(config.todos)),
        Item::new("subagents", "Helper agents", "How many may work at once. The model gives them jobs like big searches and gets a short report. They ask for approval as usual. Not used with simple tools.", Value::choice(helper_choices(config.subagents), &config.subagents.to_string())),
        Item::new("predictions", "Word prediction", "Show the rest of the word you type in grey; Tab accepts it. Learned on this machine from your earlier prompts, nothing is sent.", Value::Toggle(config.predictions)),
        Item::new("suggestions", "Next prompt", "After an answer, suggest what you may ask next; Tab takes it. One more short request to the model. auto: local models only.", Value::choice(pairs([("auto", "auto"), ("on", "on"), ("off", "off")]), &config.suggestions)),
    ];
    let network = match config.sandbox.network { None => "auto", Some(true) => "on", Some(false) => "off" };
    let sandbox = vec![
        Item::new("sandbox", "Sandbox", "Limit commands and file tools to the project. /sandbox shows the exact paths.", Value::Toggle(cersei_tools::sandbox::active().is_some())),
        Item::new("network", "Network", "auto: on, except for the blueteam persona.", Value::choice(pairs([("auto", "auto"), ("on", "on"), ("off", "off")]), network)),
        Item::new("allow", "Allow directory", "Also let the model write here, for example ~/htb.", Value::Text(String::new())),
        Item::new("allowed", "Always allowed", "From [sandbox] write in config.toml. Remove entries there.", Value::Info(if config.sandbox.write.is_empty() { "none".into() } else { config.sandbox.write.join(", ") })),
    ];
    let running = crate::audit::running();
    let audit = vec![
        Item::new("audit", "Record", "Record what leaves the local lab, for this long. /audit shows the report.", if running {
            Value::choice(pairs([("on", "recording"), ("off", "stop")]), "on")
        } else {
            Value::choice(pairs([("off", "off"), ("10m", "10m"), ("30m", "30m"), ("2h", "2h"), ("0", "no limit")]), "off")
        }),
        Item::new("audit_start", "In every session", "Saved only: takes effect the next time mycli starts.", Value::Toggle(config.audit.on_start)),
    ];
    let links = vec![
        Item::new("links", "Clickable paths", "Saved only: takes effect the next time mycli starts. Needs mycli --setup-links once.", Value::Toggle(config.open.links)),
        Item::new("links_file", "Files open in", "Change under [open] in config.toml.", Value::Info(config.open.file.join(" "))),
        Item::new("links_dir", "Directories in", "Change under [open] in config.toml.", Value::Info(config.open.dir.join(" "))),
    ];
    let mut sections: Vec<Section> = [("Model", model_items), ("Assistant", assistant), ("Sandbox", sandbox), ("Audit", audit), ("Links", links)]
        .into_iter().map(|(title, items)| Section { title: title.into(), items }).collect();
    let servers: Vec<Item> = config.mcp_entries().into_iter().filter(|e| !e.name.chars().any(|c| c.is_control() || c.is_whitespace())).map(|e| {
        // Arguments and URLs can carry tokens; the program or host is enough.
        let what = match &e.url {
            Some(url) => reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_else(|| "HTTP server".into()),
            None => e.command.clone(),
        };
        Item::new(format!("mcp:{}", e.name), e.name.clone(), format!("{what}. Loaded with full tools only."), Value::Toggle(e.enabled))
    }).collect();
    if !servers.is_empty() { sections.push(Section { title: "MCP".into(), items: servers }); }
    let key = |set: bool| Value::Info(if set { "set" } else { "not set" }.into());
    let mut keys = vec![Item::new("key", "Local server", "Keys are never shown or edited here. Change them in config.toml.", key(!config.api_key.is_empty() || !config.is_local()))];
    let mut names: Vec<_> = config.cloud.iter().collect();
    names.sort_by_key(|(name, _)| name.as_str());
    keys.extend(names.into_iter().map(|(name, _)| Item::new(format!("key:{name}"), name.clone(), "Keys are never shown or edited here. Change them in config.toml.", key(config.resolve_cloud(name).is_some_and(|c| !c.api_key.is_empty())))));
    sections.push(Section { title: "API keys".into(), items: keys });
    Menu::new(sections)
}

/// A value from config.toml that is not among the usual ones stays selectable.
fn helper_choices(current: u32) -> Vec<(String, String)> {
    let mut counts = vec![0, 1, 2, 3, 4, 6, 8];
    if !counts.contains(&current) { counts.push(current); counts.sort(); }
    counts.into_iter().map(|n| (n.to_string(), if n == 0 { "off".into() } else { n.to_string() })).collect()
}

fn commands(menu: &Menu, saving: bool, config: &Config) -> Vec<String> {
    let switching = menu.item("model").is_some_and(Item::changed);
    // In menu order, which puts the model first: a switch resets the others.
    menu.changed().filter_map(|item| {
        let value = item.value.text();
        Some(match item.id.as_str() {
            "model" => format!("/{value}"),
            // The levels offered belong to the model that was left.
            "reasoning" if switching => return None,
            "reasoning" if saving && config.is_local() => format!("/reasoning preset {value}"),
            "reasoning" => format!("/reasoning {value}"),
            "thinking" => format!("/thinking {value}"),
            "persona" => format!("/persona {value}"),
            "tools" => format!("/tools {value}"),
            "sandbox" => format!("/sandbox {value}"),
            "allow" => format!("/sandbox allow {value}"),
            "audit" if value == "off" => "/audit off".into(),
            "audit" => format!("/audit on {value}"),
            id @ ("max_turns" | "max_tokens" | "web_search" | "todos" | "subagents" | "predictions" | "suggestions" | "network") => format!("/set {id} {value}"),
            id if id.starts_with("mcp:") => format!("/set {id} {value}"),
            _ => return None,
        })
    }).collect()
}

/// Open the menu. `None` when it was cancelled or nothing changed.
pub fn open(facts: Facts) -> Result<Option<Changes>> {
    ensure!(crate::keys::stdin_is_tty(), "/settings needs a terminal");
    let mut menu = build(&facts);
    let outcome = crate::menu::run(&mut menu)?;
    if outcome == Outcome::Cancel || menu.changed().next().is_none() { return Ok(None); }
    let saving = outcome == Outcome::Save;
    // Ticking the default means saving it, whichever button follows.
    let set_default = menu.item("default").is_some_and(Item::changed);
    let saved = (saving || set_default).then(|| save(&menu, facts.config, &config::global_config_path(), !saving));
    let mut commands = commands(&menu, saving, facts.config);
    if !saving {
        for item in menu.changed().filter(|i| matches!(i.id.as_str(), "audit_start" | "links")) {
            commands.push(format!("/set {} {}", item.id, item.value.text()));
        }
    }
    Ok(Some(Changes { commands, saved }))
}

/// `/set <name> <value>`: settings without a command of their own. The caller
/// rebuilds the agent and keeps the conversation.
pub fn set(config: &mut Config, args: &str) -> Result<()> {
    let (name, value) = args.split_once(char::is_whitespace).map(|(n, v)| (n, v.trim())).unwrap_or((args, ""));
    let switch = || match value { "on" | "true" => Ok(true), "off" | "false" => Ok(false), _ => Err(anyhow!("/set {name}: use on or off")) };
    let number = |min: u32, max: u32| value.parse::<u32>().ok().filter(|n| (min..=max).contains(n)).ok_or_else(|| anyhow!("/set {name}: use a number from {min} to {max}"));
    match name {
        "max_turns" => config.max_turns = number(1, 1000)?,
        "max_tokens" => config.max_tokens = number(256, 1_000_000)?,
        "web_search" => config.web_search = switch()?,
        "todos" => config.todos = switch()?,
        "subagents" => config.subagents = if value == "off" { 0 } else { number(0, 8)? },
        "predictions" => config.predictions = switch()?,
        "suggestions" => config.suggestions = match value { "auto" | "on" | "off" => value.into(), _ => bail!("/set suggestions: use auto, on or off") },
        "network" => config.sandbox.network = if value == "auto" { None } else { Some(switch()?) },
        "audit_start" | "links" => bail!("{} is read when mycli starts. Choose \"Apply and save\" in /settings to change it.", if name == "links" { "Clickable paths" } else { "Recording in every session" }),
        _ => {
            let Some(server) = name.strip_prefix("mcp:") else {
                bail!("Usage: /set max_turns|max_tokens <number> · /set web_search|todos|predictions on|off · /set subagents off|1-8 · /set network|suggestions auto|on|off · /set mcp:<server> on|off");
            };
            let on = switch()?;
            match config.mcp_servers.get_mut(server) {
                Some(entry) => entry.enabled = on,
                None => match config.mcp.iter_mut().find(|e| e.name == server) { Some(entry) => entry.enabled = on, None => bail!("No MCP server named '{server}'") },
            }
        }
    }
    Ok(())
}

// ─── Saving ─────────────────────────────────────────────────────────────────

/// Replace or add one key, keeping the comments around it.
fn put(document: &mut DocumentMut, path: &[&str], value: impl Into<toml_edit::Value>) -> Result<()> {
    let (key, tables) = path.split_last().context("empty key")?;
    let mut table: &mut dyn toml_edit::TableLike = document.as_table_mut();
    for name in tables {
        table = table.entry(name).or_insert_with(toml_edit::table).as_table_like_mut()
            .with_context(|| format!("{name} is not a table"))?;
    }
    let mut value = value.into();
    // In place: inserting would drop the comment lines above the key.
    match table.get_mut(key).and_then(TomlItem::as_value_mut) {
        Some(old) => { *value.decor_mut() = old.decor().clone(); *old = value; }
        None => { table.insert(key, TomlItem::Value(value)); }
    }
    Ok(())
}

fn edit(document: &mut DocumentMut, menu: &Menu, config: &Config, only_default: bool) -> Result<Vec<String>> {
    let mut skipped = Vec::new();
    // A profile's own setting outranks the general one, so change it there.
    let profile: Option<[&str; 2]> = config.provider.strip_prefix("local:").map(|n| ["local", n])
        .or_else(|| (config.provider != "omlx").then_some(["cloud", &config.provider]));
    let switching = menu.item("model").is_some_and(Item::changed);
    for item in menu.changed().filter(|item| !only_default || item.id == "default") {
        let text = item.value.text();
        let on = item.value == Value::Toggle(true);
        let (key, value): (&str, toml_edit::Value) = match item.id.as_str() {
            "model" => {
                if !menu.item("default").is_some_and(Item::changed) { skipped.push("the model, it is for this session. Tick \"Set as default\" to start with it".into()); }
                continue;
            }
            "default" => {
                let choice = menu.item("model").map(|i| i.value.text()).unwrap_or_default();
                match choice.split_once(' ') {
                    Some(("model", model)) => { put(document, &["model"], model)?; document.remove("default_profile"); }
                    Some(("cloud", name)) if config.resolve_cloud(name).is_none_or(|c| c.api_key.is_empty()) => skipped.push(format!("the default: {name} has no API key, so mycli could not start with it")),
                    Some((kind, name)) => put(document, &["default_profile"], format!("{kind}.{name}"))?,
                    None => {}
                }
                continue;
            }
            "reasoning" => {
                // For local models the command saves a preset per model.
                if !switching && !config.is_local() {
                    if document.get("cloud").and_then(|c| c.get(&config.provider)).is_some() { put(document, &["cloud", &config.provider, "reasoning_effort"], text)?; }
                    else { skipped.push(format!("reasoning: there is no [cloud.{}] table", config.provider)); }
                }
                continue;
            }
            "sandbox" => { put(document, &["sandbox", "enabled"], on)?; continue; }
            "network" => {
                if text == "auto" { if let Some(table) = document.get_mut("sandbox").and_then(TomlItem::as_table_like_mut) { table.remove("network"); } }
                else { put(document, &["sandbox", "network"], text == "on")?; }
                continue;
            }
            "allow" => {
                let path = crate::sandbox::directory(&text, &config.working_dir)?;
                if document.get("sandbox").and_then(|s| s.get("write")).is_none() { put(document, &["sandbox", "write"], toml_edit::Array::new())?; }
                let list = document["sandbox"]["write"].as_array_mut().context("[sandbox] write is not a list")?;
                let path = crate::ui::short_path(&path.to_string_lossy());
                if !list.iter().any(|v| v.as_str() == Some(&path)) { list.push(path); }
                continue;
            }
            "audit" => continue, // a recording belongs to the session
            "audit_start" => { put(document, &["audit", "on_start"], on)?; continue; }
            "links" => { put(document, &["open", "links"], on)?; continue; }
            id if id.starts_with("mcp:") => {
                let name = &id[4..];
                if document.get("mcp_servers").and_then(|m| m.get(name)).is_some() { put(document, &["mcp_servers", name, "enabled"], on)?; }
                else { skipped.push(format!("{name}: it is not a [mcp_servers] table in this file")); }
                continue;
            }
            "thinking" => ("show_thinking", on.into()),
            "persona" => ("persona", text.into()),
            "tools" => ("tool_tier", text.into()),
            "max_turns" => ("max_turns", text.parse::<i64>()?.into()),
            "max_tokens" => ("max_tokens", text.parse::<i64>()?.into()),
            "web_search" => ("web_search", on.into()),
            "todos" => ("todos", on.into()),
            "subagents" => ("subagents", text.parse::<i64>()?.into()),
            "predictions" => ("predictions", on.into()),
            "suggestions" => ("suggestions", text.into()),
            _ => continue,
        };
        match profile {
            Some([kind, name]) if !switching && document.get(kind).and_then(|k| k.get(name)).and_then(|p| p.get(key)).is_some() => put(document, &[kind, name, key], value)?,
            _ => put(document, &[key], value)?,
        }
    }
    Ok(skipped)
}

/// Write the changed settings to `path`, keeping the previous file beside it.
fn save(menu: &Menu, config: &Config, path: &Path, only_default: bool) -> Result<String> {
    // Replace the file a link points to, not the link.
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let old = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).with_context(|| path.display().to_string()),
    };
    let mut document: DocumentMut = old.as_deref().unwrap_or("").parse().map_err(|_| anyhow!("{} is not valid TOML; nothing was saved", path.display()))?;
    let skipped = edit(&mut document, menu, config, only_default)?;
    let text = document.to_string();
    let mut message = String::new();
    if old.as_deref() != Some(&text) {
        toml::from_str::<Config>(&text).map_err(|_| anyhow!("the new config would not load; nothing was saved"))?;
        let directory = path.parent().context("config has no directory")?;
        std::fs::create_dir_all(directory)?;
        message = format!("Saved to {}", path.display());
        if old.is_some() {
            let backup: PathBuf = directory.join("config.toml.bak");
            // Copies permissions too: the file holds keys.
            std::fs::copy(&path, &backup)?;
            message.push_str(&format!(" (previous version: {})", backup.display()));
        }
        let mode = std::fs::metadata(&path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o600);
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(text.as_bytes())?;
        file.as_file().set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.persist(&path)?;
    }
    for reason in skipped { message.push_str(&format!("{}Not saved: {reason}", if message.is_empty() { "" } else { "\n  " })); }
    // A project config or the environment can still win over what was saved.
    let next = config::load_for_dir(&config.working_dir);
    for (id, effective) in [("persona", next.persona.clone()), ("max_turns", next.max_turns.to_string()), ("max_tokens", next.max_tokens.to_string()), ("tools", next.tool_tier.clone())] {
        if config.provider == "omlx" && menu.item(id).is_some_and(|i| i.changed() && i.value.text() != effective) && path == config::global_config_path().canonicalize().unwrap_or_default() {
            message.push_str(&format!("\n  Note: this project's config or a MYCLI_ variable sets {id} to {effective}."));
        }
    }
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu::tests::{click, screen};

    const FILE: &str = r#"# my notes
model = "alpha"   # the fast one
# max_turns = 30  # commented default
api_key = "SECRET-LOCAL"

[cloud.kimi]
api_key = "SECRET-KIMI"   # keep me

[local.big]
model = "big-model"
persona = "code"

[mcp_servers.vault]
command = "vault"
args = ["--token", "SECRET-ARG"]
"#;

    fn prompts() -> Prompts { Prompts::startup() }
    fn menu(config: &Config) -> Menu {
        build(&Facts { config, model: "alpha", models: vec!["alpha".into(), "beta".into(), "bad\nname".into()], default_model: "alpha", prompts: &prompts() })
    }
    fn config() -> Config { let mut c: Config = toml::from_str(FILE).unwrap(); c.working_dir = "/".into(); c }

    #[test]
    fn changes_become_commands_with_the_model_first() {
        let config = config();
        let mut m = menu(&config);
        click(&mut m, "Assistant");
        click(&mut m, "○ full");
        click(&mut m, "Sandbox");
        click(&mut m, "○ on");
        click(&mut m, "Model");
        click(&mut m, "alpha ▾");
        click(&mut m, " beta ");
        click(&mut m, " + ");
        let list = commands(&m, false, &config);
        assert_eq!(list, ["/model beta", "/set max_turns 35", "/tools full", "/set network on"]);
    }

    #[test]
    fn keys_are_never_on_screen() {
        let config = config();
        let mut m = menu(&config);
        click(&mut m, "API keys");
        let text = screen(&mut m, 110, 30).join("\n");
        assert!(text.contains("kimi") && text.contains("set") && !text.contains("SECRET"));
        click(&mut m, "MCP");
        let text = screen(&mut m, 110, 30).join("\n");
        assert!(text.contains("vault") && !text.contains("SECRET"), "{text}");
    }

    #[test]
    fn saving_changes_only_what_was_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, FILE).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let config = config();
        let mut m = menu(&config);
        click(&mut m, "alpha ▾");
        click(&mut m, " beta ");
        click(&mut m, "○ off");
        click(&mut m, " + ");
        click(&mut m, "Sandbox");
        click(&mut m, "○ on");
        click(&mut m, "MCP");
        click(&mut m, "● on");
        let message = save(&m, &config, &path, false).unwrap();
        assert!(message.contains("config.toml.bak"), "{message}");
        let text = std::fs::read_to_string(&path).unwrap();
        let expected = FILE.replace("\"alpha\"", "\"beta\"").replace("api_key = \"SECRET-LOCAL\"\n", "api_key = \"SECRET-LOCAL\"\nmax_turns = 35\n")
            .replace("\"SECRET-ARG\"]\n", "\"SECRET-ARG\"]\nenabled = false\n") + "\n[sandbox]\nnetwork = true\n";
        assert_eq!(text, expected);
        assert_eq!(std::fs::read_to_string(dir.path().join("config.toml.bak")).unwrap(), FILE);
        for name in ["config.toml", "config.toml.bak"] {
            assert_eq!(std::fs::metadata(dir.path().join(name)).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn a_profile_setting_is_saved_in_the_profile() {
        let mut config = config();
        config.provider = "local:big".into();
        let mut m = menu(&config);
        click(&mut m, " + ");
        click(&mut m, "Assistant");
        click(&mut m, " ▾");
        click(&mut m, " redteam");
        let mut document: DocumentMut = FILE.parse().unwrap();
        assert!(edit(&mut document, &m, &config, false).unwrap().is_empty());
        assert_eq!(document["local"]["big"]["persona"].as_str(), Some("redteam"));
        assert!(document.get("persona").is_none());
        // The profile does not set this one, so the general setting applies.
        assert_eq!(document["max_turns"].as_integer(), Some(35));
    }

    #[test]
    fn the_default_changes_only_when_ticked() {
        let config = config();
        let edited = |choice: &str, tick: bool, only: bool| {
            let mut m = menu(&config);
            click(&mut m, "alpha ▾");
            click(&mut m, choice);
            if tick { click(&mut m, "○ off"); }
            click(&mut m, " + ");
            let mut document: DocumentMut = format!("default_profile = \"local.old\"\n{FILE}").parse().unwrap();
            let skipped = edit(&mut document, &m, &config, only).unwrap();
            (document["model"].as_str().unwrap().to_string(), document.get("default_profile").and_then(|v| v.as_str()).map(String::from), document.get("max_turns").is_some(), skipped.len())
        };
        let old = Some("local.old".to_string());
        assert_eq!(edited(" beta ", false, false), ("alpha".into(), old, true, 1));
        assert_eq!(edited(" beta ", true, false), ("beta".into(), None, true, 0));
        // "Apply to this session" writes the default and nothing else.
        assert_eq!(edited("big · profile", true, true), ("alpha".into(), Some("local.big".into()), false, 0));
        assert_eq!(edited("kimi · cloud", true, true), ("alpha".into(), Some("cloud.kimi".into()), false, 0));
    }

    #[test]
    fn a_broken_file_is_left_alone_and_a_missing_one_created() {
        let dir = tempfile::tempdir().unwrap();
        let config = config();
        let mut m = menu(&config);
        click(&mut m, " + ");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "model = [").unwrap();
        assert!(save(&m, &config, &path, false).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "model = [");
        let path = dir.path().join("new/config.toml");
        save(&m, &config, &path, false).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "max_turns = 35\n");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn set_validates() {
        let mut c = config();
        for good in ["max_turns 50", "web_search off", "todos off", "predictions off", "suggestions off", "subagents 4", "subagents off", "network off", "network auto", "mcp:vault off"] { set(&mut c, good).unwrap(); }
        assert!(c.max_turns == 50 && !c.web_search && !c.todos && !c.predictions && c.suggestions == "off" && c.subagents == 0 && c.sandbox.network.is_none() && !c.mcp_servers["vault"].enabled);
        for bad in ["", "max_turns", "max_turns 0", "web_search maybe", "suggestions maybe", "subagents 9", "subagents many", "mcp:none on", "api_key x"] { assert!(set(&mut c, bad).is_err(), "{bad}"); }
    }
}
