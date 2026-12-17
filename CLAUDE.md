# codegraph-rs

A project's code graph, read with SQL: a tree-sitter symbol/call/reference
graph over a workspace plus rustc's MIR and LLVM IR facts, stored in SQLite
and answered by `codegraph sql "<SQL>"`. The CLI has four commands: `init`,
`index`, `sync`, `sql` (`query` is its old name, kept as an alias; decided 2026-11-23: no MCP server, no other
subcommands; a new capability is a SQL table, view or function).


## How this file is organized

One short rule per invariant, with a code pointer, under the subsystem that
owns the code. Design detail: `docs/architecture/*.md`. Measurements,
old-vs-new numbers and incidents: `docs/evidence.md`, under the same headings.
**Adding a rule:** a 1–4 line bullet in the owning section (bold lead = the
rule); its evidence in `docs/evidence.md` under the same heading, linked as
`evidence: docs/evidence.md#…`; long detail in the matching architecture doc.

## Workspace layout

- **`codegraph-rs`** (root, lib name `codegraph`, edition 2024): extraction
  (tree-sitter, 30+ languages), SQLite persistence (`src/db/`), resolution,
  the compiler layers (`src/layer/` shared, `src/mir/` for Rust, `src/llvm/`
  for C/C++), flow graphs (`src/flow/`), the SQL surface (`src/sql.rs`) and
  the CLI (`src/bin/codegraph.rs`).
- **`codegraph-py`** (`python/`): `codegraph_rs.query(path, sql)`, the same
  SQL in process (pyo3).
- `mir-driver/main.rs`: the rustc driver the MIR layer builds per toolchain.

- **One native tree-sitter runtime per workspace** (the crate `links =
  "tree-sitter"`). Grammars needing `~0.20` go through `[patch.crates-io]` →
  `vendor/tree-sitter-compat-0-20`; a grammar bump must not add a second
  tree-sitter version.

## Build / test / lint (these are the CI gates — match them exactly)

CI (`.github/workflows/ci.yml`) runs, and a change must pass:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings   # a single warning fails CI
cargo build --workspace
cargo test --workspace
```

- Format with the default toolchain (`rustc-rdr-main`): `cargo fmt --all` (shaped by repo
  `rustfmt.toml` + global `~/.rustfmt.toml`).
- For fast local iteration: `cargo test -p codegraph-rs --lib`,
  `cargo test --test <file>`, `cargo build --bin codegraph`.
- Tests use real files (`tempfile`), real SQLite and spawned binaries; no
  mocks. Tests that mutate process env or cwd join their binary's lock
  (`ENV_LOCK` in `extraction/orchestrator/parse.rs`'s tests).

## Architecture seams

- **Build, then read.** `CodeGraph` (`src/codegraph.rs`) builds and syncs the
  index (`init`/`index_all`/`sync`); `crate::sql::query` reads it on its own
  read-only connection. Nothing reads through a `CodeGraph` instance.
- **Whole-graph functions load the call edges once per statement** on their
  own read-only connection (`src/sql/callgraph.rs`, `Loaded`), walk with
  explicit stacks (a 200,000-call chain is a test), and answer a JSON array
  for `json_each`; `call_paths` stops at its expansion budget or the
  statement's deadline and says so (`searchStopped`). `co_change` reads `git
  log` when it runs and stores nothing (`src/sql/co_change.rs`).
- **The SQL surface is the API** (`src/sql.rs`): table and column names,
  the views (`calls`, `mir_bodies`, `mir_calls`, `llvm_bodies`, `llvm_calls`,
 `llvm_units`, `scip_refs`, `stale_files`) and the functions (`file_text`, `file_lines`, `flow`, `flow_text`,
 `flow_dominators`, `flow_paths`, `flow_defs`, `mir_graph`, `complexity`, `call_cycles`,
 `call_rank`, `call_dominators`, `call_paths`, `unguarded_cycles`, `co_change`,
 `dependency_api`) are what
  agents write queries against; renaming one breaks them. `--json` output
  (`SqlRows`) is camelCase.

## General invariants (all code)

- **A read never writes.** `crate::sql` opens the index read-only through
  `db::ro` (`mode=ro` beside a live writer, else `immutable=1`; a plain
  read-only open of a WAL database creates side files), accepts one statement
  SQLite reports read-only, allows no further `ATTACH`, and interrupts the
  statement at its deadline. Every write (index, sync, the MIR store) holds
  the `.codegraph` file lock.
- **A read waits for a writer; a writer never clears beside another.** `sql::query`
  waits while another live process holds `.codegraph/codegraph.lock` and fails
  as `Busy` at its deadline rather than read a cleared or half-rebuilt index;
  the query's sync waits for the lock too. `CodeGraph::rebuild_if_stale`
  decides staleness under the lock (a process that waited finds the index
  current), `clear` takes the lock, and a held lock's heartbeat refreshes its
  file so a write longer than the 2-minute stale timeout is never taken over
  (`utils::FileLock`).
- **`file_text`/`flow` paths resolve inside the project** (`sql::project_file`):
  a symlink whose real path leaves the project root is refused. `flow()`'s
  compiles take the smaller of their budget and the statement's time left
  (`MirOptions::deadline`, `llvm::llvm_cfg_by`).
- **Every `git` subprocess goes through `crate::git_env::git()`**, never
  `Command::new("git")`: production code and tests alike. The helper drops
  git's own `git rev-parse --local-env-vars` list; check with the suite run
  under `GIT_DIR=<decoy>/.git GIT_INDEX_FILE=… GIT_WORK_TREE=…`. Evidence:
  docs/evidence.md#git-subprocesses.
- **Runtime model**: the CLI owns one multi-thread Tokio runtime; parse and
  resolve run CPU kernels in bounded `spawn_blocking` `JoinSet`s and restore
  input order; SQLite writes stay on the owning thread; worker threads borrow
  the process runtime (`Handle::current()`) — never build a nested runtime.
- **DB handles are single-threaded** (`Db`, `QueryBuilder`,
  `crate::codegraph::CodeGraph` are `!Send`): one per thread; background work
  opens its own instance. Writes across instances and processes are
  serialized by the `.codegraph` file lock, not Rust locks.
- **`Db::transaction` is not panic-safe** (`db/connection.rs`): nested levels
  are `SAVEPOINT`s and an `Err` rolls back its level; a panic leaves it open.
- **JSON output is API**: `codegraph sql --json` (`SqlRows`, camelCase)
  and `flow()`'s graph JSON are read by agents, so a field rename is a
  breaking change.
- **Recursive AST/graph walkers call `ensure_sufficient_stack`** at the
  recursion head — depth is bounded by input; a deep input otherwise aborts.
- **Work run per declaration, reference, node or match must not be O(file).**
  Use the file-level indexes instead: `resolution::line_index`
  (`Lines`/`LineSpan` for lines, `LineStarts` for offset→line, `slice_lines`,
  and `SourceMemo` for anything derived from a file's text), `read_file_arc`
  (never `read_file`, which copies the file),
  `ResolutionContext::scopes_enclosing_line` / `get_nodes_in_file_named`
  (never `get_nodes_in_file` per reference — it copies every node),
  extraction's per-parent `SiblingIndex`, and the synthesizers' `FnIndex`.
  tree-sitter's sibling/parent navigation is itself linear in the parent's
  children, so never call it per child. Check a change with an old-vs-new
  index of a real corpus: the graph tables must stay byte-identical. Evidence:
  docs/evidence.md#per-item-work.
- **No TypeScript parity.** Behaviour is Rust's own: no JS-semantics emulation
  (truthiness, UTF-16 lengths, `parseInt`/`toFixed`, `indexOf` offsets), no
  fields or shims kept "for parity", no "Ported from x.ts"/"TS:" comments. A
  comment explains the Rust code; numeric CLI args are typed clap args
  (garbage is a usage error, out-of-range values clamp).
- **Shared helpers, not copies.** Epoch ms: `crate::utils::now_ms()`.
- **Tests that spawn the `codegraph` binary set `CODEGRAPH_HOME`** (under
  `CARGO_TARGET_TMPDIR`) so the MIR driver builds and other per-user state
  never touch the developer's home.

## Storage (SQLite)

- **SQLite schema is versioned** (`src/db/schema.sql` +
  `src/db/migrations.rs`). A schema change must bump `schema_versions`, add an
  idempotent migration, treat new columns as nullable (backfill on re-index),
  and update the count/size pin tests (`tests/db_test.rs`).
- **Never write another checkout's `.codegraph/`.** A linked git worktree is its
  own project: its index is seeded from the main checkout's by an online backup
  (read-only on the main index) into git's admin dir for the worktree
  (`directory::get_codegraph_dir`, `sync::seed`; `init` there still makes a private
  `.codegraph/`), and only a clone or directory nested in an indexed checkout still
  borrows one: `sync`/bare `index` refuse it (`path::resolve_writable_project_path`),
  `query` reads it without syncing. A seeded index never builds compiler stores: it
  attaches the main checkout's read-only. Detail: docs/architecture/sync.md.

## Query (`codegraph sql`)

- **One read-only statement per call** (`src/sql.rs`): SQLite decides
  (`prepare` rejects a second statement, `Statement::readonly`), never a text
  check of the SQL. Rows stop at `--limit` (`truncated`) or the deadline
  (`timedOut`, with the rows read so far); a watchdog interrupts the statement.
- **The CLI syncs before it reads** (`index/query.rs::sync_first`) when the
  checkout owns the index, within `--timeout`. Only the read-only scan polls the
  abort signal (`SyncResult.aborted`): a sync stopped there writes nothing and
  the query reads the index as it is. Parse and store are not interruptible (a
  stop between files would leave references unresolved). `--no-sync` reads it
  as it is.
- **Compiler rows say whether they are current**: the MIR and LLVM views
  compare the store's file hash with the file on disk (`current`); `flow()`
  answers a changed Rust or C/C++ file by recompiling it (CLI) or from the
  syntax graph (`compile: false`, the Python binding; a seeded worktree never
  compiles, a changed file answers the syntax graph saying why).

## SCIP layer (semantic indexers)

Detail: docs/architecture/scip.md; evidence: docs/evidence.md#scip-layer.

- **An installed indexer's references settle calls by name** (`src/scip/`, the hidden `codegraph
  scip sync`, started like `mir sync`): `rust-analyzer scip`, `scip-typescript`, `scip-python`,
  `scip-go`, each when its program is on `PATH` and its marker file at the root, bounded
  (`CODEGRAPH_SCIP_BUDGET_MS`); references to callable symbols and their definitions are stored
  with file hashes (`.codegraph/scip/scip.db`, view `scip_refs`). `CodeGraph::apply_scip_calls`
  settles a call the index recorded by that name on that line (`resolvedBy: "scip"`), never
  one rustc settled. A sync with unchanged inputs returns at once. `CODEGRAPH_SCIP=0` or
  `.codegraph/scip.off` turns it off.

## Indexing and sync

Detail: docs/architecture/sync.md.

- **Parallel parse, serial store** (`extraction/orchestrator/parse.rs`): the
  read-and-parse stage on the blocking pool never touches the orchestrator; memory is
  bounded by `(PARSE_PIPELINE_DEPTH + 1) × FILE_IO_BATCH_SIZE` files. No
  default file-size cap (`DEFAULT_MAX_FILE_SIZE = 0`; `CODEGRAPH_MAX_FILE_SIZE`).
- **A file is indexed once, at its real path**
  (`file_selection::is_indexable_existing_file`): a path through a symlink (dir
  or file) is never indexed, in walk and git alike; the target is
  indexed where it lives, or not at all if ignored. Evidence: docs/evidence.md#symlinks.

## Extraction

Detail: docs/architecture/extraction.md.

- **Extractor hooks distinguish absent from declined**
  (`tree_sitter_types.rs::ImportOutcome`): `Declined` suppresses the generic
  import fallback, `NotHandled` lets it run; `None` from `is_exported`/
  `get_visibility`/`is_async` means the language lacks the notion.
- **The C++ visibility memo is per tree** (`languages/c_cpp.rs::
  cpp_visibility_for`, thread-local, keyed by `Node::id()`): it relies on each
  worker extracting one tree at a time.
- **MyBatis**: XML statements are `method` nodes qualified
  `<namespace>::<id>` (`mybatis_extractor.rs`), split on the last `::` by
  `callback_synthesizer/mybatis.rs` — change both sides together.
- **Extraction is bounded by the pinned tree-sitter grammar.** Syntax the
  grammar can't parse degrades that item alone; the fix is a grammar bump,
  never an extractor branch. Test-pinned Rust cases (tree-sitter-rust 0.24):
  `const trait`, trait aliases, macros 2.0
  (`rust_const_trait_is_a_known_grammar_limitation`,
  `rust_trait_alias_and_macro2_are_known_grammar_limitations`); `const impl`,
  `~const`, let-else, GATs, `gen` blocks etc. parse fine. Others: C/C++
  macro-confused `namespace`/`switch` "functions", Kotlin `fun interface`.
- **Macro expansion is out of scope**: symbols a `macro_rules!` invocation
  generates are never extracted (only the def and the call site; rustc's MIR in `mir_bodies` has the
  expanded code).
- **Language additions pin sizes with count tests** (nodes/edges a fixture yields).
- **C/C++ extraction names what a declarator declares** (`tree_sitter_wrapper/context.rs::
 declared_name`: through pointer, reference, function, array and parenthesized declarators;
 `operator T` for a conversion), records `static`, the parameter list as `signature`, valued and
 function-like `#define`s as `macro` nodes (one per name per file), drops a call's template
 arguments and records no call for a cast; a `.inc` without `<?php` is C/C++ (`grammars.rs`).
 C++: qualified names lead with the enclosing namespaces (`cpp_namespaces`); a member function
 declared in a class body is a `method` with `virtual`/`pure`/`override`/`final` as
 `decorators`; initializers, by-value locals (and their `~T` at the block's end) and compound
 assignments are recorded (`calls.rs`). Detail: docs/architecture/extraction.md.
- **A Rust fn passed by name is a `references` edge or nothing** (`fnValue`,
 `extract_value_arguments`): resolved only by the bare-call rules, bound in scope, to a function
 or method; one that names nothing (a local) is dropped, not kept unresolved
 (`resolver/persist.rs::settled_keys`). Rust outer attributes are `decorators` (`["test"]`).
 Detail: docs/architecture/extraction.md; evidence: docs/evidence.md#rust-extraction.
- **Changing what extraction records bumps `EXTRACTION_VERSION`**
  (`src/extraction/extraction_version.rs`), e.g. Rust's compact `receiver`
  text (`extraction/languages/rust/receiver_text.rs`). What Rust extraction
  keeps: docs/architecture/extraction.md.
- **Markdown nodes are kept out of code**: `QueryBuilder::get_all_nodes`
  skips them, doc blocks' own references are dropped, nodes are `language:
  markdown`; citations bind in `markdown::links::resolve_document_links`
  before general resolution (docs/architecture/markdown.md).

## Resolution (all languages)

Detail: docs/architecture/resolution.md.

- **Call edges say how sure they are**: `confidence` + `resolvedBy` in
  `edges.metadata` (below 0.9 the edge is a guess; the `calls` view surfaces
  both); a reference that resolved nowhere stays in `unresolved_refs` as
  written. Evidence: docs/evidence.md#call-confidence.
- **A call lands only on what it can run** (`resolution/call_target.rs`):
  never an `import`/`export` binding, a field/constant/variable only from the
  caller's file or the import resolver (never PHP/Java), never another
  runtime (`share_runtime`). Framework bridges (Tauri, Swift/ObjC, RN, LWC)
  are exempt. Evidence: docs/evidence.md#call-targets.
- **C/C++ calls follow linkage and the implicit `this`** (`call_target.rs`): never an enum (a
  functional cast); a macro or `static` function defined in a source file only from that file;
  a bare `f(..)` reaches a method only from a method of its class or a class deriving from it
  (bases read from the class header, `cpp_bare_call_reaches`); a base initializer only a class
  in that lineage; a local's end of scope only its type's destructor. Functions one file defines
  twice with one signature (`#if`/`#else`) are one candidate (`collapse_preprocessor_alternatives`).
  An operator, initializer or scope exit that resolves nowhere is dropped, not kept unresolved
  (`types::is_dropped_when_unresolved`). Evidence: docs/evidence.md#call-targets.
- **Name guesses live in one table** (`name_matcher/guess.rs`): per language, a
  guess's confidence is its measured precision (`tools/resolution-precision/`,
  SCIP oracles; Wilson low end, 0.05 steps); a guess wrong more often than right
  is off. Change a row only with a fresh harness run. A call on a dropped
  receiver (`receiverDropped`: JS/TS, Python, Go, Rust) gets no best-of-several
  pick and no guess for a standard-library method name (generated lists,
  `tests/library_method_names.rs`); `this.m()`/`self.m()` resolve on the class
  lineage (`receiver/own.rs`). Evidence: docs/evidence.md#name-guesses.
- **A Python bare call `f()` resolves to a definition its file can reach**
  (`python_scope.rs`, applied in `bare_call_reaches`): its own file, an import of
  `f`, a wildcard import, through up to 3 re-importing modules; a namesake in a
  file it never imports is no target however near it sits. Evidence:
  docs/evidence.md#python-bare-calls.
- **`new X(…).m()` resolves to `X::m`** (`name_matcher/constructed.rs`) or to
  nothing. Evidence: docs/evidence.md#constructed-receivers.
- **Per-file facts are derived once per file** (`get_file_derived`, the
  contexts' per-file caches); a context that wraps another must delegate
  `get_file_derived` and `get_nodes_by_name_and_kind` (never copy every
  same-named node).
- **In-project resolution has one path**: `ResolverSnapshot` and the
  parallel resolver (`resolver/parallel.rs::resolve_all`), with no
  feature-gated alternative. Evidence: docs/evidence.md#one-resolution-path.
- **Name lookups return nodes in source order** (file path, position, id: the
  snapshot arena and the SQL lookups), so every first-of-equals pick is
  deterministic. Evidence: docs/evidence.md#nondeterministic-init.
- **Synthesized edges have a fixed shape** (`callback_synthesizer/
  synthesizer.rs`): `Calls`, `provenance: Heuristic`, metadata `synthesizedBy`,
  `via`, `registeredAt = "file:line"` (the `calls` view's `synthesized_by`).
  Synthesis is best effort: an error is counted, never fails indexing
  (`resolver/persist.rs`).
- **A synthesized edge lands on what its registration names**
  (`callback_synthesizer/targets.rs::registered_target`): a synthesizer reads
  only its framework's languages (the indexed language, outside comments), and
  a registered name is a node in the registering file's runtime: its own, else
  its import's, else the only one; never the first of several.
  Evidence: docs/evidence.md#synthesized-targets.
- **Python `super().m()` runs a base's `m`, never the caller's**
  (`resolution/python_super.rs`): bases depth first through project classes; a
  non-project base leaves it unresolved. Evidence: docs/evidence.md#python-super.

## Resolution: Rust

Detail: docs/architecture/resolution.md#rust-bare-names and following.

- **No word-overlap or PascalCase guessing for Rust.** `recv.m()` resolves on
  the receiver's inferred type (`name_matcher/rust_method.rs`,
  `name_matcher/receiver/rust/`); `Type::m()` only on a project type named
  `Type`, the one the path names where it is written (its own `m`, else the
  default body of a project trait it implements; an inherent method before a
  trait impl's, read from the file's `impl` headers, `rust_generics::impl_blocks`);
  a type the project doesn't define runs no project method; a std
  method name is never guessed. Evidence: docs/evidence.md#rust-bare-names.
- **A chain ends at the first unknown or external link** — never guess the
  rest; a generic parameter is unknown unless its bounds name project traits.
- **A bare name resolves as rustc scopes it** (`rust_path/bare.rs`): items
  declared in an enclosing fn's body, fn-local `use`s, the file's `use`s, then
  the module's items and globs, to exactly one item; a `use` of another
  crate's item binds nothing in the project, and a name nothing binds never
  lands in another crate or another fn's body (`same_crate`,
  `block_scope_admits`). A path's first segment is a module only where in
  scope (`is_local_module`).
- **`cfg` alternatives are decided as a build decides them**
  (`rust_path/cfg.rs`): unconfigured cfgs off, 64-bit linux, `test` never
  decides; then default features for `use` alternatives only.
  Evidence: docs/evidence.md#rust-cfg.
- **Module paths walk the module tree** (`name_matcher/rust_path/`): exactly
  one target or nothing; the resolver's prefilter is
  `has_any_possible_match_by`. A file's module is where the `mod`
  declarations reaching it put it (`rust_path/mounts.rs`): `#[path]` (relative
  to the declaring file, read like a `mod.rs`), `mod m;` of a crate root
  outside `src/` (every `tests/*.rs`, `examples/*.rs`, `benches/*.rs`,
  `build.rs` is one), an `include!`d file as its includer's text; one file can
  be a module of several crates. Evidence: docs/evidence.md#rust-module-paths.
- **Call syntax decides what a call can run** (`name_matcher/rust_call.rs`):
  bare `f()` is never a method; locals shadow items; prelude names stay std's
  unless imported, as values and as types or traits a receiver or path names
  (`PRELUDE_TYPES`/`PRELUDE_TRAITS`, `lookup.rs::resolve_path`). `STD_METHOD_NAMES` is generated from rust-src: regenerate
  with `CODEGRAPH_REGENERATE_STD_METHODS=1 cargo test --test std_method_names
  -- --ignored` after a toolchain bump.
- **Trait objects and bounded generics resolve to the trait declaration**
  (`resolvedBy: "trait-dispatch"`), never an implementation; implementations
  hang off it as `interface-impl` edges, ≤`MAX_RUST_IMPLEMENTATIONS` (64).
  There is no third representation.
- **Receiver inference runs per reference**: anything it reads per file comes
  from per-file caches (`get_rust_use_leaves`, `get_rust_fn_local_uses`,
  `line_index.rs`). Evidence: docs/evidence.md#per-item-work.
- **Dependency method names** (`src/resolution/rust_deps/`): built only with
  `IndexOptions::dependency_scan` (`init`/`index`/`sync`); resolution only
  reads them. Bump the scanner version in `rust_deps/store.rs` when `scan.rs`
  changes what it records. `CODEGRAPH_RUST_DEPS=0` turns it off.
## Resolution: PHP and Laravel

Detail: docs/architecture/resolution.md#php-static-calls and following.

- **PHP never resolves by word overlap or name guess.** `Class::m()` goes
  through the file's `use`s/namespace to one project class
  (`resolution/php_classes.rs`), `$x->m()` through the receiver's type
  (`name_matcher/receiver/php/`), `f()` by PHP's function-name rules
  (`resolution/php_functions.rs`, refs marked `phpFunction`). A class or
  function the project doesn't define resolves to nothing in-project.
  Evidence: docs/evidence.md#php-receiver-types.
- **PHP type facts come from one parse per file** (`get_file_derived`
  "php-type-facts"); per reference only lookups.
- **Laravel routes are read from the syntax tree**
  (`frameworks/laravel/routes.rs`, `FrameworkResolver::extract_parsed`); node
  ids hold the URI as written, so mounts never change them.
- **A Laravel route's decorators are what runs around its action**: its
  middleware, then (`laravel/routes/actions.rs`, `post_extract`) the
  controller's middleware (constructor, `authorizeResource`, `HasMiddleware`) and
  `authorize:Request` (a FormRequest whose `authorize()` checks more than a
  login). Implicit model binding is not recorded: it needs to know which
  classes are Eloquent models.
- **PHP member access is `reads`/`writes`, resolved only by the receiver's type**
  (`languages/php/accesses.rs`, `name_matcher/receiver/php/access.rs`): the
  `field` the class lineage declares; untyped or undeclared → nothing. Eloquent
  attributes (`$fillable`/`$guarded`/`$hidden`/`$casts`, `@property`,
  accessors) and promoted ctor params are `field` nodes.
  `Auth::user()`/`auth()->user()`/`$request->user()` are the
  `config/auth.php` user model. Evidence: docs/evidence.md#php-property-access.
- **No Eloquent semantics**: a call a class does not declare (`Model::where`,
  `$query->active()` of `scopeActive`, relations, factories, mass assignment)
  resolves to nothing; there are no library models or type facts.

## MIR layer (rustc control-flow graphs)

Detail: docs/architecture/mir-layer.md; evidence: docs/evidence.md#mir-layer.

- **A body's graph answers only while its file's hash matches**
  (`mir/query.rs::is_current`); a changed file is recompiled alone
  (`mir/probe.rs`), never answered from old graphs.
- **The driver is a different rustc**: it builds only in `.codegraph/mir/
  target` and `probe-target`, never the project's `target/`; it is built from
  `mir-driver/main.rs` (no dependencies) per toolchain stamp (the
  `librustc_driver` file, not `rustc -vV`), with the first candidate toolchain whose driver
  builds (`driver::toolchain_with_driver`; a failed build is recorded, not retried).
- **On for every cargo project**: `init`/`index`/`sync` (and the sync before a
  `query`) start a detached hidden `codegraph mir sync` (`mir::layer_enabled`).
  A `.codegraph/mir.off` file or `CODEGRAPH_MIR=0` turns it off. A seeded linked
  worktree never starts it (`directory::borrowed_layer_root`).

- **The driver states what the source view needs** (`mir-driver/main.rs`,
  `facts: 1`): drop-flag switches, desugarings (`?`, `for`, `.await`), a
  macro's call line, each call's target resolved in the caller's typing
  environment (else the trait method plus `impls`). `flow/tidy.rs` reads
  these; text heuristics only where a graph lacks them. A file in no cargo
  target is compiled on its own (`mir/probe.rs::standalone`).
- **Calls from the compiler** (store `calls` rows written with each body,
  the `mir_calls` view): a dispatched call counts for every implementation,
  marked `dyn`/`generic`; rows of a changed file carry `current = 0`. Bump
  `STORE_VERSION` when a row's meaning changes.
- **rustc's static calls settle the index's Rust calls** (`CodeGraph::apply_mir_calls`, run by
  every `mir sync`, cached or not, under the file lock): on a line rustc resolved, with caller
  and target files current, the edges are rustc's (`resolvedBy: "rustc"`, provenance
  `compiler`) and contradicting name-rule edges go. Dispatched calls, edited files and lines
  rustc says nothing about keep the name rules. Evidence: docs/evidence.md#mir-layer.

## Control-flow graphs (`flow()`)

Detail: docs/architecture/flow.md; evidence: docs/evidence.md#control-flow-graphs.

- **One graph type and one source view for every compiler** (`flow/graph.rs`,
  `flow/tidy.rs`): MIR (Rust), LLVM IR (C/C++, Swift), else the syntax graph
  (`flow/syntax/`, the only one for Python and JS/TS), whose `source` names
  why. The JSON is what agents read through `flow()`: a field change is an
  API change.
- **An ambiguous name is an error listing every candidate**, never a pick
 (`FlowError::Ambiguous`); a Rust name rustc does not match is retried by
 its definition line from the index.
- **The views of one graph read `flow()`'s graph and name its blocks by its ids**
 (`sql/flow_views.rs`): `flow_text` (`B<id>`, `flow/text.rs`), `flow_dominators`/`flow_paths`
 (the blocks as a `callgraph::CallGraph`), `flow_defs` (reaching definitions over the MIR
 driver's def/use events, `flow/defs.rs`; other sources have none and say so).
- **`unguarded_cycles(guard…)` reads only the MIR store** (`sql/recursion.rs`): a call is
 unguarded when a path from the entry reaches it before a guard runs; a closure inherits its
 parent's guard. Bodies are keyed by the driver's names (`sharedName` when several share one).

## LLVM IR (C/C++ graphs)

Detail: docs/architecture/llvm.md; evidence: docs/evidence.md#llvm-ir-cc-graphs.

- **A C/C++ graph is the file compiled as its build compiles it**
  (`llvm/compile.rs`): its `compile_commands.json` argv minus launchers
  (`sccache c++` → `c++`), outputs, `-O`/`-g`/`-W`, then clang `-O0 -g`, the
  raw graph from the IR (`llvm/ir.rs`); compiled per call only when `flow()`
  may compile (the CLI), every subprocess bounded.

## Swift graphs (`flow()` only)

Detail: docs/architecture/llvm.md#swift-graphs; evidence: docs/evidence.md#llvm-ir-cc-graphs.

- **A Swift graph is the file compiled as the primary file of its module**
 (`llvm/swift.rs`): `swiftc -frontend -emit-irgen` (async stays one body) with SwiftPM's
 manifest flags (`.build/debug.yaml`), else the target directory, else the loose files; module
 cache in `.codegraph/swift/`. Compiled per call (once per file content per process), nothing
 stored; a file swiftc cannot build here (an Apple SDK import on Linux), a caller that does not
 compile, or a closure the IR lacks gets the syntax graph (`flow/syntax/swift.rs`) saying why.
- **A Swift name matches only functions the file defines** (`DISubprogram`), overloads are
 `Ambiguous` with lines; `try`/`throw`/`await`/runtime traps are read in `ir.rs`'s `Builder`.

## LLVM layer (C/C++ bodies and calls)

Detail: docs/architecture/llvm.md#the-llvm-layer; evidence: docs/evidence.md#llvm-layer.

- **Every translation unit the database compiles, stored** (`llvm/sync.rs`,
  `.codegraph/llvm/llvm.db`): the hidden `codegraph llvm sync` compiles each
  indexed C/C++ file of the compile database with `emit_ir` (plus `-MD -MF`)
  and stores every `define` whose `DISubprogram` file is in the project
  (headers included) with its graph and its calls. `init`/`index`/`sync` start
  it like `mir sync` (`layers.rs`, `llvm::layer_enabled`); `.codegraph/llvm.off`
  or `CODEGRAPH_LLVM=0` turns it off.
- **A unit is recompiled only when its fingerprint moves**: the clang version,
  compiler, directory, shaped flags, its content, and the files its last
  compile read (project files by content hash, others by size and mtime). A
  unit that fails records its first error, keeps its earlier rows and is not
  retried until an input changes; a sync never fails for one unit.
- **A body is its linker identity**: the symbol (`linkonce_odr` copies in many
  units are one body, built once per sync by the first unit to reach it); an
  internal-linkage symbol is `symbol path:line`. A body goes when no unit
  defines it (`unit_bodies`). A call's target is a join on that key, never a
  name guess: none is external (`target_path` NULL); a call through a register
  is `indirect`. Calls on cleanup (unwind) paths are not rows.
- **`files.content_hash` and `disk_hash()` are one hash**: SHA-256 of the lossy UTF-8 bytes (`layer::hash_file`
  and `extraction::orchestrator::store::hash_content` agree); `stale_files` compares them, so keep both on it.
- **Rows say whether they are current** (`files.content_hash` vs the disk, as the MIR
  views); `flow()` answers a C/C++ function from the store while its file is
  current, without compiling, else compiles as above. Bump `STORE_VERSION`
  when a row's meaning changes.
- **A project without a database gets one only inside `.codegraph/`**
  (`llvm/configure.rs`): CMake (`-DCMAKE_EXPORT_COMPILE_COMMANDS=ON`, clang,
  Ninja when installed) or Meson into `.codegraph/llvm/cmake|meson/`, bounded;
  a failed configure is the sync's `failed` status with the tool's first error
  and leaves no build directory; the same build file is not configured again
  until it changes or `--force` (`configure.failed`). Otherwise
  `nothingToCompile`, and no store.
- **Bounded**: `CODEGRAPH_LLVM_JOBS` units at once (default: the available
  parallelism), each clang within `CLANG_BUDGET` and the sync's
  `CODEGRAPH_LLVM_BUDGET_MS` (default 30 min); one sync per project
  (`layer::StoreLock`), the store written on one thread, a unit per
  transaction.
