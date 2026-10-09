# MCP tools

The MCP surface (`src/mcp/`). Binding rules: CLAUDE.md "MCP server"; history:
docs/evidence.md#mcp-tools.

## Tool set

**12 tools by default** (`DEFAULT_MCP_TOOLS` in
`registry/filters.rs`: `search, callers, callees, impact, node, explore,
status, files, history, tests, diagnostics, grep`), listed on every project
regardless of size — there is no small-repo gating. `arch, xref, paths` are
opt-in through the `CODEGRAPH_MCP_TOOLS` allowlist (comma-separated short
names), as are `recall` (cross-session memory, opt-in until measured),
`projects` (the atlas's projects, links and dependencies) and `rules`
(bug-rule authoring, `src/mcp/tools/rules/`; see "Rules engine"), for 18 in
all. `diagnostics` (`src/diagnostics/`) and `rules` are the tools that are not
read-only. `diagnostics` runs `cargo check|clippy --offline` or the project's
own `node_modules/.bin/tsc`, detached with output under
`.codegraph/diagnostics/`, waits at most `wait` seconds, and a later call
picks up a run still going — never an unbounded block. `rules` writes
`.codegraph/rules/` (`save`) and a score's work dir (`score`: at most `wait` ≤
55 s, an index the deadline cuts finishes in the background, `nextCursor`
resumes).

## grep

`grep` (`src/mcp/tools/text/`) is text search over the *indexed* files read
fresh from disk (so the indexer's ignore rules hold): Rust/ripgrep regex
syntax (grep's `\|` also alternates), `-i`/`-w`/`-F`, file/dir/glob scope, and
`mode` lines|count|files (`-c`/`-l`). Files are ranked (code > tests > docs >
generated; comment and `mod tests` lines last); hits go out the way agents
read them — `N: text` lines grouped under their innermost indexed symbol,
optional `before`/`after` context as verbatim `N- text` (snapping to a
definition at most twice the window) — with the file's `count` and `more` for
what was left out; config values (YAML/TOML/properties) are withheld (bare
`N`). It is bounded by a 3s deadline (`CODEGRAPH_GREP_DEADLINE_MS`) and a 2
GiB byte budget (`CODEGRAPH_GREP_MAX_BYTES`); a search that runs out returns
`incomplete` with a `nextCursor` that resumes at the first unsearched file
(candidates are path-ordered, so a page is always a searched prefix; a page
past the 40-row cap re-searches the same range — with 4x the deadline, since
it already finished once — to rank it identically).

## Agent-shaped parameters and the source ledger

Keep `server_instructions.rs` naming exactly the default set. The surface is
shaped by mined agent behaviour: `search`/`node` take a `symbols` batch
(agents otherwise grep `a|b|c`), `search` takes `projectPaths` for several
indexes in one call, `callers`/`callees` take `depth` (1–5, default 1; past
one hop each row carries its `hop` and, from hop 2, the `via` row it was
reached through — the shortest hop wins when rows of several definitions
meet), and every tool that emits source (`LEDGER_TOOLS` in
`service/execution.rs`: explore, node — file view AND symbol `code`, rules —
`variant`'s function window, `kind: ruleVariant`) gets the per-connection
ledger (`explore_session`) injected and records into it, so a re-read of
unchanged lines returns `alreadySent`. `grep` is a ledger tool too, but its
one-line (possibly clipped) hits are recorded apart
(`explore_session/grep.rs`, injected as `_cgGrepSession`): explore's
allocation treats any recorded range as the file being held, so grep must
never write into the source ranges. It reads both and lists hits the session
holds as `alreadySent` line numbers. The service records the result *after*
the MCP projection (what actually went out), never a cancelled call's. A new
source-emitting tool must join `LEDGER_TOOLS`, honour the ledger, and be
understood by `explore_session::emissions`. Every structured field must be
declared in its output schema — the payloads set `additionalProperties:
false`, and clients reject undeclared fields.

## Wire shape

**Wire shape** (`ToolResult::into_mcp_projection`): a tool with an output
schema sends `structuredContent` and, as its one text block, that payload as
compact JSON (the spec's SHOULD; hosts show the model the text, so the payload
IS the token cost — keep it free of request echoes, ids, and derivable fields;
rows are `output::SymbolRow`/`SymbolRef`, file-grouped `FileSymbols` where
paths would repeat — `output/graph.rs`). Every tool declares one, keeping its
human `text()` unchanged for the CLI and tests; a miss is a success payload
with `notFound: true`, and payloads are fitted to the budget with
`output::fitted`. The text-only projection (text as-is, no JSON envelope)
remains for a tool that has none.

## Notices and output budget

Hosts rarely show `_meta`, so the projection also puts `_meta.notices` (stale
files, auto-sync off, worktree mismatch, old extractor — `NoticeKind`) where
the model reads: a `notices` array right after `kind` in the payload (every
success schema declares it — `output/notices.rs`), or leading `⚠️` lines of a
text result. Handlers only record notices, so the CLI's text never changes.
Every result is bounded by `format::mcp_output_budget()` (24K chars default;
`CODEGRAPH_MAX_OUTPUT_CHARS` overrides, `0` = unbounded): tools shape their
own payloads first — whole rows/lines with a `truncated` flag, `files` pages
with `nextCursor` — and the generic `cap_structured_content` is only a last
resort. The CLI prints the human text instead, which stays unbounded unless
the env var is set.

## Adding a tool

To add a tool, update the domain-shaped `src/mcp/tools/` tree: (1) route the tool
in `handlers.rs`/`ToolHandler::execute()`; (2) add the handler in the owning
domain module (`graph/`, `explore/`, `admin/`, etc.), getting the graph via
`self.get_code_graph(...)` or bridging with
`analysis_bridge::build_analysis_graph_cached_with_options`; (3) register the
schema in `registry/` using the shared schema builders and
`read_only_annotations()`; (4) keep the registration-shape test
`tool_definition_json_has_stable_key_order` (`handlers.rs`) green — it guards
names and schemas; (5) add a functional test in `tests/mcp_tools_test.rs`.
Heavy analyses may ALSO ship as `codegraph analyze …` CLI subcommands mirrored
by `src/analyze/reports/` report fns.

## Call confidence and unresolved calls

**Call rows say how sure they are; callees say where the graph is blind**
(`resolution/unresolved_calls.rs`, `EdgeNote`). A callers/callees/node/
explore row carries `confidence` + `resolvedBy` only for a guess
(`Edge::guess`: confidence < `SURE_CONFIDENCE` 0.9 — a pick among same-named
candidates, word overlap, fuzzy, cross-language), or a heuristic edge's
synthesizer; sure rows stay bare. Callees (and node) list the calls left in
`unresolved_refs` — exactly the refs that resolved nowhere, in-project or
external — as written (args `(..)`, PHP `->`, a dropped receiver `.m`), one
entry per name with its lines, `unknown` first: `external` when the qualifier
is a PHP class or an import the project does not define, or nothing in the
project that such a call can run (same runtime; a member call a method, a bare
PHP call a function, a PHP scope `scopeM` for `->m()`) bears the called name;
else `unknown`. Callers add `possibleCallers` (unresolved, non-external calls
naming the symbol; one table scan). Query time only, no index change.
