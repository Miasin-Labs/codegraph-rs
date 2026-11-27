use std::path::Path;
use std::time::Duration;

use codegraph::find_nearest_codegraph_root;
use codegraph::sync::seed::{needs_seed, seed_worktree_index};
use codegraph::sync::worktree::{
    WorktreeIndexMismatch,
    detect_worktree_index_mismatch,
    find_writable_codegraph_root,
    worktree_mismatch_notice,
    worktree_write_refusal,
};

use super::{PathBuf, error_msg, lexical_resolve, process};

/// Give a linked git worktree that has no index one, seeded from the main checkout's index
/// ([`codegraph::sync::seed`]), waiting up to `wait` for another process that is seeding it.
/// `Some(main)` when this call seeded it; the caller says so once its sync has run
/// ([`announce_seed`]). Exits 1 (saying why, unless `quiet`) when the main checkout has no
/// index to seed from. A project that is not a linked worktree, or already has an index, is
/// left alone.
pub(crate) fn seed_if_linked_worktree(root: &Path, wait: Duration, quiet: bool) -> Option<PathBuf> {
    if !needs_seed(root) {
        return None;
    }
    match seed_worktree_index(root, wait) {
        Ok(main) => main,
        Err(error) => {
            if !quiet {
                error_msg(&error.to_string());
            }
            process::exit(1);
        }
    }
}

/// The one stderr line a worktree's first command prints: where the index came from and how
/// many files the sync re-read (`None`: the command did not sync).
pub(crate) fn announce_seed(main: &Path, reread: Option<usize>) {
    match reread {
        Some(count) => eprintln!(
            "codegraph: seeded this worktree's index from {} ({count} files re-read)",
            main.display()
        ),
        None => eprintln!(
            "codegraph: seeded this worktree's index from {} (not synced yet)",
            main.display()
        ),
    }
}

/// Resolution for commands that READ the index: the nearest index at or above
/// the path. One that belongs to a different git checkout (a worktree nested
/// in the main checkout finds the main checkout's) is still read, with the
/// worktree notice on stderr so stdout stays machine-readable.
pub(crate) fn resolve_project_path(path_arg: Option<&str>) -> PathBuf {
    let start = resolve_absolute(path_arg);
    let root = find_nearest_codegraph_root(&start).unwrap_or_else(|| start.clone());
    if let Some(mismatch) = detect_worktree_index_mismatch(&start, &root) {
        eprintln!("{}", worktree_mismatch_notice(&mismatch));
    }
    root
}

/// Resolution for commands that WRITE the index (`sync`, a bare `index`):
/// the nearest index, unless it belongs to a different git
/// checkout than the path — then `Err`, and the caller must leave it alone.
pub(crate) fn resolve_writable_project_path(
    path_arg: Option<&str>,
) -> Result<PathBuf, WorktreeIndexMismatch> {
    let start = resolve_absolute(path_arg);
    Ok(find_writable_codegraph_root(&start)?.unwrap_or(start))
}

/// Exit after a write command found only another checkout's index. `quiet`
/// callers (git hooks, background syncs) exit without output.
pub(crate) fn refuse_foreign_index(mismatch: &WorktreeIndexMismatch, quiet: bool) -> ! {
    if !quiet {
        error_msg(&worktree_write_refusal(mismatch));
    }
    process::exit(1);
}

/// `path_arg` resolved lexically against the cwd, or the cwd when absent or
/// empty (no walk-up).
pub(crate) fn resolve_absolute(path_arg: Option<&str>) -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    match path_arg {
        Some(p) if !p.is_empty() => lexical_resolve(&cwd, p),
        _ => cwd,
    }
}

/// Path resolution for `codegraph index`.
///
/// `index` writes an index at the location it is pointed at, so an explicitly
/// named path is resolved literally — never substituted for an initialized
/// ancestor. Silently walking up rebuilt an unrelated ancestor's index (up to
/// the filesystem root) and reported success, so the caller could not tell the
/// named directory had been ignored (upstream #1524). A bare `index` (no path)
/// keeps the query-style convenience of resolving the nearest initialized
/// project from the current directory — but only within the current git
/// checkout: from a worktree nested in the main checkout it must not rebuild
/// the main checkout's index.
pub(crate) fn resolve_index_path(path_arg: Option<&str>) -> Result<PathBuf, WorktreeIndexMismatch> {
    match path_arg {
        Some(p) if !p.is_empty() => Ok(resolve_absolute(Some(p))),
        _ => resolve_writable_project_path(None),
    }
}
