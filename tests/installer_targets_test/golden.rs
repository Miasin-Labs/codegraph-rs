use std::fmt::Write as _;

use crate::support::*;

const GOLDEN: &str = "tests/installer_targets_test/golden.txt";

/// Every target's observable output — `detect`, `print_config`,
/// `describe_paths`, the files `install` / `uninstall` leave behind and the
/// actions they report — on a fresh home and on one seeded with sibling
/// config, stale entries, and legacy leftovers. Pins installer behaviour
/// byte for byte; regenerate with `CODEGRAPH_UPDATE_GOLDEN=1`.
#[test]
fn installer_outputs_match_golden() {
    let mut out = String::new();
    for target in ALL_TARGETS {
        for location in [Location::Global, Location::Local] {
            for seeded in [false, true] {
                let env = TestEnv::new();
                let mut section = String::new();
                run_scenario(&mut section, target, location, seeded);
                let section = section
                    .replace(&env.home().display().to_string(), "<HOME>")
                    .replace(&env.cwd().display().to_string(), "<CWD>");
                out.push_str(&section);
                drop(env);
            }
        }
    }
    if env::var_os("CODEGRAPH_UPDATE_GOLDEN").is_some() {
        fs::write(GOLDEN, &out).unwrap();
    }
    let expected = fs::read_to_string(GOLDEN).unwrap();
    assert!(
        out == expected,
        "installer output drifted from {GOLDEN}; rerun with CODEGRAPH_UPDATE_GOLDEN=1 and review the diff"
    );
}

fn run_scenario(out: &mut String, target: &dyn AgentTarget, location: Location, seeded: bool) {
    let home = env::var("HOME").unwrap();
    let cwd = env::current_dir().unwrap();
    let _ = writeln!(
        out,
        "=== {} {location} {} (supported: {})",
        target.id(),
        if seeded { "seeded" } else { "fresh" },
        target.supports_location(location)
    );
    if seeded {
        seed(target, location, Path::new(&home), &cwd);
    }
    let _ = writeln!(out, "detect: {}", detection(target, location));
    let _ = writeln!(out, "paths: {:?}", target.describe_paths(location));
    let _ = writeln!(out, "print_config:\n{}", target.print_config(location));

    let options = InstallOptions {
        auto_allow: true,
        prompt_hook: seeded.then_some(true),
    };
    let first = target.install(location, &options);
    let _ = writeln!(out, "install: {}", actions(&first.files));
    let _ = writeln!(out, "notes: {:?}", first.notes);
    snapshot(out, Path::new(&home), &cwd);
    let _ = writeln!(
        out,
        "reinstall: {}",
        actions(&target.install(location, &options).files)
    );
    let _ = writeln!(out, "detect: {}", detection(target, location));

    let removed = target.uninstall(location);
    let _ = writeln!(out, "uninstall: {}", actions(&removed.files));
    let _ = writeln!(out, "notes: {:?}", removed.notes);
    snapshot(out, Path::new(&home), &cwd);
}

fn seed(target: &dyn AgentTarget, location: Location, home: &Path, cwd: &Path) {
    let stale = json!({ "command": "old" });
    let config = json!({
        "keep": 1,
        "mcpServers": { "other": { "command": "x" }, "codegraph": stale },
        "servers": { "other": { "command": "x" }, "codegraph": stale },
        "mcp": { "other": { "type": "local", "command": ["x"] }, "codegraph": stale },
        "permissions": { "allow": ["Bash(ls)"] },
        "hooks": { "Stop": [{ "hooks": [
            { "type": "command", "command": "codegraph sync-if-dirty" },
            { "type": "command", "command": "other" },
        ] }] },
    });
    for path in target.describe_paths(location) {
        let content = match path.extension().and_then(|e| e.to_str()) {
            Some("json") => pretty(&config),
            Some("jsonc") => format!("// user comment\n{}", pretty(&config)),
            Some("md" | "mdc") => format!("user notes\n\n{LEGACY_BLOCK}\n"),
            Some("toml") => "[other]\nx = 1\n".to_string(),
            Some("yaml") => "model: x\nmcp_servers:\n  other:\n    command: y\n".to_string(),
            _ => continue,
        };
        write(&path, &content);
    }
    let legacy = pretty(&json!({ "mcpServers": { "codegraph": stale, "other": {} } }));
    write(&cwd.join(".claude.json"), &legacy);
    write(&home.join(".gemini/antigravity/mcp_config.json"), &legacy);
    write(&home.join(".gemini/config/.migrated"), "");
}

fn detection(target: &dyn AgentTarget, location: Location) -> String {
    let d = target.detect(location);
    format!(
        "installed={} configured={} path={:?}",
        d.installed, d.already_configured, d.config_path
    )
}

fn actions(files: &[codegraph::installer::targets::FileWrite]) -> String {
    files
        .iter()
        .map(|f| format!("{}={}", f.path.display(), f.action.as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

fn snapshot(out: &mut String, home: &Path, cwd: &Path) {
    let mut files = list_all_files(home);
    files.extend(list_all_files(cwd));
    files.sort();
    for file in files {
        let _ = writeln!(out, "--- {}\n{}", file.display(), read(&file));
    }
}
