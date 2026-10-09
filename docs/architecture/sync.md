# File watcher and sync

How the index stays fresh (`src/sync/`). Binding rules: CLAUDE.md "Indexing,
watcher and sync".

- **Linux: one non-recursive inotify watch per directory**, built by our own ignore-aware walk
  (`src/sync/watcher.rs::watch_tree`). notify's recursive mode would enter `node_modules` and exhaust `max_user_watches`. The
  cap is `DEFAULT_MAX_DIR_WATCHES` 50k (`CODEGRAPH_MAX_DIR_WATCHES`). macOS/Windows use one recursive watch.
- **Watch policy** (`src/sync/watch_policy.rs::watch_disabled_reason`): `CODEGRAPH_NO_WATCH=1` → off, then
  `CODEGRAPH_FORCE_WATCH=1` → on, then WSL2 `/mnt/*` → off. The fallback is git hooks (`src/sync/git_hooks.rs`): a background
  `codegraph sync` in a marker-delimited block, so removal keeps the user's own hook content.
- **The lock-busy `SyncResult` is load-bearing.** When the lock is held, `sync()` returns all zeros
  (`src/codegraph.rs::lock_failure_sync_result`). The watcher reads `files_checked == 0 && duration_ms == 0` as
  `LockUnavailableError`, keeps `pending_files` and reschedules. A real sync must keep `files_checked > 0`.
- **Pending-file pruning prefers a false "stale" over a false "fresh".** After a sync, only entries with
  `last_seen_ms <= sync_started_ms` are dropped (`src/sync/watcher.rs`).

## Indexing pipeline

- **Parallel parse, serial store** (`src/extraction/orchestrator/parse.rs::{read_and_parse, FILE_IO_BATCH_SIZE,
  PARSE_PIPELINE_DEPTH}`). Read + parse runs on the blocking pool and must not touch the orchestrator (the DB handle is not
  `Sync`). Peak memory is bounded by `(PARSE_PIPELINE_DEPTH + 1) × FILE_IO_BATCH_SIZE` files. Discovery uses `git ls-files`
  (recurses into embedded repos, `orchestrator/git.rs`) filtered by `ignore.rs::build_default_ignore`: the built-in defaults,
  root `.gitignore` and `.codegraphignore`. The defaults apply to tracked files too.
