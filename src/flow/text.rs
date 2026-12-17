//! A graph as text, one line per block (`flow_text()`): `B3  :1081  if <condition>`, its edges
//! under it (`├─ true → B4`), `↺` on an edge back to a loop head, `← B1, B2` where paths join.
//! Blocks are named by their ids in `flow()`'s JSON (`B<id>`, the exit `exit`), so the text and
//! the JSON name the same blocks.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::graph::{Block, BlockId, FlowGraph};
use super::tidy::loop_back_edges;

/// A label is wrapped at about this many columns, only between calls or at a ` · `.
const WRAP: usize = 100;

/// The name a block is shown by.
pub fn block_name(block: &Block) -> String {
    if block.kind == "exit" {
        "exit".to_string()
    } else {
        format!("B{}", block.id)
    }
}

/// `graph` as text.
pub fn render(graph: &FlowGraph) -> String {
    let names: HashMap<BlockId, String> = graph
        .blocks
        .iter()
        .map(|block| (block.id, block_name(block)))
        .collect();
    let mut joins: HashMap<BlockId, BTreeSet<BlockId>> = HashMap::new();
    for block in &graph.blocks {
        for edge in &block.succ {
            joins.entry(edge.to).or_default().insert(block.id);
        }
    }
    let shown = Shown {
        names,
        joins,
        back: loop_back_edges(graph),
    };
    let source = if graph.source.is_empty() {
        String::new()
    } else {
        format!(", {}", graph.source)
    };
    let mut out = vec![format!(
        "{}  {}:{}   [control flow, {} blocks{source}]",
        graph.function,
        graph.file,
        graph.line,
        graph.blocks.len()
    )];
    for block in &graph.blocks {
        shown.block(block, &mut out);
    }
    out.join("\n")
}

/// What every block's lines read: the blocks' names, where paths join, the loop back edges.
struct Shown {
    names: HashMap<BlockId, String>,
    joins: HashMap<BlockId, BTreeSet<BlockId>>,
    back: HashSet<(BlockId, BlockId)>,
}

impl Shown {
    fn name(&self, id: BlockId) -> &str {
        self.names.get(&id).map_or("?", String::as_str)
    }

    /// A block's head (`B3  :12-14  <label>    ← B1, B2`), its wrapped label, its edges.
    fn block(&self, block: &Block, out: &mut Vec<String>) {
        let at = match block.lines {
            Some([first, last]) if first == last => format!(":{first}"),
            Some([first, last]) => format!(":{first}-{last}"),
            None => String::new(),
        };
        let label = if block.label.is_empty() && block.kind == "exit" {
            "exit"
        } else {
            block.label.as_str()
        };
        let mut wrapped = wrap(label);
        if let Some(from) = self.joins.get(&block.id).filter(|from| from.len() > 1) {
            let from: Vec<&str> = from.iter().map(|&id| self.name(id)).collect();
            if let Some(last) = wrapped.last_mut() {
                last.push_str(&format!("    ← {}", from.join(", ")));
            }
        }
        let name = self.name(block.id);
        out.push(
            format!("{name:<5}{at:<12}{}", wrapped[0])
                .trim_end()
                .to_string(),
        );
        out.extend(
            wrapped[1..]
                .iter()
                .map(|line| format!("{:17}{line}", "").trim_end().to_string()),
        );
        for (index, edge) in block.succ.iter().enumerate() {
            let branch = if index + 1 == block.succ.len() {
                "└─"
            } else {
                "├─"
            };
            let target = self.name(edge.to);
            let text = if edge.label.is_empty() {
                format!("→ {target}")
            } else {
                format!("{} → {target}", edge.label)
            };
            let loop_back = if self.back.contains(&(block.id, edge.to)) {
                "  ↺"
            } else {
                ""
            };
            out.push(format!("    {branch} {text}{loop_back}"));
        }
    }
}

/// `label` on lines of about [`WRAP`] columns, broken only after a `, ` (between calls) or
/// before a ` · `.
fn wrap(label: &str) -> Vec<String> {
    let mut pieces: Vec<&str> = Vec::new();
    let mut start = 0;
    for (at, _) in label.match_indices(", ") {
        pieces.push(&label[start..at + 2]);
        start = at + 2;
    }
    pieces.push(&label[start..]);
    let pieces: Vec<&str> = pieces
        .into_iter()
        .flat_map(|piece| {
            let mut parts = Vec::new();
            let mut rest = piece;
            // A piece that starts with ` · ` is not split before its own start.
            loop {
                let skip = rest.chars().next().map_or(0, char::len_utf8);
                let Some(at) = rest[skip..].find(" · ").map(|at| at + skip) else {
                    break;
                };
                parts.push(&rest[..at]);
                rest = &rest[at..];
            }
            parts.push(rest);
            parts
        })
        .collect();
    let mut lines = Vec::new();
    let mut current = String::new();
    for piece in pieces {
        if !current.is_empty() && current.len() + piece.len() > WRAP {
            lines.push(current.trim_end().to_string());
            current = match piece.strip_prefix(" · ") {
                Some(rest) => format!("· {rest}"),
                None => piece.trim_start().to_string(),
            };
        } else {
            current.push_str(piece);
        }
    }
    lines.push(current.trim_end().to_string());
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::graph::Block;

    fn block(
        id: BlockId,
        kind: &str,
        label: &str,
        succ: &[(BlockId, &str)],
        lines: Option<[u32; 2]>,
    ) -> Block {
        Block {
            id,
            lines,
            kind: kind.into(),
            label: label.into(),
            succ: succ
                .iter()
                .map(|&(to, label)| Block::edge(to, label))
                .collect(),
            ..Block::default()
        }
    }

    #[test]
    fn blocks_print_with_their_edges_joins_and_loops() {
        let mut sum = FlowGraph::for_test(
            "sum",
            vec![
                block(0, "goto", "let mut s = 0", &[(1, "")], Some([2, 2])),
                block(
                    1,
                    "switch",
                    "while i < n",
                    &[(2, "true"), (3, "false")],
                    Some([3, 3]),
                ),
                block(2, "goto", "s += i", &[(1, "")], Some([4, 5])),
                block(3, "return", "return", &[(-1, "return")], Some([7, 7])),
                block(-1, "exit", "", &[], None),
            ],
        );
        sum.source = "rustc MIR (codegraph)".into();
        assert_eq!(
            render(&sum),
            "sum  src/a.rs:1   [control flow, 5 blocks, rustc MIR (codegraph)]\n\
             B0   :2          let mut s = 0\n    \
             └─ → B1\n\
             B1   :3          while i < n    ← B0, B2\n    \
             ├─ true → B2\n    \
             └─ false → B3\n\
             B2   :4-5        s += i\n    \
             └─ → B1  ↺\n\
             B3   :7          return\n    \
             └─ return → exit\n\
             exit             exit"
        );
    }

    #[test]
    fn a_long_label_wraps_between_calls() {
        let names: Vec<String> = (0..30).map(|n| format!("function_{n:02}")).collect();
        let label = format!("calls {} · return", names.join(", "));
        let lines = wrap(&label);
        assert!(lines.len() > 1);
        assert!(
            lines.iter().all(|line| line.len() <= WRAP + 20),
            "{lines:?}"
        );
        assert_eq!(lines.concat().replace(' ', ""), label.replace(' ', ""));
    }
}
