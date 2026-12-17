//! What the compiler layers share in the CLI: `init`/`index`/`sync` (and the sync before a
//! `query`) start each enabled layer's sync detached, and the hidden `mir sync`, `llvm sync` and
//! `scip sync` commands do the same steps before they compile.

use std::path::{Path, PathBuf};

use codegraph::CodeGraph;
use codegraph::sync::background::BackgroundSync;

use super::{
    clack_log_info,
    error_msg,
    is_initialized,
    process,
    refuse_foreign_index,
    resolve_writable_project_path,
};

/// One compiler layer as the CLI drives it.
pub(crate) struct Layer {
    /// How messages name it.
    pub(crate) name: &'static str,
    /// The environment switch that turns it off everywhere.
    pub(crate) variable: &'static str,
    pub(crate) allowed: fn() -> bool,
    pub(crate) off_marker: fn(&Path) -> PathBuf,
    pub(crate) enabled: fn(&Path) -> bool,
    pub(crate) spawn: fn(&Path) -> BackgroundSync,
    /// The index's files of its languages.
    pub(crate) files: fn(&CodeGraph) -> codegraph::error::Result<Vec<String>>,
}

pub(crate) const MIR: Layer = Layer {
    name: "MIR",
    variable: "CODEGRAPH_MIR",
    allowed: codegraph::mir::mir_layer_allowed,
    off_marker: codegraph::mir::off_marker,
    enabled: codegraph::mir::layer_enabled,
    spawn: codegraph::mir::spawn_background_mir_sync,
    files: CodeGraph::rust_files,
};

pub(crate) const LLVM: Layer = Layer {
    name: "LLVM",
    variable: "CODEGRAPH_LLVM",
    allowed: codegraph::llvm::llvm_layer_allowed,
    off_marker: codegraph::llvm::off_marker,
    enabled: codegraph::llvm::layer_enabled,
    spawn: codegraph::llvm::spawn_background_llvm_sync,
    files: CodeGraph::c_family_files,
};

pub(crate) const SCIP: Layer = Layer {
    name: "SCIP",
    variable: "CODEGRAPH_SCIP",
    allowed: codegraph::scip::scip_layer_allowed,
    off_marker: codegraph::scip::off_marker,
    enabled: codegraph::scip::layer_enabled,
    spawn: codegraph::scip::spawn_background_scip_sync,
    files: CodeGraph::scip_files,
};

pub(crate) fn print_pretty<T: serde::Serialize>(value: &T) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

/// The steps of `<layer> sync` before it compiles: the project (initialized, owned by this
/// checkout), the layer allowed, its `.off` file removed (an explicit sync turns it back on),
/// `--background` started. The project and the index's files of the layer's languages when the
/// caller compiles now.
pub(crate) fn begin_sync(
    layer: &Layer,
    path: Option<&str>,
    quiet: bool,
    background: bool,
) -> Option<(PathBuf, Vec<String>)> {
    let project_path =
        resolve_writable_project_path(path).unwrap_or_else(|m| refuse_foreign_index(&m, quiet));
    if !is_initialized(&project_path) {
        if !quiet {
            error_msg(&format!(
                "CodeGraph not initialized in {}",
                project_path.display()
            ));
        }
        process::exit(1);
    }
    if let Some(main) = codegraph::directory::borrowed_layer_root(&project_path) {
        if !quiet {
            clack_log_info(&format!(
                "The {} layer reads the main checkout's store ({}); a worktree never compiles \
                 (\"codegraph init\" here makes a full private index that does)",
                layer.name,
                main.display()
            ));
        }
        return None;
    }
    if !(layer.allowed)() {
        if !quiet {
            clack_log_info(&format!(
                "The {} layer is off ({}=0)",
                layer.name, layer.variable
            ));
        }
        return None;
    }
    let _ = std::fs::remove_file((layer.off_marker)(&project_path));
    if background {
        let started = (layer.spawn)(&project_path);
        if !quiet {
            clack_log_info(&background_message(layer, started));
        }
        return None;
    }
    let files = CodeGraph::open(&project_path).and_then(|cg| {
        let files = (layer.files)(&cg);
        cg.close();
        files
    });
    match files {
        Ok(files) => Some((project_path, files)),
        Err(error) => {
            if !quiet {
                error_msg(&format!("Failed to read the index: {error}"));
            }
            process::exit(1);
        }
    }
}

fn background_message(layer: &Layer, started: BackgroundSync) -> String {
    let name = layer.name;
    match started {
        BackgroundSync::Started => format!("{name} graphs: updating in the background"),
        BackgroundSync::AlreadyRunning => format!("{name} layer: a sync is already in progress"),
        BackgroundSync::Disabled => {
            format!("{name} layer: background runs are off (CODEGRAPH_NO_BACKGROUND_SYNC)")
        }
        BackgroundSync::Unavailable => format!("{name} layer: could not start a background sync"),
    }
}

/// After `init`/`index`/`sync`: when files changed, each enabled layer catches up in a detached
/// `codegraph <layer> sync` (it returns at once when none of its inputs changed).
pub(crate) fn after_write(project_path: &Path, changed: bool, quiet: bool, verbose: bool) {
    if !changed {
        return;
    }
    for layer in [&MIR, &LLVM, &SCIP] {
        if !(layer.enabled)(project_path) {
            continue;
        }
        let started = (layer.spawn)(project_path);
        if !quiet && (verbose || started == BackgroundSync::Started) {
            clack_log_info(&background_message(layer, started));
        }
    }
}
