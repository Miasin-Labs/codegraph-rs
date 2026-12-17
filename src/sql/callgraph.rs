//! Whole-graph answers over the call edges that a recursive query cannot
//! give in bounded work: the cycles (strongly connected components), a rank
//! of the most called-into functions (PageRank), the dominators of what an
//! entry point reaches, and the shortest simple call paths between two
//! functions.
//!
//! Each is a SQL function answering a JSON array, read with `json_each` like
//! `flow()`'s graph. The call graph is read once per statement, on the
//! function's own read-only connection to the index.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::types::ValueRef;
use serde_json::{Value, json};

use super::user_error;

/// Rows of `call_rank()` when no limit is given.
const DEFAULT_RANK_ROWS: usize = 100;
/// Paths of `call_paths()` when no count is given, and the most it answers.
const DEFAULT_PATHS: usize = 5;
const MAX_PATHS: usize = 100;
/// Calls on a path of `call_paths()` when no depth is given, and the most it follows.
const DEFAULT_PATH_DEPTH: usize = 12;
const MAX_PATH_DEPTH: usize = 64;
/// Partial paths `call_paths()` expands before it stops with what it found.
const PATH_EXPANSIONS: usize = 200_000;

/// A symbol with a call edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Symbol {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) file: String,
    pub(crate) line: i64,
}

/// The call edges of an index: every symbol that calls or is called, and who
/// calls whom (one edge per caller and callee, however many call sites).
#[derive(Debug, Default)]
pub(crate) struct CallGraph {
    symbols: Vec<Symbol>,
    index: HashMap<String, usize>,
    callees: Vec<Vec<usize>>,
    callers: Vec<Vec<usize>>,
}

impl CallGraph {
    /// The graph of `symbols` and `calls` (caller id, callee id); a call
    /// naming an unknown symbol is dropped, a repeated one counted once.
    pub(crate) fn new(symbols: Vec<Symbol>, calls: &[(String, String)]) -> Self {
        let index: HashMap<String, usize> = symbols
            .iter()
            .enumerate()
            .map(|(at, symbol)| (symbol.id.clone(), at))
            .collect();
        let mut callees = vec![Vec::new(); symbols.len()];
        let mut callers = vec![Vec::new(); symbols.len()];
        for (caller, callee) in calls {
            let (Some(&from), Some(&to)) = (index.get(caller), index.get(callee)) else {
                continue;
            };
            callees[from].push(to);
        }
        for (from, list) in callees.iter_mut().enumerate() {
            list.sort_unstable();
            list.dedup();
            for &to in list.iter() {
                callers[to].push(from);
            }
        }
        CallGraph {
            symbols,
            index,
            callees,
            callers,
        }
    }

    /// Read the call edges of the index open on `conn`.
    fn load(conn: &Connection) -> rusqlite::Result<Self> {
        let mut statement = conn.prepare(
            "SELECT id, name, kind, file_path, start_line FROM nodes WHERE id IN \
             (SELECT source FROM edges WHERE kind = 'calls' \
              UNION SELECT target FROM edges WHERE kind = 'calls') ORDER BY id",
        )?;
        let symbols = statement
            .query_map([], |row| {
                Ok(Symbol {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    kind: row.get(2)?,
                    file: row.get(3)?,
                    line: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut statement =
            conn.prepare("SELECT DISTINCT source, target FROM edges WHERE kind = 'calls'")?;
        let calls = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
        Ok(CallGraph::new(symbols, &calls))
    }

    pub(crate) fn at(&self, id: &str) -> Option<usize> {
        self.index.get(id).copied()
    }

    pub(crate) fn symbol(&self, at: usize) -> &Symbol {
        &self.symbols[at]
    }

    fn describe(&self, at: usize) -> serde_json::Map<String, Value> {
        let symbol = &self.symbols[at];
        let mut row = serde_json::Map::new();
        row.insert("id".into(), json!(symbol.id));
        row.insert("name".into(), json!(symbol.name));
        row.insert("kind".into(), json!(symbol.kind));
        row.insert("file".into(), json!(symbol.file));
        row.insert("line".into(), json!(symbol.line));
        row
    }

    /// The call cycles: every strongly connected component of two or more
    /// symbols, and every symbol that calls itself. Each cycle's members are
    /// in index order and the cycles in order of their first member
    /// (Tarjan's algorithm with an explicit stack: depth is bounded by the
    /// input, not by the thread's stack).
    pub(crate) fn cycles(&self) -> Vec<Vec<usize>> {
        const UNSEEN: usize = usize::MAX;
        let count = self.symbols.len();
        let mut order = vec![UNSEEN; count];
        let mut low = vec![0usize; count];
        let mut on_stack = vec![false; count];
        let mut stack: Vec<usize> = Vec::new();
        let mut next = 0usize;
        let mut cycles = Vec::new();
        for root in 0..count {
            if order[root] != UNSEEN {
                continue;
            }
            // (symbol, the next callee of it to look at)
            let mut work: Vec<(usize, usize)> = vec![(root, 0)];
            while let Some(&mut (at, ref mut child)) = work.last_mut() {
                if *child == 0 {
                    order[at] = next;
                    low[at] = next;
                    next += 1;
                    stack.push(at);
                    on_stack[at] = true;
                }
                if let Some(&callee) = self.callees[at].get(*child) {
                    *child += 1;
                    if order[callee] == UNSEEN {
                        work.push((callee, 0));
                    } else if on_stack[callee] {
                        low[at] = low[at].min(order[callee]);
                    }
                    continue;
                }
                work.pop();
                if let Some(&(parent, _)) = work.last() {
                    low[parent] = low[parent].min(low[at]);
                }
                if low[at] != order[at] {
                    continue;
                }
                let mut members = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member] = false;
                    members.push(member);
                    if member == at {
                        break;
                    }
                }
                let recursive = members.len() > 1 || self.callees[at].contains(&at);
                if recursive {
                    members.sort_unstable();
                    cycles.push(members);
                }
            }
        }
        cycles.sort();
        cycles
    }

    /// PageRank over the call edges (damping 0.85, a symbol that calls
    /// nothing spreads its rank over every symbol): a function many
    /// well-ranked functions call ranks high.
    pub(crate) fn rank(&self) -> Vec<f64> {
        const DAMPING: f64 = 0.85;
        const ROUNDS: usize = 60;
        let count = self.symbols.len();
        if count == 0 {
            return Vec::new();
        }
        let share = 1.0 / count as f64;
        let mut rank = vec![share; count];
        for _ in 0..ROUNDS {
            let dangling: f64 = (0..count)
                .filter(|&at| self.callees[at].is_empty())
                .map(|at| rank[at])
                .sum();
            let base = (1.0 - DAMPING) * share + DAMPING * dangling * share;
            let mut next = vec![base; count];
            for (from, callees) in self.callees.iter().enumerate() {
                if callees.is_empty() {
                    continue;
                }
                let give = DAMPING * rank[from] / callees.len() as f64;
                for &to in callees {
                    next[to] += give;
                }
            }
            let moved: f64 = next
                .iter()
                .zip(&rank)
                .map(|(new, old)| (new - old).abs())
                .sum();
            rank = next;
            if moved < 1e-10 {
                break;
            }
        }
        rank
    }

    /// The immediate dominator of every symbol `root` reaches through
    /// calls (`None` for `root` itself and for what it does not reach): the
    /// last function every call path from `root` passes through before it
    /// (Cooper, Harvey and Kennedy's iteration over reverse postorder).
    pub(crate) fn immediate_dominators(&self, root: usize) -> Vec<Option<usize>> {
        const NONE: usize = usize::MAX;
        let count = self.symbols.len();
        // Postorder of what root reaches, with an explicit stack.
        let mut number = vec![NONE; count];
        let mut postorder: Vec<usize> = Vec::new();
        let mut seen = vec![false; count];
        let mut work: Vec<(usize, usize)> = vec![(root, 0)];
        seen[root] = true;
        while let Some(&mut (at, ref mut child)) = work.last_mut() {
            if let Some(&callee) = self.callees[at].get(*child) {
                *child += 1;
                if !seen[callee] {
                    seen[callee] = true;
                    work.push((callee, 0));
                }
                continue;
            }
            number[at] = postorder.len();
            postorder.push(at);
            work.pop();
        }
        let mut idom = vec![NONE; count];
        idom[root] = root;
        let intersect = |idom: &[usize], mut a: usize, mut b: usize| {
            while a != b {
                while number[a] < number[b] {
                    a = idom[a];
                }
                while number[b] < number[a] {
                    b = idom[b];
                }
            }
            a
        };
        let mut changed = true;
        while changed {
            changed = false;
            for &at in postorder.iter().rev() {
                if at == root {
                    continue;
                }
                let mut best = NONE;
                for &caller in &self.callers[at] {
                    if number[caller] == NONE || idom[caller] == NONE {
                        continue;
                    }
                    best = if best == NONE {
                        caller
                    } else {
                        intersect(&idom, caller, best)
                    };
                }
                if best != NONE && idom[at] != best {
                    idom[at] = best;
                    changed = true;
                }
            }
        }
        (0..count)
            .map(|at| (at != root && idom[at] != NONE).then_some(idom[at]))
            .collect()
    }

    /// Up to `limit` call paths from `from` to `to` that visit no function
    /// twice and make at most `max_calls` calls, shortest first, and whether
    /// the search stopped early (its budget or `deadline`). Only functions
    /// that can still reach `to` in the calls left are followed.
    pub(crate) fn paths(
        &self,
        from: usize,
        to: usize,
        limit: usize,
        max_calls: usize,
        deadline: Option<Instant>,
    ) -> (Vec<Vec<usize>>, bool) {
        // Calls from each symbol to the target along the shortest path.
        let mut left = vec![usize::MAX; self.symbols.len()];
        left[to] = 0;
        let mut queue = VecDeque::from([to]);
        while let Some(at) = queue.pop_front() {
            for &caller in &self.callers[at] {
                if left[caller] == usize::MAX {
                    left[caller] = left[at] + 1;
                    queue.push_back(caller);
                }
            }
        }
        let mut found = Vec::new();
        if left[from] == usize::MAX || left[from] > max_calls {
            return (found, false);
        }
        // Cheapest total first: calls made plus the fewest still needed.
        let mut heap: BinaryHeap<Reverse<(usize, Vec<usize>)>> = BinaryHeap::new();
        heap.push(Reverse((left[from], vec![from])));
        let mut expanded = 0usize;
        while let Some(Reverse((_, path))) = heap.pop() {
            let Some(&last) = path.last() else {
                continue;
            };
            if (last == to && path.len() > 1) || (from == to && path.len() == 1) {
                found.push(path);
                if found.len() == limit {
                    return (found, false);
                }
                continue;
            }
            expanded += 1;
            let late = expanded % 1024 == 0 && deadline.is_some_and(|at| Instant::now() >= at);
            if expanded > PATH_EXPANSIONS || late {
                return (found, true);
            }
            let made = path.len() - 1;
            for &callee in &self.callees[last] {
                let needs = left[callee];
                if needs == usize::MAX || made + 1 + needs > max_calls || path.contains(&callee) {
                    continue;
                }
                let mut longer = path.clone();
                longer.push(callee);
                heap.push(Reverse((made + 1 + needs, longer)));
            }
        }
        (found, false)
    }
}

/// The statement's call graph, read on first use.
struct Loaded {
    index: PathBuf,
    graph: OnceLock<Result<Arc<CallGraph>, String>>,
}

impl Loaded {
    fn graph(&self) -> rusqlite::Result<Arc<CallGraph>> {
        self.graph
            .get_or_init(|| {
                crate::db::ro::open_read_only(&self.index, Duration::from_secs(2))
                    .and_then(|conn| CallGraph::load(&conn))
                    .map(Arc::new)
                    .map_err(|error| format!("reading the call graph: {error}"))
            })
            .clone()
            .map_err(user_error)
    }
}

/// Marks the statement as inside a function for its body: the functions
/// here do bounded work (or stop at the deadline themselves), so the
/// statement's deadline waits for them to return and the row they produced
/// is read, as with `flow()`.
pub(super) struct Held<'a>(&'a AtomicBool);

impl<'a> Held<'a> {
    pub(super) fn new(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Relaxed);
        Held(flag)
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// An optional text argument: `Ok(None)` for NULL.
fn text_arg(ctx: &Context<'_>, at: usize, what: &str) -> rusqlite::Result<Option<String>> {
    match ctx.get_raw(at) {
        ValueRef::Null => Ok(None),
        ValueRef::Text(text) => Ok(Some(String::from_utf8_lossy(text).into_owned())),
        _ => Err(user_error(format!("{what} is a node id (nodes.id)"))),
    }
}

/// An optional count argument within `1..=most`: `default` when absent or NULL.
pub(super) fn count_arg(
    ctx: &Context<'_>,
    at: usize,
    default: usize,
    most: usize,
    what: &str,
) -> rusqlite::Result<usize> {
    if at >= ctx.len() {
        return Ok(default);
    }
    match ctx.get_raw(at) {
        ValueRef::Null => Ok(default),
        ValueRef::Integer(count) if count >= 1 => {
            Ok(usize::try_from(count).unwrap_or(most).min(most))
        }
        _ => Err(user_error(format!("{what} is a positive integer"))),
    }
}

pub(super) fn to_text(rows: Vec<Value>) -> rusqlite::Result<Option<String>> {
    serde_json::to_string(&rows)
        .map(Some)
        .map_err(|error| user_error(error.to_string()))
}

/// Register `call_cycles`, `call_rank`, `call_dominators` and `call_paths` on
/// `conn`; they read the index at `index`.
pub(super) fn register(
    conn: &Connection,
    index: &Path,
    deadline: Option<Instant>,
    in_function: &Arc<AtomicBool>,
) -> rusqlite::Result<()> {
    let loaded = Arc::new(Loaded {
        index: index.to_path_buf(),
        graph: OnceLock::new(),
    });
    let flags = FunctionFlags::SQLITE_UTF8;

    let source = Arc::clone(&loaded);
    let busy = Arc::clone(in_function);
    conn.create_scalar_function("call_cycles", 0, flags, move |_| {
        let _held = Held::new(&busy);
        let graph = source.graph()?;
        let mut rows = Vec::new();
        for (number, members) in graph.cycles().iter().enumerate() {
            for &member in members {
                let mut row = serde_json::Map::new();
                row.insert("cycle".into(), json!(number + 1));
                row.insert("size".into(), json!(members.len()));
                row.extend(graph.describe(member));
                rows.push(Value::Object(row));
            }
        }
        to_text(rows)
    })?;

    let source = Arc::clone(&loaded);
    let busy = Arc::clone(in_function);
    conn.create_scalar_function("call_rank", -1, flags, move |ctx| {
        let _held = Held::new(&busy);
        if ctx.len() > 1 {
            return Err(user_error("call_rank([rows])".into()));
        }
        let rows = count_arg(ctx, 0, DEFAULT_RANK_ROWS, usize::MAX, "call_rank: rows")?;
        let graph = source.graph()?;
        let rank = graph.rank();
        let mut order: Vec<usize> = (0..rank.len()).collect();
        order.sort_by(|&a, &b| rank[b].total_cmp(&rank[a]).then(a.cmp(&b)));
        let rows = order
            .into_iter()
            .take(rows)
            .map(|at| {
                let mut row = graph.describe(at);
                row.insert("rank".into(), json!(rank[at]));
                row.insert("callers".into(), json!(graph.callers[at].len()));
                row.insert("callees".into(), json!(graph.callees[at].len()));
                Value::Object(row)
            })
            .collect();
        to_text(rows)
    })?;

    let source = Arc::clone(&loaded);
    let busy = Arc::clone(in_function);
    conn.create_scalar_function("call_dominators", -1, flags, move |ctx| {
        let _held = Held::new(&busy);
        if !(1..=2).contains(&ctx.len()) {
            return Err(user_error("call_dominators(root_id[, node_id])".into()));
        }
        let Some(root) = text_arg(ctx, 0, "call_dominators: the root")? else {
            return Ok(None);
        };
        let graph = source.graph()?;
        let Some(root) = graph.at(&root) else {
            return to_text(Vec::new());
        };
        let idom = graph.immediate_dominators(root);
        if ctx.len() == 2 {
            // The chain of functions every path from the root to the node
            // passes through, the root first.
            let Some(node) = text_arg(ctx, 1, "call_dominators: the node")? else {
                return Ok(None);
            };
            let Some(mut at) = graph.at(&node) else {
                return to_text(Vec::new());
            };
            if at != root && idom[at].is_none() {
                return to_text(Vec::new());
            }
            let mut chain = vec![at];
            while let Some(above) = idom[at] {
                chain.push(above);
                at = above;
            }
            chain.reverse();
            let rows = chain
                .into_iter()
                .enumerate()
                .map(|(step, at)| {
                    let mut row = serde_json::Map::new();
                    row.insert("step".into(), json!(step));
                    row.extend(graph.describe(at));
                    Value::Object(row)
                })
                .collect();
            return to_text(rows);
        }
        let rows = (0..idom.len())
            .filter(|&at| at == root || idom[at].is_some())
            .map(|at| {
                let mut row = graph.describe(at);
                let above = idom[at];
                row.insert(
                    "dominator".into(),
                    above.map_or(Value::Null, |above| json!(graph.symbols[above].id)),
                );
                row.insert(
                    "dominatorName".into(),
                    above.map_or(Value::Null, |above| json!(graph.symbols[above].name)),
                );
                Value::Object(row)
            })
            .collect();
        to_text(rows)
    })?;

    let source = loaded;
    let busy = Arc::clone(in_function);
    conn.create_scalar_function("call_paths", -1, flags, move |ctx| {
        let _held = Held::new(&busy);
        if !(2..=4).contains(&ctx.len()) {
            return Err(user_error(
                "call_paths(from_id, to_id[, paths[, max_calls]])".into(),
            ));
        }
        let (Some(from), Some(to)) = (
            text_arg(ctx, 0, "call_paths: the start")?,
            text_arg(ctx, 1, "call_paths: the end")?,
        ) else {
            return Ok(None);
        };
        let limit = count_arg(ctx, 2, DEFAULT_PATHS, MAX_PATHS, "call_paths: paths")?;
        let depth = count_arg(
            ctx,
            3,
            DEFAULT_PATH_DEPTH,
            MAX_PATH_DEPTH,
            "call_paths: max_calls",
        )?;
        let graph = source.graph()?;
        let (Some(from), Some(to)) = (graph.at(&from), graph.at(&to)) else {
            return to_text(Vec::new());
        };
        let (paths, stopped) = graph.paths(from, to, limit, depth, deadline);
        let mut rows = Vec::new();
        for (number, path) in paths.iter().enumerate() {
            for (step, &at) in path.iter().enumerate() {
                let mut row = serde_json::Map::new();
                row.insert("path".into(), json!(number + 1));
                row.insert("step".into(), json!(step));
                row.extend(graph.describe(at));
                if stopped {
                    row.insert("searchStopped".into(), json!(true));
                }
                rows.push(Value::Object(row));
            }
        }
        to_text(rows)
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A graph of one-letter functions from "a>b" call pairs.
    fn build(names: &str, calls: &[&str]) -> CallGraph {
        let symbols = names
            .chars()
            .map(|name| Symbol {
                id: name.to_string(),
                name: name.to_string(),
                kind: "function".into(),
                file: "f.rs".into(),
                line: 1,
            })
            .collect();
        let calls: Vec<(String, String)> = calls
            .iter()
            .map(|call| {
                let (from, to) = call.split_once('>').unwrap();
                (from.to_string(), to.to_string())
            })
            .collect();
        CallGraph::new(symbols, &calls)
    }

    fn names(graph: &CallGraph, members: &[usize]) -> String {
        members
            .iter()
            .map(|&at| graph.symbols[at].name.as_str())
            .collect()
    }

    #[test]
    fn cycles_are_components_of_two_or_more_and_self_calls() {
        let graph = build(
            "abcdef",
            &["a>b", "b>c", "c>a", "c>d", "d>d", "e>f", "a>zz"],
        );
        let cycles: Vec<String> = graph
            .cycles()
            .iter()
            .map(|members| names(&graph, members))
            .collect();
        assert_eq!(cycles, ["abc", "d"]);
    }

    #[test]
    fn a_long_chain_does_not_overflow_the_stack() {
        let count = 200_000;
        let symbols = (0..count)
            .map(|at| Symbol {
                id: format!("{at:06}"),
                name: at.to_string(),
                kind: "function".into(),
                file: "f.rs".into(),
                line: 1,
            })
            .collect();
        let mut calls: Vec<(String, String)> = (0..count - 1)
            .map(|at| (format!("{at:06}"), format!("{:06}", at + 1)))
            .collect();
        calls.push((format!("{:06}", count - 1), format!("{:06}", 0)));
        let graph = CallGraph::new(symbols, &calls);
        let cycles = graph.cycles();
        assert_eq!(cycles.len(), 1);
        assert_eq!(cycles[0].len(), count);
        assert_eq!(graph.immediate_dominators(0)[count - 1], Some(count - 2));
    }

    #[test]
    fn rank_sums_to_one_and_favours_the_most_called() {
        let graph = build("abcd", &["a>d", "b>d", "c>d", "a>b"]);
        let rank = graph.rank();
        let total: f64 = rank.iter().sum();
        assert!((total - 1.0).abs() < 1e-6, "{total}");
        let top = (0..rank.len())
            .max_by(|&a, &b| rank[a].total_cmp(&rank[b]))
            .unwrap();
        assert_eq!(graph.symbols[top].name, "d");
        assert!(build("", &[]).rank().is_empty());
    }

    #[test]
    fn dominators_name_the_last_function_every_path_passes() {
        // a calls b and c, both call d, d calls e; f is not reached.
        let graph = build("abcdef", &["a>b", "a>c", "b>d", "c>d", "d>e", "f>e"]);
        let idom = graph.immediate_dominators(0);
        let of = |name: char| {
            let at = graph.at(&name.to_string()).unwrap();
            idom[at].map(|above| graph.symbols[above].name.clone())
        };
        assert_eq!(of('a'), None);
        assert_eq!(of('b').as_deref(), Some("a"));
        assert_eq!(of('d').as_deref(), Some("a"));
        assert_eq!(of('e').as_deref(), Some("d"));
        assert_eq!(of('f'), None);
    }

    #[test]
    fn paths_come_shortest_first_and_visit_no_function_twice() {
        let graph = build("abcde", &["a>b", "b>e", "a>c", "c>d", "d>e", "b>a", "a>e"]);
        let (paths, stopped) = graph.paths(0, 4, 10, 12, None);
        assert!(!stopped);
        let found: Vec<String> = paths.iter().map(|path| names(&graph, path)).collect();
        assert_eq!(found, ["ae", "abe", "acde"]);
        let (two, _) = graph.paths(0, 4, 2, 12, None);
        assert_eq!(two.len(), 2);
        let (short, _) = graph.paths(0, 4, 10, 2, None);
        assert_eq!(short.len(), 2);
        let (none, _) = graph.paths(4, 0, 10, 12, None);
        assert!(none.is_empty());
    }
}
