# SCIP layer

What a language's own semantic indexer resolved, used where the name rules guess. Rules:
CLAUDE.md "SCIP layer"; measurements: docs/evidence.md#scip-layer.

## Pieces

- `scip::INDEXERS`: per language the program, its arguments before `--output <file>`, and the
  root files that say the project is in that language (`Cargo.toml` for `rust-analyzer scip .`,
  `tsconfig.json`/`package.json` for `scip-typescript index`, `pyproject.toml`/`setup.py`/
  `requirements.txt` for `scip-python index .`, `go.mod` for `scip-go`). An indexer runs only
  when its program is on `PATH`; nothing is linked or downloaded.
- `scip::sync`: under `.codegraph/scip/sync.lock`, hash the index's files of those languages;
  when the hashes and the indexers found equal the stored fingerprint, return `cached`. Else
  run each indexer at the root (bounded, `CODEGRAPH_SCIP_BUDGET_MS`, default 30 min; output and
  log in `.codegraph/scip/`), read its index (`scip::proto`, a hand-written protobuf reader of
  the fields used), and replace that language's rows. A file changed while the indexer ran is
  not stored. The fingerprint is written only when every indexer succeeded.
- `scip::store` (`.codegraph/scip/scip.db`): `files(path, hash, language)`, `defs(symbol, path,
  line)` and `refs(path, line, symbol)`, for callable symbols only (a SCIP descriptor ending in
  `().`); the `scip_refs` view joins them, with `current`.
- `CodeGraph::apply_scip_calls`, run at the end of every `scip sync`: each reference whose file
  and definition's file still hash as indexed settles, on its line, a call the index recorded by
  that name (an edge or an unresolved reference): the function node named so within 3 lines of
  the definition becomes the target (`resolvedBy: "scip"`, provenance `compiler`), other
  non-compiler edges of that name on the line go. A reference that is no call (`let f = g;`)
  adds nothing, and a line rustc settled is left to rustc.

## Why by name

SCIP records references, not calls: a type, a function passed by value and a call look alike.
The index's own call references say which names on a line are calls; SCIP says what they are.
rustc's MIR (docs/architecture/mir-layer.md) records calls, so it settles whole lines.
