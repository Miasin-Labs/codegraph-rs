# Dependency API lookup

Status: the names-only step is built (`dependency_api(crate[, name_pattern])`, `src/sql/dependency_api.rs`). The typed index in the proposal below is not.

## What exists today (file:line)

- **Extraction never reads a dependency.** The default ignore list drops
  `vendor/`, `node_modules/` and friends (`src/extraction/orchestrator/ignore.rs:19,70`);
  `codegraph.json` `includeIgnored` is the only way in (`orchestrator/git.rs:77,236`).
  The cargo registry and git checkouts are not walked by extraction at all.
- **The dependency scan reads sources, for names only.** `rust_deps::prepare`
  (`src/resolution/rust_deps/mod.rs:114`) runs when `IndexOptions::dependency_scan`
  is set (`src/codegraph.rs:496-500`; CLI `init`/`index`/`sync` and the sync
  before `query`: `bin/codegraph/index/lifecycle.rs:112,183,212`, `index/query.rs:73`).
  It locates each `Cargo.lock` crate (`sources.rs`: vendored, `$CARGO_HOME/registry/src/*`,
  git checkouts) and writes one text artifact per crate version.
- **The artifact holds method names only.** `store.rs:1-20`: a `codegraph-crate-api 1`
  header, `crate`, `reexport` lines, then sorted method names. No owner type, no
  signature, no file or line. `scan.rs` (`collect_methods`, `add_name`, ~line 150-200)
  discards everything but the name.
- **Nothing reads it but name refusal.** `rust_deps::load` (`mod.rs:169`) feeds
  `resolver/context/metadata.rs:38` and `resolver/snapshot.rs:191`, to refuse a
  same-named project method on an unknown receiver.
- **No SQL surface.** `register_functions` (`src/sql.rs:441-490`) registers
  `mir_graph`, `file_text`, `flow`, `complexity`, `disk_hash`; the callgraph and
  `co_change` modules add the rest. No table or function exposes the artifacts.

## Measured (scratch copy of this worktree's `src/` and `Cargo.*`, `codegraph init`)

- `dependency API: 78 crates (0 cached, 78 built, 0 not on this machine, 0 deferred)`;
  index of 421 files in 5.5 s.
- `SELECT COUNT(*) FROM nodes WHERE file_path LIKE '%registry%' OR file_path LIKE
  '%vendor/%' OR file_path LIKE '%.cargo%'` returns 0 dependency rows (the rows it
  matches in a `LIKE '%registry%'` probe are this project's own
  `callback_synthesizer/object_registry.rs`).
- The artifact for `tree-sitter 0.25.10` is 164 lines: method names such as
  `abi_version`, `advance`, `byte_range`, with no owner. An agent cannot ask
  "which methods does `Parser` of crate `tree-sitter` have" in SQL. It can only ask
  whether a name exists somewhere in a crate.

## Proposed change

1. **Scanner v3** (`scan.rs`): record, per method, its owner (the impl's
   self type's last path segment, or the trait for a trait item or trait impl),
   trait (if any), name, line, and the signature (the `function_item` text up to
   its body, whitespace collapsed).
2. **Store format 2** (`store.rs`): one `item` line per method, tab-separated
   `owner, trait, name, line, signature`. The method-name list is derived from
   it, so `RustDependencyApi` and name refusal stay as they are. Format and
   generator bumps make every v1 artifact rebuild, never read.
3. **Read path** (`mod.rs`): `lookup_with(project_root, env, crate, owner)` reads
   the locked version's artifact and its re-exports (two hops, as `load_with`
   does). It never builds; a missing artifact is an error, not an empty list.
4. **SQL function** (new `src/sql/dependency_api.rs`, registered beside
   `co_change`): `dependency_api(crate, type)` returns a JSON array of
   `{method, trait, signature, file, line}`, read with `json_each` like `flow()`.
   A new function is not a rename, so it breaks nothing. `CLAUDE.md` and
   `docs/architecture/resolution.md` gain its line in the SQL surface list.
5. **Versions**: the artifact is keyed by name, version (and commit for git), so a
   bumped `Cargo.lock` asks for the pinned version's file, never an older one.

## Tests (no mocks, no real `~/.cargo`)

- Scanner: a fixture crate with an inherent impl, a trait impl, a generic impl
  `impl<T> Foo<T>`, a `pub trait` default method and a `pub(crate)` method.
- Store: round trip of the format-2 lines; a v1 file is rejected.
- SQL: `DepsEnv` pointed at a tempdir `cargo_home` with a fixture registry, a
  fixture `Cargo.lock`, then `codegraph query` on a fixture index.

## Risks and open numbers

- The bump rebuilds every artifact on a machine. Here 78 crates build in one
  index run; the prime-agent lock and the 3,138 cached artifacts under
  `~/.codegraph/deps/crates` must be re-measured against the 20 s budget
  (`CODEGRAPH_RUST_DEPS_BUDGET_MS`), or name refusal loses coverage mid-rebuild.
- Macro-generated methods stay unseen (as now). Signatures are text, not types.
- Size estimate: about 250 lines of code and tests across three modules. Over
  the budget that justified building it now, so it is left for its own change.

## The names-only step (built)

`dependency_api(crate[, name_pattern])` reads what the scan already stores and
changes no format: it finds each locked version of `crate` in `Cargo.lock`
(`Lock::packages_named`), loads its existing `codegraph-crate-api 1` artifact
through `store::read` (`rust_deps::locked_methods`), and answers a JSON array of
`{crate, version, name, cached}` rows. It never scans or writes: a version with no
cached artifact is one row with a NULL name and `cached: false`. The pattern is a
`LIKE` matcher without `ESCAPE` (`like()`, ASCII case folding), because the names
are not in a table SQLite can match. Its limit is the one above: a name says a
method exists at that version, not which type owns it or what it takes. The typed
version (items 1-3) is the follow-up, and it needs the scanner bump.
