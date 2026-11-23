# Sync

How the index stays fresh (`src/sync/`, `CodeGraph::sync`). There is no file watcher and no
git hook: `codegraph sync`, and the sync `codegraph query` runs before it reads
(`src/bin/codegraph/index/query.rs::sync_first`), re-index the files added, changed or
removed since the last index. Binding rules: CLAUDE.md "Indexing and sync".

- **One writer at a time.** Every write holds the `.codegraph` file lock (`utils::FileLock`).
  When another process holds it, `sync()` returns all zeros
  (`src/codegraph.rs::lock_failure_sync_result`); a real sync always has `files_checked > 0`.
  `query` then reads the index as it is.
- **A borrowed index is read, never written** (`src/sync/worktree.rs`): a nested worktree
  that finds the main checkout's `.codegraph/` walking up refuses `sync` and a bare `index`
  (`find_writable_codegraph_root`), and `query` reads it without syncing.
- **Background runs** (`src/sync/background.rs`): `init`/`index`/`sync` start the hidden
  `codegraph mir sync` detached, in its own process group; `CODEGRAPH_NO_BACKGROUND_SYNC=1`
  turns detached runs off.

## Indexing pipeline

- **Parallel parse, serial store** (`src/extraction/orchestrator/parse.rs::{read_and_parse, FILE_IO_BATCH_SIZE,
  PARSE_PIPELINE_DEPTH}`). Read + parse runs on the blocking pool and must not touch the orchestrator (the DB handle is not
  `Sync`). Peak memory is bounded by `(PARSE_PIPELINE_DEPTH + 1) × FILE_IO_BATCH_SIZE` files. Discovery uses `git ls-files`
  (recurses into embedded repos, `orchestrator/git.rs`) filtered by `ignore.rs::build_default_ignore`: the built-in defaults,
  root `.gitignore` and `.codegraphignore`. The defaults apply to tracked files too.
