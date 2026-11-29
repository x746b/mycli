//! `~/.config/mycli/reasoning.toml`: discovered reasoning levels per local
//! model plus the user's preferred level (`preset`).
//!
//! Hand-editable. An entry is rediscovered when its template's SHA-256
//! changes; the preset survives rediscovery unless the new levels drop it.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::reasoning_discovery::{self as discovery, Discovered, Status};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    #[serde(default)]
    pub levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_default: Option<String>,
    /// alias -> canonical level with the same rendered prompt.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub thinking_switch: bool,
    /// Set by the user; applied when the model is selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default)]
    pub template_sha256: String,
    #[serde(default)]
    pub discovered: String,
    #[serde(default)]
    pub status: String,
}

impl Entry {
    pub fn status(&self) -> Status {
        Status::from_label(&self.status)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheFile {
    #[serde(default)]
    pub models: BTreeMap<String, Entry>,
}

impl CacheFile {
    pub fn load(path: &Path) -> anyhow::Result<CacheFile> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(toml::from_str(&text)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(CacheFile::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Temp file + rename, so a crash never leaves half a file.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let dir = path.parent().ok_or_else(|| anyhow::anyhow!("no parent for {}", path.display()))?;
        std::fs::create_dir_all(dir)?;
        let header = "# mycli reasoning levels discovered from local chat templates.\n\
                      # Edit `preset` to choose a model's starting level; other fields are rewritten\n\
                      # when the template changes. See `/reasoning discover`.\n\n";
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        use std::io::Write;
        temp.write_all(header.as_bytes())?;
        temp.write_all(toml::to_string(self)?.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(())
    }

    /// Store a discovery result, keeping the preset where it is still valid.
    /// Returns notices for the user.
    pub fn record(&mut self, model: &str, found: &Discovered, today: &str) -> Vec<String> {
        let mut notices = Vec::new();
        let previous = self.models.get(model).cloned().unwrap_or_default();
        let mut preset = previous.preset;
        if let Some(p) = &preset {
            if !found.levels.is_empty() && !found.levels.contains(p) {
                notices.push(format!(
                    "reasoning preset '{p}' for {model} dropped: the template now offers {}",
                    found.levels.join(", ")
                ));
                preset = None;
            }
        }
        self.models.insert(model.to_string(), Entry {
            levels: found.levels.clone(),
            template_default: found.template_default.clone(),
            aliases: found.aliases.iter().cloned().collect(),
            thinking_switch: found.thinking_switch,
            preset,
            template_sha256: found.template_sha256.clone(),
            discovered: today.to_string(),
            status: found.status.label(),
        });
        notices
    }

    pub fn levels(&self, model: &str) -> Option<Vec<String>> {
        self.models.get(model).map(|e| e.levels.clone()).filter(|l| !l.is_empty())
    }
}

// ─── Process-wide state ─────────────────────────────────────────────────────
//
// Nothing is loaded until `init` runs, so unit tests elsewhere never read the
// user's file.

struct State {
    path: PathBuf,
    file: CacheFile,
    /// The file on disk did not parse: never overwrite the user's edits.
    read_only: bool,
    notices: Vec<String>,
    /// Latest result per model, including ones not worth storing (not found).
    last: HashMap<String, Discovered>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

pub fn path() -> PathBuf {
    crate::config::global_config_dir().join("reasoning.toml")
}

pub fn init() {
    init_at(path());
}

pub fn init_at(path: PathBuf) {
    let (file, read_only, notices) = match CacheFile::load(&path) {
        Ok(file) => (file, false, Vec::new()),
        Err(e) => (CacheFile::default(), true,
                   vec![format!("{} is not valid TOML ({e}); discovered levels are not saved until it is fixed", path.display())]),
    };
    *STATE.lock() = Some(State { path, file, read_only, notices, last: HashMap::new() });
}

pub fn levels(model: &str) -> Option<Vec<String>> {
    STATE.lock().as_ref()?.file.levels(model)
}

pub fn entry(model: &str) -> Option<Entry> {
    STATE.lock().as_ref()?.file.models.get(model).cloned()
}

pub fn preset(model: &str) -> Option<String> {
    entry(model)?.preset
}

/// Error from the latest failed attempt for `model`, if any.
pub fn last_problem(model: &str) -> Option<Status> {
    let guard = STATE.lock();
    let status = guard.as_ref()?.last.get(model)?.status.clone();
    matches!(status, Status::NotFound(_) | Status::Unrenderable(_)).then_some(status)
}

pub fn take_notices() -> Vec<String> {
    STATE.lock().as_mut().map(|s| std::mem::take(&mut s.notices)).unwrap_or_default()
}

/// Write one entry, merged into the file as it is on disk now so another
/// mycli process's presets survive.
fn persist(state: &mut State, model: &str) {
    if state.read_only {
        return;
    }
    let mut on_disk = CacheFile::load(&state.path).unwrap_or_default();
    match state.file.models.get(model) {
        Some(entry) => { on_disk.models.insert(model.to_string(), entry.clone()); }
        None => { on_disk.models.remove(model); }
    }
    if let Err(e) = on_disk.save(&state.path) {
        state.notices.push(format!("could not write {}: {e:#}", state.path.display()));
        return;
    }
    state.file = on_disk;
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// Where oMLX keeps the model and how to reach it.
#[derive(Clone, Copy)]
pub struct Server<'a> {
    pub base_url: &'a str,
    pub api_key: &'a str,
    /// `omlx_ssh`: read templates over ssh when the folder is not local.
    pub ssh: Option<&'a str>,
}

/// Read the template for `model`.
fn template_for(server: Server, model: &str, dir: Option<PathBuf>) -> Result<discovery::ChatTemplate, String> {
    let dir = dir.or_else(|| discovery::locate(server.base_url, server.api_key, model))
        .ok_or_else(|| "model folder not found (admin API and ~/.omlx/settings.json)".to_string())?;
    discovery::load_templates(&[dir], server.ssh).pop().unwrap_or_else(|| Err("not loaded".into()))
}

fn store(model: &str, found: Discovered) -> Discovered {
    let mut guard = STATE.lock();
    let Some(state) = guard.as_mut() else { return found };
    if !matches!(found.status, Status::NotFound(_)) {
        let notices = state.file.record(model, &found, &today());
        state.notices.extend(notices);
        persist(state, model);
    }
    state.last.insert(model.to_string(), found.clone());
    found
}

/// Discover `model` unless its cached entry matches the current template.
/// Blocking (HTTP + file reads): call off the async runtime.
pub fn ensure(server: Server, model: &str) {
    if STATE.lock().is_none() || model.is_empty() || model == "auto" {
        return;
    }
    match template_for(server, model, None) {
        Ok(template) => {
            let sha = template.sha256();
            if entry(model).is_some_and(|e| e.template_sha256 == sha) {
                return;
            }
            store(model, discovery::discover(&template));
        }
        Err(e) => { store(model, Discovered::not_found(e)); }
    }
}

/// Discover again regardless of the cache. Blocking.
pub fn discover(server: Server, model: &str) -> Discovered {
    let found = match template_for(server, model, None) {
        Ok(template) => discovery::discover(&template),
        Err(e) => Discovered::not_found(e),
    };
    store(model, found)
}

#[cfg(test)]
fn discover_in(model: &str, dir: PathBuf) -> Discovered {
    let found = match discovery::load_template(&dir) {
        Ok(template) => discovery::discover(&template),
        Err(e) => Discovered::not_found(e),
    };
    store(model, found)
}

/// Discover every model oMLX lists. Blocking.
pub fn discover_all(server: Server) -> anyhow::Result<Vec<(String, Discovered)>> {
    let models = discovery::locate_all(server.base_url, server.api_key).ok_or_else(|| anyhow::anyhow!(
        "could not list models from {}/admin/api/models", server.base_url.trim_end_matches('/').trim_end_matches("/v1")
    ))?;
    // One batch, so remote folders cost a single ssh connection.
    let dirs: Vec<PathBuf> = models.iter().map(|(_, dir)| dir.clone()).collect();
    let templates = discovery::load_templates(&dirs, server.ssh);
    Ok(models.into_iter().zip(templates).map(|((id, _), template)| {
        let found = match template {
            Ok(template) => discovery::discover(&template),
            Err(e) => Discovered::not_found(e),
        };
        (id.clone(), store(&id, found))
    }).collect())
}

/// Store or (with `None`) remove the preset for `model`.
pub fn set_preset(model: &str, level: Option<&str>) -> anyhow::Result<()> {
    let mut guard = STATE.lock();
    let state = guard.as_mut().ok_or_else(|| anyhow::anyhow!("reasoning cache not initialised"))?;
    anyhow::ensure!(!state.read_only, "{} is not valid TOML; fix or remove it first", state.path.display());
    let entry = state.file.models.entry(model.to_string()).or_default();
    entry.preset = level.map(str::to_string);
    persist(state, model);
    match state.notices.last() {
        Some(n) if n.starts_with("could not write") => Err(anyhow::anyhow!(state.notices.pop().unwrap_or_default())),
        _ => Ok(()),
    }
}

/// One-line summary of a discovery result, e.g. for `/reasoning discover`.
pub fn describe_levels(levels: &[String], aliases: &[(String, String)], default: Option<&str>) -> String {
    if levels.is_empty() {
        return "-".into();
    }
    levels.iter().map(|level| {
        let mut text = level.clone();
        if let Some((_, canonical)) = aliases.iter().find(|(a, _)| a == level) {
            text.push_str(&format!("(={canonical})"));
        }
        if default == Some(level.as_str()) {
            text.push('*');
        }
        text
    }).collect::<Vec<_>>().join(" ")
}

/// Table for `/reasoning discover all` and `--discover-reasoning`.
pub fn table(rows: &[(String, Discovered)]) -> String {
    let presets: HashMap<String, String> = rows.iter()
        .filter_map(|(id, _)| preset(id).map(|p| (id.clone(), p)))
        .collect();
    let width = rows.iter().map(|(id, _)| id.chars().count()).max().unwrap_or(5).clamp(5, 60);
    let mut out = format!("{:width$}  {:<48}  {:<8}  {:<8}  STATUS\n", "MODEL", "LEVELS (* = template default)", "DEFAULT", "PRESET");
    for (id, found) in rows {
        let name: String = if id.chars().count() > width {
            id.chars().take(width - 1).chain(['…']).collect()
        } else {
            id.clone()
        };
        let mut status = found.status.label();
        if found.status == Status::Ok && found.thinking_switch {
            status.push_str(", thinking switch");
        }
        out.push_str(&format!(
            "{name:width$}  {:<48}  {:<8}  {:<8}  {status}\n",
            describe_levels(&found.levels, &found.aliases, found.template_default.as_deref()),
            found.template_default.as_deref().unwrap_or("-"),
            presets.get(id).map(String::as_str).unwrap_or("-"),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(levels: &[&str], sha: &str) -> Discovered {
        Discovered {
            levels: levels.iter().map(|s| s.to_string()).collect(),
            template_default: Some("high".into()),
            aliases: vec![("max".into(), "xhigh".into())],
            thinking_switch: false,
            template_sha256: sha.into(),
            status: Status::Ok,
        }
    }

    #[test]
    fn preset_survives_rediscovery_unless_the_level_disappears() {
        let mut file = CacheFile::default();
        assert!(file.record("m", &found(&["low", "high", "xhigh", "max"], "a"), "2026-11-29").is_empty());
        file.models.get_mut("m").unwrap().preset = Some("low".into());
        assert!(file.record("m", &found(&["low", "high"], "b"), "2026-11-30").is_empty());
        assert_eq!(file.models["m"].preset.as_deref(), Some("low"));
        assert_eq!(file.models["m"].template_sha256, "b");
        let notices = file.record("m", &found(&["high"], "c"), "2026-12-01");
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("'low'"));
        assert_eq!(file.models["m"].preset, None);
        // A template without levels keeps a preset that a profile may supply.
        file.models.get_mut("m").unwrap().preset = Some("fast".into());
        let mut none = found(&[], "d");
        none.status = Status::NoControl;
        assert!(file.record("m", &none, "2026-12-02").is_empty());
        assert_eq!(file.models["m"].preset.as_deref(), Some("fast"));
        assert_eq!(file.levels("m"), None);
    }

    #[test]
    fn file_round_trips_and_is_hand_editable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/reasoning.toml");
        let mut file = CacheFile::default();
        file.record("mlx-community_Inkling-2-Mini-oQ4e-mtp", &found(&["low", "high", "xhigh", "max"], "abc"), "2026-11-29");
        file.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[models.mlx-community_Inkling-2-Mini-oQ4e-mtp]"));
        assert!(text.contains("template_default = \"high\""));
        assert_eq!(CacheFile::load(&path).unwrap(), file);
        let edited = text.replace("thinking_switch = false", "thinking_switch = false\npreset = \"low\"");
        std::fs::write(&path, edited).unwrap();
        let loaded = CacheFile::load(&path).unwrap();
        assert_eq!(loaded.models["mlx-community_Inkling-2-Mini-oQ4e-mtp"].preset.as_deref(), Some("low"));
        assert_eq!(CacheFile::load(&dir.path().join("missing.toml")).unwrap(), CacheFile::default());
        std::fs::write(&path, "models = 3").unwrap();
        assert!(CacheFile::load(&path).is_err());
    }

    /// The only test that touches the process-wide state.
    #[test]
    fn discovered_levels_presets_and_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = dir.path().join("Test_Inkling-discovery");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/templates/inkling2-mini.jinja"),
            model_dir.join("chat_template.jinja"),
        ).unwrap();
        let path = dir.path().join("reasoning.toml");
        init_at(path.clone());
        let model = "Test_Inkling-discovery";
        let found = discover_in(model, model_dir.clone());
        assert_eq!(found.status, Status::Ok);
        assert_eq!(levels(model).unwrap().len(), 7);
        set_preset(model, Some("low")).unwrap();
        assert_eq!(CacheFile::load(&path).unwrap().models[model].preset.as_deref(), Some("low"));
        // Rediscovery with an unchanged template keeps the preset.
        discover_in(model, model_dir);
        assert_eq!(preset(model).as_deref(), Some("low"));

        // Precedence: profile list, then discovered, then built-in; cloud never discovered.
        let mut local = crate::config::Config::default();
        assert_eq!(local.reasoning_choices(model).len(), 7);
        assert!(local.validate_reasoning(model, "minimal").is_ok());
        assert!(local.validate_reasoning(model, "spoon").is_err());
        local.reasoning_levels = Some(vec!["fast".into()]);
        assert_eq!(local.reasoning_choices(model), ["fast"]);
        local.reasoning_levels = Some(Vec::new());
        assert!(local.reasoning_choices(model).is_empty());
        let mut cloud = crate::config::Config::default();
        cloud.provider = "openai".into();
        cloud.base_url = "https://api.openai.com/v1".into();
        assert!(cloud.reasoning_choices(model).is_empty());

        set_preset(model, None).unwrap();
        assert_eq!(preset(model), None);
        assert!(take_notices().is_empty());
    }

    #[test]
    fn describe_marks_aliases_and_default() {
        let f = found(&["low", "high", "xhigh", "max"], "a");
        assert_eq!(describe_levels(&f.levels, &f.aliases, Some("high")), "low high* xhigh max(=xhigh)");
        assert_eq!(describe_levels(&[], &[], None), "-");
    }
}
