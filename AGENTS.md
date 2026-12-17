## CodeGraph

This project has a codegraph index (`.codegraph/`). Ask it structural questions with SQL:

```bash
codegraph sql "SELECT caller, caller_file, line FROM calls WHERE callee = 'resolve_all'"
codegraph sql "SELECT file_text(file_path, start_line, end_line) FROM nodes WHERE name = 'flow' AND kind = 'function'"
codegraph sql "SELECT * FROM json_each(flow('src/flow/mod.rs', 'flow'), '$.blocks')"
```

- Tables `nodes`, `edges`, `files`, `unresolved_refs`; views `calls`, `mir_calls` (rustc's call targets),
  `mir_bodies`, `llvm_calls` (clang's call targets for C/C++: `target_path` NULL = outside the project,
  `dispatch = 'indirect'` = through a pointer or vtable), `llvm_bodies`, `llvm_units`, `scip_refs` (what an installed SCIP indexer such as rust-analyzer resolved); functions `file_text()`,
  `flow()`, `mir_graph()`. `PRAGMA table_info(<table>)` lists columns.
- One function's graph: `flow_text(path, fn)` reads like the code (`B3 :120 if …`, `↺` loops, `← B1, B2` joins);
  `flow_paths(path, fn, 'B0', 'exit')`, `flow_dominators(path, fn)`, `flow_defs(path, fn, 'var')` (where a Rust
  variable's value comes from at each read). Recursion no stack guard bounds:
  `unguarded_cycles('ensure_sufficient_stack')`.
- `query` syncs the index before it reads, so answers match the files on disk.
- Real callers only: `calls WHERE synthesized_by IS NULL` (synthesized rows include trait → impl edges). A Rust fn
  passed by name (`map_err(db_error)`) is a `references` edge. Rust tests: `nodes.decorators LIKE '%"test"%'`.
- Use it instead of grep for definitions, callers, callees, call chains (`WITH RECURSIVE`) and control flow;
  grep is for strings, log messages and config keys.
