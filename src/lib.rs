//! CodeGraph: a project's code graph, read with SQL.
//!
//! Parses a codebase with tree-sitter, resolves references into a graph of
//! symbols, edges and files stored in SQLite, adds rustc's MIR and LLVM IR
//! where they exist, and answers read-only SQL over all of it ([`sql`]). The
//! [`CodeGraph`] struct builds and syncs the index.

pub mod db;
pub mod directory;
pub mod error;
pub mod extraction;
pub mod flow;
pub mod git_env;
pub mod llvm;
pub mod mir;
pub mod project_config;
pub mod resolution;
pub mod sql;
pub mod sync;
pub mod types;
pub mod ui;
pub mod utils;

mod codegraph;

pub use codegraph::*;

/// Grow the stack before another level of recursive descent.
///
/// Recursive walkers over unbounded input (AST nesting in extraction and the
/// flow graphs, module trees in resolution) recurse to a depth set by their
/// input, not by a fixed bound. On a worker thread with a fixed stack (the
/// blocking pool's workers) a pathologically deep input would otherwise
/// overflow and abort the whole process. Calling this at each recursive
/// function's head bounds depth by input size, never by thread stack.
/// Mirrors rustc's `ensure_sufficient_stack`.
#[inline]
pub fn ensure_sufficient_stack<R>(f: impl FnOnce() -> R) -> R {
    /// Trigger a new segment once remaining stack drops below this. Must exceed
    /// the deepest guard-free run of frames (one recursion level) with margin.
    const RED_ZONE: usize = 128 * 1024;
    /// Size of each freshly allocated segment: large enough that segment
    /// switches stay rare even on deeply nested inputs.
    const STACK_GROW: usize = 8 * 1024 * 1024;
    stacker::maybe_grow(RED_ZONE, STACK_GROW, f)
}
pub use error::{CodeGraphError, Logger, Result, SilentLogger};
pub use project_config::{
    PROJECT_CONFIG_FILENAME,
    ProjectConfig,
    clear_project_config_cache,
    load_project_config,
};
pub use types::*;
