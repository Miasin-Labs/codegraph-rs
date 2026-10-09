# codegraph-rs

Code-intelligence engine: a tree-sitter symbol/call/type graph over a workspace,
stored in SQLite, queried through a pipe-based DSL and exposed as an MCP server
and a `codegraph` CLI.

## Workspace layout

Two crates (`[workspace] members = ["analysis"]`):

- **`codegraph-rs`** (root, lib name `codegraph`, edition 2021) — extraction
  (tree-sitter, 12+ languages), SQLite persistence (`src/db/`), resolution,
  the MCP server, the CLI, and the bridge to the analysis crate.
  - bins: `src/bin/codegraph.rs` (CLI), `src/bin/codegraph-mcp-server.rs` (MCP).
- **`codegraph-analysis`** (`analysis/`, edition 2024) — the pure analysis
  library: CFG, dataflow, points-to, slicing, dominators, taint, complexity,
  co-change, the DSL, and the concurrency lint (`analysis/src/concurrency.rs`).

The root crate depends on `codegraph-analysis` (path dep).

## Build / test / lint (these are the CI gates — match them exactly)

CI (`.github/workflows/ci.yml`) runs, and a change must pass:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings   # a single warning fails CI
cargo build --workspace
cargo test --workspace
```

- Format with **nightly**: `cargo +nightly fmt --all` (shaped by repo
  `rustfmt.toml` + global `~/.rustfmt.toml`).
- For fast local iteration, scope to a crate: `cargo test -p codegraph-analysis`,
  `cargo test -p codegraph-rs --lib`, `cargo build --bin codegraph`.
- GPU code is behind the `gpu` feature (cudarc); default builds are CPU-only.

## Architecture seams

- **`src/analysis_bridge.rs`** materializes a `codegraph_analysis::graph::CodeGraph`
  from the SQLite index (`build_analysis_graph(&QueryBuilder)`), mapping the 22
  codegraph node kinds → 5 analysis kinds and the edge kinds. Snapshotted under
  `.codegraph/analysis/` keyed by an index fingerprint. Every `codegraph analyze`
  subcommand goes through this; no re-parsing of source.
- **MCP engine** (`src/mcp/`) holds an `Rc<crate::codegraph::CodeGraph>` (the
  DB-backed graph). Note there are TWO `CodeGraph` types: `crate::codegraph::CodeGraph`
  (root, SQLite-backed) and `codegraph_analysis::graph::CodeGraph` (in-memory,
  analysis); the bridge converts the former to the latter.

## Conventions & invariants (non-obvious — read before editing)

- **MCP tools are extensible.** The old "frozen at 8 for TS wire parity" rule is
  **RETIRED (2026-06)** — the Rust server is the source of truth now, not a TS
  mirror. **12 tools by default** (`DEFAULT_MCP_TOOLS` in
  `registry/filters.rs`: `search, callers, callees, impact, node, explore,
  status, files, history, tests, diagnostics, grep`), listed on every project
  regardless of size — there is no small-repo gating. `arch, xref, paths` are
  opt-in through the `CODEGRAPH_MCP_TOOLS` allowlist (comma-separated short
  names), as are `recall` (cross-session memory, opt-in until measured),
  `projects` (the atlas's projects, links and dependencies) and `rules`
  (bug-rule authoring, `src/mcp/tools/rules/`; see "Rules engine"), for 18
  in all. `diagnostics` (`src/diagnostics/`) and `rules` are the tools that
  are not read-only. `diagnostics` runs `cargo check|clippy --offline` or the
  project's own `node_modules/.bin/tsc`, detached with output under
  `.codegraph/diagnostics/`, waits at most `wait` seconds, and a later call
  picks up a run still going — never an unbounded block. `rules` writes
  `.codegraph/rules/` (`save`) and a score's work dir (`score`: at most
  `wait` ≤ 55 s, an index the deadline cuts finishes in the background,
  `nextCursor` resumes). `grep`
  (`src/mcp/tools/text/`) is text search over the *indexed* files read fresh
  from disk (so the indexer's ignore rules hold): Rust/ripgrep regex syntax
  (grep's `\|` also alternates), `-i`/`-w`/`-F`, file/dir/glob scope, and
  `mode` lines|count|files (`-c`/`-l`). Files are ranked (code > tests > docs
  > generated; comment and `mod tests` lines last); hits go out the way
  agents read them — `N: text` lines grouped under their innermost indexed
  symbol, optional `before`/`after` context as verbatim `N- text` (snapping to
  a definition at most twice the window) — with the file's `count` and
  `more` for what was left out; config values (YAML/TOML/properties) are
  withheld (bare `N`). It is bounded by a 3s deadline
  (`CODEGRAPH_GREP_DEADLINE_MS`) and a 2 GiB byte budget
  (`CODEGRAPH_GREP_MAX_BYTES`); a search that runs out returns `incomplete`
  with a `nextCursor` that resumes at the first unsearched file (candidates
  are path-ordered, so a page is always a searched prefix; a page past the
  40-row cap re-searches the same range — with 4x the deadline, since it
  already finished once — to rank it identically). Keep `server_instructions.rs` naming exactly the default set. The
  surface is shaped by mined agent behaviour (627k tool calls, 2026-09):
  `search`/`node` take a `symbols` batch (agents otherwise grep `a|b|c`),
  `search` takes `projectPaths` for several indexes in one call,
  `callers`/`callees` take `depth` (1–5, default 1; past one hop each row
  carries its `hop` and, from hop 2, the `via` row it was reached through —
  the shortest hop wins when rows of several definitions meet), and every
  tool that emits source (`LEDGER_TOOLS` in `service/execution.rs`: explore,
  node — file view AND symbol `code`, rules — `variant`'s function window,
  `kind: ruleVariant`) gets the per-connection ledger
  (`explore_session`) injected and records into it, so a re-read of
  unchanged lines returns `alreadySent`. `grep` is a ledger tool too, but
  its one-line (possibly clipped) hits are recorded apart
  (`explore_session/grep.rs`, injected as `_cgGrepSession`): explore's
  allocation treats any recorded range as the file being held, so grep must
  never write into the source ranges. It reads both and lists hits the
  session holds as `alreadySent` line numbers. The service records the result
  *after* the MCP projection (what actually went out), never a cancelled
  call's. A new source-emitting tool must join `LEDGER_TOOLS`, honour the
  ledger, and be understood by `explore_session::emissions`. Every structured
  field must be declared in its output schema — the payloads set
  `additionalProperties: false`, and clients reject undeclared fields.
  **Wire shape** (`ToolResult::into_mcp_projection`): a tool with an output
  schema sends `structuredContent` and, as its one text block, that payload
  as compact JSON (the spec's SHOULD; hosts show the model the text, so the
  payload IS the token cost — keep it free of request echoes, ids, and
  derivable fields; rows are `output::SymbolRow`/`SymbolRef`, file-grouped
  `FileSymbols` where paths would repeat — `output/graph.rs`). Every tool
  declares one (2026-09: callers/callees/impact/tests/history/diagnostics/
  arch/xref/paths joined the rest), keeping its human `text()` unchanged for
  the CLI and tests; a miss is a success payload with `notFound: true`, and
  payloads are fitted to the budget with `output::fitted`. The text-only
  projection (text as-is, no JSON envelope) remains for a tool that has none.
  Hosts rarely show `_meta`,
  so the projection also puts `_meta.notices` (stale files, auto-sync off,
  worktree mismatch, old extractor — `NoticeKind`) where the model reads: a
  `notices` array right after `kind` in the payload (every success schema
  declares it — `output/notices.rs`), or leading `⚠️` lines of a text result.
  Handlers only record notices, so the CLI's text never changes. Every result is bounded by
  `format::mcp_output_budget()` (24K chars default; `CODEGRAPH_MAX_OUTPUT_CHARS`
  overrides, `0` = unbounded): tools shape their own payloads first — whole
  rows/lines with a `truncated` flag, `files` pages with `nextCursor` — and
  the generic `cap_structured_content` is only a last resort. The CLI prints
  the human text instead, which stays unbounded unless the env var is set. The
  inference vulnerability engine (`vuln`/`verify_roles` tools, `analyze vuln`)
  was **deleted (2026-09)** — recover it from git history, don't re-gate it.
  To add one, update the domain-shaped `src/mcp/tools/` tree: (1) route the
  tool in `handlers.rs`/`ToolHandler::execute()`; (2) add the handler in the
  owning domain module (`graph/`, `explore/`, `admin/`, etc.),
  getting the graph via `self.get_code_graph(...)` or bridging with
  `analysis_bridge::build_analysis_graph_cached_with_options`; (3) register
  the schema in `registry/` using the shared schema builders and
  `read_only_annotations()`; (4) keep the registration-shape test
  `tool_definition_json_is_wire_compatible_with_ts` green — it no longer means
  TS parity, but it still guards names and schemas; (5) add a functional test
  in `tests/mcp_tools_test.rs`. Heavy analyses may ALSO ship as
  `codegraph analyze …` CLI subcommands mirrored by `src/analyze/reports/`
  report fns.
- **Call rows say how sure they are; callees say where the graph is blind**
  (`resolution/unresolved_calls.rs`, `EdgeNote`). A callers/callees/node/
  explore row carries `confidence` + `resolvedBy` only for a guess
  (`Edge::guess`: confidence < `SURE_CONFIDENCE` 0.9 — a pick among
  same-named candidates, word overlap, fuzzy, cross-language), or a
  heuristic edge's synthesizer; sure rows stay bare. Callees (and node) list
  the calls left in `unresolved_refs` — exactly the refs that resolved
  nowhere, in-project or external — as written (args `(..)`, PHP `->`, a
  dropped receiver `.m`), one entry per name with its lines, `unknown`
  first: `external` when the qualifier is a PHP class or an import the
  project does not define, or nothing in the project that such a call can
  run (same runtime; a member call a method, a bare PHP call a function, a
  PHP scope `scopeM` for `->m()`) bears the called name; else `unknown`.
  Callers add `possibleCallers` (unresolved, non-external calls naming the
  symbol; one table scan, ~10–30 ms on 50–90k refs). Query time only, no
  index change. Measured (2026-10, 150 random PHP methods per corpus, fresh
  index): monica 617 external / 583 unknown, foundations2 595 / 106; 90/90
  sampled externals were vendor/builtin calls (local scopes called as
  `->byReps()` were the one false class, 10/605, before the `scopeM` rule).
- **Time-boxed callers must never do unbounded work.** Claude Code kills a
  `UserPromptSubmit` hook at 30s and MCP clients time out requests; a killed
  transaction rolls back, so inline work on a large index fails on every try.
  The prompt hook checks the schema read-only (`db::database_schema_is_current`)
  and the vocabulary state (`CodeGraph::segment_vocab_state`); MCP
  `get_code_graph` checks the schema before opening a `projectPath` index.
  Anything short of current/complete goes to `sync::background::
  spawn_background_sync` (a detached `codegraph sync`; it only ever launches
  the `codegraph` CLI binary, never the current test/server executable, and
  `CODEGRAPH_NO_BACKGROUND_SYNC=1` keeps work inline). Per-open schema repair
  (`repair_shared_schema_v9`) must stay cheap for the same reason, and
  `rebuild_name_segment_vocab` must stay one transaction that ends by marking
  the vocabulary complete.
- **Every `git` subprocess goes through `codegraph_analysis::git_env::git()`**
  (`crate::git_env::git()` in the analysis crate), never `Command::new("git")`
  — production code and tests alike. Git exports `GIT_DIR`/`GIT_INDEX_FILE`/
  `GIT_WORK_TREE`… to hooks, and a child `git` follows them instead of its
  `current_dir`: codegraph runs from hooks (`sync --quiet`), and a test
  suite run by a pre-push hook flipped the real repo's `core.bare` and
  staged fixtures into the real index (2026-09). The helper drops git's own
  `git rev-parse --local-env-vars` list; check with the suite run under
  `GIT_DIR=<decoy>/.git GIT_INDEX_FILE=… GIT_WORK_TREE=…`.
- **Recursive AST/graph walkers must call `ensure_sufficient_stack`** (crate
  root fn) at the recursion head — depth is bounded by input, not thread stack;
  a deep input otherwise aborts the process.
- **Work run per declaration, reference, node or match must not be O(file).**
  A bundled JS file (25–74 MB, tens of thousands of nodes) made every such
  loop quadratic and pinned `codegraph sync` for hours (2026-09). Use the
  file-level indexes instead: `resolution::line_index` (`Lines`/`LineSpan`
  for lines, `LineStarts` for offset→line, `slice_lines`, and `SourceMemo`
  for anything derived from a file's text), `read_file_arc` (never
  `read_file`, which copies the file), `ResolutionContext::
  scopes_enclosing_line` / `get_nodes_in_file_named` (never
  `get_nodes_in_file` per reference — it copies every node), extraction's
  per-parent `SiblingIndex`, and the synthesizers' `FnIndex`. tree-sitter's
  sibling/parent navigation is itself linear in the parent's children, so
  never call it per child. Check a change with an old-vs-new index of a real
  corpus: the graph tables must stay byte-identical.
- **Per-language behavior lives in static rules tables**, looked up by language
  id: `cfg_rules.rs`, `dataflow_rules.rs`, `concurrency_rules.rs`
  (`for_language(lang)`). Add a language by extending these, not by branching in
  the walkers.
- **Every CFG must pass `FunctionCfg::validate()`** (`analysis/src/cfg/validate.rs`):
  blocks 0/1 are ENTRY/EXIT, no dangling edges, every dead-end block ends in a
  jump, and EXIT is reachable whenever the function can terminate. `build_cfg`
  `debug_assert`s it, so a builder change that breaks it panics debug builds —
  check a change against real corpora, not just fixtures (it held on 119k
  functions across 10 languages, 2026-09).
- **Rust method calls on a non-identifier receiver carry `receiverDropped`**
  (`v.iter().next()` reaches resolution as bare `next`) **and the receiver as
  compact text** in `receiver` metadata (`extraction/languages/rust/
  receiver_text.rs`, also for macro-token calls: whitespace/comments gone, a
  method call's args `()`/`(..)`, a tuple `(..,..)`, ≤200 bytes or not
  recorded; changing it bumps `EXTRACTION_VERSION`). Resolution types that chain link by link
  (`infer_rust_chain_type`) instead of re-reading the file; a chain it
  cannot type falls back to the name rules below.
- **Rust extraction keeps what names a Rust item** (`EXTRACTION_VERSION`
  35): a path type is one reference to the whole path (`fmt::Result`,
  `D::Error`, `crate::a::B` — never a bare `Result`), `Iterator<Item = T>`
  references `T` only; an impl's associated `type`/`const` is qualified by
  its Self type even when that type is borrowed, generic or in another
  file (`impl Visitor for Map<K, V>` -> `Map::Value`, never a bare
  module-level `Value`), and `impl Tr for a::B`/`&mut B` gets its implements
  edge; a `const`/`static` initializer's calls (closures too) are the
  item's; `x.m::<T>()` inside macro arguments is a call; route handlers
  keep their path (`get(api::list)` -> `api::list`).
- **A bare Rust name resolves as rustc scopes it** (`rust_path/bare.rs`):
  a type reference, bare call or `impl` trait resolves through the module
  tree — the fn-local `use`s holding it, the file's own `use`s, then the
  module's items and globs — to the one project item it binds; nothing when
  a `use` binds another crate's item (`use axum::extract::State`, `use
  std::path::Path`, directly or through a re-export: `Resolution::External`);
  one of the `cfg` alternatives (`#[cfg(test)] use mocks::f;` beside the real
  `use`) by nearness, never a third namesake. Only a name nothing binds (a
  prelude item, a local, a macro's item) reaches the name rules. A generic
  parameter shadows every item (`rust_generics.rs`: one scan per file,
  kept by the context's `get_file_derived` — a wrapping context must
  delegate it), `name!(…)` resolves only to a `Macro`, and a bare name never
  names an impl's associated item. `main.rs` does not see `lib.rs`'s `use`s
  (the layout gives both one module path). The frameworks' PascalCase rule
  (first same-named struct, `/types/` preferred) is retired: the compiler
  agreed with 28–34% of its edges. A path's first segment is a module only
  where it is in scope — a child `mod` of that module, its file, or a `use`
  of a project path (`is_local_module`): tokio's `crate::loom::std` does
  not make `use std::task::Context` elsewhere a project path (it did, and
  put ~500 std references on project namesakes). `use` path segments that
  are no child module are looked up as re-exports (`crate::loom::sync`
  through `pub(crate) use self::std::*;` — `walk_modules`). A `use` that
  reaches a real project module (not a one-file crate's) lacking the item —
  declared inside a macro call, like tokio's `cfg_rt! { pub struct
  JoinHandle }` — names nothing (`BareBinding::Unindexed`), never a
  namesake elsewhere. An inline `mod`'s own item shadows a file-level `use`
  of that name (`fn ptr` in `mod tests` beside `use core::ptr`).
- **`cfg` alternatives are decided as a build decides them**
  (`rust_path/cfg.rs`): each item's `#[cfg(…)]` attributes are read once per
  file; among alternatives (several `use`s or twins binding one name), those
  the host build never compiles drop out — unconfigured cfgs (`loom`,
  `miri`, `docsrs`, `tokio_unstable`) are off, target predicates answer for
  64-bit linux, and a `mod` declaration's cfg covers its files; `test` never
  decides (rust-analyzer analyses with `cfg(test)` on). Still tied, a `use`
  alternative the crate's *default features* do not compile drops out
  (tokio's `parking_lot` `Mutex`/`MutexGuard` vs the std ones); `cfg` twins
  of one item are never decided by features (a default-feature pick
  disagreed with the compiler on `memchr_inner`). An import of another
  crate's item competes the same way (`#[cfg(not(feature = …))] pub use
  std::sync::MutexGuard`). A name bound once keeps its binding whatever
  guards it, and a reference in code the build leaves out keeps every
  alternative.
- **Rust call syntax decides what a call can run** (`name_matcher/rust_call.rs`):
  a bare `f()` targets a function, tuple struct, const/static or enum variant,
  never a method or field; a name bound locally (param, `let`, closure, match
  arm) shadows project items, and one a `use` binds to another crate's path
  (`use axum::routing::get; get(h)`) is that crate's, never a project fn; `Ok/Err/Some/None/drop/size_of…` stay std unless
  the file defines or imports a project item of that name. The same scope
  rules gate bare-named references (`match_rust_reference`): an `impl`/derive/
  supertrait target must be a trait, an enum variant needs a `use`, and the
  prelude types (`String`, `Vec`, `Option`, `Result`, `Box`) are std's unless
  imported. An untyped or dropped receiver whose method std defines anywhere
  (`STD_METHOD_NAMES`, 1,842 names generated from rust-src by
  `tests/std_method_names.rs`; regenerate with
  `CODEGRAPH_REGENERATE_STD_METHODS=1 cargo test --test std_method_names -- --ignored`
  after a toolchain bump) stays unresolved. One whose method a direct
  dependency defines (`ResolutionContext::is_rust_dependency_method`) may only
  land on a project method whose owning type the calling file names
  (`name_matcher/dependency_names.rs`; `recv.m()` needs exactly one such
  method): `node.walk()` in a file that never names `ModuleLocation` stays
  unresolved, `tile.window()` next to `Tile` still resolves.
- **A call lands only on what it can run** (`resolution/call_target.rs`,
  all languages): `admits` keeps a call off `import`/`export` bindings (even
  same-file), off a field/property/constant/variable unless it is in the
  caller's file or the import resolver found it (never from PHP/Java), and
  off a language outside the caller's runtime (`share_runtime`: web, JVM,
  .NET, native C-ABI incl. Rust/Swift, …; `unknown` excludes nothing).
  Exact/fuzzy filter candidates so the next one wins; other strategies'
  picks fall through. Framework resolvers (the deliberate bridges: Tauri,
  Swift/ObjC, RN, LWC) are exempt; the JSX/Vue template synthesizers keep
  to the template's runtime. Old-vs-new: PHP calls → import/field/constant/
  other language 0 (were 886+13 monica, 851+82 foundations2), Rust edges
  identical; known real losses: PyO3 Python→Rust, names only an unfollowed
  workspace re-export binds.
- **Name guesses are measured against a compiler** (`tools/resolution-precision/`,
  SCIP from rust-analyzer/scip-typescript/scip-python/scip-go; 2026-10, 10
  corpora, this repo left out of the Rust figures): typed and scoped
  strategies are 96–100% right; the guesses are not — receiver-word overlap
  (`instance-method@0.65`) 27–35% (Go 80%), the best of several same-named
  (`exact-match@0.40/0.70`) 17–47% (Go 0.70: 98%), the sole same-named
  (`exact-match@0.90`) 80–97%; most misses are std/dependency methods (`.map`,
  `.get`, `.append`) landed on a same-named project method. Re-run it before
  changing a guess.
- **`new X(…).m()` resolves to `X::m`** (`name_matcher/constructed.rs`;
  Java/Kotlin/C#/JS/TS/PHP): the one method of project class `X`, the
  caller's file first, then the imported class; else nothing (older
  strategies still run). Old-vs-new: OWASP +880, Juliet Java CWE89 +976
  call edges, none lost.
- **PHP `Class::m()` resolves on the class the file names, never by word
  overlap** (`resolution/php_classes.rs`; extraction keeps the scope:
  `Contact::find`, `self::m`, `parent::m`, `$class::m`, `\A\B::m`). The
  name goes through the file's `use` imports, else its namespace, to one
  project class (namespaces come from a per-file scan, `get_file_derived`);
  `m` is looked up on it, the traits it uses, then up its `extends` chain.
  `parent::` starts at the enclosing class's parent. A class the project
  doesn't define (facades `Auth`/`Route`/`Arr`, vendor classes) runs
  nothing — no other strategy guesses. In a Laravel app
  (`frameworks/laravel/eloquent.rs`) a model's undeclared `m` (its chain
  reaches `Eloquent\Model`/`Pivot`/`Foundation\Auth\User`) is a local
  scope `scopeM`, or — for the forwarded Model/Builder/Query\Builder API
  (a list generated from laravel/framework) and `where*` — a `calls` edge
  to the model class with `dispatch: eloquent` (never turned into
  `instantiates`; MCP rows say `dispatch: "eloquent"`). PHP instance calls
  with an unknown receiver no longer take the sole same-named project
  method (~36% right on monica/foundations2).
- **PHP `$x->m()` resolves on the receiver's type, never by word overlap**
  (`name_matcher/receiver/php/`). The receiver extraction keeps
  (`this->contact->tasks()`, `User::query()`, `(new X)`; `$this->m()` is a
  bare `m` without `phpFunction`) is read as a chain: its head typed from
  `$this`, a parameter or property type (hints, promoted parameters,
  `@var`/`@param`/`@property(-read)`), the latest assignment or `foreach`
  before the line (a closure sees the names it `use`s, an arrow fn all),
  `new X`, `X::m()`; each link by a project method's declared or `@return`
  type (`static`/`self` = the receiver), a property's type, or Eloquent's
  rules. A union types only if one member is a project class. The facts
  come from one tree-sitter parse per file (`get_file_derived`
  "php-type-facts"); per reference only lookups. A typed receiver runs its
  class lineage's method, else an interface's declaration, else nothing; an
  untyped one (or an unknown `m` on `$this` in a trait) goes to the name
  rules, which no longer guess PHP methods by receiver word overlap (~20%
  right once receivers are typed). In Laravel (`frameworks/laravel/
  eloquent.rs`; the framework facts are data only, in `eloquent_api.rs`):
  a model's `query()`/`where*`/builder methods give a query over it,
  `find*`/`first*` the model, `get`/`all` a collection, a relation method
  (body `return $this->hasMany(X::class)…`) a relation over `X`, the magic
  property `->tasks` `X` or a collection, `scopeX($query)`'s first
  parameter a query over its model, `Model::factory()` its factory, and a
  statement `$q->active();` narrows `$q`. A forwarded call is a `calls`
  edge to the model with `dispatch: eloquent`, `eloquentMethod` and
  `eloquentScope` `model`|`relation`|`local-scope` (+ `eloquentScopes`)|
  `record` — static calls too. Calls of one chain share the chain's start,
  so edge identity keeps one edge per target (the outermost call's), and a
  `record` edge is made only on a plain variable/property so
  `X::find($id)->update()` keeps its lookup. Old-vs-new against master
  (2026-10): monica +2,614 PHP call edges, 500 dropped or retargeted
  (30/30 sampled were wrong); foundations2 +787, 175 (28/30 wrong);
  150/150 sampled new edges right.
- **PHP `f()` resolves by PHP's function-name rules, never by name guess**
  (`resolution/php_functions.rs`, run first in `resolver/engine.rs` for refs
  extraction marks `phpFunction` — `$this->m()` is also named bare `m`, so
  only the marker says "function call"). `use function A\f [as g]` binds the
  name alone; else `N\f` in namespace `N`, then global `f`; `\A\f()` is
  absolute, `A\f()` namespace/import-relative; names compare
  case-insensitively. Only a PHP `function` node is a target (methods of
  anonymous classes are methods: `methods_are_top_level`); a built-in or
  vendor helper (`empty`, `count`, `now`, `request`, `config`) stays
  unresolved as written, for external resolution. Old-vs-new: bare calls →
  methods 0 (were 4 monica, 1,053 foundations2, 4,947 laravel/framework, all
  wrong); project-function edges kept (222 monica), +2,096 laravel/framework.
- **Laravel routes are read from the syntax tree** (`frameworks/laravel/routes.rs`;
  framework resolvers get the parsed tree through `FrameworkResolver::extract_parsed`,
  the others still read text). A route node is `METHOD /full/path` (group
  `prefix`/`name`/`middleware`/`controller`/`namespace`, chained or array form; resources
  expand to one node per action, `PUT|PATCH` style), its `decorators` are its middleware
  as written, outer groups first (`can()` → `can:a,m`); `post_extract` applies the
  prefix/middleware of files `bootstrap/app.php` (`withRouting`) or a provider
  (`->group(base_path(..))`) mount, and `require`d route files. Node ids hold the URI as
  the route call writes it, so mounts never change them. Handlers are `Class@method`,
  resolved through the route file's imports.
- **Rust `recv.m()` resolves on the receiver's inferred type, `Type::m()` only
  on a project type named `Type`** (`name_matcher/rust_method.rs`, inference
  in `name_matcher/receiver/rust/`). A type the project doesn't define runs no
  project method, and a common std method name is never guessed; only
  project-specific names a project type lacks reach the old name-similarity
  fallbacks. Don't reintroduce word-overlap guessing for Rust. Types flow
  through chains (`links.rs`): the head is `self`, a local/param/static, a
  `Type::assoc(..)`/free-fn call (indexed signature return type), then each
  field's declared type, each project method's return type (`Self` = the
  owner), and what std wrappers/containers/iterators hand out
  (`adaptors.rs`: `RefCell::borrow_mut`, `Mutex::lock` → `LockResult<T>`
  opened by `unwrap/expect/?` or run through for parking_lot, `Option`/
  `Result` adaptors, `Vec::get/first/pop`, `HashMap::get/values/entry`,
  `iter().find/next`). Locals bound by `let (a, b) =`, `for x in`, a closure
  param of an iterator/`Option` combinator (`closures.rs`), a tuple-variant
  pattern (`variants.rs`), or `self.0` of a tuple struct are typed the same
  way, and so is a newtype pattern `W(x): W<T>` (param, `let`, closure):
  `x` gets `W`'s one field — a project tuple struct's declared field, or
  from the static table in `receiver/rust/newtypes.rs` (axum `State`/
  `Json`/`Path`/…, actix `web::Json`/…; never `web::Data`). A call made
  directly on a lock result runs on the guarded `T` (`through_guard`)
  unless it is a `Result` method. A type the module tree finds is pinned to
  its definition (`Home::Defined`, `type_definition`/`fn_definition` in
  `rust_path/`): its methods are those whose impl names that same type
  where written (`broadcast::Sender::send` is not `mpsc::Sender`'s), an
  inherent (`pub`) method beats a trait impl's (never `pub`), and ties go
  to the name rules' nearness — never to the calling fn itself (`Type::
  m(self)` in a trait impl's `m` delegates to the inherent `m`). `self.m()`
  is typed on the enclosing impl (a `Deref` wrapper `Self` like `Arc` is
  left to the name rules), and `recv.m()` inside `fn m` with an untyped
  receiver is never `m` (wrappers delegate). A method of another crate's
  type no adaptor knows returns that crate's type (`Router::new().route(..)
  .with_state(s)` runs no project method; extension-trait methods on it
  still resolve), and a tuple receiver runs none.
  The first unknown or external link ends the chain — never guess the
  rest — and a generic parameter (`T`, `Self::Item`) is unknown, not a
  type, unless its bounds name project traits (below). A binding inside a block that closed before the call is out of
  scope (`let l = { let l = std_thing(); W::from_std(l) };` types `l` by
  the block's tail); a closed block's binding is used only when the one in
  scope spells no type. A `Type::m` whose `Type` a `use`/path puts in
  another crate runs no project namesake's method (`AtomicUsize::new` after
  `use std::sync::atomic::AtomicUsize`), and an external type runs only
  non-`pub` (trait-impl) project methods whose impl names that same foreign
  type where it is written.
- **Trait objects and bounded generics dispatch** (`receiver/rust/`,
  `rust_generics.rs`): a receiver typed `dyn Trait` (behind `&`, `Box`,
  `Arc`, `Pin`…), `impl Trait`, or a generic `T` whose bounds (inline or
  `where`, innermost item first, read once per file) name project traits
  resolves to the one trait *declaration* of that method in the trait's
  body (else a supertrait's, `trait IntoUrl: IntoUrlSealed`), as rustc
  does — `resolvedBy: "trait-dispatch"`, metadata `dispatch: "dynamic" |
  "generic"`; `T::m(..)` too. Two bounds declaring it, or a bound of
  another crate, is no target; an implementation is never picked. The
  implementations hang off the declaration as the existing `interface-impl`
  dispatch edges (the synthesizer's, now also for Rust `enum`s; the
  compiler layer confirms/adds/removes the same edges — there is no third
  representation), capped at `MAX_RUST_IMPLEMENTATIONS` (64) per trait
  method, same file first, the kept ones carrying `implementations` +
  `capped`. Callers/impact follow both hops; MCP callers/callees rows carry
  `dispatch: dynamic|generic|implementation` and the node/flow notes say
  so.
  (Only the external pass continues past a dependency type, below; an
  external type carries the crate its path named: `Home::External { krate }`.)
  Inference runs per reference, so anything it reads per file must be
  cached: `use` leaves and fn-local `use` leaves come from the contexts'
  per-file caches (`get_rust_use_leaves`, `get_rust_fn_local_uses`), line
  boundaries from `line_index.rs`; a per-reference whole-file scan there
  once doubled resolution CPU.
- **Rust module paths resolve by walking the module tree**
  (`name_matcher/rust_path/`): `crate::`/`self::`/`super::` from the
  caller's module (file + inline `mod`s), and `m::f`/`m::Type::new` only
  when `m` is a module *in scope there* — a child `mod m` (file, `mod.rs`
  or inline), or a `use` (renames, globs, `pub`/`pub(crate)` re-exports)
  resolved in the module namespace (`Namespace::Module`); a `mod` hidden in
  a macro call (`cfg_rt! { mod m; }`) is stood in for by its File node, and
  `use`/`pub use` lines at a file's top level inside a macro call (`cfg_rt! {
  pub use self::builder::Builder; }`) count as the module's (`macro_level_
  uses`, derived once per file the same way); a re-export the tree still cannot follow guesses
  only the one item of that name in the named module or a child of it. A
  path whose first segment is a workspace crate (`codegraph::types::Node`,
  `tokio::sync::Mutex` in tokio's tests) starts at that crate's root;
  `T::Value` (a generic over a project trait) is the one project trait's
  associated type of that name; `Self::Output` in a trait impl names the
  trait's type, so an impl alias is not its target. Inline modules of the
  caller come from its enclosing `mod` scope or real `mod`s in its
  qualified name (`outer::walk`, `usize::index_into` are no modules).
  A fn-local `use` (`LocalUse`, cached with its line) binds only inside
  the fns enclosing that line, and shadows the module's names there.
  `use std::fmt` + a project `fmt` elsewhere stays std's; a private free
  item is never reached from outside its module; exactly one target or
  nothing, and a scoped path gets no same-crate shape guess. The sequential and
  snapshot resolvers share one prefilter (`has_any_possible_match_by`) —
  the snapshot's copy once dropped every `self::m::f`.
- **Dependency method names** (`src/resolution/rust_deps/`): `Cargo.lock`'s
  direct deps (plus crates they `pub use`, 2 hops: `clap` → `clap_builder`)
  are found vendored or in `$CARGO_HOME/registry/src/*` and `git/checkouts`
  (never fetched), and their public `self` methods read with
  tree-sitter-rust (bounded: 4k files / 32 MiB per crate, 20 s per run,
  `CODEGRAPH_RUST_DEPS_BUDGET_MS`). One versioned text artifact per crate
  version, shared by every project in `~/.codegraph/deps/crates/` (dir 0700,
  files 0600, temp+rename; `CODEGRAPH_DEPS_DIR` moves the root); vendored
  sources go to the project's `.codegraph/deps/`. Artifacts are built only
  when `IndexOptions::dependency_scan` is set (CLI `init/index/sync`), never
  by the MCP catch-up sync or the hook; resolution only reads them. Bump the
  scanner version in `rust_deps/store.rs` whenever `scan.rs` changes what it
  records. These names stay even where a shard exists: they feed the
  in-project refusal rule, which must hold from the first index and load
  cheaply on every resolver start (see the architecture doc).
  `CODEGRAPH_RUST_DEPS=0` turns it all off; a missing lockfile,
  source, or artifact is today's behaviour. Other passes may keep
  per-package *directories* (`<name>-<version>/`) in the same `crates/` dir;
  this pass only reads and writes its `.api` files and leaves the rest alone.
- **Analysis IR: `IrFunction.params` excludes the receiver and a method call's
  `args` exclude its receiver** (both live in `receiver` fields). Points-to
  binds a call op to a `Calls` edge target only when exactly one same-named
  target fits (`points_to/binding.rs`); ambiguity binds nothing. Every op
  has a source span (`IrFunction.spans`, parallel to `body` — the call
  node's start line/col, the index's call-edge key). Rust/Python/TS/Go keep
  their bespoke lowerers; Java/C/C++/PHP (and taint for Python/JS/Rust) use
  the rules-driven lowering (`ir/lower/`, tables `ir_rules.rs` + `cfg_rules.rs`),
  which also records every expression's value (`values`) and each call's
  argument places (`call_places`, for out-parameters), declared `locals`
  and C++ `reference_params`. Unknown syntax becomes a synthetic
  `<kind>(children…)` call, never dropped. `ir::shared::canonicalize`
  renames every spelling of a field/global (`data`, `this.data`,
  `Cls.data`) to one `@Cls.data` variable, one op for one op. Rust adds an
  `ExpressionRules` table (`ir/lower/values.rs`): blocks/`if`/`match` have
  values (a fn's tail is its return), patterns bind from what they match
  (a variant's path and a guard bind nothing; tuples positionally),
  `S { a: x }`/`Ok(x)`/`Err(x)`/`(a, b)` are named values written field by
  field, `e?` is a branch on `e` (so `validate(&x)?` guards) that goes on
  with `e.Ok`, macro token trees become arguments (a name, a format
  string's `{name}`s, every name a group reads), and closures/`async`
  blocks lower in place (a closure's params take the receiver of the call
  it is passed to; a `return` inside ends only the inlined body). A field
  read projects through copies, field reads, wrappers
  (`PropagationRules::projections`) and call results; summaries record
  returned struct fields (`returns_fields`) and per-field writes.
  `reaching_defs/` is flow-sensitive over IR blocks: access paths ≤3 deep,
  strong writes kill the place and below, constant branches prune
  (`consts.rs`). `taint_flow/` marks rule captures onto it and searches
  backward from sinks; library propagation is the static
  `propagation_rules.rs` (plus position-aware local lists, `lists.rs`);
  validation guards clean what their safe edge dominates (`guards.rs`).
  **Interprocedural** (`taint_flow/program.rs`): each function gets a
  `Summary` over its inputs (param/receiver/`Global(key)` + field path):
  what reaches its return, what it writes callers see, which inputs reach a
  sink, which sources it returns — every fact with its cross-function
  path. Bottom-up over SCCs, recursion a ≤4-round fixpoint; per rule for
  functions the rule touches (sanitizers cut paths, so a rule-free summary
  can't be reused there), a *pure* no-marks summary shared by all rules
  elsewhere. A call into project code without a summary carries nothing;
  several targets are a union flagged `guessed`. Shared storage written
  with a source reaches sinks of functions nothing calls (dtors, handlers)
  — also `guessed`.
- **SQLite schema is versioned** (`src/db/schema.sql` + `src/db/migrations.rs`,
  currently through v11: `compiler_symbols`). A schema change must bump
  `schema_versions`, add an idempotent migration, treat new columns as
  nullable (backfill on re-index), and update count/size pin tests
  (`tests/db_test.rs`, `cli_tools_test`, `mcp_server_test`, atlas fixtures).
  Readers of *another* graph (shards, linked indexes) accept
  `MIN_READABLE_SCHEMA_VERSION..=CURRENT` (9..=11): a bump that only adds
  project-side tables must not make every shard unreadable or rebuilt.
 - Language-support additions pin sizes with **count tests** (a regression guard
   on how many nodes/edges a fixture yields).
 - **Extraction is bounded by the pinned tree-sitter grammar.** A grammar that
   can't parse some (usually *nightly/unstable*) syntax misparses that item and
   degrades extraction for it alone. Known, test-pinned Rust cases (all on
   tree-sitter-rust 0.24): `const trait` (no trait node; required methods hoisted
   to bare fns — `rust_const_trait_is_a_known_grammar_limitation`), **trait
   aliases** `pub trait X = A + B;` (no node; upstream #229) and **declarative
   macros 2.0** `pub macro m {…}` (no node; upstream #45) —
   `rust_trait_alias_and_macro2_are_known_grammar_limitations`. (`const impl`,
   `~const` bounds, let-else, GATs, const generics, raw idents, `gen` blocks,
   safe/unsafe `extern`, auto traits, and doc comments all parse fine — don't
   add extractor branches for them.) Other languages: C/C++ macro-confused
   `namespace`/`switch` "functions", Kotlin `fun interface`. The fix is a grammar
   bump, not an extractor branch. Macro **expansion** is also out of scope —
   tree-sitter parses tokens, so symbols *generated* by a `macro_rules!`
   invocation are never extracted (only the macro def + the call site are).
   `NodeKind` now has **27** variants (`Macro` for `macro_rules!` defs,
   `Section` for Markdown headings); `map_node_kind` (analysis bridge) maps
   both to `None` — neither is callable analysis code.
 - **No TypeScript parity.** Behaviour is Rust's own: no JS-semantics
   emulation (truthiness, UTF-16 lengths, `parseInt`/`toFixed`, `indexOf`
   offsets), no fields or shims kept "for parity", no "Ported from x.ts"/"TS:"
   comments. A comment explains the Rust code; numeric CLI args are typed clap
   args (garbage is a usage error, out-of-range values clamp).
 - **Shared helpers, not copies.** Epoch milliseconds come from
   `crate::utils::now_ms()`. Installer targets that keep codegraph under a JSON
   `mcpServers` object go through `targets/shared.rs`
   (`write_mcp_servers_entry` / `remove_mcp_servers_entry` /
   `json_config_snippet`; JSONC files via `upsert_jsonc_entry` /
   `remove_jsonc_entry`); a target file holds only its paths, entry shape,
   detection heuristic, and leftovers to clean. `tests/installer_targets_test/golden.txt`
   pins every target's output byte for byte (`CODEGRAPH_UPDATE_GOLDEN=1`).

## Markdown documents

`src/extraction/markdown/` makes Markdown files first-class. The pieces:
- **Sections.** Each heading is a `Section` node, nested by level and
  spanning up to the next heading of its level or higher. Its `docstring`
  is its first paragraph, which is what search reads. A file named
  `NNNN-slug.md` (rust-lang/rfcs) is also a `Module` named `RFC NNNN`, and
  each `Feature Name:` in its header becomes a `Constant` named `x`,
  qualified `…::feature(x)`.
- **Doc examples.** A fenced block with a language tag (or rustdoc's bare
  ```` ```ignore ````) runs through that language's extractor. An untagged
  block counts as Rust only if it contains Rust keywords AND parses with no
  error. That matches rustdoc/mdBook, and the parse check keeps grammar
  sketches and shell sessions out. Doc-example nodes live inside their
  section with document lines/bytes, and every node from a `.md` file is
  `language: markdown`.
- **Kept out of code.** `QueryBuilder::get_all_nodes` (used by resolution
  and the analysis bridge) skips markdown nodes, and a block's own
  references are dropped. So a README's `fn spawn` is never a call target,
  and search ranks doc examples 30 below code (`node_bonus`).
- **Citations.** References are named `rfc:N` (`RFC 2585`, `RFC #2585`,
  `rust-lang/rfcs#N`, RFC URLs), `doc:path[#anchor]` (relative `.md` links,
  with dots written `%2E`) and `feature:x` (`feature(x)`, "feature gate
  `x`", and Rust `#![feature(x)]` via `languages/rust.rs`).
  `markdown::links::resolve_document_links` binds them before general
  resolution, which never sees them. `#L12` in a link resolves to the
  innermost section holding line 12, `#slug` to the heading with that
  slug. Edges carry `referenceName`, so re-indexing a target restores and
  relinks them. The scope is everything when a document changed, otherwise
  just the changed files.
- **Bounds.** Per file: 2,000 headings, 256 blocks / 64 KiB each / 1 MiB
  total, 4,000 example nodes, 4,000 references (first mention per section).
  Each pass is linear; a reference finds its section by binary search. The
  link pass reads at most 500k refs per prefix, with a 20 s deadline.
- **Measured (2026-09).** rust-lang/rfcs went from 7 nodes / 14 edges to
  21k / 21k. With all 2,301 PRs materialized as documents (a review
  location per path+line, linked to the section it discusses), it reached
  93k / 102k. Explore seeds `RFC N` queries with that RFC's best-matching
  sections (`explore/seed.rs`).

## Notable subsystems

- **Dependency graphs** (`src/deps/`, `codegraph deps list|status|record|build|gc|show|flow`):
  one read-only codegraph *shard* per dependency **version**, shared by every
  project pinning it, under `codegraph_home()/deps/<crates|npm|go|composer>/<name>-<version>/`
  (`codegraph.db` + `meta.json`; git sources key as `<ver>+git.<rev12>`, Go
  paths case-escaped `!x`, `/`→`+`). Other passes may drop per-package *files*
  beside the shard dirs (`deps/crates/<name>-<ver>.api`) — never delete or
  rewrite them; `gc` only removes directories holding a `meta.json`. Pipeline:
  `lockfile/` (Cargo.lock, package-lock v1–3, pnpm 5/6/9, bun.lock, yarn,
  go.mod[+go.sum], composer.lock) → `locate/` (`$CARGO_HOME` registry/git
  checkouts, project `vendor/`, `node_modules` only when the installed
  version matches, `$GOMODCACHE`, Composer's `vendor/<vendor>/<name>` —
  keyed by the version `vendor/composer/installed.json` says is installed,
  not the lock's: a checkout's `vendor/` often lags its lock (foundations2:
  74 of 195, laravel/framework among them), and PHP runs `vendor/`;
  `dev-x`/`9.x-dev` keyed by commit; never the network; not found = `unavailable`, not an error;
  path deps are recorded as `path` for the atlas, never built) → `scope.rs`
  (library sources only; file/source-byte budgets, then time and DB-size
  budgets enforced during extraction → `partial`, never a failure; generated
  bindings like windows-sys stop at ~64 MiB) → `shard/` (built through
  `CodeGraph::init_detached` + `index_file_list`: DB and lock live in the
  shard, the source tree is only read; built in a `.tmp-` sibling, VACUUMed to
  one rollback-journal file, renamed into place; one `flock` per shard;
  rebuilt lazily when `EXTRACTION_VERSION`/source fingerprint change or the
  schema leaves the readable range).
  `ShardHandle`/`deps::shard_for` open `mode=ro&immutable=1` and must never
  create a file. `deps/registry.db` (0600, WAL, `PRAGMA user_version`) keys
  projects by **canonical checkout root** (the atlas's key). The only trigger
  is the `index`/`init`/`sync` CLI commands: `deps::trigger::after_project_indexed`
  records the lockfiles (skipped when their fingerprint is unchanged; a
  project without lockfiles writes nothing) and, if shards are pending, spawns
  ONE detached `codegraph deps build --background` (global builder lock,
  budget `CODEGRAPH_DEPS_BUDGET_MS`, default 5 min; it drains every
  project's queue) — direct dependencies only unless `CODEGRAPH_DEPS_ALL=1`
  (code calls its direct deps' APIs; `deps build --all` builds the rest).
  A transitive Composer package counts as direct when the project's PHP
  `use` imports or `\A\B` names (from its index) fall under one of its
  autoload namespaces (`project::mark_imported_composer_packages`; PHP may
  use any installed class): foundations2 +14 packages (Filament
  forms/tables, symfony/*), +28 MiB, 11 s of builds, 1,530 of the 1,771
  refs only all-packages builds resolved.
  Never from MCP or the prompt hook.
  `CODEGRAPH_NO_BACKGROUND_SYNC=1` stops the spawn, `CODEGRAPH_DEPS=0`
  the whole hook. **The toolchain's library** (`deps/toolchain.rs`,
  `Ecosystem::Rust`, dir `deps/rust/std-<release>+<commit12>/`) — the ONE
  representation of std/core/alloc, used by the external pass, taint and
  the ecosystem beliefs alike: a project with a `Cargo.lock` also records
  its rustc's std/core/alloc (`rustc -vV`/`--print sysroot` in the project
  dir, so `rust-toolchain.toml` holds; 5 s deadline; needs `rust-src`),
  built like a shard from `library/{std,core,alloc}/src` (no tests/
  benches/stdarch; ~1k files, 33k nodes, 15 s) under `toolchain::
  shard_limits` whoever builds it (`deps build` or `toolchain::ensure`,
  the beliefs build's), gc'd like any shard. `toolchain::graphs` reads it
  as four graphs on one key (`rust/std-…`): `std`, `core`, `alloc` — each
  scoped to its own directory (`GraphLocation::Shard.crate_dir`), so
  `core::x` never answers with std's items — plus `alloc_crate` (= alloc;
  std's `pub use alloc_crate::…`). Without API indexes (below) `std` is
  also the *facade* of core/alloc (`facade_of`, `Scope::Facade` in
  `external/open.rs`): only after its own items and every re-export hop
  fail, a type or a type's member is looked up there; never a bare
  fn/const (`std::str::eq` is not `core::ptr::eq`). Edges into it are
  named `std::<qname>` for `resolves-to`; the target file's first segment
  names the crate (`toolchain::crate_of_file`). `CODEGRAPH_STD=0` turns it
  off; `CODEGRAPH_RUST_SRC` + `CODEGRAPH_RUST_VERSION` name one explicitly.
- **rustdoc API indexes** (`src/deps/rustdoc/`): rustdoc's JSON — the
  compiler's own account of paths, re-exports and impls — indexed per
  crate and stored with the shard (`api/<crate>.json`, `API_FORMAT`,
  0600, written into the `.tmp-` build dir so it publishes atomically;
  `meta.json` `api`: origin, crates, nodes renamed/added, or the `error`
  that stopped it — recorded so a failing crate is not retried). Only
  `format_version`s in `SUPPORTED_FORMAT_VERSIONS` (61) are read; any
  other fails closed (no index, today's shard). Sources: the toolchain's
  `rust-docs-json` component (`<sysroot>/share/doc/rust/json/` of the
  shard's toolchain, else of any other rustup toolchain — a
  `rustup-toolchain-install-master` build without the component takes a
  same-commit sibling's; used only when its `crate_version` names the
  shard's release+commit; `CODEGRAPH_RUSTDOC_JSON_DIR` overrides),
  pruned to items in the shard's crate dirs (plus every type/trait); a
  dependency's JSON from `cargo +nightly rustdoc --output-format json`
  only with `CODEGRAPH_DEPS_RUSTDOC=1` (CLI shard builds only: a probe
  package depending on the crate by path — the source is only read —
  `--offline`, process group killed at `CODEGRAPH_DEPS_RUSTDOC_MS`, 180 s,
  capped by the shard's time budget, one shared cargo target dir
  `deps/rustdoc-target/` that `gc` removes when no builder runs;
  `CODEGRAPH_RUSTDOC_TOOLCHAIN`, default `nightly`) or from
  `CODEGRAPH_DEPS_RUSTDOC_JSON_DIR/<lib>.json`. An index holds: public
  paths (module walk over `pub` items and `pub use`: own modules and globs
  flattened, other crates' items as `External`, other crates' globbed
  modules as `globs`), every item's path of definition (`defined`, how
  other indexes name it), types with their impls (inherent, trait, the
  blanket impls rustdoc found to apply; `for_args` for `impl Atomic<bool>`,
  `alias_args` for `type AtomicBool = Atomic<bool>`), impls of foreign
  types, blanket impls as written (with their bounds), traits' items.
  Macros and primitives' docs items are no paths (`Debug` the trait, not
  the derive; `std::str` the module). **Reconcile** (`reconcile.rs`, at
  build, before compaction): an item whose line holds its own declaration
  but has no node gets one (`Result::unwrap`, nightly `RefCell` — ~800 in
  the toolchain), a method the grammar hoisted to a bare fn (a mangled
  `impl` header) becomes `Owner::name` (~430); never at a macro
  invocation or `#[derive]`. rustdoc JSON drops the inherent impls `alloc`/
  `std` write for core types (`impl str`, `impl<T> [T]`, `impl io::Error`,
  `#[rustc_allow_incoherent_impl]`): resolution finds those in the shard
  (`api::incoherent`).
- **Dependency taint summaries** (`src/deps/summaries/`): per Rust crate
  shard, once per version, `taint-summaries.json` inside the shard dir
  (versioned `SUMMARY_VERSION` — bump when the lowering, engine or stored
  facts change — stamped with the shard's build, 0600, temp+rename, written
  under the shard lock; gc removes it with the shard). Per fn: what its
  return (and each returned field) carries, per-field writes, inputs
  reaching args of calls the shard leaves unresolved, `env::var` reaching
  outputs, each with its path; empty summaries are kept ("returns none of
  its inputs"). The solver's pure summaries over the shard's fns lowered
  from the read-only source, joined by the shard's call edges (+ `Self::m`/
  `Type::m` the index missed); a call to a body-less declaration is a
  library call, never opaque; test paths, macro args and >128 probes per
  fn are skipped. Built by the CLI only (`deps build`; `analyze rules` on
  first need within `CODEGRAPH_DEP_SUMMARIES_BUILD_MS`, 60 s), read by
  MCP; `CODEGRAPH_DEP_SUMMARIES=0` off. **Composition**
  (`summaries/compose.rs`, `Semantics::external_summary`): a project call
  the external pass resolved into a crate shard applies its summary
  instead of the library tables (tables stay for the rest); paths step
  through the dependency's own file:line (ids from `EXTERNAL_FUNC_BASE`,
  shown in evidence); ≤32 artifacts per run, none past the taint deadline.
  **std stays a library call**: its bodies move data through raw pointers
  and intrinsics the IR does not follow (`Box::new` → `write_via_move`),
  so no std summaries; a crate fn's empty return is trusted only when no
  `unsafe` is reachable from it (`StoredFunction.u`), else its result
  carries its inputs. **`codegraph deps flow <pkg> <fn> [--from
  env|<param>]`** (`summaries/flow.rs`): the path query across a
  project's dependency crates — a path call's first segment through the
  file's `use`s names the crate, whose shard opens on demand (≤32, 30 s)
  — where `env::var` reaches a fn's outputs, or which call args a param
  reaches. Tests: `tests/dep_summaries_test.rs` (fixture crate → shard →
  summaries → external edges → a rule through it),
  `tests/dep_flow_test.rs` (the reqwest proxy case in miniature).
- **Bug detectors** (`src/analyze/bugs/`, `codegraph analyze bugs|review`):
  leads, not proofs, over the index's resolved call edges (which carry
  line/col) plus tree-sitter re-parsed per file (`Project`: bulk SQL load,
  parse cache); only taint rules lower to the analysis IR. `deviance/`
  mines beliefs from the code itself (Engler):
  `arm-result-deviance` (an arm does project work but yields a constant
  while ≥2 sibling arms yield a call's result — caught the rms KeepBoth
  bug, silent on its fix), `result-discarded`, `missing-companion-call`;
  per-language tables in `deviance/rules.rs`; `arm-result-deviance` needs
  the arm to drop a call's result and never flags unit arms,
  `missing-companion-call` needs a named release pair (get/close,
  lock/unlock, begin/commit…) on the same object, and explicit discards
  (`let _ =`, `if let Err`, `Ok(_)`) count as handled, never reported
  alone. `lint/` holds syntactic shapes per `lint/rules.rs` (C/C++ tables
  too: `loop-no-progress`, `identical-branches`, `self-comparison`,
  `constant-condition`, `dead-store`, `comparison-discarded` (CWE-482),
  `assignment-in-condition` (CWE-481)), each rule's guards documented where
  measured false positives forced them; skip minified/bundled files.
  Confidence is the belief's strength (deviance) or the rule's measured
  precision (lint). `review` turns findings into packets (function source
  windowed ≤160 lines, evidence with context, callers, a per-rule checklist)
  for a person or model to decide. Test code is excluded unless `--tests`;
  `--base` narrows the report (beliefs are still learned project-wide).
  `analyze bugs|rules --json` lists every finding (a consumer filters it);
  the human form shows the 50 most confident; `--top` caps either.
- **Compiler detector** (`src/analyze/bugs/compiler/`, `analyze bugs|review
  --detector compiler`; opt-in, never in the default set — it builds;
  design + measurements: `docs/architecture/compiler-detector.md`):
  `cargo clippy --offline --message-format=json --workspace` (lib/bins
  only) through the diagnostics runner (`clippy_lints_or_poll`: detached,
  `--compiler-wait` ≤300 s default, a later call picks the run up), with
  the lint table `lints.rs` (`correctness`+`suspicious` minus doc/tooling
  hygiene, bug-relevant restriction/pedantic lints, rustc UB/`must_use`
  lints — every name checked by a test against the installed clippy, each
  with a reason and review questions). Result cache keyed by lockfile
  content + indexed files' size/mtime + args, stored after the run and
  never when a source changed mid-run. A finding sits at the outermost
  in-project macro call site, in an *indexed* file only, rule
  `clippy::x`/`rustc::x` (suppression ids may contain `::`). Confidence =
  measured class (High .8/Medium .55/Low .3/Rare .15) × text shapes
  (`shapes.rs`: lock and literal unwraps, `x += 1` dropped) × reach
  (`bugs/reach.rs`, below; input lints rise to ≤2.5× base). Measured: restriction lints were ~all guarded code on rms,
  codegraph-rs and 84 buildable RustSec pairs (184/612 units build
  offline), so a reached Rare lint (≤.375) stays below a correctness hit.
  **Ecosystem beliefs** (`deviance/ecosystem/`, `src/deps/beliefs/`,
  `codegraph deps beliefs build|show`): Engler at cargo-cache scale.
  `build` (CLI only, `--detach` = one detached builder; `--max-crates`,
  `--budget-ms`, per-crate resolution budget) takes one version per cached
  crate, builds its shard + its direct deps' shards from the cache (reqs →
  newest cached match, never the network) + the toolchain shard above
  (`toolchain::ensure` for the rustc of the working directory, into the
  shared `deps/rust/`; no registry row, so `gc` takes it as an orphan
  unless a project records it — the next build remakes it), runs a
  READ-ONLY external pass over a private copy (`resolve_read_only`:
  explicit `Reach`, writes nothing; bare prelude types map to alloc/core
  wherever the toolchain graphs are reachable), and walks the syntax (`observe.rs`: use class, receiver-root
  object, APIs before/after on it, escapes, constructed-in-view, guard
  alive at a later `.await`). Observations cache per crate
  (`deps/beliefs/obs/`, input fingerprint) → `beliefs.json` (keys
  `crate@compat::Qname`, compat = major or `0.minor`): result-used
  (status returns only), followed-by (methods only — `new`→`insert` is a
  habit) / preceded-by (constructors never count), named release pairs
  (`into_raw`/`from_raw`, `alloc`/`dealloc`; `into`/`from` only over
  `raw`, never `push`/`pop`), not-held-across-await; ≥5 agreeing crates,
  ≥10 sites, 90% sites + 85% crates, ≤20 sites/crate/API, lift ≥3.
  `analyze bugs|review` load it read-only (`--no-ecosystem` skips; their
  `std` calls resolve read-only into the toolchain shard the project
  records, else the one `beliefs.json`'s `toolchain` names — keys are
  `std@1`, so either answers; the index's own edges into it are skipped,
  never counted twice) and
  report `ecosystem-*`; ordering departures need the object abandoned
  (nothing after and its value dropped / nothing before but its
  constructor), and a raw-pointer acquire is released by any `from_raw*`
  (`Box::from_raw(alloc(l))`). Bump `OBSERVE_VERSION` when observation
  changes; the input fingerprint carries the toolchain's release+commit,
  so a new nightly re-observes. Builds before the unification kept
  separate std/core/alloc shards under `deps/beliefs/toolchain/`; `deps
  gc` removes those (shard dirs with a `meta.json`, their locks, build
  leftovers — nothing else, never while a beliefs build holds its lock).
  Whole cache 2026-09: 1,975 crates, 311k sites, 199 beliefs,
  ~7 min cold / ~90 s warm / <1 s re-mine; 8 real projects (51k library
  calls) 23 → 1 finding, rustsec-adjacent 49 → 0 (none were near a fix);
  the cache's own departures found tokio-cron-scheduler's check-then-
  `swap` races. `try!(f());` parses as ERROR + a parenthesized statement:
  `results::classify` reads it as a check. Thin where the cache is (it holds libraries, few apps; tokio
  `sync` sits in `cfg_*!` macros; `[const]`-bound `impl`s in nightly std
  lose their methods to the grammar, e.g. `Vec::push`).
- **Rules engine** (`src/analyze/rules/`, `codegraph analyze rules`,
  `analyze review --rules|--builtin`): model-writable YAML rules
  (weggli-ruleset format, `deny_unknown_fields`, `serde_yaml_ng`) whose
  matches are `Finding`s of `Detector::Rule` (ranked by severity or
  `confidence`, reviewed like the rest). A `check-pattern` is a weggli
  `pattern` (C/C++; `rules/weggli/` is weggli 0.2.5's compiler/matcher
  ported to our tree-sitter 0.26 grammars — Apache-2.0, see `NOTICE`; its
  query tests ported) or a tree-sitter `query` (any grammar; only text
  predicates, others rejected), plus `regex` constraints, `unique`/`limit`,
  `at`, and `where` predicates (`semantics.rs`): `resolves-to`/
  `not-resolves-to` (the call's resolved callee — `calls` edges matched by
  the call's start line/col, plus `external_edges` as `<pkg>::<qname>`),
  `edge-metadata` {key: regex} (an edge of the call whose metadata matches;
  a missing key reads as ``; an edge is named by its `referenceName`'s last
  name, so `User::find` finds its edge to class `User`),
  `enclosing-function` {`calls`, `calls-not` (resolved callees, or the
  callee as written when unresolved), `contains`/`contains-not` (a query
  matched anywhere in the innermost function, cached per function),
  `name-regex`, `is-test`},
  `inside`/`not-inside` (an ancestor matches a query), capture `regex`/
  `not-regex`, and `reached-from: [route|extractor|listener|message|
  public-api]` (`server` = the first four; evidence: the call path);
  `entry-not: RE` leaves out routes with a middleware it matches (route
  nodes' `decorators`; one more walk per regex).
  **Reach** (`src/analyze/bugs/reach.rs`, `Project::reach()`: computed once
  per project, shared with the compiler detector) — entries: index
  `route` nodes (any framework the index extracts), request-typed params
  (Rust extractors, Go `*http.Request`, Django/Next…; not rmcp MCP tools —
  their one client is the local agent), listeners (an unresolved
  `accept`/`incoming`, not on a request), message handlers (lapin
  `Delivery`, rdkafka, nats, rumqttc); public fns only when none exist;
  one BFS per kind over resolved non-test calls, ≤8 deep. Unresolved or
  unknown = NOT reached. `via-type: true` also counts a method whose
  type's other methods (same owner + file) are reached — a constructor
  whose object serves requests; `unreached-confidence: x` keeps unreached
  matches at confidence x (check patterns/sinks only) instead of
  dropping them. `ignore-patterns` drop check matches reported inside their
  span. Every rule must carry `examples: {bad, good}`; `--check` runs them
  with no index (calls resolve as written, or per the example's `resolves`
  map; code is reached only if it says `reached: true|<kinds>`) and
  explains each failure (which pattern matched where, which
  predicate or ignore-pattern rejected it); load errors name file, line,
  rule, pattern and the key meant. Language specifics live in `lang.rs`
  tables; per-match work is O(depth) (tree positions, a per-file line →
  function table, per-function facts cached). Built-ins
  (`rules/builtin/*.yaml`, `--builtin`, examples tested by
  `rules_builtin_examples_pass`): C/C++ memory/format/input rules, Java
  crypto/random/cookie/logic, Python/JS/PHP injection, Rust Send/Sync,
  uninit, panic-safety (`ptr::read` + caller code, `drop_in_place` before
  the length shrinks) and memory corruption (unchecked `alloc`, lifetime
  `transmute`, wrapping `w * h` length asserts, unchecked `get_unchecked`
  windows, `from_utf8_unchecked` on caller bytes, bytes of a generic `T`),
  and Rust network-server hardening (`rust-server.yaml`: timing-unsafe
  secret compares, redirect-following reqwest clients, `accept()?` and
  uncapped accept loops, subprocesses and peer reads with no deadline, a
  guarded `dns_resolver` that proxies bypass (no `.no_proxy()`);
  written from rms's audit, each caught its bug before the fix and not
  after; on 10 real projects, 2026-09: secret-compare's `expected` counts
  only in credential fns, only a zero-arg listener `accept()` counts, child
  pipes are no peer reads; python command injection needs a shell,
  py-path-from-input web input — 12% real / 89% real-or-harmless after;
  gated on `reached-from: server`, 10 checkouts: redirects 45 → 5 (with
  `via-type`; rms's feeds/Wallabag fixes kept), subprocess waits 127 →
  18 (+ code runners/converters anywhere at .45: jfc's `cargo test` of
  generated tests), network reads kept, clients at .25; the Python/JS
  command/SSRF rules had no findings there and already need request
  input or a shell, so they are not gated),
  and RFC-sourced soundness rules (`rust-rfc.yaml`). Each of those cites
  its RFC/Reference section; they cover `Pin::new_unchecked` on a `&mut
  self` field, unaligned reads through byte-pointer casts, and
  `Vec::from_raw_parts` with another element type. The file header lists
  the candidates that were measured and dropped. Any detector's finding is
  dropped by `codegraph: ignore
  <rule-id>[, …]` (and the reason) on its line or the line above
  (`bugs::suppressed_at`, via the line index). Rules are kept only if they discriminate on RustSec vuln/fixed pairs
  (fire near the fix, not in fixed/); a generic shape that also fires all
  over fixed code (any `copy_nonoverlapping`, unsafe `Deref`) is not a
  rule. Measured with `tools/bugbench/` (juliet-c 58.4% P / 21.4% R,
  OWASP 76.3% / 38.2%, rustsec-adjacent 12.8% of pairs, rudra 74.7% of
  reported spans, 2026-09); score a C rule on its own CWE too (`--cwe`),
  since Juliet's "good" twins of other CWEs leak and skip NULL checks on
  purpose.
  A rule may be `taint:` instead of
  `check-patterns` (`rules/taint/`): `sources`/`sanitizers` name a
  `value` capture, `sinks` an `argument`, `propagators` `from`/`to`,
  `guards` `value` + `check` (+ `safe: when-true|when-false`); a finding is
  a sink a source reaches — in one function or across calls and files —
  reported at the sink with every step (each in its file) as evidence.
  Taint rules run once per sweep over all their files together (not file
  by file; `only_files` narrows findings, not the program): the functions
  holding marks, the rest of their files, and everything they call are
  lowered once (`taint/program.rs`). Call targets: the index's edges
  (`Semantics::callee_functions`, line/col + last name), corrected for
  C/C++ by the caller's file then namespace (the index keys C++ functions
  without their namespace); with no edge or a bodyless target, syntax
  fallbacks that never pick among many — constructor, receiver allocation
  (`new X().m()`, `Base b = new X()`), interface implementations (≤4,
  `guessed`: confidence ×0.8), C function pointers, the caller's class,
  the file's one same-named function (prefer the caller's file among
  same-named classes). Fields/globals/supertypes come from syntax
  (`taint/facts.rs`), so `--check` examples resolve the same way; C/C++
  read macros of included local headers. Role matches are shared across
  rules with equal patterns (`Pattern::key`). Bounded per sweep: 4M lowered
  ops, 50M search steps, 32 MiB source kept, a deadline over matching,
  lowering and search (`BugsOptions::taint_budget`: 60 s, MCP `rules run`
  20 s); spent → partial results + a `skipped` note.
  `CODEGRAPH_TAINT_TRACE=1` prints the program and phase timings.
  `resolves-to` sees a call no graph resolves as `<unresolved>` (in
  `--check`: not in the `resolves` map), so `^(<unresolved>|std::.*
  Command::new)$` means the library fn, never a project fn of that name.
  Rust (`LangRules::index_resolves_calls`): with an index, an unresolved
  call is library code (no syntax fallback), a call resolving to a tuple
  struct/variant builds a value; without one (`--check`) `Type::m`/
  `Self::m`/`self.m` resolve to the impl's fn. `rust-taint.yaml`:
  axum/actix extractors (`Path(id)` etc.), `HeaderMap`/`HttpRequest`, a
  `String`/`Bytes` body after an extractor, socket reads; env/stdin only in
  `rust-command-from-environment` (0.4) and SQL. Sinks: Command::new/arg/
  args, std/tokio fs + `OpenOptions::open`, SQL text (never a statement's
  params, `params![..]`, or an HTTP builder's `.query`), reqwest/ureq/
  hyper URLs, axum `Html`/text/html bodies, allocation sizes decoded from
  bytes. Guards need no `if` (the engine follows `&&`/`!` from a branch):
  `chars().all`, `is_valid*`/`is_allowed*`, `validate(&x)?`-style `?`
  checks, `contains("..")`, `components()` checks, `starts_with` after
  `canonicalize`, host allowlists. Error mappers (`ok_or_else`,
  `map_err`, `context`…) carry their receiver only. Calls inside macro
  arguments are tokens, not calls: a sanitizer written inside `format!()`
  is not seen. rms (2026-09, hand-judged): 22 findings, 6 true flows (one
  SSRF by design, four unvalidated `doc_id` path joins behind a DB lookup,
  one env command by design), 16 FPs — DB lookups whose result carries
  the key, numeric fields in format!, whole-`self` receivers; identical
  with or without dependency summaries and the std graph.
  `*-taint.yaml` cover OWASP/Juliet injection classes (Java, C/C++,
  Python/JS/PHP) and Rust web input. Measured with `tools/bugbench/` (2026-09, phase 2 →
  before it): OWASP 89.2% P / 94.8% R (79.6/53.5; every injection
  category 100% R, no safe case flagged by a taint rule — the 195 FPs are
  `java-catch-generic-exception`); juliet-java 99.1/27.9 (98.6/18.1),
  juliet-c 67.4/28.3 (62.8/24.0) on the default sample; on the injection
  CWEs (60 testcases each) testcases caught java 48.5% → 93.1%, C 55.2% →
  91.4%. Left out: `System.getProperty` is not a Java source (OWASP uses it
  for config), Juliet 75 (values through object streams), C 3x (aliasing
  through pointers/unions in one function).
  `php-laravel.yaml` `laravel-unscoped-model-lookup` (IDOR, taint): a
  controller's scalar params / `$request->input|all|validated…` reach a
  `find|findOrFail|findOr|findMany|findSole` whose edge is `dispatch:
  eloquent` with `eloquentScope` model (relation/local-scope/record never),
  unless the chain narrows by a `*_id` column, the function authorizes
  (`authorize`/`can`/`Gate::`/ownership `abort_if`/owner compare) or every
  reaching route has `can:` middleware; Eloquent reads sanitize (a loaded
  record's foreign keys are not input). 2026-10, hand-judged: foundations2
  14 findings, 11 real (impersonate any user, unscoped Orion models,
  policies, form downloads), 3 shared reference data; monica 1 (re-checked
  in the service) — 131 before `can:` middleware counted.
  **The authoring loop** (skill: `.claude/skills/rule-author/SKILL.md`):
  a project's **saved rules** (`.codegraph/rules/*.yaml`, `saved.rs`) run on
  every `analyze rules` sweep (and `--check` with no rules named) unless
  `--no-saved`; a rule passed explicitly shadows the saved one of its id
  (`RuleSet::add_shadowed`). **`variant`** (`variant.rs`) turns a bug's
  `file:line` into rule material: the enclosing function, the statement's
  compact s-expression (field names, leaf text as `;` comments, depth/width
  trimmed), its calls and what `IndexSemantics` resolves them to, detector
  findings there, and a skeleton rule that must pass `check` (a query for
  the first resolved call, `resolves-to` its qualified name, `inside` the
  statement kind, the statement wrapped per language — `lang.rs`
  `example_wrapper` — as its `bad` example with a `resolves` map).
  **`--score <corpus>`** (`score/`) ports `tools/bugbench` — unit
  enumeration and sampling (CPython's MT19937 `random.sample`, bit for bit:
  same seed, same units), staging, indexing with bugbench's isolation env,
  labeled and differential scoring — so the metrics equal `score.py`'s on
  the same input (pinned by `score/tests.rs`, re-run live against the
  Python when `python3` exists). Per rule it adds a verdict: `keep` needs
  ≥5 scored findings, precision ≥ base rate + 10 pts, and a one-sided 95%
  Wilson lower bound above the base rate (pairs' base rate = share of the
  functions a fix changed — any `vuln/` row — that lie in its fix region;
  score.py has none). Staged units are
  kept under `--work` with a stamp (sources' size/mtime + extractor/schema
  version) and reused while fresh; findings are cached per unit under the
  rules' hash (+ binary), which is what makes a deadline-cut run resume
  (`nextCursor`). A deadline never throws an index away (CLI: the running
  ones finish; MCP: they finish on a watcher thread), and every call scores
  at least one unit. MCP: `codegraph_rules` actions `check|run|variant|save|
  score`.
- **Fuzzing as confirmation** (`src/analyze/fuzz/`, `codegraph analyze
  fuzz-targets|fuzz-harness|fuzz-run`): the graph picks fuzz targets and
  writes cargo-fuzz harnesses so a crash proves a finding. Language-neutral
  core (`model.rs` input shapes + score, `graph.rs` call reach/SCC recursion,
  `sites.rs` one tree-sitter walk per file with a per-language `SiteRules`
  table: unsafe/index/panic/overflow/loop sites, generic bounds, `impl Trait
  for`, exact visibility); an ecosystem module supplies exposure, type →
  input classification, existing targets, harness and runner — only `rust/`
  today (`api.rs`: public paths via `pub mod` chains and `pub use`
  re-exports/globs, reading a decl line to tell `pub` from `pub(crate)`,
  which the index conflates). Everything else comes from the index (bugs'
  `Project` bulk load). Score = input weight (bytes/reader/text ≫ Arbitrary
  scalars; any unbuildable param → ~0) × receiver (constructor found?) ×
  (1 + parser name + ln risk reached (0.6/hop, 4 hops) + fan-in + recursion
  + bug findings); targets an existing `fuzz/fuzz_targets/*.rs` calls are
  dropped (read as text too — the fuzz crate calls by crate path), reached
  ones ×0.4; a function returning a project iterator gets an edge to its
  `next` (and the harness drains it). `--finding`/`--function` rank only
  targets reaching it (×0.75/hop). Harness text is a pure function of the
  callable (golden tests): one buffer when a single bytes/&str/reader
  param, else a derived `arbitrary::Arbitrary` input struct; size-like ints
  taken `% 1024`; `u8` for type params with only `Copy`-like bounds; a
  generic owner through a public concrete alias; receivers via `new`/
  `from_*`/`Default`; `Default` project params; the rest `todo!()` + TODO.
  An existing target file with other content is kept unless `--force`.
  `fuzz-run` builds with `--debug-assertions` (overflow checks), bounds
  build and run by wall clock (process group killed), writes logs to
  `fuzz/logs/` (never `artifacts/`: cargo-fuzz reports every file there as
  a failing input), and maps the panic site / first project ASan frame to
  the indexed function; it refuses a harness still holding `todo!()` (its
  own panic would read as a crash). Tests never run cargo-fuzz.
- **Miri as the UB oracle** (`src/analyze/miri/`, `codegraph analyze miri
  [--finding F:L… | --function Q… | --all-unsafe] [--dry-run] [--log F]`):
  runs the real Miri — `rustc_private`, pinned to one nightly, so never a
  library dependency — as a bounded subprocess, CLI only (never MCP/hook).
  Built on fuzz's pieces (`Analysis`, `CallGraph`, `RustCallable` +
  `push_call`, `run_bounded_capped`). `select.rs`: `#[test]`s read from the
  syntax (attributes the index drops), matched to indexed fns, libtest path
  for `--exact`; tests reaching an aimed fn (reverse call reach ≤10) nearest
  first, each aimed fn covered before the rest, `--max-tests`. No test →
  `harness.rs`: the fn or the nearest public fn reaching it (not unsafe or
  async fns — their contract is the caller's) on fixed inputs, one `#[test]`
  per input (bytes: empty, 0x00, 0xff, 32 bytes one past an 8-aligned
  address, a pattern; text likewise; scalar/collection edge values), in
  `.codegraph/miri/harness/<package>/` with the project's `Cargo.lock`.
  `run.rs`: `cargo +nightly miri test --offline`, each binary `--no-run`
  built once, each test alone (UB aborts the interpreted binary), both
  killed at wall-clock deadlines, logs capped in `.codegraph/miri/logs/`;
  MIRIFLAGS strict provenance by default, `--borrows stacked|tree|none`,
  isolation unless `--disable-isolation`. cargo-miri compiles the crate
  under test only when the runner starts, so a compile error at run time
  is `build-failed`, not a verdict. `diagnostic.rs`: header prefix →
  category, message/help → `UbKind` (rule `miri::<kind>`), primary span,
  backtrace, labelled history (allocated/freed/retagged); `LL:CC` places
  (Miri's UI tests) read as line 0. UB/leaks → `Finding`s
  (`Detector::Miri`, confidence 1.0, project frames as evidence);
  unsupported (FFI, inline asm, isolated syscalls), build failures and
  timeouts are inconclusive and unreached fns `uncovered` — never clean.
  Static findings (detectors + built-in rules) in a fn Miri proved UB in are
  `confirmed`; the findings are saved to `.codegraph/miri/report.json`, and
  `analyze review` ranks them first and lists them in every packet of that
  function (`confirmedBy`; `--detector miri`). Exit 4 when UB is proven.
  Samples in `miri/samples/` (real output + Miri UI stderr); the CLI test
  runs Miri only when `cargo +nightly miri` exists. Measured (2026-09,
  offline): on Miri's 550 `tests/fail` programs the Rust rules fire in 41
  and within 3 lines of the UB in 11 (they target library-API misuse, not
  the UB shapes); RustSec memory-corruption/unsound pairs: 248, 112 not
  buildable offline, Miri ran tests on both sides of 20, UB on vuln in 6,
  2 confirmed by differential (UB on vuln, same test clean on fixed —
  elf_rs by a generated harness, stackvector by its tests); Rudra PoCs: 145,
  59 built, 10 UB (rules fire at Rudra's location in 7 of those).
- **CodeQL adapter** (`src/analyze/codeql/`, `codegraph analyze codeql
  [--language L] [--suite S] [--wait S] [--rules P|--builtin]`, `analyze
  bugs|review --detector codeql [--codeql-wait S]`): codegraph *uses*
  CodeQL, never reimplements it. **License: the CodeQL CLI is GitHub's
  (GitHub CodeQL Terms and Conditions) — only on open-source code, for
  academic research, or to test/demonstrate it; never run it on the user's
  private repos (`~/RustProjects/tools/*` etc.).** Opt-in, CLI only (never
  MCP/hook); the help and every status carry the license note.
  `locate.rs`: `CODEGRAPH_CODEQL` (launcher or bundle dir) → PATH →
  `~/.cache/codegraph-tools/codeql/codeql/codeql` (`CODEGRAPH_TOOLS_DIR`);
  never downloads (missing = `unavailable` + install hint, exit 0).
  `languages.rs`: CodeQL languages of the indexed files; build mode read
  from the bundle's `<lang>/codeql-extractor.yml` — `none` wherever listed
  (Java, C#, C/C++, JS/TS, Python, Ruby, Rust), else `autobuild` (Go,
  Swift); Java `none` may fetch dependency jars itself (CodeQL's
  behaviour). Default suite `<lang>-security-and-quality`; `--suite` takes
  a bare suite name, pack, `pack:path` or .ql/.qls. `run.rs`: one generated
  `sh` script (`.codegraph/codeql/run/run.sh`, own process group, a
  watchdog kills the group at `CODEGRAPH_CODEQL_BUDGET_MS`, 60 min;
  `CODEGRAPH_CODEQL_THREADS`/`_RAM`) creates only stale databases and
  analyses only stale SARIF — keys: CodeQL version + language + build mode
  + that language's indexed files (size/mtime) + build manifests; SARIF
  key adds the suites; outputs go to `.tmp` and are renamed with their key;
  `paths-ignore: .codegraph` (the DBs live there). A later call picks up a
  running run; a failed run for the same plan is reported, not retried,
  within 60 s; sources changed mid-run → `stale`. `findings.rs`: rule
  `codeql::<query id>`, confidence = precision (very-high .9/high .8/
  medium .6/low .4) × severity (`security-severity` ≥9 1.0, ≥7 .95, ≥4 .9;
  else `problem.severity`); the enclosing indexed function; results
  outside indexed files are counted, not findings; code-flow hops
  (`source/step/sink i/n`) and related places *inside the project* as
  evidence; a security result a server entry reaches rises halfway to .97
  (×.85/hop) with the path — unreached ones are NOT discounted (CodeQL
  models its own sources). Suppressions and test filtering apply.
  `merge_corroborated`: a CodeQL result and another detector's finding in
  the same file+function (±3 lines without one) sharing a CWE (rule tags)
  become one finding, `1−(1−a)(1−b)` ≤.99, the other as evidence (`analyze
  review` and `analyze codeql --builtin`). Reach counts Java servlet
  `HttpServletRequest` params as request entries. Samples:
  `codeql/samples/` (real CodeQL 2.27.1 SARIF on OWASP). Measured on OWASP
  Benchmark v1.2 (2026-09, bundle 2.27.1, `tools/bugbench/combine.py`):
  CodeQL alone 57.9% P / 100% R (finding scoring; 9,850 findings, quality
  queries included), CWE-matched per test case TPR 100% / FPR 40.1%
  (score 59.9); codegraph rules 89.1/94.8, CWE-matched 94.8/0.0 (94.8);
  union 62.7/100 (CWE: 100/40.1); intersection (the high-confidence tier)
  100% P / 94.8% R, 0 FPs. CodeQL is strongest on crypto/hash
  (76.7/69.2 vs 74.6/69.0) and loses on sqli (10.8: OWASP's dead-branch
  and collection tricks). Cold run 95 s (Java db 59 s + analyze 19 s,
  JS 5+11 s; 24 cores), cached rerun ~1 s; disk: Java db 307 MiB, JS 81 MiB,
  SARIF 26 MiB. Juliet Java (default 22-CWE sample): CodeQL 41.6/86.9,
  rules 99.1/27.9, union 45.6/88.4, intersection 100/14.4; CWE-matched
  per function, union lifts rules' TPR 27.7% → 35.5% at 2.9% FPR.
- **SARIF out** (`src/analyze/sarif/write.rs`, `analyze bugs|rules|codeql
  --sarif FILE|-`): SARIF 2.1.0 for GitHub code scanning — a descriptor per
  rule (YAML rules: description + tags; CodeQL: its metadata; else a
  fallback), CWE tags as `external/cwe/cwe-NNN`, level/rank from
  confidence, the function as a logical location, evidence as a code flow,
  `codegraphFingerprint/v1` = rule+file+function+line text (survives moved
  lines). `sarif/read.rs` is the tolerant reader both sides use. Tests:
  `tests/sarif_export_test.rs` (golden, validated against the checked-in
  OASIS schema by a draft-04 subset validator; `CODEGRAPH_UPDATE_GOLDEN=1`).
- **Concurrency lint** (`analysis/src/concurrency.rs`, per-language rules in
  `concurrency_rules.rs`): flags lossy best-effort sends. Library-only since
  the vuln engine (its sole CLI surface) was deleted.
- **Tool-history flywheel** (`src/history/`): a separate, global, redacted
  SQLite DB of agent tool usage (`~/.codegraph/history.db`, created 0600;
  `codegraph history ingest|show`) — never the per-project graph schema.
  Source adapters (`history/sources/`: JFC logs, Claude Code transcripts,
  opencode's DB opened `mode=ro` via its session/time index; prime-agent not
  yet) emit one `RawToolCall`
  per *native call id*; `ToolEvent::from_raw` is the only way to build a row
  and redacts every string (`history/redact.rs`) before deriving anything
  from it. Rows are keyed on a hash of the native id (`call_key` UNIQUE +
  `INSERT OR IGNORE`), so re-ingesting is a no-op; the schema is versioned by
  `PRAGMA user_version` (`history/schema.rs`). `show` opens read-only and
  must never create state. On top of the call log sits a **cross-session
  memory** (schema v3: repos → sessions → episodes → file touches, identifier
  lookups, build/test/commit outcomes, co-edits): it stores only repo-relative
  paths, masked command templates, error codes and index-known identifiers
  (others as hashes) — never prompts, outputs or file contents. It is read by
  `codegraph history recall`, the opt-in `codegraph_recall` tool (≤2 KB,
  250 ms interrupt) and a ≤1 KB digest the prompt hook adds on a session's
  first prompt. Ingest is always a detached, budgeted `codegraph history
  ingest --incremental` (single-writer lock); the hook and MCP only ever read.
  `CODEGRAPH_HISTORY=0` turns the digest and background ingest off. Every
  read path (`read_digest`, `last_ingest_ms`, `HistoryDb::open_read_only`,
  recall, `IndexProbe` into a project's index) opens through `atlas::ro`, so
  it never creates a `-wal`/`-shm` file.
- **History × atlas join** (`src/history/atlas_join/`, federation phase 4):
  the memory read per atlas project and across its links, read-only and
  bounded (`history::deadline` interrupts; indexed, `LIMIT`ed queries in
  `memory/queries.rs`). `HistoryScope` reconciles the keys: history folds a
  worktree into its main checkout, the atlas has one row per checkout, so a
  project reads every history repo recorded at its `repo_root`, its
  `checkout_root`, or another registered checkout of the same repo (one
  history repo → every atlas checkout of it), narrowed to a path prefix
  when the project is nested in its checkout. Surfaces: `projects list`
  (`lastActivityMs`, `sessions30d`; `--sort activity`, `--limit`),
  `projects show` ("Recent agent activity" + one line per linked project),
  `history recall --project <name|path> --related`, and MCP recall
  `related` (groups labelled by project; a path means *this* project's
  path, so a dependent answers with its sessions that touched it; related
  rows are trimmed before the project's own to keep ≤2 KB). Linked = code
  links either way (`cargo_path_dep`, workspace members, npm file/workspace,
  `go_replace`) plus `same_remote`; never `nested_workspace`, never a
  checkout of the same repo. The prompt digest gains at most ONE line
  (code links only; ≤320 B; the block stays ≤1 KB by dropping its hot-files
  line) naming linked projects with open failures or shared-code edits in
  the last 7 days — no history read at all without code links, ~1 ms with
  them on the real stores.

## Compiler layer (rust-analyzer SCIP)

`src/compiler/`: rust-analyzer's answers laid over the Rust graph. Opt-in
and CLI-only — `codegraph compiler-sync [--force|--cached|--background]`
or `codegraph index --compiler` turn it on (`project_metadata.
compiler_layer`); never MCP, the watcher or the prompt hook.

- **Run** (`run.rs`): `rust-analyzer scip` (`CODEGRAPH_RUST_ANALYZER`, else
  PATH) outside the index lock, process group killed at
  `CODEGRAPH_COMPILER_BUDGET_MS` (10 min). Output in `.codegraph/compiler/`
  (`index.scip`, `state.json`, log), replaced only by a successful run;
  cached per fingerprint (Rust sources + manifests + tool version + the
  optional `.codegraph/compiler/rust-analyzer.json` passed as
  `--config-path`, e.g. `{"cargo": {"features": "all"}}`).
  `state.json` keeps each file's hash at run time: a document applies only
  while its file is unchanged, so edits degrade per file. Missing tool,
  failure or timeout = today's graph plus a CLI notice. Hand-rolled
  protobuf reader (`scip.rs`), no new dependency.
- **Apply** (`apply.rs`, `map.rs`; budget `CODEGRAPH_COMPILER_APPLY_BUDGET_MS`,
  one transaction): definitions map to nodes by file + name + innermost
  range; each tree-sitter edge / unresolved ref / external edge is matched
  to its occurrence: the first one named as its last segment at/after the
  claim's position on its line — a `recv.m()` claim instead the first
  *called* `.m` within 24 lines, past the receiver's own `.m(` calls.
  Same node → `provenance = 'scip'`, `metadata.compiler = confirmed`;
  other node → **corrected** (compiler wins, `treeSitterTarget` kept);
  std / dependency / derive-generated / local → **refuted**: the edge goes
  back to `unresolved_refs` (or becomes an external edge when the shard
  holds the item). `imports` edges and heuristic edges are not judged; a
  fn-local item (RA: `local N`) inside the source's span counts as
  confirmed. Unclaimed occurrences become `compilerOnly` edges (calls,
  instantiates, type/variant references, `impl … for` → `implements`;
  never fields, modules, `use` items, comments, path qualifiers) — dropped,
  never restored, on re-extraction (`reconcile.rs`, `restore_external_edges`).
  Dependency symbols (`<pkg> <ver> mod/path/impl#[T]m().`) map to the
  shard of exactly that version by name + owner + module-path file
  (`deps.rs`). `impl` members give trait-method → impl dispatch edges
  (`interface-impl`, `compilerVerified`; wrong heuristic ones removed only
  when RA says what the impl implements). Items a macro invocation
  generates get nodes (`compiler_symbols.generated = 1`, `contains` from
  the invoking scope). Symbols are per crate: several definitions pick
  the same file, then the same directory; a file mounted in two crates is
  matched by the path below its modules; workspace packages are keyed by
  name + version (a `[patch]` stand-in may share a dependency's name).
- **Keeping it fresh**: `index` that re-extracted files re-applies the
  cached index; `index`/`sync` start a detached `compiler-sync` when the
  sources moved on (a `sync` never applies inline — its changed files are
  exactly the stale ones). `CODEGRAPH_COMPILER=0` turns the layer off.
- **Measured** (2026-09, `--dump` JSONL + old/new DB diff; every lost edge
  is a corrected/refuted verdict, ~130 hand-checked, non-Rust edges
  byte-identical): tree-sitter edges the compiler agrees with — codegraph-rs
  93.9%, rms 90.9%, serde_json 89.6%, reqwest 84.8%, tokio (all features,
  `.codegraph/compiler/rust-analyzer.json`) 79.4%. After the module-tree
  scoping above (same method, serde_json 1.0.151, reqwest 0.13.5, tokio
  1.53.1): codegraph-rs 93.7% -> 99.9%, rms 93.0% -> 99.8%, serde_json 83.1%
  -> 96.6%, reqwest 81.7% -> 94.0%, tokio 78.7% -> 92.2%; 4 confirmed edges
  of ~84k became nothing or another guess (overloads, a recursion through
  `downcast_ref`, an extension trait on `http::response::Builder`). After
  in-scope module roots, trait dispatch and `cfg` alternatives (same
  method, a fresh rust-analyzer run: master's baseline codegraph-rs 99.88%,
  rms 99.77%, reqwest 93.83%, tokio 90.91%): codegraph-rs 99.89%, rms
  99.77%, reqwest 93.85%, tokio 96.12% (refuted 707 -> 173, corrected 376
  -> 273), no confirmed edge lost. `trait-dispatch` edges: 1,181 / 24 / 16
  / 90 (cg / rms / reqwest / tokio), every judged one confirmed; tokio's 44
  replaced a wrong implementation, cg's are its `Box<dyn …>` calls
  relabelled. Left: `#[path]` test modules (`tests/x/fixture.rs` is not a
  module of `tests/x.rs` in the layout); receivers typed through pin
  projections or structs declared inside macro calls (tokio's `try_io`/
  `async_io`); dependency methods on dropped receivers (`tokio_test`
  `Spawn::enter`, `bytes::BufMut`); an inherent method of a foreign type
  beside a project trait impl of the same name (reqwest `Url::as_str`); in
  `cfg(loom)` files the module tree still reads the default build.

## Cross-graph resolution (federation phase 2)

`src/resolution/external/` (contract: `docs/architecture/federated-graph.md`).
After in-project resolution, what is still unresolved resolves into the
project's dependency shards (`deps/registry.db` versions with a readable
shard) and the projects the atlas links it to by `cargo_path_dep` (that
project's own index), as `external_edges` rows (schema v10: target graph
kind + key `crates/<name>-<ver>` or the linked canonical root, target node
id/name/qualified name/kind/file/line, and the reference as written so it can
be restored). In-project `edges` and in-project results are untouched: the
external pass only reads `unresolved_refs`, and the in-project contexts'
`ResolutionContext::foreign_types()` is `None`.

- **Rust** (`external/rust/`): paths and `use`d names go to the crate
  their first segment names (`crate::…` from its lib root via
  `match_rust_path`, then another crate's `pub use` ≤2 hops — at the root
  or through a module's own `pub use self::…` chain (≤4 in-crate hops:
  `std::ffi::CString` → `alloc`) — then the unique item of that shape);
  a method on a re-exported type is looked up in its defining crate, and
  `lookup_method` returns the graph it was found in; `recv.m()`/dropped receivers go to `Type::m` of the
  crate whose type inference found, typing chains through dependency return
  types (`resolution/foreign.rs` → `external/declarations.rs`). External
  types carry their in-crate path (`Home::External { krate, path }`) so
  `regex::Regex` and `regex::bytes::Regex` stay apart; method lookup follows
  type aliases, `Deref::Target` (only when the type has no such method) and
  prefers the one inherent method over trait impls, as rustc does. Exactly
  one target or nothing: overloads (`impl From<X> for T` ×n, all `T::from`),
  private inherent items, and unknown/generic types resolve to nothing; only
  `cfg` twins count as one item. Private methods are admitted only inside a
  `trait`/`impl … for` (the index records trait-impl methods without `pub`).
  All of that is the fallback: **a graph with a rustdoc API index answers
  from it alone** (`external/rust/api.rs`; `EXTERNAL_RESOLUTION_VERSION` 3).
  Paths walk its public paths (+ `defined`), `External` re-exports and
  `globs` hop across crates' indexes (≤8; a glob needs exactly one crate
  to answer), a trailing member is a variant, the one inherent item, else
  the one trait item. `recv.m()` is rustc's probe: per auto-deref step
  (`Deref` impls' `Target`), inherent methods with `self` first (impls in
  every toolchain crate, `for_args`-filtered, plus `incoherent` ones), then
  trait methods — the impl's own or the trait's provided one; blanket impls
  of toolchain crates above the type's own when it has every bound — only
  of traits in scope (`scope.rs` `TraitScope`: std's `prelude::rust_2021`/
  `2024` traits, `use`d ones — `use Trait as _`, which the use leaves drop,
  read from the file's text — fn-local ones in the same fn; an
  inline-module use or a glob of an indexed module is "maybe", any
  project/unknown glob makes every non-prelude trait "maybe"); a "maybe",
  an unchecked blanket bound, or a
  trait no index describes that may define `m` (the project's, or an
  imported crate's without an index) answers nothing. A `dyn Trait`
  receiver gets the trait's own method. Items become nodes by file + name
  + kind spanning the rustdoc line (`reconcile::matching_node`); an item
  without a node answers nothing, and a path the index lacks is not
  guessed. Also only with `std`'s index: a bare prelude name (`Ok`, `Some`,
  `Vec`, `drop`, `Clone` in `impl Clone for`) when nothing in the file can
  shadow it (no `use` binds it, no glob could bring it, no item of the file
  has it; `#[derive(..)]` lines skipped — the derive macro, not the trait),
  a string/char literal receiver typed `str`/`char` (`"a".to_owned()`,
  metadata `receiver` or the line's text), and a bare type name recorded
  from `fmt::Result` re-read as the path written. The receiver inference's
  stand-ins are not types: `std::collections::hash_map::Entry` (any map's
  `entry`) resolves nothing, `std::slice::Iter` (any container's `iter`)
  only a trait's own method (`Iterator::map`). For chain typing
  (`Declarations::method_return`) a toolchain method's generic return
  (`Option<&mut T>`, `Enumerate<Self>`, a bare `T`) is left to inference's
  own wrapper table (`ADAPTED`/`ADAPTED_METHODS`, mirroring `adaptors.rs`;
  maps'/sets' iterators keep their real types), and a chain head
  `Type::assoc(..)` answers with the associated fn. `Type::f(..)` paths
  never take a blanket impl (an impl of a foreign trait for a foreign
  type — alloc's `From<Arc<W>> for Waker` — is in no crate's JSON).
  `CODEGRAPH_API_TRACE=1` prints every reference, receiver, lookup and
  declared return (per thread). Measured (2026-09, nightly
  `1.100.0-nightly+1303417c416e` with `rust-docs-json`, all shards built,
  vs the heuristics): std/core/alloc external edges 27,455 → 72,988 over
  codegraph-rs, rms, serde_json, reqwest, tokio (codegraph-rs 20,907 →
  55,447); SCIP's unresolved std references 94,044 → 52,979 (codegraph-rs
  73,180 → 39,767); SCIP agreement on the std edges it judges 99.56% →
  99.83% (65,483 / 109 — the rest are `#[derive(X)]` modelled as
  `implements X` where SCIP names the derive macro, UFCS `Trait::m(x)`,
  and wrong receiver types from inference); ~20 previously right edges
  lost (map `entry` stand-ins, `Result<&T>`/`Result<&mut T>` `cloned`);
  dependency JSON (`CODEGRAPH_DEPS_RUSTDOC=1`) fixed serde's `pub use
  serde_core::*` re-exports (serde_json: 34 SCIP corrections → 1). The
  50-crate beliefs sample: std sites 1,503 → 3,459, beliefs 3 → 8.
  Pass time on codegraph-rs ~1.3 s (API indexes ~11 MB, loaded once per
  process).
- **PHP into Composer shards** (`external/php/`; PHP references are examined
  once a Composer shard is reachable): a class the project does not define
  (`php_classes::resolve_class_name` → `External(fqn)`) is looked up in the
  package whose `composer.json` `psr-4`/`psr-0` prefix holds it (classmap
  packages for any class), its methods PHP's way across packages (lineage,
  vendor traits, `external_parent`, ≤8 hops). Resolved: vendor `Class::m()`
  (`qualified-name`, 0.9); what a project class inherits from a vendor
  ancestor/trait — `$this->m()` (the call site's text starts `$this->`;
  a bare name is recorded for both), `Job::dispatch()`, `parent::m()`
  (`inherited`, 0.9); calls a vendor class forwards by
  `__callStatic`/`__call` to the classes its docblocks name, `@see`
  (static only) then `@mixin`, a class's method before an interface's,
  `Testing` namespaces (fakes) last (`forwarded`, 0.75 — Laravel facades
  and managers from vendor code, no facade table: `Auth::login` →
  `SessionGuard::login`, `DB::table` → `Connection::table`); `phpFunction`
  calls by `php_functions::candidate_names` to the one function of that
  qualified name in a package's `autoload.files` (`function`, 0.9:
  `collect`, `Safe\preg_match` only where `use function` imports it);
  `extends`/`implements`/`new` of vendor classes (0.95). Measured (2026-10):
  unresolved PHP refs foundations2 37,196 → 28,062 with composer.json's
  direct deps' shards (39, 212 MiB, 3 min build) → 26,532 with imported
  transitive ones (53) → 26,291 with all (+154, 127 MiB, 2.3 min), monica 21,760 → 12,909
  (49, 122 MiB, 2 min) → 12,423 (+156, 141 MiB); pass ~3 s; 100 sampled
  edges all right; in-project edges unchanged.
- **When**: CLI `init|index|sync` after registration (full mode), the file
  watcher (incremental: only that sync's leftovers), and the detached `sync`
  that `deps build` queues for projects using a shard it built
  (`deps::trigger::queue_reresolution`, ≤8). Never MCP requests or the hook.
  Graph fingerprints in `project_metadata.external_resolution` decide when a
  full pass restores stale edges and re-examines everything; a pass its
  budget cut short resumes from `external_resolution_resume`.
- **Bounds**: 60 s full / 5 s incremental (`CODEGRAPH_EXTERNAL_BUDGET_MS`),
  ≤32 open graphs per worker (`CODEGRAPH_EXTERNAL_MAX_OPEN`), ≤8 workers over
  the project snapshot, lookups memoized per pass, read-only opens that create
  nothing (tests pin it). `CODEGRAPH_EXTERNAL=0` turns it off,
  `CODEGRAPH_EXTERNAL_TRACE=1` prints phase timings. Contexts that hold the
  graph in memory must answer `get_nodes_by_name_and_kind` without copying
  every same-named node (`fmt` names thousands of methods; this was 2/3 of
  the pass before), and a wrapping context must delegate it.
- **Surfaces**: the graph tools follow these edges (phase 3, below).

## Cross-graph queries (federation phase 3)

`src/federation/` (contract + measurements: `docs/architecture/federated-graph.md`)
is the read side of phase 2, shared by the MCP tools and the CLI; it never
resolves. One `GraphSet` per call opens other graphs read-only and creating
nothing (shards `ShardHandle::open_dir`, a dependency key must be
`<ecosystem>/<one dir>`; project indexes through `atlas::ro` in the readable
schema range), ≤16 at a time (LRU), failures not retried, under one
`Deadline` (`CODEGRAPH_FEDERATION_DEADLINE_MS`, 2.5 s; a watchdog interrupts
watched connections, steps check `expired()` first).

- **Follow** (`follow`): target by `target_node_id`, else qualified name +
  kind + file (nearest line), else the unique qualified name + kind; a
  missing/unreadable graph or spent budget is `Target::Unavailable`, shown
  as "target not available (…)" with the recorded place — never an error.
- **Reverse** (`callers_across`/`impact_across`): users = registry
  `users_of` (dependency version) or atlas `links_to` by `cargo_path_dep`
  (project); each user's index is read-only and asked for
  `get_external_edges_into_targets` (id, or qname+kind+file for pre-rebuild
  edges). ≤16 users (`CODEGRAPH_FEDERATION_MAX_PROJECTS`), ≤400/1,000 edges
  each, per-project caps; users that can't answer are *skipped with a
  reason* (no index, schema < 10, external pass never ran, unreadable, out of
  time, cap). Lists put code before tests (`users::is_test`).
- **Foreign symbols** (`resolve_symbol`): `serde_json::from_str` (first
  segment = a crate the project reaches) via phase 2's `lookup_path`, or a
  bare name + `graph` hint (crate, `name@version`, linked project name) —
  only when the project has no such symbol. Tools take `graph` for this.
- **Tools**: callees "In other graphs"; callers/impact sections for the
  projects using the code; node `external` rows and, for a foreign match,
  `graph` + ABSOLUTE `file` (so the session ledger records the dependency's
  lines under their own path — never as a same-named project file) + a
  short window from the dependency's source dir / linked checkout + this
  project's call sites as `callers`; explore `external` (≤8 rows, reserved
  from source, shed before related rows); search `projects: "linked" |
  "all" | [names]` (read-only fan-out, never `get_code_graph`, which opens
  and caches session projects); opt-in `codegraph_projects`. CLI
  `callers/callees/impact` print the same sections (shared renderers in
  `federation::render`) and `--json` `otherProjects`/`skippedProjects`.
- `CODEGRAPH_FEDERATION=0` stops tools following edges (CLI lists them as
  recorded); tests inject `ToolHandler::set_federation_options` instead of
  env. Fixture: `tests/federation/fixture.rs`; tests:
  `tests/federation_query_test.rs`.

## Atlas (federated project graph, phase 1)

`src/atlas/` keeps `codegraph_home()/atlas.db` (0600, WAL, `PRAGMA
user_version` migrations in `atlas/schema.rs`): a small global graph *about*
the per-checkout indexes, which stay the write-local shards (one global
writer would serialize every watcher and migration). `deps/` (shared
dependency graphs + `deps/registry.db`) is a separate module; the join key
between them is the project's canonical root (`atlas::canonical_root`).

- **Rows.** `projects` = one row per indexed checkout (no separate
  checkouts table): git facts read from `.git` files only (normalized remote,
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
  gathered first; the write is one `BEGIN IMMEDIATE` transaction with a
  1.5 s busy timeout, and contention is skipped and reported, never waited
  out. MCP never writes it: opening a project does one read-only lookup and,
  if unknown or >24 h old, spawns a detached `codegraph projects register`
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
