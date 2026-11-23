# Evidence

Measurements, old-vs-new numbers and incident stories behind the rules in
CLAUDE.md, under the same headings. Design detail is in `docs/architecture/`.
Corpora: monica and foundations2 are Laravel apps (foundations2 is private
client code); rms and jfc are the author's Rust projects; tokio, reqwest and
serde_json are upstream checkouts.

## General invariants

### Time-boxed callers

Claude Code kills a `UserPromptSubmit` hook at 30s and MCP clients time out
requests; a killed transaction rolls back, so inline work on a large index
fails on every try.

### Git subprocesses

Git exports `GIT_DIR`/`GIT_INDEX_FILE`/`GIT_WORK_TREE`… to hooks, and a child
`git` follows them instead of its `current_dir`: codegraph runs from hooks
(`sync --quiet`), and a test suite run by a pre-push hook flipped the real
repo's `core.bare` and staged fixtures into the real index (2026-09).

### Per-item work

A bundled JS file (25–74 MB, tens of thousands of nodes) made every such loop
quadratic and pinned `codegraph sync` for hours (2026-09).

In Rust receiver inference, a per-reference whole-file scan once doubled
resolution CPU.

## MCP server

### MCP tools

- The old "frozen at 8 for TS wire parity" rule is **RETIRED (2026-06)** — the
  Rust server is the source of truth now, not a TS mirror.
- The tool surface is shaped by mined agent behaviour (627k tool calls,
  2026-09): `symbols` batches, `projectPaths`, `depth` on callers/callees.
- Output schemas: every tool declares one (2026-09:
  callers/callees/impact/tests/history/diagnostics/arch/xref/paths joined the
  rest).
- The inference vulnerability engine (`vuln`/`verify_roles` tools, `analyze
  vuln`) was **deleted (2026-09)** — recover it from git history, don't
  re-gate it.

## Extraction

### Markdown

**Measured (2026-09).** rust-lang/rfcs went from 7 nodes / 14 edges to 21k /
21k. With all 2,301 PRs materialized as documents (a review location per
path+line, linked to the section it discusses), it reached 93k / 102k.

### Rust extraction

Rust extraction of item names (a path type as one reference, impl-qualified
associated items) arrived with `EXTRACTION_VERSION` 35.

## Resolution (all languages)

### Call confidence

`possibleCallers`: one table scan, ~10–30 ms on 50–90k refs. Measured
(2026-10, 150 random PHP methods per corpus, fresh index): monica 617 external
/ 583 unknown, foundations2 595 / 106; 90/90 sampled externals were
vendor/builtin calls (local scopes called as `->byReps()` were the one false
class, 10/605, before the `scopeM` rule).

### Call targets

Old-vs-new: PHP calls → import/field/constant/other language 0 (were 886+13
monica, 851+82 foundations2), Rust edges identical; known real losses: PyO3
Python→Rust, names only an unfollowed workspace re-export binds.

### Name guesses

Method: `tools/resolution-precision/` (SCIP from
rust-analyzer/scip-typescript/scip-python/scip-go; 2026-10, 10 corpora, this
repo left out of the Rust figures): typed and scoped strategies are 96–100%
right; the guesses are not — receiver-word overlap (`instance-method@0.65`)
27–35% (Go 80%), the best of several same-named (`exact-match@0.40/0.70`)
17–47% (Go 0.70: 98%), the sole same-named (`exact-match@0.90`) 80–97%; most
misses are std/dependency methods (`.map`, `.get`, `.append`) landed on a
same-named project method.

Guessing round (2026-10, 10 corpora, master 6ce89e5 → f63db9a): call-edge precision JS/TS 80.4% → 95.4%
(wrong/external/abstract 3,210 → 455; 1,036 right edges lost, 546 of them to word overlap at 49%), Python
81.4% → 96.6% (1,860 → 233; 131 lost), Go 94.9% → 99.2% (793 → 98; 144 lost), Rust tokio+reqwest 93.7% →
96.2% (980 → 565; 211 lost), this repo 99.7% unchanged. Several candidates on a dropped receiver were 7–31%
right; `this.m()` on the lineage added 210 (TS) / 90 (Python) right edges. PHP: 0 edges changed.

### Constructed receivers

`new X(…).m()` → `X::m`. Old-vs-new: OWASP +880, Juliet Java CWE89 +976 call
edges, none lost.

### One resolution path

The `gpu` feature (cudarc) was deleted 2026-10: it was never faster, and its
sequential path gave this repo 128 different edges.

### Nondeterministic init

Lookups are source-ordered since 2026-10; one pinned and two multi-threaded `init`s of this repo give identical
edges (104,935). Before, two runs of one binary on 62487f7 differed in 119/105,518 edges (name-match ties); that
drift did not reproduce on 6ce89e5 either (8 runs).

### Python super

scip-python oracle, `super()` call edges: portage 0 correct / 50 wrong / 33 dispatch (all the caller's own
override) → 83 correct, 0 wrong; ipykernel 0 / 12 / 19 → 20 correct, 0 wrong; the rest stay unresolved and the
oracle calls them external (`object`, library bases) (2026-10).

### C callback synthesis

nvkm `init`: the parallel resolve took about 10 s; `c_fnptr` synthesis about 17 s single-threaded, mostly a
per-call `Regex::new` with Unicode `\w`. Cached per name (ASCII): CPU 66.0 → 48.9 s, edges identical (240,476).
Remaining serial work: `c_fnptr` itself and the extraction store's SQLite writes (2026-10).

### Synthesized targets

Old-vs-new index (2026-11-23; `CODEGRAPH_MIR=0 CODEGRAPH_DEPS=0`), heuristic
edges per `synthesizedBy`, all other edges identical:

- codegraph-rs: `event-emitter` 1 → 0 (a Rust comment in `rn.rs` naming
  `.addListener("X", handler)` linked to a Rust `handler` in a Laravel file),
  `closure-collection` 2 → 0 (Swift text inside Rust test strings).
- bun: `event-emitter` 222 → 120 (removed 172: 54 handlers in C++/Rust, 27
  arrow parameters, 17 call results such as `mustCall(…)`, 74 parameters or
  locals bound to a same-named function elsewhere; added 70, 67 of them the
  registering file's own function, which an over-cap event hid before),
  `fn-pointer-dispatch` 981 → 969 (a C slot bound to a JavaScript `cb`; SQLite's
  `mem0.c` allocators, the first of three same-named statics, not the default
  `mem1.c`), `jsx-render` 114 → 79 (Svelte/TSX children bound to another app's
  component).
- Vencord: `jsx-render` 366 → 336 (Discord's `Button` from `@webpack/common`
  and locally defined `Icon`/`LinkIcon` had been bound to `src/components`).
- foundations2 (Laravel + Vue): `jsx-render` 1069 → 1066, `vue-handler`
  691 → 689; about 70 and 39 edges moved to the component or composable the
  SFC imports.

## Resolution: Rust

### Rust bare names

The frameworks' PascalCase rule (first same-named struct, `/types/` preferred)
is retired: the compiler agreed with 28–34% of its edges. Before
`is_local_module`, tokio's `crate::loom::std` made `use std::task::Context`
elsewhere a project path, which put ~500 std references on project
namesakes.

### Rust cfg

`cfg` twins of one item are never decided by features (a default-feature pick
disagreed with the compiler on `memchr_inner`).

### Rust module paths

The sequential and snapshot resolvers share one prefilter
(`has_any_possible_match_by`) because the snapshot's copy once dropped every
`self::m::f`.

rustc's own call targets (the MIR store's `calls`) against the index of
codegraph-rs itself (2026-11-23, 1,480 files): index call edges from a caller
MIR knows that MIR does not confirm went 131 -> 36, and MIR's static calls the
index has went 31,751 -> 31,808 of 32,533 (none lost). By cause:

- 56 exact-match edges into another test crate or the wrong namesake:
  `#[path]` modules, `include!`d files and test-crate `mod`s were one-file
  crates to the path layout, so `write()` in `tests/deps_test.rs` bound to
  `tests/analysis_bridge_test.rs`'s (`rust_path/mounts.rs`, `same_crate`).
- 3 fn-local `walk`s taken for another fn's (`block_scope_admits`).
- 15 `BuildOptions::default()` on another module's `BuildOptions` (a
  `#[derive(Default)]` type defines none); 2 trait-provided or inherent
  methods (`self.get_return_type()` landed on `CExtractor`'s override, an
  inherent `has_any_possible_match` lost to the trait impl's).
- 18 tree-sitter `Node` methods taken for a project method (`Node::byte_range`,
  `Scanner::walk`):
  `Node<'t>`'s lifetime was read as a held type, and a `use tree_sitter::Node`
  counted as naming the project's `Node`. 1 `cls.is_empty()`: a Rust local
  `cls` was dropped as if it were `self`.

Left: 9 rows where the MIR store is newer than the source indexed, 4 where
MIR gives a `thread_local!` initializer its own body, 3 guesses on receivers
inference cannot type (an `Option::and_then` closure, a `vec![]` stack, a
match arm), and 20 synthesized rows (trait declarations' `interface-impl`
edges by design; two regex synthesizers matching JS/Swift text inside Rust
string literals).

## Resolution: PHP and Laravel

### PHP static calls

PHP instance calls with an unknown receiver no longer take the sole same-named
project method (~36% right on monica/foundations2).

### PHP receiver types

The name rules no longer guess PHP methods by receiver word overlap (~20%
right once receivers are typed). Old-vs-new against master (2026-10): monica
+2,614 PHP call edges, 500 dropped or retargeted (30/30 sampled were wrong);
foundations2 +787, 175 (28/30 wrong); 150/150 sampled new edges right.

### PHP functions

Old-vs-new: bare calls → methods 0 (were 4 monica, 1,053 foundations2, 4,947
laravel/framework, all wrong); project-function edges kept (222 monica),
+2,096 laravel/framework.

### PHP property access

Old-vs-new against master (2026-10): monica 0 → 12,834 reads / 4,321 writes, foundations2 0 → 4,432 / 1,852;
PHP `field` nodes 615 → 1,871 and 1,496 → 4,112 (787 / 1,977 migration columns); DB +12.6% / +8.9%; call edges
+18 / +145 (from typing the authenticated user), 0 lost. 206/206 sampled read/write edges and 48/48 new call
edges right. monica `User::is_account_administrator`: all 9 app-code sites (4 reads, 5 writes); foundations2
`User::role`: 112 of 126 textual `->role` sites.

### PHP models data

Moving the Eloquent tables 1:1 into `php-laravel.tsv`: index identical on monica (64,964 edges) and
foundations2 (58,695), every edge with its metadata and every unresolved ref. Generated facts (laravel/framework
848f3ed: 1,263 facts vs 953 hand-converted): foundations2 identical; monica 2 edges at the same site and target
relabelled `wherePivot` → `newPivotQuery`. Global aliases with vendor shards: foundations2 external edges
10,991 → 11,008 (+17: `DB::table` → `Connection::table`, `\Log::error` → `LogManager::error`; 17/17 right,
0 lost); monica unchanged (2026-10).

## Analysis crate (CFG, IR, dataflow)

### CFG validation

`FunctionCfg::validate()`: it held on 119k functions across 10 languages,
2026-09.

## Dependencies (shards, toolchain, rustdoc)

### Dependency graphs

Composer packages are keyed by `vendor/composer/installed.json`, not the lock,
because a checkout's `vendor/` often lags its lock (foundations2: 74 of 195,
laravel/framework among them). Counting transitive Composer packages the
project imports as direct:
foundations2 +14 packages (Filament forms/tables,
symfony/*), +28 MiB, 11 s of builds, 1,530 of the 1,771 refs only all-packages
builds resolved.

### Composer ancestors

foundations2: direct Composer packages 54 → 55 (filament/support, the parent of filament/forms' components);
+1 shard 1.4 MB, 1.7 s; 168 external edges into it (as many as building every package). Closure cost ≈ 0
(`deps list` 0.11 s total) (2026-10).

## Cross-graph

### Rust into dependency shards

Measured (2026-09, nightly `1.100.0-nightly+1303417c416e` with
`rust-docs-json`, all shards built, vs the heuristics): std/core/alloc
external edges 27,455 → 72,988 over codegraph-rs, rms, serde_json, reqwest,
tokio (codegraph-rs 20,907 → 55,447); SCIP's unresolved std references 94,044
→ 52,979 (codegraph-rs 73,180 → 39,767); SCIP agreement on the std edges it
judges 99.56% → 99.83% (65,483 / 109 — the rest are `#[derive(X)]` modelled as
`implements X` where SCIP names the derive macro, UFCS `Trait::m(x)`, and
wrong receiver types from inference); ~20 previously right edges lost (map
`entry` stand-ins, `Result<&T>`/`Result<&mut T>` `cloned`); dependency JSON
(`CODEGRAPH_DEPS_RUSTDOC=1`) fixed serde's `pub use serde_core::*` re-exports
(serde_json: 34 SCIP corrections → 1). The 50-crate beliefs sample: std sites
1,503 → 3,459, beliefs 3 → 8. Pass time on codegraph-rs ~1.3 s (API indexes
~11 MB, loaded once per process).

### PHP into Composer shards

Measured (2026-10): unresolved PHP refs foundations2 37,196 → 28,062 with
composer.json's direct deps' shards (39, 212 MiB, 3 min build) → 26,532 with
imported transitive ones (53) → 26,291 with all (+154, 127 MiB, 2.3 min),
monica 21,760 → 12,909 (49, 122 MiB, 2 min) → 12,423 (+156, 141 MiB); pass ~3
s; 100 sampled edges all right; in-project edges unchanged.

## Compiler layer

**Measured** (2026-09, `--dump` JSONL + old/new DB diff; every lost edge is a
corrected/refuted verdict, ~130 hand-checked, non-Rust edges byte-identical):
tree-sitter edges the compiler agrees with — codegraph-rs 93.9%, rms 90.9%,
serde_json 89.6%, reqwest 84.8%, tokio (all features,
`.codegraph/compiler/rust-analyzer.json`) 79.4%. After the module-tree scoping (same method, serde_json 1.0.151, reqwest 0.13.5, tokio 1.53.1):
codegraph-rs 93.7% -> 99.9%, rms 93.0% -> 99.8%, serde_json 83.1% -> 96.6%,
reqwest 81.7% -> 94.0%, tokio 78.7% -> 92.2%; 4 confirmed edges of ~84k became
nothing or another guess (overloads, a recursion through `downcast_ref`, an
extension trait on `http::response::Builder`).

After in-scope module roots, trait dispatch and `cfg` alternatives (same
method, a fresh rust-analyzer run: master's baseline codegraph-rs 99.88%, rms
99.77%, reqwest 93.83%, tokio 90.91%): codegraph-rs 99.89%, rms 99.77%,
reqwest 93.85%, tokio 96.12% (refuted 707 -> 173, corrected 376 -> 273), no
confirmed edge lost. `trait-dispatch` edges: 1,181 / 24 / 16 / 90 (cg / rms /
reqwest / tokio), every judged one confirmed; tokio's 44 replaced a wrong
implementation, cg's are its `Box<dyn …>` calls relabelled.

## MIR layer

- kuna (2026-11-24, `rustc-rdr-dev`, 78bb7ad): no root `Cargo.toml`; 13
  workspaces (`decompiler/` + 12 verifier crates under `docs/`), 233 units,
  91,601 bodies in 2,547 of 2,754 indexed `.rs` files, 65.5 s, 4.6 GB RSS.
  Not covered: 325 files in no cargo package, 32 test fixtures compiled by
  hand, and 3 `verifier/` manifests cargo rejects ("no targets specified").
  Before: `mir sync` failed ("could not find `Cargo.toml`"); with one sync
  per workspace but build scripts named by directory, 2,342 files.

**Measured** (codegraph-rs, 2026-11-23, rustc-master 01afe5348): `codegraph mir
sync` from cold 53 s (301 units, 38,777 bodies in 1,321 files; units JSON 209 MB,
`mir.db` 43 MB deflated; build dir 1.4 GB); a second sync with no change 0.4 s.
`mir show` 0.1 s. codeflow `cfg(parallel.rs, resolve_all)` 0.37 s (its own
per-query driver: 15-19 s, and 0 s of MIR at all while its driver failed to
load after a same-commit toolchain rebuild); `follow=1` 0.73 s (was 58 s),
`follow=2` 2.5 s. A one-file probe of `parallel.rs` (test harness unit): 11 s
warm, 20 s cold. `#[cfg(test)]` functions, syntax-only before, are MIR.

## Control-flow graphs

- Port of codeflow's `ir_tidy` (2026-11-23): 84 Rust cases (ers-rs, kuna:
  functions by size, async fns, closures; levels `source`, `async`, `mir`,
  `--cleanup`). On the 56 the Python answered, the Rust tidy's graphs equal
  the Python's (blocks, kinds, labels, steps, edges, lines, tests,
  `merged_into`) once one bug was fixed: an empty tested operand was shown as
  `[tests ]`. The other 28 were lines of derives and macros that hold several
  bodies; the Python picked one, `flow` lists them.
- With the driver's facts (ers-rs re-synced): of 21 such cases 15 are
  unchanged and 6 change only as intended: the `?` operator's `branch` and
  `from_residual` calls hidden (18 labels), a `for` loop's `into_iter`/`next`
  hidden (4), `Pin::new_unchecked` of an `.await` hidden (3), the `?` and
  `for` switch edges named (11).
- `#[test]` wraps each test in a closure whose span is the whole item: by
  line, the closure shadowed the test (`an_empty_table_resolves_to_zero_rows`
  answered as its 2-block closure). The driver drops it like the harness
  `main`.
- Syntax graphs (`flow/syntax/`): 4,188 functions (Rust from ers-rs and kuna,
  C/C++ from llama.cpp and Waybar) equal codeflow's `rcfg.py`/`ccfg.py` with
  three bugs fixed in both; 88 differ from the unfixed Python, all from those
  bugs: a trailing comment taken as the return value (10), C++ `throw` never
  seen as an exit (68), a C line selector resolved through a name to the
  first function of that name (10). Harness: `tools/flow-syntax-diff/`.
- C/C++ through `flow` (LLVM, tidied): the llama.cpp cases equal the Python's
  `ir_tidy(llvm_cfg(..))` but for the `invoke … to label %unreachable` fix
  (below); Waybar, which failed in Python, now builds.
- Compiler callers (`codegraph mir callers`) vs the index's `codegraph
  callers` on 31 random ers-rs functions (2026-11-23): 88 callers from the
  compiler, 100 from the index, 71 in both. The 17 the index missed are real
  calls (in `assert_eq!` arguments, closures, a `macro_rules!` body, another
  workspace crate); the 29 only the index has are other functions of the same
  name (`Filter::new` answered with `new`s of other types, every
  `Default::default`). Before the driver recorded targets in other workspace
  crates, a call from `ers_rs` into `ers_sync` was missing: 26,460 call rows,
  31,189 after.
- codeflow after the port: `cfg` on Rust 0.06–0.4 s (stored MIR), C/C++
  0.1–2 s (clang); 66 codeflow tests pass with codegraph as the only Rust/C
  backend.

## LLVM IR (C/C++ graphs, recursion)

- Old-vs-new differential (2026-11-23, clang 22.1.8): raw graphs (blocks,
  kinds, labels, steps, successors, lines, test, cleanup, function name)
  from `codegraph llvm show --json` vs codeflow's `_llvm_cfg.llvm_cfg`.
  llama.cpp (`build-cuda/compile_commands.json`): `ggml-quants.c`
  `quantize_tq1_0`, `quantize_row_q5_1_impl`; `llama-grammar.cpp`
  `get_symbol_id`, `llama_grammar_accept`, `print`; `ggml.c`
  `ggml_mul_inplace`, `ggml_sum_rows`, `ggml_get_data_f32`, line 2511:
  identical. `iq1_find_best_neighbour`: no function in both.
  `deprecation-warning.cpp`: no compile command in both.
  `test-llama-grammar.cpp` `main`: one block differs, an `invoke … to label
  %unreachable` the Python left as a successor-less `goto` "to" (it matched
  invokes by an `invoke.cont` label name); now a `call` with its normal and
  `unwind` edges, and the pad it reaches is `cleanup`.
- Waybar (`build/compile_commands.json`, Meson, `sccache c++ …`): every
  file failed in Python (`no such file or directory: 'c++'`, in color); now
  `Battery::worker`, `update`, `processEvents`, `Network::handleEvents`,
  `matchInterface`, `cldGetWeekForLine`, `Clock::cldShift_down`/`_up`
  build, and equal the Python with the same fixes applied.
  `Network::getNetworkState` is `getNetworkState[abi:cxx11]`: unselectable
  by name before, selectable now.
- Recursion: a fixture crate (direct, mutual, indirect through `fn`
  pointers, generic, closure-through-iterator cycles; debug and release, with
  and without a guard): the text output is identical to the Python's, under
  several `PYTHONHASHSEED`s (the Python's indirect-target order came from a
  set; ours is definition order).

## Bug finding (`codegraph analyze`)

### Rules engine

Check-pattern rules, measured with `tools/bugbench/` (juliet-c 58.4% P / 21.4% R, OWASP 76.3% /
38.2%, rustsec-adjacent 12.8% of pairs, rudra 74.7% of reported spans,
2026-09).

### Rust server rules

`rust-server.yaml`, on 10 real projects, 2026-09: secret-compare's `expected`
counts only in credential fns, only a zero-arg listener `accept()` counts,
child pipes are no peer reads; python command injection needs a shell,
py-path-from-input web input — 12% real / 89% real-or-harmless after; gated on
`reached-from: server`, 10 checkouts: redirects 45 → 5 (with `via-type`; rms's
feeds/Wallabag fixes kept), subprocess waits 127 → 18 (+ code
runners/converters anywhere at .45: jfc's `cargo test` of generated tests),
network reads kept, clients at .25; the Python/JS command/SSRF rules had no
findings there and already need request input or a shell, so they are not
gated.

### Taint rules

Measured with `tools/bugbench/` (2026-09, phase 2 → before it): OWASP 89.2% P
/ 94.8% R (79.6/53.5; every injection category 100% R, no safe case flagged by
a taint rule — the 195 FPs are `java-catch-generic-exception`); juliet-java
99.1/27.9 (98.6/18.1), juliet-c 67.4/28.3 (62.8/24.0) on the default sample;
on the injection CWEs (60 testcases each) testcases caught java 48.5% → 93.1%,
C 55.2% → 91.4%.

### Rust taint

`rust-taint.yaml` on rms (2026-09, hand-judged): 22 findings, 6 true flows
(one SSRF by design, four unvalidated `doc_id` path joins behind a DB lookup,
one env command by design), 16 FPs — DB lookups whose result carries the key,
numeric fields in format!, whole-`self` receivers; identical with or without
dependency summaries and the std graph.

### Laravel IDOR rule

`laravel-unscoped-model-lookup`, 2026-10, hand-judged: foundations2 14
findings, 11 real (impersonate any user, unscoped Orion models, policies, form
downloads), 3 shared reference data; monica 1 (re-checked in the service) —
131 before `can:` middleware counted.

Second pass (2026-10, hand-judged, `findings stats`): route decorators changed on monica 23/333 routes
(14 `bind:`, 14 controller middleware: 7 `can:` from VaultController's `authorizeResource`, 7 `abilities:`)
and foundations2 25/297 (13 `bind:`, 12 `authorize:`); 0 call and 0 route→handler edges changed. 9 of
foundations2's 21 non-`return true` FormRequest `authorize()` bodies only check login (not counted).
`laravel-unscoped-route-binding`: foundations2 7 findings, 5 tp / 2 fp (71%); monica 0 (12 without
`entry-not`, all behind `can:`). `laravel-path-from-request`: foundations2 7, 5 tp / 2 fp (71%), incl. the
known VueformController download. `laravel-unscoped-model-lookup`: 11 tp / 3 fp (79%) after fixing the
authorization query, whose union shared capture names so `abort_if/abort_unless`, `abort(403)` and
`Gate::allows/denies` never matched. Sync after a route-file edit: foundations2 ~0.5 s → ~0.75 s.

### Finding verdicts

The 15 hand-judged `laravel-unscoped-model-lookup` findings of the IDOR audit (foundations2 14, monica 1;
11 tp, 4 fp) were seeded as verdicts: `codegraph findings stats` → 73% (11 tp, 4 fp, 2 projects). A re-run
hides the 4 fps (foundations2 37 → 34 findings, monica 4 → 3; `--all` restores them). After 5 lines were
inserted above a judged lookup and its call was reformatted, the id was unchanged and the finding stayed fp.
The store held 32 KB after the seed (2026-10).
### Compiler detector

Measured: restriction lints were ~all guarded code on rms, codegraph-rs and 84
buildable RustSec pairs (184/612 units build offline), so a reached Rare lint
(≤.375) stays below a correctness hit. Details:
`docs/architecture/compiler-detector.md`.

### Ecosystem beliefs

Whole cache 2026-09: 1,975 crates, 311k sites, 199 beliefs, ~7 min cold / ~90
s warm / <1 s re-mine; 8 real projects (51k library calls) 23 → 1 finding,
rustsec-adjacent 49 → 0 (none were near a fix); the cache's own departures
found tokio-cron-scheduler's check-then-`swap` races.

### Miri

Measured (2026-09, offline): on Miri's 550 `tests/fail` programs the Rust
rules fire in 41 and within 3 lines of the UB in 11 (they target library-API
misuse, not the UB shapes); RustSec memory-corruption/unsound pairs: 248, 112
not buildable offline, Miri ran tests on both sides of 20, UB on vuln in 6, 2
confirmed by differential (UB on vuln, same test clean on fixed — elf_rs by a
generated harness, stackvector by its tests); Rudra PoCs: 145, 59 built, 10 UB
(rules fire at Rudra's location in 7 of those).

### CodeQL

Measured on OWASP Benchmark v1.2 (2026-09, bundle 2.27.1,
`tools/bugbench/combine.py`): CodeQL alone 57.9% P / 100% R (finding scoring;
9,850 findings, quality queries included), CWE-matched per test case TPR 100%
/ FPR 40.1% (score 59.9); codegraph rules 89.1/94.8, CWE-matched 94.8/0.0
(94.8); union 62.7/100 (CWE: 100/40.1); intersection (the high-confidence
tier) 100% P / 94.8% R, 0 FPs. CodeQL is strongest on crypto/hash (76.7/69.2
vs 74.6/69.0) and loses on sqli (10.8: OWASP's dead-branch and collection
tricks). Cold run 95 s (Java db 59 s + analyze 19 s, JS 5+11 s; 24 cores),
cached rerun ~1 s; disk: Java db 307 MiB, JS 81 MiB, SARIF 26 MiB. Juliet Java
(default 22-CWE sample): CodeQL 41.6/86.9, rules 99.1/27.9, union 45.6/88.4,
intersection 100/14.4; CWE-matched per function, union lifts rules' TPR 27.7%
→ 35.5% at 2.9% FPR.

## Indexing, watcher and sync

### Symlinks

Walk mode kept the first path `read_dir` reached (anthropic-sdk-typescript's `packages/*/src/internal ->
../../../src/internal` put all of `src/internal` under the alias), and a symlinked file was indexed twice in
both modes. Since 2026-10 only real paths are indexed (fixture test, walk + git).
