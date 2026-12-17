# `flow()`: one function's control-flow graph

`src/flow/`, read through the SQL function `flow(path, fn_or_line[, level])` of
`codegraph sql` (`src/sql.rs`): `level` is `source` (the default), `async` or `mir`, and the
answer is the graph's JSON (`FlowGraph`, `flow/graph.rs`), e.g.
`SELECT * FROM json_each(flow('src/a.rs', 'f'), '$.blocks')`. The CLI may compile (recompile a
changed Rust file, run clang for C/C++); the Python binding never does: it answers a C/C++
function from the LLVM layer's store while the file is unchanged, else from the syntax graph.

## Sources, best first

| file | graph | from |
|---|---|---|
| `.rs` | rustc MIR | the MIR layer (`mir::query::lookup`; a changed or never-compiled file is compiled then and there, a file in no cargo target on its own) |
| `.c .h .cc .cpp .cxx .hpp .hh` | LLVM IR `-O0` | the LLVM layer's store while the file is unchanged (`llvm::stored_cfg`, `source` `LLVM IR -O0 (codegraph)`, `calls` from the store), else `crate::llvm::llvm_cfg`: clang with the file's `compile_commands.json` entry |
| `.swift` | LLVM IR `-Onone` | `crate::llvm::swift_cfg`: `swiftc -frontend -emit-irgen` with the file's module (docs/architecture/llvm.md#swift-graphs), compiled per call, once per file content per process; nothing is stored |
| `.rs`, C/C++, Swift, when the compiler gives none | syntax | `flow/syntax/` (tree-sitter), with the compiler's reason in `source` |
| `.py .pyi`, `.js .mjs .cjs .jsx`, `.ts .mts .cts .tsx` | syntax | `flow/syntax/python.rs`, `flow/syntax/js.rs` (TypeScript and TSX share the JavaScript walker); no compiler graph, `source` says so |

`FlowGraph.source` always says which (`rustc MIR (codegraph)`, `LLVM IR -O0`, `LLVM IR -O0 (codegraph)`,
`LLVM IR -Onone (swiftc -emit-irgen)`, `tree-sitter, syntax only: <why>`). A Rust name the compiler's paths do not match (`Type::method` in a
generic impl) is retried by its definition line from the index; several definitions are
`FlowError::Ambiguous` with each candidate, never a pick.

## The syntax graph (`flow/syntax/`)

One statement-level graph per function: block 0 is the exit, a block's `lines` span the
statements it covers, each branch is labelled with its source (`if c`, `elif c`, `while c`,
`for x in y`, `for x of y`, `do … while c`, `match x`/`switch x` with a `case` edge per arm and
`no case` when no arm matches everything), and a jump's edge says what it is (`return`,
`break`, `continue`, `raise`, `throw`, `never returns`, `fall off`). Nested functions, lambdas,
arrow functions and classes are not walked: each has a graph of its own.

**Swift** (`flow/syntax/swift.rs`, the fallback when swiftc gives none): `if`/`guard` (`else`
edge), `switch` (`case …`/`default`), `for`/`while`/`repeat … while` with `label:` targets,
`do`/`catch` (a dispatch block testing each `catch`, `not caught` onward without a catch-all),
`throw`, a `try` (not `try?`/`try!`) as a `throws` edge out or a `catch` edge to its `do`'s
dispatch, `fatalError`/`preconditionFailure` as `never returns`, and a one-expression body as
its `return`. Functions, initializers, computed properties (`Store.body`) and closures
(`Store.closure@26`, picked by a line inside it: a SwiftUI view's `if`s are in its builder
closures) each have a graph; names are dotted (`Type.f`, `Type::f` accepted).

**Selecting a function.** By name: `f`, `Type::f` (Rust, C++), `Class.method` or
`Class::method`, `outer.inner`, `obj.method` for an object literal's method (Python, JS/TS; a
function expression or arrow function is named by what it is bound to, an unnamed one is
`<anonymous>`, a Python lambda `<lambda>` unless assigned). A name several functions answer
to is `FlowError::Ambiguous` listing each with its line. By `LINE[:COL]`: the innermost
function around that position, so a line in a nested function or a one-line arrow picks it.

**Python and JavaScript** (`flow/syntax/jumps.rs` holds what they share): the constructs
around a statement form a stack (loops with their labels, a JS `switch`, a JS labelled
statement, a `try` body's handler, a cleanup); a jump goes to the innermost frame that takes
it. `continue` passes through a `switch`; `break label` leaves a labelled block or loop.

- **Exceptions**: inside a `try` (or a `finally`/`with` body) every statement that may raise
  (calls, attribute and item access, `await`, imports, ...) gets a block of its own with an
  `exception` edge to the handler: Python's `except` test (one edge per clause by the type it
  names, `no match` raising on), JavaScript's `catch` block. Outside, a raising statement has
  no edge; `raise`/`throw` always does.
- **`finally`** is walked once per way out that crosses it: the normal end (`finally`), and
  `finally (return)`, `finally (break)`, `finally (continue outer)`, `finally (exception)`,
  each then going where its jump goes. A Python `with` does the same with `__exit__ <items>`.
- **Calls that never return** (`sys.exit`, `os._exit`, `process.exit`, ...) end the path:
  kind `raise`, edge `never returns`.
- **Loops**: Python `while`/`for` `else` runs on `done`, never after `break`; `while True`
  and `for (;;)` have no `done` edge; a JS `for` update block is where `continue` goes; `do …
  while` runs its body before the test.
- **Simplification** (`syntax::simplify`): empty blocks the walker leaves where paths join are
  forwarded to their successor and unreached empty blocks dropped, with a worklist (a
  function of thousands of statements must not exhaust the stack); then blocks are renumbered
  in order. The Rust, C and C++ syntax graphs are not simplified.

## The source view (`flow/tidy.rs`)

A compiler graph has blocks no source spells. `tidy(graph, cleanup, level)` turns it into the
graph of the source:

- **Unwind paths** go (`FlowOptions::cleanup` keeps them: `flow(path, fn, level, 1)`).
- **`async fn`**: the state machine's dispatch switch is skipped (level `async` keeps it,
  with each `.await`'s poll and suspend).
- **What the compiler states** (MIR graphs, `facts: 1`): a switch on a drop flag (a `bool`
  drop elaboration added: no variable names it, only constants set it) is the end of a
  scope, not a branch; the `?` operator's `branch`/`from_residual` calls and a `for` loop's
  `into_iter`/`next` are hidden, their switch edges named `? returns early`, `next`, `done`;
  code a macro expanded with no line of its own sits on the macro's call line (`callsite`).
- **Without those facts** (LLVM graphs, and MIR stored before the driver wrote them): a switch
  on a line of closing braces is taken for a drop flag, a macro's line is the nearest line
  before it.
- **Macro internals**: a branch with no line of its own jumps to where its paths join (its
  post-dominator, loop back edges left out); a branch whose paths never join (the condition of
  `if matches!(..)`) stays, labelled `[tests the macro's condition]`.
- **Labels**: each branch is labelled with its source line, and with the operand it tests
  when that is less than the line (MIR gives the operand's span; rustc lowers `!c` by
  swapping the targets, so a `!` before the operand flips the edges back). LLVM keeps each
  `&&`/`||` operand its own branch; its operand is read from the leftmost column of the
  block's instructions on that line.
- **Straight-line runs** merge into one block: `calls a, b, c ×2 · <line> · return`.
  `merged_into` maps every merged-away block to the block it went into (the def-use events
  name the compiler's blocks).

## Views of one graph (`sql/flow_views.rs`)

What codeflow's `cfg()` printed beside a graph, as SQL functions over `flow()`'s graph (same
path, function and `level`/`cleanup` arguments; blocks named by the graph's ids, `exit` for
the exit):

| function | answer |
|---|---|
| `flow_text(path, fn[, level[, cleanup]])` | the graph as text (`flow/text.rs`): `B3  :120-122  <label>`, edges under it (`├─ true → B4`), `↺` on a back edge (depth-first from the entry), `← B1, B2` where paths join; labels wrap between calls |
| `flow_dominators(path, fn[, level[, cleanup]])` | each reachable block's `idom` and `dominators` (nearest first): `callgraph::CallGraph::immediate_dominators` over the blocks |
| `flow_paths(path, fn, from, to[, paths[, level[, cleanup]]])` | simple paths between two blocks (`3`, `'B3'`, `'exit'`), shortest first, one row per step; `CallGraph::paths`, stopped at its budget or the deadline (`searchStopped`) |
| `flow_defs(path, fn, var[, level[, cleanup]])` | every definition and read of `var` (`self.x`: an event on it, a part of it or all of `self`), each read with the definition lines that reach it (`from`, empty: a value from outside); `flow/defs.rs` over the MIR driver's events followed through `merged_into` |

`flow_defs` needs the MIR driver's def/use events; LLVM and syntax graphs have none and the
function says so.

## Unguarded recursion (`sql/recursion.rs`)

`unguarded_cycles(guard, ...)` reads the MIR store's bodies (no compile): a guard is named by its
last path segment; a body runs a guard first when a call to one (or to a body that does)
comes before its first branch (to a fixed point). A call is unguarded when a depth-first walk
from the entry over normal edges reaches it before a guard; a closure or coroutine is called
from its parent unless the parent calls a guard anywhere (the closure handed to
`ensure_sufficient_stack`). The cycles are `CallGraph::cycles` over the unguarded calls, a
`dyn`/generic call counted for each listed implementation. Each member says whether its file is
current and `sharedName` when several bodies have its name (the driver names a nested item like
its parent, as `#[tokio::test]` expands), where the cycle can be the names', not the code's.

## What the MIR driver records for this

Per call: the target as rustc resolves it in the caller's typing environment
(`Instance::try_resolve`, `TypingEnv::post_analysis`): the implementation when the types
decide it, else the trait method with the project's implementations (`impls`, at most 64) and
`dispatch: dyn|generic`. `FlowGraph.calls` lists them in first-call order; the `mir_calls` view holds the same
targets for every body (a dispatched call once per listed implementation).
