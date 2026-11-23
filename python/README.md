# codegraph-rs (Python bindings)

In-process, read-only SQL over a project's codegraph index: the same tables,
views and functions as `codegraph query`.

```python
import codegraph_rs as cg
rows = cg.query("/path/to/repo", "SELECT caller, caller_file, line FROM calls WHERE callee = 'spawn'")
for row in rows:
    print(row["caller_file"], row["line"], row["caller"])
rows.columns, rows.truncated, rows.timed_out
```

`path` may be anywhere inside the project; the nearest `.codegraph/` at or
above it is read. Build the index with `codegraph init` first.

## Build

```bash
cd python
maturin develop --release         # into the active venv
maturin build --release -o dist    # abi3 wheel (CPython >= 3.9)
```
