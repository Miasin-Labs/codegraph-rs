//! Views of one function's graph beside `flow()`: the graph as text (`flow_text`), each block's
//! dominators (`flow_dominators`), the paths between two blocks (`flow_paths`) and where a
//! variable's value comes from (`flow_defs`). Each takes `flow()`'s path and function and names
//! blocks by their ids in `flow()`'s JSON (`B3` in the text).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use rusqlite::Connection;
use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::types::ValueRef;
use serde_json::{Value, json};

use super::callgraph::{CallGraph, Held, Symbol, count_arg, to_text};
use super::{View, flow_graph, user_error, view_args};
use crate::flow::text::{block_name, render};
use crate::flow::{BlockId, FlowGraph};

/// Paths `flow_paths()` answers when no count is given, and the most it answers.
const DEFAULT_PATHS: usize = 10;
const MAX_PATHS: usize = 200;

/// Register the functions on `conn`; they compile only as `flow()` does (`compile`, within
/// `deadline`).
pub(super) fn register(
    conn: &Connection,
    project_root: &Path,
    compile: bool,
    deadline: Option<Instant>,
    in_function: &Arc<AtomicBool>,
) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8;
    let reader = Arc::new(Reader {
        root: project_root.to_path_buf(),
        compile,
        deadline,
        busy: Arc::clone(in_function),
    });

    let read = Arc::clone(&reader);
    conn.create_scalar_function("flow_text", -1, flags, move |ctx| {
        if !(2..=4).contains(&ctx.len()) {
            return Err(user_error(
                "flow_text(path, function_or_line[, level[, cleanup]])".into(),
            ));
        }
        let view = view_args("flow_text", ctx, 2)?;
        let Some(graph) = read.graph("flow_text", ctx, view)? else {
            return Ok(None);
        };
        Ok(Some(render(&graph)))
    })?;

    let read = Arc::clone(&reader);
    conn.create_scalar_function("flow_dominators", -1, flags, move |ctx| {
        if !(2..=4).contains(&ctx.len()) {
            return Err(user_error(
                "flow_dominators(path, function_or_line[, level[, cleanup]])".into(),
            ));
        }
        let view = view_args("flow_dominators", ctx, 2)?;
        let Some(graph) = read.graph("flow_dominators", ctx, view)? else {
            return Ok(None);
        };
        to_text(dominator_rows(&graph))
    })?;

    let read = Arc::clone(&reader);
    conn.create_scalar_function("flow_paths", -1, flags, move |ctx| {
        if !(4..=7).contains(&ctx.len()) {
            return Err(user_error(
                "flow_paths(path, function_or_line, from_block, to_block[, paths[, level[, cleanup]]])"
                    .into(),
            ));
        }
        let (Some(from), Some(to)) = (block_arg(ctx, 2, "from")?, block_arg(ctx, 3, "to")?) else {
            return Ok(None);
        };
        let limit = count_arg(ctx, 4, DEFAULT_PATHS, MAX_PATHS, "flow_paths: paths")?;
        let view = view_args("flow_paths", ctx, 5)?;
        let Some(graph) = read.graph("flow_paths", ctx, view)? else {
            return Ok(None);
        };
        path_rows(&graph, &from, &to, limit, read.deadline).and_then(to_text)
    })?;

    let read = reader;
    conn.create_scalar_function("flow_defs", -1, flags, move |ctx| {
        if !(3..=5).contains(&ctx.len()) {
            return Err(user_error(
                "flow_defs(path, function_or_line, variable[, level[, cleanup]])".into(),
            ));
        }
        let var = match ctx.get_raw(2) {
            ValueRef::Null => return Ok(None),
            ValueRef::Text(text) => String::from_utf8_lossy(text).into_owned(),
            _ => {
                return Err(user_error(
                    "flow_defs: the variable is a name (`total`, `self.limit`)".into(),
                ));
            }
        };
        let view = view_args("flow_defs", ctx, 3)?;
        let Some(graph) = read.graph("flow_defs", ctx, view)? else {
            return Ok(None);
        };
        let Some(events) = crate::flow::defs::def_use(&graph, &var) else {
            return Err(user_error(format!(
                "flow_defs: the graph of {} has no def/use facts ({}); only rustc MIR graphs \
                 carry them",
                graph.function, graph.source
            )));
        };
        serde_json::to_string(&events)
            .map(Some)
            .map_err(|error| user_error(format!("flow_defs: {error}")))
    })?;
    Ok(())
}

/// What the functions share: how `flow()` reads a graph.
struct Reader {
    root: std::path::PathBuf,
    compile: bool,
    deadline: Option<Instant>,
    busy: Arc<AtomicBool>,
}

impl Reader {
    /// The graph the first two arguments name, viewed as `view`; the statement's deadline waits
    /// for it, as for `flow()`.
    fn graph(
        &self,
        function: &str,
        ctx: &Context<'_>,
        view: View,
    ) -> rusqlite::Result<Option<FlowGraph>> {
        let _held = Held::new(&self.busy);
        flow_graph(function, &self.root, self.compile, self.deadline, ctx, view)
    }
}

/// The graph's blocks as a [`CallGraph`] (a block is a symbol, an edge a call), for its
/// dominators and paths.
fn as_call_graph(graph: &FlowGraph) -> CallGraph {
    let symbols = graph
        .blocks
        .iter()
        .map(|block| Symbol {
            id: block.id.to_string(),
            name: block_name(block),
            kind: block.kind.clone(),
            file: graph.file.clone(),
            line: block.lines.map_or(0, |[first, _]| i64::from(first)),
        })
        .collect();
    let edges: Vec<(String, String)> = graph
        .blocks
        .iter()
        .flat_map(|block| {
            block
                .succ
                .iter()
                .map(move |edge| (block.id.to_string(), edge.to.to_string()))
        })
        .collect();
    CallGraph::new(symbols, &edges)
}

fn block_id(symbol: &Symbol) -> BlockId {
    symbol.id.parse().unwrap_or_default()
}

/// Each block the entry reaches with its immediate dominator and its chain of dominators,
/// nearest first: the blocks every path from the entry runs before it.
fn dominator_rows(graph: &FlowGraph) -> Vec<Value> {
    let blocks = as_call_graph(graph);
    let Some(entry) = blocks.at(&graph.entry.to_string()) else {
        return Vec::new();
    };
    let idom = blocks.immediate_dominators(entry);
    let mut rows = Vec::new();
    for (at, block) in graph.blocks.iter().enumerate() {
        let Some(me) = blocks.at(&block.id.to_string()) else {
            continue;
        };
        if me != entry && idom[me].is_none() {
            continue;
        }
        let mut chain = Vec::new();
        let mut next = idom[me];
        while let Some(above) = next {
            chain.push(block_id(blocks.symbol(above)));
            next = idom[above];
        }
        rows.push(json!({
            "block": block.id,
            "name": block_name(block),
            "order": at,
            "idom": chain.first(),
            "dominators": chain,
        }));
    }
    rows
}

/// The simple paths from block `from` to block `to`, shortest first, one row per step.
fn path_rows(
    graph: &FlowGraph,
    from: &str,
    to: &str,
    limit: usize,
    deadline: Option<Instant>,
) -> rusqlite::Result<Vec<Value>> {
    let blocks = as_call_graph(graph);
    let find = |wanted: &str| -> rusqlite::Result<usize> {
        let id = if wanted.eq_ignore_ascii_case("exit") {
            graph
                .blocks
                .iter()
                .find(|block| block.kind == "exit")
                .map(|block| block.id.to_string())
        } else {
            let digits = wanted.trim_start_matches(['B', 'b']);
            digits.parse::<BlockId>().ok().map(|id| id.to_string())
        };
        id.and_then(|id| blocks.at(&id)).ok_or_else(|| {
            user_error(format!(
                "flow_paths: {wanted} is not a block of {} (blocks are flow()'s ids: 3, B3 or exit)",
                graph.function
            ))
        })
    };
    let (from, to) = (find(from)?, find(to)?);
    let (paths, stopped) = blocks.paths(from, to, limit, graph.blocks.len().max(1), deadline);
    let kinds: HashMap<BlockId, &crate::flow::Block> =
        graph.blocks.iter().map(|block| (block.id, block)).collect();
    let mut rows = Vec::new();
    for (number, path) in paths.iter().enumerate() {
        for (step, &at) in path.iter().enumerate() {
            let id = block_id(blocks.symbol(at));
            let block = kinds[&id];
            let mut row = json!({
                "path": number + 1,
                "step": step,
                "block": id,
                "name": block_name(block),
                "kind": block.kind,
                "label": block.label,
                "lines": block.lines,
            });
            if stopped {
                row["searchStopped"] = json!(true);
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

/// A block argument: an integer id, or text (`B3`, `3`, `exit`); `None` for NULL.
fn block_arg(ctx: &Context<'_>, at: usize, what: &str) -> rusqlite::Result<Option<String>> {
    match ctx.get_raw(at) {
        ValueRef::Null => Ok(None),
        ValueRef::Integer(id) => Ok(Some(id.to_string())),
        ValueRef::Text(text) => Ok(Some(String::from_utf8_lossy(text).into_owned())),
        _ => Err(user_error(format!(
            "flow_paths: {what} is a block (3, 'B3' or 'exit')"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::Block;

    fn graph() -> FlowGraph {
        let block = |id: BlockId, succ: &[BlockId]| Block {
            id,
            lines: Some([id.max(0) as u32 + 1; 2]),
            kind: if id < 0 { "exit" } else { "goto" }.into(),
            succ: succ.iter().map(|&to| Block::edge(to, "")).collect(),
            ..Block::default()
        };
        // 0 → 1 → {2, 3} → 4 → exit, and 4 → 1 (a loop).
        FlowGraph::for_test(
            "f",
            vec![
                block(0, &[1]),
                block(1, &[2, 3]),
                block(2, &[4]),
                block(3, &[4]),
                block(4, &[1, -1]),
                block(-1, &[]),
            ],
        )
    }

    #[test]
    fn a_block_is_dominated_by_what_every_path_to_it_runs() {
        let rows = dominator_rows(&graph());
        let of = |id: i64| {
            rows.iter()
                .find(|row| row["block"] == id)
                .map(|row| row["dominators"].clone())
                .unwrap()
        };
        assert_eq!(of(0), json!([]));
        assert_eq!(of(4), json!([1, 0]));
        assert_eq!(of(-1), json!([4, 1, 0]));
    }

    #[test]
    fn paths_between_blocks_come_shortest_first() {
        let rows = path_rows(&graph(), "B1", "exit", 10, None).unwrap();
        let paths: Vec<Vec<i64>> = (1..=2)
            .map(|n| {
                rows.iter()
                    .filter(|row| row["path"] == n)
                    .map(|row| row["block"].as_i64().unwrap())
                    .collect()
            })
            .collect();
        assert_eq!(paths, [vec![1, 2, 4, -1], vec![1, 3, 4, -1]]);
        assert!(path_rows(&graph(), "B9", "exit", 10, None).is_err());
    }
}
