//! Where a variable's value comes from (`flow_defs()`): its definitions and reads in a function,
//! each read with the definitions that can reach it along the graph's paths (reaching
//! definitions). The events are the MIR driver's (`FlowGraph::dataflow`, each in its MIR block,
//! followed through the blocks the view merged); a definition is named by its line.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::Serialize;
use serde_json::Value;

use super::graph::{BlockId, FlowGraph};

/// One definition or read of the variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DefUse {
    /// `def` or `use`.
    pub kind: String,
    pub line: u32,
    pub col: u32,
    /// How a definition defines it: `parameter`, `+=`, `&mut passed on`, `via self` (an event
    /// on the whole of `self` for `self.x`), ...
    #[serde(skip_serializing_if = "String::is_empty")]
    pub how: String,
    /// The view's block it happens in; `None` when no block of the view holds its line.
    pub block: Option<BlockId>,
    /// A read's reaching definitions, by line; empty when none in the function reaches it (a
    /// value from outside: a caller's argument, a field, a global).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Vec<u32>>,
}

/// The definitions and reads of `var` (a local, or a field path such as `self.limit`: an event
/// on it, on a part of it, or on all of `self` counts) in `graph`, in source order. `None` when
/// the graph carries no def/use facts (only rustc MIR graphs do).
pub fn def_use(graph: &FlowGraph, var: &str) -> Option<Vec<DefUse>> {
    let dataflow = graph.dataflow.as_ref()?;
    let events = events(graph, dataflow, var);
    Some(reach(graph, events))
}

/// An event before reaching definitions: kind, line, col, how, and the block the driver put it
/// in (in the view).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Event {
    def: bool,
    line: u32,
    col: u32,
    how: String,
    block: Option<BlockId>,
}

fn events(graph: &FlowGraph, dataflow: &[Value], var: &str) -> Vec<Event> {
    let kept: HashSet<BlockId> = graph.blocks.iter().map(|block| block.id).collect();
    let field_of = format!("{var}.");
    let mut seen = HashSet::new();
    let mut events = Vec::new();
    for item in dataflow {
        let Some(name) = item["var"].as_str() else {
            continue;
        };
        let whole = format!("{name}.");
        if !(name == var || name.starts_with(&field_of) || var.starts_with(&whole)) {
            continue;
        }
        let mut how = item["how"].as_str().unwrap_or_default().to_string();
        if name != var {
            how = if how.is_empty() {
                format!("via {name}")
            } else {
                format!("{how}, via {name}")
            };
        }
        let block = item["block"]
            .as_i64()
            .map(|block| graph.merged_into.get(&block).copied().unwrap_or(block))
            .filter(|block| kept.contains(block));
        let event = Event {
            def: item["kind"].as_str() == Some("def"),
            line: item["line"].as_u64().unwrap_or(0) as u32,
            col: item["col"].as_u64().unwrap_or(1).max(1) as u32,
            how,
            block,
        };
        if seen.insert((event.line, event.def, event.how.clone(), event.block)) {
            events.push(event);
        }
    }
    events
}

/// The view's blocks whose lines hold `line`, narrowest first (later in the graph on a tie): a
/// compiler graph spreads one source line over several blocks.
fn blocks_at(graph: &FlowGraph, line: u32) -> Vec<BlockId> {
    let mut found: Vec<(u32, std::cmp::Reverse<usize>, BlockId)> = graph
        .blocks
        .iter()
        .enumerate()
        .filter_map(|(order, block)| {
            let [first, last] = block.lines?;
            (first <= line && line <= last).then_some((
                last - first,
                std::cmp::Reverse(order),
                block.id,
            ))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, _, block)| block).collect()
}

/// Reaching definitions over the view. A definition holds in every block of its line (the paths
/// after it run there), a read sits in the narrowest; each event is answered once.
fn reach(graph: &FlowGraph, events: Vec<Event>) -> Vec<DefUse> {
    let ids: HashSet<BlockId> = graph.blocks.iter().map(|block| block.id).collect();
    // (event index) placed in each block, and the block each event is answered in.
    let mut placed: HashMap<BlockId, Vec<usize>> = HashMap::new();
    let mut shown: HashMap<usize, BlockId> = HashMap::new();
    for (index, event) in events.iter().enumerate() {
        let candidates = if event.how == "parameter" && ids.contains(&graph.entry) {
            vec![graph.entry]
        } else if let Some(block) = event.block {
            vec![block]
        } else {
            blocks_at(graph, event.line)
        };
        let Some(&first) = candidates.first() else {
            continue;
        };
        let into = if event.def {
            &candidates[..]
        } else {
            &candidates[..1]
        };
        for block in into {
            placed.entry(*block).or_default().push(index);
        }
        shown.insert(index, first);
    }
    // In a block, reads on a line run before its definitions (`x = x + 1`), a parameter first.
    for items in placed.values_mut() {
        items.sort_by_key(|&index| {
            let event = &events[index];
            (event.line, event.def && event.how != "parameter", event.col)
        });
    }
    let defines: HashMap<BlockId, u32> = placed
        .iter()
        .filter_map(|(&block, items)| {
            items
                .iter()
                .rev()
                .find(|&&index| events[index].def)
                .map(|&index| (block, events[index].line))
        })
        .collect();
    let reach_in = reaching_in(graph, &defines);
    let mut answered: Vec<DefUse> = Vec::new();
    for (&block, items) in &placed {
        let mut current = reach_in.get(&block).cloned().unwrap_or_default();
        for &index in items {
            let event = &events[index];
            let from = if event.def {
                current = BTreeSet::from([event.line]);
                None
            } else {
                Some(current.iter().copied().collect())
            };
            if shown.get(&index) == Some(&block) {
                answered.push(DefUse {
                    kind: if event.def { "def" } else { "use" }.to_string(),
                    line: event.line,
                    col: event.col,
                    how: event.how.clone(),
                    block: Some(block),
                    from,
                });
            }
        }
    }
    answered.sort_by(|a, b| {
        (a.line, a.kind == "def", a.col, a.block).cmp(&(b.line, b.kind == "def", b.col, b.block))
    });
    answered
}

/// The definition lines that reach each block's start, to a fixed point. `defines` is the last
/// definition in each block that has one: it is all that leaves that block.
fn reaching_in(
    graph: &FlowGraph,
    defines: &HashMap<BlockId, u32>,
) -> HashMap<BlockId, BTreeSet<u32>> {
    let mut preds: HashMap<BlockId, Vec<BlockId>> = HashMap::new();
    for block in &graph.blocks {
        for edge in &block.succ {
            preds.entry(edge.to).or_default().push(block.id);
        }
    }
    let leaving = |block: BlockId, incoming: &BTreeSet<u32>| match defines.get(&block) {
        Some(&line) => BTreeSet::from([line]),
        None => incoming.clone(),
    };
    let mut reach_in: HashMap<BlockId, BTreeSet<u32>> = HashMap::new();
    let mut reach_out: HashMap<BlockId, BTreeSet<u32>> = graph
        .blocks
        .iter()
        .map(|block| (block.id, leaving(block.id, &BTreeSet::new())))
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for block in &graph.blocks {
            let incoming: BTreeSet<u32> = preds
                .get(&block.id)
                .into_iter()
                .flatten()
                .flat_map(|pred| reach_out[pred].iter().copied())
                .collect();
            let out = leaving(block.id, &incoming);
            if reach_in.get(&block.id) != Some(&incoming) || reach_out[&block.id] != out {
                reach_in.insert(block.id, incoming);
                reach_out.insert(block.id, out);
                changed = true;
            }
        }
    }
    reach_in
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::flow::graph::Block;

    fn block(id: BlockId, succ: &[BlockId], lines: [u32; 2]) -> Block {
        Block {
            id,
            lines: Some(lines),
            kind: "goto".into(),
            succ: succ.iter().map(|&to| Block::edge(to, "")).collect(),
            ..Block::default()
        }
    }

    /// `fn f(mut n: u32) { if n > 9 { n = 9; } let m = n; ... }`: the read of `n` on line 4 is
    /// reached by the parameter (line 1) and the assignment (line 3).
    fn graph(dataflow: Value) -> FlowGraph {
        let mut graph = FlowGraph::for_test(
            "f",
            vec![
                block(0, &[1, 2], [1, 2]),
                block(1, &[2], [3, 3]),
                block(2, &[], [4, 5]),
            ],
        );
        graph.dataflow = serde_json::from_value(dataflow).ok();
        graph.merged_into = [(7, 1)].into_iter().collect();
        graph
    }

    #[test]
    fn a_read_names_every_definition_that_reaches_it() {
        let graph = graph(json!([
            {"line": 1, "col": 6, "var": "n", "kind": "def", "how": "parameter", "block": 0},
            {"line": 2, "col": 8, "var": "n", "kind": "use", "how": "", "block": 0},
            {"line": 3, "col": 5, "var": "n", "kind": "def", "how": "", "block": 7},
            {"line": 4, "col": 13, "var": "n", "kind": "use", "how": "", "block": 2},
            {"line": 4, "col": 9, "var": "m", "kind": "def", "how": "", "block": 2},
            {"line": 5, "col": 1, "var": "n.len", "kind": "use", "how": "", "block": 2},
        ]));
        let event = |kind: &str, line, col, how: &str, block, from: Option<Vec<u32>>| DefUse {
            kind: kind.into(),
            line,
            col,
            how: how.into(),
            block: Some(block),
            from,
        };
        assert_eq!(
            def_use(&graph, "n").unwrap(),
            [
                event("def", 1, 6, "parameter", 0, None),
                event("use", 2, 8, "", 0, Some(vec![1])),
                // Merged block 7 is block 1 in the view.
                event("def", 3, 5, "", 1, None),
                event("use", 4, 13, "", 2, Some(vec![1, 3])),
                event("use", 5, 1, "via n.len", 2, Some(vec![1, 3])),
            ]
        );
    }

    #[test]
    fn a_read_nothing_reaches_comes_from_outside_and_no_facts_is_none() {
        let graph = graph(json!([
            {"line": 4, "col": 3, "var": "self.limit", "kind": "use", "how": "", "block": 2},
        ]));
        let found = def_use(&graph, "self.limit").unwrap();
        assert_eq!(found[0].from, Some(vec![]));
        let mut bare = graph.clone();
        bare.dataflow = None;
        assert_eq!(def_use(&bare, "x"), None);
    }
}
