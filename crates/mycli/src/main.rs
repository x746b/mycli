//! mycli — Lightweight AI coding CLI.
//! Local-first (oMLX), cloud-ready (Kimi, DeepSeek).

#[macro_use]
mod transcript;
mod audit;
mod blocks;
mod config;
mod help;
mod herdr;
mod background;
mod keys;
mod latex;
mod latex_layout;
mod links;
mod markdown;
mod output_view;
mod partial;
mod plugins;
mod predict;
mod prompts;
mod reasoning_cache;
mod reasoning_discovery;
mod sandbox;
mod render;
mod replay;
mod repl;
mod settings;
mod steer;
mod suggest;
mod status;
mod skills;
mod skill_check;
mod skill_import;
mod sessions;
mod memory;
mod menu;
mod ui;
mod view;
mod web_search;

use clap::Parser;

#[derive(Parser)]
#[command(
    name = "mycli",
    about = "Lightweight AI coding CLI — local-first, cloud-ready",
    version,
    after_help = "Examples:\n  mycli                           Interactive REPL\n  mycli \"fix the tests\"           Single-shot mode\n  mycli -m RedSage-8B-8bit        Use specific model\n  mycli --cloud kimi              Use Kimi K2.5"
)]
pub struct Cli {
    /// Prompt to run in single-shot mode (omit for REPL)
    #[arg(value_name = "PROMPT")]
    pub prompt: Option<String>,

    /// Resume a saved session by ID/name; no value selects the latest session
    #[arg(long, num_args = 0..=1, default_missing_value = "latest", conflicts_with_all = ["local", "cloud", "model", "base_url", "api_key", "directory"])]
    pub resume: Option<String>,

    /// Model to use (default: from config or first available on oMLX)
    #[arg(short, long)]
    pub model: Option<String>,

    /// Use a cloud provider instead of local (kimi, deepseek, openai)
    #[arg(long)]
    pub cloud: Option<String>,

    /// Use a named [local.<name>] model profile
    #[arg(long, conflicts_with = "cloud")]
    pub local: Option<String>,

    /// Custom API base URL override
    #[arg(long)]
    pub base_url: Option<String>,

    /// API key override
    #[arg(long)]
    pub api_key: Option<String>,

    /// Max agent turns (default: 30)
    #[arg(long)]
    pub max_turns: Option<u32>,

    /// Tool tier: simple (Read/Write/Bash), medium (+ Edit/Glob/Grep/background commands),
    /// full (+ WebFetch/Skills). Auto-detected from provider if omitted.
    #[arg(long, short = 't', value_name = "TIER")]
    pub tools: Option<String>,

    /// Auto-approve all tool permissions (no prompts)
    #[arg(long, short = 'y')]
    pub yes: bool,

    /// Start with reasoning off — at the model level where the server supports it
    #[arg(long)]
    pub no_thinking: bool,

    /// Model reasoning effort (built-in or configured reasoning_levels; default resets)
    #[arg(long, value_name = "LEVEL")]
    pub reasoning: Option<String>,

    /// Persona from system-prompts.toml (default: code; neutral: empty)
    #[arg(long, short = 'p', value_name = "PERSONA")]
    pub persona: Option<String>,

    /// Working directory override
    #[arg(short = 'C', long)]
    pub directory: Option<String>,

    /// Run commands and file tools without the sandbox for this session
    #[arg(long)]
    pub no_sandbox: bool,

    /// Let the model also write in DIR for this session (repeatable)
    #[arg(long, value_name = "DIR")]
    pub allow: Vec<String>,

    /// Record which traffic leaves the local lab, and report it on exit
    #[arg(long)]
    pub audit: bool,

    /// Show config and exit
    #[arg(long)]
    pub show_config: bool,

    /// Discover reasoning levels from local chat templates (all models, or MODEL), print a table and exit
    #[arg(long, value_name = "MODEL", num_args = 0..=1, default_missing_value = "")]
    pub discover_reasoning: Option<String>,

    /// Register clickable file links for this user (Konsole, iTerm2, herdr) and exit
    #[arg(long)]
    pub setup_links: bool,

    /// Open a file, directory or mycli:// link with the programs from [open], and exit
    #[arg(long, value_name = "TARGET", num_args = 0..=1, default_missing_value = "")]
    pub open: Option<String>,

    /// Check a folder with a skill: header, files, tools, leftovers and secrets
    #[arg(long, value_name = "FOLDER")]
    pub check_skill: Option<std::path::PathBuf>,

    /// With --check-skill: the text the skill was made from; none of its secrets may be in the skill
    #[arg(long, value_name = "FILE", requires = "check_skill")]
    pub source: Vec<std::path::PathBuf>,

    /// Read a markdown file, rendered, and exit
    #[arg(long, value_name = "FILE")]
    pub view: Option<std::path::PathBuf>,

    /// Used by --open inside the terminal tab it creates
    #[arg(long, hide = true, value_name = "TARGET", num_args = 0..=1, default_missing_value = "")]
    pub open_here: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _output_cleanup = cersei_tools::output::ArchiveCleanup;
    let mut cli = Cli::parse();
    #[cfg(unix)]
    {
        let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        // Closing the terminal window sends SIGHUP.
        let mut hangup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
        tokio::spawn(async move {
            let code = tokio::select! { _ = terminate.recv() => 143, _ = hangup.recv() => 129 };
            background::MANAGER.emergency_shutdown();
            std::process::exit(code);
        });
    }

    // Before the config is read: inside the sandbox it is hidden.
    if let Some(folder) = &cli.check_skill {
        if let Some(dir) = &cli.directory { std::env::set_current_dir(dir)?; }
        return skill_check::run(folder, &cli.source);
    }
    sandbox::from_cli(cli.no_sandbox, &cli.allow)?;
    let mut cfg = config::load();
    config::apply_default_profile(&mut cli, &cfg);
    config::apply_cli_overrides(&cli, &mut cfg)?;

    if cli.show_config {
        println!("{}", toml::to_string_pretty(&cfg.redacted())?);
        return Ok(());
    }

    if cli.setup_links { return links::setup(); }
    if let Some(target) = &cli.open { return links::open(target, &cfg.open); }
    if let Some(target) = &cli.open_here { return links::open_here(target, &cfg.open); }
    if let Some(file) = &cli.view {
        // `parent()` of a bare file name is empty, so make it absolute first.
        let file = std::path::absolute(file)?;
        links::init(&cfg.open, file.parent().unwrap_or(&file));
        return view::show(&file);
    }
    links::init(&cfg.open, &cfg.working_dir);
    let audit = cli.audit;

    reasoning_cache::init();
    if let Some(model) = cli.discover_reasoning.clone() {
        anyhow::ensure!(cfg.is_local(), "--discover-reasoning reads local chat templates; select a local server, not --cloud");
        let (base_url, api_key, ssh) = (cfg.base_url.clone(), cfg.api_key.clone(), cfg.omlx_ssh.clone());
        let rows = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let server = reasoning_cache::Server { base_url: &base_url, api_key: &api_key, ssh: ssh.as_deref() };
            if model.is_empty() {
                reasoning_cache::discover_all(server)
            } else {
                Ok(vec![(model.clone(), reasoning_cache::discover(server, &model))])
            }
        }).await??;
        print!("{}", reasoning_cache::table(&rows));
        for notice in reasoning_cache::take_notices() {
            eprintln!("{notice}");
        }
        println!("Saved to {}", reasoning_cache::path().display());
        return Ok(());
    }

    audit::startup(&cfg, audit)?;
    let result = repl::run(cli, cfg).await;
    herdr::release();
    background::MANAGER.shutdown(None).await;
    audit::finish();
    result
}
