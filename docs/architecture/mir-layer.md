# The MIR layer

`src/mir/`, `mir-driver/main.rs`, the hidden CLI `codegraph mir sync`; `init`/`index`/`sync` start it.
Read it with `codegraph sql`: the views `mir_bodies` and `mir_calls`, the functions
`mir_graph()` and `flow()` (`src/sql.rs`).

rustc's control-flow graph (MIR) of every Rust function, closure and async
block in a project, stored next to the index and answered without compiling
again while the file is unchanged. Tree-sitter sees syntax; MIR is what the
code does after macro expansion, desugaring (`?`, `.await`, `for`), drop
elaboration and method resolution. `flow()` builds Rust graphs from it.

## Pieces

- **The driver** (`mir-driver/main.rs`, embedded with `include_str!` in
  `src/mir/driver.rs`). A `RUSTC_WORKSPACE_WRAPPER` built on `rustc_public`.
  It has no dependencies (its JSON writer is its own), so codegraph compiles it
  with plain `rustc +<toolchain>` and never needs the network. It is built
  once per stamp under `<codegraph home>/mir-driver/<stamp>/`. The stamp
  covers the source, the toolchain's name and its `librustc_driver-*.so`
  (name, size, mtime). A toolchain rebuilt from the same commit keeps
  `rustc -vV` but ships a new library, and a driver linked against the old
  one fails to load (`undefined symbol`). The stamp also covers the `rustc-dev` crates
  (`librustc_public-*.rlib`): a toolchain repaired by reinstalling only them is a new stamp,
  so a recorded build failure is not replayed.
- **The toolchain** (`driver::toolchain_with_driver`). `CODEGRAPH_MIR_TOOLCHAIN`, else the
  first of `rustc-rdr-dev`, `rustc-master` and `nightly` that has the
  `rustc-dev` component (`lib/rustlib/<host>/lib/librustc_public-*.rlib`) and whose driver
  builds: a toolchain whose `rustc` and `rustc-dev` crates come from different builds has the
  files but fails with E0514, and the next candidate is tried. A failed build is recorded
  (`<stamp>/build.failed`) and not retried until the source or the toolchain changes. The
  driver keeps to compiler APIs both the local fork and current nightly have (it builds
  `TypingEnv` from `param_env_normalized_for_post_analysis`, which nightly renamed
  `post_analysis_no_rigid_aliases`).
  `rustc-rdr-dev` is a relink-don't-rebuild compiler (`-Zpublic-api-hash`):
  cargo then re-checks a dependent crate only when the public API it uses
  changed.
- **Sync** (`src/mir/sync.rs`). The project's Rust files decide which cargo
  workspaces it checks (`cargo::workspaces`): each file's nearest `Cargo.toml`
  inside the project, then that package's workspace (`cargo locate-project
  --workspace`). A repository can have none at its root and several below it
  (kuna: `decompiler/` plus standalone verifier crates under `docs/`). Each
  workspace gets one `cargo check --workspace --all-targets --keep-going
  --message-format=json` in turn, within one budget, with the driver as the
  wrapper and `CARGO_TARGET_DIR=.codegraph/mir/target/<workspace>`. Every
  workspace unit it compiles writes `.codegraph/mir/units/<crate>-<hash>.json`
  (`-C extra-filename` names the unit) and goes on compiling, since
  dependents need its metadata. Cargo's `compiler-artifact` messages name
  every unit of the run, rebuilt or fresh, so a fresh unit's older JSON still
  counts. Units are read plain builds first, so a library's test harness adds
  only its test code (what libtest generates is never recorded: the
  harness's `main`, and the closure `#[test]` wraps each test in, whose span
  is the whole test item and would shadow the test at its lines). A
  file's graphs are replaced only when the file hashed the same before and
  after the run. A unit that did not compile is listed in `failedCrates`, and
  its files keep their earlier graphs, which no longer answer once the file
  changed. A run is `cached` when the fingerprint (every Rust file,
  manifests, the driver stamp) matches the last complete run.
- **Probe** (`src/mir/probe.rs`). One file's refresh: `cargo rustc -p <pkg>
  <target> --profile test -- --cfg codegraph_mir_probe_<nonce>` in
  `.codegraph/mir/probe-target`, in the workspace that holds the file. The
  target is picked from `cargo metadata`:
  a target rooted at the file, then the deepest target directory holding it,
  a library before binaries, tests and examples. The driver writes only that
  file's bodies and stops the compile. The nonce makes cargo rebuild the
  unit: an interrupted compile still exits successfully and would otherwise
  be fresh next time. The probe has its own build directory so a running
  sync never blocks it. A probe stores a file only when the crate holds it
  (the driver lists the file in `files`); an empty answer used to mark the
  file current with no bodies.
- **Calls** (the store's `calls` table, the `mir_calls` view). Each stored
  body's calls of project functions are rows written with the body: the
  caller, the call's own line, the target's file and definition line,
  `dispatch`. rustc's target is the implementation the types pick; a call
  through `dyn` or a generic bound is a row for the trait method and one for
  each project implementation, marked `dyn`/`generic`. A closure's calls are
  its enclosing function's. `mir_calls` marks rows from a file that changed
  since it was compiled `current = 0`.

- **Files in no cargo target** (a fixture the tests compile by hand, a
  loose script). When no package's directory holds the file, or a complete
  sync compiled every target and never met it, the probe runs the driver on
  the file as a crate root: `rustc --edition 2024 --test`, then `--crate-type
  lib`, then the same on 2021, the first that compiles. Only the standard
  library is available, so a file that needs a crate does not compile and
  gets the syntax graph with rustc's first error.
- **Store** (`src/mir/store.rs`, `.codegraph/mir/mir.db`). The layer's own
  SQLite database, not the project schema. `files(path, hash)` holds the
  content hash each file's bodies were compiled from. `bodies` holds each
  body's rustc path, its kind (`fn`, `closure`, `coroutine`), its definition
  and body spans, and its record (the driver's JSON, deflated: about 12×
  smaller). `STORE_VERSION` rebuilds it.
- **Query** (`src/mir/query.rs`). A body answers only while its file's hash
  matches (`is_current`). Names match whole trailing path segments, plus the
  `Type::method` forms of `<T as Trait>::method` and `<impl T>::method`. A
  function wins over closures that also match. A line selects the innermost
  body around it, or the function whose signature it is on. With `refresh`,
  a changed file is probed first.

## Invariants

- **A graph answers only for the file it was compiled from.** The per-file
  hash is the whole freshness story: no timestamps, no "probably fine".
- **Never the project's `target/`.** The driver is a different rustc: in the
  project's build directory it would invalidate every unit.
- **On for every cargo project, CLI-only.** `codegraph init`, `index` and
  `sync` (and the sync before a `query`) start a detached `codegraph mir sync`
  when a `Cargo.toml` sits at the project root or up to two directories below
  it (`mir::layer_enabled`); a sync with no changed input returns at once
  (`cached`). A file changed since is recompiled when `flow()` asks for it.
  A `.codegraph/mir.off` file stops the background syncs and `flow()`'s MIR
  lookups (an explicit `codegraph mir sync` removes it); `CODEGRAPH_MIR=0`
  turns the layer off everywhere. A project without a toolchain that has
  `rustc-dev` gets a `noToolchain` sync and syntax graphs.

- **rustc's calls become the index's.** After every sync, cached or failed (an older store
  still answers for the files it compiled), `CodeGraph::apply_mir_calls` reads the store's
  static calls (`dispatch` NULL) whose calling and called files both still hash as compiled,
  and per call line: the caller is the innermost Rust fn node holding the line, each target the
  fn node named like the call's last path segment within 3 lines of rustc's definition line.
  The line's call edges become exactly those targets (`resolvedBy: "rustc"`, confidence 1,
  provenance `compiler`), other non-synthesized edges there go, and its unresolved references
  to those names are settled. Calls into `#[derive]` impls and closures have no fn node and are
  skipped. An edited file is re-resolved by the name rules on sync and settled again by the
  next MIR sync that compiles it.
- **Bounded.** Sync and probe run under `utils::run_bounded`
  (`CODEGRAPH_MIR_BUDGET_MS`, default 30 min; `CODEGRAPH_MIR_PROBE_BUDGET_MS`,
  default 10 min). At the deadline the whole process group is killed, and a
  timed-out sync still stores the units that finished.
- **The driver's record is the wire format.** Blocks are compact: a block's
  id is its position, and absent fields mean null, false or empty.
  `query::expand` restores the full shape (`id`, `lines`, `test`, `kind`,
  `label`, `succ`, `cleanup`, `target`) that `flow()` builds on, plus
  `function`, `file`, `line`, `entry` and `dataflow`. A call block's `target`
  is the local function the compiler resolved: the instance for concrete
  generic arguments, else the called definition. `mir_graph()` returns the
  compact record as stored.

## Measurements (codegraph-rs, 2026-11-23, rustc-master)

Taken through codeflow's `cfg` command (since removed), which compiled with its own
driver per query before the layer and read the layer's graphs after.

| | before (codeflow's own driver) | MIR layer |
|---|---|---|
| first full build | per query, 15–19 s each | `mir sync` 53 s, 38,777 bodies, 1,321 files, 43 MB store |
| `cfg(resolve_all)` | 15–19 s | 0.37 s |
| `cfg(…, follow=1)` | 58 s | 0.73 s (`follow=2`: 2.5 s) |
| a changed file | the crate again per query | one probe, ~11 s, then every function in it |
| `#[cfg(test)]` functions | syntax only | MIR (test harness units) |
| a second sync, nothing changed | — | 0.4 s (`cached`) |
