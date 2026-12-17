//! The hidden `scip sync` (`codegraph::scip`): what the installed SCIP indexers resolved,
//! settling the index's calls. CLI only.

use codegraph::scip::sync::{ScipOutcome, SyncStatus};

use super::layers::{SCIP, begin_sync, print_pretty};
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

/// codegraph scip sync [path]
pub(crate) fn cmd_scip(command: LayerCommands) {
    let LayerCommands::Sync {
        path,
        quiet,
        json,
        force,
        background,
    } = command;
    let Some((project_path, files)) = begin_sync(&SCIP, path.as_deref(), quiet, background) else {
        return;
    };
    if !quiet && !json {
        clack_intro("SCIP layer (semantic indexers)");
    }
    let outcome = codegraph::scip::sync::sync(&project_path, &files, force);
    // A store from this run or an earlier one, for files still as indexed, settles calls.
    let applied = codegraph::CodeGraph::open(&project_path)
        .and_then(|cg| cg.apply_scip_calls())
        .map_err(|error| error.to_string());
    if json {
        print_pretty(&outcome);
    } else if !quiet {
        print_outcome(&outcome);
        match &applied {
            Ok(applied) if applied.lines > 0 => clack_log_info(&format!(
                "SCIP: {} call lines take the indexer's targets ({} edges added, {} replaced)",
                format_number(applied.lines as u64),
                format_number(applied.edges_added as u64),
                format_number(applied.edges_removed as u64)
            )),
            Ok(_) => {}
            Err(why) => clack_log_warn(&format!("SCIP: calls not applied to the index: {why}")),
        }
        clack_outro("Done");
    }
    if matches!(outcome.status, SyncStatus::Failed(_)) {
        process::exit(1);
    }
}

fn print_outcome(outcome: &ScipOutcome) {
    match &outcome.status {
        SyncStatus::Cached => clack_log_success("SCIP: up to date"),
        SyncStatus::Busy => clack_log_info("SCIP: another sync is in progress"),
        SyncStatus::NoIndexer => clack_log_info(
            "SCIP: no indexer for the project's languages is installed (rust-analyzer, \
             scip-typescript, scip-python, scip-go)",
        ),
        SyncStatus::Failed(why) => clack_log_warn(&format!("SCIP: {why}")),
        SyncStatus::Ran => {
            for run in &outcome.indexers {
                match &run.error {
                    None => clack_log_success(&format!(
                        "SCIP {}: {} files, {} references in {}",
                        run.language,
                        format_number(run.documents as u64),
                        format_number(run.references as u64),
                        format_duration(run.duration_ms as i64)
                    )),
                    Some(error) => clack_log_warn(&format!("SCIP {}: {error}", run.language)),
                }
            }
        }
    }
}
