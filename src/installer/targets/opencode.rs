//! opencode target.
//!
//!   - MCP server entry to `~/.config/opencode/opencode.jsonc` (global,
//!     XDG-style; `%APPDATA%/opencode/opencode.jsonc` on Windows) or
//!     `./opencode.jsonc` (local). Falls back to `opencode.json` when a
//!     `.json` file already exists; defaults new installs to `.jsonc`
//!     because that's what opencode itself creates on first run.
//!   - Instructions to `~/.config/opencode/AGENTS.md` (global) or
//!     `./AGENTS.md` (local). opencode reads AGENTS.md for agent
//!     instructions — same convention Codex CLI uses.
//!   - No permissions concept.
//!
//! Config shape uses opencode's wrapper:
//! ```jsonc
//! {
//!   "$schema": "https://opencode.ai/config.json",
//!   "mcp": { "codegraph": { "type": "local", "command": [...], "enabled": true } }
//! }
//! ```
//!
//! The shape differs from Claude/Cursor — opencode uses `mcp.<name>`
//! (not `mcpServers`), takes `command` as a string array combining
//! binary + args, and includes an explicit `enabled` flag.
//!
//! Reads + writes go through `jsonc-parser`'s CST so any `//` and
//! `/* */` comments the user has added to their `.jsonc` survive
//! idempotent re-runs.

use std::path::PathBuf;

use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstInputValue, CstRootNode};
use serde_json::{Value, json};

use super::shared::{
    atomic_write_file_sync,
    cst_input,
    cwd,
    has_codegraph_entry,
    home_dir,
    json_deep_equal,
    nonblank_env_path,
    parse_jsonc_object,
    read_jsonc_file,
    remove_instructions_entry,
    remove_jsonc_entry,
};
use super::types::{
    AgentTarget,
    DetectionResult,
    FileAction,
    FileWrite,
    InstallOptions,
    Location,
    TargetId,
    WriteResult,
};

fn global_config_dir() -> PathBuf {
    if cfg!(windows) {
        return nonblank_env_path("APPDATA")
            .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"))
            .join("opencode");
    }
    // XDG_CONFIG_HOME if set, else ~/.config — matches opencode's docs.
    nonblank_env_path("XDG_CONFIG_HOME")
        .unwrap_or_else(|| home_dir().join(".config"))
        .join("opencode")
}

fn config_base_dir(loc: Location) -> PathBuf {
    match loc {
        Location::Global => global_config_dir(),
        Location::Local => cwd(),
    }
}

// Pick existing .jsonc, then .json, default to .jsonc for new files.
// opencode auto-creates .jsonc on first run, so that's the dominant
// real-world case and the sensible default for greenfield installs.
fn config_path(loc: Location) -> PathBuf {
    let dir = config_base_dir(loc);
    let jsonc = dir.join("opencode.jsonc");
    let json = dir.join("opencode.json");
    if jsonc.exists() {
        return jsonc;
    }
    if json.exists() {
        return json;
    }
    jsonc
}

fn instructions_path(loc: Location) -> PathBuf {
    config_base_dir(loc).join("AGENTS.md")
}

const SCHEMA_URL: &str = "https://opencode.ai/config.json";
const SEED_CONFIG: &str = "{\n  \"$schema\": \"https://opencode.ai/config.json\"\n}\n";

fn get_opencode_server_entry() -> Value {
    json!({
        "type": "local",
        "command": ["codegraph", "serve", "--mcp"],
        "enabled": true,
    })
}

pub struct OpencodeTarget;

impl AgentTarget for OpencodeTarget {
    fn id(&self) -> TargetId {
        TargetId::Opencode
    }

    fn display_name(&self) -> &'static str {
        "opencode"
    }

    fn docs_url(&self) -> Option<&'static str> {
        Some("https://opencode.ai/docs/config")
    }

    fn supports_location(&self, _loc: Location) -> bool {
        true
    }

    fn detect(&self, loc: Location) -> DetectionResult {
        let file = config_path(loc);
        let already_configured =
            has_codegraph_entry(&parse_jsonc_object(&read_jsonc_file(&file)), "mcp");
        let installed = match loc {
            Location::Global => global_config_dir().exists(),
            Location::Local => file.exists(),
        };
        DetectionResult {
            installed,
            already_configured,
            config_path: Some(file),
        }
    }

    fn install(&self, loc: Location, _opts: &InstallOptions) -> WriteResult {
        let mut files = vec![write_mcp_entry(loc)];

        // AGENTS.md is no longer written — the codegraph usage guidance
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
        WriteResult {
            files: vec![
                remove_jsonc_entry(&config_path(loc), "mcp"),
                remove_instructions_entry(&instructions_path(loc)),
            ],
            notes: Vec::new(),
        }
    }

    fn print_config(&self, loc: Location) -> String {
        let target = config_path(loc);
        let snippet = serde_json::to_string_pretty(&json!({
            "$schema": SCHEMA_URL,
            "mcp": { "codegraph": get_opencode_server_entry() },
        }))
        .unwrap_or_default();
        format!("# Add to {}\n\n{}\n", target.display(), snippet)
    }

    fn describe_paths(&self, loc: Location) -> Vec<PathBuf> {
        vec![config_path(loc), instructions_path(loc)]
    }
}

fn write_mcp_entry(loc: Location) -> FileWrite {
    let file = config_path(loc);
    let existed = file.exists();
    let mut text = read_jsonc_file(&file);

    // Seed a minimal opencode config when the file is brand-new so
    // the result is a complete, schema-tagged file (not just a bare
    // `{ "mcp": {...} }`).
    if text.trim().is_empty() {
        text = SEED_CONFIG.to_string();
    }

    let config = parse_jsonc_object(&text);
    let after = get_opencode_server_entry();
    if config
        .get("mcp")
        .and_then(|m| m.get("codegraph"))
        .is_some_and(|before| json_deep_equal(before, &after))
    {
        return FileWrite {
            path: file,
            action: FileAction::Unchanged,
        };
    }

    // Unparseable JSONC — rebuild from the minimal seed rather than
    // corrupting the file further.
    let root = CstRootNode::parse(&text, &ParseOptions::default()).unwrap_or_else(|_| {
        CstRootNode::parse(SEED_CONFIG, &ParseOptions::default())
            .expect("seed config is valid JSONC")
    });
    let obj = root.object_value_or_set();

    // Add $schema if the user's existing file is missing it.
    if !config
        .get("$schema")
        .and_then(Value::as_str)
        .is_some_and(|schema| !schema.is_empty())
    {
        let schema = CstInputValue::String(SCHEMA_URL.to_string());
        match obj.get("$schema") {
            Some(prop) => prop.set_value(schema),
            None => {
                obj.append("$schema", schema);
            }
        }
    }

    // Surgical edit — preserves comments, formatting, and order of
    // every key we don't touch.
    let mcp = obj.object_value_or_set("mcp");
    match mcp.get("codegraph") {
        Some(prop) => prop.set_value(cst_input(&after)),
        None => {
            mcp.append("codegraph", cst_input(&after));
        }
    }
    let updated = root.to_string();
    let _ = atomic_write_file_sync(&file, &updated);

    FileWrite {
        path: file,
        action: if existed {
            FileAction::Updated
        } else {
            FileAction::Created
        },
    }
}

pub static OPENCODE_TARGET: OpencodeTarget = OpencodeTarget;
