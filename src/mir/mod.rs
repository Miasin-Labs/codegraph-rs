//! The MIR layer: rustc's own control-flow graph of every Rust function,
//! closure and async block, stored next to the index.
//!
//! Tree-sitter sees syntax; rustc's MIR is what the code does after macro
//! expansion, desugaring (`?`, `.await`, `for`), drop elaboration and
//! method resolution. A rustc driver ([`driver`], built once per toolchain
//! from source embedded in this binary) runs as cargo's
//! `RUSTC_WORKSPACE_WRAPPER` during one `cargo check --workspace
//! --all-targets` ([`sync`]): every workspace crate writes the graph of
//! each of its bodies, its variables' defs and uses and the local function
//! each call runs. The graphs go into `.codegraph/mir/mir.db` ([`store`]),
//! one set per file, with the file's content hash at the time: a graph
//! answers ([`query`]) only while its file is unchanged. A file that moved
//! on is recompiled alone on demand ([`probe`]: one `cargo rustc` of the
//! target that holds it, its bodies only), so an edit costs one crate's
//! check, not a workspace's, and every other file stays answered.
//!
//! On for every cargo project and CLI-only: `codegraph init`, `index` and
//! `sync` start a detached `codegraph mir sync` (it returns at once when no
//! input changed). A `.codegraph/mir.off` file turns it off for a project,
//! `CODEGRAPH_MIR=0` everywhere.
//! It needs a nightly toolchain with the `rustc-dev` component
//! (`CODEGRAPH_MIR_TOOLCHAIN`, else `rustc-master` or `nightly`); cargo
//! builds in `.codegraph/mir/target` (and `probe-target`), never in the
//! project's `target/`.

pub(crate) mod cargo;
pub mod driver;
mod lock;
pub mod probe;
pub mod query;
pub mod store;
pub mod sync;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use query::{BodyLookup, Selector};
pub use sync::{MirOutcome, SyncStatus};

use crate::sync::background::BackgroundSync;

/// Default budget of one `cargo check` of the workspace.
const DEFAULT_SYNC_BUDGET: Duration = Duration::from_secs(1800);
/// Default budget of one file's refresh.
const DEFAULT_PROBE_BUDGET: Duration = Duration::from_secs(600);

/// A file's content hash as the index computes it (lossy UTF-8, SHA-256).
pub(crate) fn hash_file(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(crate::utils::sha256_hex(
        String::from_utf8_lossy(&bytes).as_bytes(),
    ))
}

/// `.codegraph/mir/` of a project.
pub fn mir_dir(project_root: &Path) -> PathBuf {
    crate::directory::get_codegraph_dir(project_root).join("mir")
}

/// `CODEGRAPH_MIR=0` (or `false`/`off`) turns the layer off.
pub fn mir_layer_allowed() -> bool {
    !std::env::var("CODEGRAPH_MIR").is_ok_and(|value| {
        let value = value.trim();
        value == "0" || value.eq_ignore_ascii_case("false") || value.eq_ignore_ascii_case("off")
    })
}

/// `.codegraph/mir.off`: the layer is off for the project while it exists
/// (an explicit `codegraph mir sync` removes it).
pub fn off_marker(project_root: &Path) -> PathBuf {
    crate::directory::get_codegraph_dir(project_root).join("mir.off")
}

/// Whether the layer is on for the project: every project with Rust in a
/// cargo package ([`has_cargo_manifest`]) unless `CODEGRAPH_MIR=0` or
/// [`off_marker`] exists.
pub fn layer_enabled(project_root: &Path) -> bool {
    mir_layer_allowed() && !off_marker(project_root).exists() && has_cargo_manifest(project_root)
}

/// How deep below the project root [`has_cargo_manifest`] looks.
const MANIFEST_SEARCH_DEPTH: usize = 2;

/// A `Cargo.toml` at the project root or up to [`MANIFEST_SEARCH_DEPTH`]
/// directories below it (`decompiler/Cargo.toml` in a repository whose Rust
/// lives in a subdirectory), skipping hidden, `target`, `vendor` and
/// `node_modules` directories; or a store an earlier sync filled. Cheap
/// enough for every `index`/`sync`.
fn has_cargo_manifest(project_root: &Path) -> bool {
    fn search(dir: &Path, depth: usize) -> bool {
        if dir.join("Cargo.toml").is_file() {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        entries.filter_map(Result::ok).any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let skipped =
                name.starts_with('.') || matches!(&*name, "target" | "vendor" | "node_modules");
            !skipped
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
                && search(&entry.path(), depth - 1)
        })
    }
    search(project_root, MANIFEST_SEARCH_DEPTH) || store::db_path(project_root).is_file()
}

/// Knobs of a sync or a probe.
#[derive(Debug, Clone)]
pub struct MirOptions {
    /// The rustup toolchain to build with (`CODEGRAPH_MIR_TOOLCHAIN`).
    pub toolchain: Option<String>,
    /// Budget of the workspace check (`CODEGRAPH_MIR_BUDGET_MS`).
    pub sync_budget: Duration,
    /// Budget of one file's refresh (`CODEGRAPH_MIR_PROBE_BUDGET_MS`).
    pub probe_budget: Duration,
    /// Check the workspace even when no input changed.
    pub force: bool,
    /// Where drivers are built: `codegraph_home()` (tests point it at a
    /// scratch directory).
    pub driver_home: PathBuf,
    /// No compile runs past this instant (a SQL statement's deadline): every
    /// bounded run takes the smaller of its own budget and the time left.
    pub deadline: Option<std::time::Instant>,
}

impl MirOptions {
    /// `budget`, cut to the time left before [`Self::deadline`].
    pub fn within(&self, budget: Duration) -> Duration {
        self.deadline.map_or(budget, |deadline| {
            budget.min(deadline.saturating_duration_since(std::time::Instant::now()))
        })
    }

    pub fn from_env() -> Self {
        let ms = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(Duration::from_millis)
        };
        MirOptions {
            toolchain: std::env::var("CODEGRAPH_MIR_TOOLCHAIN")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            sync_budget: ms("CODEGRAPH_MIR_BUDGET_MS").unwrap_or(DEFAULT_SYNC_BUDGET),
            probe_budget: ms("CODEGRAPH_MIR_PROBE_BUDGET_MS").unwrap_or(DEFAULT_PROBE_BUDGET),
            force: false,
            driver_home: crate::directory::codegraph_home(),
            deadline: None,
        }
    }
}

/// Start `codegraph mir sync --quiet <root>` detached (the CLI's `init`,
/// `index` and `sync` do when the layer is on and files changed).
pub fn spawn_background_mir_sync(project_root: &Path) -> BackgroundSync {
    if crate::sync::background::background_disabled() {
        return BackgroundSync::Disabled;
    }
    if lock::StoreLock::is_held(&sync::lock_path(project_root)) {
        return BackgroundSync::AlreadyRunning;
    }
    let args = [
        OsStr::new("mir"),
        OsStr::new("sync"),
        OsStr::new("--quiet"),
        project_root.as_os_str(),
    ];
    crate::sync::background::spawn_detached_cli(args)
}
