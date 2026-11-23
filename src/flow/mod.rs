//! `codegraph flow`: one function's control-flow graph in source terms, from the best source the
//! file has: rustc's MIR (the MIR layer) for Rust, LLVM IR (clang with the file's compile command)
//! for C and C++, else the syntax graph (the only one for Python and JavaScript/TypeScript).
//! Detail: docs/architecture/flow.md.

mod c;
pub mod graph;
mod rust;
mod syntax;
pub mod tidy;

use std::path::Path;

pub use graph::{Block, BlockId, Call, EXIT, Edge, FlowGraph, Target};
pub use syntax::flow as syntax_flow;
pub use tidy::Level;

use crate::mir::MirOptions;
pub use crate::mir::query::Selector;

/// What a `flow` call shows.
#[derive(Debug, Clone)]
pub struct FlowOptions {
    pub level: Level,
    /// Keep unwind (panic, exception) paths.
    pub cleanup: bool,
    /// Recompile a Rust file that changed since its graphs were stored.
    pub refresh: bool,
    pub mir: MirOptions,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "reason", content = "detail", rename_all = "camelCase")]
pub enum FlowError {
    NotFound(String),
    /// Several functions fit: each named with where it is.
    Ambiguous(Vec<String>),
    /// No graph source handles the file's language.
    NoBackend(String),
}

impl std::fmt::Display for FlowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlowError::NotFound(why) | FlowError::NoBackend(why) => write!(f, "{why}"),
            FlowError::Ambiguous(choices) => {
                write!(
                    f,
                    "several functions match; pass one of these or a line: {}",
                    choices.join(", ")
                )
            }
        }
    }
}

/// The graph of `selector` in `relative` (a path from `project_root`).
pub fn flow(
    project_root: &Path,
    relative: &str,
    selector: &Selector,
    options: &FlowOptions,
) -> Result<FlowGraph, FlowError> {
    let extension = Path::new(relative)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    match extension {
        "rs" => rust::flow(project_root, relative, selector, options),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => {
            c::flow(project_root, relative, selector, options)
        }
        "py" | "pyi" | "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts" => syntax::flow(
            project_root,
            relative,
            selector,
            &format!("no compiler graph for .{extension} files"),
        ),
        _ => Err(FlowError::NoBackend(format!(
            "no control-flow backend for .{extension} files"
        ))),
    }
}
