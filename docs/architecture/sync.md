# Sync

How the index stays fresh (`src/sync/`, `CodeGraph::sync`). There is no file watcher and no
git hook: `codegraph sync`, and the sync `codegraph query` runs before it reads
(`src/bin/codegraph/index/query.rs::sync_first`), re-index the files added, changed or
removed since the last index. Binding rules: CLAUDE.md "Indexing and sync".

- **One writer at a time.** Every write holds the `.codegraph` file lock (`utils::FileLock`).
  When another process holds it, `sync()` returns all zeros
  (`src/codegraph.rs::lock_failure_sync_result`); a real sync always has `files_checked > 0`.
  `query` then reads the index as it is.
- **A linked git worktree is its own project, seeded from the main checkout**
  (`src/directory.rs`, `src/sync/seed.rs`). Detection reads the filesystem only: `<root>/.git`
  is a `gitdir:` file and that admin directory holds `commondir`. `get_codegraph_dir` is
  `<root>/.codegraph` when it holds `codegraph.db` (an explicit `init`), else
  `<admin dir>/codegraph/` (`<common .git>/worktrees/<name>/codegraph/`: git removes it with
  the worktree, `git status` never shows it, nested or outside the checkout alike), and
  `find_nearest_codegraph_root` stops at the worktree root. The first `query`, `sync` or bare
  `index` there finds no index and calls `seed_worktree_index`: SQLite's online backup of the
  main checkout's `codegraph.db` (opened through `db::ro`, `immutable` when nobody holds its
  lock and its WAL is empty, so nothing beside it is created or touched) into a temporary name
  under the worktree index's file lock, renamed into place; two concurrent first queries seed
  once. The snapshot holds only root-relative paths. The ordinary sync then re-reads the files
  whose content hash differs (a new, changed or removed file), and one stderr line says how
  many. With no main index: "not initialized", naming the main checkout. `init` in a worktree
  makes `<root>/.codegraph` as before.
- **Compiler layers of a seeded worktree are the main checkout's, read-only.** No background
  `mir sync`/`llvm sync` runs (`layer_enabled` is false: `directory::borrowed_layer_root`);
  `sql::open` attaches the main stores as `mir`/`llvm` (`read_db_path`), so `current` compares
  their file hashes with the worktree's disk. `flow()`/`complexity()` answer an unchanged file
  from them and a changed one from the syntax graph, never compiling
  (`mir::query::lookup`, `flow/c.rs`).
- **A still-borrowed index is read, never written** (`src/sync/worktree.rs`): a clone or
  directory nested in an indexed checkout (not a linked worktree) finds the outer `.codegraph/`
  walking up, `sync` and a bare `index` refuse it (`find_writable_codegraph_root`), and
  `query` reads it without syncing. A refused `sync --quiet` exits 1 silently: the refused
  index is another checkout's, so writing its `errors.log` would break the rule.
- **Background runs** (`src/sync/background.rs`): `init`/`index`/`sync` start the hidden
  `codegraph mir sync` detached, in its own process group; `CODEGRAPH_NO_BACKGROUND_SYNC=1`
  turns detached runs off.

## Indexing pipeline

- **Parallel parse, serial store** (`src/extraction/orchestrator/parse.rs::{read_and_parse, FILE_IO_BATCH_SIZE,
  PARSE_PIPELINE_DEPTH}`). Read + parse runs on the blocking pool and must not touch the orchestrator (the DB handle is not
  `Sync`). Peak memory is bounded by `(PARSE_PIPELINE_DEPTH + 1) × FILE_IO_BATCH_SIZE` files. Discovery uses `git ls-files`
  (recurses into embedded repos, `orchestrator/git.rs`) filtered by `ignore.rs::build_default_ignore`: the built-in defaults,
  root `.gitignore` and `.codegraphignore`. The defaults apply to tracked files too.
