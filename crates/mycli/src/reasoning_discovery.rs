//! Find the reasoning levels a local model's chat template accepts.
//!
//! The template is rendered once without `reasoning_effort` and once per
//! candidate level. A level is supported when it renders without error and
//! changes the prompt, or when it leaves the prompt unchanged but the template
//! names it next to `reasoning_effort` (then it is the template default).
//! A static scan alone misses levels kept as dict keys or compared one by one.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use minijinja::value::Value;
use minijinja::{context, Environment, Error, ErrorKind};
use regex::Regex;
use sha2::{Digest, Sha256};

/// Standard names, tried for every template, in display order.
const STANDARD_ORDER: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
/// Extra names tried for every template; shown after the standard ones.
const EXTRA_CANDIDATES: &[&str] = &["on", "off", "no_think"];
/// Names the CLI reserves; a template may accept them, but they are never offered.
const RESERVED: &[&str] = &["default", "off"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// At least one named level was found.
    Ok,
    /// No levels, but `enable_thinking` changes the prompt.
    ThinkingOnly,
    /// The template ignores both `reasoning_effort` and `enable_thinking`.
    NoControl,
    /// The template could not be rendered at all.
    Unrenderable(String),
    /// No model folder or no chat template was found.
    NotFound(String),
}

impl Status {
    /// Short form stored in reasoning.toml and printed in tables.
    pub fn label(&self) -> String {
        match self {
            Status::Ok => "ok".into(),
            Status::ThinkingOnly => "thinking switch only".into(),
            Status::NoControl => "no reasoning control".into(),
            Status::Unrenderable(e) => format!("unrenderable: {e}"),
            Status::NotFound(e) => format!("not found: {e}"),
        }
    }

    pub fn from_label(label: &str) -> Status {
        match label {
            "ok" => Status::Ok,
            "thinking switch only" => Status::ThinkingOnly,
            "no reasoning control" => Status::NoControl,
            other => match other.split_once(": ") {
                Some(("unrenderable", e)) => Status::Unrenderable(e.into()),
                Some(("not found", e)) => Status::NotFound(e.into()),
                _ => Status::NoControl,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    /// Ordered; aliases included.
    pub levels: Vec<String>,
    pub template_default: Option<String>,
    /// (alias, canonical): both render the same prompt.
    pub aliases: Vec<(String, String)>,
    pub thinking_switch: bool,
    pub template_sha256: String,
    pub status: Status,
}

impl Discovered {
    pub fn not_found(reason: impl Into<String>) -> Self {
        Discovered {
            levels: Vec::new(),
            template_default: None,
            aliases: Vec::new(),
            thinking_switch: false,
            template_sha256: String::new(),
            status: Status::NotFound(reason.into()),
        }
    }
}

/// Template text plus the special tokens it expects in its context.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatTemplate {
    pub source: String,
    pub bos_token: String,
    pub eos_token: String,
}

impl ChatTemplate {
    pub fn sha256(&self) -> String {
        sha256_hex(&self.source)
    }
}

pub fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

// ─── Rendering ──────────────────────────────────────────────────────────────

fn raise_exception(message: String) -> Result<String, Error> {
    Err(Error::new(ErrorKind::InvalidOperation, message))
}

/// Fixed date: every render must see the same text or outputs never match.
fn strftime_now(format: String) -> String {
    use chrono::TimeZone;
    chrono::Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single()
        .map(|t| t.format(&format).to_string())
        .unwrap_or_default()
}

fn environment(source: &str) -> Result<Environment<'static>, String> {
    let mut env = Environment::new();
    // Hugging Face renders chat templates with these two switched on.
    env.set_syntax(
        minijinja::syntax::SyntaxConfig::builder()
            .trim_blocks(true)
            .lstrip_blocks(true)
            .build()
            .map_err(|e| e.to_string())?,
    );
    env.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
    env.add_function("raise_exception", raise_exception);
    env.add_function("strftime_now", strftime_now);
    env.add_template_owned("chat", strip_generation_tags(source)).map_err(describe)?;
    Ok(env)
}

fn describe(error: Error) -> String {
    error.to_string()
}

/// Transformers' `{% generation %}` tags only mark assistant spans for
/// training masks; minijinja does not know them, and they render nothing.
fn strip_generation_tags(source: &str) -> String {
    Regex::new(r"\{%-?\s*(end)?generation\s*-?%\}").unwrap().replace_all(source, "").into_owned()
}

fn render(env: &Environment, template: &ChatTemplate, var: Option<(&str, Value)>) -> Result<String, String> {
    let message = context! { role => "user", content => "hi" };
    let base = context! {
        messages => Value::from_iter([message]),
        add_generation_prompt => true,
        bos_token => template.bos_token.as_str(),
        eos_token => template.eos_token.as_str(),
    };
    let ctx = match var {
        Some((name, value)) => {
            let mut extra = BTreeMap::new();
            extra.insert(name.to_string(), value);
            context! { ..Value::from(extra), ..base }
        }
        None => base,
    };
    env.get_template("chat").map_err(describe)?.render(ctx).map_err(describe)
}

// ─── Candidate extraction ───────────────────────────────────────────────────

struct Scan {
    /// Literals in template order, with the position of their first use.
    literals: Vec<String>,
}

/// Short string literals on lines about `reasoning_effort`, on lines of
/// variables assigned from it, and on the `set` lines of dicts or lists those
/// lines consult (Inkling keeps its levels as `effort_map` keys).
fn scan(source: &str) -> Scan {
    let lines: Vec<&str> = source.lines().collect();
    let set_re = Regex::new(r"\bset\s+([A-Za-z_]\w*)\s*=\s*(.*)").unwrap();
    let ident_re = Regex::new(r"[A-Za-z_]\w*").unwrap();
    let literal_re = Regex::new(r#"['"]([a-z][a-z0-9_]{1,15})['"]"#).unwrap();

    let assignments: Vec<(usize, String, String)> = lines.iter().enumerate()
        .filter_map(|(i, line)| set_re.captures(line).map(|c| (i, c[1].to_string(), c[2].to_string())))
        .collect();
    let mentions = |text: &str, names: &HashSet<String>| ident_re.find_iter(text).any(|m| names.contains(m.as_str()));

    let mut tracked: HashSet<String> = HashSet::from(["reasoning_effort".to_string()]);
    for _ in 0..3 {
        let before = tracked.len();
        for (_, name, rhs) in &assignments {
            if mentions(rhs, &tracked) {
                tracked.insert(name.clone());
            }
        }
        if tracked.len() == before {
            break;
        }
    }

    let mut source_lines: Vec<usize> = (0..lines.len()).filter(|&i| mentions(lines[i], &tracked)).collect();
    // Collections the reasoning lines look values up in.
    let consulted: HashSet<String> = source_lines.iter()
        .flat_map(|&i| ident_re.find_iter(lines[i]).map(|m| m.as_str().to_string()).collect::<Vec<_>>())
        .filter(|name| !tracked.contains(name))
        .collect();
    for (i, name, rhs) in &assignments {
        let rhs = rhs.trim_start();
        if consulted.contains(name) && (rhs.starts_with('{') || rhs.starts_with('[') || rhs.starts_with('(')) {
            source_lines.push(*i);
        }
    }
    source_lines.sort_unstable();
    source_lines.dedup();

    let mut literals = Vec::new();
    for i in source_lines {
        for capture in literal_re.captures_iter(lines[i]) {
            let value = capture[1].to_string();
            if !literals.contains(&value) {
                literals.push(value);
            }
        }
    }
    Scan { literals }
}

// ─── Classification ─────────────────────────────────────────────────────────

pub fn discover(template: &ChatTemplate) -> Discovered {
    let sha = template.sha256();
    let failed = |status: Status| Discovered {
        levels: Vec::new(), template_default: None, aliases: Vec::new(),
        thinking_switch: false, template_sha256: sha.clone(), status,
    };
    let env = match environment(&template.source) {
        Ok(env) => env,
        Err(e) => return failed(Status::Unrenderable(e)),
    };
    let baseline = match render(&env, template, None) {
        Ok(text) => text,
        Err(e) => return failed(Status::Unrenderable(e)),
    };

    let scan = scan(&template.source);
    let mut candidates: Vec<String> = STANDARD_ORDER.iter().chain(EXTRA_CANDIDATES).map(|s| s.to_string()).collect();
    for literal in &scan.literals {
        if !candidates.contains(literal) {
            candidates.push(literal.clone());
        }
    }

    // candidate -> rendered output, for supported candidates only.
    let mut outputs: Vec<(String, String)> = Vec::new();
    let mut defaults: Vec<String> = Vec::new();
    for candidate in &candidates {
        if RESERVED.contains(&candidate.as_str()) {
            continue;
        }
        let Ok(output) = render(&env, template, Some(("reasoning_effort", Value::from(candidate.as_str())))) else {
            continue;
        };
        if output != baseline {
            outputs.push((candidate.clone(), output));
        } else if scan.literals.contains(candidate) {
            defaults.push(candidate.clone());
            outputs.push((candidate.clone(), output));
        }
    }

    // Display order: standard names, then the rest in template order.
    let rank = |name: &str| -> (usize, usize) {
        if let Some(i) = STANDARD_ORDER.iter().position(|s| *s == name) {
            (0, i)
        } else if let Some(i) = scan.literals.iter().position(|s| s == name) {
            (1, i)
        } else {
            (2, EXTRA_CANDIDATES.iter().position(|s| *s == name).unwrap_or(usize::MAX))
        }
    };
    outputs.sort_by_key(|(name, _)| rank(name));
    let levels: Vec<String> = outputs.iter().map(|(name, _)| name.clone()).collect();

    let mut first_with_output: HashMap<&str, &str> = HashMap::new();
    let mut aliases = Vec::new();
    for (name, output) in &outputs {
        match first_with_output.get(output.as_str()) {
            Some(canonical) => aliases.push((name.clone(), canonical.to_string())),
            None => { first_with_output.insert(output.as_str(), name.as_str()); }
        }
    }
    // When several literals equal the baseline, the canonical one is the default.
    let template_default = defaults.iter()
        .map(|d| aliases.iter().find(|(alias, _)| alias == d).map(|(_, c)| c.clone()).unwrap_or_else(|| d.clone()))
        .min_by_key(|d| rank(d));

    let on = render(&env, template, Some(("enable_thinking", Value::from(true))));
    let off = render(&env, template, Some(("enable_thinking", Value::from(false))));
    let thinking_switch = matches!((&on, &off), (Ok(a), Ok(b)) if a != b);

    let status = if !levels.is_empty() {
        Status::Ok
    } else if thinking_switch {
        Status::ThinkingOnly
    } else {
        Status::NoControl
    };
    Discovered { levels, template_default, aliases, thinking_switch, template_sha256: sha, status }
}

// ─── Template lookup ────────────────────────────────────────────────────────

fn token_text(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Object(o)) => o.get("content").and_then(|c| c.as_str()).unwrap_or_default().to_string(),
        _ => String::new(),
    }
}

fn template_field(value: Option<&serde_json::Value>) -> Option<String> {
    match value? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(items) => items.iter()
            .find(|item| item.get("name").and_then(|n| n.as_str()) == Some("default"))
            .and_then(|item| item.get("template"))
            .and_then(|t| t.as_str())
            .map(str::to_string),
        _ => None,
    }
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// First of `chat_template.jinja`, `chat_template.json`, `tokenizer_config.json`.
pub fn load_template(dir: &Path) -> Result<ChatTemplate, String> {
    let tokenizer = read_json(&dir.join("tokenizer_config.json"));
    let source = std::fs::read_to_string(dir.join("chat_template.jinja")).ok()
        .or_else(|| template_field(read_json(&dir.join("chat_template.json"))?.get("chat_template")))
        .or_else(|| template_field(tokenizer.as_ref()?.get("chat_template")))
        .ok_or_else(|| format!("no chat template in {}", dir.display()))?;
    Ok(ChatTemplate {
        source,
        bos_token: token_text(tokenizer.as_ref().and_then(|t| t.get("bos_token"))),
        eos_token: token_text(tokenizer.as_ref().and_then(|t| t.get("eos_token"))),
    })
}

/// oMLX root (without `/v1`) for a `base_url`.
fn server_root(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_string()
}

/// `model id -> folder` from oMLX's admin API. Blocking: call off the runtime.
pub fn admin_model_paths(base_url: &str, api_key: &str) -> Option<Vec<(String, PathBuf)>> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build().ok()?;
    let mut request = client.get(format!("{}/admin/api/models", server_root(base_url)));
    if !api_key.is_empty() {
        request = request.bearer_auth(api_key);
    }
    let response = request.send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: serde_json::Value = response.json().ok()?;
    Some(body.get("models")?.as_array()?.iter().filter_map(|m| {
        Some((m.get("id")?.as_str()?.to_string(), PathBuf::from(m.get("model_path")?.as_str()?)))
    }).collect())
}

/// Model folders named in `~/.omlx/settings.json`, used when the admin API is unavailable.
pub fn settings_model_dirs(settings: &Path) -> Vec<PathBuf> {
    let Some(json) = read_json(settings) else { return Vec::new() };
    let mut dirs = Vec::new();
    let model = json.get("model");
    if let Some(list) = model.and_then(|m| m.get("model_dirs")).and_then(|v| v.as_array()) {
        dirs.extend(list.iter().filter_map(|v| v.as_str()).map(PathBuf::from));
    }
    for value in [model.and_then(|m| m.get("model_dir")), json.get("base_path")] {
        if let Some(path) = value.and_then(|v| v.as_str()) {
            dirs.push(PathBuf::from(path));
        }
    }
    if let Some(parent) = settings.parent() {
        dirs.push(parent.join("gguf"));
    }
    let mut seen = HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs
}

/// Look for `model` two levels deep under each root. GGUF folders carry a
/// hash suffix (`<id>-<12 hex>`).
pub fn find_model_dir(roots: &[PathBuf], model: &str) -> Option<PathBuf> {
    let matches = |name: &str| {
        name == model || name.strip_prefix(model).and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|hash| hash.len() == 12 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let leaf = model.rsplit('/').next().unwrap_or(model);
    for root in roots {
        let direct = root.join(model);
        if direct.is_dir() {
            return Some(direct);
        }
        let Ok(entries) = std::fs::read_dir(root) else { continue };
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        children.sort();
        for child in &children {
            let name = child.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if matches(name) || name == leaf {
                return Some(child.clone());
            }
        }
        for child in &children {
            let Ok(entries) = std::fs::read_dir(child) else { continue };
            let mut grandchildren: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            grandchildren.sort();
            if let Some(found) = grandchildren.into_iter()
                .find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| matches(n) || n == leaf)) {
                return Some(found);
            }
        }
    }
    None
}

pub fn omlx_settings_path() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join(".omlx").join("settings.json")
}

/// Every model id oMLX knows, with its folder. Blocking.
pub fn locate_all(base_url: &str, api_key: &str) -> Option<Vec<(String, PathBuf)>> {
    admin_model_paths(base_url, api_key)
}

/// Folder of one model: admin API first, then the settings file. Blocking.
pub fn locate(base_url: &str, api_key: &str, model: &str) -> Option<PathBuf> {
    if let Some(paths) = admin_model_paths(base_url, api_key) {
        if let Some((_, path)) = paths.into_iter().find(|(id, _)| id == model) {
            return Some(path);
        }
    }
    find_model_dir(&settings_model_dirs(&omlx_settings_path()), model)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> ChatTemplate {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/templates").join(name);
        ChatTemplate {
            source: std::fs::read_to_string(path).unwrap(),
            bos_token: "<s>".into(),
            eos_token: "</s>".into(),
        }
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn inkling_levels_are_dict_keys_with_high_default_and_max_alias() {
        let d = discover(&fixture("inkling2-mini.jinja"));
        assert_eq!(d.status, Status::Ok);
        assert_eq!(d.levels, strings(&["none", "minimal", "low", "medium", "high", "xhigh", "max"]));
        assert_eq!(d.template_default.as_deref(), Some("high"));
        assert_eq!(d.aliases, vec![("max".to_string(), "xhigh".to_string())]);
    }

    #[test]
    fn qwen38_allow_list_rejects_unknown_values() {
        let d = discover(&fixture("qwen38-allowlist.jinja"));
        assert_eq!(d.status, Status::Ok);
        assert_eq!(d.levels, strings(&["low", "medium", "xhigh"]));
        assert_eq!(d.template_default.as_deref(), Some("xhigh"));
        assert!(d.aliases.is_empty());
        assert!(d.thinking_switch);
    }

    #[test]
    fn nex_ignores_unknown_values_without_raising() {
        let d = discover(&fixture("nex-comparisons.jinja"));
        assert_eq!(d.status, Status::Ok);
        assert_eq!(d.levels, strings(&["none", "high"]));
        assert_eq!(d.template_default, None);
    }

    #[test]
    fn thinking_only_and_no_control_templates_have_no_levels() {
        let d = discover(&fixture("qwen36-thinking.jinja"));
        assert_eq!(d.status, Status::ThinkingOnly);
        assert!(d.levels.is_empty() && d.thinking_switch);
        let d = discover(&fixture("flint-none.jinja"));
        assert_eq!(d.status, Status::NoControl);
        assert!(d.levels.is_empty() && !d.thinking_switch);
    }

    #[test]
    fn hy4_style_allow_list_finds_custom_no_think() {
        let d = discover(&fixture("hy4-synthetic.jinja"));
        assert_eq!(d.levels, strings(&["high", "max", "no_think"]));
        assert_eq!(d.template_default.as_deref(), Some("high"));
    }

    #[test]
    fn cold_fusion_style_custom_names_come_from_the_consulted_dict() {
        let d = discover(&fixture("cold-fusion-synthetic.jinja"));
        assert_eq!(d.levels, strings(&["low", "medium", "xhigh", "einstein", "spoon"]));
        assert_eq!(d.template_default.as_deref(), Some("medium"));
    }

    #[test]
    fn broken_template_is_unrenderable_not_a_panic() {
        let d = discover(&ChatTemplate { source: "{% if %}".into(), ..Default::default() });
        assert!(matches!(d.status, Status::Unrenderable(_)));
        let d = discover(&ChatTemplate { source: "{{ raise_exception('no') }}".into(), ..Default::default() });
        assert!(matches!(d.status, Status::Unrenderable(ref e) if e.contains("no")));
        assert!(d.levels.is_empty());
    }

    #[test]
    fn status_labels_round_trip() {
        for status in [Status::Ok, Status::ThinkingOnly, Status::NoControl,
                       Status::Unrenderable("bad: x".into()), Status::NotFound("gone".into())] {
            assert_eq!(Status::from_label(&status.label()), status);
        }
    }

    #[test]
    fn template_lookup_order_and_token_forms() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tokenizer_config.json"), serde_json::json!({
            "bos_token": {"content": "<bos>"}, "eos_token": "<eos>",
            "chat_template": [{"name": "tool_use", "template": "T"}, {"name": "default", "template": "D"}],
        }).to_string()).unwrap();
        let t = load_template(dir.path()).unwrap();
        assert_eq!((t.source.as_str(), t.bos_token.as_str(), t.eos_token.as_str()), ("D", "<bos>", "<eos>"));
        std::fs::write(dir.path().join("chat_template.json"), r#"{"chat_template": "J"}"#).unwrap();
        assert_eq!(load_template(dir.path()).unwrap().source, "J");
        std::fs::write(dir.path().join("chat_template.jinja"), "F").unwrap();
        assert_eq!(load_template(dir.path()).unwrap().source, "F");
        assert!(load_template(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn settings_fallback_finds_plain_nested_and_gguf_folders() {
        let home = tempfile::tempdir().unwrap();
        let omlx = home.path().join(".omlx");
        let models = home.path().join("models");
        std::fs::create_dir_all(models.join("llms/Org_Model-oQ8e")).unwrap();
        std::fs::create_dir_all(omlx.join("gguf/Flint-Mix-45aa9b2eb863")).unwrap();
        std::fs::write(omlx.join("settings.json"), serde_json::json!({
            "model": {"model_dirs": [models], "model_dir": models}
        }).to_string()).unwrap();
        let roots = settings_model_dirs(&omlx.join("settings.json"));
        assert_eq!(roots, vec![models.clone(), omlx.join("gguf")]);
        assert_eq!(find_model_dir(&roots, "Org_Model-oQ8e"), Some(models.join("llms/Org_Model-oQ8e")));
        assert_eq!(find_model_dir(&roots, "Flint-Mix"), Some(omlx.join("gguf/Flint-Mix-45aa9b2eb863")));
        assert_eq!(find_model_dir(&roots, "Org_Model"), None);
    }

    #[test]
    fn server_root_drops_v1() {
        assert_eq!(server_root("http://127.0.0.1:8000/v1/"), "http://127.0.0.1:8000");
        assert_eq!(server_root("http://host:9/api"), "http://host:9/api");
    }
}
