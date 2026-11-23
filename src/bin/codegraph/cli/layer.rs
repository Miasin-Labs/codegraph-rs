use super::Subcommand;

/// `codegraph mir` and `codegraph llvm`: a compiler layer's graphs of the
/// project, stored next to the index.
#[derive(Subcommand)]
pub(crate) enum LayerCommands {
    /// Compile the project and store every function's graph and calls
    /// (`init`/`index`/`sync` start it in the background when the layer is on;
    /// this runs it now, and turns the layer back on after its `.off` file)
    Sync {
        #[arg(value_name = "path")]
        path: Option<String>,
        /// Suppress output
        #[arg(short = 'q', long)]
        quiet: bool,
        /// Output the outcome as JSON
        #[arg(short = 'j', long)]
        json: bool,
        /// Compile even when no input changed
        #[arg(long)]
        force: bool,
        /// Start the sync detached and return
        #[arg(long)]
        background: bool,
    },
}
