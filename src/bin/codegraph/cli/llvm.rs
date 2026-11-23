use super::Subcommand;

/// `codegraph llvm` — graphs from LLVM IR: a C/C++ function's control flow
/// (clang with the file's compile command), a Rust crate's recursion.
#[derive(Subcommand)]
pub(crate) enum LlvmCommands {
    /// One C or C++ function's raw control-flow graph, by name (`f`,
    /// `Class::method`) or by a LINE inside it, from the file compiled at
    /// -O0 with its compile_commands.json flags
    Show {
        /// A function name, or LINE / LINE:COL
        #[arg(value_name = "function-or-line")]
        target: String,
        /// The file that defines it
        #[arg(short = 'f', long, value_name = "file")]
        file: String,
        /// Output the graph as JSON
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// Recursive cycles in the Rust crate of FILE that some call path goes
    /// around without calling a guard, from the crate's LLVM IR
    Recursion {
        /// A file of the crate
        #[arg(value_name = "file")]
        file: String,
        /// A guard function (its last path segment); repeat for several
        #[arg(short = 'g', long = "guard", value_name = "name")]
        guards: Vec<String>,
        /// Check the optimized build (guards inlined into their callers)
        #[arg(long)]
        release: bool,
        /// Output as JSON
        #[arg(short = 'j', long)]
        json: bool,
    },
}
