//! `codegraph mir` and the MIR layer's part of `index`/`sync`
//! (`codegraph::mir`): rustc's control-flow graph of every Rust body. CLI
//! only.

use std::path::{Path, PathBuf};

use codegraph::CodeGraph;
use codegraph::mir::query::{LookupError, Selector, is_current, lookup};
use codegraph::mir::store::Store;
use codegraph::mir::{
    MirOptions,
    MirOutcome,
    SyncStatus,
    layer_enabled,
    mir_dir,
    mir_layer_allowed,
    off_marker,
    spawn_background_mir_sync,
};
use codegraph::sync::background::BackgroundSync;
use codegraph::types::Language;
use serde_json::{Value, json};

use super::{
    MirCommands,
    OpenOptions,
    SearchOptions,
    clack_intro,
    clack_log_info,
    clack_log_success,
    clack_log_warn,
    clack_outro,
    error_msg,
    format_duration,
    format_number,
    is_exact_symbol_match,
    is_initialized,
    process,
    refuse_foreign_index,
    resolve_project_path,
    resolve_writable_project_path,
};

pub(crate) fn print_pretty<T: serde::Serialize>(value: &T) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

pub(crate) async fn cmd_mir(command: MirCommands) {
    match command {
        MirCommands::Sync {
            path,
            quiet,
            json,
            force,
            background,
        } => cmd_sync(path.as_deref(), quiet, json, force, background),
        MirCommands::Show {
            target,
            file,
            path,
            json,
            no_refresh,
            cleanup,
        } => cmd_show(
            &target,
            file.as_deref(),
            path.as_deref(),
            json,
            !no_refresh,
            cleanup,
        ),
        MirCommands::Callers {
            target,
            file,
            path,
            depth,
            json,
            no_refresh,
        } => cmd_callers(&target, &file, path.as_deref(), depth, json, !no_refresh),
        MirCommands::Status { path, json } => cmd_status(path.as_deref(), json),
        MirCommands::Off { path } => cmd_off(path.as_deref()),
    }
}

fn initialized_or_exit(project_path: &Path, quiet: bool) {
    if !is_initialized(project_path) {
        if !quiet {
            error_msg(&format!(
                "CodeGraph not initialized in {}",
                project_path.display()
            ));
        }
        process::exit(1);
    }
}

/// The project's Rust files, from the index.
fn rust_files(project_path: &Path) -> Result<Vec<String>, String> {
    let cg = CodeGraph::open(project_path, &OpenOptions::default()).map_err(|e| e.to_string())?;
    let files = cg.rust_files().map_err(|e| e.to_string());
    cg.close();
    files
}

/// codegraph mir sync [path]
fn cmd_sync(path: Option<&str>, quiet: bool, json: bool, force: bool, background: bool) {
    let project_path =
        resolve_writable_project_path(path).unwrap_or_else(|m| refuse_foreign_index(&m, quiet));
    initialized_or_exit(&project_path, quiet);
    if !mir_layer_allowed() {
        if !quiet {
            clack_log_info("The MIR layer is off (CODEGRAPH_MIR=0)");
        }
        return;
    }
    // An explicit sync turns the layer back on after `codegraph mir off`.
    let _ = std::fs::remove_file(off_marker(&project_path));
    if background {
        let started = spawn_background_mir_sync(&project_path);
        if !quiet {
            clack_log_info(&background_message(started));
        }
        return;
    }
    let files = match rust_files(&project_path) {
        Ok(files) => files,
        Err(error) => {
            if !quiet {
                error_msg(&format!("Failed to read the index: {error}"));
            }
            process::exit(1);
        }
    };
    let mut options = MirOptions::from_env();
    options.force = force;
    if !quiet && !json {
        clack_intro("MIR layer (rustc)");
        clack_log_info(
            "Checking the workspace with the MIR driver (incremental after the first run)",
        );
    }
    let outcome = codegraph::mir::sync::sync(&project_path, &files, &options);
    if json {
        print_pretty(&outcome);
    } else if !quiet {
        print_outcome(&outcome, &project_path);
        clack_outro("Done");
    }
    if matches!(
        outcome.status,
        SyncStatus::Failed(_) | SyncStatus::NoToolchain(_)
    ) {
        process::exit(1);
    }
}

fn print_outcome(outcome: &MirOutcome, project_path: &Path) {
    let log = codegraph::mir::sync::log_path(project_path);
    match &outcome.status {
        SyncStatus::Cached => {
            clack_log_success(&format!(
                "MIR: up to date ({} bodies)",
                format_number(outcome.bodies_total as u64)
            ));
            return;
        }
        SyncStatus::Busy => {
            clack_log_info("MIR: another sync is in progress");
            return;
        }
        SyncStatus::NoToolchain(why) => {
            clack_log_warn(&format!("MIR: {why}"));
            return;
        }
        SyncStatus::Failed(why) => {
            clack_log_warn(&format!(
                "MIR: cargo failed (see {}):\n{why}",
                log.display()
            ));
            return;
        }
        SyncStatus::TimedOut => clack_log_warn(
            "MIR: cargo ran out of time (CODEGRAPH_MIR_BUDGET_MS); the crates that finished were stored",
        ),
        SyncStatus::Ran => {}
    }
    clack_log_success(&format!(
        "MIR: {} crates checked, {} files updated, {} bodies written ({} stored) in {}",
        format_number(outcome.units as u64),
        format_number(outcome.files_updated as u64),
        format_number(outcome.bodies_written as u64),
        format_number(outcome.bodies_total as u64),
        format_duration(outcome.duration_ms as i64),
    ));
    if !outcome.failed_crates.is_empty() {
        clack_log_warn(&format!(
            "  did not compile (their files keep earlier graphs): {} — see {}",
            outcome.failed_crates.join(", "),
            log.display()
        ));
    }
    if !outcome.bodies_skipped.is_empty() {
        clack_log_info(&format!(
            "  {} bodies rustc_public cannot convert yet (async closures) have no MIR graph: {}",
            outcome.bodies_skipped.len(),
            outcome
                .bodies_skipped
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if outcome.files_changed_meanwhile > 0 {
        clack_log_info(&format!(
            "  {} files changed while cargo ran: they are recompiled when asked for",
            outcome.files_changed_meanwhile
        ));
    }
}

fn background_message(started: BackgroundSync) -> String {
    match started {
        BackgroundSync::Started => {
            "MIR graphs: updating in the background (`codegraph mir status`)".into()
        }
        BackgroundSync::AlreadyRunning => "MIR layer: a sync is already in progress".into(),
        BackgroundSync::Disabled => {
            "MIR layer: background runs are off (CODEGRAPH_NO_BACKGROUND_SYNC)".into()
        }
        BackgroundSync::Unavailable => "MIR layer: could not start a background sync".into(),
    }
}

/// After `init`/`index`/`sync` of a cargo project: when files changed, a
/// detached `codegraph mir sync` brings the layer up to date (it returns at
/// once when no Rust file, manifest or toolchain changed).
pub(crate) fn after_write(project_path: &Path, changed: bool, quiet: bool, verbose: bool) {
    if !changed || !layer_enabled(project_path) {
        return;
    }
    let started = spawn_background_mir_sync(project_path);
    if !quiet && (verbose || started == BackgroundSync::Started) {
        clack_log_info(&background_message(started));
    }
}

/// A `--file` argument as a project-relative path: absolute, relative to
/// the working directory, or already project-relative.
pub(crate) fn project_relative(project_path: &Path, file: &str) -> String {
    let root = project_path
        .canonicalize()
        .unwrap_or_else(|_| project_path.to_path_buf());
    let candidates = [
        PathBuf::from(file),
        std::env::current_dir().unwrap_or_default().join(file),
    ];
    candidates
        .iter()
        .filter_map(|candidate| candidate.canonicalize().ok())
        .find_map(|canonical| {
            canonical
                .strip_prefix(&root)
                .ok()
                .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        })
        .unwrap_or_else(|| file.trim_start_matches("./").to_string())
}

/// The Rust files the index defines a function or method named `name` in.
fn indexed_files_defining(project_path: &Path, name: &str) -> Vec<String> {
    let Ok(cg) = CodeGraph::open(project_path, &OpenOptions::default()) else {
        return Vec::new();
    };
    let last = name.rsplit("::").next().unwrap_or(name);
    let mut files: Vec<String> = cg
        .search_nodes(
            last,
            Some(&SearchOptions {
                limit: Some(50),
                ..Default::default()
            }),
        )
        .unwrap_or_default()
        .into_iter()
        .filter(|hit| {
            hit.node.language == Language::Rust && is_exact_symbol_match(&hit.node.name, last)
        })
        .filter(|hit| hit.node.kind.as_str() == "function" || hit.node.kind.as_str() == "method")
        .map(|hit| hit.node.file_path)
        .collect();
    cg.close();
    files.sort();
    files.dedup();
    files
}

/// codegraph mir show <name|LINE[:COL]> [--file F]
fn cmd_show(
    target: &str,
    file: Option<&str>,
    path: Option<&str>,
    json: bool,
    refresh: bool,
    cleanup: bool,
) {
    let project_path = resolve_project_path(path);
    // A given file is compiled on demand in any cargo project; a bare name
    // is looked up in the store and the index.
    if file.is_none() {
        initialized_or_exit(&project_path, json);
    }
    let options = MirOptions::from_env();
    let selector = Selector::parse(target);
    let file = file.map(|file| project_relative(&project_path, file));
    let mut result = lookup(&project_path, file.as_deref(), &selector, &options, refresh);
    // A name the store has not seen (a function added since the last sync):
    // the index says which file defines it, and that file is compiled.
    if let (Err(LookupError::NotFound(_)), None, Selector::Name(name), true) =
        (&result, &file, &selector, refresh)
    {
        let files = indexed_files_defining(&project_path, name);
        if let [only] = files.as_slice() {
            result = lookup(&project_path, Some(only), &selector, &options, refresh);
        }
    }
    match result {
        Ok(found) if json => {
            let mut graph = found.graph;
            if let Some(refreshed) = &found.refreshed {
                graph["recompiled"] = json!(refreshed.target);
            }
            print_pretty(&graph);
        }
        Ok(found) => {
            if let Some(refreshed) = &found.refreshed {
                clack_log_info(&format!(
                    "{} changed since it was compiled: recompiled ({}, {} bodies)",
                    found.row.path,
                    refreshed.target.join(" "),
                    refreshed.bodies
                ));
            }
            print_graph(&found.graph, &found.row.path, cleanup);
        }
        Err(error) if json => {
            print_pretty(&json!({"notFound": true, "error": error, "message": error.to_string()}));
            process::exit(1);
        }
        Err(error) => {
            error_msg(&error.to_string());
            process::exit(1);
        }
    }
}

/// codegraph mir callers <name|LINE[:COL]> --file F [--depth N]
fn cmd_callers(
    target: &str,
    file: &str,
    path: Option<&str>,
    depth: u32,
    json: bool,
    refresh: bool,
) {
    let project_path = resolve_project_path(path);
    let file = project_relative(&project_path, file);
    let result = codegraph::mir::callers::callers(
        &project_path,
        &file,
        &Selector::parse(target),
        &MirOptions::from_env(),
        refresh,
        depth,
    );
    match result {
        Ok(found) if json => print_pretty(&found),
        Ok(found) => {
            println!(
                "{}  {}:{}",
                found.function, found.file_path, found.start_line
            );
            let mut depth_of = std::collections::HashMap::from([(found.id.clone(), 0usize)]);
            for caller in &found.callers {
                let level = depth_of.get(&caller.via).copied().unwrap_or(0) + 1;
                depth_of.entry(caller.id.clone()).or_insert(level);
                let dispatch = caller
                    .dispatch
                    .as_deref()
                    .map(|d| format!("  [{d}]"))
                    .unwrap_or_default();
                println!(
                    "{}{}  {}:{}  (at line {}){dispatch}",
                    "  ".repeat(level),
                    caller.name,
                    caller.file_path,
                    caller.start_line,
                    caller.line
                );
            }
            if !found.stale_files.is_empty() {
                clack_log_warn(&format!(
                    "{} files changed since they were compiled and were not read (`codegraph mir sync`)",
                    found.stale_files.len()
                ));
            }
        }
        Err(error) if json => {
            print_pretty(&json!({"notFound": true, "error": error, "message": error.to_string()}));
            process::exit(1);
        }
        Err(error) => {
            error_msg(&error.to_string());
            process::exit(1);
        }
    }
}

/// The graph as rows: `bb3  L12-14  call Store::open(..)  -> bb4, unwind bb9`.
fn print_graph(graph: &Value, path: &str, cleanup: bool) {
    let blocks = graph["blocks"].as_array().cloned().unwrap_or_default();
    println!(
        "{}  {}:{}  (rustc MIR, {} blocks)",
        graph["function"].as_str().unwrap_or(""),
        path,
        graph["line"],
        blocks.len()
    );
    for block in &blocks {
        if block["cleanup"].as_bool() == Some(true) && !cleanup {
            continue;
        }
        let lines = match block["lines"].as_array().map(Vec::as_slice) {
            Some([a, b]) if a == b => format!("L{a}"),
            Some([a, b]) => format!("L{a}-{b}"),
            _ => String::new(),
        };
        let succ: Vec<String> = block["succ"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter(|edge| cleanup || edge["label"] != "unwind")
            .map(|edge| match edge["label"].as_str().unwrap_or("") {
                "" => format!("bb{}", edge["to"]),
                label => format!("{label} bb{}", edge["to"]),
            })
            .collect();
        let arrow = if succ.is_empty() {
            String::new()
        } else {
            format!("  -> {}", succ.join(", "))
        };
        println!(
            "  bb{:<4} {:<10} {}{arrow}",
            block["id"],
            lines,
            block["label"].as_str().unwrap_or("")
        );
    }
}

/// codegraph mir status [path]
fn cmd_status(path: Option<&str>, json: bool) {
    let project_path = resolve_project_path(path);
    initialized_or_exit(&project_path, json);
    let store = match Store::open(&project_path, false) {
        Ok(Some(store)) if layer_enabled(&project_path) => store,
        Ok(_) => {
            let why = if layer_enabled(&project_path) {
                "not built yet (`codegraph mir sync` builds it)"
            } else {
                "off for this project (`codegraph mir sync` turns it on)"
            };
            if json {
                print_pretty(&json!({"enabled": false, "reason": why}));
            } else {
                clack_log_info(&format!("The MIR layer is {why}"));
            }
            return;
        }
        Err(error) => {
            error_msg(&format!("Cannot read the MIR store: {error}"));
            process::exit(1);
        }
    };
    let files = store.files().unwrap_or_default();
    let changed: Vec<&String> = files
        .keys()
        .filter(|path| !is_current(&store, &project_path, path))
        .collect();
    let synced_at = store.meta("synced_at").ok().flatten();
    let status = json!({
        "enabled": true,
        "toolchain": store.meta("toolchain").ok().flatten(),
        "driver": store.meta("driver").ok().flatten(),
        "syncedAtMs": synced_at.as_deref().and_then(|ms| ms.parse::<i64>().ok()),
        "files": files.len(),
        "filesChanged": changed.len(),
        "bodies": store.body_count().unwrap_or(0),
        "storeBytes": std::fs::metadata(codegraph::mir::store::db_path(&project_path)).map_or(0, |m| m.len()),
        "syncRunning": codegraph::deps::store::StoreLock::is_held(&mir_dir(&project_path).join("sync.lock")),
    });
    if json {
        print_pretty(&status);
        return;
    }
    clack_log_info(&format!(
        "MIR layer: {} bodies in {} files ({} changed since compiled: recompiled when asked for, or by the next sync); toolchain {}",
        format_number(status["bodies"].as_u64().unwrap_or(0)),
        format_number(files.len() as u64),
        changed.len(),
        status["toolchain"].as_str().unwrap_or("?"),
    ));
    if status["syncRunning"] == true {
        clack_log_info("A sync is running");
    }
}

/// codegraph mir off [path]
fn cmd_off(path: Option<&str>) {
    let project_path =
        resolve_writable_project_path(path).unwrap_or_else(|m| refuse_foreign_index(&m, false));
    initialized_or_exit(&project_path, false);
    let dir = mir_dir(&project_path);
    if let Err(error) = std::fs::write(off_marker(&project_path), "").and_then(|()| {
        match std::fs::remove_dir_all(&dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }) {
        error_msg(&format!("Cannot turn the MIR layer off: {error}"));
        process::exit(1);
    }
    clack_log_success(&format!(
        "The MIR layer is off for this project (removed {}; `codegraph mir sync` turns it back on)",
        dir.display()
    ));
}
