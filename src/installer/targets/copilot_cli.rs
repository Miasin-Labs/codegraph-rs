use std::path::PathBuf;
use std::{env, fs};

use serde_json::{Value, json};

use super::shared::{
    MCP_SERVERS,
    WhenEmptied,
    get_mcp_server_config,
    home_dir,
    json_config_snippet,
    mcp_servers_configured,
    nonblank_env_path,
    remove_mcp_servers_entry,
    write_mcp_servers_entry,
};
use super::types::{AgentTarget, DetectionResult, InstallOptions, Location, TargetId, WriteResult};

fn config_dir() -> PathBuf {
    nonblank_env_path("COPILOT_HOME").unwrap_or_else(|| home_dir().join(".copilot"))
}

fn mcp_config_path() -> PathBuf {
    config_dir().join("mcp-config.json")
}

fn cli_config_dir_present() -> bool {
    fs::read_dir(config_dir()).ok().is_some_and(|entries| {
        entries
            .filter_map(Result::ok)
            .any(|entry| entry.file_name() != "ide")
    })
}

fn copilot_on_path() -> bool {
    let extensions: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ".ps1"]
    } else {
        &[""]
    };
    env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| env::split_paths(&paths).collect::<Vec<_>>())
        .any(|directory| {
            extensions
                .iter()
                .any(|extension| directory.join(format!("copilot{extension}")).exists())
        })
}

fn server_entry() -> Value {
    let mut entry = get_mcp_server_config();
    if let Some(object) = entry.as_object_mut() {
        object.insert("tools".to_string(), json!(["*"]));
    }
    entry
}

pub struct CopilotCliTarget;

impl AgentTarget for CopilotCliTarget {
    fn id(&self) -> TargetId {
        TargetId::CopilotCli
    }

    fn display_name(&self) -> &'static str {
        "GitHub Copilot CLI"
    }

    fn docs_url(&self) -> Option<&'static str> {
        Some(
            "https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers",
        )
    }

    fn supports_location(&self, loc: Location) -> bool {
        loc == Location::Global
    }

    fn detect(&self, loc: Location) -> DetectionResult {
        if loc == Location::Local {
            return DetectionResult::default();
        }
        let file = mcp_config_path();
        DetectionResult {
            installed: cli_config_dir_present() || copilot_on_path(),
            already_configured: mcp_servers_configured(&file),
            config_path: Some(file),
        }
    }

    fn install(&self, loc: Location, _opts: &InstallOptions) -> WriteResult {
        if loc == Location::Local {
            return WriteResult {
                files: Vec::new(),
                notes: vec!["Copilot CLI has no project-local config — re-run with --location=global to install.".to_string()],
            };
        }
        WriteResult {
            files: vec![write_mcp_servers_entry(&mcp_config_path(), server_entry())],
            notes: vec![
                "Restart any running Copilot CLI session to pick up the MCP server.".to_string(),
            ],
        }
    }

    fn uninstall(&self, loc: Location) -> WriteResult {
        if loc == Location::Local {
            return WriteResult::default();
        }
        WriteResult {
            files: vec![remove_mcp_servers_entry(
                &mcp_config_path(),
                WhenEmptied::Delete,
            )],
            notes: Vec::new(),
        }
    }

    fn print_config(&self, loc: Location) -> String {
        if loc == Location::Local {
            return "# Copilot CLI has no project-local config — use --location=global.\n"
                .to_string();
        }
        json_config_snippet(&mcp_config_path(), MCP_SERVERS, server_entry())
    }

    fn describe_paths(&self, loc: Location) -> Vec<PathBuf> {
        match loc {
            Location::Global => vec![mcp_config_path()],
            Location::Local => Vec::new(),
        }
    }
}

pub static COPILOT_CLI_TARGET: CopilotCliTarget = CopilotCliTarget;
