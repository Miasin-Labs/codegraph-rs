# Dependency graphs

Shared per-version dependency shards (`src/deps/`). Binding rules: CLAUDE.md
"Dependencies".

## Dependency shards and the toolchain library

**Dependency graphs** (`src/deps/`, `codegraph deps
list|status|record|build|gc|show|flow`): one read-only codegraph *shard* per
dependency **version**, shared by every project pinning it, under
`codegraph_home()/deps/<crates|npm|go|composer>/<name>-<version>/`
(`codegraph.db` + `meta.json`; git sources key as `<ver>+git.<rev12>`, Go
paths case-escaped `!x`, `/`→`+`). Other passes may drop per-package *files*
beside the shard dirs (`deps/crates/<name>-<ver>.api`) — never delete or
rewrite them; `gc` only removes directories holding a `meta.json`.

Pipeline: `lockfile/` (Cargo.lock, package-lock v1–3, pnpm 5/6/9, bun.lock,
yarn, go.mod[+go.sum], composer.lock) → `locate/` (`$CARGO_HOME` registry/git
checkouts, project `vendor/`, `node_modules` only when the installed version
matches, `$GOMODCACHE`, Composer's `vendor/<vendor>/<name>` — keyed by the
version `vendor/composer/installed.json` says is installed, not the lock's: a
checkout's `vendor/` often lags its lock, and PHP runs `vendor/`;
`dev-x`/`9.x-dev` keyed by commit; never the network; not found =
`unavailable`, not an error; path deps are recorded as `path` for the atlas,
never built) → `scope.rs` (library sources only; file/source-byte budgets,
then time and DB-size budgets enforced during extraction → `partial`, never a
failure; generated bindings like windows-sys stop at ~64 MiB) → `shard/`
(built through `CodeGraph::init_detached` + `index_file_list`: DB and lock
live in the shard, the source tree is only read; built in a `.tmp-` sibling,
VACUUMed to one rollback-journal file, renamed into place; one `flock` per
shard; rebuilt lazily when `EXTRACTION_VERSION`/source fingerprint change or
the schema leaves the readable range).

`ShardHandle`/`deps::shard_for` open `mode=ro&immutable=1` and must never
create a file. `deps/registry.db` (0600, WAL, `PRAGMA user_version`) keys
projects by **canonical checkout root** (the atlas's key).

The only trigger is the `index`/`init`/`sync` CLI commands:
`deps::trigger::after_project_indexed` records the lockfiles (skipped when
their fingerprint is unchanged; a project without lockfiles writes nothing)
and, if shards are pending, spawns ONE detached `codegraph deps build
--background` (global builder lock, budget `CODEGRAPH_DEPS_BUDGET_MS`, default
5 min; it drains every project's queue) — direct dependencies only unless
`CODEGRAPH_DEPS_ALL=1` (code calls its direct deps' APIs; `deps build --all`
builds the rest). A transitive Composer package counts as direct when the
project's PHP `use` imports or `\A\B` names (from its index) fall under one of
its autoload namespaces (`project::mark_imported_composer_packages`; PHP may
use any installed class). Never from MCP or the prompt hook.
`CODEGRAPH_NO_BACKGROUND_SYNC=1` stops the spawn, `CODEGRAPH_DEPS=0` the whole
hook.

**The toolchain's library** (`deps/toolchain.rs`, `Ecosystem::Rust`, dir
`deps/rust/std-<release>+<commit12>/`) — the ONE representation of
std/core/alloc, used by the external pass, taint and the ecosystem beliefs
alike: a project with a `Cargo.lock` also records its rustc's std/core/alloc
(`rustc -vV`/`--print sysroot` in the project dir, so `rust-toolchain.toml`
holds; 5 s deadline; needs `rust-src`), built like a shard from
`library/{std,core,alloc}/src` (no tests/ benches/stdarch; ~1k files, 33k
nodes, 15 s) under `toolchain::shard_limits` whoever builds it (`deps build`
or `toolchain::ensure`, the beliefs build's), gc'd like any shard.
`toolchain::graphs` reads it as four graphs on one key (`rust/std-…`): `std`,
`core`, `alloc` — each scoped to its own directory
(`GraphLocation::Shard.crate_dir`), so `core::x` never answers with std's
items — plus `alloc_crate` (= alloc; std's `pub use alloc_crate::…`). Without
API indexes (below) `std` is also the *facade* of core/alloc (`facade_of`,
`Scope::Facade` in `external/open.rs`): only after its own items and every
re-export hop fail, a type or a type's member is looked up there; never a bare
fn/const (`std::str::eq` is not `core::ptr::eq`). Edges into it are named
`std::<qname>` for `resolves-to`; the target file's first segment names the
crate (`toolchain::crate_of_file`). `CODEGRAPH_STD=0` turns it off;
`CODEGRAPH_RUST_SRC` + `CODEGRAPH_RUST_VERSION` name one explicitly.

## rustdoc API indexes

**rustdoc API indexes** (`src/deps/rustdoc/`): rustdoc's JSON — the compiler's
own account of paths, re-exports and impls — indexed per crate and stored with
the shard (`api/<crate>.json`, `API_FORMAT`, 0600, written into the `.tmp-`
build dir so it publishes atomically; `meta.json` `api`: origin, crates, nodes
renamed/added, or the `error` that stopped it — recorded so a failing crate is
not retried). Only `format_version`s in `SUPPORTED_FORMAT_VERSIONS` (61) are
read; any other fails closed (no index, today's shard). Sources: the
toolchain's `rust-docs-json` component (`<sysroot>/share/doc/rust/json/` of
the shard's toolchain, else of any other rustup toolchain — a
`rustup-toolchain-install-master` build without the component takes a
same-commit sibling's; used only when its `crate_version` names the shard's
release+commit; `CODEGRAPH_RUSTDOC_JSON_DIR` overrides), pruned to items in
the shard's crate dirs (plus every type/trait); a dependency's JSON from
`cargo +rustc-master rustdoc --output-format json` only with
`CODEGRAPH_DEPS_RUSTDOC=1` (CLI shard builds only: a probe package depending
on the crate by path — the source is only read — `--offline`, process group
killed at `CODEGRAPH_DEPS_RUSTDOC_MS`, 180 s, capped by the shard's time
budget, one shared cargo target dir `deps/rustdoc-target/` that `gc` removes
when no builder runs; `CODEGRAPH_RUSTDOC_TOOLCHAIN`, default `nightly`) or
from `CODEGRAPH_DEPS_RUSTDOC_JSON_DIR/<lib>.json`.

An index holds: public paths (module walk over `pub` items and `pub use`: own
modules and globs flattened, other crates' items as `External`, other crates'
globbed modules as `globs`), every item's path of definition (`defined`, how
other indexes name it), types with their impls (inherent, trait, the blanket
impls rustdoc found to apply; `for_args` for `impl Atomic<bool>`, `alias_args`
for `type AtomicBool = Atomic<bool>`), impls of foreign types, blanket impls
as written (with their bounds), traits' items. Macros and primitives' docs
items are no paths (`Debug` the trait, not the derive; `std::str` the module).

**Reconcile** (`reconcile.rs`, at build, before compaction): an item whose
line holds its own declaration but has no node gets one (`Result::unwrap`,
nightly `RefCell` — ~800 in the toolchain), a method the grammar hoisted to a
bare fn (a mangled `impl` header) becomes `Owner::name` (~430); never at a
macro invocation or `#[derive]`. rustdoc JSON drops the inherent impls
`alloc`/ `std` write for core types (`impl str`, `impl<T> [T]`, `impl
io::Error`, `#[rustc_allow_incoherent_impl]`): resolution finds those in the
shard (`api::incoherent`).

## Dependency taint summaries

**Dependency taint summaries** (`src/deps/summaries/`): per Rust crate shard,
once per version, `taint-summaries.json` inside the shard dir (versioned
`SUMMARY_VERSION` — bump when the lowering, engine or stored facts change —
stamped with the shard's build, 0600, temp+rename, written under the shard
lock; gc removes it with the shard). Per fn: what its return (and each
returned field) carries, per-field writes, inputs reaching args of calls the
shard leaves unresolved, `env::var` reaching outputs, each with its path;
empty summaries are kept ("returns none of its inputs"). The solver's pure
summaries over the shard's fns lowered from the read-only source, joined by
the shard's call edges (+ `Self::m`/ `Type::m` the index missed); a call to a
body-less declaration is a library call, never opaque; test paths, macro args
and >128 probes per fn are skipped. Built by the CLI only (`deps build`;
`analyze rules` on first need within `CODEGRAPH_DEP_SUMMARIES_BUILD_MS`, 60
s), read by MCP; `CODEGRAPH_DEP_SUMMARIES=0` off.

**Composition** (`summaries/compose.rs`, `Semantics::external_summary`): a
project call the external pass resolved into a crate shard applies its summary
instead of the library tables (tables stay for the rest); paths step through
the dependency's own file:line (ids from `EXTERNAL_FUNC_BASE`, shown in
evidence); ≤32 artifacts per run, none past the taint deadline.

**std stays a library call**: its bodies move data through raw pointers and
intrinsics the IR does not follow (`Box::new` → `write_via_move`), so no std
summaries; a crate fn's empty return is trusted only when no `unsafe` is
reachable from it (`StoredFunction.u`), else its result carries its inputs.

**`codegraph deps flow <pkg> <fn> [--from env|<param>]`**
(`summaries/flow.rs`): the path query across a project's dependency crates — a
path call's first segment through the file's `use`s names the crate, whose
shard opens on demand (≤32, 30 s) — where `env::var` reaches a fn's outputs,
or which call args a param reaches.

Tests: `tests/dep_summaries_test.rs` (fixture crate → shard → summaries →
external edges → a rule through it), `tests/dep_flow_test.rs` (the reqwest
proxy case in miniature).
