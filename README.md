# CodeGraph

A project's code graph, read with SQL. `codegraph` parses a codebase with
tree-sitter, resolves calls, references, imports and inheritance into a graph
of symbols, edges and files stored in SQLite (`.codegraph/`), adds rustc's own
facts for Rust (MIR control-flow graphs and call targets) and clang's LLVM IR
facts for C/C++ (the same), and answers read-only SQL over all of it. Extraction is
deterministic: derived from the syntax tree and the compilers, never
summarized by a model.

## Commands

```bash
codegraph init [path]        # create .codegraph/ and build the index
codegraph index [path]       # rebuild the index (--force: from scratch)
codegraph sync [path]        # update the index for changed files
codegraph query "<SQL>"      # one read-only statement; syncs the index first
                             # (--json, --limit N, --timeout S, --no-sync, -p PATH)
```

### Git worktrees

A linked git worktree (`git worktree add`, nested in the checkout or not) needs no
`codegraph init`. Its first `query`, `sync` or bare `index` seeds an index from the main
checkout's (SQLite's online backup, so the main index is only read), then syncs: only the
files whose content differs are re-read (a worktree of a 120,000-line repository with three
changed files: a copy and three files, not a full index). The index lives in git's
per-worktree admin directory (`<repo>/.git/worktrees/<name>/codegraph/`), so nothing appears
in `git status` and `git worktree remove` deletes it with the worktree. Results describe the
worktree's own files: a function added there is found at its real line, a deleted file has no
symbols, `file_text` reads the worktree. A worktree never compiles: the MIR and LLVM views
read the main checkout's stores (`current = 0` for a file the worktree changed), and
`flow()` of a changed file answers the syntax graph, its `source` saying so. If the main
checkout has no index there is nothing to seed from: run `codegraph init` there. `codegraph
init` in a worktree still builds a full private `.codegraph/` (with its own compiler
layers) that is used instead.

```sql
-- who calls resolve_all
SELECT caller, caller_file, line FROM calls WHERE callee = 'resolve_all';
-- callers up to 3 levels
WITH RECURSIVE up(id, depth) AS (
  SELECT id, 0 FROM nodes WHERE name = 'resolve_all'
  UNION SELECT caller_id, depth + 1 FROM calls JOIN up ON callee_id = up.id WHERE depth < 3)
SELECT DISTINCT n.name, n.file_path, n.start_line, depth FROM up JOIN nodes n ON n.id = up.id;
-- a function's code and every path through it
SELECT file_text(file_path, start_line, end_line) FROM nodes WHERE name = 'flow' AND kind = 'function';
SELECT json_extract(b.value, '$.label'), json_extract(b.value, '$.succ')
FROM json_each(flow('src/flow/mod.rs', 'flow'), '$.blocks') b;
```

Tables: `nodes`, `edges`, `files`, `unresolved_refs`, `nodes_fts` (FTS5 over
names, signatures and doctext segments). Views: `calls` (both ends of every call
edge), `mir_calls` (calls rustc resolved, `dispatch` = `dyn`/`generic` when one
call may run several implementations), `mir_bodies` (rustc's graph of every
function, closure and async block), `llvm_bodies` (clang's LLVM IR graph of
every C/C++ function the project defines, headers included), `llvm_calls`
(every call those functions make: `target_path`/`target_line` the project
function it lands on, NULL for libc or a dependency, `dispatch = 'indirect'`
for a call through a pointer or a virtual slot) and `llvm_units` (each
translation unit, `ok` and its first error); `current = 0` marks a file
changed since it was compiled. `stale_files` (`path`, `reason`: `changed` when the
disk no longer hashes to the index's `files.content_hash`, `missing` when the file
cannot be read; `SELECT * FROM stale_files WHERE path = ?` asks whether a view is out of
date). Functions: `file_text(path[, first, last])`, `file_lines(path[, first, last])`
(the same lines as `N<TAB>text`, numbered as an agent's read tool prints them),
`flow(path, function_or_line[, level])` (a control-flow graph as JSON: rustc
MIR for Rust, LLVM IR for C/C++, else the syntax graph), `mir_graph(blob)`, and
the whole-graph functions below.
A statement stops at its row budget (`truncated`) or deadline (`timedOut`);
nothing can be written or attached.

Whole-graph functions answer what a recursive query cannot in bounded work.
Each returns a JSON array, read with `json_each`; ids are `nodes.id`:

```sql
-- functions that call each other (cycle number, size, then the symbol)
SELECT json_extract(value, '$.cycle'), json_extract(value, '$.name'), json_extract(value, '$.file')
FROM json_each(call_cycles());
-- the 20 functions most called into (PageRank over call edges)
SELECT json_extract(value, '$.name'), json_extract(value, '$.rank') FROM json_each(call_rank(20));
-- the 3 shortest call paths from main to resolve_all, at most 8 calls long
SELECT json_extract(value, '$.path'), json_extract(value, '$.step'), json_extract(value, '$.name')
FROM json_each(call_paths((SELECT id FROM nodes WHERE name = 'main'),
                          (SELECT id FROM nodes WHERE name = 'resolve_all'), 3, 8));
-- what every call path from main to resolve_all passes through, main first
SELECT json_extract(value, '$.name')
FROM json_each(call_dominators((SELECT id FROM nodes WHERE name = 'main'),
                               (SELECT id FROM nodes WHERE name = 'resolve_all')));
-- files that changed in the same commit at least 5 times (from git history)
SELECT json_extract(value, '$.a'), json_extract(value, '$.b'), json_extract(value, '$.confidence')
FROM json_each(co_change(5));
-- a function's cyclomatic complexity, counted on its flow() graph
SELECT json_extract(complexity('src/sql.rs', 'query'), '$.cyclomatic');
-- does the pinned serde_json define a method named as_str? (names only)
SELECT json_extract(value, '$.version'), json_extract(value, '$.cached')
FROM json_each(dependency_api('serde_json', 'as_str'));
```

`call_cycles()`, `call_rank([rows])`, `call_dominators(root_id[, node_id])` (one
argument: every function the root reaches with its immediate `dominator`),
`call_paths(from_id, to_id[, paths[, max_calls]])`, `co_change([min_together[,
commits]])` (a commit touching more than 40 files is skipped) and
`complexity(path, function_or_line)`, and `dependency_api(crate[, name_pattern])`:
the method names each locked version of a dependency defines (one row per name,
`cached` false for a version whose artifact the dependency scan has not built;
`%` and `_` match as in `LIKE`).

Python: `codegraph_rs.query(path, sql)` runs the same queries in process
(`python/`).

Project-specific discovery rules live in an optional `codegraph.json` at the
project root. Patterns use gitignore syntax; extension mappings override the
built-in detector:

```json
{
  "extensions": { ".inc": "php", ".component": "typescript" },
  "includeIgnored": ["vendor/embedded-repo/**"],
  "include": ["generated/api/**"],
  "exclude": ["fixtures/**", "dist/**"]
}
```

## Build and test

```bash
cargo build --release      # target/release/codegraph
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

The MIR layer needs a nightly toolchain with the `rustc-dev` component
(`CODEGRAPH_MIR_TOOLCHAIN`, else `rustc-master` or `nightly`); `CODEGRAPH_MIR=0`
turns it off. The LLVM layer needs `clang`, `llvm-cxxfilt` and a
`compile_commands.json` (at the root or in `build*/`; a CMake or Meson project
without one is configured into `.codegraph/llvm/`); `CODEGRAPH_LLVM=0` turns it
off, `CODEGRAPH_LLVM_JOBS` and `CODEGRAPH_LLVM_BUDGET_MS` bound it.

## Supported languages

The indexer recognizes TypeScript, JavaScript, TSX, JSX, ArkTS, Python, Go,
Rust, Java, C, C++, C#, Razor/Blazor, PHP, Ruby, Swift, Kotlin, Dart, Svelte,
Vue, Astro, Liquid, Pascal/Delphi, Scala, Lua, Luau, Objective-C, R, Solidity,
Vyper, Move, Cairo, Sway, Fe, Nix, Salesforce Apex, Bash, HTML, Visualforce,
Aura, YAML, Twig, XML, properties files, CFML, CFScript, embedded CFQuery,
COBOL/copybooks, VB.NET, Erlang/OTP resources, and Terraform/OpenTofu.

Metal (`.metal`) and CUDA (`.cu`, `.cuh`) use the C++ extractor after
line-preserving syntax preprocessing. Razor, Astro, Svelte, Vue, Liquid, and
CFML use dedicated wrappers for their embedded languages. Terraform and
OpenTofu share the HCL grammar and one `terraform` graph language ID.
