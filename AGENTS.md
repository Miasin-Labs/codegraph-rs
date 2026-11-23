## CodeGraph

This project has a codegraph index (`.codegraph/`). Ask it structural questions with SQL:

```bash
codegraph query "SELECT caller, caller_file, line FROM calls WHERE callee = 'resolve_all'"
codegraph query "SELECT file_text(file_path, start_line, end_line) FROM nodes WHERE name = 'flow' AND kind = 'function'"
codegraph query "SELECT * FROM json_each(flow('src/flow/mod.rs', 'flow'), '$.blocks')"
```

- Tables `nodes`, `edges`, `files`, `unresolved_refs`; views `calls`, `mir_calls` (rustc's call targets),
  `mir_bodies`, `llvm_calls` (clang's call targets for C/C++: `target_path` NULL = outside the project,
  `dispatch = 'indirect'` = through a pointer or vtable), `llvm_bodies`, `llvm_units`; functions `file_text()`,
  `flow()`, `mir_graph()`. `PRAGMA table_info(<table>)` lists columns.
- `query` syncs the index before it reads, so answers match the files on disk.
- Use it instead of grep for definitions, callers, callees, call chains (`WITH RECURSIVE`) and control flow;
  grep is for strings, log messages and config keys.
