//! The command line: `init`, `index`, `sync` and `sql` (`query` is its old name).

use super::{Args, Parser, Subcommand};

mod layer;

pub(crate) use layer::LayerCommands;

#[derive(Parser)]
#[command(
    name = "codegraph",
    about = "A code graph of a project, read with SQL",
    version
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Commands,
}

#[derive(Subcommand)]
pub(crate) enum Commands {
    /// Initialize CodeGraph in a project directory and build the initial index.
    /// A linked git worktree needs no init (its first command seeds an index
    /// from the main checkout's); init there builds a full private
    /// .codegraph/ instead
    Init(InitArgs),
    /// Index all files in the project
    Index(IndexArgs),
    /// Sync changes since last index
    Sync(SyncArgs),
    /// Read-only SQL over the index: symbols, calls, files, rustc's MIR and
    /// clang's LLVM IR facts, control flow (syncs the index first)
    #[command(alias = "query")]
    Sql(SqlArgs),
    /// rustc's MIR graphs of the project's Rust code (`index`/`sync` start
    /// `mir sync` in the background)
    #[command(hide = true)]
    Mir {
        #[command(subcommand)]
        command: LayerCommands,
    },
    /// clang's LLVM IR graphs and calls of the project's C and C++ code
    /// (`index`/`sync` start `llvm sync` in the background)
    #[command(hide = true)]
    Llvm {
        #[command(subcommand)]
        command: LayerCommands,
    },
    /// What the installed SCIP indexers (rust-analyzer, scip-typescript, scip-python,
    /// scip-go) resolved (`index`/`sync` start `scip sync` in the background)
    #[command(hide = true)]
    Scip {
        #[command(subcommand)]
        command: LayerCommands,
    },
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
pub(crate) struct SqlArgs {
    /// One read-only SQL statement (SQLite): tables nodes, edges, files,
    /// unresolved_refs; views calls, mir_bodies, mir_calls (Rust, rustc),
    /// llvm_bodies, llvm_calls, llvm_units (C/C++, clang), stale_files; functions
    /// file_text(), file_lines(), flow(), flow_text(), flow_paths(),
    /// flow_dominators(), flow_defs(), complexity(), call_cycles(), call_rank(),
    /// call_dominators(), call_paths(), unguarded_cycles(), co_change(),
    /// dependency_api(), mir_graph()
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
    /// Read the index as it is, without syncing it first
    #[arg(long)]
    pub(crate) no_sync: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::Cli;

    fn parses(args: &[&str]) -> bool {
        Cli::try_parse_from(args).is_ok()
    }

    #[test]
    fn sql_rejects_a_non_numeric_limit() {
        assert!(parses(&["codegraph", "sql", "SELECT 1", "--limit", "5"]));
        assert!(!parses(&["codegraph", "sql", "SELECT 1", "--limit", "5x"]));
    }

    #[test]
    fn a_statement_may_start_with_a_comment() {
        assert!(parses(&["codegraph", "sql", "-- why\nSELECT 1"]));
    }

    #[test]
    fn query_is_still_the_sql_command() {
        assert!(parses(&["codegraph", "query", "SELECT 1", "--no-sync"]));
    }

    #[test]
    fn only_the_index_and_sql_commands_exist() {
        for gone in [
            "serve", "explore", "callers", "analyze", "install", "flow", "status",
        ] {
            assert!(!parses(&["codegraph", gone]), "{gone} still parses");
        }
    }
}
