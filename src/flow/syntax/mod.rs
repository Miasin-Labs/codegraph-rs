//! The syntax graph (tree-sitter): the fallback when the compiler gives none, and the only graph
//! for Python and JavaScript/TypeScript, with the reason in its `source`. One statement-level
//! graph per function, in `FlowGraph`'s shape: block 0 is the exit, a block's `lines` span the
//! statements it covers, and each branch names its source (`if c`, `match x` with a `case` edge
//! per arm, `for x in y`, `switch c`).

mod c;
mod js;
mod jumps;
mod python;
mod rust;
mod swift;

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
        "py" | "pyi" => python::graph,
        "js" | "mjs" | "cjs" | "jsx" => js::graph_js,
        "ts" | "mts" | "cts" => js::graph_ts,
        "tsx" => js::graph_tsx,
        "swift" => swift::graph,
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

/// A node's source with whitespace runs collapsed to one space (none before a method call
/// continued on the next line, `a\n    .b()` → `a.b()`), cut to `limit` characters (the last
/// one `…`).
fn text(source: &[u8], node: Node, limit: usize) -> String {
    text_of(&source[node.byte_range()], limit)
}

fn text_of(bytes: &[u8], limit: usize) -> String {
    let raw = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut count = 0;
    let is_space = |c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c);
    let mut rest = raw.as_ref();
    let mut words: Vec<(bool, &str)> = Vec::new();
    while !rest.is_empty() {
        let gap = rest.find(|c: char| !is_space(c)).unwrap_or(rest.len());
        let broke_line = rest[..gap].contains('\n');
        rest = &rest[gap..];
        let end = rest.find(is_space).unwrap_or(rest.len());
        if end > 0 {
            words.push((broke_line, &rest[..end]));
        }
        rest = &rest[end..];
    }
    for (after_newline, word) in words {
        let continues_chain = after_newline
            && word
                .strip_prefix('.')
                .is_some_and(|after| after.starts_with(|c: char| c.is_alphabetic() || c == '_'));
        if count > 0 && !continues_chain {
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

/// The innermost of `functions` around `line` (and 1-based `col`, when given): the smallest; the
/// first of equals.
fn innermost<'t>(
    functions: impl Iterator<Item = Node<'t>>,
    line: u32,
    col: Option<u32>,
) -> Option<Node<'t>> {
    let row = line.saturating_sub(1) as usize;
    functions
        .filter(|node| {
            let (start, end) = (node.start_position(), node.end_position());
            match col {
                None => start.row <= row && row <= end.row,
                Some(col) => {
                    let at = (row, col.saturating_sub(1) as usize);
                    (start.row, start.column) <= at && at < (end.row, end.column)
                }
            }
        })
        .min_by_key(|node| node.end_byte() - node.start_byte())
}

/// A function a selector can pick: its node and the names it answers to, its full name last.
type Named<'t> = (Node<'t>, Vec<String>);

/// The function `selector` picks: the innermost around a line, or the one whose names `answers`
/// the wanted name; several are [`FlowError::Ambiguous`], each with its line.
fn select<'t>(
    functions: Vec<Named<'t>>,
    relative: &str,
    selector: &Selector,
    answers: impl Fn(&[String], &str) -> bool,
) -> Result<Named<'t>, FlowError> {
    let wanted = match selector {
        Selector::Line(line, col) => {
            let node = innermost(functions.iter().map(|f| f.0), *line, *col).ok_or_else(|| {
                FlowError::NotFound(format!("no function around {relative}:{line}"))
            })?;
            return Ok(functions
                .into_iter()
                .find(|f| f.0.id() == node.id())
                .expect("the innermost function is one of them"));
        }
        Selector::Name(wanted) => wanted,
    };
    let mut found: Vec<Named<'t>> = functions
        .into_iter()
        .filter(|(_, forms)| answers(forms, wanted))
        .collect();
    match found.len() {
        0 => Err(FlowError::NotFound(format!(
            "no function {wanted} in {relative}"
        ))),
        1 => Ok(found.remove(0)),
        _ => Err(FlowError::Ambiguous(
            found
                .iter()
                .map(|(node, forms)| {
                    format!("{} (line {})", forms[forms.len() - 1], node_lines(*node).0)
                })
                .collect(),
        )),
    }
}

/// Drops the empty blocks a walker leaves where paths join (no lines, no label, one way out) by
/// sending their predecessors on, and the empty blocks no edge enters, then renumbers the rest
/// in order. A worklist, not recursion: a long function cannot exhaust the stack.
fn simplify(walked: &mut Walked) {
    let blocks = &mut walked.blocks;
    let count = blocks.len();
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); count];
    for block in blocks.iter() {
        for edge in &block.succ {
            preds[edge.to as usize].push(block.id as usize);
        }
    }
    let mut gone = vec![false; count];
    let mut work: Vec<usize> = (0..count).rev().collect();
    while let Some(id) = work.pop() {
        let block = &blocks[id];
        if gone[id]
            || id == EXIT
            || block.kind != "goto"
            || !block.label.is_empty()
            || block.lines.is_some()
        {
            continue;
        }
        let mut incoming = std::mem::take(&mut preds[id]);
        incoming.sort_unstable();
        incoming.dedup();
        incoming.retain(|&p| !gone[p] && blocks[p].succ.iter().any(|e| e.to as usize == id));
        let only = match blocks[id].succ.as_slice() {
            [Edge { to, label }] => Some((*to as usize, label.clone())),
            _ => None,
        };
        if id == walked.entry {
            // An empty entry hands over to the block it leads to (never to the exit).
            if let Some((to, label)) = only
                && incoming.is_empty()
                && label.is_empty()
                && to != EXIT
                && to != id
            {
                walked.entry = to;
                gone[id] = true;
                work.push(to);
            }
            preds[id] = incoming;
            continue;
        }
        if incoming.is_empty() {
            gone[id] = true;
            work.extend(blocks[id].succ.drain(..).map(|e| e.to as usize));
            continue;
        }
        let Some((to, label)) = only else {
            preds[id] = incoming;
            continue;
        };
        let labelled_in = incoming.iter().any(|&p| {
            blocks[p]
                .succ
                .iter()
                .any(|e| e.to as usize == id && !e.label.is_empty())
        });
        if to == id || (!label.is_empty() && labelled_in) {
            preds[id] = incoming;
            continue;
        }
        for &p in &incoming {
            for edge in blocks[p].succ.iter_mut().filter(|e| e.to as usize == id) {
                edge.to = to as i64;
                if edge.label.is_empty() {
                    edge.label = label.clone();
                }
            }
            preds[to].push(p);
        }
        gone[id] = true;
        work.push(to);
    }
    let mut renumbered = vec![0; count];
    let mut next = 0;
    for (id, &dropped) in gone.iter().enumerate() {
        if !dropped {
            renumbered[id] = next;
            next += 1;
        }
    }
    let kept: Vec<Block> = std::mem::take(blocks)
        .into_iter()
        .filter(|b| !gone[b.id as usize])
        .map(|mut b| {
            b.id = renumbered[b.id as usize] as i64;
            for edge in &mut b.succ {
                edge.to = renumbered[edge.to as usize] as i64;
            }
            b
        })
        .collect();
    *blocks = kept;
    walked.entry = renumbered[walked.entry];
}

/// A name as Python and JavaScript write it: `Type::method` means `Type.method`.
fn dotted(name: &str) -> String {
    name.replace("::", ".")
}

/// Whether a function answers to `wanted`: one of its names (`m`, `C.m`, `outer.C.m`).
fn answers_dotted(forms: &[String], wanted: &str) -> bool {
    let wanted = dotted(wanted);
    forms.contains(&wanted)
}

/// The names of a function at `path` (its owners outward-in, then its own name): every suffix
/// joined by `.`, the shortest first.
fn dotted_forms(path: &[String]) -> Vec<String> {
    (0..path.len())
        .rev()
        .map(|start| path[start..].join("."))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goto(id: usize, succ: Vec<Edge>) -> Block {
        Block {
            id: id as i64,
            kind: "goto".into(),
            succ,
            ..Block::default()
        }
    }

    #[test]
    fn simplify_forwards_a_long_chain_of_empty_blocks_without_recursion() {
        const CHAIN: usize = 300_000;
        let mut blocks = vec![Block {
            id: 0,
            kind: "exit".into(),
            label: "exit".into(),
            ..Block::default()
        }];
        let mut entry = goto(1, vec![Block::edge(2, "true")]);
        entry.lines = Some([1, 1]);
        blocks.push(entry);
        for id in 2..CHAIN {
            blocks.push(goto(id, vec![Block::edge(id as i64 + 1, "")]));
        }
        let mut last = goto(CHAIN, vec![Block::edge(0, "return")]);
        last.lines = Some([2, 2]);
        blocks.push(last);
        // Never entered and empty: dropped.
        blocks.push(goto(CHAIN + 1, vec![Block::edge(1, "")]));
        let mut walked = Walked {
            function: "f".into(),
            line: 1,
            entry: 1,
            blocks,
        };
        simplify(&mut walked);
        assert_eq!(walked.entry, 1);
        assert_eq!(walked.blocks.len(), 3);
        assert_eq!(walked.blocks[1].succ, [Block::edge(2, "true")]);
        assert_eq!(walked.blocks[2].lines, Some([2, 2]));
    }
}
