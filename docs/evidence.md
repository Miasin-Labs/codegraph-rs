# Evidence

Measurements, old-vs-new numbers and incident stories behind the rules in
CLAUDE.md, under the same headings. Design detail is in `docs/architecture/`.
Corpora: monica and foundations2 are Laravel apps (foundations2 is private
client code); rms and jfc are the author's Rust projects; tokio, reqwest and
serde_json are upstream checkouts.

## General invariants

### Git subprocesses

Git exports `GIT_DIR`/`GIT_INDEX_FILE`/`GIT_WORK_TREE`… to hooks, and a child
`git` follows them instead of its `current_dir`: codegraph ran from hooks
(`sync --quiet`), and a test suite run by a pre-push hook flipped the real
repo's `core.bare` and staged fixtures into the real index (2026-09).

### Per-item work

A bundled JS file (25–74 MB, tens of thousands of nodes) made every such loop
quadratic and pinned `codegraph sync` for hours (2026-09).

In Rust receiver inference, a per-reference whole-file scan once doubled
resolution CPU.

## Extraction

### Markdown

**Measured (2026-09).** rust-lang/rfcs went from 7 nodes / 14 edges to 21k /
21k. With all 2,301 PRs materialized as documents (a review location per
path+line, linked to the section it discusses), it reached 93k / 102k.

### Rust extraction

Rust extraction of item names (a path type as one reference, impl-qualified
associated items) arrived with `EXTRACTION_VERSION` 35.

Functions passed by name and attributes as `decorators` arrived with `EXTRACTION_VERSION` 41
(2026-12-16, codegraph-rs indexed on itself). Before: private fns with no caller in the index
and none in rustc's `mir_calls` were 25, yet rustc's dead-code lint passed on all of them;
`db_error` (`.map_err(db_error)` 50+ times) had no incoming edge. After: `db_error` has 70
`references` edges, 167 `fnValue` edges in all (128 exact-match, 30 import, 9
qualified-name; every target a function or method), none left in `unresolved_refs`, and 4
uncalled fns remain (`is_zero`/`yes` are named only in `#[serde(..)]` strings). A first cut
that let the framework and import strategies and the crate-wide name fallback answer made 299
edges, with `error` → the file `error.rs`, `sql` → a module, and a `for` binding `line` → a
same-named fn in an unrelated module; skipping them and requiring the name to be bound in
scope removed those. Known miss: `Some(block)` with `block` a closure parameter inside a
multi-line struct literal resolves to a same-file fn `block` (`is_local_at_call` ends a
closure's scope at its first comma). `#[test]` functions now carry `decorators = ["test"]`,
so a query can leave tests out without matching names.

## Resolution (all languages)

### Call confidence

Calls left in `unresolved_refs`, classified (2026-10, 150 random PHP methods
per corpus, fresh index, through the since-removed `possibleCallers`): monica
617 external / 583 unknown, foundations2 595 / 106; 90/90 sampled externals
were vendor/builtin calls (local scopes called as `->byReps()` were the one
false class, 10/605, before the `scopeM` rule).

### Call targets

Old-vs-new: PHP calls → import/field/constant/other language 0 (were 886+13
monica, 851+82 foundations2), Rust edges identical; known real losses: PyO3
Python→Rust, names only an unfollowed workspace re-export binds.

C/C++ against clang (2026-12-16, a sparse llvm-project checkout: ADT, Support, Demangle, 622
files; `lib/Demangle` compiled through the LLVM layer, 1,691 bodies, 3,581 direct project
calls). The index's call edges inside compiled bodies matched by (file, line, callee, target
file): before, by name alone, 86.8% precision / 60.6% recall; after, strict, 91.8% / 62.2%.
What moved it: 1,159 functions named by their whole declarator (`&IEEEhalf()`, every function
returning a reference: `getDerived`, `toZ3Expr` were unreachable) now `IEEEhalf`; 23 `.inc`
files (Unix/Windows `Path.inc` …) indexed as PHP with no functions now C++ (476 functions);
648 `#define` macros (`LLVM_DEBUG` 160 calls, `llvm_unreachable` 148, `LLVM_LIKELY` 159 now
resolve); `make<NameType>` (75), `alloc.template makeNode<T>` named without template arguments
and casts (`static_cast<int>`) no calls; calls no longer land on an enum (`FuncClass(..)` 34,
`Qualifiers` 13, `OutputFlags` 11), on another class's method from a bare call (`F(..)` with
`F` a `function_ref` parameter → `ExceptionDataRecord::F`, 94), on a `.cpp` file's macro
(`MD5.cpp`'s `F`) or `static` function (`Path.cpp`'s `starts_with`) from another file. Whole
checkout: call edges 25,533 → 29,455, unresolved calls 30,170 → 25,870.

Then (`EXTRACTION_VERSION` 43): compound assignments as operator calls and built-in operators
dropped when unresolved (recall 62.2% → 67.7%, unresolved calls 25,869 → 15,202: 10,667 were
`i.operator<` on ints); base initializers, by-value locals and their scope-end destructors
(recall → 72.2%; a first cut that took `T *p = ..` for a local made 142 wrong `~Node` calls);
namespaces in qualified names (`sandbox::violationIfEnabled` resolves, 50 calls); `#if`/`#else`
twins one candidate; ~2,200 member functions declared in class bodies were `field` nodes, so
`cpp-override` saw no pure virtual base (links 117 → 463 with structs included and non-virtual
same-name pairs left out). Final, strict: precision 91.5%, recall 73.2%; unresolved calls
14,583; call edges 31,133, instantiates 1,850. Preferring a `.cpp` definition over its header
declaration by qualified name dropped Itanium's inline `Node::output` for Microsoft's
(precision 88.3%) before namespaces; with namespaces and signatures it moved 4 edges, and was
not kept. Left: compiler-generated destructors of derived classes (`~Node` 94 at the class's
own line, no source), lambdas called through `operator()` (101; lambdas are not nodes), an
operator on an array element (`Ops[i] < First`, 222), virtual dispatch (clang: indirect), and
overloads only argument types tell apart (`starts_with`, 42).

Then clang (`EXTRACTION_VERSION` 44; the same checkout plus `clang/{include,lib}/{Basic,Lex}`,
268 C/C++ files, no compile: they need TableGen output). Found with `codegraph sql`: `ArrayRef`
had no class node (`class LLVM_GSL_POINTER [[nodiscard]] ArrayRef`; 51 unresolved
`llvm::ArrayRef`, 60 calls after); `#define CASE` inside a function (27) and named lambdas
(`FindVSXSubfeature`, 17) were not nodes; methods a class inherits
(`SmallVector::push_back`/`back` are `SmallVectorTemplateBase`'s/`…Common`'s, 180 calls) and
static methods through a derived class (`APFloat::IEEEdouble`, 25) resolved nowhere. clang
calls: 15,616 → 16,561, unresolved 5,355 → 4,561. Demangle against clang: recall 73.2% → 73.4%,
precision 91.5% → 91.0%, the difference being calls to named lambdas, which clang records as
calls to the lambda's `operator()` and the script counts once as missed, once as unconfirmed.
Left in clang: `assert` (843, from `<cassert>`, outside the project) and `std::` calls.

Swift (2026-12-17, same `EXTRACTION_VERSION` 44; swift-argument-parser, swift-syntax, and
swiftlang/swift's `stdlib/public/core`). tree-sitter-swift 0.7.3 → 0.7.4: a `#_sourceLocation`
default parameter lost the whole function (every test helper of swift-argument-parser:
`expectParse` 348 calls). Initializers were not nodes (255 in swift-argument-parser); no Swift
function had a signature; `self[i]` was a call of `self`; `!self.decodeNil(..)` a call named
`!self.decodeNil`; `Self.isKindOf(..)` (899 in swift-syntax) resolved nowhere; `self.init(..)`
in a type with a synthesized initializer took another type's `init` by name (`CleanExit` →
`ExitCode::init`). Calls / unresolved calls, before → after: swift-argument-parser 981 / 2,789
→ 2,463 / 1,363; swift-syntax 25,539 / 14,116 → 31,320 / 8,330; stdlib 9,471 / 4,571 →
9,943 / 4,088. Then (`EXTRACTION_VERSION` 45) argument labels pick among overloads
(`self.init(checked:)` took the first `init`, `init?(_ raw:)`: itself) and `defer`/`unsafe`/`#if
_runtime` callees are no longer recorded (557 rows in the stdlib): swift-argument-parser 2,463 /
1,354, swift-syntax 31,322 / 8,272, stdlib 9,944 / 3,571; a sample of 12 swift-syntax edges into
overloaded names all fit their labels. HayLearn: `T.log(..)` on `enum T { static func log }`
(206 calls) resolved nowhere once another type had a `log`: a receiver naming a type admitted
classes, structs, unions and interfaces but not enums, and matched the method's owner by
substring (`T` in `Telemetry::log`); enums are admitted and the owner is a whole segment (calls
3,025 → 3,231; the other Swift corpora unchanged). Receivers (`EXTRACTION_VERSION` 46): a receiver
that was not a plain identifier (`Speaker.shared`, `UserDefaults.standard`, `JSONEncoder()`) was
dropped unmarked, `super` was dropped like `self`, and `.short(..)` (an implicit member) became a bare
`short`, so name matching picked a namesake: in HayLearn 28 of 76 `X.shared.m()` calls ran another
type's `m` (`Speaker.shared.play` → `Juice::play`), and `super.localizedString`, `recorder?.stop()`
(an `AVAudioRecorder`), `Bundle.module.url` and `JSONEncoder().encode` resolved to the calling method
itself. Now `super.m` resolves on the inheritance clause's first type, `Type(..)`/`Type.member` on
`Type` or the member's declared type, a property receiver on its declared type
(`swift_receivers.rs`), and an implicit member counts as an unknown receiver; labels that fit no
candidate run none, and of several overloads that fit, the caller gives way (not for an unknown
receiver). HayLearn: self-call edges 22 → 4 (the 4 are real recursion), `X.shared.m()` on the wrong
type 28 → 0 of 73. swift-argument-parser: calls 2,463 → 2,064, self-call edges 85 → 21; of 23 new
edges, a sample of 12 was right (`HelpGenerator(..).rendered()`, `currentNode.firstChild(..)` on
`Tree`, `(0..<5).uniquing()` on the project's `Sequence` extension). Left: implicit members still
resolve only when one candidate exists (the type is the context's).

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

### Python bare calls

prime-agent's index had 92 `bash()` edges landing on a test helper in `test_bash_chmod_guard.py` and 59 on one in
`test_bash_git_guard.py` (exact-match, 0.7: the nearest of 24 namesakes by directory), putting a test helper second
in `call_rank()`. Every caller imports `bash` from `rlm`. With the reachability filter, on a copy of
`prime-agent-runtime`, `skills` and `scripts` (226 Python files, 7,596 call edges, 2026-11-27): 88 edges moved
to the right definition (`rlm/bash.py`), 9 were dropped (loop variables, parameters and a local lambda named `run`,
`call`, `stage`, `normalize`: all wrong before), 0 right edges lost once re-imports are followed (two lost
before: `from check_launch_env import verify_worker`, which re-imports it from `lifecycle_lib`).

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

## Rust crate reach

- rust-lang/rust (2026-12-17, 41,574 files): the workspace lists only `compiler/rustc`; with
  path dependencies as workspace crates, `compiler/` calls 88,838 → 130,050 (`DiagCtxtHandle::
  emit_err` 0 → 1,090 callers, `Policy::Allow` 0 → 821, unresolved `TyCtxt` 2,146 → 1). That
  run also had 5,053 calls from `compiler/` into `tests/` fixtures that are crates of their own:
  `Vec::push` into `tests/ui/sized/coinductive-2.rs`'s `impl Collection for Vec` (2,124),
  `Default::default` (727), `Arena::alloc` into a `tests/run-make` crate for rustc's
  macro-generated `hir::Arena` (199). Fixed by: prelude types and traits are std's unless
  shadowed; a trait impl on another crate's type counts only from the caller's crate or a
  library crate, and never under a std method's name; a type known by name or crate alone runs
  only methods of reachable crates; `crate::T` pins only a `T` of that crate. After: 387 such
  calls (fixture traits named like prelude traits reached through bounds, a fixture's `mod
  libc`, C test files), `compiler/` calls 116,430, unresolved 124,823.

- codegraph-rs (2026-12-17): a dependency-method guess (`child.children(..)` on a tree-sitter
  node) took `jumps.rs`'s `Walk::children` because `rust.rs` says "Walk up" in a comment; the
  owner check reads identifiers with comments and string contents blanked. Name rules against
  rustc (both files current): 7,739 of 7,779 static calls found, 7,739 of 7,963 edges on those
  lines agree (the rest: dyn calls rustc records as dispatched, enum-variant constructors MIR
  does not call, and rows dropped because a callee's file changed since).

- Then (`EXTRACTION_VERSION` 50): `vec![root]` is a `Vec` of `root`'s type (`stack.pop()`
  then types `node`; codegraph's own `node.walk()` no longer took `Scanner::walk`), and an
  `impl Iterator for X` names std's `Iterator`, never a crate's namesake (rustdoc-gui's
  `scroll_traits::Iterator::enumerate`, 249 calls). rust-lang/rust: `compiler/` calls into
  `tests/` 387 → 146; full index 883 s → 844 s. A general check that every Rust call lands in
  a reachable crate (55 left) doubled resolution time (1,730 s) and was not kept.
- A `#[cfg(not(not(…)))]` nested 100,000 deep (one 500 KB file) overflowed the stack and
  aborted the whole index; predicates deeper than 32 levels are undecided (`cfg.rs`). Deep
  Rust generic types, Lua tables, PHP call arguments and Move `use` groups were probed the same
  way and are bounded by tree-sitter's own nesting.

- Then (`EXTRACTION_VERSION` 51): a Rust path names only an item of its own crate or a
  workspace crate (`libc::printf` in cranelift's `mini_core.rs` took a `tests/ui` file's `mod
  libc`, 53; `libc::free` in `rustc_codegen_llvm` took cranelift-gcc's example), and a bare
  Rust call never lands on a C function (its `extern` declaration is the Rust item;
  `@call(..)` in rustc's MIR-building macros took `call` in a run-make `test.c`, 32). A first
  cut that also refused other workspace crates lost 2,184 `Type::Variant(..)` calls into
  imported types (`ConstraintCategory::CallArgument`); an old-vs-new diff of `compiler/` now
  differs in 3 edges, all corrections. rust-lang/rust: `compiler/` calls into `tests/` 146 →
  27, `compiler/` calls 116,440 → 116,561, full index 829 s.

- Then (`EXTRACTION_VERSION` 52): a crate `use`d under another name (`use rustc_hir as hir;`)
  binds its root module, the prefilter lets such paths through (it had dropped them as naming
  nothing), and a variant reached through a type path is the enum's (`hir::ExprKind::Block`
  through `pub use hir::*;`). rust-lang/rust: `compiler/` calls 116,561 → 118,824, unresolved
  `hir::…` calls 353 → 24 (left: `ItemLocalId` and other macro-generated items), fixture edges
  still 27. The full index time of that run (1,175 s) was taken beside other compiles at load
  24 and is not a measurement.

## SCIP layer

- codegraph-rs (2026-12-17, rust-analyzer 1.102.0-dev): `rust-analyzer scip .` 37.8 s,
  2.2 GB RSS; 561 files, 85,368 references to callable symbols. Of rustc's static calls with
  both files current (7,804), SCIP names the same target for 7,584 (97.2%). Applied after
  rustc's: 4,359 call lines settled, 3,823 edges `scip` (lines rustc left: dispatched calls,
  files rustc compiled before they changed), 7 added, none replaced.

## MIR layer

- 2026-12-17: the `rustc-rdr-dev` toolchain's `rustc-dev` crates were built by a `rustc`
  without git info (`1.102.0-dev`) while its `rustc` reports `(fa8582100 2026-12-07)`, so every
  driver build failed with E0514 and the layer stored nothing new; `rustc-rdr-main` has no
  `rustc-dev`. With rustup nightly (2026-12-16, `rustc-dev`) and one renamed API worked
  around, codegraph-rs: 266 crates, 14,181 bodies in 19.5 s; 16,061 call lines take rustc's
  targets; `flow_defs` answers again. `unguarded_cycles` with every file current found 10
  recursions over nested syntax or text without `ensure_sufficient_stack`, now guarded.
  The driver's callee names cut a generic argument that is itself an impl item
  (`starts_with::<{char::<impl char>::is_uppercase}>` read `char::is_uppercase}>`).
  `rustc-rdr-dev` was repaired the same day: rebuilt in `rust-rdr` with
  `--set rust.omit-git-hash=false` so stage 1 and stage 2 both report `(fa8582100 2026-12-07)`;
  `x install` stopped at `generate-copyright` (a stage-0 tool using nightly-only features), so
  `x dist rustc-dev`/`rust-std` and the staged `rustc`/`llvm-tools` images were installed by
  copy, after building the driver against a copy linked as a separate toolchain.

- rustc's calls into the index (2026-12-17, codegraph-rs, its MIR store from an earlier
  toolchain, files unchanged since still current): of rustc's static calls from `src/` into
  functions the index holds, both files current (7,824), the name rules found 82% before
  (93% of their edges on those lines agreed with rustc, measured over all current callers);
  after `apply_mir_calls` (7,971 lines settled) 7,822 are found and 7,822 of 7,850 edges on
  those lines agree. Skipped: calls into `#[derive]` impls and closures (no fn node), and
  rows whose target file changed since (their lines moved).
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
Through codeflow (since removed): `cfg(parallel.rs, resolve_all)` 0.37 s
(its own per-query driver: 15-19 s, and 0 s of MIR at all while its driver
failed to load after a same-commit toolchain rebuild); `follow=1` 0.73 s (was
58 s), `follow=2` 2.5 s. A one-file probe of `parallel.rs` (test harness unit): 11 s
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
  first function of that name (10).
- C/C++ through `flow` (LLVM, tidied): the llama.cpp cases equal the Python's
  `ir_tidy(llvm_cfg(..))` but for the `invoke … to label %unreachable` fix
  (below); Waybar, which failed in Python, now builds.
- Compiler callers (the MIR store's calls, now `mir_calls`) vs the index's
  callers (now `calls`) on 31 random ers-rs functions (2026-11-23): 88 callers from the
  compiler, 100 from the index, 71 in both. The 17 the index missed are real
  calls (in `assert_eq!` arguments, closures, a `macro_rules!` body, another
  workspace crate); the 29 only the index has are other functions of the same
  name (`Filter::new` answered with `new`s of other types, every
  `Default::default`). Before the driver recorded targets in other workspace
  crates, a call from `ers_rs` into `ers_sync` was missing: 26,460 call rows,
  31,189 after.
- Views of one graph (2026-12-16, codegraph-rs's own MIR store, 13,263 bodies):
  `flow_text('src/llvm/compile.rs', 'read_depfile')` prints its 19 blocks with the `while let`
  loop's five back edges `↺`; `flow_defs(..., 'word')` gives the read on line 141 the
  definitions 126, 134, 137, 142, 145 (the loop's writes reach it); `flow_paths(..., 'B0',
  'exit', 4)` finds the three simple paths. `unguarded_cycles('ensure_sufficient_stack')` reads
  the whole store in ~3 s: about 200 cycles, 37 in extraction/flow/resolution outside tests.
  Not all need a guard: `extract_function` ↔ `extract_method` hands a node with a receiver over
  once and does not deepen with the tree. 251 body names are shared by two bodies (a closure and
  a coroutine both `{closure#0}` under `#[tokio::test]`, whose wrapper and inner `async fn`
  share a path), which makes `parse_batch_preserves_input_order` look recursive; members with
  such a name are `sharedName`.

## Syntax graphs

- 2026-12-17 (codegraph-rs dogfood): the Rust and C/C++ walkers never ran `simplify`, so an
  `if` without `else` left an empty block on its false edge (`swift_init_reaches`: 13 blocks,
  11 after); a chain broken across lines read `context .scopes_enclosing_line(..)` in labels.

## LLVM IR (C/C++ graphs)

- Old-vs-new differential (2026-11-23, clang 22.1.8): raw graphs (blocks,
  kinds, labels, steps, successors, lines, test, cleanup, function name)
  from `codegraph llvm show --json` (the graphs `flow()` now tidies) vs
  codeflow's `_llvm_cfg.llvm_cfg`.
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
- Swift (2026-12-16, swiftc 6.4.2, swift-argument-parser built with `swift build
  --build-system native`; the default swift-build system failed on Gentoo's `ld`): through the
  manifest, `CommandParser.checkForBuiltInFlags` (25 blocks), `LenientParser.parse` (49 blocks,
  its enum switch with `case 0/1/2`), line 634 (`closure #1 in implicit closure #1 in
  LenientParser.parse`) and swift-testing `SplitArgumentTests.empty` (`async throws`, `#expect`
  macros: needs the toolchain plugin paths) build in about 1–3 s each. Without the manifest, the
  guessed target compiles `ArgumentParserToolInfo` (1.5 s). Before name matching skipped what
  has no name of its own, `checkForBuiltInFlags` was ambiguous with its default-argument
  generator and closure. With `-emit-ir`, `async` functions came out as three bodies (entry and
  `TQ0_`/`TY1_` resume functions); `-emit-irgen` keeps one.
- Swift syntax fallback (2026-12-16, HayLearn, a SwiftUI iOS app indexed on Linux): 48 of its
  65 Swift files import an Apple SDK module (SwiftUI 43, AVFoundation 9, UIKit 6, `os` 4, …), so
  swiftc compiles none of its module here and `flow()`/`complexity()` answered `NoBackend` for
  every function. With the syntax fallback all 763 functions answer (`complexity()` over each in
  one statement: 1 min 50 s; 7 min 35 s before a file's compile failure was kept for the
  process); the top is `QuizBuilder.duoQuestion` at cyclomatic 26 (its `guard`/`if let` early
  returns and a `switch` on the item type).

## LLVM layer

Measured 2026-11-23 (clang 22.1.8, release build, 24 jobs) on scratch copies
with the databases' paths rewritten to the copy and `CODEGRAPH_HOME` in a
scratch directory.

| | Waybar (Meson `build/`) | llama.cpp (`build-cuda/`) |
|---|---|---|
| units (indexed C/C++ files a database compiles) | 103 | 447 |
| compiled / failed | 103 / 0 | 302 / 145 (every `.cu`: nvcc's flags, `'ggml.h' file not found`) |
| cold `llvm sync` | 68.1 s, 519 MB max RSS | 48.2 s, 1.07 GB max RSS |
| second sync, nothing changed | 0.46 s (`cached`) | 0.47 s (`cached`) |
| a header edited | `include/ALabel.hpp`: 47 units, 35.9 s | `ggml/include/ggml.h`: 274 units, 33.7 s |
| one `.cpp` edited | `src/modules/clock.cpp`: that unit, 15.4 s | `src/llama-grammar.cpp`: that unit, 3.1 s |
| bodies (files) / calls | 2,089 (193) / 26,912 | 18,004 (388) / 228,009 |
| store | 18 MB | 148 MB |
| `flow()` of a function | `Battery::update`: 0.15 s from the store, 19.2 s compiling | `llama_grammar_accept`: 0.03 s, 11.6 s compiling |

**Tree-sitter `calls` against `llvm_calls`** (the compiler as the oracle, as
in #rust-module-paths): a call is (caller file, call line, callee name
without scope, parameters or template arguments). The oracle is every direct
call that lands on a project function; the index side is every `calls` edge
to a function or method from a line inside a stored body. Synthesized
callback edges (`synthesized_by`) claim what a callback may run, not the call
at that line, and are left out (llama.cpp: 6,398, Waybar: 1). An index edge on
a line whose only unconfirmed call is `indirect` (a virtual call or a function
pointer) cannot be judged from the IR and is left out of precision.

| | Waybar | llama.cpp |
|---|---|---|
| LLVM direct calls into the project | 3,244 (1,894 named, 476 constructors, 453 destructors, 421 operators) | 72,189 |
| index edges | 2,815 | 39,489 |
| in both | 1,397 | 32,021 |
| precision of the index | 0.511 | 0.824 |
| recall of the index (named calls only) | 0.431 (0.717) | 0.444 (0.553) |
| precision, `confidence >= 0.9` / `< 0.9` | 0.832 (848 edges) / 0.369 (1,967) | 0.932 (19,211) / 0.720 (20,278) |

What the index has and the compiler does not confirm:

- A library call bound to a project function of the same name (the compiler
  calls a function outside the project at that line, by that name): Waybar
  1,049, llama.cpp 4,024. Waybar: 617 `operator[]` (`config_["format"]` on a
  `Json::Value` landed on clara's `Opt::operator[]`), 110 `empty`, 77
  `connect` (sigc), 48 `hide`, 40 `show`; llama.cpp: 749 `size`, 632 `empty`,
  373 `get`, 238 `substr`, 228 `push_back` (`std::vector`/`std::string`
  methods landed on `server_tokens::size`, `common_chat_msg::empty`, …).
- On a line with a virtual call: Waybar 82, llama.cpp 650 (unjudged).
- No call on that line in the IR (a builtin `operator!=`, a call folded at
  compile time): Waybar 110, llama.cpp 487.
- Other calls on the line: llama.cpp 1,029 are the same call that the
  compiler places on another line of the same function (a chained call over
  several lines: clang's line is the method name's); the rest (Waybar 177,
  llama.cpp 1,278) are another namesake: `fmt::format` taken for
  `fmt::formatter<waybar::Appearance>::format`, `clip.cpp`'s `get_tensor`
  lambda for `export-lora.cpp`'s `file_input::get_tensor`, `load` for
  `Config::load`.

What only the compiler has: implicit constructor, destructor and operator
calls (Waybar 1,350 of 3,244), calls inside macro expansions (Catch2's
`SourceLineInfo`), and member calls the index left unresolved.

ClickHouse (`~/CLionProjects/forks/clickhouse`: no database, no `contrib/`
submodules; index 581 s, 600 MB): the layer configures the root
`CMakeLists.txt` into `.codegraph/llvm/cmake/` and CMake stops at once
(0.9 s): `failed`, "cmake could not configure the project: CMake Error at
/usr/share/cmake/Modules/CMakeDetermineSystem.cmake:159 (message): Could not
find toolchain file: "cmake/linux/toolchain-x86_64.cmake"". No build
directory and no store are left. Before, the first error line alone (`CMake
Error at …:159 (message):`) said nothing, and every background sync after an
index sync ran the same configure again; now `configure.failed` holds it until
`CMakeLists.txt` changes.

## Indexing and sync

### Symlinks

Walk mode kept the first path `read_dir` reached (anthropic-sdk-typescript's `packages/*/src/internal ->
../../../src/internal` put all of `src/internal` under the alias), and a symlinked file was indexed twice in
both modes. Since 2026-10 only real paths are indexed (fixture test, walk + git).
