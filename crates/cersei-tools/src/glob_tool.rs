//! Glob tool: find files by pattern.

use super::*;
use serde::Deserialize;

pub struct GlobTool;

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str { "Glob" }
    fn description(&self) -> &str { "Find files matching a glob pattern." }
    fn permission_level(&self) -> PermissionLevel { PermissionLevel::ReadOnly }
    fn category(&self) -> ToolCategory { ToolCategory::FileSystem }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Glob pattern (e.g. **/*.rs)" },
                "path": { "type": "string", "description": "Directory to search in" }
            },
            "required": ["pattern"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult {
        #[derive(Deserialize)]
        struct Input {
            pattern: String,
            path: Option<String>,
        }

        let input: Input = match serde_json::from_value(input) {
            Ok(i) => i,
            Err(e) => return ToolResult::error(format!("Invalid input: {}", e)),
        };

        let base_dir = input
            .path
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.working_dir.clone());

        let full_pattern = match sandboxed_pattern(&base_dir, &input.pattern, &ctx.working_dir) {
            Ok(pattern) => pattern,
            Err(e) => return ToolResult::error(e),
        };

        match glob::glob(&full_pattern) {
            Ok(entries) => {
                let mut matches: Vec<String> = entries
                    .filter_map(|e| e.ok())
                    // Links and `..` in the pattern can lead anywhere.
                    .filter(|p| sandbox::active().is_none() || sandbox::resolve(&p.to_string_lossy(), &ctx.working_dir, sandbox::Access::Read).is_ok())
                    .map(|p| sandbox::display_path(&p).display().to_string())
                    .collect();
                matches.sort();

                if matches.is_empty() {
                    ToolResult::success("No files matched the pattern.")
                } else {
                    ToolResult::success(matches.join("\n"))
                }
            }
            Err(e) => ToolResult::error(format!("Invalid glob pattern: {}", e)),
        }
    }
}

/// The pattern on the host. The part before the first wildcard names a real
/// directory, which the sandbox may refuse or keep elsewhere.
fn sandboxed_pattern(base: &std::path::Path, pattern: &str, cwd: &std::path::Path) -> std::result::Result<String, String> {
    let full = base.join(pattern);
    if sandbox::active().is_none() { return Ok(full.display().to_string()); }
    let is_wild = |part: &std::path::Component| part.as_os_str().to_string_lossy().contains(['*', '?', '[']);
    let parts: Vec<_> = full.components().collect();
    let split = parts.iter().position(is_wild).unwrap_or(parts.len());
    let prefix: PathBuf = parts[..split].iter().collect();
    let prefix = sandbox::resolve(&prefix.to_string_lossy(), cwd, sandbox::Access::Read)?;
    let rest: PathBuf = parts[split..].iter().collect();
    let prefix = glob::Pattern::escape(&prefix.to_string_lossy());
    Ok(if split == parts.len() { prefix } else { format!("{prefix}/{}", rest.display()) })
}
