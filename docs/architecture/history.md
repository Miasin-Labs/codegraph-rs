# Tool history and cross-session memory

## Tool-history flywheel

**Tool-history flywheel** (`src/history/`): a separate, global, redacted
SQLite DB of agent tool usage (`~/.codegraph/history.db`, created 0600;
`codegraph history ingest|show`) — never the per-project graph schema. Source
adapters (`history/sources/`: JFC logs, Claude Code transcripts, opencode's DB
opened `mode=ro` via its session/time index; prime-agent not yet) emit one
`RawToolCall` per *native call id*; `ToolEvent::from_raw` is the only way to
build a row and redacts every string (`history/redact.rs`) before deriving
anything from it. Rows are keyed on a hash of the native id (`call_key` UNIQUE +
`INSERT OR IGNORE`), so re-ingesting is a no-op; the schema is versioned by
`PRAGMA user_version` (`history/schema.rs`). `show` opens read-only and must
never create state.

On top of the call log sits a **cross-session memory** (schema v3: repos →
sessions → episodes → file touches, identifier lookups, build/test/commit
outcomes, co-edits): it stores only repo-relative paths, masked command
templates, error codes and index-known identifiers (others as hashes) — never
prompts, outputs or file contents. It is read by `codegraph history recall`,
the opt-in `codegraph_recall` tool (≤2 KB, 250 ms interrupt) and a ≤1 KB
digest the prompt hook adds on a session's first prompt.

Ingest is always a detached, budgeted `codegraph history ingest --incremental`
(single-writer lock); the hook and MCP only ever read. `CODEGRAPH_HISTORY=0`
turns the digest and background ingest off. Every read path (`read_digest`,
`last_ingest_ms`, `HistoryDb::open_read_only`, recall, `IndexProbe` into a
project's index) opens through `atlas::ro`, so it never creates a
`-wal`/`-shm` file.

## History × atlas join

**History × atlas join** (`src/history/atlas_join/`, federation phase 4): the
memory read per atlas project and across its links, read-only and bounded
(`history::deadline` interrupts; indexed, `LIMIT`ed queries in
`memory/queries.rs`). `HistoryScope` reconciles the keys: history folds a
worktree into its main checkout, the atlas has one row per checkout, so a
project reads every history repo recorded at its `repo_root`, its
`checkout_root`, or another registered checkout of the same repo (one history
repo → every atlas checkout of it), narrowed to a path prefix when the project
is nested in its checkout. Surfaces: `projects list` (`lastActivityMs`,
`sessions30d`; `--sort activity`, `--limit`), `projects show` ("Recent agent
activity" + one line per linked project), `history recall --project
<name|path> --related`, and MCP recall `related` (groups labelled by project;
a path means *this* project's path, so a dependent answers with its sessions
that touched it; related rows are trimmed before the project's own to keep ≤2
KB). Linked = code links either way (`cargo_path_dep`, workspace members, npm
file/workspace, `go_replace`) plus `same_remote`; never `nested_workspace`,
never a checkout of the same repo. The prompt digest gains at most ONE line
(code links only; ≤320 B; the block stays ≤1 KB by dropping its hot-files
line) naming linked projects with open failures or shared-code edits in the
last 7 days — no history read at all without code links, ~1 ms with them on
the real stores.
