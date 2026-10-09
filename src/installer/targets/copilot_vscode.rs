use std::path::PathBuf;

use serde_json::Value;

use super::shared::{
    cwd,
    get_mcp_server_config,
    has_codegraph_entry,
    home_dir,
    json_config_snippet,
    nonblank_env_path,
    parse_jsonc_object,
    read_jsonc_file,
    remove_jsonc_entry,
    upsert_jsonc_entry,
};
use super::types::{AgentTarget, DetectionResult, InstallOptions, Location, TargetId, WriteResult};

fn vscode_user_dir() -> PathBuf {
    if cfg!(windows) {
        return nonblank_env_path("APPDATA")
            .unwrap_or_else(|| home_dir().join("AppData/Roaming"))
            .join("Code/User");
    }
    if cfg!(target_os = "macos") {
        return home_dir().join("Library/Application Support/Code/User");
    }
    nonblank_env_path("XDG_CONFIG_HOME")
        .unwrap_or_else(|| home_dir().join(".config"))
        .join("Code/User")
}

fn mcp_json_path(loc: Location) -> PathBuf {
    match loc {
        Location::Global => vscode_user_dir().join("mcp.json"),
        Location::Local => cwd().join(".vscode/mcp.json"),
    }
}

fn server_entry(loc: Location) -> Value {
    let mut entry = get_mcp_server_config();
    if loc == Location::Local {
        if let Some(args) = entry.get_mut("args").and_then(Value::as_array_mut) {
            args.push(Value::String("--path".to_string()));
            args.push(Value::String(cwd().display().to_string()));
        }
    }
    entry
}

pub struct CopilotVscodeTarget;

impl AgentTarget for CopilotVscodeTarget {
    fn id(&self) -> TargetId {
        TargetId::CopilotVscode
    }

    fn display_name(&self) -> &'static str {
        "VS Code (Copilot Chat)"
    }

    fn docs_url(&self) -> Option<&'static str> {
        Some("https://code.visualstudio.com/docs/copilot/customization/mcp-servers")
    }

    fn supports_location(&self, _loc: Location) -> bool {
        true
    }

    fn detect(&self, loc: Location) -> DetectionResult {
        let file = mcp_json_path(loc);
        let installed = match loc {
            Location::Global => vscode_user_dir().exists() || home_dir().join(".vscode").exists(),
            Location::Local => cwd().join(".vscode").exists(),
        };
        DetectionResult {
            installed,
            already_configured: has_codegraph_entry(
                &parse_jsonc_object(&read_jsonc_file(&file)),
                "servers",
            ),
            config_path: Some(file),
        }
    }

    fn install(&self, loc: Location, _opts: &InstallOptions) -> WriteResult {
        WriteResult {
            files: vec![upsert_jsonc_entry(
                &mcp_json_path(loc),
                "servers",
                &server_entry(loc),
            )],
            notes: vec!["Restart VS Code for MCP changes to take effect.".to_string()],
        }
    }

    fn uninstall(&self, loc: Location) -> WriteResult {
        WriteResult {
            files: vec![remove_jsonc_entry(&mcp_json_path(loc), "servers")],
            notes: Vec::new(),
        }
    }

    fn print_config(&self, loc: Location) -> String {
        json_config_snippet(&mcp_json_path(loc), "servers", server_entry(loc))
    }

    fn describe_paths(&self, loc: Location) -> Vec<PathBuf> {
        vec![mcp_json_path(loc)]
    }
}

pub static COPILOT_VSCODE_TARGET: CopilotVscodeTarget = CopilotVscodeTarget;
