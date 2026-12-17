//! `flow()`: one function's control-flow graph in source terms, from the best source the
//! file has: rustc's MIR (the MIR layer) for Rust, LLVM IR (clang with the file's compile command)
//! for C and C++, LLVM IR (swiftc with the file's module) for Swift, else the syntax graph (the
//! only one for Python and JavaScript/TypeScript).
//! Detail: docs/architecture/flow.md.

mod c;
pub mod defs;
mod gcc;
pub mod graph;
mod rust;
mod swift;
mod syntax;
pub mod text;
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

/// A C++ source or header extension (`.C` and `.H` are C++ by convention).
pub fn is_cpp(extension: &str) -> bool {
    matches!(extension, "C" | "H")
        || matches!(
            extension.to_ascii_lowercase().as_str(),
            "cc" | "cpp"
                | "cxx"
                | "c++"
                | "cp"
                | "hpp"
                | "hh"
                | "hxx"
                | "h++"
                | "ipp"
                | "inl"
                | "tpp"
                | "cu"
                | "cuh"
        )
}

/// A C or C++ source or header extension: the files LLVM IR graphs cover.
pub fn is_c_family(extension: &str) -> bool {
    matches!(extension, "c" | "h") || is_cpp(extension)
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
    if is_c_family(extension) {
        return c::flow(project_root, relative, selector, options);
    }
    match extension.to_ascii_lowercase().as_str() {
        "rs" => rust::flow(project_root, relative, selector, options),
        "swift" => swift::flow(project_root, relative, selector, options),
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

#[cfg(test)]
mod tests {
    use super::{is_c_family, is_cpp};

    #[test]
    fn c_and_cpp_extensions_cover_their_conventional_spellings() {
        for c in ["c", "h"] {
            assert!(is_c_family(c) && !is_cpp(c), "{c}");
        }
        for cpp in [
            "cc", "cpp", "CPP", "cxx", "C", "H", "hxx", "hpp", "inl", "cu",
        ] {
            assert!(is_cpp(cpp) && is_c_family(cpp), "{cpp}");
        }
        for other in ["rs", "py", "m", ""] {
            assert!(!is_c_family(other), "{other}");
        }
    }
}
