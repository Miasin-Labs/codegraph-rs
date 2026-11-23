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
}
