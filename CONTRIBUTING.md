# Contributing to codegraph-rs

codegraph-rs builds a tree-sitter symbol/call/reference graph of a workspace
plus rustc's MIR and LLVM IR facts, stores it in SQLite, and answers read-only
SQL over it: the `codegraph` CLI (`init`, `index`, `sync`, `query`) and Python
bindings (`codegraph_rs`). `CLAUDE.md` is the full rulebook: one short rule
per invariant, under the subsystem that owns the code. Read the section for
the area you change before you change it.

## Layout

- **`codegraph-rs`** (repo root, lib name `codegraph`, edition 2024):
  extraction, SQLite storage (`src/db/`), resolution, the MIR layer
  (`src/mir/`), flow graphs (`src/flow/`, `src/llvm/`), the SQL surface
  (`src/sql.rs`) and the CLI (`src/bin/codegraph.rs`).
- **`mir-driver/main.rs`**: the rustc driver the MIR layer builds per toolchain.
- **`python/`**: the `codegraph_rs` bindings (maturin, abi3, CPython ≥ 3.9).
- **`docs/architecture/*.md`**: design detail per subsystem.
  **`docs/evidence.md`**: measurements and incidents behind the rules.

## Build, test, lint

CI (`.github/workflows/ci.yml`) runs these four commands. A change must pass all of them:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings   # one warning fails CI
cargo build --workspace
cargo test --workspace
```

- Format with rustc-master: `cargo +rustc-master fmt --all`.
- Faster local loops: `cargo test -p codegraph-rs --lib`,
  `cargo test --test <file>`, `cargo build --bin codegraph`.
- Tests use real files (`tempfile`), real SQLite and spawned binaries. Do not
  use mocks.
- `lefthook.yml` runs the format check and a staged-secret scan before each
  commit.

### Python bindings

```bash
cd python
RUSTUP_TOOLCHAIN=stable maturin develop --release        # into the active venv
RUSTUP_TOOLCHAIN=stable maturin build --release -o dist   # abi3 wheel
```

Rebuild the bindings after you pull: an old wheel answers with an old schema
and old views.

## Rules that changes most often break

- **The SQL surface and JSON output are API.** Table and column names, the
  views and functions of `src/sql.rs`, `codegraph query --json` (camelCase)
  and `flow()`'s graph JSON are what agents write queries against. Adding a
  column or an optional field is fine; renaming or removing one is a breaking
  change.
- **PHP never resolves by name guess.** A PHP call resolves through `use`
  statements, the receiver's type, or PHP's function rules, or not at all.
  There are no Eloquent semantics: a call a class does not declare resolves
  to nothing.
- **Name guesses for other languages live in one table**
  (`name_matcher/guess.rs`). Change a row only with a fresh run of
  `tools/resolution-precision/`.
- **Every `git` subprocess goes through `git_env::git()`**, never
  `Command::new("git")`.

## Adding a rule to `CLAUDE.md`

Write a 1–4 line bullet in the owning section, with a bold lead that states the
rule and a code pointer. Put its evidence in `docs/evidence.md` under the same
heading and link it as `evidence: docs/evidence.md#…`.

## Commits and pull requests

- Use conventional commits: `type(scope): summary`, for example
  `fix(sql): …`, `feat(resolution): …`, `docs: …`. The body says why.
- Keep each commit to one change. Branch from `master`.
- Before you open a PR, run the four CI commands above.

## Reporting issues

Use the issue templates: bug report, feature request, or language support.
Include `codegraph --version`, the interface you used (CLI or Python), and
the smallest code sample that shows the problem.
