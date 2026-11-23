//! CodeGraph CLI
//!
//! Command-line interface for CodeGraph code intelligence.
//!
//! Usage:
//!   codegraph                    Run interactive installer (when no args)
//!   codegraph install            Run interactive installer
//!   codegraph uninstall          Remove CodeGraph from your agents
//!   codegraph init [path]        Initialize CodeGraph in a project
//!   codegraph uninit [path]      Remove CodeGraph from a project
//!   codegraph index [path]       Index all files in the project
//!   codegraph sync [path]        Sync changes since last index
//!   codegraph status [path]      Show index status
//!   codegraph query <search>     Search for symbols
//!   codegraph explore <query...> Explore symbols and call paths
//!   codegraph node [name]        Show a symbol or read an indexed file
//!   codegraph files [options]    Show project file structure
//!   codegraph callers <symbol>   Find what calls a function/method
//!   codegraph callees <symbol>   Find what a function/method calls
//!   codegraph impact <symbol>    Analyze what code is affected by changing a symbol
//!   codegraph affected [files]   Find test files affected by changes
//!   codegraph context <task>     Build ready-to-inject context for a task
//!                                (--budget <tokens>, --strategy classic|analysis)
//!   codegraph analyze <cmd>      Analysis engine over the bridged index
//!                                (query, complexity, communities, dominators,
//!                                slice, cycles, impact, taint, co-change,
//!                                coverage, validate, traits, centrality,
//!                                critical, export, types, generics,
//!                                boundaries, capabilities, schema, stats,
//!                                cfg, dataflow)
//!   codegraph projects [cmd]     The atlas of indexed projects
//!                                (list, show, links, scan, prune, graph,
//!                                register)
//!   codegraph serve --mcp        Run as an MCP server over stdio
//!   codegraph daemon             List or stop background daemons
//!   codegraph version            Print the installed version
//!   codegraph unlock [path]      Remove a stale lock file

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process;

use clap::{Args, Parser, Subcommand};
use codegraph::analysis_bridge::{
    BridgeOptions,
    BridgeResult,
    build_analysis_graph_cached,
    build_analysis_graph_cached_with_options,
    compute_index_fingerprint,
    load_auto_base_snapshot,
    load_explicit_base_snapshot,
    store_complexity_sidecar,
};
use codegraph::analyze::SliceDirection;
use codegraph::context_analysis::{self, AnalysisContextOptions};
use codegraph::db::{DatabaseConnection, QueryBuilder, get_database_path};
use codegraph::directory::{get_codegraph_dir, is_initialized};
use codegraph::installer::targets::{Location, get_target, list_target_ids};
use codegraph::installer::{
    RunInstallerOptions,
    RunUninstallerOptions,
    offer_watch_fallback,
    run_installer,
    run_installer_with_options,
    run_uninstaller,
};
use codegraph::sync::{
    DEFAULT_SYNC_HOOKS,
    detect_worktree_index_mismatch,
    remove_git_sync_hook,
    worktree_mismatch_warning,
};
use codegraph::telemetry::Telemetry;
use codegraph::ui::{IndexProgress as UiIndexProgress, create_shimmer_progress, get_glyphs};
use codegraph::utils::lexical_resolve;
use codegraph::{
    BuildContextOptions,
    CodeGraph,
    ContextFormat,
    ExtractionError,
    FileRecord,
    IndexOptions,
    IndexProgress,
    IndexResult,
    MCPServer,
    NodeKind,
    OpenOptions,
    SearchOptions,
    Severity,
    TaskInput,
    analyze as analysis_reports,
    analyze_ir,
};
use codegraph_analysis::nodes::NodeId as ANodeId;

mod analyze;
mod beliefs;
mod cli;
mod compiler;
mod context;
mod deps;
mod files;
mod findings;
mod flow;
mod graph;
mod history;
mod index;
mod install;
mod llvm;
mod mir;
mod models;
mod output;
mod path;
mod projects;
mod serve;
mod tool_commands;

use analyze::{bridge_project_with_options, cmd_analyze, print_json};
use cli::{
    AnalyzeCommands,
    Cli,
    Commands,
    DepsCommands,
    FindingsCommands,
    HistoryCommands,
    LlvmCommands,
    MirCommands,
    ModelsCommands,
    ProjectsCommands,
};
use context::cmd_context;
use deps::cmd_deps;
use files::cmd_files;
use graph::{CallDirection, cmd_affected, cmd_call_graph, cmd_impact, is_exact_symbol_match};
use history::cmd_history;
use index::{
    cmd_index,
    cmd_init,
    cmd_query,
    cmd_resolve_bench,
    cmd_status,
    cmd_sync,
    cmd_uninit,
    cmd_unlock,
};
use install::{cmd_install, cmd_uninstall};
use output::{
    DIM,
    RESET,
    blue,
    bold,
    clack_intro,
    clack_log_error,
    clack_log_info,
    clack_log_success,
    clack_log_warn,
    clack_outro,
    cyan,
    dim,
    error_msg,
    format_duration,
    format_number,
    green,
    info,
    iso_from_epoch_ms,
    print_index_result,
    red,
    run_index_all,
    success,
    warn,
    white,
    yellow,
};
use path::{
    refuse_foreign_index,
    resolve_absolute,
    resolve_index_path,
    resolve_project_path,
    resolve_project_path_quiet,
    resolve_serve_path,
    resolve_writable_project_path,
};
use serve::cmd_serve;
use tool_commands::{
    cmd_daemon,
    cmd_explore,
    cmd_node,
    cmd_prompt_hook,
    cmd_telemetry,
    cmd_upgrade,
};

fn record_command_telemetry(command: &Commands) {
    if std::env::var_os("CODEGRAPH_DAEMON_INTERNAL").is_some() {
        return;
    }
    let name = match command {
        Commands::Init(cli::InitArgs { .. }) => "init",
        Commands::Uninit(cli::UninitArgs { .. }) => "uninit",
        Commands::Index(cli::IndexArgs { .. }) => "index",
        Commands::Sync(cli::SyncArgs { .. }) => "sync",
        Commands::CompilerSync(cli::CompilerSyncArgs { .. }) => "compiler-sync",
        Commands::Status(cli::StatusArgs { .. }) => "status",
        Commands::Query(cli::QueryArgs { .. }) => "query",
        Commands::Explore(cli::ExploreArgs { .. }) => "explore",
        Commands::Node(cli::NodeArgs { .. }) => "node",
        Commands::Files(cli::FilesArgs { .. }) => "files",
        Commands::Serve(cli::ServeArgs { .. }) => "serve",
        Commands::Daemon(cli::DaemonArgs { .. }) => "daemon",
        Commands::Unlock(cli::UnlockArgs { .. }) => "unlock",
        Commands::ResolveBench(cli::ResolveBenchArgs { .. }) => "resolve-bench",
        Commands::Callers(cli::CallersArgs { .. }) => "callers",
        Commands::Callees(cli::CalleesArgs { .. }) => "callees",
        Commands::Impact(cli::ImpactArgs { .. }) => "impact",
        Commands::Affected(cli::AffectedArgs { .. }) => "affected",
        Commands::Context(cli::ContextArgs { .. }) => "context",
        Commands::Analyze { .. } => "analyze",
        Commands::History { .. } => "history",
        Commands::Projects { .. } => "projects",
        Commands::Findings { .. } => "findings",
        Commands::Deps { .. } => "deps",
        Commands::Flow(..) => "flow",
        Commands::Mir { .. } => "mir",
        Commands::Llvm { .. } => "llvm",
        Commands::Models { .. } => "models",
        Commands::Upgrade(cli::UpgradeArgs { .. }) => "upgrade",
        Commands::PromptHook => "prompt-hook",
        Commands::Version => "version",
        Commands::Telemetry(cli::TelemetryArgs { .. })
        | Commands::Install(cli::InstallArgs { .. })
        | Commands::Uninstall(cli::UninstallArgs { .. }) => {
            return;
        }
    };
    let telemetry = Telemetry::default();
    telemetry.record_usage("cli_command", name, true);
    if matches!(
        name,
        "init" | "uninit" | "index" | "sync" | "compiler-sync" | "upgrade"
    ) {
        telemetry.flush();
    }
}

/// Parse the command line, then run it on one multi-thread Tokio runtime.
/// Process-wide setup that writes the environment happens here, before the
/// runtime starts any thread.
pub(crate) fn main() {
    let argv: Vec<String> = std::env::args().collect();

    // No arguments: run the installer.
    if argv.len() == 1 {
        if let Err(err) = run_installer() {
            eprintln!("Installation failed: {err}");
            process::exit(1);
        }
        return;
    }

    // Print the bare version string; clap's own `--version` would prefix the
    // binary name.
    if argv.len() == 2 && matches!(argv[1].as_str(), "--version" | "-V" | "-v" | "-version") {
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

    if let Commands::Serve(cli::ServeArgs { no_watch: true, .. }) = &cli.command {
        // The watcher (in this process and in any it starts) honours
        // CODEGRAPH_NO_WATCH.
        // SAFETY: no other thread exists yet; the runtime is built below.
        unsafe { std::env::set_var("CODEGRAPH_NO_WATCH", "1") };
    }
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
    record_command_telemetry(&cli.command);

    match cli.command {
        Commands::Init(cli::InitArgs {
            path,
            force,
            verbose,
        }) => cmd_init(path.as_deref(), force, verbose).await,
        Commands::Uninit(cli::UninitArgs { path, force }) => cmd_uninit(path.as_deref(), force),
        Commands::Index(cli::IndexArgs {
            path,
            force,
            quiet,
            verbose,
            compiler,
        }) => cmd_index(path.as_deref(), force, quiet, verbose, compiler).await,
        Commands::CompilerSync(cli::CompilerSyncArgs {
            path,
            quiet,
            verbose,
            json,
            force,
            cached,
            background,
            dump,
        }) => {
            compiler::cmd_compiler_sync(compiler::CompilerSyncArgs {
                path,
                quiet,
                verbose,
                json,
                force,
                cached,
                background,
                dump,
            })
            .await
        }
        Commands::Sync(cli::SyncArgs { path, quiet }) => cmd_sync(path.as_deref(), quiet).await,
        Commands::Status(cli::StatusArgs { path, json }) => cmd_status(path.as_deref(), json),
        Commands::Query(cli::QueryArgs {
            search,
            path,
            limit,
            kind,
            json,
        }) => cmd_query(&search, path.as_deref(), limit, kind.as_deref(), json),
        Commands::Explore(cli::ExploreArgs {
            query,
            path,
            max_files,
        }) => cmd_explore(&query, path.as_deref(), max_files),
        Commands::Node(cli::NodeArgs {
            name,
            path,
            file,
            offset,
            limit,
            symbols_only,
            graph,
        }) => cmd_node(
            name.as_deref(),
            path.as_deref(),
            file.as_deref(),
            offset,
            limit,
            symbols_only,
            graph.as_deref(),
        ),
        Commands::Files(cli::FilesArgs {
            path,
            filter,
            pattern,
            format,
            max_depth,
            no_metadata,
            json,
        }) => cmd_files(
            path.as_deref(),
            filter.as_deref(),
            pattern.as_deref(),
            &format,
            max_depth,
            !no_metadata,
            json,
        ),
        Commands::Serve(cli::ServeArgs { path, mcp, .. }) => cmd_serve(path.as_deref(), mcp).await,
        Commands::Daemon(cli::DaemonArgs {
            path,
            stop,
            all,
            json,
        }) => cmd_daemon(path.as_deref(), stop, all, json),
        Commands::Unlock(cli::UnlockArgs { path }) => cmd_unlock(path.as_deref()),
        Commands::ResolveBench(cli::ResolveBenchArgs { path, limit }) => {
            cmd_resolve_bench(path.as_deref(), limit).await
        }
        Commands::Callers(cli::CallersArgs {
            symbol,
            path,
            file,
            limit,
            depth,
            json,
        }) => cmd_call_graph(
            CallDirection::Callers,
            &symbol,
            path.as_deref(),
            file.as_deref(),
            limit,
            depth,
            json,
        ),
        Commands::Callees(cli::CalleesArgs {
            symbol,
            path,
            file,
            limit,
            depth,
            json,
        }) => cmd_call_graph(
            CallDirection::Callees,
            &symbol,
            path.as_deref(),
            file.as_deref(),
            limit,
            depth,
            json,
        ),
        Commands::Impact(cli::ImpactArgs {
            symbol,
            path,
            file,
            depth,
            json,
        }) => cmd_impact(&symbol, path.as_deref(), file.as_deref(), depth, json),
        Commands::Affected(cli::AffectedArgs {
            files,
            path,
            stdin,
            depth,
            filter,
            json,
            quiet,
        }) => cmd_affected(
            files,
            path.as_deref(),
            stdin,
            depth,
            filter.as_deref(),
            json,
            quiet,
        ),
        Commands::Context(cli::ContextArgs {
            task,
            path,
            budget,
            strategy,
            fields,
            json,
            verbose,
        }) => cmd_context(
            &task,
            path.as_deref(),
            budget,
            &strategy,
            fields,
            json,
            verbose,
        ),
        Commands::Analyze { command } => cmd_analyze(command),
        Commands::History { command } => cmd_history(command),
        Commands::Projects { command, json } => projects::cmd_projects(command, json),
        Commands::Findings { command, json } => findings::cmd_findings(command, json),
        Commands::Deps { command } => cmd_deps(command).await,
        Commands::Flow(args) => flow::cmd_flow(&args),
        Commands::Mir { command } => mir::cmd_mir(command).await,
        Commands::Llvm { command } => llvm::cmd_llvm(command),
        Commands::Models { command } => models::cmd_models(command),
        Commands::Telemetry(cli::TelemetryArgs { action }) => cmd_telemetry(action.as_deref()),
        Commands::Upgrade(cli::UpgradeArgs {
            version,
            check,
            force,
        }) => cmd_upgrade(version.as_deref(), check, force),
        Commands::PromptHook => cmd_prompt_hook(),
        Commands::Version => println!("{}", env!("CARGO_PKG_VERSION")),
        Commands::Install(cli::InstallArgs {
            target,
            location,
            yes,
            no_permissions,
            print_config,
        }) => cmd_install(target, location, yes, no_permissions, print_config),
        Commands::Uninstall(cli::UninstallArgs {
            target,
            location,
            yes,
        }) => cmd_uninstall(target, location, yes),
    }
}
