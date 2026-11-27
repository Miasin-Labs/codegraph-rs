//! `codegraph query`: read-only SQL over the index ([`codegraph::sql`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use codegraph::Rebuild;
use codegraph::sql::{SqlOptions, query};

use super::{
    CodeGraph,
    IndexOptions,
    announce_seed,
    error_msg,
    is_initialized,
    process,
    resolve_project_path,
    resolve_writable_project_path,
    seed_if_linked_worktree,
};

/// The least time a statement gets once a sync has run, so a query that
/// waited out the sync still answers.
const MIN_STATEMENT_AFTER_SYNC: Duration = Duration::from_secs(1);

/// codegraph query "<SQL>"
pub(crate) async fn cmd_query(
    sql: &str,
    path_arg: Option<&str>,
    limit: usize,
    timeout_secs: u64,
    sync: bool,
    json: bool,
) {
    let project_path = resolve_project_path(path_arg);
    let timeout = Duration::from_secs(timeout_secs);
    // A linked worktree with no index is seeded from the main checkout's first.
    let seeded = seed_if_linked_worktree(&project_path, timeout.max(Duration::from_secs(5)), false);
    if !is_initialized(&project_path) {
        error_msg(&format!(
            "CodeGraph not initialized in {} (run \"codegraph init\")",
            project_path.display()
        ));
        process::exit(1);
    }
    let statement_timeout = if sync {
        sync_first(path_arg, timeout, seeded.as_deref())
            .await
            .unwrap_or(timeout)
    } else {
        if let Some(main) = &seeded {
            announce_seed(main, None);
        }
        timeout
    };
    let options = SqlOptions {
        max_rows: limit,
        timeout: statement_timeout,
        compile: true,
        cancel: None,
    };
    match query(&project_path, sql, &options) {
        Ok(rows) if json => match serde_json::to_string_pretty(&rows) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                error_msg(&error.to_string());
                process::exit(1);
            }
        },
        Ok(rows) => println!("{}", rows.text()),
        Err(failure) => {
            error_msg(&failure.to_string());
            process::exit(1);
        }
    }
}

/// Bring the index up to date with the files before reading it, when this
/// checkout owns it (an index borrowed from another checkout is only read).
/// The sync waits for another writer and runs its read-only scan within
/// `timeout`; a sync that runs past it stops before writing anything, and the
/// query reads the index as it is. A failed sync leaves the index as it was:
/// the query still answers. Returns the statement's time when a sync or a
/// rebuild ran, `None` when none did.
async fn sync_first(
    path_arg: Option<&str>,
    timeout: Duration,
    seeded: Option<&std::path::Path>,
) -> Option<Duration> {
    let Ok(project_path) = resolve_writable_project_path(path_arg) else {
        if let Some(main) = seeded {
            announce_seed(main, None);
        }
        return None;
    };
    let Ok(cg) = CodeGraph::open(&project_path) else {
        if let Some(main) = seeded {
            announce_seed(main, None);
        }
        return None;
    };
    // Files the sync re-read, once it has run: what the one-line seed notice counts.
    let mut reread = None;
    let deadline = Instant::now().checked_add(timeout);
    // A sync re-reads only changed files, so an index an older extractor
    // built keeps its old rows for the rest: rebuild it from scratch. The
    // rebuild decides staleness under the file lock, so concurrent queries
    // rebuild once and never clear each other's work. It is not bounded by
    // the deadline: a partial rebuild would be a read of a half-built index.
    if cg.is_index_stale().unwrap_or(false) {
        eprintln!("codegraph: the index was built by an older extractor; rebuilding it");
        match cg.rebuild_if_stale(&sync_options(timeout, None)).await {
            Ok(Rebuild::Rebuilt(result)) if result.success => {
                super::super::layers::after_write(&project_path, true, true, false);
            }
            Ok(Rebuild::Rebuilt(_)) => eprintln!("codegraph: the rebuild failed"),
            Ok(Rebuild::Current) => {}
            Ok(Rebuild::Locked) => {
                eprintln!("codegraph: another process is still writing the index");
            }
            Err(error) => eprintln!("codegraph: the rebuild failed: {error}"),
        }
    } else {
        let flag = Arc::new(AtomicBool::new(false));
        let (done, finished) = mpsc::channel::<()>();
        let watcher = deadline.map(|deadline| {
            let flag = Arc::clone(&flag);
            std::thread::spawn(move || raise_at(deadline, &flag, &finished))
        });
        let outcome = cg.sync(&sync_options(timeout, Some(&flag))).await;
        drop(done);
        if let Some(watcher) = watcher {
            let _ = watcher.join();
        }
        match outcome {
            Ok(result) if result.aborted => eprintln!(
                "codegraph: the sync ran past the query's {}s budget; reading the index as it is, which may be behind",
                timeout.as_secs()
            ),
            Ok(result) if result.files_checked == 0 => {
                eprintln!("codegraph: another process is still writing the index");
            }
            Ok(result) => {
                reread = Some(result.files_added + result.files_modified + result.files_removed);
                super::lifecycle::after_sync(&project_path, &result);
            }
            Err(error) => eprintln!("codegraph: sync failed, reading the index as it is: {error}"),
        }
    }
    cg.close();
    if let Some(main) = seeded {
        announce_seed(main, reread);
    }
    Some(deadline.map_or(timeout, |deadline| {
        time_after_sync(deadline, Instant::now())
    }))
}

/// The options a query's sync or rebuild runs with: `dependency_scan` as
/// `index` does, waiting for another writer up to the query's `timeout`.
fn sync_options(timeout: Duration, signal: Option<&AtomicBool>) -> IndexOptions<'_> {
    IndexOptions {
        dependency_scan: true,
        lock_wait: timeout,
        signal,
        ..IndexOptions::default()
    }
}

/// Raise `flag` at `deadline`, unless `finished` disconnects first (the sync
/// returned and dropped its sender).
fn raise_at(deadline: Instant, flag: &AtomicBool, finished: &mpsc::Receiver<()>) {
    loop {
        let now = Instant::now();
        if now >= deadline {
            flag.store(true, Ordering::Relaxed);
            return;
        }
        match finished.recv_timeout((deadline - now).min(Duration::from_millis(25))) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// What is left of the query's deadline once a sync has run, and at least
/// `MIN_STATEMENT_AFTER_SYNC`.
fn time_after_sync(deadline: Instant, now: Instant) -> Duration {
    deadline
        .saturating_duration_since(now)
        .max(MIN_STATEMENT_AFTER_SYNC)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::{MIN_STATEMENT_AFTER_SYNC, raise_at, time_after_sync};

    #[test]
    fn a_statement_after_a_sync_keeps_what_is_left_and_at_least_a_second() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(10);
        assert_eq!(
            time_after_sync(deadline, start + Duration::from_secs(3)),
            Duration::from_secs(7)
        );
        assert_eq!(
            time_after_sync(deadline, start + Duration::from_secs(12)),
            MIN_STATEMENT_AFTER_SYNC
        );
        assert_eq!(
            time_after_sync(deadline, deadline),
            MIN_STATEMENT_AFTER_SYNC
        );
    }

    #[test]
    fn the_watcher_raises_the_flag_once_the_deadline_has_passed() {
        let flag = AtomicBool::new(false);
        let (_done, finished) = mpsc::channel::<()>();
        raise_at(Instant::now(), &flag, &finished);
        assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn the_watcher_leaves_the_flag_when_the_sync_returns_first() {
        let flag = AtomicBool::new(false);
        let (done, finished) = mpsc::channel::<()>();
        drop(done);
        raise_at(Instant::now() + Duration::from_secs(3600), &flag, &finished);
        assert!(!flag.load(std::sync::atomic::Ordering::Relaxed));
    }
}
