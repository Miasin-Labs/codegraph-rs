use super::{Args, Subcommand};

/// `codegraph analyze` — the analysis engine (`codegraph-analysis`) running
/// over the bridged SQLite index. Pure reads of the index itself; the
/// bridged graph is snapshotted under `.codegraph/analysis/` and reused
/// until the index changes (`--no-cache` forces a rebuild).
#[derive(Subcommand)]
pub(crate) enum AnalyzeCommands {
    /// Run a pipe-based DSL query over the project graph
    #[command(after_help = "Examples (taken from the engine's test suite):
  codegraph analyze query 'fn(\"main\") | callees | depth 3'
      Everything main() reaches within 3 call hops.
  codegraph analyze query 'path fn(\"main\") -> fn(\"helper\")'
      Shortest call path between two functions (hops listed in path order).
  codegraph analyze query 'scc'
      Strongly-connected components: every mutual-recursion cluster.

Grammar: seed with fn(\"name\"), type(\"Name\"), entrypoints, scc, or hot N;
pipe through callers, callees, depth N, filter kind=K, since N,
reachable via \"Calls+\" [incoming], ...; combine with set algebra
(union / intersect / \\), path patterns (path A -> B,
paths A -> B via Calls), and aggregations (count, exists, group_by, ...).
Use --explain to print the optimised plan without executing, --why to
include per-row provenance (which operators produced each result).
The `untested` operator needs coverage data: pass --lcov <path> to
annotate the graph before the query runs (see `analyze coverage`).")]
    Query(AnalyzeQueryArgs),
    /// Per-function complexity metrics (cyclomatic, cognitive, nesting, maintainability)
    Complexity(AnalyzeComplexityArgs),
    /// Detect call-graph communities/modules (Louvain)
    Communities(AnalyzeCommunitiesArgs),
    /// Dominator analysis from an entry symbol (what every path must pass through)
    Dominators(AnalyzeDominatorsArgs),
    /// Program slice from a symbol (call-graph granularity by default)
    Slice(AnalyzeSliceArgs),
    /// Strongly-connected components: mutual recursion and dependency cycles
    Cycles(AnalyzeCyclesArgs),
    /// Signature-edit cascade: direct call sites to update, grouped by file
    Impact(AnalyzeImpactArgs),
    /// Find call-graph paths from a source symbol to a sink symbol
    Taint(AnalyzeTaintArgs),
    /// Temporal coupling: symbols that change together across git history
    #[command(name = "co-change")]
    CoChange(AnalyzeCoChangeArgs),
    /// Suspected logic bugs: departures from what the rest of the code does
    /// (deviance) and classic bug shapes (lint)
    #[command(
        after_help = "Deviance learns beliefs from the whole project (how call sites use a \
function's result, which calls go together, what the arms of a match do) and reports the \
sites that depart from them, with the agreeing sites as evidence. Lint reads bug shapes \
from the syntax. `--base <rev>` reports only files changed since then; confirm a finding \
with `codegraph analyze review`. `--detector compiler` (opt-in: it builds the project) runs \
`cargo clippy --offline` with a curated set of bug-finding rustc/clippy lints and ranks them \
by whether a route handler reaches them; the build runs detached, waits at most \
--compiler-wait seconds, and the next call picks up a build still going. `--detector codeql` \
(opt-in) runs GitHub's CodeQL CLI as `codegraph analyze codeql` does (see its help, including \
the license: open-source code, research, testing only). `--sarif FILE` writes SARIF 2.1.0."
    )]
    Bugs(AnalyzeBugsArgs),
    /// Review packets for suspected bugs: each finding with its function's
    /// source, the evidence sites, its callers and a checklist to decide it
    #[command(
        after_help = "Reruns `analyze bugs` and prints what a reader (you, or a model) needs to \
confirm or dismiss each finding: `codegraph analyze review --at src/sync.rs:1922` or \
`--rule arm-result-deviance --top 5`. --json gives the packets as data."
    )]
    Review(AnalyzeReviewArgs),
    /// Run YAML bug rules (weggli patterns, tree-sitter queries, semantic
    /// predicates) over the index, or check their examples with `--check`
    #[command(
        after_help = "A rule file holds one rule or a list (`---` documents too): `id`, \
`severity`, `tags`, `language`, `check-patterns` (each a weggli `pattern` for C/C++ or a \
tree-sitter `query`, with `regex` constraints and `where` predicates: resolves-to, \
not-resolves-to, edge-metadata {key: regex}, regex, not-regex, enclosing-function {calls, \
calls-not, contains, contains-not, name-regex, is-test}, inside, not-inside, reached-from \
[route|extractor|listener|message|public-api|server] with via-type, entry-not, entry-binds \
and unreached-confidence), `ignore-patterns`, `message` ({capture} interpolates) and `examples` \
{bad, good} (an example states `resolves:`, `edge-metadata:` and `reached:` without an index). `--check` runs every rule's examples without an index and exits \
nonzero when a bad example does not match or a good one does, saying why: \
`codegraph analyze rules --check my-rules/`, or `--rule-text -` to read YAML from stdin. \
The project's saved rules (`.codegraph/rules/*.yaml`, written by the MCP `rules` tool's \
`save`) run too unless --no-saved. `--score <corpus>` scores the rules on a tools/bugbench \
corpus (its units staged and indexed under --work, reused while fresh) and says per rule \
whether to keep it: `codegraph analyze rules --builtin --score bench/juliet-c --sample 10`."
    )]
    Rules(AnalyzeRulesArgs),
    /// Functions worth fuzzing: public entry points that take bytes, text
    /// or `Arbitrary` input, ranked by the risk they reach
    #[command(
        name = "fuzz-targets",
        after_help = "Ranks the functions an outside crate can call (Rust: cargo-fuzz) by what a \
fuzzer can feed them (&[u8], &str, readers, Arbitrary values; a method needs a constructor) \
and why: parse/decode-style names, unsafe blocks, indexing, panics and overflowing arithmetic \
in the body and its callees, recursion, fan-in and bug findings (`analyze bugs` + built-in \
rules). Functions an existing fuzz/fuzz_targets/*.rs already calls are left out. \
`--finding src/lib.rs:180` or `--function decode` ranks only targets that reach it."
    )]
    FuzzTargets(AnalyzeFuzzTargetsArgs),
    /// Write a cargo-fuzz harness (fuzz/Cargo.toml + fuzz_targets/<name>.rs)
    /// for a function, or for the best target reaching a finding
    #[command(
        name = "fuzz-harness",
        after_help = "`--function blurhash::decode` (or a qualified name) harnesses that function; \
when it is not callable from outside the crate, the best public target reaching it is used, \
as with `--finding src/lib.rs:180`. Bytes go straight in, &str through from_utf8, several or \
scalar parameters through a derived arbitrary::Arbitrary input struct; a method's receiver \
comes from new/from_*/Default. Values it cannot build are todo!() with a TODO comment. Run it \
with `codegraph analyze fuzz-run --target <name>`."
    )]
    FuzzHarness(AnalyzeFuzzHarnessArgs),
    /// Run a cargo-fuzz target for a bounded time and map a crash back to
    /// the indexed function (needs cargo-fuzz and the rustc-master toolchain)
    #[command(
        name = "fuzz-run",
        after_help = "Wraps `cargo +rustc-master fuzz run <target> --debug-assertions -- \
-max_total_time=N`, with the build and the run each killed at a wall-clock deadline. \
Reports crash/timeout/oom with the reproducer path, the panic message or sanitizer error, \
and the project function at the first project frame. `--input <file>` replays one input \
(e.g. a reproducer against a fixed version)."
    )]
    FuzzRun(AnalyzeFuzzRunArgs),
    /// Run GitHub's CodeQL (opt-in; see the license below) and map its
    /// results onto the graph as findings
    #[command(
        name = "codeql",
        after_help = "Finds the CodeQL CLI (CODEGRAPH_CODEQL = the `codeql` launcher or a bundle \
directory, else `codeql` on PATH, else a bundle unpacked in ~/.cache/codegraph-tools/codeql/; \
nothing is downloaded), builds one database per language of the indexed files (--build-mode=none \
where the extractor supports it — Java, C#, C/C++ and the interpreted languages — else \
autobuild: Go, Swift) and analyses it with each language's security-and-quality suite, or \
--suite <name|pack|query.ql>. The run is detached and bounded (CODEGRAPH_CODEQL_BUDGET_MS, \
default 60 min), waits at most --wait seconds, and the next call picks up a run still going; \
databases and SARIF are cached under .codegraph/codeql/ by a source fingerprint. Each result \
becomes a finding `codeql::<query id>` in its enclosing indexed function, with a taint path's \
hops as evidence, confidence from the query's precision and security-severity, raised when a \
route handler reaches it; `codegraph: ignore` comments and test-code filtering apply. With \
--rules/--builtin, codegraph's own rules run too and a finding both report at one place and CWE \
is merged. LICENSE: the CodeQL CLI is GitHub's, under the GitHub CodeQL Terms and Conditions \
(https://securitylab.github.com/tools/codeql/license): run it only on open-source code, for \
academic research, or to test or demonstrate the software — not on other private code."
    )]
    Codeql(AnalyzeCodeqlArgs),
    /// Run Miri on the tests that reach unsafe code (or a finding) and map
    /// any Undefined Behavior back to the indexed functions (needs
    /// `cargo +rustc-master miri`)
    #[command(
        after_help = "Aims at --finding FILE:LINE, --function NAME or (the default) --all-unsafe, \
picks the project's #[test]s that reach those functions through the call graph (nearest \
first), and generates a harness (fixed inputs: empty, one byte, unaligned, ...) under \
.codegraph/miri/harness/ for functions no test reaches. Each test binary is built once and each \
test runs alone under `cargo +rustc-master miri test --offline`, killed at the deadline. UB and \
leaks become findings (rule miri::<kind>, confidence 1.0) with Miri's backtrace; code Miri \
cannot run (FFI, inline asm, isolated syscalls) is reported as unsupported, never clean. Static \
findings in a function Miri proved UB in are listed as confirmed, and `analyze review` shows \
the Miri report beside them. `--log FILE` maps a Miri output you ran yourself."
    )]
    Miri(AnalyzeMiriArgs),
    /// Change risk: the functions changed since a git base, ranked by how
    /// much depends on them and how few tests reach them
    #[command(
        after_help = "Compares the working tree with --base (committed and uncommitted \
changes, plus untracked files). Tests are found through the call graph, no coverage run \
needed: `codegraph analyze risk --base origin/master --untested`."
    )]
    Risk(AnalyzeRiskArgs),
    /// Map LCOV coverage onto functions; find untested code
    #[command(
        after_help = "Annotating coverage also enables the analysis DSL's `untested` \
operator: `codegraph analyze query --lcov coverage/lcov.info 'entrypoints | untested'`."
    )]
    Coverage(AnalyzeCoverageArgs),
    /// Simulate a signature (arity) change before making it
    Validate(AnalyzeValidateArgs),
    /// Trait/interface hierarchies, dispatch calls, and type clusters
    Traits(AnalyzeTraitsArgs),
    /// PageRank centrality: the most depended-upon symbols
    Centrality(AnalyzeCentralityArgs),
    /// Articulation nodes and bridge edges: single points of failure
    Critical(AnalyzeCriticalArgs),
    /// Export the graph as Graphviz DOT (pipe to `dot -Tsvg`)
    Export(AnalyzeExportArgs),
    /// Concrete types that can flow into/out of a function
    Types(AnalyzeTypesArgs),
    /// Generic definitions and callsite-supplied instantiations
    Generics(AnalyzeGenericsArgs),
    /// Cross-language boundaries: HTTP routes, FFI and WASM exports
    Boundaries(AnalyzeBoundariesArgs),
    /// Analysis-engine capability toggles and their env kill-switches
    Capabilities(AnalyzeCapabilitiesArgs),
    /// Print the JSON Schema for an engine payload kind
    #[command(
        after_help = "Known kinds: query_result, entrypoint_summary, context_result, \
formatted_output."
    )]
    Schema(AnalyzeSchemaArgs),
    /// Bridged-graph statistics, optionally with reachability profiling
    Stats(AnalyzeStatsArgs),
    /// Control-flow graph of one function: basic blocks + typed edges
    #[command(
        after_help = "Built by re-parsing the on-disk source with the host grammars and \
anchoring the function at its indexed position. CFG rules cover Rust, TypeScript/TSX, \
JavaScript/JSX, Python, Go, Java, C, C++, and PHP; other languages get an honest \
capability note."
    )]
    Cfg(AnalyzeCfgArgs),
    /// Per-function dataflow: params, returns, assignments, argument flows, mutations
    #[command(
        after_help = "Built by re-parsing the on-disk source with the host grammars and \
anchoring the function at its indexed position. Dataflow rules cover Rust, \
TypeScript/TSX, JavaScript/JSX, Python, and Go; other languages get an honest \
capability note."
    )]
    Dataflow(AnalyzeDataflowArgs),
    /// Working-tree vs base: what changed since the last cached snapshot
    #[command(
        after_help = "Compares the current bridged graph against a base snapshot: \
nodes/edges added/removed/changed, complexity deltas for changed functions, \
newly-introduced cycles, and the impact set of the delta. --base auto (default) \
uses the last cached snapshot built before the current index state — every \
analyze command caches one, and one previous generation is kept under \
.codegraph/analysis/*.prev. The run also annotates the current snapshot with \
per-function complexity so the NEXT diff reports full before/after deltas."
    )]
    Diff(AnalyzeDiffArgs),
}

#[derive(Args)]
pub(crate) struct AnalyzeQueryArgs {
    /// The DSL query, e.g. 'fn("main") | callees | depth 3'
    #[arg(value_name = "dsl")]
    pub(crate) query: String,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Maximum result nodes
    #[arg(long = "max-nodes", value_name = "number", default_value = "50", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) max_nodes: usize,
    /// Include why-provenance: which operators/predecessors produced each row
    #[arg(long)]
    pub(crate) why: bool,
    /// Print the optimised query plan without executing it
    #[arg(long)]
    pub(crate) explain: bool,
    /// Annotate LCOV coverage before the query runs (enables `untested`)
    #[arg(long, value_name = "path")]
    pub(crate) lcov: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeComplexityArgs {
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Show the N most complex functions
    #[arg(short = 't', long, value_name = "number", default_value = "20", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: usize,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeCommunitiesArgs {
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Maximum members listed per community
    #[arg(long, value_name = "number", default_value = "8", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) sample: usize,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeDominatorsArgs {
    #[arg(value_name = "symbol")]
    pub(crate) symbol: String,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Maximum reachable nodes analyzed
    #[arg(short = 't', long, value_name = "number", default_value = "50", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: usize,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeSliceArgs {
    #[arg(value_name = "symbol")]
    pub(crate) symbol: String,
    /// Slice direction: "fwd" (what it influences) or "bwd" (what affects it)
    #[arg(long, value_name = "fwd|bwd", default_value = "fwd")]
    pub(crate) direction: String,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Maximum slice depth (call hops)
    #[arg(long, value_name = "number", default_value = "10", value_parser = super::clamped::<usize>(1, 100))]
    pub(crate) depth: usize,
    /// Value-level precision via per-function dataflow IR (needs byte
    /// offsets in the index; re-index pre-v5 projects to enable)
    #[arg(long = "value-level")]
    pub(crate) value_level: bool,
    /// Compact source-annotated report (one "name (file:line)" entry per
    /// line) plus the direct data-dependency set, rendered by the
    /// analysis engine's CPG facade. Fixed engine depth; --depth ignored.
    #[arg(long = "source")]
    pub(crate) source_annotated: bool,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeCyclesArgs {
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeImpactArgs {
    #[arg(value_name = "symbol")]
    pub(crate) symbol: String,
    /// Proposed new signature shown in the generated tasks
    #[arg(short = 's', long, value_name = "signature")]
    pub(crate) signature: Option<String>,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeTaintArgs {
    /// Source symbol (omit together with sink for --suggest mode)
    #[arg(value_name = "source-symbol")]
    pub(crate) source: Option<String>,
    /// Sink symbol
    #[arg(value_name = "sink-symbol")]
    pub(crate) sink: Option<String>,
    /// Suggest source/sink candidates by identifier naming instead of
    /// tracing paths (the default when no symbols are given)
    #[arg(long)]
    pub(crate) suggest: bool,
    /// Value-level precision via per-function dataflow IR (needs byte
    /// offsets in the index; re-index pre-v5 projects to enable)
    #[arg(long = "value-level")]
    pub(crate) value_level: bool,
    /// Compact source-annotated flow report (each flow rendered hop by
    /// hop as "name (file:line)" with sanitizer status), rendered by the
    /// analysis engine's CPG facade
    #[arg(long = "source")]
    pub(crate) source_annotated: bool,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Maximum intermediate nodes per path
    #[arg(long = "max-nodes", value_name = "number", default_value = "6", value_parser = super::clamped::<usize>(0, 32))]
    pub(crate) max_nodes: usize,
    /// Maximum suggested pairs (--suggest mode)
    #[arg(short = 't', long, value_name = "number", default_value = "20", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: usize,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeCoChangeArgs {
    /// Limit pairs to those touching this symbol
    #[arg(value_name = "symbol")]
    pub(crate) symbol: Option<String>,
    /// Minimum co-occurrence count for a pair to be reported
    #[arg(long = "min-support", value_name = "number", default_value = "2", value_parser = super::clamped(1, u32::MAX))]
    pub(crate) min_support: u32,
    /// Maximum commits mined from git log
    #[arg(long = "max-commits", value_name = "number", default_value = "500", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) max_commits: usize,
    /// Show the N strongest pairs
    #[arg(short = 't', long, value_name = "number", default_value = "25", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: usize,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeBugsArgs {
    /// Report only files changed since this git revision
    #[arg(long, value_name = "rev")]
    pub(crate) base: Option<String>,
    /// Run only this detector family (deviance, lint, compiler, codeql);
    /// repeatable. `compiler` and `codeql` run only when named
    #[arg(long = "detector", value_name = "name")]
    pub(crate) detectors: Vec<String>,
    /// Seconds to wait for the compiler detector's cargo run (default 300)
    #[arg(long = "compiler-wait", value_name = "secs")]
    pub(crate) compiler_wait: Option<String>,
    /// Seconds to wait for the CodeQL detector's run (default 300)
    #[arg(long = "codeql-wait", value_name = "secs")]
    pub(crate) codeql_wait: Option<String>,
    /// Include findings in test code
    #[arg(long)]
    pub(crate) tests: bool,
    /// Skip the ecosystem beliefs (`codegraph deps beliefs build`)
    #[arg(long = "no-ecosystem")]
    pub(crate) no_ecosystem: bool,
    /// Show at most N findings (default: 50, or all with --json)
    #[arg(short = 't', long, value_name = "number", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: Option<usize>,
    /// Also write the findings as SARIF 2.1.0 to FILE (`-` = stdout, in
    /// place of the report), for GitHub code scanning and other SARIF tools
    #[arg(long, value_name = "file")]
    pub(crate) sarif: Option<String>,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeReviewArgs {
    /// Only findings at FILE or FILE:LINE (project-relative)
    #[arg(long, value_name = "file[:line]")]
    pub(crate) at: Option<String>,
    /// Only this rule (e.g. arm-result-deviance)
    #[arg(long, value_name = "rule")]
    pub(crate) rule: Option<String>,
    /// Report only files changed since this git revision
    #[arg(long, value_name = "rev")]
    pub(crate) base: Option<String>,
    /// Run only this detector family (deviance, lint, rule, compiler, codeql,
    /// miri); repeatable. `compiler` and `codeql` run only when named
    #[arg(long = "detector", value_name = "name")]
    pub(crate) detectors: Vec<String>,
    /// Seconds to wait for the compiler detector's cargo run (default 300)
    #[arg(long = "compiler-wait", value_name = "secs")]
    pub(crate) compiler_wait: Option<String>,
    /// Seconds to wait for the CodeQL detector's run (default 300)
    #[arg(long = "codeql-wait", value_name = "secs")]
    pub(crate) codeql_wait: Option<String>,
    /// Also review the findings of these YAML rules (file or directory;
    /// repeatable)
    #[arg(long = "rules", value_name = "file|dir")]
    pub(crate) rules: Vec<String>,
    /// Also review the findings of this inline rule YAML (`-` = stdin)
    #[arg(long = "rule-text", value_name = "yaml|-")]
    pub(crate) rule_text: Vec<String>,
    /// Also review the findings of the built-in rules
    #[arg(long)]
    pub(crate) builtin: bool,
    /// Include findings in test code
    #[arg(long)]
    pub(crate) tests: bool,
    /// Review at most N findings
    #[arg(short = 't', long, value_name = "number", default_value = "10", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: usize,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeRulesArgs {
    /// Rule files or directories (same as --rules)
    #[arg(value_name = "rules")]
    pub(crate) paths: Vec<String>,
    /// Rule file or directory of *.yml/*.yaml (repeatable)
    #[arg(long = "rules", value_name = "file|dir")]
    pub(crate) rules: Vec<String>,
    /// Inline rule YAML; `-` reads it from stdin (repeatable)
    #[arg(long = "rule-text", value_name = "yaml|-")]
    pub(crate) rule_text: Vec<String>,
    /// Include the built-in rules
    #[arg(long)]
    pub(crate) builtin: bool,
    /// Leave out the project's saved rules (.codegraph/rules/*.yaml)
    #[arg(long = "no-saved")]
    pub(crate) no_saved: bool,
    /// Also show findings judged fp or wontfix (`codegraph findings judge`)
    #[arg(long)]
    pub(crate) all: bool,
    /// Validate the rules and run their examples (no index needed)
    #[arg(long)]
    pub(crate) check: bool,
    /// Score the rules on a bugbench corpus directory (with
    /// ground_truth.jsonl): precision, recall, base rate, keep/discard
    #[arg(long, value_name = "corpus-dir")]
    pub(crate) score: Option<String>,
    /// --score: Juliet testcases per CWE (default 40), or pairs (default all)
    #[arg(long, value_name = "n")]
    pub(crate) sample: Option<String>,
    /// --score: sampling seed (bugbench's default, 1)
    #[arg(long, value_name = "n", default_value = "1")]
    pub(crate) seed: String,
    /// --score: line slack (default 3; pairs 5)
    #[arg(long, value_name = "n")]
    pub(crate) slack: Option<String>,
    /// --score: where units are staged and indexed (default:
    /// rulescore-work beside the corpus)
    #[arg(long, value_name = "dir")]
    pub(crate) work: Option<String>,
    /// --score: units indexed at once
    #[arg(long, value_name = "n", default_value = "4")]
    pub(crate) jobs: String,
    /// --score: stop after this many seconds; rerun with --cursor to resume
    #[arg(long, value_name = "secs")]
    pub(crate) deadline: Option<String>,
    /// --score: resume a run cut by its deadline
    #[arg(long, value_name = "cursor")]
    pub(crate) cursor: Option<String>,
    /// Report only files changed since this git revision
    #[arg(long, value_name = "rev")]
    pub(crate) base: Option<String>,
    /// Include findings in test code
    #[arg(long)]
    pub(crate) tests: bool,
    /// Show at most N findings (default: 50, or all with --json)
    #[arg(short = 't', long, value_name = "number", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: Option<usize>,
    /// Also write the findings as SARIF 2.1.0 to FILE (`-` = stdout, in
    /// place of the report), for GitHub code scanning and other SARIF tools
    #[arg(long, value_name = "file")]
    pub(crate) sarif: Option<String>,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeFuzzTargetsArgs {
    /// Only targets that reach the function containing FILE:LINE
    #[arg(long, value_name = "file:line")]
    pub(crate) finding: Option<String>,
    /// Only targets that reach this function (qualified name or path)
    #[arg(long, value_name = "qname")]
    pub(crate) function: Option<String>,
    /// Skip running the bug detectors (faster; no findings feature)
    #[arg(long = "no-findings")]
    pub(crate) no_findings: bool,
    /// Show the N best targets
    #[arg(short = 't', long, value_name = "number", default_value = "20", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: usize,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeFuzzHarnessArgs {
    /// The function to fuzz (qualified name or public path)
    #[arg(long, value_name = "qname")]
    pub(crate) function: Option<String>,
    /// Or: the best target reaching this FILE:LINE
    #[arg(long, value_name = "file:line")]
    pub(crate) finding: Option<String>,
    /// cargo-fuzz directory (default: <crate>/fuzz)
    #[arg(long, value_name = "dir")]
    pub(crate) out: Option<String>,
    /// Overwrite an existing target file with other content
    #[arg(long)]
    pub(crate) force: bool,
    /// Print the harness without writing it
    #[arg(long = "dry-run")]
    pub(crate) dry_run: bool,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeFuzzRunArgs {
    /// cargo-fuzz target name (fuzz_targets/<name>.rs)
    #[arg(long, value_name = "name")]
    pub(crate) target: String,
    /// Fuzzing time in seconds (1-3600)
    #[arg(long, value_name = "number", default_value = "60", value_parser = super::clamped::<u64>(1, 3600))]
    pub(crate) seconds: u64,
    /// Replay this input once instead of fuzzing
    #[arg(long, value_name = "file")]
    pub(crate) input: Option<String>,
    /// cargo-fuzz directory (default: <project>/fuzz)
    #[arg(long = "fuzz-dir", value_name = "dir")]
    pub(crate) fuzz_dir: Option<String>,
    /// Sanitizer (address, none, ...); cargo-fuzz's default otherwise
    #[arg(long, value_name = "name")]
    pub(crate) sanitizer: Option<String>,
    /// Wall-clock limit for the build, in seconds
    #[arg(long = "build-timeout", value_name = "number", default_value = "900", value_parser = super::clamped::<u64>(10, 7200))]
    pub(crate) build_timeout: u64,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeCodeqlArgs {
    /// CodeQL language to analyse (java, javascript, python, ruby, go, cpp,
    /// csharp, rust, swift; repeatable). Default: every language indexed
    #[arg(long = "language", value_name = "lang")]
    pub(crate) languages: Vec<String>,
    /// Suite name (security-extended, code-scanning, …), query pack, or
    /// .ql/.qls file (repeatable). Default: security-and-quality
    #[arg(long = "suite", value_name = "suite|pack|query")]
    pub(crate) suites: Vec<String>,
    /// Seconds to wait for the run before reporting it still running
    #[arg(long, value_name = "secs", default_value = "900")]
    pub(crate) wait: u64,
    /// Also run these YAML rules and merge agreeing findings (repeatable)
    #[arg(long = "rules", value_name = "file|dir")]
    pub(crate) rules: Vec<String>,
    /// Also run the built-in rules and merge agreeing findings
    #[arg(long)]
    pub(crate) builtin: bool,
    /// Include findings in test code
    #[arg(long)]
    pub(crate) tests: bool,
    /// Show at most N findings (default: 50, or all with --json)
    #[arg(short = 't', long, value_name = "number", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: Option<usize>,
    /// Also write the findings as SARIF 2.1.0 to FILE (`-` = stdout, in
    /// place of the report), for GitHub code scanning and other SARIF tools
    #[arg(long, value_name = "file")]
    pub(crate) sarif: Option<String>,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeMiriArgs {
    /// Aim at the function containing FILE:LINE (repeatable)
    #[arg(long, value_name = "file:line", conflicts_with = "all_unsafe")]
    pub(crate) finding: Vec<String>,
    /// Aim at this function, qualified name or public path (repeatable)
    #[arg(long, value_name = "qname", conflicts_with = "all_unsafe")]
    pub(crate) function: Vec<String>,
    /// Aim at every function with an unsafe block or modifier (default)
    #[arg(long = "all-unsafe")]
    pub(crate) all_unsafe: bool,
    /// Wall-clock limit per test run, in seconds (the process group is killed)
    #[arg(long, value_name = "number", default_value = "120", value_parser = super::clamped::<u64>(1, 7200))]
    pub(crate) seconds: u64,
    /// Wall-clock limit per test-binary build, in seconds
    #[arg(long = "build-timeout", value_name = "number", default_value = "900", value_parser = super::clamped::<u64>(10, 7200))]
    pub(crate) build_timeout: u64,
    /// Run at most N tests (existing tests and harness inputs)
    #[arg(long = "max-tests", value_name = "number", default_value = "16", value_parser = super::clamped::<usize>(1, 1000))]
    pub(crate) max_tests: usize,
    /// Aliasing model: stacked (Miri's default), tree, or none
    #[arg(long, value_name = "model", default_value = "stacked")]
    pub(crate) borrows: String,
    /// Allow integer-to-pointer casts (drop -Zmiri-strict-provenance)
    #[arg(long = "permissive-provenance")]
    pub(crate) permissive_provenance: bool,
    /// Let the program use files, the clock and the environment
    /// (-Zmiri-disable-isolation)
    #[arg(long = "disable-isolation")]
    pub(crate) disable_isolation: bool,
    /// Do not report memory leaks (-Zmiri-ignore-leaks)
    #[arg(long = "ignore-leaks")]
    pub(crate) ignore_leaks: bool,
    /// Extra MIRIFLAGS (repeatable)
    #[arg(long = "miri-flag", value_name = "flag", allow_hyphen_values = true)]
    pub(crate) miri_flag: Vec<String>,
    /// Let cargo use the network (default: --offline)
    #[arg(long)]
    pub(crate) online: bool,
    /// CARGO_TARGET_DIR for the Miri builds (default: cargo's)
    #[arg(long = "target-dir", value_name = "dir")]
    pub(crate) target_dir: Option<String>,
    /// Do not generate harnesses for functions no test reaches
    #[arg(long = "no-harness")]
    pub(crate) no_harness: bool,
    /// Show the plan (tests, harnesses) without running Miri or writing files
    #[arg(long = "dry-run")]
    pub(crate) dry_run: bool,
    /// Map an existing Miri output (a file, or - for stdin) instead of running
    #[arg(long, value_name = "file")]
    pub(crate) log: Option<String>,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeRiskArgs {
    /// Git revision to compare the working tree with
    #[arg(long, value_name = "rev", default_value = "HEAD")]
    pub(crate) base: String,
    /// Impact depth counted as a function's dependents
    #[arg(short = 'd', long, value_name = "number", default_value = "2", value_parser = super::clamped::<u32>(1, 10))]
    pub(crate) depth: u32,
    /// How many caller hops to search for tests
    #[arg(long = "test-depth", value_name = "number", default_value = "4", value_parser = super::clamped::<u32>(1, 10))]
    pub(crate) test_depth: u32,
    /// List only functions no test reaches
    #[arg(long)]
    pub(crate) untested: bool,
    /// Show at most N functions
    #[arg(short = 't', long, value_name = "number", default_value = "30", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: usize,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeCoverageArgs {
    /// Path to an LCOV-format coverage file (e.g. coverage/lcov.info)
    #[arg(long, value_name = "path")]
    pub(crate) lcov: String,
    /// List only untested functions
    #[arg(long)]
    pub(crate) untested: bool,
    /// Show at most N functions
    #[arg(short = 't', long, value_name = "number", default_value = "50", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: usize,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeValidateArgs {
    #[arg(value_name = "symbol")]
    pub(crate) symbol: String,
    /// Parameter count before the edit
    #[arg(long = "params-before", value_name = "number")]
    pub(crate) params_before: usize,
    /// Parameter count after the edit
    #[arg(long = "params-after", value_name = "number")]
    pub(crate) params_after: usize,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeTraitsArgs {
    /// Limit output to this trait/type (exact name or qualified suffix)
    #[arg(value_name = "type")]
    pub(crate) type_name: Option<String>,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeCentralityArgs {
    /// Show the N most central symbols
    #[arg(short = 't', long, value_name = "number", default_value = "20", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: usize,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeCriticalArgs {
    /// Show at most N nodes and N edges
    #[arg(short = 't', long, value_name = "number", default_value = "25", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: usize,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeExportArgs {
    /// Output format (only "dot" is supported)
    #[arg(short = 'f', long, value_name = "format", default_value = "dot")]
    pub(crate) format: String,
    /// Export only this symbol's neighborhood instead of the whole graph
    #[arg(short = 's', long, value_name = "symbol")]
    pub(crate) symbol: Option<String>,
    /// Neighborhood depth around --symbol (hops, both directions)
    #[arg(short = 'd', long, value_name = "number", default_value = "2", value_parser = super::clamped::<usize>(1, 64))]
    pub(crate) depth: usize,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeTypesArgs {
    #[arg(value_name = "symbol")]
    pub(crate) symbol: String,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeGenericsArgs {
    /// Limit output to this symbol (exact name or qualified suffix)
    #[arg(value_name = "symbol")]
    pub(crate) symbol: Option<String>,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeBoundariesArgs {
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeCapabilitiesArgs {
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeSchemaArgs {
    /// Payload kind (e.g. query_result)
    #[arg(value_name = "kind")]
    pub(crate) kind: String,
    /// Output as JSON (the schema is already JSON; printed identically)
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeStatsArgs {
    /// Add per-node reachability counts (exact on small graphs,
    /// HyperLogLog estimates on large ones)
    #[arg(long = "estimate-reachability")]
    pub(crate) estimate_reachability: bool,
    /// Show the N widest-reaching nodes
    #[arg(short = 't', long, value_name = "number", default_value = "10", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: usize,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeCfgArgs {
    #[arg(value_name = "symbol")]
    pub(crate) symbol: String,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeDataflowArgs {
    #[arg(value_name = "symbol")]
    pub(crate) symbol: String,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}

#[derive(Args)]
pub(crate) struct AnalyzeDiffArgs {
    /// Base snapshot: "auto", or a path to a snapshot file / cache directory
    #[arg(long, value_name = "snapshot|auto", default_value = "auto")]
    pub(crate) base: String,
    /// Impact BFS depth from the changed/added/removed symbols
    #[arg(long, value_name = "number", default_value = "3", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) depth: usize,
    /// Maximum entries listed per section
    #[arg(short = 't', long, value_name = "number", default_value = "50", value_parser = super::clamped(1, usize::MAX))]
    pub(crate) top: usize,
    /// Project path
    #[arg(short = 'p', long, value_name = "path")]
    pub(crate) path: Option<String>,
    /// Rebuild the analysis graph from the index, ignoring the cached snapshot
    #[arg(long = "no-cache")]
    pub(crate) no_cache: bool,
    /// Output as JSON
    #[arg(short = 'j', long)]
    pub(crate) json: bool,
}
