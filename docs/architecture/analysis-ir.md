# Analysis IR, dataflow and taint

The analysis crate's CFG and IR (`analysis/src/`), reaching definitions and
taint flow. Binding rules: CLAUDE.md "Analysis crate".

## CFG validation

**Every CFG must pass `FunctionCfg::validate()`**
(`analysis/src/cfg/validate.rs`): blocks 0/1 are ENTRY/EXIT, no dangling
edges, every dead-end block ends in a jump, and EXIT is reachable whenever the
function can terminate. `build_cfg` `debug_assert`s it, so a builder change
that breaks it panics debug builds — check a change against real corpora, not
just fixtures.

## IR, reaching definitions, taint flow

**Analysis IR: `IrFunction.params` excludes the receiver and a method call's
`args` exclude its receiver** (both live in `receiver` fields). Points-to
binds a call op to a `Calls` edge target only when exactly one same-named
target fits (`points_to/binding.rs`); ambiguity binds nothing. Every op has a
source span (`IrFunction.spans`, parallel to `body` — the call node's start
line/col, the index's call-edge key). Rust/Python/TS/Go keep their bespoke
lowerers; Java/C/C++/PHP (and taint for Python/JS/Rust) use the rules-driven
lowering (`ir/lower/`, tables `ir_rules.rs` + `cfg_rules.rs`), which also
records every expression's value (`values`) and each call's argument places
(`call_places`, for out-parameters), declared `locals` and C++
`reference_params`. Unknown syntax becomes a synthetic `<kind>(children…)`
call, never dropped. `ir::shared::canonicalize` renames every spelling of a
field/global (`data`, `this.data`, `Cls.data`) to one `@Cls.data` variable,
one op for one op.

Rust adds an `ExpressionRules` table (`ir/lower/values.rs`):
blocks/`if`/`match` have values (a fn's tail is its return), patterns bind
from what they match (a variant's path and a guard bind nothing; tuples
positionally), `S { a: x }`/`Ok(x)`/`Err(x)`/`(a, b)` are named values written
field by field, `e?` is a branch on `e` (so `validate(&x)?` guards) that goes
on with `e.Ok`, macro token trees become arguments (a name, a format string's
`{name}`s, every name a group reads), and closures/`async` blocks lower in
place (a closure's params take the receiver of the call it is passed to; a
`return` inside ends only the inlined body). A field read projects through
copies, field reads, wrappers (`PropagationRules::projections`) and call
results; summaries record returned struct fields (`returns_fields`) and
per-field writes.

`reaching_defs/` is flow-sensitive over IR blocks: access paths ≤3 deep,
strong writes kill the place and below, constant branches prune (`consts.rs`).
`taint_flow/` marks rule captures onto it and searches backward from sinks;
library propagation is the static `propagation_rules.rs` (plus position-aware
local lists, `lists.rs`); validation guards clean what their safe edge
dominates (`guards.rs`).

**Interprocedural** (`taint_flow/program.rs`): each function gets a `Summary`
over its inputs (param/receiver/`Global(key)` + field path): what reaches its
return, what it writes callers see, which inputs reach a sink, which sources
it returns — every fact with its cross-function path. Bottom-up over SCCs,
recursion a ≤4-round fixpoint; per rule for functions the rule touches
(sanitizers cut paths, so a rule-free summary can't be reused there), a *pure*
no-marks summary shared by all rules elsewhere. A call into project code
without a summary carries nothing; several targets are a union flagged
`guessed`. Shared storage written with a source reaches sinks of functions
nothing calls (dtors, handlers) — also `guessed`.
