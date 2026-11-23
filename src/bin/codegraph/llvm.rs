//! The hidden `llvm sync` (`codegraph::llvm`): clang's LLVM IR graph and calls of every C and C++
//! function of the project. CLI only.

use codegraph::llvm::sync::LlvmOptions;
use codegraph::llvm::{LlvmOutcome, SyncStatus};

use super::layers::{LLVM, begin_sync, print_pretty};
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

/// codegraph llvm sync [path]
pub(crate) fn cmd_llvm(command: LayerCommands) {
    let LayerCommands::Sync {
        path,
        quiet,
        json,
        force,
        background,
    } = command;
    let Some((project_path, files)) = begin_sync(&LLVM, path.as_deref(), quiet, background) else {
        return;
    };
    let mut options = LlvmOptions::from_env();
    options.force = force;
    if !quiet && !json {
        clack_intro("LLVM layer (clang)");
        if !files.is_empty() {
            clack_log_info(&format!(
                "Compiling changed translation units, {} at a time",
                options.jobs
            ));
        }
    }
    let outcome = codegraph::llvm::sync::sync(&project_path, &files, &options);
    if json {
        print_pretty(&outcome);
    } else if !quiet {
        print_outcome(&outcome);
        clack_outro("Done");
    }
    if matches!(
        outcome.status,
        SyncStatus::Failed(_) | SyncStatus::NoToolchain(_)
    ) {
        process::exit(1);
    }
}

fn print_outcome(outcome: &LlvmOutcome) {
    match &outcome.status {
        SyncStatus::Cached => clack_log_success(&format!(
            "LLVM: up to date ({} units, {} bodies)",
            format_number(outcome.units as u64),
            format_number(outcome.bodies_total as u64)
        )),
        SyncStatus::Busy => clack_log_info("LLVM: another sync is in progress"),
        SyncStatus::NoToolchain(why) => clack_log_warn(&format!("LLVM: {why}")),
        SyncStatus::NothingToCompile(why) => {
            clack_log_info(&format!("LLVM: nothing to compile: {why}"));
        }
        SyncStatus::Failed(why) => clack_log_warn(&format!("LLVM: {why}")),
        SyncStatus::TimedOut | SyncStatus::Ran => {
            if outcome.status == SyncStatus::TimedOut {
                clack_log_warn(
                    "LLVM: the sync ran out of time (CODEGRAPH_LLVM_BUDGET_MS); the units that finished were stored",
                );
            }
            clack_log_success(&format!(
                "LLVM: {} of {} units compiled, {} bodies written ({} stored, {} calls) in {}",
                format_number(outcome.compiled.len() as u64),
                format_number(outcome.units as u64),
                format_number(outcome.bodies_written as u64),
                format_number(outcome.bodies_total as u64),
                format_number(outcome.calls_total as u64),
                format_duration(outcome.duration_ms as i64),
            ));
        }
    }
    if !outcome.failed.is_empty() {
        let shown: Vec<String> = outcome
            .failed
            .iter()
            .take(5)
            .map(|unit| format!("  {}: {}", unit.path, unit.error))
            .collect();
        clack_log_warn(&format!(
            "{} units do not compile (they keep their earlier rows; `llvm_units` lists them):\n{}",
            outcome.failed.len(),
            shown.join("\n")
        ));
    }
}
