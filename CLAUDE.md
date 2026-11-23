# codegraph-rs

Code-intelligence engine: a tree-sitter symbol/call/type graph over a workspace,
stored in SQLite, queried through a pipe-based DSL and exposed as an MCP server
and a `codegraph` CLI.

## How this file is organized

One short rule per invariant, with a code pointer, under the subsystem that
owns the code. Design detail: `docs/architecture/*.md`. Measurements,
old-vs-new numbers and incidents: `docs/evidence.md`, under the same headings.
**Adding a rule:** a 1–4 line bullet in the owning section (bold lead = the
rule); its evidence in `docs/evidence.md` under the same heading, linked as
`evidence: docs/evidence.md#…`; long detail in the matching architecture doc.

## Workspace layout

Two crates (`[workspace] members = ["analysis"]`):

- **`codegraph-rs`** (root, lib name `codegraph`, edition 2024) — extraction
  (tree-sitter, 12+ languages), SQLite persistence (`src/db/`), resolution,
  the MCP server, the CLI, and the bridge to the analysis crate.
  - bin: `src/bin/codegraph.rs` (CLI and `codegraph serve --mcp`).
- **`codegraph-analysis`** (`analysis/`, edition 2024) — the pure analysis
  library: CFG, dataflow, points-to, slicing, dominators, taint, complexity,
  co-change, the DSL, and the concurrency lint (`analysis/src/concurrency.rs`).

The root crate depends on `codegraph-analysis` (path dep).

- **One native tree-sitter runtime per workspace** (the crate `links =
  "tree-sitter"`; `analysis/` pins `=0.26.9`). Grammars needing `~0.20` go
  through `[patch.crates-io]` → `vendor/tree-sitter-compat-0-20`; a grammar
  bump must not add a second tree-sitter version.

## Build / test / lint (these are the CI gates — match them exactly)

CI (`.github/workflows/ci.yml`) runs, and a change must pass:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings   # a single warning fails CI
cargo build --workspace
cargo test --workspace
```

- Format with **rustc-master**: `cargo +rustc-master fmt --all` (shaped by repo
  `rustfmt.toml` + global `~/.rustfmt.toml`).
- For fast local iteration, scope to a crate: `cargo test -p codegraph-analysis`,
  `cargo test -p codegraph-rs --lib`, `cargo build --bin codegraph`.
- Tests use real files (`tempfile`), real SQLite and spawned binaries; no
  mocks. Tests that mutate process env or cwd join their binary's lock
  (`tests/installer_targets_test/support.rs::ENV_MUTEX`,
  `tests/sync_test.rs::ENV_LOCK`: env writers write, watcher tests read).

## Architecture seams

- **`src/analysis_bridge/`** materializes a `codegraph_analysis::graph::CodeGraph`
  from the SQLite index (`build_analysis_graph(&QueryBuilder)`), mapping node
  kinds → 6 analysis kinds (`mapping.rs::map_node_kind`; fields only with
  `include_fields`) and the edge kinds. Snapshotted under `.codegraph/analysis/`
  keyed by an index fingerprint. Every `codegraph analyze` subcommand goes
  through it; the IR reports (`complexity|cfg|dataflow`, value-level
  `slice|taint`) also re-parse files (`analyze_ir::parse_source`). Detail:
  docs/architecture/analysis-bridge.md.
- **MCP engine** (`src/mcp/`) holds an `Rc<crate::codegraph::CodeGraph>` (the
  DB-backed graph). Note there are TWO `CodeGraph` types: `crate::codegraph::CodeGraph`
  (root, SQLite-backed) and `codegraph_analysis::graph::CodeGraph` (in-memory,
  analysis); the bridge converts the former to the latter.

## General invariants (all code)

- **Time-boxed callers must never do unbounded work.** The prompt hook checks
  the schema read-only (`db::database_schema_is_current`) and the vocabulary
  state (`CodeGraph::segment_vocab_state`); MCP `get_code_graph` checks the
  schema before opening a `projectPath` index. Anything short of
  current/complete goes to `sync::background::spawn_background_sync` (a
  detached `codegraph sync`; it only ever launches the `codegraph` CLI binary,
  never the current test/server executable, and
  `CODEGRAPH_NO_BACKGROUND_SYNC=1` keeps work inline). Per-open schema repair
  (`repair_shared_schema_v9`) must stay cheap for the same reason, and
  `rebuild_name_segment_vocab` must stay one transaction that ends by marking
  the vocabulary complete. Evidence: docs/evidence.md#time-boxed-callers.
- **Every `git` subprocess goes through `codegraph_analysis::git_env::git()`**
  (`crate::git_env::git()` in the analysis crate), never `Command::new("git")`
  — production code and tests alike. The helper drops git's own `git rev-parse
  --local-env-vars` list; check with the suite run under `GIT_DIR=<decoy>/.git
  GIT_INDEX_FILE=… GIT_WORK_TREE=…`. Evidence:
  docs/evidence.md#git-subprocesses.
- **Runtime model**: both bins own one multi-thread Tokio runtime; parse and
  resolve run CPU kernels in bounded `spawn_blocking` `JoinSet`s and restore
  input order; SQLite writes stay on the owning thread; worker threads borrow
  the process runtime (`Handle::current()`) — never build a nested runtime.
- **DB handles are single-threaded** (`Db`, `QueryBuilder`,
  `crate::codegraph::CodeGraph` are `!Send`): one per thread; background work
  opens its own instance. Writes across instances and processes are
  serialized by the `.codegraph` file lock, not Rust locks.
- **The node cache is per instance** (`db/queries/statements/nodes/lookup.rs`):
  only that instance's writes clear it, so a long-lived instance (MCP engine)
  can serve a node the watcher changed in place; SQL-backed reads are fresh.
- **`Db::transaction` is not panic-safe** (`db/connection.rs`): nested levels
  are `SAVEPOINT`s and an `Err` rolls back its level; a panic leaves it open.
- **JSON output is API**: `src/types.rs` types serialize camelCase; agents
  parse MCP and `--json` output, so a field rename is a breaking change.
- **Reports state their own precision**: an analysis lacking data returns a
  one-line capability note, never a silent empty result (`analyze_ir`
  `granularity`, `analysis/src/partial.rs`).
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
- **Per-language behavior lives in static rules tables** (`cfg_rules.rs`,
  `dataflow_rules.rs`, `concurrency_rules.rs`, `for_language(lang)`): add a
  language there, not by branching in the walkers.
- **No TypeScript parity.** Behaviour is Rust's own: no JS-semantics emulation
  (truthiness, UTF-16 lengths, `parseInt`/`toFixed`, `indexOf` offsets), no
  fields or shims kept "for parity", no "Ported from x.ts"/"TS:" comments. A
  comment explains the Rust code; numeric CLI args are typed clap args
  (garbage is a usage error, out-of-range values clamp).
- **Shared helpers, not copies.** Epoch ms: `crate::utils::now_ms()`.
  Installer targets with a JSON `mcpServers` object go through
  `targets/shared.rs`; a target file holds only its paths, entry shape,
  detection and leftovers. `tests/installer_targets_test/golden.txt` pins
  every target's output (`CODEGRAPH_UPDATE_GOLDEN=1`).
- **Tests that spawn the `codegraph` or MCP binary set `CODEGRAPH_HOME`**
  (under `CARGO_TARGET_TMPDIR`) so they never touch the developer's atlas;
  lib tests use explicit atlas paths.

## Storage (SQLite)

- **SQLite schema is versioned** (`src/db/schema.sql` +
  `src/db/migrations.rs`, currently through v11: `compiler_symbols`). A schema
  change must bump `schema_versions`, add an idempotent migration, treat new
  columns as nullable (backfill on re-index), and update count/size pin tests
  (`tests/db_test.rs`, `cli_tools_test`, `mcp_server_test`, atlas fixtures).
  Readers of *another* graph (shards, linked indexes) accept
  `MIN_READABLE_SCHEMA_VERSION..=CURRENT` (9..=11): a bump that only adds
  project-side tables must not make every shard unreadable or rebuilt.
- **Never write another project's `.codegraph/`.** Open other indexes through
  `atlas::ro` (`mode=ro` only when `-wal`/`-shm` exist, else `immutable=1`; a
  plain read-only open of a WAL DB creates them). Shards open
  `mode=ro&immutable=1` (`ShardHandle`, `deps::shard_for`) and create no file.

## MCP server

Detail: docs/architecture/mcp-tools.md. History: docs/evidence.md#mcp-tools.

- **12 tools by default** (`DEFAULT_MCP_TOOLS`, `registry/filters.rs`), on
  every project; `arch, xref, paths, recall, projects, rules` are opt-in via
  `CODEGRAPH_MCP_TOOLS`. Keep `server_instructions.rs` naming exactly the
  default set. `diagnostics` and `rules` are the only non-read-only tools.
- **No tool blocks unboundedly.** Long work (diagnostics, `rules score`) runs
  detached; a call waits at most `wait` seconds and a later call picks it up;
  `grep` has a deadline + byte budget and resumes with `nextCursor`.
- **Source-emitting tools join `LEDGER_TOOLS`** (`service/execution.rs`),
  honour the per-connection ledger (`explore_session`) and are understood by
  `explore_session::emissions`; grep records apart
  (`explore_session/grep.rs`) and never writes into the source ranges.
- **Wire shape** (`ToolResult::into_mcp_projection`): a tool with an output
  schema sends `structuredContent` + the same payload as compact JSON text.
  The payload IS the token cost — no request echoes, ids or derivable fields.
  Every field is declared in the schema (`additionalProperties: false`); a
  miss is `notFound: true`; notices go in the payload (`output/notices.rs`).
- **Every result is bounded** by `format::mcp_output_budget()` (24K chars;
  `CODEGRAPH_MAX_OUTPUT_CHARS`): tools shape their own payloads (whole rows,
  `truncated`, `nextCursor`); `cap_structured_content` is a last resort. The
  CLI prints the unbounded human `text()`.
- **Adding a tool**: route in `handlers.rs`, handler in its domain module,
  schema in `registry/`, keep `tool_definition_json_has_stable_key_order`
  green, functional test in `tests/mcp_tools_test.rs`
  (docs/architecture/mcp-tools.md#adding-a-tool).
- **Daemon and proxy** (docs/architecture/mcp-daemon.md): rmcp is the only
  MCP implementation — direct stdio, daemon and fallback all serve one
  `CodeGraphService` per connection; the Unix proxy only checks the hello
  and forwards bytes, so protocol behaviour belongs in the service. A
  checkout without its own `.codegraph/` runs direct (`resolve_daemon_root`).
- **`UnixStream::from_std` runs inside `runtime.block_on`**
  (`server/daemon.rs::serve_connection`); outside it panics and leaks the
  client refcount. A cancelled call is never recorded in the session ledger.
- **`tools/list` can change mid-session** (`refresh_tools` sends
  `notify_tool_list_changed`): a project-dependent tool definition must
  serialize identically when nothing changed.
- The inference vulnerability engine (`vuln`/`verify_roles`, `analyze vuln`)
  was deleted: recover it from git history, don't re-gate it.

## Indexing, watcher and sync

Detail: docs/architecture/sync.md.

- **Parallel parse, serial store** (`extraction/orchestrator/parse.rs`): the
  read-and-parse stage on the blocking pool never touches the orchestrator; memory is
  bounded by `(PARSE_PIPELINE_DEPTH + 1) × FILE_IO_BATCH_SIZE` files. No
  default file-size cap (`DEFAULT_MAX_FILE_SIZE = 0`; `CODEGRAPH_MAX_FILE_SIZE`).
- **Linux watches one non-recursive inotify per directory** from our own
  ignore-aware walk (`sync/watcher.rs::watch_tree`, ≤`DEFAULT_MAX_DIR_WATCHES`);
  notify's recursive mode would enter `node_modules`.
- **The lock-busy `SyncResult` is load-bearing**
  (`codegraph.rs::lock_failure_sync_result`, all zeros): the watcher reads it
  as lock-unavailable and reschedules, so a real sync keeps
  `files_checked > 0`. Pending-file pruning prefers a false "stale".
- **A file is indexed once, at its real path**
  (`file_selection::is_indexable_existing_file`): a path through a symlink (dir
  or file) is never indexed, in walk, git and watcher alike; the target is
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
  generates are never extracted (only the def and the call site; the compiler
  layer adds them).
- **`NodeKind` has 27 variants**; `Macro` and `Section` (Markdown heading)
  map to `None` in `map_node_kind` — neither is callable analysis code.
- **Language additions pin sizes with count tests** (nodes/edges a fixture yields).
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

- **Call rows say how sure they are** (`resolution/unresolved_calls.rs`,
  `EdgeNote`): `confidence` + `resolvedBy` only on a guess (`Edge::guess`,
  below `SURE_CONFIDENCE` 0.9); callees list `unresolved_refs` as written,
  `external` vs `unknown`. Query time only.
  Evidence: docs/evidence.md#call-confidence.
- **A call lands only on what it can run** (`resolution/call_target.rs`):
  never an `import`/`export` binding, a field/constant/variable only from the
  caller's file or the import resolver (never PHP/Java), never another
  runtime (`share_runtime`). Framework bridges (Tauri, Swift/ObjC, RN, LWC)
  are exempt. Evidence: docs/evidence.md#call-targets.
- **Name guesses live in one table** (`name_matcher/guess.rs`): per language, a
  guess's confidence is its measured precision (`tools/resolution-precision/`,
  SCIP oracles; Wilson low end, 0.05 steps); a guess wrong more often than right
  is off. Change a row only with a fresh harness run. A call on a dropped
  receiver (`receiverDropped`: JS/TS, Python, Go, Rust) gets no best-of-several
  pick and no guess for a standard-library method name (generated lists,
  `tests/library_method_names.rs`); `this.m()`/`self.m()` resolve on the class
  lineage (`receiver/own.rs`). Evidence: docs/evidence.md#name-guesses.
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
  `via`, `registeredAt = "file:line"` — matched as strings in context, MCP
  output and the compiler layer; rename all together. Synthesis is best
  effort: an error is counted, never fails indexing (`resolver/persist.rs`).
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
  one target or nothing; the sequential and snapshot resolvers share one
  prefilter (`has_any_possible_match_by`). A file's module is where the `mod`
  declarations reaching it put it (`rust_path/mounts.rs`): `#[path]` (relative
  to the declaring file, read like a `mod.rs`), `mod m;` of a crate root
  outside `src/` (every `tests/*.rs`, `examples/*.rs`, `benches/*.rs`,
  `build.rs` is one), an `include!`d file as its includer's text; one file can
  be a module of several crates. Evidence: docs/evidence.md#rust-module-paths.
- **Call syntax decides what a call can run** (`name_matcher/rust_call.rs`):
  bare `f()` is never a method; locals shadow items; prelude names stay std's
  unless imported. `STD_METHOD_NAMES` is generated from rust-src: regenerate
  with `CODEGRAPH_REGENERATE_STD_METHODS=1 cargo test --test std_method_names
  -- --ignored` after a toolchain bump.
- **Trait objects and bounded generics resolve to the trait declaration**
  (`resolvedBy: "trait-dispatch"`), never an implementation; implementations
  hang off it as `interface-impl` edges, ≤`MAX_RUST_IMPLEMENTATIONS` (64).
  There is no third representation (the compiler layer judges the same edges).
- **Receiver inference runs per reference**: anything it reads per file comes
  from per-file caches (`get_rust_use_leaves`, `get_rust_fn_local_uses`,
  `line_index.rs`). Evidence: docs/evidence.md#per-item-work.
- **Dependency method names** (`src/resolution/rust_deps/`): built only with
  `IndexOptions::dependency_scan` (CLI `init/index/sync`), never by MCP or
  the hook; resolution only reads them. Bump the scanner version in
  `rust_deps/store.rs` when `scan.rs` changes what it records; touch only
  `.api` files in `deps/crates/`. `CODEGRAPH_RUST_DEPS=0` turns it off.

## Resolution: PHP and Laravel

Detail: docs/architecture/resolution.md#php-static-calls and following.

- **PHP never resolves by word overlap or name guess.** `Class::m()` goes
  through the file's `use`s/namespace to one project class
  (`resolution/php_classes.rs`), `$x->m()` through the receiver's type
  (`name_matcher/receiver/php/`), `f()` by PHP's function-name rules
  (`resolution/php_functions.rs`, refs marked `phpFunction`). A class or
  function the project doesn't define resolves to nothing in-project.
  Evidence: docs/evidence.md#php-receiver-types.
- **Framework facts are model data, logic is separate**: Eloquent's facts
  (`extends`/`method`/`forward`/`relation`/`factory`/`alias` rows) live in
  `analyze/rules/models/data/php-laravel.tsv`, generated by `codegraph models
  import-laravel <checkout>` (rules in `models/laravel/mod.rs`, never
  hand-edited lists); `eloquent.rs` reads them via `ResolutionContext::models()`.
  Forwarded calls are `calls` edges to the model with `dispatch: eloquent`.
  Models load in layers: vendored (or `CODEGRAPH_MODELS_DIR`) →
  `~/.codegraph/models/` → `.codegraph/models/`; a later row replaces one with
  the same (role, namespace, type, name, arity, input, output).
  `CODEGRAPH_MODELS=0` turns Eloquent off too. Evidence: docs/evidence.md#php-models-data.
- **PHP type facts come from one parse per file** (`get_file_derived`
  "php-type-facts"); per reference only lookups.
- **Laravel routes are read from the syntax tree**
  (`frameworks/laravel/routes.rs`, `FrameworkResolver::extract_parsed`); node
  ids hold the URI as written, so mounts never change them.
- **A Laravel route's decorators are what runs around its action**: its
  middleware, then (`laravel/routes/actions.rs`, `post_extract`) the
  controller's middleware (constructor, `authorizeResource`, `HasMiddleware`),
  `authorize:Request` (a FormRequest whose `authorize()` checks more than a
  login) and `bind:$param` (implicit model binding from the whole table). Rules
  read them through `entry-not`/`entry-binds`. Evidence: docs/evidence.md#laravel-idor-rule.
- **PHP member access is `reads`/`writes`, resolved only by the receiver's type**
  (`languages/php/accesses.rs`, `name_matcher/receiver/php/access.rs`): a
  lineage `field`, then on a model a relation method or the migration column
  `table::col`; untyped → nothing. Eloquent attributes (`$fillable`/`$guarded`/
  `$hidden`/`$casts`, `@property`, accessors) and promoted ctor params are
  `field` nodes; mass assignment writes per array-literal key, else the model
  with `massAssignment: true`. `Auth::user()`/`auth()->user()`/`$request->user()`
  are the `config/auth.php` user model. Evidence: docs/evidence.md#php-property-access.

## Analysis crate (CFG, IR, dataflow)

Detail: docs/architecture/analysis-ir.md.

- **Every CFG passes `FunctionCfg::validate()`** (`analysis/src/cfg/validate.rs`;
  `build_cfg` debug-asserts it). Check builder changes on real corpora, not
  just fixtures. Evidence: docs/evidence.md#cfg-validation.
- **IR: `IrFunction.params` and a method call's `args` exclude the
  receiver** (it lives in `receiver` fields); every op has a span
  (`IrFunction.spans`, the index's call-edge key).
- **Points-to binds a call only when exactly one same-named target fits**
  (`points_to/binding.rs`); unknown syntax becomes a synthetic
  `<kind>(children…)` call, never dropped.
- **The DSL planner hoists filters only past `Callers`/`Callees`/`Depth`**
  (`analysis/src/dsl/plan.rs::can_swap_filter_with`); label-constrained
  expansions such as `ReachableVia` stay off that list.
- **Interprocedural taint summaries** (`taint_flow/program.rs`): rule-free
  summaries are shared only where a rule has no marks; several targets are a
  union flagged `guessed`.

## Dependencies (shards, toolchain, rustdoc)

Detail: docs/architecture/dependencies.md.

- **One read-only shard per dependency version** under
  `codegraph_home()/deps/<ecosystem>/<name>-<version>/`; built in a `.tmp-`
  sibling and renamed into place, one `flock` per shard. `gc` removes only
  directories holding a `meta.json`; never touch other passes' files there.
- **Only the CLI builds** (`index`/`init`/`sync` → one detached `deps build
  --background`); never MCP or the prompt hook; never the network.
  `CODEGRAPH_DEPS=0`, `CODEGRAPH_NO_BACKGROUND_SYNC=1`.
  Evidence: docs/evidence.md#dependency-graphs.
- **The toolchain shard is the ONE representation of std/core/alloc**
  (`deps/toolchain.rs`), used by the external pass, taint and beliefs alike.
- **rustdoc API indexes fail closed**: only `SUPPORTED_FORMAT_VERSIONS` are
  read; a failing crate's `error` is recorded so it is not retried.
- **Version stamps**: bump `SUMMARY_VERSION` (dependency taint summaries)
  when lowering, engine or stored facts change; std gets no summaries (raw
  pointers/intrinsics) — it stays a library call.
- **A transitive Composer package the project reaches is direct**: one it names
  (imports, `\A\B`), or one holding an ancestor/trait of such a class, read from
  `vendor/` class heads (`deps::project::mark_imported_composer_packages`).
  Evidence: docs/evidence.md#composer-ancestors.

## Cross-graph (atlas, external resolution, federation)

Detail: docs/architecture/federated-graph.md; evidence: docs/evidence.md#cross-graph.

- **The atlas** (`src/atlas/`, `atlas.db`) is written only by CLI
  `init`/`index`/`sync`/`projects` in one `BEGIN IMMEDIATE` transaction
  (contention skipped, never waited out). MCP never writes it.
- **The external pass only reads `unresolved_refs`** and writes
  `external_edges`; in-project edges and results stay untouched
  (`ResolutionContext::foreign_types()` is `None` in-project). Exactly one
  target or nothing. Never from MCP or the hook. `CODEGRAPH_EXTERNAL=0`.
- **A graph with a rustdoc API index answers from it alone**
  (`external/rust/api.rs`); bump `EXTERNAL_RESOLUTION_VERSION` when what the
  pass produces changes.
- **Federation never resolves** (`src/federation/`): one `GraphSet` per call
  opens other graphs read-only under one `Deadline`; an unavailable target is
  shown, never an error. Tests inject `ToolHandler::set_federation_options`
  instead of env.

## Compiler layer (rust-analyzer SCIP)

Detail: docs/architecture/compiler-layer.md; evidence: docs/evidence.md#compiler-layer.

- **Opt-in and CLI-only** (`src/compiler/`, `compiler-sync`, `index
  --compiler`): never MCP, the watcher or the hook. Output replaced only by a
  successful run; a document applies only while its file is unchanged.
- **The compiler wins**: confirmed/corrected/refuted edges keep the
  tree-sitter target in metadata; `compilerOnly` edges are dropped on
  re-extraction. `CODEGRAPH_COMPILER=0` turns it off.

## MIR layer (rustc control-flow graphs)

Detail: docs/architecture/mir-layer.md; evidence: docs/evidence.md#mir-layer.

- **A body's graph answers only while its file's hash matches**
  (`mir/query.rs::is_current`); a changed file is recompiled alone
  (`mir/probe.rs`), never answered from old graphs.
- **The driver is a different rustc**: it builds only in `.codegraph/mir/
  target` and `probe-target`, never the project's `target/`; it is built from
  `mir-driver/main.rs` (no dependencies) per toolchain stamp (the
  `librustc_driver` file, not `rustc -vV`).
- **On for every cargo project, CLI-only**: `init`/`index`/`sync` start a
  detached `codegraph mir sync` (`mir::layer_enabled`); never MCP, the
  watcher or the hook. `codegraph mir off` (`.codegraph/mir.off`) or
  `CODEGRAPH_MIR=0` turns it off.

- **The driver states what the source view needs** (`mir-driver/main.rs`,
  `facts: 1`): drop-flag switches, desugarings (`?`, `for`, `.await`), a
  macro's call line, each call's target resolved in the caller's typing
  environment (else the trait method plus `impls`). `flow/tidy.rs` reads
  these; text heuristics only where a graph lacks them. A file in no cargo
  target is compiled on its own (`mir/probe.rs::standalone`).
- **Callers from the compiler** (`mir/callers.rs`, store `calls` rows written
  with each body): a dispatched call counts for every implementation, marked;
  rows from a changed file are never answered, only named. Bump
  `STORE_VERSION` when a row's meaning changes.

## Control-flow graphs (`codegraph flow`)

Detail: docs/architecture/flow.md; evidence: docs/evidence.md#control-flow-graphs.

- **One graph type and one source view for every compiler** (`flow/graph.rs`,
  `flow/tidy.rs`): MIR (Rust), LLVM IR (C/C++), else the syntax graph
  (`flow/syntax/`), whose `source` names why. The JSON is what codeflow
  renders: a field change is an API change for it.
- **An ambiguous name is an error listing every candidate**, never a pick
  (`FlowError::Ambiguous`); a Rust name rustc does not match is retried by
  its definition line from the index.

## LLVM IR (C/C++ graphs, recursion)

Detail: docs/architecture/llvm.md; evidence: docs/evidence.md#llvm-ir-cc-graphs-recursion.

- **A C/C++ graph is the file compiled as its build compiles it**
  (`llvm/compile.rs`): its `compile_commands.json` argv minus launchers
  (`sccache c++` → `c++`), outputs, `-O`/`-g`/`-W`, then clang `-O0 -g`, the
  raw graph from the IR (`llvm/ir.rs`); CLI-only, every subprocess bounded.

## Bug finding (`codegraph analyze`)

Detail: docs/architecture/analyze.md (and compiler-detector.md).

- **Findings are leads, not proofs**; confidence is a measured precision or
  a belief's strength. A finding is dropped by `codegraph: ignore <rule-id>`
  on its line or the line above (`bugs::suppressed_at`).
- **Rules are kept only if they discriminate**: measured with
  `tools/bugbench/` (fire near a RustSec fix, not in fixed code; Juliet/OWASP
  precision). Evidence: docs/evidence.md#rules-engine.
- **Every YAML rule carries `examples: {bad, good}`**, run by `--check` with
  no index; built-ins (`rules/builtin/*.yaml`) are tested by
  `rules_builtin_examples_pass`. Skill: `.claude/skills/rule-author/SKILL.md`.
- **Verdicts outlive sweeps** (`rules/verdicts/`): a finding's id hashes rule +
  file + enclosing function + the reported code without whitespace (never the
  line); `findings judge <id> tp|fp|wontfix` stores it in
  `~/.codegraph/findings.db` keyed by git remote; sweeps hide fp/wontfix unless
  `--all`; precision comes from `findings stats`, never from rule YAML (rules
  carry `provenance` only). Evidence: docs/evidence.md#finding-verdicts.
- **`entry-binds: CAPTURE`** counts only routes of the function itself with a
  `bind:<capture>` decorator; framework semantics stay in extractors, never in
  the engine.
- **Unresolved or unknown = NOT reached** (`bugs/reach.rs`); `resolves-to`
  sees an unresolved call as `<unresolved>`.
- **Taint sweeps are bounded** (`BugsOptions::taint_budget`: ops, steps,
  source bytes, a deadline); spent → partial results + a `skipped` note.
- **External tools stay opt-in**: Miri and CodeQL are CLI-only (never MCP or
  the hook); the compiler detector is never in the default set (it builds).
  Every run is a bounded subprocess (process group killed at a deadline); an
  inconclusive Miri run is never clean. Tests never run cargo-fuzz.
- **CodeQL license**: only on open-source code, for research, or to
  test/demonstrate it — never on the user's private repos
  (`~/RustProjects/tools/*` etc.).
- **Bump `OBSERVE_VERSION`** (ecosystem beliefs) when observation changes.

## Tool history and cross-session memory

Detail: docs/architecture/history.md.

- **A separate, global, redacted DB** (`~/.codegraph/history.db`, 0600),
  never the per-project schema. `ToolEvent::from_raw` is the only way to
  build a row and redacts before deriving anything. It stores no prompts,
  outputs or file contents.
- **The hook and MCP only read**; ingest is a detached, budgeted
  `history ingest --incremental`. Every read path opens through `atlas::ro`
  and creates no file. `CODEGRAPH_HISTORY=0` turns it off.
