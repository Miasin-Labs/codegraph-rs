//! The SCIP layer: what a language's semantic indexer (`rust-analyzer scip`, `scip-typescript`,
//! `scip-python`, `scip-go`) resolved, stored in `.codegraph/scip/scip.db` and used to settle the
//! index's calls (`CodeGraph::apply_scip_calls`). The indexers are external programs, run when
//! installed; nothing is linked.

pub mod proto;
pub mod store;
pub mod sync;

use std::path::{Path, PathBuf};

use crate::sync::background::BackgroundSync;
use crate::types::Language;

/// One semantic indexer as the layer runs it.
#[derive(Debug, Clone, Copy)]
pub struct Indexer {
    pub language: &'static str,
    pub program: &'static str,
    /// Arguments before `--output <file>`.
    pub args: &'static [&'static str],
    /// A file at the project root that says the project is in this language.
    pub markers: &'static [&'static str],
}

pub const INDEXERS: &[Indexer] = &[
    Indexer {
        language: "rust",
        program: "rust-analyzer",
        args: &["scip", "."],
        markers: &["Cargo.toml"],
    },
    Indexer {
        language: "typescript",
        program: "scip-typescript",
        args: &["index"],
        markers: &["tsconfig.json", "package.json"],
    },
    Indexer {
        language: "python",
        program: "scip-python",
        args: &[
            "index",
            ".",
            "--project-name",
            "project",
            "--project-version",
            "0",
        ],
        markers: &["pyproject.toml", "setup.py", "requirements.txt"],
    },
    Indexer {
        language: "go",
        program: "scip-go",
        args: &[],
        markers: &["go.mod"],
    },
];

/// Whether a SCIP indexer reads files of `language`.
pub fn indexed_language(language: Language) -> bool {
    matches!(
        language,
        Language::Rust
            | Language::Typescript
            | Language::Tsx
            | Language::Javascript
            | Language::Jsx
            | Language::Python
            | Language::Go
    )
}

/// The indexers for the project: its language marked at the root, the program installed.
pub fn indexers_for(project_root: &Path) -> Vec<(Indexer, PathBuf)> {
    INDEXERS
        .iter()
        .filter(|indexer| {
            indexer
                .markers
                .iter()
                .any(|marker| project_root.join(marker).is_file())
        })
        .filter_map(|indexer| on_path(indexer.program).map(|program| (*indexer, program)))
        .collect()
}

fn on_path(program: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(program))
            .find(|candidate| candidate.is_file())
    })
}

/// `CODEGRAPH_SCIP=0` turns the layer off everywhere.
pub fn scip_layer_allowed() -> bool {
    !crate::layer::switched_off("CODEGRAPH_SCIP")
}

/// `.codegraph/scip.off`: the layer is off for the project while it exists (an explicit
/// `codegraph scip sync` removes it).
pub fn off_marker(project_root: &Path) -> PathBuf {
    crate::directory::get_codegraph_dir(project_root).join("scip.off")
}

/// `.codegraph/scip/`.
pub fn scip_dir(project_root: &Path) -> PathBuf {
    crate::directory::get_codegraph_dir(project_root).join("scip")
}

/// Whether the layer is on for the project: allowed, not a seeded worktree, and either an
/// earlier sync filled a store or an indexer for the project's language is installed.
pub fn layer_enabled(project_root: &Path) -> bool {
    if !scip_layer_allowed()
        || off_marker(project_root).exists()
        || crate::directory::borrowed_layer_root(project_root).is_some()
    {
        return false;
    }
    store::db_path(project_root).is_file() || !indexers_for(project_root).is_empty()
}

pub fn spawn_background_scip_sync(project_root: &Path) -> BackgroundSync {
    crate::layer::spawn_sync("scip", &sync::lock_path(project_root), project_root)
}
