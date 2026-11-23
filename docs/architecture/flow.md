# `flow()`: one function's control-flow graph

`src/flow/`, read through the SQL function `flow(path, fn_or_line[, level])` of
`codegraph query` (`src/sql.rs`): `level` is `source` (the default), `async` or `mir`, and the
answer is the graph's JSON (`FlowGraph`, `flow/graph.rs`), e.g.
`SELECT * FROM json_each(flow('src/a.rs', 'f'), '$.blocks')`. The CLI may compile (recompile a
changed Rust file, run clang for C/C++); the Python binding never does, and answers a C/C++
file from the syntax graph.

## Sources, best first

| file | graph | from |
|---|---|---|
| `.rs` | rustc MIR | the MIR layer (`mir::query::lookup`; a changed or never-compiled file is compiled then and there, a file in no cargo target on its own) |
| `.c .h .cc .cpp .cxx .hpp .hh` | LLVM IR `-O0` | `crate::llvm::llvm_cfg`: clang with the file's `compile_commands.json` entry |
| any of these, when the compiler gives none | syntax | `flow/syntax/` (tree-sitter), with the compiler's reason in `source` |

`FlowGraph.source` always says which (`rustc MIR (codegraph)`, `LLVM IR -O0`, `tree-sitter,
syntax only: <why>`). A Rust name the compiler's paths do not match (`Type::method` in a
generic impl) is retried by its definition line from the index; several definitions are
`FlowError::Ambiguous` with each candidate, never a pick.

## The source view (`flow/tidy.rs`)

A compiler graph has blocks no source spells. `tidy(graph, cleanup, level)` turns it into the
graph of the source:

- **Unwind paths** go (`FlowOptions::cleanup` keeps them; `flow()` never sets it).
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

## What the MIR driver records for this

Per call: the target as rustc resolves it in the caller's typing environment
(`Instance::try_resolve`, `TypingEnv::post_analysis`): the implementation when the types
decide it, else the trait method with the project's implementations (`impls`, at most 64) and
`dispatch: dyn|generic`. `FlowGraph.calls` lists them in first-call order; the `mir_calls` view holds the same
targets for every body (a dispatched call once per listed implementation).
