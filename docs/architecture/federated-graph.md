# Federated graph: projects, checkouts and dependencies

One code graph across every project on the machine and the dependencies they
pin — without one monolithic database.

## Why federated, not one global DB

- **Write isolation.** SQLite has one writer per database. Per-checkout
  indexes let every file watcher and `codegraph sync` write independently; a
  single global DB would queue them all behind one lock — the class of stall
  that made the prompt hook time out.
- **Lazy migrations.** A schema or extractor bump upgrades each index on its
  next sync. One database would have to migrate everything (80 GB across 272
  indexes on the development machine) at once.
- **Checkout semantics.** Worktrees and clones of one repo hold different
  code; each checkout keeps its own index (`src/directory.rs` checkout rules).
- **Shared where sharing is real.** Dependency versions *are* identical across
  projects (3,628 crate sources in one cargo registry here), so they are
  indexed once and shared. Cross-project relationships live in a small global
  graph that points at the shards.

## Layout

```mermaid
flowchart TB
  subgraph G["codegraph_home() — $CODEGRAPH_HOME or ~/.codegraph (0700)"]
    ATLAS["atlas.db<br/>projects · checkouts · remotes (credentials stripped)<br/>project ↔ project links: path deps, workspaces, go replace"]
    REG["deps/registry.db<br/>dependency versions + shard state<br/>project → ecosystem/name@version"]
    SHARDS["deps/&lt;ecosystem&gt;/&lt;name&gt;-&lt;version&gt;/<br/>one codegraph DB per dependency version<br/>built once, shared, read-only to queries"]
    HIST["history.db<br/>repos → sessions → episodes<br/>files, symbols, outcomes"]
  end
  subgraph P["per checkout"]
    A["&lt;project A&gt;/.codegraph/"]
    B["&lt;project B&gt;/.codegraph/"]
  end
  A -- "calls into serde@1.0.210" --> SHARDS
  B -- "calls into serde@1.0.210" --> SHARDS
  A -- "cargo path dep" --> B
  ATLAS --- A & B
  REG --- SHARDS
  HIST -. "repo root → every checkout of it<br/>(worktrees fold into the main one)" .- ATLAS
```

## Contracts

- `crate::directory::codegraph_home()` / `ensure_codegraph_home()` is the only
  way to find the machine-wide directory.
- A project is identified by its canonical checkout root path; that string
  joins `atlas.db`, `deps/registry.db` and `history.db`.
- Global databases are versioned with `PRAGMA user_version` and idempotent
  migrations, opened WAL with a busy timeout, written in short transactions,
  and opened read-only (creating nothing) on query paths.
- Writes happen on CLI write paths (`init`/`index`/`sync`) or in detached,
  budgeted background processes — never inline in the prompt hook or an MCP
  request.

## Phases

1. **Atlas** (`src/atlas/`, `codegraph projects`) and **dependency store**
   (`src/deps/`, `codegraph deps`): registration, discovery, lockfile parsing,
   source location, shard builds.
2. **Cross-shard resolution** (done for Rust — `src/resolution/external/`):
   a project's unresolved references resolve into its dependency shards and
   linked projects' indexes; edges record the target graph; dependency
   signatures type call chains. See below.
3. **Cross-shard queries** (done — `src/federation/`): `node`, `callers`,
   `callees`, `impact`, `explore` follow edges into shards and linked
   projects; a projects view (`codegraph_projects`, `search` over
   `projects`); "who across my projects calls X". See below.
4. **History join** (done — `src/history/atlas_join/`): session memory
   keyed to atlas projects and followed across their links. See below.

## Cross-shard resolution (phase 2)

In-project resolution runs first and is unchanged. What it leaves in
`unresolved_refs` is then examined by the external pass
(`resolution/external/pass.rs`); only a reference whose target is *one*
item of a graph the project reaches becomes an edge — ambiguity, overloads
and unknown receiver types produce nothing.

**Reachable graphs** (`external/graphs.rs::discover`, read-only, opens no
graph): the dependency versions `deps/registry.db` records for the project
(registry and git sources, direct and transitive) whose shard `meta.json`
this build can read, and the atlas's `cargo_path_dep` links from the project
into another registered project (the path dependency's crate is a directory
of that project; it resolves in that project's own index). Each graph is
keyed by the name code uses for its crate (`[lib] name`, else the package
name with `-` → `_`; for a link, the dependency key). Two versions under one
name resolve to the direct one; otherwise the name is left out. A missing or
unreadable shard is skipped silently (`skipped.noShard`).

**What resolves where (Rust).**

| Reference | Looked up | `resolved_by` |
|---|---|---|
| `serde_json::from_str`, `Node::new` after `use tree_sitter::Node`, `linkscope::deep::helper` | the path as `crate::…` from the crate's library root in its graph: module layout + `pub use` (`match_rust_path`), then another crate's re-export (`pub use clap_builder::*`, ≤2 hops), then the one item of that shape in the crate | `qualified-name` / `re-export` |
| bare `from_str(..)`, `impl Serialize for X`, `x: Regex` brought in by a `use` | the same, from the `use` path | `import` |
| `recv.m(..)`, `recv` typed by an annotation/binding to a dependency type | `Type::m` in that crate — exactly one, callable from outside | `instance-method` |
| `a.b().m(..)` (dropped receiver) typed through project types | same | `receiver-chain` |
| any receiver whose type came through a dependency's declared return or field type (`conn.prepare(q)?.query_map(..)`) | same | `dependency-chain` |

Chain typing is the in-project inference (`name_matcher/receiver/rust`) run
with a context whose `ResolutionContext::foreign_types()` answers from the
graphs (`resolution/foreign.rs`): a dependency method's signature return type
continues the chain, written text resolved in *that* crate's file (its `use`
declarations, a bare name in the file's own module; `Self` = the owner;
`Option`/`Result`/iterator adaptors as before). An external type carries its
path inside the crate (`Home::External { krate, path }`: `regex::bytes::Regex`
is `["bytes", "Regex"]`), so same-named types of one crate are told apart by
the file their path resolves to. A method lookup follows what Rust's method
resolution follows: a type alias to its aliased type (`StableDiGraph` →
`StableGraph`), a `Deref` impl's `Target` when the type has no such method
(`CachedStatement` → `Statement`), and an inherent method before trait-impl
methods of the same name. A type no reachable graph defines, a generic
parameter, overloads (`impl From<i8> for Value` + `impl From<String> for
Value` both index as `Value::from`; only `cfg` twins count as one), a
private inherent item, and anything the in-project pass would not guess all
end the chain. In-project contexts return `None`, so in-project results are
exactly as before (the edge sets of both measured projects are identical).

**Edge model** (`external_edges`, schema v10; `db/queries/statements/
external_edges.rs`):

| Column | Meaning |
|---|---|
| `source` | the referencing node in this project (FK, `ON DELETE CASCADE`) |
| `kind` | `calls` (`instantiates` for a tuple-struct constructor), `references`, `implements`, `extends` |
| `target_graph_kind` | `dependency` \| `project` |
| `target_graph_key` | `crates/<name>-<version>` (the shard directory under `codegraph_home()/deps/`) \| the linked project's canonical root (the atlas key) |
| `target_node_id` | the node's id in that graph when resolved (ids are hashes of file/kind/name/line, so stable while the item does not move) |
| `target_name`, `target_qualified_name`, `target_kind`, `target_file_path`, `target_line` | the target's identity, `file_path` relative to that graph's root (shard: the dependency's source dir; project: its root) |
| `reference_name`, `line`, `col`, `metadata` | the reference as written — enough to restore it to `unresolved_refs` |
| `confidence`, `resolved_by`, `created_at` | how |

Read API on `QueryBuilder`: `insert_external_edges`,
`get_outgoing_external_edges(source_ids)`, `get_external_edges_into(key,
target_node_id?)`, `count_external_edges`, `external_edge_graph_keys`,
`restore_external_edges(keys)`; `CodeGraph::get_external_edges(node_ids)`.
In-project `edges` never point outside the database.

**Contract for phase 3.** To follow an edge: `dependency` → open
`DepsHome::shard_dir` of the key read-only (`ShardHandle::open_dir`),
`project` → the root's `.codegraph/codegraph.db` through `atlas::ro`; look
the target up by `target_node_id`, and when a rebuilt/re-indexed graph no
longer has that id, by (`target_qualified_name`, `target_kind`,
`target_file_path`). The reverse direction ("who across my projects calls
X") is `get_external_edges_into(key, id)` over each project that uses the
graph (`Registry::users_of`, atlas `links_to`). Callers never re-resolve.

**Re-resolution.** The pass records the graph fingerprints it completed
against (`project_metadata.external_resolution`: shard `built_at`/extractor/
source fingerprint, linked project's `last_indexed`/node count). When they
change — a shard built, rebuilt or removed, a lockfile bump, a linked project
re-indexed — the next full-mode pass restores the edges into changed or
vanished graphs and re-examines every unresolved Rust reference; otherwise it
examines only what this run left unresolved. A full pass cut short by its
budget records the last row it finished (`project_metadata.
external_resolution_resume`, with the graphs it ran against); the next pass
over the same graphs continues from there instead of restarting, so a
project too large for one budget still gets through. Everything is
idempotent: resolved references are gone from `unresolved_refs`. `codegraph deps build` queues a
detached `codegraph sync` for each indexed project using a shard it just
built (`deps::trigger::queue_reresolution`, ≤8 projects), and every CLI
`sync` checks anyway.

**Where it runs.** CLI `init`/`index`/`sync` after registering the project
(full mode: examines everything after an index, the changed files'
references after a sync, everything on a graph change); the file watcher's
syncs (incremental: only the references that sync left, no restoring); the
background sync above. Never an MCP request or the prompt hook (the MCP
catch-up sync leaves it off). `CODEGRAPH_EXTERNAL=0` turns it off.

**Bounds.** Budget `CODEGRAPH_EXTERNAL_BUDGET_MS` (60 s full, 5 s
incremental). Graphs open read-only (`mode=ro&immutable=1` shards; linked
indexes through `atlas::ro`, so no `-wal`/`-shm` appears beside them), at
most `CODEGRAPH_EXTERNAL_MAX_OPEN` (32) per worker, LRU-closed, a failed open
not retried in the pass; lookups are memoized per pass. A full pass runs
over the in-memory project snapshot on up to 8 threads, each with its own
graph handles; a method-name pre-filter (every reachable crate's method
names, read once per full pass) skips receivers no crate could answer. Each
report lists the most frequent references it could place in a reachable
crate but not answer (`misses`, printed by `index -v`/`init -v`).

Measured (2026-09, clean copies, scratch home with every dependency shard
built): codegraph-rs 91k unresolved Rust references examined in ~0.6 s on 8
threads (8,168 edges into 251 dependency graphs, ~470 read-only opens);
iphonern 9.4k in ~0.2 s (1,159 into dependencies, 46 into the linked
`linkscope` index). A one-file `sync` of codegraph-rs pays ~40 ms (discovery
~4 ms + a sequential pass over that file's references).

**Dependency method names.** The per-crate `.api` artifacts
(`resolution/rust_deps/`) stay: they feed the in-project refusal rule
(`is_rust_dependency_method`), which must hold from the first index (shards
come later, from a detached builder), load in ~1 ms on every resolver start
including the watcher and MCP catch-up (opening dozens of shard databases
would not), and not change in-project results when shards appear. Where a
shard is ready, the external pass does what the name list could only
approximate — it resolves the typed call into the shard.

**rustdoc API indexes.** Where a shard carries the compiler's description
of its crate — rustdoc JSON, indexed at build time into `api/<crate>.json`
(`deps/rustdoc/`) — the external pass answers from that alone
(`external/rust/api.rs`) and the heuristics above are the fallback for
graphs without one. The toolchain's index comes from rustup's
`rust-docs-json` component of the same toolchain as its `rust-src` (release
and commit must match); a dependency's from `cargo +rustc-master rustdoc
--output-format json`, opt-in (`CODEGRAPH_DEPS_RUSTDOC=1`), offline and
bounded, in the CLI's shard builds only. Unknown `format_version`s are
refused: the shard is built as before.

```mermaid
flowchart LR
  JSON["rustdoc JSON<br/>(format 61)"] --> IDX["API index<br/>public paths · paths of definition<br/>impls · blanket impls · traits"]
  IDX --> REC["reconcile shard nodes<br/>lost items added · hoisted methods renamed"]
  IDX --> P["path: re-exports and globs across indexes<br/>→ item → node by file+line"]
  IDX --> M["recv.m(): rustc's probe<br/>inherent → traits in scope → deref"]
```

| Question | Answered by |
|---|---|
| `std::task::Poll::Ready` (`pub mod task { pub use core::task::*; }`) | std's `task` globs `alloc::task` and `core::task`; exactly one has `Poll` |
| `std::io::Error::new` | std re-exports `core::io::Error`; `new` is in alloc's `impl Error` — an incoherent impl rustdoc omits, found in the shard |
| `x.len()`, `x: Vec<u8>` | `Vec`'s inherent `len` before `[T]::len` behind `Deref` |
| `s.to_string()`, `s: &str` | no inherent `to_string`; `impl<T: Display + ?Sized> ToString for T` applies (`str: Display`), `ToString` is in the prelude |
| `file.read_to_string(..)` | `Read::read_to_string` only when `Read` is imported (or glob-imported from a module the index lists) |
| `AtomicBool::new` | `type AtomicBool = Atomic<bool>` picks `impl Atomic<bool>` among `Atomic<*mut T>`, `Atomic<u8>` … |

Items the grammar lost get nodes at build time (the toolchain: ~800 added,
~530 hoisted methods renamed `Owner::name`), so an answer always lands on
a node of the shard.

**Other languages.** npm `.d.ts` and Go module shards are discovered by the
same registry but not yet resolved: `discover` keeps `crates` only and
`external::rust` is the one resolver. A TypeScript/Go resolver plugs in as a
sibling of `external/rust/` (imports → the package's exported symbols) with
its ecosystem admitted in `graphs.rs`.

## Cross-shard queries (phase 3)

The graph tools answer across graphs from the edges phase 2 recorded; they
never resolve anything themselves. `src/federation/` is the read layer both
the MCP tools and the CLI use.

```mermaid
flowchart LR
  Q["tool call<br/>callees · node · callers · impact · explore"] --> P[("this project's index<br/>edges + external_edges")]
  Q --> GS["GraphSet (one per call)<br/>deadline · ≤16 open graphs, LRU · failures not retried"]
  GS -- "follow: dependency key" --> SH[("shard<br/>mode=ro&amp;immutable=1")]
  GS -- "follow: project key" --> LI[("linked project's index<br/>atlas::ro")]
  GS -- "who uses graph G" --> USERS["registry users_of(G)<br/>atlas links_to(G): cargo_path_dep"]
  USERS -- "≤16 projects" --> UI[("each user's index, read-only<br/>external_edges into G")]
  SH -. "source window" .-> SRC["dependency source dir<br/>(never the network)"]
```

**Following an edge** (`GraphSet::follow`): a `dependency` key names a
directory under `deps/` (`<ecosystem>/<one component>`, anything else is
refused) opened through `ShardHandle::open_dir`; a `project` key is a
canonical root whose index opens through `atlas::ro` when its schema is in
the readable range. The target is looked up by `target_node_id`; when a
rebuilt shard or re-indexed project no longer has that id, by qualified
name + kind + file (the nearest to the recorded line), else the one item of
that qualified name and kind in the graph. A missing shard or index, an
unreadable one, or a spent budget yields `Target::Unavailable` — the row
still shows the place the edge recorded, with "target not available (shard
not built | project index missing | graph unreadable | out of time)".

**The reverse direction** (`callers_across`, `impact_across`): the users of
a graph are the registry's `users_of` for a dependency version (the shard's
`meta.json` names it) and the atlas projects that link to a project by
`cargo_path_dep`. Each is opened read-only and asked for its
`external_edges` into the graph whose target is one of the items — by id,
or by qualified name + kind + file for edges recorded before the target
graph was rebuilt (`get_external_edges_into_targets`). A user whose index
cannot hold the answer is skipped with a reason: no index, older than
external edges (schema < 10), external resolution never ran (no
`external_resolution` or resume mark and no edges), unreadable, out of
time, over the project cap. A project whose last pass was cut short is
read but marked incomplete. Callers are listed code before tests, then by
file and line. Impact adds, per dependent project, its *entries* (symbols
referencing anything in the blast radius — the symbol plus its in-graph
dependents, ≤256) and their own dependents up to `depth - 1` inside that
project, the crossing counting as one level.

**A symbol that lives elsewhere** (`GraphSet::resolve_symbol`): a `::`
path whose first segment is a crate the project reaches
(`serde_json::from_str`, `linkscope::event_fields`) is looked up with phase
2's path lookup — `crate::…` from the crate's library root, re-exports
followed — else by name and qualified suffix; a bare name needs `graph`
(`serde_json`, `serde_json@1.0.150`, a linked project's name). Only when
the project itself has no such symbol.

| Surface | Across graphs |
|---|---|
| `codegraph_callees` | "In other graphs": each external call edge followed (`- Connection::prepare (method) - rusqlite@0.40.1 src/lib.rs:781`); a foreign symbol's callees inside its graph |
| `codegraph_callers` | "Callers in other projects", grouped by project, `Not read: <project> (<reason>)`; a foreign symbol's callers inside its graph and in every project using it |
| `codegraph_impact` | "Across projects": per dependent project, entries + their dependents, capped (40 a project); a foreign symbol measured in its graph first |
| `codegraph_node` | `external` rows (what the symbol references elsewhere, followed); a foreign match carries `graph`, an absolute `file`, its signature, a short source window (≤40 lines, `includeCode` ≤300) read from the dependency's source dir or the linked checkout, and this project's call sites as `callers` |
| `codegraph_explore` | `external`: the ≤8 most-called targets of the shown files' symbols in other graphs (graph, symbol, place, signature, calling symbol, call count), room reserved from source, shed before related rows |
| `codegraph_search` | `projects: "linked" \| "all" \| [names]`: the atlas's projects searched read-only (≤32 / ≤64 projects, never opened as session projects), one ranking, hits tagged with the project root |
| `codegraph_projects` (opt-in) | the atlas's projects (name, root, languages, link counts), or one project's links either way, dependency counts (with a shard), and external edges per graph |
| CLI `callers`/`callees`/`impact` | the same sections as text and in `--json` (`external[].graphLabel/unavailable`, `otherProjects`, `skippedProjects`); `node` goes through the MCP handler |

**Session ledger.** A foreign definition's `file` is absolute, so the
per-connection ledger records its lines under that path — a re-read comes
back `alreadySent`, and a dependency's `src/lib.rs` is never mistaken for
the project's own.

**Bounds.** One `Deadline` per call (`CODEGRAPH_FEDERATION_DEADLINE_MS`,
default 2.5 s): steps check it before opening a graph or reading a
project, and a watchdog interrupts every connection it watches when it
passes. ≤16 graphs open per call (LRU), ≤16 user projects read
(`CODEGRAPH_FEDERATION_MAX_PROJECTS`), ≤400 edges read per project for
callers (1,000 for impact), per-project caps on what is listed, and every
text or payload inside the MCP output budget. `CODEGRAPH_FEDERATION=0`
stops the tools following edges (the CLI then lists edges as recorded);
the projects view and a scoped search still read the atlas. Every open is
read-only and creates nothing (tests pin the shard store, the linked
index and the dependency sources unchanged).

Measured (2026-09, release build, scratch home; clean copies of
codegraph-rs, `linkscope`, `unlace` and `iphonern` with their path
dependencies pointing at each other; every direct dependency's shard built;
the phase-2 pass run — unlace 221k references into 186 dependency graphs
and 439 into linkscope, iphonern 1,159 + 46, codegraph-rs 8,241). MCP over
stdio, the one text block the model reads, median of three calls, with
following off → on:

| Question | Answer | Size | Latency |
|---|---|---|---|
| callees `read_session` (codegraph-rs) | 10 in-project + 5 followed into rusqlite@0.40.1 / serde_json@1.0.150 | 1.2 KB | 5.6 → 7.3 ms |
| node `serde_json::from_str` (codegraph-rs) | `src/de.rs:2709` of serde_json@1.0.150, its 6 lines from the registry source, 12 of 105 call sites here | 1.8 KB | 19 ms |
| callers `serde_json::from_str` | 4 inside serde_json; 105 in codegraph-rs, 5 in iphonern; linkscope: none | 2.4 KB | 19 ms |
| callers `event_fields` (linkscope) | 1 in-project; iphonern 3, unlace 14 | 1.7 KB | 3.4 → 5.7 ms |
| impact `event_fields`, depth 2 (linkscope) | 3 in-project; 187 across — iphonern 3 in + 5, unlace 14 in + 26 listed (+139, tests last) | 2.4 KB | 1.8 → 8.9 ms |
| node `linkscope::event_fields` (iphonern) | linkscope `src/trace.rs:160` window + 3 iphonern call sites | 1.2 KB | 12 ms |
| explore "how does read_session read opencode sessions from sqlite" | 7 files of source + 8 `external` rows (rusqlite `Connection::prepare_cached` ×30 …, 1.7 KB) | 21.8 KB | 105 → 109 ms |
| search `projects: "linked"` / `"all"` (iphonern) | 10 hits in linkscope / 3 hits over 4 projects | 3.3 / 1.2 KB | 5.5 / 100 ms |
| projects `.` (codegraph-rs) | 268 dependencies (71 direct, 267 with a shard); edges into 34 graphs, tree-sitter@0.26.9 2,349 first | 1.8 KB | 11 ms |

The CLI commands take 10–40 ms end to end. No file appeared in any other
project's `.codegraph/` or in the shard store.

## History join (phase 4)

History and the atlas key a project by a path, but not the same one:
history folds a linked worktree's sessions into the repository's main
checkout (so every session in a repository shares one memory), while the
atlas keeps one row per checkout and groups worktrees by `repo_root`.
`HistoryScope` reconciles them explicitly — an atlas project reads every
history repository recorded at

- its `repo_root` (the main checkout, where history folds worktrees),
- its own `checkout_root`, and
- the `checkout_root` of any other registered checkout of the same
  repository (a worktree history could not fold, e.g. one whose `.git`
  file points at its admin dir by a relative path),

so one history repository maps to every atlas checkout of that repository.
A project nested inside its checkout (an index below the repository root)
narrows to its repo-relative path prefix. Projects outside a repository
have no history.

**Linked projects** are the atlas's code links, either way —
`cargo_path_dep`, Cargo/npm workspace members, npm `file:`/`link:` deps,
go `replace` (a *dependency* when this project names it, a *dependent*
when it names this project) — plus `same_remote` clones.
`nested_workspace` research checkouts and other checkouts of the same
repository are not linked (the latter share its history). For a
dependency the *shared code* is the dependency itself (any session's edits
to its files count); for a dependent it is this project (edits to this
project's files by the dependent's sessions, which history records as
cross-repository touches).

| Surface | What it adds |
|---|---|
| `codegraph projects list` | `lastActivityMs` (latest call, or touch of its files), `sessions30d`; `--sort activity`, `--limit` |
| `codegraph projects show <p>` | "Recent agent activity": last 3 episodes, hot files (30d), failures not fixed since (14d); one line per linked project |
| `codegraph history recall --project <name\|path> --related` | the project by atlas name; linked projects' matches, labelled (a path means *this* project's path: a dependent answers with its sessions that touched it) |
| MCP `codegraph_recall` `related: true` | the same groups (`related[]`: `project`, `relation`, episodes/symbols/failures), still ≤ 2 KB — related rows are trimmed before the project's own |
| prompt-hook digest | at most one line (≤ 320 B; block ≤ 1 KB) naming linked projects with open failures or shared-code edits in the last 7 days; skipped — without opening history — when the project has no code links |

**Bounds.** Every store — `history.db`, `atlas.db`, and a project index an
"unchanged since" mark consults — is opened read-only through `atlas::ro`
(`mode=ro`, or `immutable=1` when no writer's `-wal`/`-shm` exist), so no
read creates a file. Queries are indexed and `LIMIT`ed; a deadline
interrupts what outlasts its caller (1 s for the CLI views, 250 ms for
recall, 100 ms for the digest line). On the development machine (342
projects, 190 MB history): `projects list` ~50 ms end to end; the digest
~0.3 ms without code links and ~1–1.3 ms with them (target < 5 ms).
Nothing new is ingested or stored for the join: it reads what `history
ingest` already keeps, under the same privacy rules (repo-relative paths,
masked command templates, error codes).

## Implementation reference

What the code does today, phase by phase (moved from CLAUDE.md; binding rules
stay there, measurements are in docs/evidence.md#cross-graph).

### Atlas (phase 1)

`src/atlas/` keeps `codegraph_home()/atlas.db` (0600, WAL, `PRAGMA
user_version` migrations in `atlas/schema.rs`): a small global graph *about*
the per-checkout indexes, which stay the write-local shards (one global writer
would serialize every watcher and migration). `deps/` (shared dependency
graphs + `deps/registry.db`) is a separate module; the join key between them
is the project's canonical root (`atlas::canonical_root`).

- **Rows.** `projects` = one row per indexed checkout (no separate checkouts
  table): git facts read from `.git` files only (normalized remote,
  credentials stripped + redacted — `atlas/remote.rs`; branch/head; linked
  worktrees share `repo_root`, separate clones share `remote`), index stats,
  status `ok|missing|stale-schema|unreadable`. `project_links` = `from →
  to_path` + `LinkKind` + evidence (manifest, line); `to_project` is the
  nearest registered root at/above `to_path`, re-resolved on every write
  (`relink`), and `same_remote`/`nested_workspace` are derived from the rows.
  Manifests (`atlas/manifest/`): Cargo path deps/`[patch]`/workspace members,
  npm/pnpm workspaces and `file:`/`link:`/`workspace:` deps, go.mod local
  `replace` — never lockfiles or registry versions (that is `deps/`).
- **Writers.** CLI `init`/`index`/`sync` register after success
  (`register_after_write`, silent unless it fails; git hooks' `sync --quiet`
  keeps the atlas fresh); `codegraph projects scan|register|prune`. Facts are
  gathered first; the write is one `BEGIN IMMEDIATE` transaction with a 1.5 s
  busy timeout, and contention is skipped and reported, never waited out. MCP
  never writes it: opening a project does one read-only lookup and, if unknown
  or >24 h old, spawns a detached `codegraph projects register`
  (`atlas/background.rs`; `CODEGRAPH_NO_BACKGROUND_SYNC=1` disables).
  `CODEGRAPH_ATLAS=0` turns registration off.
- **Never write another project's `.codegraph/`.** Index stats open the
  project DB through `atlas/ro.rs`: `mode=ro` only when its `-wal` and `-shm`
  already exist, else `immutable=1` (a plain read-only open of a WAL DB
  *creates* those files). Exact node/edge `COUNT(*)` runs under an interrupt
  deadline and falls back to `files.node_count`/`sqlite_stat1` estimates
  (`countsExact: false`). Readers (`Atlas::open_read_only`) create nothing.
- **Agent activity (phase 4).** `projects list|show` and `recall --related`
  read `history.db` through the history × atlas join (see "History × atlas
  join" above); the atlas itself stores no activity.
- **Tests.** Every test that spawns the `codegraph` or MCP binary sets
  `CODEGRAPH_HOME` (under `CARGO_TARGET_TMPDIR`) so registrations never touch
  the developer's atlas; lib tests use explicit atlas paths (the
  `directory.rs` test owns the `CODEGRAPH_HOME` env var in that binary).

### Cross-graph resolution (phase 2)

`src/resolution/external/` (contract: `docs/architecture/federated-graph.md`).
After in-project resolution, what is still unresolved resolves into the
project's dependency shards (`deps/registry.db` versions with a readable
shard) and the projects the atlas links it to by `cargo_path_dep` (that
project's own index), as `external_edges` rows (schema v10: target graph kind +
key `crates/<name>-<ver>` or the linked canonical root, target node
id/name/qualified name/kind/file/line, and the reference as written so it can
be restored). In-project `edges` and in-project results are untouched: the
external pass only reads `unresolved_refs`, and the in-project contexts'
`ResolutionContext::foreign_types()` is `None`.

- **Rust** (`external/rust/`): paths and `use`d names go to the crate their
  first segment names (`crate::…` from its lib root via `match_rust_path`,
  then another crate's `pub use` ≤2 hops — at the root or through a module's
  own `pub use self::…` chain (≤4 in-crate hops: `std::ffi::CString` →
  `alloc`) — then the unique item of that shape); a method on a re-exported
  type is looked up in its defining crate, and `lookup_method` returns the
  graph it was found in; `recv.m()`/dropped receivers go to `Type::m` of the
  crate whose type inference found, typing chains through dependency return
  types (`resolution/foreign.rs` → `external/declarations.rs`). External types
  carry their in-crate path (`Home::External { krate, path }`) so
  `regex::Regex` and `regex::bytes::Regex` stay apart; method lookup follows
  type aliases, `Deref::Target` (only when the type has no such method) and
  prefers the one inherent method over trait impls, as rustc does. Exactly one
  target or nothing: overloads (`impl From<X> for T` ×n, all `T::from`),
  private inherent items, and unknown/generic types resolve to nothing; only
  `cfg` twins count as one item. Private methods are admitted only inside a
  `trait`/`impl … for` (the index records trait-impl methods without `pub`).
  All of that is the fallback: **a graph with a rustdoc API index answers from
  it alone** (`external/rust/api.rs`; `EXTERNAL_RESOLUTION_VERSION` 4). Paths
  walk its public paths (+ `defined`), `External` re-exports and `globs` hop
  across crates' indexes (≤8; a glob needs exactly one crate to answer), a
  trailing member is a variant, the one inherent item, else the one trait
  item. `recv.m()` is rustc's probe: per auto-deref step (`Deref` impls'
  `Target`), inherent methods with `self` first (impls in every toolchain
  crate, `for_args`-filtered, plus `incoherent` ones), then trait methods —
  the impl's own or the trait's provided one; blanket impls of toolchain
  crates above the type's own when it has every bound — only of traits in
  scope (`scope.rs` `TraitScope`: std's `prelude::rust_2021`/ `2024` traits,
  `use`d ones — `use Trait as _`, which the use leaves drop, read from the
  file's text — fn-local ones in the same fn; an inline-module use or a glob
  of an indexed module is "maybe", any project/unknown glob makes every
  non-prelude trait "maybe"); a "maybe", an unchecked blanket bound, or a
  trait no index describes that may define `m` (the project's, or an imported
  crate's without an index) answers nothing. A `dyn Trait` receiver gets the
  trait's own method. Items become nodes by file + name + kind spanning the
  rustdoc line (`reconcile::matching_node`); an item without a node answers
  nothing, and a path the index lacks is not guessed. Also only with `std`'s
  index: a bare prelude name (`Ok`, `Some`, `Vec`, `drop`, `Clone` in `impl
  Clone for`) when nothing in the file can shadow it (no `use` binds it, no
  glob could bring it, no item of the file has it; `#[derive(..)]` lines
  skipped — the derive macro, not the trait), a string/char literal receiver
  typed `str`/`char` (`"a".to_owned()`, metadata `receiver` or the line's
  text), and a bare type name recorded from `fmt::Result` re-read as the path
  written. The receiver inference's stand-ins are not types:
  `std::collections::hash_map::Entry` (any map's `entry`) resolves nothing,
  `std::slice::Iter` (any container's `iter`) only a trait's own method
  (`Iterator::map`). For chain typing (`Declarations::method_return`) a
  toolchain method's generic return (`Option<&mut T>`, `Enumerate<Self>`, a
  bare `T`) is left to inference's own wrapper table
  (`ADAPTED`/`ADAPTED_METHODS`, mirroring `adaptors.rs`; maps'/sets' iterators
  keep their real types), and a chain head `Type::assoc(..)` answers with the
  associated fn. `Type::f(..)` paths never take a blanket impl (an impl of a
  foreign trait for a foreign type — alloc's `From<Arc<W>> for Waker` — is in
  no crate's JSON). `CODEGRAPH_API_TRACE=1` prints every reference, receiver,
  lookup and declared return (per thread).
- **PHP into Composer shards** (`external/php/`; PHP references are examined
  once a Composer shard is reachable): a class the project does not define
  (`php_classes::resolve_class_name` → `External(fqn)`) is looked up in the
  package whose `composer.json` `psr-4`/`psr-0` prefix holds it (classmap
  packages for any class), its methods PHP's way across packages (lineage,
  vendor traits, `external_parent`, ≤8 hops). Resolved: vendor `Class::m()`
  (`qualified-name`, 0.9); what a project class inherits from a vendor
  ancestor/trait — `$this->m()` (the call site's text starts `$this->`; a bare
  name is recorded for both), `Job::dispatch()`, `parent::m()` (`inherited`,
  0.9); calls a vendor class forwards by `__callStatic`/`__call` to the
  classes its docblocks name, `@see` (static only) then `@mixin`, a class's
  method before an interface's, `Testing` namespaces (fakes) last
  (`forwarded`, 0.75 — Laravel facades and managers from vendor code, no
  facade table: `Auth::login` → `SessionGuard::login`, `DB::table` →
  `Connection::table`); `phpFunction` calls by
  `php_functions::candidate_names` to the one function of that qualified name
  in a package's `autoload.files` (`function`, 0.9: `collect`,
  `Safe\preg_match` only where `use function` imports it);
  `extends`/`implements`/`new` of vendor classes (0.95).
- **When**: CLI `init|index|sync` after registration (full mode), the file
  watcher (incremental: only that sync's leftovers), and the detached `sync`
  that `deps build` queues for projects using a shard it built
  (`deps::trigger::queue_reresolution`, ≤8). Never MCP requests or the hook.
  Graph fingerprints in `project_metadata.external_resolution` decide when a
  full pass restores stale edges and re-examines everything; a pass its budget
  cut short resumes from `external_resolution_resume`.
- **Bounds**: 60 s full / 5 s incremental (`CODEGRAPH_EXTERNAL_BUDGET_MS`),
  ≤32 open graphs per worker (`CODEGRAPH_EXTERNAL_MAX_OPEN`), ≤8 workers over
  the project snapshot, lookups memoized per pass, read-only opens that create
  nothing (tests pin it). `CODEGRAPH_EXTERNAL=0` turns it off,
  `CODEGRAPH_EXTERNAL_TRACE=1` prints phase timings. Contexts that hold the
  graph in memory must answer `get_nodes_by_name_and_kind` without copying
  every same-named node (`fmt` names thousands of methods; this was 2/3 of the
  pass before), and a wrapping context must delegate it.
- **Surfaces**: the graph tools follow these edges (phase 3, below).

### Cross-graph queries (phase 3)

`src/federation/` (contract + measurements:
`docs/architecture/federated-graph.md`) is the read side of phase 2, shared by
the MCP tools and the CLI; it never resolves. One `GraphSet` per call opens
other graphs read-only and creating nothing (shards `ShardHandle::open_dir`, a
dependency key must be `<ecosystem>/<one dir>`; project indexes through
`atlas::ro` in the readable schema range), ≤16 at a time (LRU), failures not
retried, under one `Deadline` (`CODEGRAPH_FEDERATION_DEADLINE_MS`, 2.5 s; a
watchdog interrupts watched connections, steps check `expired()` first).

- **Follow** (`follow`): target by `target_node_id`, else qualified name +
  kind + file (nearest line), else the unique qualified name + kind; a
  missing/unreadable graph or spent budget is `Target::Unavailable`, shown as
  "target not available (…)" with the recorded place — never an error.
- **Reverse** (`callers_across`/`impact_across`): users = registry `users_of`
  (dependency version) or atlas `links_to` by `cargo_path_dep` (project); each
  user's index is read-only and asked for `get_external_edges_into_targets`
  (id, or qname+kind+file for pre-rebuild edges). ≤16 users
  (`CODEGRAPH_FEDERATION_MAX_PROJECTS`), ≤400/1,000 edges each, per-project
  caps; users that can't answer are *skipped with a reason* (no index, schema
  < 10, external pass never ran, unreadable, out of time, cap). Lists put code
  before tests (`users::is_test`).
- **Foreign symbols** (`resolve_symbol`): `serde_json::from_str` (first
  segment = a crate the project reaches) via phase 2's `lookup_path`, or a
  bare name + `graph` hint (crate, `name@version`, linked project name) — only
  when the project has no such symbol. Tools take `graph` for this.
- **Tools**: callees "In other graphs"; callers/impact sections for the
  projects using the code; node `external` rows and, for a foreign match,
  `graph` + ABSOLUTE `file` (so the session ledger records the dependency's
  lines under their own path — never as a same-named project file) + a short
  window from the dependency's source dir / linked checkout + this project's
  call sites as `callers`; explore `external` (≤8 rows, reserved from source,
  shed before related rows); search `projects: "linked" | "all" | [names]`
  (read-only fan-out, never `get_code_graph`, which opens and caches session
  projects); opt-in `codegraph_projects`. CLI `callers/callees/impact` print
  the same sections (shared renderers in `federation::render`) and `--json`
  `otherProjects`/`skippedProjects`.
- `CODEGRAPH_FEDERATION=0` stops tools following edges (CLI lists them as
  recorded); tests inject `ToolHandler::set_federation_options` instead of
  env. Fixture: `tests/federation/fixture.rs`; tests:
  `tests/federation_query_test.rs`.
