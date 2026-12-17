//! The hidden `mir sync` (`codegraph::mir`): rustc's control-flow graph of every Rust body. CLI
//! only.

use std::path::Path;

use codegraph::mir::{MirOptions, MirOutcome, SyncStatus};

use super::layers::{MIR, begin_sync, print_pretty};
use super::{
    LayerCommands,
    clack_intro,
    clack_log_info,
    clack_log_success,
    clack_log_warn,
    clack_outro,
    format_duration,
    format_number,
    process,
};

/// codegraph mir sync [path]
pub(crate) fn cmd_mir(command: LayerCommands) {
    let LayerCommands::Sync {
        path,
        quiet,
        json,
        force,
        background,
    } = command;
    let Some((project_path, files)) = begin_sync(&MIR, path.as_deref(), quiet, background) else {
        return;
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
    // Whatever this run compiled (or an earlier one, still current) settles the index's Rust
    // calls: rustc's targets over the name rules'.
    let applied = codegraph::CodeGraph::open(&project_path)
        .and_then(|cg| cg.apply_mir_calls())
        .map_err(|error| error.to_string());
    if !quiet && !json {
        match &applied {
            Ok(applied) if applied.lines > 0 => clack_log_info(&format!(
                "MIR: {} call lines take rustc's targets ({} edges added, {} replaced)",
                format_number(applied.lines as u64),
                format_number(applied.edges_added as u64),
                format_number(applied.edges_removed as u64)
            )),
            Ok(_) => {}
            Err(why) => clack_log_warn(&format!("MIR: calls not applied to the index: {why}")),
        }
    }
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
