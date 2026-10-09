# resolution-precision

Measures how often codegraph's call edges point where a compiler says they
should, per language and per resolution strategy. The oracle is a SCIP index
written by the language's own indexer; for each `calls` edge the callee token
at the edge's site is looked up in SCIP and its definition compared with the
edge's target node. Unresolved call references are checked the same way, to
count the ones the oracle resolves inside the project (missed edges).

```sh
cargo build --release --bin codegraph
python3 tools/resolution-precision/precision.py run --bin target/release/codegraph \
    --lang typescript --src ~/src/some-ts-project --name some-ts-project --work /tmp/cg-precision
python3 tools/resolution-precision/precision.py report /tmp/cg-precision/*
```

`run` copies the git-tracked files of `--src` into `<work>/<name>/src`
(`node_modules` directories are symlinked, never copied), indexes the copy
with `codegraph init` under a scratch `CODEGRAPH_HOME` (no daemon, atlas,
dependency shards, history or compiler layer), runs the oracle in the copy,
and writes `edges.jsonl` (one verdict per edge or unresolved reference) and
`summary.json`. `--reuse` judges an existing copy again; `report` prints the
tables for several runs.

## Oracles

| `--lang` | default command | install |
|---|---|---|
| rust | `rust-analyzer scip . --output {out}` | rustup component |
| typescript | `scip-typescript index --output {out}` | `npm i @sourcegraph/scip-typescript` |
| python | `scip-python index . --project-name corpus --project-version 0 --output {out}` | `npm i @sourcegraph/scip-python` |
| go | `scip-go --output {out}` | `go install github.com/scip-code/scip-go/cmd/scip-go@latest` |

`--oracle '<command>'` replaces the default (`{out}` is the SCIP path); it
runs with a shell in the copy, so set-up steps can precede the indexer:

- Rust features: `rust-analyzer scip . --config-path ra.json --output {out}`
  with `{"cargo": {"features": "all"}}`; files of disabled features are
  otherwise "not in the SCIP index".
- TypeScript workspaces: `bun install --ignore-scripts; scip-typescript index
  packages/a packages/b --output {out}` (the types of missing dependencies
  are `any`, and their call sites go unjudged).
- Python: pyright needs the project's dependencies, but not the project
  itself, in an interpreter it supports (scip-python's pyright stops at 3.12):
  `printf '%s' '{"venvPath": "/venvs", "venv": "deps-only", "extraPaths": ["lib"]}'
  > pyrightconfig.json; scip-python index ...`. An installed copy of the
  project makes every in-project call look external.

## Verdicts

The callee token is the first SCIP reference occurrence named like the
reference's last segment at/after the edge's position whose next character
opens a call (`(`, `::`, `<`, `?.`, `!`, a template), on the edge's line or
the caller's next lines (24 at most).

- **correct**: the oracle's definition is in the target's file, named like it,
  inside its span (or up to two lines above it: `const f =\n (x) => …`); a
  class target for a constructor and a constructor target for its class count.
- **dispatch**: SCIP relates the two symbols (implementation/override).
- **abstract**: the oracle names an interface/trait method and the target is
  a same-named method SCIP does not relate to it.
- **wrong**: another definition in the project, or a project item without a
  definition site (macro-generated, derived) while the target is defined as
  something else.
- **external**: the oracle's symbol has no definition in the project
  (standard library, a dependency).
- **receiver** / **receiver-wrong**: the edge targets the receiver of a
  method call (`Store.get()` -> `Store`); judged on the receiver's token and
  kept out of the precision.
- **unjudged**: no call-shaped occurrence at the site (macro bodies, untyped
  receivers, generated code), a local or project item the oracle has no
  definition for, an edge without a column (synthesized edges), or a file
  the oracle did not index.

Paths are compared after resolving symlinks: codegraph may index a file
through a symlinked directory that the oracle indexes at its real path.

Precision is correct / (correct + dispatch + abstract + wrong + external),
with a Wilson 95% interval; "+dispatch" counts dispatch as correct.
Strategies are `resolvedBy@confidence`: the resolver records no finer
strategy name, and each hand-picked confidence marks one code path (see the
report this was written for).

Unjudged sites are not a random sample: they are the sites a type checker
could not type either, so a strategy's precision on them may be lower.
