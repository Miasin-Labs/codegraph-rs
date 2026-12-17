//! A compiler-IR graph (rustc MIR, LLVM IR) in source terms. `Level::Source`: an async body from its
//! start with each `.await` one step, a macro's internals collapsed to where its paths join, drops
//! and await plumbing hidden, straight-line runs merged, each branch labelled with its source line.
//! `Level::Async`: the same, keeping the async state machine. `Level::Ir`: the compiler's graph.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::LazyLock;

use regex::Regex;

use super::graph::{Block, BlockId, EXIT, Edge, FlowGraph};

/// How much of the compiler's graph a view keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Level {
    #[default]
    Source,
    Async,
    Ir,
}

impl std::str::FromStr for Level {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, String> {
        match text {
            "source" => Ok(Self::Source),
            "async" => Ok(Self::Async),
            "mir" | "ir" => Ok(Self::Ir),
            other => Err(format!("unknown level `{other}` (source, async, mir)")),
        }
    }
}

/// Calls a view hides: plumbing the source never spells out.
const HIDDEN_CALLS: &[&str] = &[
    "Pin::new_unchecked",
    "IntoFuture>::into_future",
    "{closure#",
    "Arguments::",
    "must_use(",
    " as Deref>::deref(",
    " as DerefMut>::deref_mut(",
    // `tracing`'s level gate in `info!("...")`: with no format arguments nothing else of the macro
    // has a source line, so the gate alone would stay behind as a call of the code around it.
    "<Level as PartialOrd<LevelFilter>>::",
    "LevelFilter::current(",
];

/// The blocks of a graph by id, in the graph's order.
struct Blocks {
    list: Vec<Block>,
    at: HashMap<BlockId, usize>,
}

impl Blocks {
    fn new(list: Vec<Block>) -> Self {
        let at = list.iter().enumerate().map(|(n, b)| (b.id, n)).collect();
        Self { list, at }
    }
    fn get(&self, id: BlockId) -> Option<&Block> {
        self.at.get(&id).map(|&n| &self.list[n])
    }
    fn get_mut(&mut self, id: BlockId) -> Option<&mut Block> {
        self.at.get(&id).map(|&n| &mut self.list[n])
    }
    fn contains(&self, id: BlockId) -> bool {
        self.at.contains_key(&id)
    }
    fn block(&self, id: BlockId) -> &Block {
        &self.list[self.at[&id]]
    }
    fn block_mut(&mut self, id: BlockId) -> &mut Block {
        let n = self.at[&id];
        &mut self.list[n]
    }
}

/// The view of `graph` at `level`; `cleanup` keeps unwind paths.
pub fn tidy(graph: FlowGraph, cleanup: bool, level: Level) -> FlowGraph {
    if level == Level::Ir {
        if cleanup {
            return graph;
        }
        let blocks = graph
            .blocks
            .iter()
            .filter(|b| !b.cleanup)
            .map(|b| Block {
                succ: b
                    .succ
                    .iter()
                    .filter(|e| e.label != "unwind")
                    .cloned()
                    .collect(),
                ..b.clone()
            })
            .collect();
        return FlowGraph { blocks, ..graph };
    }
    let keep_async = level == Level::Async;
    let source: Vec<String> = std::fs::read_to_string(&graph.file)
        .map(|text| text.lines().map(str::to_string).collect())
        .unwrap_or_default();
    let mut blocks = Blocks::new(graph.blocks.clone());
    let mut entry = graph.entry;
    if !cleanup {
        let is_cleanup: HashSet<BlockId> = blocks
            .list
            .iter()
            .filter(|b| b.cleanup)
            .map(|b| b.id)
            .collect();
        for b in &mut blocks.list {
            b.succ
                .retain(|e| e.label != "unwind" && !is_cleanup.contains(&e.to));
        }
    }
    if blocks.block(entry).label.contains("async state") {
        if keep_async {
            let start = blocks.block_mut(entry);
            start.label = "async state dispatch".into();
            for e in &mut start.succ {
                if e.label == "otherwise" {
                    e.label = "invalid state".into();
                }
            }
        } else if let Some(e) = blocks.block(entry).succ.iter().find(|e| e.label == "start") {
            entry = e.to;
        }
    }
    hide_plumbing(&mut blocks, keep_async);
    let facts = graph.facts > 0;
    if facts {
        hide_desugaring(&mut blocks);
    }
    collapse_macro_internals(&mut blocks, entry, &source, facts);
    place_macro_conditions(&mut blocks, entry);
    label_branches(&mut blocks, &source, graph.negation_folded);
    label_returns(&mut blocks, &source);
    let (kept, merged_into) = merge_straight_runs(&mut blocks, entry);
    finish(graph, entry, kept, merged_into)
}

/// What a desugaring adds and the source does not spell: the `?` operator's `branch` and
/// `from_residual` calls, a `for` loop's `into_iter` and `next`, the calls an `.await` makes.
/// The switches of `?` and `for` stay, their edges named for the source.
fn hide_desugaring(blocks: &mut Blocks) {
    for b in &mut blocks.list {
        match (b.desugar.as_deref(), b.kind.as_str()) {
            (Some("?" | "await" | "for"), "call") => {
                b.kind = "goto".into();
                b.label.clear();
            }
            (Some("for"), "switch") => {
                for e in &mut b.succ {
                    match e.label.as_str() {
                        "Some" => e.label = "next".into(),
                        "None" => e.label = "done".into(),
                        _ => {}
                    }
                }
            }
            (Some("?"), "switch") => {
                for e in &mut b.succ {
                    match e.label.as_str() {
                        "Continue" => e.label.clear(),
                        "Break" => e.label = "? returns early".into(),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

/// Await plumbing, drops, `goto` noise and `ok` edges.
fn hide_plumbing(blocks: &mut Blocks, keep_async: bool) {
    let unreachable: HashSet<BlockId> = blocks
        .list
        .iter()
        .filter(|b| b.kind == "unreachable")
        .map(|b| b.id)
        .collect();
    let mut suspends = Vec::new();
    for b in &mut blocks.list {
        b.succ
            .retain(|e| !(e.label == "otherwise" && unreachable.contains(&e.to)));
        if b.kind == "switch" && b.label.contains("of Poll<") {
            if keep_async {
                b.label = "await: poll".into();
                suspends.extend(b.succ.iter().filter(|e| e.label == "Pending").map(|e| e.to));
            } else {
                b.succ.retain(|e| e.label == "Ready");
                b.kind = "goto".into();
                b.label = "await".into();
                for e in &mut b.succ {
                    e.label.clear();
                }
            }
        } else if b.kind == "drop"
            || (b.kind == "call" && HIDDEN_CALLS.iter().any(|h| b.label.contains(h)))
        {
            b.kind = "goto".into();
            b.label.clear();
        } else if b.kind == "goto" && b.label == "goto" {
            b.label.clear();
        }
        if matches!(b.kind.as_str(), "call" | "goto" | "assert") {
            for e in &mut b.succ {
                if e.label == "ok" {
                    e.label.clear();
                }
            }
        }
    }
    for id in suspends {
        if let Some(b) = blocks.get_mut(id).filter(|b| b.kind == "return") {
            b.label = "suspend (Pending): yield to the executor".into();
        }
    }
}

/// Branches with no source line are a macro's internals: jump to where their paths join. A
/// branch with a way back to the loop head (a `continue`) is control flow, and a drop-flag branch
/// on a scope's closing brace is no source branch either.
fn collapse_macro_internals(blocks: &mut Blocks, entry: BlockId, source: &[String], facts: bool) {
    let live = reachable(blocks, entry);
    let pdom = postdominators(blocks, &live, entry);
    let back = back_edges(blocks, &live, entry);
    for &n in &live {
        let b = blocks.block(n);
        // The compiler says which switches are drop flags; without its facts, a switch on a
        // line of closing braces is taken for one.
        let drop_flag = if facts {
            b.drop_flag
        } else {
            b.label.starts_with("switch") && closing_braces_only(b, source)
        };
        let macro_internal = b.lines.is_none() || drop_flag;
        if b.kind == "switch"
            && macro_internal
            && b.succ.len() > 1
            && !b.succ.iter().any(|e| back.contains(&(n, e.to)))
        {
            let mut joins: Vec<BlockId> = pdom[&n].iter().copied().filter(|&m| m != n).collect();
            joins.sort_by_key(|m| std::cmp::Reverse(pdom[m].len()));
            // Code of its own between the branch and its join (`if !matches!(..) { call() }`) is
            // no macro internal.
            if let Some(&join) = joins.first()
                && !code_between(blocks, n, join, Some(source))
            {
                let b = blocks.block_mut(n);
                b.kind = "goto".into();
                b.label.clear();
                b.succ = vec![Block::edge(join, "")];
            }
        }
    }
}

/// A branch with no source line whose paths never meet again (a macro's condition, like the
/// `matches!` in `if a && matches!(..) { continue }`) leads to different real code: keep it, under
/// the line it follows.
fn place_macro_conditions(blocks: &mut Blocks, entry: BlockId) {
    let live = reachable(blocks, entry);
    let preds = predecessors(blocks, &live);
    for &n in &live {
        let b = blocks.block(n);
        if b.kind == "switch"
            && b.lines.is_none()
            && b.succ.len() > 1
            && let Some(line) = line_before(blocks, &preds, n)
        {
            let b = blocks.block_mut(n);
            b.lines = Some([line, line]);
            b.macro_condition = true;
        }
    }
}

static IF_WHILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:\}\s*else\s+)?(?:if|while)\s+").expect("valid"));
static SHORT_CIRCUIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&&|\|\|").expect("valid"));
static RETURN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^return\b").expect("valid"));

/// Branch labels from the source. Each MIR branch tests one operand (`a || b` is two branches),
/// and the driver gives that operand's span: the label names it. rustc lowers `!c` by branching
/// on `c` with the targets swapped, so an operand preceded by `!` gets its edges flipped back.
fn label_branches(blocks: &mut Blocks, source: &[String], negation_folded: bool) {
    for b in &mut blocks.list {
        if b.kind != "switch"
            || b.lines.is_none()
            || source.is_empty()
            || b.label.starts_with("await")
            || b.label.starts_with("async state")
        {
            continue;
        }
        let row_no = b
            .test
            .map_or_else(|| b.lines.expect("checked")[0], |t| t[0]);
        let Some(row) = source.get((row_no as usize).wrapping_sub(1)) else {
            continue;
        };
        let line = row.trim().trim_end_matches('{').trim().to_string();
        if line.is_empty() {
            continue;
        }
        let condition = IF_WHILE.replace(&line, "").into_owned();
        let mut labels: Vec<&str> = b.succ.iter().map(|e| e.label.as_str()).collect();
        labels.sort_unstable();
        let boolean = labels == ["false", "true"];
        let mut tested = None;
        let span = if negation_folded { b.test } else { None };
        if let Some([line0, col0, line1, col1]) = span
            && line0 == line1
            && line0 as usize <= source.len()
        {
            let row: Vec<char> = source[line0 as usize - 1].chars().collect();
            let piece = |from: usize, to: usize| -> String {
                row[from.min(row.len())..to.min(row.len()).max(from.min(row.len()))]
                    .iter()
                    .collect()
            };
            let mut text = piece(col0 as usize - 1, col1 as usize - 1);
            let before = piece(0, col0 as usize - 1);
            if boolean && before.trim_end().ends_with('!') {
                text = format!("!{text}");
                flip(&mut b.succ);
            }
            tested = Some(text);
        } else if boolean && condition.starts_with('!') && negation_folded {
            flip(&mut b.succ);
        }
        let shown = if line.chars().count() <= 70 {
            line.clone()
        } else {
            format!("{}…", line.chars().take(69).collect::<String>())
        };
        // A desugared switch (`?`, `for`) tests what the desugaring made, not an operand.
        let tested = tested.filter(|_| b.desugar.is_none());
        b.label = match tested {
            Some(tested) if !tested.is_empty() && tested.trim() != condition.trim() => {
                format!("{shown}   [tests {tested}]")
            }
            _ => shown.clone(),
        };
        if b.macro_condition {
            b.label = format!("{shown}   [tests the macro's condition]");
        }
    }
    if negation_folded {
        return;
    }
    // LLVM IR: each `&&`/`||` operand is its own branch, starting at the leftmost column of its
    // block's instructions on that line; it runs to the next operator at its depth. clang, like
    // rustc, lowers a branch on `!c` as a branch on `c` with the targets swapped, so a tested
    // `!c` gets its edges flipped back.
    for b in &mut blocks.list {
        let Some(test) = b.test else { continue };
        if b.kind != "switch"
            || b.succ.len() != 2
            || source.is_empty()
            || test[0] as usize > source.len()
        {
            continue;
        }
        let boolean = b
            .succ
            .iter()
            .all(|e| e.label == "true" || e.label == "false");
        let row = &source[test[0] as usize - 1];
        if !SHORT_CIRCUIT.is_match(row) {
            let line = row.trim().trim_end_matches('{').trim();
            let condition = IF_WHILE.replace(line, "");
            if boolean && negated(condition.trim_start_matches('(')) {
                flip(&mut b.succ);
            }
            continue;
        }
        let operand = operand_at(row, (test[1] as usize).saturating_sub(1));
        // A macro's instructions carry the macro's column: a span holding an operator is no
        // operand.
        let head: String = b.label.chars().take(operand.chars().count()).collect();
        if !operand.is_empty() && !SHORT_CIRCUIT.is_match(&operand) && !head.contains(&operand) {
            if boolean && negated(&operand) {
                flip(&mut b.succ);
            }
            b.label = format!("{}   [tests {operand}]", b.label);
        }
    }
}

/// `!c`, not `!= c`.
fn negated(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with('!') && !text.starts_with("!=")
}

fn flip(edges: &mut [Edge]) {
    for e in edges {
        e.label = if e.label == "false" { "true" } else { "false" }.into();
    }
}

/// MIR sends every `return` through one shared block: the block that sets the value says it.
fn label_returns(blocks: &mut Blocks, source: &[String]) {
    for b in &mut blocks.list {
        let Some([_, last]) = b.lines else { continue };
        if !b.label.is_empty() || source.is_empty() {
            continue;
        }
        if let Some(row) = source.get(last as usize - 1) {
            let row = row.trim();
            if RETURN.is_match(row) {
                b.label = row.trim_end_matches(';').to_string();
            }
        }
    }
}

/// Merge straight-line runs: a single-exit block into its single-entry successor. Returns the
/// kept blocks and where each merged-away block went.
fn merge_straight_runs(
    blocks: &mut Blocks,
    entry: BlockId,
) -> (Vec<Block>, HashMap<BlockId, BlockId>) {
    let live = reachable(blocks, entry);
    let mut preds: HashMap<BlockId, usize> = HashMap::new();
    for &n in &live {
        for e in &blocks.block(n).succ {
            *preds.entry(e.to).or_default() += 1;
        }
    }
    let mut steps: HashMap<BlockId, Vec<String>> = live
        .iter()
        .map(|&n| {
            let b = blocks.block(n);
            let mut steps = b.steps.clone();
            if !b.label.is_empty() {
                steps.push(b.label.clone());
            }
            (n, steps)
        })
        .collect();
    let mut merged_into: HashMap<BlockId, BlockId> = HashMap::new();
    let mut order = live.clone();
    order.sort_by_key(|&m| m != entry);
    for n in order {
        loop {
            let b = blocks.block(n);
            let [only] = b.succ.as_slice() else { break };
            let next = only.to;
            if !only.label.is_empty()
                || !matches!(b.kind.as_str(), "goto" | "call" | "assert")
                || preds.get(&next).copied().unwrap_or(0) != 1
                || next == n
                || next == entry
                || merged_into.contains_key(&next)
            {
                break;
            }
            let nxt = blocks.block(next).clone();
            merged_into.insert(next, n);
            let more = steps.get(&next).cloned().unwrap_or_default();
            steps.entry(n).or_default().extend(more);
            let b = blocks.block_mut(n);
            if let Some(lines) = nxt.lines {
                b.lines = Some(match b.lines {
                    None => lines,
                    Some(own) => [own[0].min(lines[0]), own[1].max(lines[1])],
                });
            }
            b.kind = nxt.kind;
            b.succ = nxt.succ;
        }
        let summary = summarize(&steps[&n]);
        blocks.block_mut(n).label = summary;
    }
    let kept = reachable(blocks, entry)
        .into_iter()
        .filter(|n| !merged_into.contains_key(n))
        .map(|n| blocks.block(n).clone())
        .collect();
    (kept, merged_into)
}

/// Lines for a macro's diverging call, the `async fn` resumed panic, the exit block, and where
/// merged blocks went.
fn finish(
    graph: FlowGraph,
    entry: BlockId,
    mut kept: Vec<Block>,
    merged_into: HashMap<BlockId, BlockId>,
) -> FlowGraph {
    // A macro's diverging call (`panic_fmt` of `assert!`, `unreachable!`) carries no line of its
    // own: it sits on the line of the code before it.
    let by_id = Blocks::new(kept.clone());
    let ids: Vec<BlockId> = kept.iter().map(|b| b.id).collect();
    let kept_preds = predecessors(&by_id, &ids);
    for b in &mut kept {
        if b.lines.is_none()
            && !b.label.is_empty()
            && b.kind != "exit"
            && let Some(line) = line_before(&by_id, &kept_preds, b.id)
        {
            b.lines = Some([line, line]);
        }
    }
    for b in &mut kept {
        if b.kind == "assert" && b.label.starts_with("assert: `async fn` resumed") {
            b.kind = "raise".into();
            b.succ = vec![Block::edge(EXIT, "panic")];
            b.label = format!("panic: {}", &b.label["assert: ".len()..]);
        }
    }
    let mut merged = graph.merged_into.clone();
    for (&gone, &into) in &merged_into {
        let mut into = into;
        while let Some(&further) = merged_into.get(&into) {
            into = further;
        }
        merged.insert(gone, into);
    }
    let has_exit = kept.iter().any(|b| b.kind == "exit");
    if !has_exit {
        for b in &mut kept {
            if b.kind == "return" && b.succ.is_empty() {
                b.succ = vec![Block::edge(EXIT, "return")];
            }
        }
        kept.push(Block {
            id: EXIT,
            lines: None,
            kind: "exit".into(),
            label: "exit".into(),
            ..Block::default()
        });
    }
    FlowGraph {
        entry,
        blocks: kept,
        merged_into: merged,
        ..graph
    }
}

/// Blocks reachable from `entry`, in depth-first order (last successor first).
fn reachable(blocks: &Blocks, entry: BlockId) -> Vec<BlockId> {
    let mut seen = Vec::new();
    let mut seen_set = HashSet::new();
    let mut todo = vec![entry];
    while let Some(n) = todo.pop() {
        if seen_set.contains(&n) || !blocks.contains(n) {
            continue;
        }
        seen_set.insert(n);
        seen.push(n);
        todo.extend(blocks.block(n).succ.iter().map(|e| e.to));
    }
    seen
}

fn predecessors(blocks: &Blocks, live: &[BlockId]) -> HashMap<BlockId, Vec<BlockId>> {
    let mut preds: HashMap<BlockId, Vec<BlockId>> = HashMap::new();
    for &n in live {
        for e in &blocks.block(n).succ {
            preds.entry(e.to).or_default().push(n);
        }
    }
    preds
}

/// The edges that close a loop (an edge to a block still on the depth-first path), among `live`.
/// A graph's loop back edges: the edges to a block on the current path of a depth-first walk
/// from the entry.
pub fn loop_back_edges(graph: &FlowGraph) -> HashSet<(BlockId, BlockId)> {
    let blocks = Blocks::new(graph.blocks.clone());
    if !blocks.contains(graph.entry) {
        return HashSet::new();
    }
    let live = reachable(&blocks, graph.entry);
    back_edges(&blocks, &live, graph.entry)
}

fn back_edges(blocks: &Blocks, live: &[BlockId], entry: BlockId) -> HashSet<(BlockId, BlockId)> {
    let live: HashSet<BlockId> = live.iter().copied().collect();
    let mut back = HashSet::new();
    let mut state: HashMap<BlockId, u8> = HashMap::from([(entry, 1)]);
    let mut stack: Vec<(BlockId, usize)> = vec![(entry, 0)];
    while let Some(&mut (n, ref mut next)) = stack.last_mut() {
        let succ = &blocks.block(n).succ;
        let mut descended = false;
        while *next < succ.len() {
            let m = succ[*next].to;
            *next += 1;
            if !live.contains(&m) {
                continue;
            }
            match state.get(&m) {
                Some(1) => {
                    back.insert((n, m));
                }
                None => {
                    state.insert(m, 1);
                    stack.push((m, 0));
                    descended = true;
                    break;
                }
                _ => {}
            }
        }
        if !descended {
            state.insert(n, 2);
            stack.pop();
        }
    }
    back
}

/// Each live block's post-dominators (blocks every path from it to an exit passes through),
/// leaving out the edges that close a loop: a `continue` and the loop body only meet again at the
/// loop head, which is where a branch's paths join only if the branch has no code of its own
/// after it.
fn postdominators(
    blocks: &Blocks,
    live: &[BlockId],
    entry: BlockId,
) -> HashMap<BlockId, HashSet<BlockId>> {
    let back = back_edges(blocks, live, entry);
    let nodes: HashSet<BlockId> = live.iter().copied().collect();
    let forward: HashMap<BlockId, Vec<BlockId>> = live
        .iter()
        .map(|&n| {
            let to = blocks
                .block(n)
                .succ
                .iter()
                .map(|e| e.to)
                .filter(|to| nodes.contains(to) && !back.contains(&(n, *to)))
                .collect();
            (n, to)
        })
        .collect();
    let exits: HashSet<BlockId> = live
        .iter()
        .copied()
        .filter(|n| forward[n].is_empty())
        .collect();
    let mut pdom: HashMap<BlockId, HashSet<BlockId>> = live
        .iter()
        .map(|&n| {
            (
                n,
                if exits.contains(&n) {
                    HashSet::from([n])
                } else {
                    nodes.clone()
                },
            )
        })
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for &n in live {
            if exits.contains(&n) {
                continue;
            }
            let mut new: HashSet<BlockId> = forward[&n]
                .iter()
                .map(|s| pdom[s].clone())
                .reduce(|a, b| a.intersection(&b).copied().collect())
                .unwrap_or_default();
            new.insert(n);
            if new != pdom[&n] {
                pdom.insert(n, new);
                changed = true;
            }
        }
    }
    pdom
}

/// Whether the block's source lines are all closing braces (`}`, `});`): the end of a scope,
/// where rustc drops what it still owns and branches on a drop flag.
fn closing_braces_only(block: &Block, source: &[String]) -> bool {
    let Some([first, last]) = block.lines else {
        return false;
    };
    if source.is_empty() || last as usize > source.len() {
        return false;
    }
    (first..=last).all(|row| {
        let text = source[row as usize - 1].trim();
        !text.is_empty() && text.chars().all(|c| "});,".contains(c))
    })
}

/// Whether a block with a source line lies on a path from `start` to `join` (`join` itself
/// aside). With `source`, a block that only sits on a closing brace is no code.
fn code_between(blocks: &Blocks, start: BlockId, join: BlockId, source: Option<&[String]>) -> bool {
    let mut seen = HashSet::from([start, join]);
    let mut todo: Vec<BlockId> = blocks.block(start).succ.iter().map(|e| e.to).collect();
    while let Some(n) = todo.pop() {
        if !seen.insert(n) {
            continue;
        }
        let Some(b) = blocks.get(n) else { continue };
        if b.lines.is_some()
            && !source.is_some_and(|source| !source.is_empty() && closing_braces_only(b, source))
        {
            return true;
        }
        todo.extend(b.succ.iter().map(|e| e.to));
    }
    false
}

/// The last source line of the nearest block before `start` that has one.
fn line_before(
    blocks: &Blocks,
    preds: &HashMap<BlockId, Vec<BlockId>>,
    start: BlockId,
) -> Option<u32> {
    let mut seen = HashSet::from([start]);
    let mut todo: VecDeque<BlockId> = preds.get(&start).cloned().unwrap_or_default().into();
    while let Some(n) = todo.pop_front() {
        if !seen.insert(n) {
            continue;
        }
        let Some(b) = blocks.get(n) else { continue };
        if let Some([_, last]) = b.lines {
            return Some(last);
        }
        todo.extend(preds.get(&n).into_iter().flatten().copied());
    }
    None
}

/// A merged block's steps: its calls in order (a call repeated back to back as `name ×N`), then
/// the rest.
pub fn summarize(steps: &[String]) -> String {
    let mut calls: Vec<(String, usize)> = Vec::new();
    let mut rest = Vec::new();
    for step in steps {
        if let Some(call) = step.strip_prefix("call ") {
            let name = call.strip_suffix("(..)").unwrap_or(call);
            match calls.last_mut() {
                Some((last, count)) if last == name => *count += 1,
                _ => calls.push((name.to_string(), 1)),
            }
        } else if step != "return" {
            rest.push(step.clone());
        }
    }
    let mut parts = Vec::new();
    if !calls.is_empty() {
        let names: Vec<String> = calls
            .iter()
            .map(|(name, count)| {
                if *count == 1 {
                    name.clone()
                } else {
                    format!("{name} ×{count}")
                }
            })
            .collect();
        parts.push(format!("calls {}", names.join(", ")));
    }
    parts.extend(rest);
    if steps.iter().any(|s| s == "return") {
        parts.push("return".to_string());
    }
    parts.join(" · ")
}

/// The `&&`/`||` operand starting at char `start` (a `!` just before it included). A start on the
/// operator itself (the right operand's branch) steps past it.
fn operand_at(row: &str, start: usize) -> String {
    let row: Vec<char> = row.chars().collect();
    let at = |i: usize, text: &str| -> bool {
        let text: Vec<char> = text.chars().collect();
        row.get(i..i + text.len())
            .is_some_and(|s| s == text.as_slice())
    };
    let mut start = start;
    while at(start, "&&") || at(start, "||") || row.get(start) == Some(&' ') {
        start += if at(start, "&&") || at(start, "||") {
            2
        } else {
            1
        };
    }
    let mut begin = start;
    while begin > 0 && "! ".contains(row[begin - 1]) {
        begin -= 1;
    }
    while begin < start && row[begin] == ' ' {
        begin += 1;
    }
    let mut depth = 0usize;
    let mut i = start;
    while i < row.len() {
        let ch = row[i];
        if "([{".contains(ch) {
            depth += 1;
        } else if ")]}".contains(ch) {
            if depth == 0 {
                break;
            }
            depth -= 1;
        } else if depth == 0 && (at(i, "&&") || at(i, "||") || "?;,".contains(ch)) {
            break;
        }
        i += 1;
    }
    row[begin.min(row.len())..i.min(row.len()).max(begin.min(row.len()))]
        .iter()
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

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

    fn graph(file: &str, blocks: Vec<Block>) -> FlowGraph {
        FlowGraph {
            function: "f".into(),
            file: file.into(),
            line: 1,
            entry: 0,
            blocks,
            source: String::new(),
            negation_folded: true,
            dataflow: None,
            merged_into: BTreeMap::new(),
            calls: Vec::new(),
            facts: 0,
        }
    }

    fn labels(graph: &FlowGraph) -> String {
        graph
            .blocks
            .iter()
            .map(|b| b.label.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn switches(graph: &FlowGraph) -> Vec<&Block> {
        graph.blocks.iter().filter(|b| b.kind == "switch").collect()
    }

    /// `for x in it { if a || !matches!(y, 1 | 2) { continue; } body(); }` as MIR lays it out: the
    /// macro's value switches carry no line, and the `continue` is the edge back to the loop head.
    #[test]
    fn a_macro_condition_in_a_loop_keeps_its_continue_edge_and_the_body() {
        let tidy = tidy(
            graph(
                "/nonexistent.rs",
                vec![
                    block(0, "call", "call into_iter(..)", &[(1, "")], Some([1, 1])),
                    block(
                        1,
                        "switch",
                        "switch on next",
                        &[(2, "Some"), (8, "None")],
                        Some([2, 2]),
                    ),
                    block(
                        2,
                        "switch",
                        "switch on a",
                        &[(3, "false"), (1, "true")],
                        Some([3, 3]),
                    ),
                    block(
                        3,
                        "switch",
                        "switch on y",
                        &[(5, "1"), (5, "2"), (4, "otherwise")],
                        None,
                    ),
                    block(4, "goto", "goto", &[(6, "")], None),
                    block(5, "goto", "goto", &[(6, "")], None),
                    block(
                        6,
                        "switch",
                        "switch on matched",
                        &[(1, "false"), (7, "true")],
                        None,
                    ),
                    block(7, "call", "call body(..)", &[(1, "")], Some([6, 6])),
                    block(8, "return", "return", &[], Some([8, 8])),
                ],
            ),
            false,
            Level::Source,
        );
        assert!(
            labels(&tidy).contains("body"),
            "the loop body after the condition is reachable"
        );
        let condition = tidy
            .blocks
            .iter()
            .find(|b| {
                b.kind == "switch"
                    && b.id != 2
                    && b.succ.iter().any(|e| e.label == "false" && e.to == 1)
            })
            .expect("the macro's condition stays a branch");
        let to = |label: &str| {
            condition
                .succ
                .iter()
                .find(|e| e.label == label)
                .map(|e| e.to)
        };
        assert_eq!(
            to("false"),
            Some(1),
            "the continue edge goes back to the loop head"
        );
        assert_ne!(to("true"), Some(1), "the other edge leads into the body");
        assert!(tidy.blocks.iter().any(|b| Some(b.id) == to("true")));
    }

    /// `if !matches!(v, A) { report(); }` outside any loop: the bool the discriminant feeds has no
    /// line, and the body between it and the join is real code.
    #[test]
    fn a_body_after_a_macro_condition_is_kept() {
        let tidy = tidy(
            graph(
                "/nonexistent.rs",
                vec![
                    block(
                        0,
                        "switch",
                        "switch on discriminant",
                        &[(1, "A"), (2, "otherwise")],
                        Some([5, 5]),
                    ),
                    block(1, "goto", "goto", &[(3, "")], None),
                    block(2, "goto", "goto", &[(3, "")], None),
                    block(
                        3,
                        "switch",
                        "switch on matched",
                        &[(5, "false"), (4, "true")],
                        None,
                    ),
                    block(4, "call", "call report(..)", &[(5, "")], Some([6, 6])),
                    block(5, "call", "call after(..)", &[(6, "")], Some([8, 8])),
                    block(6, "return", "return", &[], Some([9, 9])),
                ],
            ),
            false,
            Level::Source,
        );
        assert!(labels(&tidy).contains("report"));
        let boolean = tidy
            .blocks
            .iter()
            .find(|b| b.kind == "switch" && b.succ.iter().any(|e| e.label == "true"))
            .expect("the condition stays");
        assert_eq!(boolean.succ.len(), 2);
    }

    #[test]
    fn a_macros_diverging_call_sits_on_the_line_before_it() {
        let tidy = tidy(
            graph(
                "/nonexistent.rs",
                vec![
                    block(
                        0,
                        "switch",
                        "switch on cond",
                        &[(1, "false"), (2, "true")],
                        Some([7, 7]),
                    ),
                    block(1, "call", "call panic_fmt(..)", &[], None),
                    block(2, "return", "return", &[], Some([8, 8])),
                ],
            ),
            false,
            Level::Source,
        );
        let panic = tidy
            .blocks
            .iter()
            .find(|b| b.label.contains("panic_fmt"))
            .expect("kept");
        assert_eq!(panic.lines, Some([7, 7]));
    }

    /// `info!("listening")`: only the level gate has a line; the event after it has none, so the
    /// whole macro collapses and the gate goes with it.
    #[test]
    fn a_tracing_macros_level_gate_does_not_stay_behind() {
        let tidy = tidy(
            graph(
                "/nonexistent.rs",
                vec![
                    block(
                        0,
                        "call",
                        "call <Level as PartialOrd<LevelFilter>>::le(..)",
                        &[(1, "")],
                        Some([3, 3]),
                    ),
                    block(
                        1,
                        "switch",
                        "switch on _5",
                        &[(2, "true"), (4, "false")],
                        None,
                    ),
                    block(
                        2,
                        "call",
                        "call DefaultCallsite::metadata(..)",
                        &[(3, "")],
                        None,
                    ),
                    block(3, "call", "call Arguments::from_str(..)", &[(4, "")], None),
                    block(4, "call", "call work(..)", &[(5, "")], Some([5, 5])),
                    block(5, "return", "return", &[], Some([6, 6])),
                ],
            ),
            false,
            Level::Source,
        );
        assert!(!labels(&tidy).contains("Level"));
        assert!(labels(&tidy).contains("work"));
        assert!(switches(&tidy).is_empty());
    }

    /// A branch on a scope's closing brace whose arms are empty and meet again, as rustc emits for
    /// a drop flag; on an `if` line the same shape is a branch.
    fn drop_flag_shape(line: &str, facts: bool) -> FlowGraph {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("f.rs");
        std::fs::write(
            &file,
            [
                "fn f() {",
                "    first();",
                line,
                "    ;",
                "    after();",
                "}",
            ]
            .join("\n"),
        )
        .expect("write");
        let mut flag = block(
            1,
            "switch",
            "switch on _7",
            &[(2, "true"), (3, "false")],
            Some([3, 3]),
        );
        flag.drop_flag = facts && line.trim() == "}";
        let mut raw = graph(
            file.to_str().expect("utf-8"),
            vec![
                block(0, "call", "call first(..)", &[(1, "")], Some([2, 2])),
                flag,
                block(2, "goto", "goto", &[(4, "")], Some([3, 3])),
                block(3, "goto", "goto", &[(4, "")], None),
                block(4, "call", "call after(..)", &[(5, "")], Some([5, 5])),
                block(5, "return", "return", &[], Some([6, 6])),
            ],
        );
        raw.facts = u32::from(facts);
        tidy(raw, false, Level::Source)
    }

    #[test]
    fn a_drop_flag_on_a_closing_brace_is_no_branch() {
        for facts in [false, true] {
            let tidy = drop_flag_shape("    }", facts);
            assert!(switches(&tidy).is_empty(), "facts: {facts}");
            assert!(labels(&tidy).contains("first") && labels(&tidy).contains("after"));
            assert_eq!(
                switches(&drop_flag_shape("    if flag {", facts)).len(),
                1,
                "facts: {facts}"
            );
        }
    }

    #[test]
    fn calls_keep_their_order_and_a_repeat_shows_its_count() {
        let steps = [
            "call _print(..)",
            "call new_display(..)",
            "call _print(..)",
            "call _print(..)",
            "return",
        ];
        let steps: Vec<String> = steps.iter().map(|s| s.to_string()).collect();
        assert_eq!(
            summarize(&steps),
            "calls _print, new_display, _print ×2 · return"
        );
        let many: Vec<String> = (0..30).map(|i| format!("call f{i}(..)")).collect();
        let label = summarize(&many);
        assert!((0..30).all(|i| label.contains(&format!("f{i}"))) && !label.contains('…'));
    }

    #[test]
    fn question_mark_and_for_plumbing_is_named_from_the_compilers_facts() {
        let mut branch = block(1, "call", "call Try::branch(..)", &[(2, "")], Some([2, 2]));
        branch.desugar = Some("?".into());
        let mut question = block(
            2,
            "switch",
            "switch on _3",
            &[(3, "Continue"), (4, "Break")],
            Some([2, 2]),
        );
        question.desugar = Some("?".into());
        let mut raw = graph(
            "/nonexistent.rs",
            vec![
                block(0, "call", "call parse(..)", &[(1, "")], Some([2, 2])),
                branch,
                question,
                block(3, "return", "return", &[], Some([3, 3])),
                block(4, "return", "return", &[], Some([2, 2])),
            ],
        );
        raw.facts = 1;
        let tidy = tidy(raw, false, Level::Source);
        assert!(!labels(&tidy).contains("branch"));
        let edges: Vec<&str> = tidy
            .blocks
            .iter()
            .flat_map(|b| b.succ.iter().map(|e| e.label.as_str()))
            .collect();
        assert!(edges.contains(&"? returns early"), "{edges:?}");
    }
}
