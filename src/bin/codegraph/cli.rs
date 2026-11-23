use super::{Args, Parser, Subcommand};

mod analyze;
mod deps;
mod findings;
mod history;
mod llvm;
mod mir;
mod models;
mod projects;

pub(crate) use analyze::*;
pub(crate) use deps::{BeliefsCommands, DepsCommands};
pub(crate) use findings::FindingsCommands;
pub(crate) use history::HistoryCommands;
pub(crate) use llvm::LlvmCommands;
pub(crate) use mir::MirCommands;
pub(crate) use models::ModelsCommands;
pub(crate) use projects::ProjectsCommands;

/// Parser for a whole number; values outside `min..=max` are clamped into it.
fn clamped<T>(
    min: T,
    max: T,
) -> impl Fn(&str) -> Result<T, std::num::ParseIntError> + Clone + Send + Sync + 'static
where
    T: std::str::FromStr<Err = std::num::ParseIntError> + Ord + Copy + Send + Sync + 'static,
{
    move |value| value.parse::<T>().map(|n| n.clamp(min, max))
}

#[derive(Parser)]
#[command(
    name = "codegraph",
    about = "Code intelligence and knowledge graph for any codebase",
    version
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Commands,
}

#[derive(Subcommand)]
pub(crate) enum Commands {
    /// Initialize CodeGraph in a project directory and build the initial index
    Init(InitArgs),
    /// Remove CodeGraph from a project (deletes .codegraph/ directory)
    Uninit(UninitArgs),
    /// Index all files in the project
    Index(IndexArgs),
    /// Verify, correct and extend the Rust graph with rust-analyzer's SCIP
    /// index (compiler-resolved calls, trait impls, macro-generated items)
    #[command(name = "compiler-sync")]
    CompilerSync(CompilerSyncArgs),
    /// Sync changes since last index
    Sync(SyncArgs),
    /// Show index status and statistics
    Status(StatusArgs),
    /// Read-only SQL over the index: symbols, calls, files, rustc's MIR facts, control flow
    Query(QueryArgs),
    /// Explore an area: relevant symbol source and call paths in one response
    Explore(ExploreArgs),
    /// Show one symbol with source/trail, or read one indexed file
    Node(NodeArgs),
    /// Show project file structure from the index
    Files(FilesArgs),
    /// Start CodeGraph as an MCP server for AI assistants
    Serve(ServeArgs),
    /// List or stop CodeGraph background daemons
    #[command(visible_alias = "daemons")]
    Daemon(DaemonArgs),
    /// Remove a stale lock file that is blocking indexing
    Unlock(UnlockArgs),
    /// Benchmark the reference-resolution pass (dry run, no writes)
    #[command(hide = true, name = "resolve-bench")]
    ResolveBench(ResolveBenchArgs),
    /// Find all functions/methods that call a specific symbol
    Callers(CallersArgs),
    /// Find all functions/methods that a specific symbol calls
    Callees(CalleesArgs),
    /// Analyze what code is affected by changing a symbol
    Impact(ImpactArgs),
    /// Find test files affected by changed source files
    Affected(AffectedArgs),
    /// Build ready-to-inject context for a task description
    Context(ContextArgs),
    /// Run analysis-engine queries over the indexed project graph
    Analyze {
        #[command(subcommand)]
        command: AnalyzeCommands,
    },
    /// Install codegraph MCP server into one or more supported agents
    Install(InstallArgs),
    /// Remove codegraph from one or more supported agents
    Uninstall(UninstallArgs),
    /// Tool-call history: ingest agent logs, query usage (hot files/tools, co-access)
    History {
        #[command(subcommand)]
        command: HistoryCommands,
    },
    /// The atlas of indexed projects: list, show, links, scan, prune, graph
    Projects {
        #[command(subcommand)]
        command: Option<ProjectsCommands>,
        /// Output as JSON
        #[arg(short = 'j', long, global = true)]
        json: bool,
    },
    /// Verdicts on rule findings (judge, list, stats): later sweeps hide
    /// false positives, and each rule's precision comes from them
    Findings {
        #[command(subcommand)]
        command: FindingsCommands,
        /// Output as JSON
        #[arg(short = 'j', long, global = true)]
        json: bool,
    },
    /// Shared dependency graphs: one shard per dependency version, reused
    /// by every project that pins it (list, status, record, build, gc, show)
    Deps {
        #[command(subcommand)]
        command: DepsCommands,
    },
    /// One function's control-flow graph in source terms: rustc's MIR for
    /// Rust, LLVM IR for C/C++ (clang with the file's compile command), else
    /// the syntax graph (its header says why)
    Flow(FlowArgs),
    /// rustc's MIR control-flow graph of every Rust function, closure and
    /// async block (sync, show, status, off)
    Mir {
        #[command(subcommand)]
        command: MirCommands,
    },
    /// Graphs from LLVM IR: a C/C++ function's control flow, a Rust
    /// crate's unguarded recursion (show, recursion)
    Llvm {
        #[command(subcommand)]
        command: LlvmCommands,
    },
    /// Library models for taint, imported from CodeQL's Models-as-Data
    /// (import-codeql, list, stats, match)
    Models {
        #[command(subcommand)]
        command: ModelsCommands,
    },
    /// Show or change anonymous usage telemetry (status, on, off)
    Telemetry(TelemetryArgs),
    /// Update CodeGraph to the latest release (or a specific version)
    Upgrade(UpgradeArgs),
    /// Claude UserPromptSubmit hook entry point
    #[command(hide = true, name = "prompt-hook")]
    PromptHook,
    /// Print the installed CodeGraph version
    Version,
}

#[derive(Args)]
pub(crate) struct InitArgs {
    #[arg(value_name = "path")]
    pub(crate) path: Option<String>,
    /// Initialize even when the path is HOME or a filesystem root
    #[arg(short = 'f', long)]
    pub(crate) force: bool,
    /// Show detailed worker lifecycle and memory info
    #[arg(short = 'v', long)]
    pub(crate) verbose: bool,
}

#[derive(Args)]
pub(crate) struct UninitArgs {
    #[arg(value_name = "path")]
    pub(crate) path: Option<String>,
    /// Skip confirmation prompt
    #[arg(short = 'f', long)]
    pub(crate) force: bool,
}

#[derive(Args)]
pub(crate) struct IndexArgs {
    #[arg(value_name = "path")]
    pub(crate) path: Option<String>,
    /// Force full re-index even if already indexed
    #[arg(short = 'f', long)]
    pub(crate) force: bool,
    /// Suppress progress output
    #[arg(short = 'q', long)]
    pub(crate) quiet: bool,
    /// Show detailed worker lifecycle and memory info
    #[arg(short = 'v', long)]
    pub(crate) verbose: bool,
    /// Then verify and extend the Rust graph with rust-analyzer (turns
    /// the compiler layer on; see `compiler-sync`)
    #[arg(long)]
    pub(crate) compiler: bool,
}

#[derive(Args)]
pub(crate) struct CompilerSyncArgs {
    #[arg(value_name = "path")]
    pub(crate) path: Option<String>,
    /// Suppress output
    #[arg(short = 'q', long)]
    pub(crate) quiet: bool,
    /// Show every verdict count and samples of each
    #[arg(short = 'v', long)]
    pub(crate) verbose: bool,
    /// Output the outcome as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
    /// Run rust-analyzer even when the cached index is current
    #[arg(long)]
    pub(crate) force: bool,
    /// Apply the cached index only (never run rust-analyzer)
    #[arg(long)]
    pub(crate) cached: bool,
    /// Start the run detached and return
    #[arg(long)]
    pub(crate) background: bool,
    /// Write every verdict to this file as JSON lines
    #[arg(long, value_name = "file", hide = true)]
    pub(crate) dump: Option<String>,
}

#[derive(Args)]
pub(crate) struct SyncArgs {
    #[arg(value_name = "path")]
    pub(crate) path: Option<String>,
    /// Suppress output (for git hooks)
    #[arg(short = 'q', long)]
    pub(crate) quiet: bool,
}

#[derive(Args)]
pub(crate) struct StatusArgs {
    #[arg(value_name = "path")]
    pub(crate) path: Option<String>,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct QueryArgs {
    /// One read-only SQL statement (SQLite): tables nodes, edges, files,
    /// unresolved_refs, external_edges; views calls, mir_bodies, mir_calls;
    /// functions file_text(), flow(), mir_graph()
    #[arg(value_name = "sql", allow_hyphen_values = true)]
    pub(crate) sql: String,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// At most this many rows
    #[arg(short = 'l', long, value_name = "number", default_value = "1000")]
    pub(crate) limit: usize,
    /// Stop the statement after this many seconds
    #[arg(long, value_name = "seconds", default_value = "60")]
    pub(crate) timeout: u64,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct ExploreArgs {
    #[arg(value_name = "query", required = true, num_args = 1..)]
    pub(crate) query: Vec<String>,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Maximum number of files to include source from
    #[arg(long = "max-files", value_name = "number")]
    pub(crate) max_files: Option<u64>,
}

#[derive(Args)]
pub(crate) struct NodeArgs {
    #[arg(value_name = "name")]
    pub(crate) name: Option<String>,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Read this file, or disambiguate a symbol to this file
    #[arg(short = 'f', long, value_name = "file")]
    pub(crate) file: Option<String>,
    /// File mode: 1-based start line
    #[arg(long, value_name = "number")]
    pub(crate) offset: Option<u64>,
    /// File mode: maximum number of lines
    #[arg(long, value_name = "number")]
    pub(crate) limit: Option<u64>,
    /// File mode: print only the symbol map and dependents
    #[arg(long = "symbols-only")]
    pub(crate) symbols_only: bool,
    /// The dependency (`serde_json`, `serde_json@1.0.150`) or linked
    /// project a bare symbol name lives in
    #[arg(short = 'g', long, value_name = "graph")]
    pub(crate) graph: Option<String>,
}

#[derive(Args)]
pub(crate) struct FilesArgs {
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Filter to files under this directory
    #[arg(long, value_name = "dir")]
    pub(crate) filter: Option<String>,
    /// Filter files matching this glob pattern
    #[arg(long, value_name = "glob")]
    pub(crate) pattern: Option<String>,
    /// Output format
    #[arg(long, value_name = "format", default_value = "tree", value_parser = ["tree", "flat", "grouped"])]
    pub(crate) format: String,
    /// Maximum directory depth for tree format
    #[arg(long = "max-depth", value_name = "number")]
    pub(crate) max_depth: Option<i64>,
    /// Hide file metadata (language, symbol count)
    #[arg(long = "no-metadata")]
    pub(crate) no_metadata: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct ServeArgs {
    /// Project path (optional for MCP mode, uses client roots or cwd)
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Run as MCP server (stdio transport)
    #[arg(long)]
    pub(crate) mcp: bool,
    /// Disable the file watcher (no auto-sync; useful on slow filesystems like WSL2 /mnt drives)
    #[arg(long = "no-watch")]
    pub(crate) no_watch: bool,
}

#[derive(Args)]
pub(crate) struct DaemonArgs {
    /// Project path (used with --stop; defaults to nearest indexed project)
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Stop the daemon for this project
    #[arg(long)]
    pub(crate) stop: bool,
    /// Stop every registered daemon
    #[arg(long, requires = "stop")]
    pub(crate) all: bool,
    /// Output records/results as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct UnlockArgs {
    #[arg(value_name = "path")]
    pub(crate) path: Option<String>,
}

#[derive(Args)]
pub(crate) struct ResolveBenchArgs {
    #[arg(value_name = "path")]
    pub(crate) path: Option<String>,
    /// Maximum number of pending unresolved references to resolve
    #[arg(short = 'l', long, default_value = "100000")]
    pub(crate) limit: usize,
}

#[derive(Args)]
pub(crate) struct FlowArgs {
    /// The function: a name (`f`, `Type::method`, a rustc or demangled path)
    /// or LINE[:COL] in --file
    #[arg(value_name = "name-or-line")]
    pub(crate) target: String,
    /// The file that defines it
    #[arg(short = 'f', long, value_name = "file")]
    pub(crate) file: String,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// `source` (default), `async` (keep an async body's state machine) or
    /// `mir` (the compiler's graph as it is)
    #[arg(long, value_name = "level", default_value = "source")]
    pub(crate) level: codegraph::flow::Level,
    /// Keep unwind (panic, exception) blocks and edges
    #[arg(long)]
    pub(crate) cleanup: bool,
    /// The syntax graph, even where the compiler's is available
    #[arg(long)]
    pub(crate) syntax: bool,
    /// Answer only from stored Rust graphs (never recompile a changed file)
    #[arg(long)]
    pub(crate) no_refresh: bool,
    /// Output the graph as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct CallersArgs {
    #[arg(value_name = "symbol")]
    pub(crate) symbol: String,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Scope to one definition by file path/suffix
    #[arg(short = 'f', long, value_name = "file")]
    pub(crate) file: Option<String>,
    /// Maximum results
    #[arg(short = 'l', long, value_name = "number", default_value = "20")]
    pub(crate) limit: usize,
    /// Levels to follow (1-5): the callers of callers, the callees of
    /// callees; JSON rows then carry `id` and `via` (the row they hang off)
    #[arg(short = 'd', long, value_name = "number", default_value = "1", value_parser = clamped::<u32>(1, 5))]
    pub(crate) depth: u32,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct CalleesArgs {
    #[arg(value_name = "symbol")]
    pub(crate) symbol: String,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Scope to one definition by file path/suffix
    #[arg(short = 'f', long, value_name = "file")]
    pub(crate) file: Option<String>,
    /// Maximum results
    #[arg(short = 'l', long, value_name = "number", default_value = "20")]
    pub(crate) limit: usize,
    /// Levels to follow (1-5): the callers of callers, the callees of
    /// callees; JSON rows then carry `id` and `via` (the row they hang off)
    #[arg(short = 'd', long, value_name = "number", default_value = "1", value_parser = clamped::<u32>(1, 5))]
    pub(crate) depth: u32,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct ImpactArgs {
    #[arg(value_name = "symbol")]
    pub(crate) symbol: String,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Scope to one definition by file path/suffix
    #[arg(short = 'f', long, value_name = "file")]
    pub(crate) file: Option<String>,
    /// Traversal depth
    #[arg(short = 'd', long, value_name = "number", default_value = "2", value_parser = clamped::<u32>(1, 10))]
    pub(crate) depth: u32,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AffectedArgs {
    #[arg(value_name = "files")]
    pub(crate) files: Vec<String>,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Read file list from stdin (one per line)
    #[arg(long)]
    pub(crate) stdin: bool,
    /// Max dependency traversal depth
    #[arg(short = 'd', long, value_name = "number", default_value = "5")]
    pub(crate) depth: i64,
    /// Custom glob filter for test files (e.g. "e2e/*.spec.ts")
    #[arg(short = 'f', long, value_name = "glob")]
    pub(crate) filter: Option<String>,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
    /// Only output file paths, no decoration
    #[arg(short = 'q', long)]
    pub(crate) quiet: bool,
}

#[derive(Args)]
pub(crate) struct ContextArgs {
    #[arg(value_name = "task")]
    pub(crate) task: String,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Trim output to roughly this many tokens (~4 chars/token)
    #[arg(short = 'b', long, value_name = "tokens", value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..))]
    pub(crate) budget: Option<usize>,
    /// Selection strategy: "classic" (FTS + graph expansion) or
    /// "analysis" (token-budgeted, dataflow-seeded engine)
    #[arg(
        short = 's',
        long,
        value_name = "classic|analysis",
        default_value = "classic"
    )]
    pub(crate) strategy: String,
    /// Carry field/property metadata through the analysis bridge so big
    /// structs render as field-level partial views (only the fields the
    /// selected symbols touch). Analysis strategy only; equivalent to
    /// CODEGRAPH_ANALYSIS_FIELDS=1. The analysis snapshot cache is keyed
    /// by this flag, so flipping it rebuilds the bridged graph.
    #[arg(long)]
    pub(crate) fields: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
    /// Print capability notes (seeding mode, gate decisions, trims) to stderr
    #[arg(short = 'v', long)]
    pub(crate) verbose: bool,
}

#[derive(Args)]
pub(crate) struct InstallArgs {
    /// Target agent(s): comma-separated ids, or "auto"|"all"|"none". Default: prompt
    #[arg(short = 't', long, value_name = "ids")]
    pub(crate) target: Option<String>,
    /// Install location: "global" or "local". Default: prompt
    #[arg(short = 'l', long, value_name = "where")]
    pub(crate) location: Option<String>,
    /// Non-interactive: defaults to --location=global --target=auto, auto-allow on
    #[arg(short = 'y', long)]
    pub(crate) yes: bool,
    /// Skip writing the auto-allow permissions list (Claude Code only)
    #[arg(long = "no-permissions")]
    pub(crate) no_permissions: bool,
    /// Print MCP config snippet for the named agent and exit (no file writes)
    #[arg(long = "print-config", value_name = "id")]
    pub(crate) print_config: Option<String>,
}

#[derive(Args)]
pub(crate) struct UninstallArgs {
    /// Target agent(s): comma-separated ids, or "all". Default: all
    #[arg(short = 't', long, value_name = "ids")]
    pub(crate) target: Option<String>,
    /// Uninstall location: "global" or "local". Default: prompt
    #[arg(short = 'l', long, value_name = "where")]
    pub(crate) location: Option<String>,
    /// Non-interactive: defaults to --location=global --target=all
    #[arg(short = 'y', long)]
    pub(crate) yes: bool,
}

#[derive(Args)]
pub(crate) struct TelemetryArgs {
    #[arg(value_name = "action")]
    pub(crate) action: Option<String>,
}

#[derive(Args)]
pub(crate) struct UpgradeArgs {
    #[arg(value_name = "version")]
    pub(crate) version: Option<String>,
    /// Check whether an update is available without installing
    #[arg(long)]
    pub(crate) check: bool,
    /// Reinstall even if already on the target version
    #[arg(short = 'f', long)]
    pub(crate) force: bool,
}

#[cfg(test)]
mod tests {
    use super::{Cli, Parser};

    /// Building the full command tree needs more than a test thread's
    /// default stack in debug builds.
    fn parses(args: &'static [&'static str]) -> bool {
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(move || Cli::try_parse_from(args).is_ok())
            .unwrap()
            .join()
            .unwrap()
    }

    #[test]
    fn files_rejects_an_unknown_format() {
        assert!(parses(&["codegraph", "files", "--format", "tree"]));
        assert!(!parses(&["codegraph", "files", "--format", "table"]));
    }

    #[test]
    fn query_rejects_a_non_numeric_limit() {
        assert!(parses(&["codegraph", "query", "foo", "--limit", "5"]));
        assert!(!parses(&["codegraph", "query", "foo", "--limit", "5x"]));
    }
}
