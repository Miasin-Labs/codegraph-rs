//! `codegraph_callers` / `codegraph_callees`, across graphs.
//!
//! In-project answers come first and are unchanged. Callees add the
//! targets of the symbol's external edges (dependency shards, linked
//! projects), followed into their graphs; callers add the callers in
//! every project that uses this code. A symbol that lives in another
//! graph (`serde_json::from_str`, or `graph: "serde_json"`) is answered
//! from that graph, and its callers from every project using it.

use std::collections::HashMap;

use serde_json::{Map, Value};

use super::super::context::ToolHandler;
use super::super::format::{mcp_output_budget, num_or};
use super::super::output::{
    CallRow,
    CallsOutput,
    CrossCallersOutput,
    EdgeNote,
    ExternalRef,
    ForeignCallsOutput,
    PossibleCallersOutput,
    SymbolRef,
    Trim,
    UnresolvedRow,
    fitted,
    foreign_ref,
};
use super::super::schema::ToolResult;
use super::federated::{
    CALL_KINDS,
    cross_callers_section,
    external_edges_of,
    followed_line,
    foreign_node_line,
    graph_arg,
};
use crate::codegraph::CodeGraph;
use crate::error::Result;
use crate::federation::{Followed, ForeignSymbol, GraphId, GraphSet};
use crate::resolution::unresolved_calls::{
    PossibleCallers,
    UnresolvedCall,
    possible_callers,
    unresolved_calls,
};
use crate::types::{Node, NodeKind, NodeRef};
use crate::utils::clamp;

/// In-project definitions whose dependents are looked up across projects.
const CROSS_TARGETS: usize = 8;

/// The most hops `depth` follows.
const MAX_DEPTH: f64 = 5.0;

/// Possible callers listed as written; the rest are counted.
const POSSIBLE_CALLER_SITES: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Callers,
    Callees,
}

impl Direction {
    fn noun(self) -> &'static str {
        match self {
            Self::Callers => "callers",
            Self::Callees => "callees",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Callers => "Callers",
            Self::Callees => "Callees",
        }
    }
}

impl ToolHandler {
    pub(in crate::mcp::tools) fn handle_callers(
        &self,
        args: &Map<String, Value>,
    ) -> Result<ToolResult> {
        self.handle_calls(args, Direction::Callers)
    }

    pub(in crate::mcp::tools) fn handle_callees(
        &self,
        args: &Map<String, Value>,
    ) -> Result<ToolResult> {
        self.handle_calls(args, Direction::Callees)
    }

    fn handle_calls(&self, args: &Map<String, Value>, direction: Direction) -> Result<ToolResult> {
        let symbol = match self.validate_string(args.get("symbol"), "symbol") {
            Ok(s) => s,
            Err(r) => return Ok(r),
        };
        let cg = self.get_code_graph(args.get("projectPath").and_then(|v| v.as_str()))?;
        let limit = clamp(num_or(args, "limit", 20.0), 1.0, 100.0) as usize;
        let depth = clamp(num_or(args, "depth", 1.0), 1.0, MAX_DEPTH) as u32;
        let graph = graph_arg(args);
        let fed = self.federation();
        let kind = direction.noun();

        let all_matches = match graph {
            Some(_) => None,
            None => Some(self.find_all_symbols(&cg, &symbol)?),
        };
        let Some(all_matches) = all_matches.filter(|matches| !matches.nodes.is_empty()) else {
            let foreign = fed
                .as_ref()
                .map(|fed| self.foreign_symbols(fed, &cg, &symbol, graph.as_deref()))
                .unwrap_or_default();
            return match (fed.as_ref(), foreign.is_empty()) {
                (Some(fed), false) => {
                    let (text, sections) =
                        foreign_calls(fed, &cg, &symbol, &foreign, direction, limit, depth);
                    let mut output = CallsOutput::new(kind);
                    output.not_found = sections.is_empty();
                    output.foreign = sections;
                    self.calls_result(&text, &output)
                }
                _ => self.calls_result(
                    &not_found(&symbol, graph.as_deref()),
                    &CallsOutput::not_found(kind),
                ),
            };
        };

        // Aggregate across all matching symbols, remembering which definition
        // each row reaches (a symbol reaching two of them is listed once, at
        // its nearest hop, else under the first).
        let mut related: Vec<Reached> = Vec::new();
        let mut row_of: HashMap<String, usize> = HashMap::new();
        for (index, node) in all_matches.nodes.iter().enumerate() {
            let refs = match direction {
                Direction::Callers => cg.get_callers(&node.id, Some(depth))?,
                Direction::Callees => cg.get_callees(&node.id, Some(depth))?,
            };
            for reached in with_hops(&node.id, refs, direction, index) {
                match row_of.get(&reached.node.id) {
                    Some(&at) if related[at].hop <= reached.hop => {}
                    Some(&at) => related[at] = reached,
                    None => {
                        row_of.insert(reached.node.id.clone(), related.len());
                        related.push(reached);
                    }
                }
            }
        }
        related.sort_by_key(|reached| reached.hop);
        let mut output = CallsOutput::new(kind);
        output.count = related.len();
        output.results_omitted = related.len().saturating_sub(limit);
        related.truncate(limit);
        let targets = target_labels(&all_matches.nodes);
        output.results = related
            .iter()
            .map(|reached| {
                reached.row(
                    targets
                        .as_ref()
                        .map(|labels| labels[reached.target].clone()),
                    depth,
                )
            })
            .collect();
        if all_matches.nodes.len() > 1 {
            output.matches = all_matches.nodes.iter().map(SymbolRef::from).collect();
        }
        let blind = match direction {
            Direction::Callees => {
                let ids: Vec<String> = all_matches.nodes.iter().map(|n| n.id.clone()).collect();
                let calls = unresolved_calls(&cg, &ids)?;
                output.unresolved_omitted = calls.len().saturating_sub(limit);
                output.unresolved = calls
                    .iter()
                    .take(limit)
                    .map(|call| {
                        let target = targets.as_ref().and_then(|labels| {
                            let at = ids.iter().position(|id| *id == call.source)?;
                            Some(labels[at].clone())
                        });
                        UnresolvedRow::new(call, target)
                    })
                    .collect();
                unresolved_section(&calls, limit)
            }
            Direction::Callers => {
                let callable = all_matches
                    .nodes
                    .iter()
                    .find(|node| matches!(node.kind, NodeKind::Function | NodeKind::Method));
                match callable {
                    Some(node) => {
                        let possible = possible_callers(&cg, node, POSSIBLE_CALLER_SITES)?;
                        output.possible_callers =
                            (possible.count > 0).then(|| PossibleCallersOutput::from(&possible));
                        possible_callers_section(&node.name, &possible)
                    }
                    None => String::new(),
                }
            }
        };

        let federated = match &fed {
            Some(fed) => match direction {
                Direction::Callees => {
                    let ids: Vec<String> = all_matches.nodes.iter().map(|n| n.id.clone()).collect();
                    let mut edges = external_edges_of(&cg, &ids, CALL_KINDS)?;
                    let omitted = edges.len().saturating_sub(limit);
                    edges.truncate(limit);
                    let followed = fed.follow_all(&edges);
                    output.external = followed.iter().map(ExternalRef::from).collect();
                    output.external_omitted = if followed.is_empty() { 0 } else { omitted };
                    external_callees_section(&followed, omitted)
                }
                Direction::Callers => {
                    let targets: Vec<Node> = all_matches
                        .nodes
                        .iter()
                        .take(CROSS_TARGETS)
                        .cloned()
                        .collect();
                    let cross = fed.callers_across(
                        &GraphId::project(cg.get_project_root()),
                        &targets,
                        None,
                        limit,
                    );
                    output.cross = CrossCallersOutput::from(&cross);
                    cross_callers_section(&cross, "Callers in other projects")
                }
            },
            None => String::new(),
        };

        if related.is_empty() && federated.is_empty() && blind.is_empty() {
            return self.calls_result(
                &format!(
                    "No {} found for \"{symbol}\"{}",
                    direction.noun(),
                    all_matches.note
                ),
                &output,
            );
        }
        let own = if related.is_empty() {
            format!("## {} of {symbol}: none in this project", direction.title())
        } else {
            call_list(
                &related,
                &format!("{} of {symbol}", direction.title()),
                depth,
            )
        };
        let formatted = format!("{own}{blind}{federated}{}", all_matches.note);
        self.calls_result(&formatted, &output)
    }

    /// The human text as-is (the CLI and tests read it) with the payload,
    /// bounded to the MCP budget: foreign sections go first, then other
    /// projects, then the tail of the results.
    fn calls_result(&self, text: &str, output: &CallsOutput) -> Result<ToolResult> {
        let payload = fitted(
            output,
            mcp_output_budget(),
            &[
                Trim::plain("foreign"),
                Trim::plain("otherProjects"),
                Trim::counted("external", "externalOmitted"),
                Trim::counted("unresolved", "unresolvedOmitted"),
                Trim::counted("results", "resultsOmitted"),
            ],
        );
        self.structured_result(&self.truncate_output(text), &payload)
    }

    // =========================================================================
    // codegraph_impact
}

/// How each matched definition is named in a row's `target`: its qualified
/// name, or with its place when two share one. `None` for a single match.
fn target_labels(matches: &[Node]) -> Option<Vec<String>> {
    if matches.len() < 2 {
        return None;
    }
    Some(
        matches
            .iter()
            .map(|node| {
                let shared = matches
                    .iter()
                    .filter(|other| other.qualified_name == node.qualified_name)
                    .count()
                    > 1;
                if shared {
                    format!(
                        "{} ({}:{})",
                        node.qualified_name, node.file_path, node.start_line
                    )
                } else {
                    node.qualified_name.clone()
                }
            })
            .collect(),
    )
}

/// A caller or callee `hop` calls away from the matched definition
/// `target`, reached through `via` (the previous hop) from hop 2 on.
struct Reached {
    node: Node,
    target: usize,
    edge: EdgeNote,
    hop: u32,
    via: Option<String>,
}

impl Reached {
    /// The payload row; `hop` and `via` only when the query went past the
    /// first hop.
    fn row(&self, target: Option<String>, depth: u32) -> CallRow {
        CallRow {
            symbol: SymbolRef::from(&self.node),
            target,
            edge: self.edge.clone(),
            hop: (depth > 1).then_some(self.hop),
            via: self.via.clone(),
        }
    }

    /// What the text adds to the row's line: how its edge was resolved when
    /// that is not sure, and past the first hop its hop.
    fn note(&self, depth: u32) -> String {
        let hop = match (&self.via, depth > 1) {
            (Some(via), _) => format!(" — hop {}, via {via}", self.hop),
            (None, true) => format!(" — hop {}", self.hop),
            (None, false) => String::new(),
        };
        format!("{}{hop}", self.edge.text())
    }
}

/// The rows of a layered traversal from `start` with their hops: each row's
/// edge joins it to a row of the layer before (or to `start`).
fn with_hops(start: &str, refs: Vec<NodeRef>, direction: Direction, target: usize) -> Vec<Reached> {
    let mut layer_of: HashMap<String, (u32, String)> = HashMap::new();
    layer_of.insert(start.to_string(), (0, String::new()));
    refs.into_iter()
        .map(|NodeRef { node, edge }| {
            let previous = match direction {
                Direction::Callers => &edge.target,
                Direction::Callees => &edge.source,
            };
            let (previous_hop, previous_name) = &layer_of[previous];
            let reached = Reached {
                target,
                edge: EdgeNote::of(&edge),
                hop: previous_hop + 1,
                via: (*previous_hop > 0).then(|| previous_name.clone()),
                node,
            };
            layer_of.insert(
                reached.node.id.clone(),
                (reached.hop, reached.node.qualified_name.clone()),
            );
            reached
        })
        .collect()
}

/// `- name (kind) - file:line` per row, past the first hop with its hop and
/// the row it was reached through.
fn call_list(rows: &[Reached], title: &str, depth: u32) -> String {
    let mut lines = vec![format!("## {title} ({} found)", rows.len()), String::new()];
    lines.extend(rows.iter().map(|row| {
        let node = &row.node;
        let location = if node.start_line > 0 {
            format!(":{}", node.start_line)
        } else {
            String::new()
        };
        format!(
            "- {} ({}) - {}{location}{}",
            node.name,
            node.kind.as_str(),
            node.file_path,
            row.note(depth)
        )
    }));
    lines.join("\n")
}

/// The unresolved calls, one line per status: `- unknown: name (lines), …`.
fn unresolved_section(calls: &[UnresolvedCall], limit: usize) -> String {
    if calls.is_empty() {
        return String::new();
    }
    let listed = &calls[..calls.len().min(limit)];
    let mut lines = vec![
        String::new(),
        format!("### Unresolved calls ({})", calls.len()),
        String::new(),
    ];
    for (status, external) in [("unknown", false), ("external", true)] {
        let entries: Vec<String> = listed
            .iter()
            .filter(|call| call.external == external)
            .map(|call| {
                let at: Vec<String> = call.lines.iter().map(u32::to_string).collect();
                format!("{} ({})", call.name, at.join(", "))
            })
            .collect();
        if !entries.is_empty() {
            lines.push(format!("- {status}: {}", entries.join(", ")));
        }
    }
    if calls.len() > listed.len() {
        lines.push(format!("- … +{} more", calls.len() - listed.len()));
    }
    lines.join("\n")
}

/// Unresolved calls elsewhere that name the symbol.
fn possible_callers_section(name: &str, possible: &PossibleCallers) -> String {
    if possible.count == 0 {
        return String::new();
    }
    let mut lines = vec![
        String::new(),
        format!(
            "### Possible callers ({} unresolved calls name `{name}`)",
            possible.count
        ),
        String::new(),
    ];
    lines.extend(
        possible
            .sites
            .iter()
            .map(|site| format!("- {}:{} `{}`", site.file, site.line, site.name)),
    );
    if possible.count > possible.sites.len() {
        lines.push(format!(
            "- … +{} more",
            possible.count - possible.sites.len()
        ));
    }
    lines.join("\n")
}

fn not_found(symbol: &str, graph: Option<&str>) -> String {
    match graph {
        Some(graph) => format!(
            "Symbol \"{symbol}\" not found in \"{graph}\" (a dependency with a built shard or a \
             linked project this project reaches)"
        ),
        None => format!("Symbol \"{symbol}\" not found in the codebase"),
    }
}

/// Callees in other graphs: each external call edge, followed.
fn external_callees_section(followed: &[Followed], omitted: usize) -> String {
    if followed.is_empty() {
        return String::new();
    }
    let mut lines = vec![
        String::new(),
        format!("### In other graphs ({})", followed.len() + omitted),
        String::new(),
    ];
    lines.extend(followed.iter().map(followed_line));
    if omitted > 0 {
        lines.push(format!("- … +{omitted} more"));
    }
    lines.join("\n")
}

/// Callers or callees of a symbol that lives in another graph: inside that
/// graph, and (callers) in every project using the graph.
fn foreign_calls(
    fed: &GraphSet,
    cg: &CodeGraph,
    symbol: &str,
    foreign: &[ForeignSymbol],
    direction: Direction,
    limit: usize,
    depth: u32,
) -> (String, Vec<ForeignCallsOutput>) {
    let mut sections = Vec::new();
    let mut outputs = Vec::new();
    for found in foreign {
        let traverser = found.graph.traverser();
        let refs = match direction {
            Direction::Callers => traverser.get_callers(&found.node.id, depth),
            Direction::Callees => traverser.get_callees(&found.node.id, depth),
        }
        .unwrap_or_default();
        let refs = with_hops(&found.node.id, refs, direction, 0);
        let omitted = refs.len().saturating_sub(limit);
        let mut lines = vec![format!(
            "## {} of {} ({}) in {} — {}:{} ({} found)",
            direction.title(),
            found.node.qualified_name,
            found.node.kind.as_str(),
            found.graph.label,
            found.node.file_path,
            found.node.start_line,
            refs.len()
        )];
        if !refs.is_empty() {
            lines.push(String::new());
        }
        lines.extend(refs.iter().take(limit).map(|reached| {
            foreign_node_line(&found.graph.label, &reached.node) + &reached.note(depth)
        }));
        if omitted > 0 {
            lines.push(format!("- … +{omitted} more"));
        }
        let mut output = ForeignCallsOutput {
            symbol: foreign_ref(&found.graph.label, &found.node),
            results: refs
                .iter()
                .take(limit)
                .map(|reached| reached.row(None, depth))
                .collect(),
            results_omitted: omitted,
            cross: CrossCallersOutput::default(),
        };
        if direction == Direction::Callers {
            let cross = fed.callers_across(
                &found.graph.id,
                std::slice::from_ref(&found.node),
                Some(cg.get_project_root()),
                limit,
            );
            output.cross = CrossCallersOutput::from(&cross);
            lines.push(cross_callers_section(
                &cross,
                &format!("Callers in projects using {}", found.graph.label),
            ));
        }
        sections.push(lines.join("\n"));
        outputs.push(output);
    }
    if sections.is_empty() {
        return (format!("Symbol \"{symbol}\" not found"), outputs);
    }
    (sections.join("\n\n"), outputs)
}
