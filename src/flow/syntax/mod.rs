//! The syntax graph (tree-sitter): the fallback when the compiler gives none, with the reason in
//! its `source`. One statement-level graph per function in codeflow's shape: block 0 is the exit,
//! a block's `lines` span the statements it covers, and each branch names its source (`if c`,
//! `match x` with a `case` edge per arm, `for x in y`, `switch c`).

mod c;
mod rust;

use std::path::Path;

use tree_sitter::Node;

use super::graph::{Block, Edge};
use super::{FlowError, FlowGraph, Selector};

/// The syntax graph of `selector` in `relative`; `reason` says why the compiler's graph is missing.
pub fn flow(
    project_root: &Path,
    relative: &str,
    selector: &Selector,
    reason: &str,
) -> Result<FlowGraph, FlowError> {
    let extension = Path::new(relative)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    let walk: fn(&[u8], &str, &Selector) -> Result<Walked, FlowError> = match extension {
        "rs" => rust::graph,
        "c" | "h" => c::graph_c,
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => c::graph_cpp,
        _ => {
            return Err(FlowError::NoBackend(format!(
                "no syntax graph for .{extension} files"
            )));
        }
    };
    let path = project_root.join(relative);
    let source = std::fs::read(&path)
        .map_err(|error| FlowError::NotFound(format!("{relative}: {error}")))?;
    let found = walk(&source, relative, selector)?;
    Ok(FlowGraph {
        function: found.function,
        file: path.to_string_lossy().into_owned(),
        line: found.line,
        entry: found.entry as i64,
        blocks: found.blocks,
        source: format!("tree-sitter, syntax only: {reason}"),
        negation_folded: true,
        dataflow: None,
        merged_into: std::collections::BTreeMap::new(),
        calls: Vec::new(),
        facts: 0,
    })
}

/// One walked function: what [`flow`] wraps into a [`FlowGraph`].
struct Walked {
    function: String,
    line: u32,
    entry: usize,
    blocks: Vec<Block>,
}

/// The exit block's id: the first block a graph makes.
const EXIT: usize = 0;

/// The blocks of one function under construction; a block's id is its index.
struct Graph {
    blocks: Vec<Block>,
    /// Whether some edge enters the block.
    reached: Vec<bool>,
}

impl Graph {
    /// A graph holding only the exit block.
    fn new() -> Self {
        let mut graph = Self {
            blocks: Vec::new(),
            reached: Vec::new(),
        };
        graph.block("exit", "exit");
        graph
    }

    fn block(&mut self, kind: &str, label: &str) -> usize {
        let id = self.blocks.len();
        self.blocks.push(Block {
            id: id as i64,
            kind: kind.to_string(),
            label: label.to_string(),
            ..Block::default()
        });
        self.reached.push(false);
        id
    }

    /// Widen `block`'s lines to take in `node`.
    fn cover(&mut self, block: usize, node: Node) {
        let (first, last) = node_lines(node);
        self.cover_lines(block, first, last);
    }

    fn cover_lines(&mut self, block: usize, first: u32, last: u32) {
        let lines = &mut self.blocks[block].lines;
        *lines = Some(match *lines {
            None => [first, last],
            Some([a, b]) => [a.min(first), b.max(last)],
        });
    }

    fn link(&mut self, from: usize, to: usize, label: &str) {
        self.blocks[from].succ.push(Edge {
            to: to as i64,
            label: label.to_string(),
        });
        self.reached[to] = true;
    }

    /// `cur` turned into a branch on `node`, or a new branch block after it when `cur` already
    /// holds code.
    fn head(&mut self, cur: usize, node: Node, kind: &str, label: String) -> usize {
        let cur = if self.blocks[cur].lines.is_some() || self.blocks[cur].kind != "goto" {
            let next = self.block("goto", "");
            self.link(cur, next, "");
            next
        } else {
            cur
        };
        self.set(cur, kind, label);
        self.cover(cur, node);
        cur
    }

    fn set(&mut self, block: usize, kind: &str, label: String) {
        self.blocks[block].kind = kind.to_string();
        self.blocks[block].label = label;
    }

    /// `block` when some edge enters it, else `None` (the code after a construct no path leaves).
    fn if_reached(&self, block: usize) -> Option<usize> {
        self.reached[block].then_some(block)
    }
}

/// A node's first and last line, 1-based.
fn node_lines(node: Node) -> (u32, u32) {
    (
        node.start_position().row as u32 + 1,
        node.end_position().row as u32 + 1,
    )
}

/// A node's source with whitespace runs collapsed to one space, cut to `limit` characters (the
/// last one `…`).
fn text(source: &[u8], node: Node, limit: usize) -> String {
    text_of(&source[node.byte_range()], limit)
}

fn text_of(bytes: &[u8], limit: usize) -> String {
    let raw = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut count = 0;
    // Python's `str.split()` also splits on the separators U+001C..U+001F.
    let words = raw
        .split(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        .filter(|word| !word.is_empty());
    for word in words {
        if count > 0 {
            out.push(' ');
            count += 1;
        }
        out.push_str(word);
        count += word.chars().count();
        if count > limit {
            break;
        }
    }
    if count <= limit {
        return out;
    }
    let mut cut: String = out.chars().take(limit.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// `node`'s named children, collected so a walker can recurse while holding them.
fn named_children(node: Node) -> Vec<Node> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

/// Every node under `root` (itself included) in preorder, with a cursor.
fn preorder<'t>(root: Node<'t>, mut visit: impl FnMut(Node<'t>, Event)) {
    let mut cursor = root.walk();
    loop {
        visit(cursor.node(), Event::Enter);
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            visit(cursor.node(), Event::Leave);
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Event {
    Enter,
    Leave,
}

/// The innermost of `functions` around `line` (the smallest; the first of equals).
fn innermost<'t>(functions: impl Iterator<Item = Node<'t>>, line: u32) -> Option<Node<'t>> {
    functions
        .filter(|node| {
            let (first, last) = node_lines(*node);
            first <= line && line <= last
        })
        .min_by_key(|node| node.end_byte() - node.start_byte())
}
