# LLVM IR: C/C++ control-flow graphs and calls

`src/llvm/`: the C/C++ graphs of `flow()`, and the LLVM layer that stores
every function's graph and calls (below). Compiling is CLI-only (the Python
binding reads the store but never compiles); every subprocess is bounded.

## A C/C++ function's graph (`llvm_cfg`)

1. **The compile command** (`compile.rs::compile_command`). The nearest
   `compile_commands.json` in the file's directory or an ancestor, or in a
   `build*/` directory there (sorted), or the one the LLVM layer configured
   there (`.codegraph/llvm/cmake|meson/`). Entries are keyed by their resolved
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

## Swift graphs

`src/llvm/swift.rs` and `ir.rs::swift_graph_from_ir`, read by `flow/swift.rs`; `flow()` only,
nothing stored. A Swift file compiles only with its module (its types live in sibling files), so
the file is the `-primary-file` of `swiftc -frontend -emit-irgen` over every source of the
module: IR before LLVM's passes, where an `async` function is still one body (`-emit-ir` splits
it into resume functions). The module, best first (`swift_commands`):

1. **SwiftPM's build manifest** (`.build/debug.yaml`, then `release.yaml`; the native build
   system writes it, `swift build --build-system native`): the entry whose `args` run `swiftc`
   with a `-module-name` over the file, its driver flags turned into frontend flags
   (`frontend_args`: outputs, job control, `-O`/`-g`/warnings dropped, `-Xfrontend` values
   passed, `-Xcc` pairs kept, sources from the entry's `inputs`).
2. **A SwiftPM target directory** (`Sources|Tests|…/<Target>/`) when the package is not built:
   its Swift files, `-module-name`, `-package-name`, `-swift-version` from the tools version,
   `-parse-as-library` unless a `main.swift`, `-I .build/debug[/Modules]` when they exist.
3. **Loose files**: the Swift files of the file's directory as one module, then the file alone.

Every compile adds the toolchain's macro plugins (the driver passes them, the frontend finds
none: `plugin_args`, from `swiftc -print-target-info`), `-Onone -g`, and a module cache under
`.codegraph/swift/`, never the build's. A seeded worktree never compiles. A file's IR (or its
compile error) is kept for the process by the file's size and modification time
(`swift.rs::compiled`: every failure, the last success), so a statement over many functions of
one file compiles it once. When there is no IR (a compile error, a caller that does not compile,
a function the IR lacks) `flow()` answers from the Swift syntax graph with the first error line
as its reason; `no such module` for an Apple SDK module (`APPLE_SDK_MODULES`: SwiftUI, UIKit,
`os`, …) says the file never compiles on this toolchain instead of asking for a build.

Selection: a name matches only functions whose `DISubprogram` is in the file (not the stdlib
specializations and thunks the module also defines), by the simplified demangled name
(`swift-demangle --simplified`: `Point.sum()`, generic clauses dropped) with or without labels or
as a `.`-suffix; overloads one name fits are `Ambiguous`, each with its line. A closure, `defer`
or default-argument generator matches only by its full name; a line picks the innermost.

What the IR becomes (`Builder` when the function is Swift):

- `try`: the block calling with a `swifterror` register and branching on it is a `call` with
  `""` and `exception` edges; a block calling `swift_willThrow` and returning is `raise`
  `throw`.
- `await`: an `llvm.coro.suspend.async` is the step `await f(..)` (the function among its
  arguments after the context projection and dispatch thunk); an executor hop names none and
  is no step; `llvm.coro.end.async` + `unreachable` is a `return`.
- Runtime checks: a two-way branch into a block that only traps (`llvm.trap`: overflow) or is
  `unreachable` (a `Never` error) is an `assert` with `ok` and `unwind` edges, the trap block
  `cleanup`; a multi-way switch keeps its cases and loses only its trapping default.
- Plumbing is no step: `swift_*`/`__swift_*` runtime calls, type metadata and witness table
  accessors, outlined copies, default-argument generators, array and string literal builders.
- `br i1 true|false` is a `goto` (any IR).

## Differential against codeflow's Python

docs/evidence.md#llvm-ir-cc-graphs: on 21 llama.cpp and Waybar cases the raw
graphs equal those of codeflow's Python backend (since removed) with the fixes
below applied to it. Fixed while porting: compiler launchers;
multi-line `switch` (was a `goto` labelled `],` with no successors); an
`invoke` whose normal label is not `invoke.cont*` (was a successor-less
`goto` labelled `to`); `(anonymous namespace)` names (were cut at the
first `(`); `[abi:cxx11]` names were unselectable; colored clang errors.

## The LLVM layer

`src/llvm/sync.rs`, `store.rs`, `configure.rs`; the hidden CLI `codegraph llvm
sync [path] [--quiet] [--json] [--force] [--background]`, which `init`,
`index` and `sync` (and the sync before a `query`) start detached when the
layer is on (`llvm::layer_enabled`: the index has C or C++ files and the
project has a compile database or a root `CMakeLists.txt`/`meson.build`, or
an earlier sync made a store; not `CODEGRAPH_LLVM=0`, no `.codegraph/llvm.off`).
The C/C++ counterpart of the MIR layer, read with the views `llvm_bodies`,
`llvm_calls`, `llvm_units` and through `flow()`.

1. **Units** (`sync::units_of`). The databases are the root's
   `compile_commands.json`, then `build*/compile_commands.json` (sorted), then
   the one the layer configured; a file in several takes the first's command.
   A unit is an indexed C/C++ file (`CodeGraph::c_family_files`) the databases
   compile. No database and a root `CMakeLists.txt`: `cmake -S <root> -B
   .codegraph/llvm/cmake -DCMAKE_EXPORT_COMPILE_COMMANDS=ON` with clang (and
   `-G Ninja` when `ninja` runs); a `meson.build`: `meson setup
   .codegraph/llvm/meson <root>` with `CC=clang CXX=clang++`. Bounded (10 min
   within the sync's budget); a marker file says the configure finished, a
   failed or timed-out one is deleted and the sync is `failed` with the tool's
   first error (CMake's `CMake Error at …` line with the message indented
   below it). `.codegraph/llvm/configure.failed` keeps the build file's hash
   and that error: the same build file is not configured again (every
   background sync would rerun it) until it changes or `--force`. Without either the sync is
   `nothingToCompile` ("no compile_commands.json; generate one with your
   build …"), as it is with no C/C++ files: no `.codegraph/llvm/` is created.
2. **Fingerprints.** Per unit: sha256 of the clang version, the compiler
   word, the directory, the shaped flags (`compile::shaped_args`), the unit's
   path and content hash, and every file its last compile read (the `-MD -MF`
   dependency file, stored deflated with the unit) with its signature: a
   project file's content hash (the index's), another's size and mtime. Each
   file is read once per sync. An unchanged fingerprint is not compiled; a
   unit that failed keeps the failing fingerprint, so it is retried only when
   an input moves (or `--force`).
3. **Compile.** `CODEGRAPH_LLVM_JOBS` workers (default
   `available_parallelism`) take units in path order; each runs `emit_ir` with
   `-MD -MF <temp file>`, bounded by `CLANG_BUDGET` and the sync's deadline
   (`CODEGRAPH_LLVM_BUDGET_MS`, default 30 min). Past the deadline no unit
   starts; a unit cut off by it records nothing, and the sync is `timedOut`
   with what finished stored. The store is written on the calling thread, one
   transaction per unit.
4. **Bodies** (`ir::Module`). Every `define` whose `DISubprogram` file
   resolves inside the project (not `.codegraph/`) is a candidate: its key is
   the symbol, or `symbol path:line` for `internal`/`private` linkage (two
   `static` helpers of one name in two files are two functions; a `static
   inline` of a header is one). A sync builds each key once: the first unit
   to claim it builds the graph (`Module::graph`, the same builder as
   `flow()`) and the calls, later units only list it (`unit_bodies`). A body
   no unit lists any more is deleted with its calls.
5. **Calls** (`Module::calls`). Every `call`/`invoke` outside cleanup blocks
   (the graph's `cleanup`): `@symbol` is direct (minus `llvm.*` and the EH
   plumbing), a register is `indirect` (function pointers, virtual calls). The
   line and column are the instruction's `DILocation` at the end of its
   `inlinedAt` chain; an invoke's sits on its `to label` line. `callee_key` is
   the unit's own internal body for an internal symbol, nothing for an
   internal symbol outside the project, else the symbol: `llvm_calls` joins it
   to `bodies.key`, so a call into another unit lands on that unit's body as
   soon as it is stored, and a call to libc or a dependency has no target.
   Names come from one `llvm-cxxfilt` run per unit.
6. **Currency.** `files` holds each file's content hash as the compile read
   it (a file written after its compile started gets a hash that matches
   nothing). The views' `current` compares it with the file on disk
   (`disk_hash`). `flow()` on a C/C++ file reads the store first
   (`llvm::stored_cfg`, read-only): a current file's body by name (as
   `ir::name_matches`) or by line (the innermost span); a constructor's or
   destructor's variants (`C1`/`C2`, `D0`/`D2`) are one function, answered by
   the `C2`/`D2` body; other ties are `Ambiguous`. Its `source` is `LLVM IR -O0
   (codegraph)` and its `calls` the project functions it calls. Otherwise the
   CLI compiles the file as above, and the Python binding returns the syntax
   graph.

Store (`.codegraph/llvm/llvm.db`, `STORE_VERSION` drops and recreates the
tables): `units(path, fingerprint, ok, error, deps, compiled_at)`, `files(path,
hash)`, `bodies(key, symbol, name, path, line, end_line, unit, graph)` (graph:
the raw `FlowGraph` JSON, deflated), `unit_bodies(unit, key)`, `calls(caller,
line, col, callee, callee_key, callee_name)`.

Views (`src/sql.rs`): `llvm_bodies(id, path, name, mangled, def_line, end_line,
unit, current, graph)`; `llvm_calls(path, caller, caller_mangled, caller_line,
line, col, target, target_mangled, target_path, target_line, dispatch,
current)`, whose `path, caller, caller_line, line, target, target_path,
target_line, dispatch, current` are `mir_calls`' columns; `llvm_units(path,
ok, error, compiled_at, current)`.

Known limits: a virtual call is one `indirect` row, not a row per override
(MIR's `dyn` rows have no IR counterpart without devirtualization); a unit
whose generated headers the build has not produced yet fails until the build
runs; a header no database entry includes is never compiled; a function whose
every use was inlined away or that is never instantiated (an unused template)
has no body.
