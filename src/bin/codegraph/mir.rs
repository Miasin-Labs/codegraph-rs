//! The MIR layer's part of `index`/`sync` and the hidden `mir sync`
//! (`codegraph::mir`): rustc's control-flow graph of every Rust body. CLI
//! only.

use std::path::Path;

use codegraph::CodeGraph;
use codegraph::mir::{
    MirOptions,
    MirOutcome,
    SyncStatus,
    layer_enabled,
    mir_layer_allowed,
    off_marker,
    spawn_background_mir_sync,
};
use codegraph::sync::background::BackgroundSync;

use super::{
    MirCommands,
    clack_intro,
    clack_log_info,
    clack_log_success,
    clack_log_warn,
    clack_outro,
    error_msg,
    format_duration,
    format_number,
    is_initialized,
    process,
    refuse_foreign_index,
    resolve_writable_project_path,
};

pub(crate) fn print_pretty<T: serde::Serialize>(value: &T) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

pub(crate) fn cmd_mir(command: MirCommands) {
    let MirCommands::Sync {
        path,
        quiet,
        json,
        force,
        background,
    } = command;
    cmd_sync(path.as_deref(), quiet, json, force, background);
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
    let cg = CodeGraph::open(project_path).map_err(|e| e.to_string())?;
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
    // An explicit sync turns the layer back on: it removes `.codegraph/mir.off`.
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
        if !files.is_empty() {
            clack_log_info(
                "Checking the workspace with the MIR driver (incremental after the first run)",
            );
        }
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
        SyncStatus::NothingToCompile(why) => {
            clack_log_info(&format!("MIR: nothing to compile: {why}"));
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
        BackgroundSync::Started => "MIR graphs: updating in the background".into(),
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
