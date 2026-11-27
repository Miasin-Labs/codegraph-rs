//! Seeding a linked worktree's index from the main checkout's.
//!
//! A linked git worktree is its own project root and keeps its own index in git's
//! per-worktree admin directory ([`crate::directory::get_codegraph_dir`]). The first command
//! that needs the index finds none and calls [`seed_worktree_index`]: a consistent snapshot of
//! the main checkout's `codegraph.db` (SQLite's online backup, read through
//! [`crate::db::ro`], so the main index is never written and nothing is created beside it).
//! The ordinary incremental sync that follows re-reads only the files whose content differs
//! from what the snapshot recorded (`files.content_hash`), so a worktree costs a copy and a
//! re-read of what its branch changed, not a full index.
//!
//! Everything the snapshot records is relative to the project root (`files.path`, node ids and
//! file paths); `project_metadata` holds versions and counts, no path.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::directory::{get_codegraph_dir, linked_worktree_admin_dir, main_checkout_of};
use crate::error::{CodeGraphError, Result};
use crate::utils::FileLock;

/// Why a worktree could not be seeded.
#[derive(Debug)]
pub enum SeedError {
    /// The main checkout has no index to seed from.
    NoMainIndex {
        worktree: PathBuf,
        /// The main checkout, when the repository has one (a bare repository has none).
        main: Option<PathBuf>,
    },
    Failed(CodeGraphError),
}

impl std::fmt::Display for SeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SeedError::NoMainIndex {
                worktree,
                main: Some(main),
            } => write!(
                f,
                "CodeGraph not initialized in {}: this is a git worktree and its index is seeded \
                 from the main checkout's, which has none ({}). Run \"codegraph init\" there \
                 (or in this worktree) first",
                worktree.display(),
                main.display()
            ),
            SeedError::NoMainIndex {
                worktree,
                main: None,
            } => write!(
                f,
                "CodeGraph not initialized in {}: this is a git worktree of a repository with no \
                 main checkout to seed an index from. Run \"codegraph init\" in this worktree",
                worktree.display()
            ),
            SeedError::Failed(error) => write!(f, "seeding the worktree's index failed: {error}"),
        }
    }
}

impl std::error::Error for SeedError {}

impl From<CodeGraphError> for SeedError {
    fn from(error: CodeGraphError) -> Self {
        SeedError::Failed(error)
    }
}

/// Whether `root` is a linked worktree that has no index yet.
pub fn needs_seed(root: &Path) -> bool {
    linked_worktree_admin_dir(root).is_some()
        && !get_codegraph_dir(root).join("codegraph.db").exists()
}

/// Give the linked worktree `root` an index seeded from its main checkout's.
///
/// `Ok(Some(main))` when this call created it, `Ok(None)` when the worktree already has an
/// index (or another process seeded it while this one waited for the lock, up to `wait`).
/// `Err(NoMainIndex)` when the main checkout has none. The snapshot is written under a
/// temporary name and renamed into place under the index's file lock, so a reader never sees
/// half of it and two concurrent first queries seed once.
pub fn seed_worktree_index(
    root: &Path,
    wait: Duration,
) -> std::result::Result<Option<PathBuf>, SeedError> {
    let Some(admin) = linked_worktree_admin_dir(root) else {
        return Ok(None);
    };
    let dir = get_codegraph_dir(root);
    let target = dir.join("codegraph.db");
    if target.exists() {
        return Ok(None);
    }
    let main = main_checkout_of(&admin);
    let source = main
        .as_deref()
        .map(|main| get_codegraph_dir(main).join("codegraph.db"))
        .filter(|source| source.is_file())
        .ok_or_else(|| SeedError::NoMainIndex {
            worktree: root.to_path_buf(),
            main: main.clone(),
        })?;

    std::fs::create_dir_all(&dir).map_err(CodeGraphError::from)?;
    let mut lock = FileLock::new(dir.join("codegraph.lock"));
    lock.acquire_within(wait)?;
    let seeded = if target.exists() {
        Ok(None)
    } else {
        snapshot(&source, &dir, &target).map(|()| main)
    };
    lock.release();
    Ok(seeded?)
}

/// Copy `source` to `target` through SQLite's backup, via a temporary file in `dir`.
fn snapshot(source: &Path, dir: &Path, target: &Path) -> Result<()> {
    let temporary = dir.join(format!("codegraph.db.seed-{}", std::process::id()));
    let copied = copy_database(source, &temporary);
    if copied.is_ok() {
        std::fs::rename(&temporary, target)?;
    }
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut leftover = temporary.clone().into_os_string();
        leftover.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(leftover));
    }
    copied
}

fn copy_database(source: &Path, temporary: &Path) -> Result<()> {
    let db_error =
        |error: rusqlite::Error| CodeGraphError::other(format!("index snapshot: {error}"));
    let _ = std::fs::remove_file(temporary);
    // No live writer (nobody holds the main index's lock) and an empty WAL: open it
    // `immutable`, so not even its `-shm` file is touched.
    let quiet = source.parent().is_none_or(|dir| {
        FileLock::new(dir.join("codegraph.lock"))
            .live_holder()
            .is_none()
    });
    let from = crate::db::ro::open_read_only_quiet(source, Duration::from_secs(10), quiet)
        .map_err(db_error)?;
    let mut to = rusqlite::Connection::open(temporary).map_err(db_error)?;
    {
        let backup = rusqlite::backup::Backup::new(&from, &mut to).map_err(db_error)?;
        // One step copies every page of the source (it is far below i32::MAX pages) in
        // one read transaction: a consistent snapshot.
        backup
            .run_to_completion(i32::MAX, Duration::ZERO, None)
            .map_err(db_error)?;
    }
    // Fold any WAL into the file, so the rename moves the whole snapshot.
    let _ = to.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    to.close().map_err(|(_, error)| db_error(error))?;
    Ok(())
}
