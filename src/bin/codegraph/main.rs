//! `codegraph`: build a project's code graph (`init`, `index`, `sync`) and
//! read it with SQL (`sql`).

use std::cell::{Cell, RefCell};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;

use clap::{Args, Parser, Subcommand};
use codegraph::directory::is_initialized;
use codegraph::ui::{IndexProgress as UiIndexProgress, create_shimmer_progress, get_glyphs};
use codegraph::utils::lexical_resolve;
use codegraph::{CodeGraph, ExtractionError, IndexOptions, IndexProgress, IndexResult, Severity};

mod cli;
mod index;
mod layers;
mod llvm;
mod mir;
mod output;
mod path;
mod scip;

use cli::{Cli, Commands, LayerCommands};
use index::{cmd_index, cmd_init, cmd_query, cmd_sync};
use output::{
    DIM,
    RESET,
    clack_intro,
    clack_log_error,
    clack_log_info,
    clack_log_success,
    clack_log_warn,
    clack_outro,
    error_msg,
    format_duration,
    format_number,
    info,
    print_index_result,
    run_index_all,
};
use path::{
    announce_seed,
    refuse_foreign_index,
    resolve_absolute,
    resolve_index_path,
    resolve_project_path,
    resolve_writable_project_path,
    seed_if_linked_worktree,
};

/// Parse the command line, then run it on one multi-thread Tokio runtime.
pub(crate) fn main() {
    let argv: Vec<String> = std::env::args().collect();
    // The bare version string; clap's own `--version` would prefix the name.
    if argv.len() == 2 && matches!(argv[1].as_str(), "--version" | "-V") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            use clap::error::ErrorKind;
            let code = match err.kind() {
                ErrorKind::DisplayHelp
                | ErrorKind::DisplayVersion
                | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => 0,
                // Usage errors exit 1 (clap's default is 2).
                _ => 1,
            };
            let _ = err.print();
            process::exit(code);
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("Failed to start the async runtime: {err}");
            process::exit(1);
        }
    };
    runtime.block_on(run(cli));
}

async fn run(cli: Cli) {
    match cli.command {
        Commands::Init(cli::InitArgs {
            path,
            force,
            verbose,
        }) => cmd_init(path.as_deref(), force, verbose).await,
        Commands::Index(cli::IndexArgs {
            path,
            force,
            quiet,
            verbose,
        }) => cmd_index(path.as_deref(), force, quiet, verbose).await,
        Commands::Sync(cli::SyncArgs { path, quiet }) => cmd_sync(path.as_deref(), quiet).await,
        Commands::Sql(cli::SqlArgs {
            sql,
            path,
            limit,
            timeout,
            no_sync,
            json,
        }) => cmd_query(&sql, path.as_deref(), limit, timeout, !no_sync, json).await,
        Commands::Mir { command } => mir::cmd_mir(command),
        Commands::Llvm { command } => llvm::cmd_llvm(command),
        Commands::Scip { command } => scip::cmd_scip(command),
    }
}
