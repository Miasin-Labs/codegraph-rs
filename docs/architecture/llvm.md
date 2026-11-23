# LLVM IR: C/C++ control-flow graphs and Rust recursion

`src/llvm/`, CLI `codegraph llvm show|recursion`. CLI-only, never MCP, the
watcher or the hook: both compile.

## A C/C++ function's graph (`llvm_cfg`)

1. **The compile command** (`compile.rs::compile_command`). The nearest
   `compile_commands.json` in the file's directory or an ancestor, or in a
   `build*/` directory there (sorted). Entries are keyed by their resolved
   path (`directory` + `file`); a database is re-read when its mtime moves.
   `arguments` wins over `command` (split with `shlex`).
   - **Compiler launchers.** Meson writes `"command": "sccache c++ …"`
     (CMake's `*_COMPILER_LAUNCHER` does the same in some generators).
     argv[0] was the launcher, so `c++` stayed among the flags and clang read
     it as an input file: `clang++: error: no such file or directory: 'c++'`
     (every Waybar file). Leading `ccache`, `sccache`, `distcc`, `icecc` and
     `buildcache` words are dropped when the database is read; the compiler
     after them decides C vs C++ too.
   - **The Linux kernel** has no database until `make
     compile_commands.json`. For a built file (`.<stem>.o.cmd` next to it) in
     a tree with `Kbuild` and `scripts/clang-tools/gen_compile_commands.py`,
     the script runs once (bounded, 600 s) and writes it.
2. **The IR** (`compile.rs::emit_ir`). `clang`/`clang++` (by extension or a
   `++` compiler) with the command's flags minus the compiler, the source,
   outputs (`-o -MF -MT -MQ` and their values, `-c -MD -MMD -MP`), `-O*`,
   `-g*`, `-W*`, `-pedantic*`, `-flto*`, `-fsanitize*`, `-fprofile*`; then `-w
   -Qunused-arguments -fno-color-diagnostics -O0 -g -fno-discard-value-names
   -S -emit-llvm -o -`. Flags clang names as unknown or unsupported (a
   GCC-built project) are dropped and the file compiled again, three
   attempts in all. A failure is one line: clang's first `error` line.
   Output goes to anonymous files, never a pipe nobody reads.
3. **The function** (`ir.rs::select`). By name: the first `define` whose
   demangled name (`llvm-cxxfilt`, `_Z…` names only), without its parameter
   list and `[abi:…]` tags, is the name or ends in `::name`, or whose symbol
   is the name. By line: the functions whose `DISubprogram` is in this file
   and whose span (the subprogram's line to the last line its instructions
   carry) holds the line; the innermost (latest start) wins, so a lambda's
   line is the lambda.
4. **The graph** (`ir.rs::Builder`). One block per basic block, in IR
   order, ids `0..n`, then an `exit` block `n` (the raw graph does not use
   `flow::EXIT`; the view renumbers). A block's `lines` are the min and max
   of its instructions' `DILocation` lines; code inlined from a header
   counts at the end of its `inlinedAt` chain (the call site). Calls are
   `steps` (`call ns::f(..)`, `call (indirect)(..)`), without `llvm.*`
   intrinsics and `__cxa_begin_catch`/`end_catch`/`rethrow`/`free_exception`.
   Terminators: `br i1` → `switch` with `true`/`false` edges and `test`
   `[line, col, line, 0]`, the column of the leftmost instruction on the
   branch's line (in a macro the branch carries the macro body's column,
   the operand the argument's); `br` → `goto`; `switch` → `case N` edges and
   `default`; `ret` → `return`; a call followed by `unreachable` → `raise`
   "`f` never returns" (the call leaves the steps); `unreachable`;
   `invoke` → `call` with a normal and an `exception` edge; `resume` →
   `raise` `rethrow`. A terminator may span lines (a switch's case list and
   `]`, an invoke's `to label … unwind label …`): they are joined first.
5. **Cleanup** (`ir.rs::mark_cleanup`). A block is alive when it can end
   other than by a rethrow (return, never-returning call, `unreachable`) or
   reaches one that can. An `exception` edge into a block that is not alive
   (a landing pad that only runs destructors and rethrows) becomes `unwind`
   and everything it reaches is `cleanup`; an edge into a real `catch`
   stays `exception`.

`negation_folded` is false (each `&&`/`||` operand is its own branch);
`source` is `LLVM IR -O0`. Merging, hiding cleanup and the exit id are the
view's job (`flow`), not this module's.

## Recursion in a Rust crate (`recursion`)

`cargo +rustc-master rustc -p <package> <--lib|--bin X> [--release] --
--emit=llvm-ir -C codegen-units=1 -C debuginfo=line-tables-only --cfg
codegraph_probe_<n>` in the workspace, with `CARGO_TARGET_DIR=<workspace>/target/codegraph-llvm-ir`
(the fresh cfg makes cargo run rustc so the IR is written;
`CODEGRAPH_LLVM_TOOLCHAIN` picks another toolchain). The newest
`<crate>-*.ll` is read.

- Call edges: direct calls, and indirect calls to every address-taken
  function of the crate with the call's LLVM type (return and parameter
  types, attributes dropped), in definition order. A walk of each function's
  blocks stops at a guard: a call to a function whose last path segment is a
  guard, code inlined from one (the `DILocation` → `DISubprogram` chain), or
  a call to a function that runs a guard before its first branch (to a fixed
  point).
- Cycles: strongly connected components (Kosaraju) with a function of the
  crate, deduplicated by their short names (monomorphized copies are
  `instances`), each with a shortest witness path and each step's
  `file:line`.

## Differential against codeflow's Python

docs/evidence.md#llvm-ir-cc-graphs-recursion: on 21 llama.cpp and Waybar cases the raw
graphs equal the Python backend's with the fixes below applied to it, and
the recursion text is identical. Fixed while porting: compiler launchers;
multi-line `switch` (was a `goto` labelled `],` with no successors); an
`invoke` whose normal label is not `invoke.cont*` (was a successor-less
`goto` labelled `to`); `(anonymous namespace)` names (were cut at the
first `(`); `[abi:cxx11]` names were unselectable; colored clang errors.
