//! Gemini CLI target (also covers the rebranded "Antigravity CLI" —
//! Google is in the middle of unifying its CLI tools under
//! Antigravity, and the new CLI continues to read `~/.gemini/settings.json`
//! + project-local `.gemini/settings.json`). Writes:
//!
//!   - MCP server entry to `~/.gemini/settings.json` (global) or
//!     `./.gemini/settings.json` (local) under the standard
//!     `mcpServers.codegraph` key. Same shape as Claude / Cursor.
//!   - Instructions to `~/.gemini/GEMINI.md` (global) or `./GEMINI.md`
//!     (local — Gemini reads the project root file directly, not
//!     under `.gemini/`).
//!
//! No permissions concept — Gemini CLI gates tool invocations through
//! the `trust` field per server, not an external allowlist. We leave
//! `trust` unset so the user controls confirmation prompts.
//!
//! The Antigravity IDE shares `~/.gemini/GEMINI.md` for instructions
//! but uses a separate MCP config file (`~/.gemini/antigravity/mcp_config.json`)
//! — see `./antigravity.rs`. Both targets writing to GEMINI.md is
//! safe: the marker-based section replacement makes the second write
//! a byte-identical no-op.

use std::path::PathBuf;

use super::shared::{
    MCP_SERVERS,
    WhenEmptied,
    cwd,
    get_mcp_server_config,
    home_dir,
    json_config_snippet,
    mcp_servers_configured,
    remove_instructions_entry,
    remove_mcp_servers_entry,
    write_mcp_servers_entry,
};
use super::types::{
    AgentTarget,
    DetectionResult,
    FileAction,
    InstallOptions,
    Location,
    TargetId,
    WriteResult,
};

fn config_dir(loc: Location) -> PathBuf {
    match loc {
        Location::Global => home_dir().join(".gemini"),
        Location::Local => cwd().join(".gemini"),
    }
}

fn settings_json_path(loc: Location) -> PathBuf {
    config_dir(loc).join("settings.json")
}

fn instructions_path(loc: Location) -> PathBuf {
    // Global GEMINI.md lives under ~/.gemini/; project-local GEMINI.md
    // lives at the project root (NOT under .gemini/), matching how
    // Gemini CLI's hierarchical context loader searches.
    match loc {
        Location::Global => config_dir(Location::Global).join("GEMINI.md"),
        Location::Local => cwd().join("GEMINI.md"),
    }
}

pub struct GeminiTarget;

impl AgentTarget for GeminiTarget {
    fn id(&self) -> TargetId {
        TargetId::Gemini
    }

    fn display_name(&self) -> &'static str {
        "Gemini CLI"
    }

    fn docs_url(&self) -> Option<&'static str> {
        Some("https://geminicli.com/docs/tools/mcp-server/")
    }

    fn supports_location(&self, _loc: Location) -> bool {
        true
    }

    fn detect(&self, loc: Location) -> DetectionResult {
        let file = settings_json_path(loc);
        DetectionResult {
            installed: config_dir(loc).exists(),
            already_configured: mcp_servers_configured(&file),
            config_path: Some(file),
        }
    }

    fn install(&self, loc: Location, _opts: &InstallOptions) -> WriteResult {
        let mut files = vec![write_mcp_servers_entry(
            &settings_json_path(loc),
            get_mcp_server_config(),
        )];

        // GEMINI.md is no longer written — the codegraph usage guidance
        // ships in the MCP server's `initialize` response (issue #529).
        // Strip a block a previous install left so an upgrade self-heals.
        let instr_cleanup = remove_instructions_entry(&instructions_path(loc));
        if instr_cleanup.action == FileAction::Removed {
            files.push(instr_cleanup);
        }

        WriteResult {
            files,
            notes: Vec::new(),
        }
    }

    fn uninstall(&self, loc: Location) -> WriteResult {
        // An emptied settings.json stays: other Gemini settings the user
        // adds later share the file.
        WriteResult {
            files: vec![
                remove_mcp_servers_entry(&settings_json_path(loc), WhenEmptied::Keep),
                remove_instructions_entry(&instructions_path(loc)),
            ],
            notes: Vec::new(),
        }
    }

    fn print_config(&self, loc: Location) -> String {
        json_config_snippet(
            &settings_json_path(loc),
            MCP_SERVERS,
            get_mcp_server_config(),
        )
    }

    fn describe_paths(&self, loc: Location) -> Vec<PathBuf> {
        vec![settings_json_path(loc), instructions_path(loc)]
    }
}

pub static GEMINI_TARGET: GeminiTarget = GeminiTarget;
