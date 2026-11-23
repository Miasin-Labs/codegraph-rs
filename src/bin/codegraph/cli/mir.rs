use super::Subcommand;

/// `codegraph mir` — rustc's MIR control-flow graphs of the project's Rust
/// code, stored next to the index.
#[derive(Subcommand)]
pub(crate) enum MirCommands {
    /// Check the workspace with the MIR driver and store every body's graph
    /// (`init`/`index`/`sync` start it in the background for every cargo
    /// project; this runs it now, and turns the layer back on after `off`)
    Sync {
        #[arg(value_name = "path")]
        path: Option<String>,
        /// Suppress output
        #[arg(short = 'q', long)]
        quiet: bool,
        /// Output the outcome as JSON
        #[arg(short = 'j', long)]
        json: bool,
        /// Check even when no Rust file, manifest or toolchain changed
        #[arg(long)]
        force: bool,
        /// Start the sync detached and return
        #[arg(long)]
        background: bool,
    },
    /// One body's graph: by name (`resolve_all`, `Type::method`,
    /// `outer::{closure#0}`) or by LINE[:COL] in --file. A file that changed
    /// since it was compiled is recompiled first; with --file this works in
    /// any cargo project (the graphs go to its .codegraph/mir/)
    Show {
        /// A name or path suffix, or LINE / LINE:COL with --file
        #[arg(value_name = "name-or-line")]
        target: String,
        /// The file that defines it
        #[arg(short = 'f', long, value_name = "file")]
        file: Option<String>,
        /// Project path
        #[arg(short = 'p', long, value_name = "path")]
        path: Option<String>,
        /// Output the graph as JSON
        #[arg(short = 'j', long)]
        json: bool,
        /// Answer only from stored graphs (never recompile a changed file)
        #[arg(long)]
        no_refresh: bool,
        /// Show unwind (cleanup) blocks and edges too
        #[arg(long)]
        cleanup: bool,
    },
    /// Who calls a function, as the compiler resolved each call (a `dyn` or
    /// generic call counts for every implementation it may run), from files
    /// compiled as they read now
    Callers {
        /// A name or path suffix, or LINE / LINE:COL in --file
        #[arg(value_name = "name-or-line")]
        target: String,
        /// The file that defines it
        #[arg(short = 'f', long, value_name = "file")]
        file: String,
        /// Project path
        #[arg(short = 'p', long, value_name = "path")]
        path: Option<String>,
        /// Levels of callers
        #[arg(short = 'd', long, value_name = "number", default_value = "1",
              value_parser = clap::value_parser!(u32).range(1..=10))]
        depth: u32,
        /// Output as JSON
        #[arg(short = 'j', long)]
        json: bool,
        /// Answer only from stored graphs (never recompile a changed file)
        #[arg(long)]
        no_refresh: bool,
    },
    /// The layer's state: toolchain, files described, how many changed since
    Status {
        #[arg(value_name = "path")]
        path: Option<String>,
        /// Output as JSON
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// Turn the layer off for the project (deletes .codegraph/mir; no
    /// background syncs until `codegraph mir sync`)
    Off {
        #[arg(value_name = "path")]
        path: Option<String>,
    },
}
