//! Prime Intellect's agents: Prime Agent and the `pi` CLI.
//!
//! Both load MCP servers from a `mcpServers` object in
//! `<agent dir>/settings.json`, where the agent dir is:
//!
//!   - global: `~/.prime/agent` (Prime Agent) or `~/.pi/agent` (pi),
//!     relocated by the runtime's env overrides — `PRIME_AGENT_CODING_AGENT_DIR`
//!     then `PI_CODING_AGENT_DIR` for Prime Agent, only `PI_CODING_AGENT_DIR`
//!     for pi (the Prime-specific variable relocates Prime Agent, not pi)
//!   - local:  `./.prime/agent` or `./.pi/agent`
//!
//! The entry is the standard `{ "type": "stdio", "command", "args" }`
//! shape. Neither agent has an external permissions concept — tool calls
//! are gated by the runtime — so `InstallOptions` is a no-op here.

use std::path::PathBuf;

use super::shared::{
    MCP_SERVERS,
    WhenEmptied,
    cwd,
    get_mcp_server_config,
    home_dir,
    json_config_snippet,
    mcp_servers_configured,
    nonblank_env_path,
    remove_mcp_servers_entry,
    write_mcp_servers_entry,
};
use super::types::{AgentTarget, DetectionResult, InstallOptions, Location, TargetId, WriteResult};

pub struct PrimeAgentTarget {
    id: TargetId,
    display_name: &'static str,
    /// Home/project directory holding `agent/settings.json`.
    dir_name: &'static str,
    /// Env vars that relocate the global agent dir, first non-blank wins.
    dir_env_overrides: &'static [&'static str],
    restart_note: &'static str,
}

pub static PRIME_TARGET: PrimeAgentTarget = PrimeAgentTarget {
    id: TargetId::Prime,
    display_name: "Prime Agent",
    dir_name: ".prime",
    dir_env_overrides: &["PRIME_AGENT_CODING_AGENT_DIR", "PI_CODING_AGENT_DIR"],
    restart_note: "Restart Prime Agent (or reload MCP) to apply.",
};

pub static PI_TARGET: PrimeAgentTarget = PrimeAgentTarget {
    id: TargetId::Pi,
    display_name: "pi CLI",
    dir_name: ".pi",
    dir_env_overrides: &["PI_CODING_AGENT_DIR"],
    restart_note: "Restart pi (or reload MCP) to apply.",
};

impl PrimeAgentTarget {
    fn agent_dir(&self, loc: Location) -> PathBuf {
        match loc {
            Location::Global => self
                .dir_env_overrides
                .iter()
                .find_map(|name| nonblank_env_path(name))
                .unwrap_or_else(|| home_dir().join(self.dir_name).join("agent")),
            Location::Local => cwd().join(self.dir_name).join("agent"),
        }
    }

    fn settings_json_path(&self, loc: Location) -> PathBuf {
        self.agent_dir(loc).join("settings.json")
    }
}

impl AgentTarget for PrimeAgentTarget {
    fn id(&self) -> TargetId {
        self.id
    }

    fn display_name(&self) -> &'static str {
        self.display_name
    }

    fn docs_url(&self) -> Option<&'static str> {
        Some("https://docs.primeintellect.ai/")
    }

    fn supports_location(&self, _loc: Location) -> bool {
        true
    }

    fn detect(&self, loc: Location) -> DetectionResult {
        let file = self.settings_json_path(loc);
        DetectionResult {
            installed: self.agent_dir(loc).exists(),
            already_configured: mcp_servers_configured(&file),
            config_path: Some(file),
        }
    }

    fn install(&self, loc: Location, _opts: &InstallOptions) -> WriteResult {
        WriteResult {
            files: vec![write_mcp_servers_entry(
                &self.settings_json_path(loc),
                get_mcp_server_config(),
            )],
            notes: vec![self.restart_note.to_string()],
        }
    }

    fn uninstall(&self, loc: Location) -> WriteResult {
        WriteResult {
            files: vec![remove_mcp_servers_entry(
                &self.settings_json_path(loc),
                WhenEmptied::Keep,
            )],
            notes: Vec::new(),
        }
    }

    fn print_config(&self, loc: Location) -> String {
        json_config_snippet(
            &self.settings_json_path(loc),
            MCP_SERVERS,
            get_mcp_server_config(),
        )
    }

    fn describe_paths(&self, loc: Location) -> Vec<PathBuf> {
        vec![self.settings_json_path(loc)]
    }
}
