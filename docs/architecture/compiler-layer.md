# Compiler layer (rust-analyzer SCIP)

`src/compiler/`: rust-analyzer's answers laid over the Rust graph. Opt-in and
CLI-only — `codegraph compiler-sync [--force|--cached|--background]` or
`codegraph index --compiler` turn it on (`project_metadata.compiler_layer`);
never MCP, the watcher or the prompt hook.

**Run** (`run.rs`): `rust-analyzer scip` (`CODEGRAPH_RUST_ANALYZER`, else
PATH) outside the index lock, process group killed at
`CODEGRAPH_COMPILER_BUDGET_MS` (10 min). Output in `.codegraph/compiler/`
(`index.scip`, `state.json`, log), replaced only by a successful run; cached
per fingerprint (Rust sources + manifests + tool version + the optional
`.codegraph/compiler/rust-analyzer.json` passed as `--config-path`, e.g.
`{"cargo": {"features": "all"}}`). `state.json` keeps each file's hash at run
time: a document applies only while its file is unchanged, so edits degrade
per file. Missing tool, failure or timeout = today's graph plus a CLI notice.
Hand-rolled protobuf reader (`scip.rs`), no new dependency.

**Apply** (`apply.rs`, `map.rs`; budget `CODEGRAPH_COMPILER_APPLY_BUDGET_MS`,
one transaction): definitions map to nodes by file + name + innermost range;
each tree-sitter edge / unresolved ref / external edge is matched to its
occurrence: the first one named as its last segment at/after the claim's
position on its line — a `recv.m()` claim instead the first *called* `.m`
within 24 lines, past the receiver's own `.m(` calls. Same node → `provenance
= 'scip'`, `metadata.compiler = confirmed`; other node → **corrected**
(compiler wins, `treeSitterTarget` kept); std / dependency / derive-generated
/ local → **refuted**: the edge goes back to `unresolved_refs` (or becomes an
external edge when the shard holds the item). `imports` edges and heuristic
edges are not judged; a fn-local item (RA: `local N`) inside the source's span
counts as confirmed.

Unclaimed occurrences become `compilerOnly` edges (calls, instantiates,
type/variant references, `impl … for` → `implements`; never fields, modules,
`use` items, comments, path qualifiers) — dropped, never restored, on
re-extraction (`reconcile.rs`, `restore_external_edges`).

Dependency symbols (`<pkg> <ver> mod/path/impl#[T]m().`) map to the shard of
exactly that version by name + owner + module-path file (`deps.rs`).

`impl` members give trait-method → impl dispatch edges (`interface-impl`,
`compilerVerified`; wrong heuristic ones removed only when RA says what the
impl implements). Items a macro invocation generates get nodes
(`compiler_symbols.generated = 1`, `contains` from the invoking scope).
Symbols are per crate: several definitions pick the same file, then the same
directory; a file mounted in two crates is matched by the path below its
modules; workspace packages are keyed by name + version (a `[patch]` stand-in
may share a dependency's name).

**Keeping it fresh**: `index` that re-extracted files re-applies the cached
index; `index`/`sync` start a detached `compiler-sync` when the sources moved
on (a `sync` never applies inline — its changed files are exactly the stale
ones). `CODEGRAPH_COMPILER=0` turns the layer off.

**Known gaps** (measurements: docs/evidence.md#compiler-layer): `#[path]` test
modules (`tests/x/fixture.rs` is not a module of `tests/x.rs` in the layout);
receivers typed through pin projections or structs declared inside macro calls
(tokio's `try_io`/ `async_io`); dependency methods on dropped receivers
(`tokio_test` `Spawn::enter`, `bytes::BufMut`); an inherent method of a
foreign type beside a project trait impl of the same name (reqwest
`Url::as_str`); in `cfg(loom)` files the module tree still reads the default
build.
