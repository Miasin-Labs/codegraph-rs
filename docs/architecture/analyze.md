# Bug finding (`codegraph analyze`)

Detectors, the rules engine and the external oracles. Binding rules: CLAUDE.md
"Bug finding".

## Bug detectors

**Bug detectors** (`src/analyze/bugs/`, `codegraph analyze bugs|review`):
leads, not proofs, over the index's resolved call edges (which carry line/col)
plus tree-sitter re-parsed per file (`Project`: bulk SQL load, parse cache);
only taint rules lower to the analysis IR. `deviance/` mines beliefs from the
code itself (Engler): `arm-result-deviance` (an arm does project work but
yields a constant while ≥2 sibling arms yield a call's result — caught the rms
KeepBoth bug, silent on its fix), `result-discarded`,
`missing-companion-call`; per-language tables in `deviance/rules.rs`;
`arm-result-deviance` needs the arm to drop a call's result and never flags
unit arms, `missing-companion-call` needs a named release pair (get/close,
lock/unlock, begin/commit…) on the same object, and explicit discards (`let _
=`, `if let Err`, `Ok(_)`) count as handled, never reported alone. `lint/`
holds syntactic shapes per `lint/rules.rs` (C/C++ tables too:
`loop-no-progress`, `identical-branches`, `self-comparison`,
`constant-condition`, `dead-store`, `comparison-discarded` (CWE-482),
`assignment-in-condition` (CWE-481)), each rule's guards documented where
measured false positives forced them; skip minified/bundled files. Confidence
is the belief's strength (deviance) or the rule's measured precision (lint).
`review` turns findings into packets (function source windowed ≤160 lines,
evidence with context, callers, a per-rule checklist) for a person or model to
decide. Test code is excluded unless `--tests`; `--base` narrows the report
(beliefs are still learned project-wide). `analyze bugs|rules --json` lists
every finding (a consumer filters it); the human form shows the 50 most
confident; `--top` caps either.

## Compiler detector and ecosystem beliefs

**Compiler detector** (`src/analyze/bugs/compiler/`, `analyze bugs|review
--detector compiler`; opt-in, never in the default set — it builds; design +
measurements: `docs/architecture/compiler-detector.md`): `cargo clippy
--offline --message-format=json --workspace` (lib/bins only) through the
diagnostics runner (`clippy_lints_or_poll`: detached, `--compiler-wait` ≤300 s
default, a later call picks the run up), with the lint table `lints.rs`
(`correctness`+`suspicious` minus doc/tooling hygiene, bug-relevant
restriction/pedantic lints, rustc UB/`must_use` lints — every name checked by
a test against the installed clippy, each with a reason and review questions).
Result cache keyed by lockfile content + indexed files' size/mtime + args,
stored after the run and never when a source changed mid-run. A finding sits
at the outermost in-project macro call site, in an *indexed* file only, rule
`clippy::x`/`rustc::x` (suppression ids may contain `::`). Confidence =
measured class (High .8/Medium .55/Low .3/Rare .15) × text shapes
(`shapes.rs`: lock and literal unwraps, `x += 1` dropped) × reach
(`bugs/reach.rs`, below; input lints rise to ≤2.5× base).

**Ecosystem beliefs** (`deviance/ecosystem/`, `src/deps/beliefs/`, `codegraph
deps beliefs build|show`): Engler at cargo-cache scale. `build` (CLI only,
`--detach` = one detached builder; `--max-crates`, `--budget-ms`, per-crate
resolution budget) takes one version per cached crate, builds its shard + its
direct deps' shards from the cache (reqs → newest cached match, never the
network) + the toolchain shard above (`toolchain::ensure` for the rustc of the
working directory, into the shared `deps/rust/`; no registry row, so `gc`
takes it as an orphan unless a project records it — the next build remakes
it), runs a READ-ONLY external pass over a private copy (`resolve_read_only`:
explicit `Reach`, writes nothing; bare prelude types map to alloc/core
wherever the toolchain graphs are reachable), and walks the syntax
(`observe.rs`: use class, receiver-root object, APIs before/after on it,
escapes, constructed-in-view, guard alive at a later `.await`). Observations
cache per crate (`deps/beliefs/obs/`, input fingerprint) → `beliefs.json`
(keys `crate@compat::Qname`, compat = major or `0.minor`): result-used (status
returns only), followed-by (methods only — `new`→`insert` is a habit) /
preceded-by (constructors never count), named release pairs
(`into_raw`/`from_raw`, `alloc`/`dealloc`; `into`/`from` only over `raw`,
never `push`/`pop`), not-held-across-await; ≥5 agreeing crates, ≥10 sites, 90%
sites + 85% crates, ≤20 sites/crate/API, lift ≥3.

`analyze bugs|review` load it read-only (`--no-ecosystem` skips; their `std`
calls resolve read-only into the toolchain shard the project records, else the
one `beliefs.json`'s `toolchain` names — keys are `std@1`, so either answers;
the index's own edges into it are skipped, never counted twice) and report
`ecosystem-*`; ordering departures need the object abandoned (nothing after
and its value dropped / nothing before but its constructor), and a raw-pointer
acquire is released by any `from_raw*` (`Box::from_raw(alloc(l))`). Bump
`OBSERVE_VERSION` when observation changes; the input fingerprint carries the
toolchain's release+commit, so a new nightly re-observes. Builds before the
unification kept separate std/core/alloc shards under
`deps/beliefs/toolchain/`; `deps gc` removes those (shard dirs with a
`meta.json`, their locks, build leftovers — nothing else, never while a
beliefs build holds its lock). `try!(f());` parses as ERROR + a parenthesized
statement: `results::classify` reads it as a check. Thin where the cache is
(it holds libraries, few apps; tokio `sync` sits in `cfg_*!` macros;
`[const]`-bound `impl`s in nightly std lose their methods to the grammar, e.g.
`Vec::push`).

## Rules engine

**Rules engine** (`src/analyze/rules/`, `codegraph analyze rules`, `analyze
review --rules|--builtin`): model-writable YAML rules (weggli-ruleset format,
`deny_unknown_fields`, `serde_yaml_ng`) whose matches are `Finding`s of
`Detector::Rule` (ranked by severity or `confidence`, reviewed like the rest).
A `check-pattern` is a weggli `pattern` (C/C++; `rules/weggli/` is weggli
0.2.5's compiler/matcher ported to our tree-sitter 0.26 grammars — Apache-2.0,
see `NOTICE`; its query tests ported) or a tree-sitter `query` (any grammar;
only text predicates, others rejected), plus `regex` constraints,
`unique`/`limit`, `at`, and `where` predicates (`semantics.rs`):
`resolves-to`/ `not-resolves-to` (the call's resolved callee — `calls` edges
matched by the call's start line/col, plus `external_edges` as
`<pkg>::<qname>`), `edge-metadata` {key: regex} (an edge of the call whose
metadata matches; a missing key reads as ``; an edge is named by its
`referenceName`'s last name, so `User::find` finds its edge to class `User`),
`enclosing-function` {`calls`, `calls-not` (resolved callees, or the callee as
written when unresolved), `contains`/`contains-not` (a query matched anywhere
in the innermost function, cached per function), `name-regex`, `is-test`},
`inside`/`not-inside` (an ancestor matches a query), capture `regex`/
`not-regex`, and `reached-from: [route|extractor|listener|message|
public-api]` (`server` = the first four; evidence: the call path); `entry-not:
RE` leaves out routes with a middleware it matches (route nodes' `decorators`;
one more walk per regex).

**Reach** (`src/analyze/bugs/reach.rs`, `Project::reach()`: computed once per
project, shared with the compiler detector) — entries: index `route` nodes
(any framework the index extracts), request-typed params (Rust extractors, Go
`*http.Request`, Django/Next…; not rmcp MCP tools — their one client is the
local agent), listeners (an unresolved `accept`/`incoming`, not on a request),
message handlers (lapin `Delivery`, rdkafka, nats, rumqttc); public fns only
when none exist; one BFS per kind over resolved non-test calls, ≤8 deep.
Unresolved or unknown = NOT reached. `via-type: true` also counts a method
whose type's other methods (same owner + file) are reached — a constructor
whose object serves requests; `unreached-confidence: x` keeps unreached
matches at confidence x (check patterns/sinks only) instead of dropping them.
`ignore-patterns` drop check matches reported inside their span. Every rule
must carry `examples: {bad, good}`; `--check` runs them with no index (calls
resolve as written, or per the example's `resolves` map; code is reached only
if it says `reached: true|<kinds>`) and explains each failure (which pattern
matched where, which predicate or ignore-pattern rejected it); load errors
name file, line, rule, pattern and the key meant. Language specifics live in
`lang.rs` tables; per-match work is O(depth) (tree positions, a per-file line
→ function table, per-function facts cached).

Built-ins (`rules/builtin/*.yaml`, `--builtin`, examples tested by
`rules_builtin_examples_pass`): C/C++ memory/format/input rules, Java
crypto/random/cookie/logic, Python/JS/PHP injection, Rust Send/Sync, uninit,
panic-safety (`ptr::read` + caller code, `drop_in_place` before the length
shrinks) and memory corruption (unchecked `alloc`, lifetime `transmute`,
wrapping `w * h` length asserts, unchecked `get_unchecked` windows,
`from_utf8_unchecked` on caller bytes, bytes of a generic `T`), and Rust
network-server hardening (`rust-server.yaml`: timing-unsafe secret compares,
redirect-following reqwest clients, `accept()?` and uncapped accept loops,
subprocesses and peer reads with no deadline, a guarded `dns_resolver` that
proxies bypass (no `.no_proxy()`); written from rms's audit, each caught its
bug before the fix and not after; guards and measurements in
docs/evidence.md#rust-server-rules), and RFC-sourced soundness rules
(`rust-rfc.yaml`). Each of those cites its RFC/Reference section; they cover
`Pin::new_unchecked` on a `&mut self` field, unaligned reads through
byte-pointer casts, and `Vec::from_raw_parts` with another element type. The
file header lists the candidates that were measured and dropped.

Any detector's finding is dropped by `codegraph: ignore <rule-id>[, …]` (and
the reason) on its line or the line above (`bugs::suppressed_at`, via the line
index). Rules are kept only if they discriminate on RustSec vuln/fixed pairs
(fire near the fix, not in fixed/); a generic shape that also fires all over
fixed code (any `copy_nonoverlapping`, unsafe `Deref`) is not a rule. Measured
with `tools/bugbench/` (docs/evidence.md#rules-engine); score a C rule on its
own CWE too (`--cwe`), since Juliet's "good" twins of other CWEs leak and skip
NULL checks on purpose.

A rule may be `taint:` instead of `check-patterns` (`rules/taint/`):
`sources`/`sanitizers` name a `value` capture, `sinks` an `argument`,
`propagators` `from`/`to`, `guards` `value` + `check` (+ `safe:
when-true|when-false`); a finding is a sink a source reaches — in one function
or across calls and files — reported at the sink with every step (each in its
file) as evidence. Taint rules run once per sweep over all their files
together (not file by file; `only_files` narrows findings, not the program):
the functions holding marks, the rest of their files, and everything they call
are lowered once (`taint/program.rs`). Call targets: the index's edges
(`Semantics::callee_functions`, line/col + last name), corrected for C/C++ by
the caller's file then namespace (the index keys C++ functions without their
namespace); with no edge or a bodyless target, syntax fallbacks that never
pick among many — constructor, receiver allocation (`new X().m()`, `Base b =
new X()`), interface implementations (≤4, `guessed`: confidence ×0.8), C
function pointers, the caller's class, the file's one same-named function
(prefer the caller's file among same-named classes). Fields/globals/supertypes
come from syntax (`taint/facts.rs`), so `--check` examples resolve the same
way; C/C++ read macros of included local headers. Role matches are shared
across rules with equal patterns (`Pattern::key`). Bounded per sweep: 4M
lowered ops, 50M search steps, 32 MiB source kept, a deadline over matching,
lowering and search (`BugsOptions::taint_budget`: 60 s, MCP `rules run` 20 s);
spent → partial results + a `skipped` note. `CODEGRAPH_TAINT_TRACE=1` prints
the program and phase timings.

`resolves-to` sees a call no graph resolves as `<unresolved>` (in `--check`:
not in the `resolves` map), so `^(<unresolved>|std::.* Command::new)$` means
the library fn, never a project fn of that name.

Rust (`LangRules::index_resolves_calls`): with an index, an unresolved call is
library code (no syntax fallback), a call resolving to a tuple struct/variant
builds a value; without one (`--check`) `Type::m`/ `Self::m`/`self.m` resolve
to the impl's fn. `rust-taint.yaml`: axum/actix extractors (`Path(id)` etc.),
`HeaderMap`/`HttpRequest`, a `String`/`Bytes` body after an extractor, socket
reads; env/stdin only in `rust-command-from-environment` (0.4) and SQL. Sinks:
Command::new/arg/ args, std/tokio fs + `OpenOptions::open`, SQL text (never a
statement's params, `params![..]`, or an HTTP builder's `.query`),
reqwest/ureq/ hyper URLs, axum `Html`/text/html bodies, allocation sizes
decoded from bytes. Guards need no `if` (the engine follows `&&`/`!` from a
branch): `chars().all`, `is_valid*`/`is_allowed*`, `validate(&x)?`-style `?`
checks, `contains("..")`, `components()` checks, `starts_with` after
`canonicalize`, host allowlists. Error mappers (`ok_or_else`, `map_err`,
`context`…) carry their receiver only. Calls inside macro arguments are
tokens, not calls: a sanitizer written inside `format!()` is not seen.

`*-taint.yaml` cover OWASP/Juliet injection classes (Java, C/C++,
Python/JS/PHP) and Rust web input. Left out: `System.getProperty` is not a
Java source (OWASP uses it for config), Juliet 75 (values through object
streams), C 3x (aliasing through pointers/unions in one function).

`php-laravel.yaml` `laravel-unscoped-model-lookup` (IDOR, taint): a
controller's scalar params / `$request->input|all|validated…` reach a
`find|findOrFail|findOr|findMany|findSole` whose edge is `dispatch:eloquent`
with `eloquentScope` model (relation/local-scope/record never), unless the
chain narrows by a `*_id` column, the function authorizes
(`authorize`/`can`/`Gate::`/ownership `abort_if`/owner compare) or every
reaching route has `can:` middleware; Eloquent reads sanitize (a loaded
record's foreign keys are not input).

**The authoring loop** (skill: `.claude/skills/rule-author/SKILL.md`): a
project's **saved rules** (`.codegraph/rules/*.yaml`, `saved.rs`) run on every
`analyze rules` sweep (and `--check` with no rules named) unless `--no-saved`;
a rule passed explicitly shadows the saved one of its id
(`RuleSet::add_shadowed`).

**`variant`** (`variant.rs`) turns a bug's `file:line` into rule material: the
enclosing function, the statement's compact s-expression (field names, leaf
text as `;` comments, depth/width trimmed), its calls and what
`IndexSemantics` resolves them to, detector findings there, and a skeleton
rule that must pass `check` (a query for the first resolved call,
`resolves-to` its qualified name, `inside` the statement kind, the statement
wrapped per language — `lang.rs` `example_wrapper` — as its `bad` example with
a `resolves` map).

**`--score <corpus>`** (`score/`) ports `tools/bugbench` — unit enumeration
and sampling (CPython's MT19937 `random.sample`, bit for bit: same seed, same
units), staging, indexing with bugbench's isolation env, labeled and
differential scoring — so the metrics equal `score.py`'s on the same input
(pinned by `score/tests.rs`, re-run live against the Python when `python3`
exists). Per rule it adds a verdict: `keep` needs ≥5 scored findings,
precision ≥ base rate + 10 pts, and a one-sided 95% Wilson lower bound above
the base rate (pairs' base rate = share of the functions a fix changed — any
`vuln/` row — that lie in its fix region; score.py has none). Staged units are
kept under `--work` with a stamp (sources' size/mtime + extractor/schema
version) and reused while fresh; findings are cached per unit under the rules'
hash (+ binary), which is what makes a deadline-cut run resume (`nextCursor`).
A deadline never throws an index away (CLI: the running ones finish; MCP: they
finish on a watcher thread), and every call scores at least one unit. MCP:
`codegraph_rules` actions `check|run|variant|save| score`.

## Fuzzing

**Fuzzing as confirmation** (`src/analyze/fuzz/`, `codegraph analyze
fuzz-targets|fuzz-harness|fuzz-run`): the graph picks fuzz targets and writes
cargo-fuzz harnesses so a crash proves a finding. Language-neutral core
(`model.rs` input shapes + score, `graph.rs` call reach/SCC recursion,
`sites.rs` one tree-sitter walk per file with a per-language `SiteRules`
table: unsafe/index/panic/overflow/loop sites, generic bounds, `impl Trait
for`, exact visibility); an ecosystem module supplies exposure, type → input
classification, existing targets, harness and runner — only `rust/` today
(`api.rs`: public paths via `pub mod` chains and `pub use` re-exports/globs,
reading a decl line to tell `pub` from `pub(crate)`, which the index
conflates). Everything else comes from the index (bugs' `Project` bulk load).
Score = input weight (bytes/reader/text ≫ Arbitrary scalars; any unbuildable
param → ~0) × receiver (constructor found?) × (1 + parser name + ln risk
reached (0.6/hop, 4 hops) + fan-in + recursion + bug findings); targets an
existing `fuzz/fuzz_targets/*.rs` calls are dropped (read as text too — the
fuzz crate calls by crate path), reached ones ×0.4; a function returning a
project iterator gets an edge to its `next` (and the harness drains it).
`--finding`/`--function` rank only targets reaching it (×0.75/hop).

Harness text is a pure function of the callable (golden tests): one buffer
when a single bytes/&str/reader param, else a derived `arbitrary::Arbitrary`
input struct; size-like ints taken `% 1024`; `u8` for type params with only
`Copy`-like bounds; a generic owner through a public concrete alias; receivers
via `new`/ `from_*`/`Default`; `Default` project params; the rest `todo!()` +
TODO. An existing target file with other content is kept unless `--force`.

`fuzz-run` builds with `--debug-assertions` (overflow checks), bounds build
and run by wall clock (process group killed), writes logs to `fuzz/logs/`
(never `artifacts/`: cargo-fuzz reports every file there as a failing input),
and maps the panic site / first project ASan frame to the indexed function; it
refuses a harness still holding `todo!()` (its own panic would read as a
crash). Tests never run cargo-fuzz.

## Miri

**Miri as the UB oracle** (`src/analyze/miri/`, `codegraph analyze miri
[--finding F:L… | --function Q… | --all-unsafe] [--dry-run] [--log F]`): runs
the real Miri — `rustc_private`, pinned to one nightly, so never a library
dependency — as a bounded subprocess, CLI only (never MCP/hook). Built on
fuzz's pieces (`Analysis`, `CallGraph`, `RustCallable` + `push_call`,
`run_bounded_capped`).

`select.rs`: `#[test]`s read from the syntax (attributes the index drops),
matched to indexed fns, libtest path for `--exact`; tests reaching an aimed fn
(reverse call reach ≤10) nearest first, each aimed fn covered before the rest,
`--max-tests`. No test → `harness.rs`: the fn or the nearest public fn
reaching it (not unsafe or async fns — their contract is the caller's) on
fixed inputs, one `#[test]` per input (bytes: empty, 0x00, 0xff, 32 bytes one
past an 8-aligned address, a pattern; text likewise; scalar/collection edge
values), in `.codegraph/miri/harness/<package>/` with the project's
`Cargo.lock`.

`run.rs`: `cargo +rustc-master miri test --offline`, each binary `--no-run` built
once, each test alone (UB aborts the interpreted binary), both killed at
wall-clock deadlines, logs capped in `.codegraph/miri/logs/`; MIRIFLAGS strict
provenance by default, `--borrows stacked|tree|none`, isolation unless
`--disable-isolation`. cargo-miri compiles the crate under test only when the
runner starts, so a compile error at run time is `build-failed`, not a
verdict.

`diagnostic.rs`: header prefix → category, message/help → `UbKind` (rule
`miri::<kind>`), primary span, backtrace, labelled history
(allocated/freed/retagged); `LL:CC` places (Miri's UI tests) read as line 0.
UB/leaks → `Finding`s (`Detector::Miri`, confidence 1.0, project frames as
evidence); unsupported (FFI, inline asm, isolated syscalls), build failures
and timeouts are inconclusive and unreached fns `uncovered` — never clean.

Static findings (detectors + built-in rules) in a fn Miri proved UB in are
`confirmed`; the findings are saved to `.codegraph/miri/report.json`, and
`analyze review` ranks them first and lists them in every packet of that
function (`confirmedBy`; `--detector miri`). Exit 4 when UB is proven. Samples
in `miri/samples/` (real output + Miri UI stderr); the CLI test runs Miri only
when `cargo +rustc-master miri` exists.

## CodeQL adapter

**CodeQL adapter** (`src/analyze/codeql/`, `codegraph analyze codeql
[--language L] [--suite S] [--wait S] [--rules P|--builtin]`, `analyze
bugs|review --detector codeql [--codeql-wait S]`): codegraph *uses* CodeQL,
never reimplements it. **License: the CodeQL CLI is GitHub's (GitHub CodeQL
Terms and Conditions) — only on open-source code, for academic research, or to
test/demonstrate it; never run it on the user's private repos
(`~/RustProjects/tools/*` etc.).** Opt-in, CLI only (never MCP/hook); the help
and every status carry the license note.

`locate.rs`: `CODEGRAPH_CODEQL` (launcher or bundle dir) → PATH →
`~/.cache/codegraph-tools/codeql/codeql/codeql` (`CODEGRAPH_TOOLS_DIR`); never
downloads (missing = `unavailable` + install hint, exit 0).

`languages.rs`: CodeQL languages of the indexed files; build mode read from
the bundle's `<lang>/codeql-extractor.yml` — `none` wherever listed (Java, C#,
C/C++, JS/TS, Python, Ruby, Rust), else `autobuild` (Go, Swift); Java `none`
may fetch dependency jars itself (CodeQL's behaviour). Default suite
`<lang>-security-and-quality`; `--suite` takes a bare suite name, pack,
`pack:path` or .ql/.qls.

`run.rs`: one generated `sh` script (`.codegraph/codeql/run/run.sh`, own
process group, a watchdog kills the group at `CODEGRAPH_CODEQL_BUDGET_MS`, 60
min; `CODEGRAPH_CODEQL_THREADS`/`_RAM`) creates only stale databases and
analyses only stale SARIF — keys: CodeQL version + language + build mode +
that language's indexed files (size/mtime) + build manifests; SARIF key adds
the suites; outputs go to `.tmp` and are renamed with their key;
`paths-ignore: .codegraph` (the DBs live there). A later call picks up a
running run; a failed run for the same plan is reported, not retried, within
60 s; sources changed mid-run → `stale`.

`findings.rs`: rule `codeql::<query id>`, confidence = precision (very-high
.9/high .8/ medium .6/low .4) × severity (`security-severity` ≥9 1.0, ≥7 .95,
≥4 .9; else `problem.severity`); the enclosing indexed function; results
outside indexed files are counted, not findings; code-flow hops
(`source/step/sink i/n`) and related places *inside the project* as evidence;
a security result a server entry reaches rises halfway to .97 (×.85/hop) with
the path — unreached ones are NOT discounted (CodeQL models its own sources).
Suppressions and test filtering apply.

`merge_corroborated`: a CodeQL result and another detector's finding in the
same file+function (±3 lines without one) sharing a CWE (rule tags) become one
finding, `1−(1−a)(1−b)` ≤.99, the other as evidence (`analyze review` and
`analyze codeql --builtin`). Reach counts Java servlet `HttpServletRequest`
params as request entries. Samples: `codeql/samples/` (real CodeQL 2.27.1
SARIF on OWASP).

## SARIF

**SARIF out** (`src/analyze/sarif/write.rs`, `analyze bugs|rules|codeql
--sarif FILE|-`): SARIF 2.1.0 for GitHub code scanning — a descriptor per rule
(YAML rules: description + tags; CodeQL: its metadata; else a fallback), CWE
tags as `external/cwe/cwe-NNN`, level/rank from confidence, the function as a
logical location, evidence as a code flow, `codegraphFingerprint/v1` =
rule+file+function+line text (survives moved lines). `sarif/read.rs` is the
tolerant reader both sides use. Tests: `tests/sarif_export_test.rs` (golden,
validated against the checked-in OASIS schema by a draft-04 subset validator;
`CODEGRAPH_UPDATE_GOLDEN=1`).

## Concurrency lint

**Concurrency lint** (`analysis/src/concurrency.rs`, per-language rules in
`concurrency_rules.rs`): flags lossy best-effort sends. Library-only since the
vuln engine (its sole CLI surface) was deleted.
