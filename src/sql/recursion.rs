//! `unguarded_cycles(guard, ...)`: the recursion in a Rust project that no stack-depth guard
//! bounds, from the MIR layer's stored bodies (no compile).
//!
//! A call is unguarded when some path from its function's entry reaches it without running a
//! guard first: a call to a function the guards name (by its last path segment:
//! `ensure_sufficient_stack`), or to a project function that runs one before its first branch.
//! A closure or `async` body runs where its parent creates it: its parent's edge to it is
//! unguarded unless the parent calls a guard anywhere (the closure handed to
//! `ensure_sufficient_stack(|| ..)`). The answer is every cycle of unguarded calls, a
//! `dyn`/generic call counted for each implementation rustc lists; unwind paths are left out.
//! Bodies are keyed by the MIR driver's names, so bodies sharing a name are one function here
//! (`sharedName` marks a cycle member whose name several bodies have).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rusqlite::Connection;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::ValueRef;
use serde::Deserialize;
use serde_json::{Value, json};

use super::callgraph::{CallGraph, Held, Symbol, to_text};
use super::user_error;

pub(super) fn register(
    conn: &Connection,
    project_root: &Path,
    in_function: &Arc<AtomicBool>,
) -> rusqlite::Result<()> {
    let root = project_root.to_path_buf();
    let busy = Arc::clone(in_function);
    conn.create_scalar_function(
        "unguarded_cycles",
        -1,
        FunctionFlags::SQLITE_UTF8,
        move |ctx| {
            let mut guards = HashSet::new();
            for at in 0..ctx.len() {
                match ctx.get_raw(at) {
                    ValueRef::Text(text) => {
                        guards.insert(short_name(&String::from_utf8_lossy(text)).to_string());
                    }
                    ValueRef::Null => {}
                    _ => {
                        return Err(user_error(
                            "unguarded_cycles: a guard is a function name".into(),
                        ));
                    }
                }
            }
            if guards.is_empty() {
                return Err(user_error(
                    "unguarded_cycles(guard[, guard...]): name the stack-depth guard functions \
                 (`ensure_sufficient_stack`)"
                        .into(),
                ));
            }
            let _held = Held::new(&busy);
            to_text(unguarded_cycles(&root, &guards)?)
        },
    )
}

/// A stored MIR body, as much of it as the walk reads.
struct Body {
    name: String,
    path: String,
    kind: String,
    parent: Option<String>,
    line: i64,
    graph: Stored,
}

#[derive(Debug, Default, Deserialize)]
struct Stored {
    #[serde(default)]
    entry: usize,
    #[serde(default)]
    blocks: Vec<StoredBlock>,
}

#[derive(Debug, Default, Deserialize)]
struct StoredBlock {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    succ: Vec<StoredEdge>,
    #[serde(default)]
    cleanup: bool,
    #[serde(default)]
    target: Option<StoredTarget>,
    #[serde(default)]
    impls: Vec<StoredTarget>,
    #[serde(default)]
    at: Option<u32>,
    #[serde(default)]
    lines: Option<[u32; 2]>,
}

#[derive(Debug, Deserialize)]
struct StoredEdge {
    to: i64,
    #[serde(default)]
    label: String,
}

#[derive(Debug, Deserialize)]
struct StoredTarget {
    name: String,
}

impl StoredBlock {
    /// The project functions a call block may run: its target, or each implementation of a
    /// `dyn`/generic call.
    fn callees(&self) -> impl Iterator<Item = &str> {
        self.target
            .iter()
            .chain(&self.impls)
            .map(|target| target.name.as_str())
    }

    /// The name a call block spells (`call stacker::maybe_grow::<..>(..)` → `maybe_grow`).
    fn called(&self) -> Option<&str> {
        let called = self.label.strip_prefix("call ")?;
        Some(short_name(called.strip_suffix("(..)").unwrap_or(called)))
    }

    fn line(&self) -> Option<u32> {
        self.at.or(self.lines.map(|[first, _]| first))
    }
}

impl Stored {
    /// The successors of block `at` on normal paths (no unwind edge, no cleanup block).
    fn next(&self, at: usize) -> impl Iterator<Item = usize> + '_ {
        self.blocks[at]
            .succ
            .iter()
            .filter(|edge| edge.label != "unwind")
            .filter_map(|edge| usize::try_from(edge.to).ok())
            .filter(|&to| self.blocks.get(to).is_some_and(|block| !block.cleanup))
    }
}

/// A path's last segment without generic arguments: `a::b::<T>::f::<U>` → `f`.
fn short_name(path: &str) -> &str {
    let mut text = path;
    // Trailing generic arguments: `f::<U>`, `Vec<u8>`.
    while text.ends_with('>') {
        let mut depth = 0usize;
        let open = text.char_indices().rev().find_map(|(at, c)| {
            match c {
                '>' => depth += 1,
                '<' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(at);
                    }
                }
                _ => {}
            }
            None
        });
        let Some(open) = open else {
            break;
        };
        text = &text[..open];
        text = text.strip_suffix("::").unwrap_or(text);
    }
    // The last `::` outside a qualified path's `<T as Trait>`.
    let mut depth = 0usize;
    for (at, c) in text.char_indices().rev() {
        match c {
            '>' => depth += 1,
            '<' => depth = depth.saturating_sub(1),
            ':' if depth == 0 && text[..at].ends_with(':') => return &text[at + 1..],
            _ => {}
        }
    }
    text
}

fn load(root: &Path) -> rusqlite::Result<Vec<Body>> {
    let store = crate::mir::store::read_db_path(root);
    if !store.is_file() {
        return Err(user_error(
            "unguarded_cycles: no MIR store (a Rust project's `codegraph sync` builds it)".into(),
        ));
    }
    let conn = crate::db::ro::open_read_only(&store, Duration::from_secs(2))
        .map_err(|error| user_error(format!("unguarded_cycles: the MIR store: {error}")))?;
    let mut statement =
        conn.prepare("SELECT name, path, kind, parent, def_line, graph FROM bodies")?;
    let rows = statement.query_map([], |row| {
        let blob: Vec<u8> = row.get(5)?;
        let graph = miniz_oxide::inflate::decompress_to_vec(&blob)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Stored>(&bytes).ok())
            .unwrap_or_default();
        Ok(Body {
            name: row.get(0)?,
            path: row.get(1)?,
            kind: row.get(2)?,
            parent: row.get(3)?,
            line: row.get(4)?,
            graph,
        })
    })?;
    rows.collect()
}

/// Whether block `block` of a body runs a guard: calls one by name, or calls a project
/// function that runs one first.
fn runs_guard(block: &StoredBlock, guards: &HashSet<String>, guarded: &HashSet<&str>) -> bool {
    block.kind == "call"
        && (block.called().is_some_and(|name| guards.contains(name))
            || block.target.as_ref().is_some_and(|target| {
                guards.contains(short_name(&target.name)) || guarded.contains(target.name.as_str())
            }))
}

/// The bodies that run a guard before their first branch, to a fixed point (a call to one
/// guards the path through it like a guard does).
fn entry_guarded<'b>(bodies: &'b [Body], guards: &HashSet<String>) -> HashSet<&'b str> {
    let mut guarded: HashSet<&str> = HashSet::new();
    let mut changed = true;
    while changed {
        changed = false;
        for body in bodies {
            if guarded.contains(body.name.as_str()) {
                continue;
            }
            let graph = &body.graph;
            let mut at = graph.entry;
            let mut seen = HashSet::new();
            while let Some(block) = graph.blocks.get(at) {
                if runs_guard(block, guards, &guarded) {
                    guarded.insert(&body.name);
                    changed = true;
                    break;
                }
                let next: Vec<usize> = graph.next(at).collect();
                match next.as_slice() {
                    [only] if block.kind != "switch" && seen.insert(*only) => at = *only,
                    _ => break,
                }
            }
        }
    }
    guarded
}

/// A body's calls that some path from its entry reaches without running a guard: callee and
/// line.
fn unguarded_calls<'b>(
    body: &'b Body,
    guards: &HashSet<String>,
    guarded: &HashSet<&str>,
) -> Vec<(&'b str, Option<u32>)> {
    let graph = &body.graph;
    let mut calls = Vec::new();
    let mut seen = HashSet::new();
    let mut todo = vec![graph.entry];
    while let Some(at) = todo.pop() {
        let Some(block) = graph.blocks.get(at) else {
            continue;
        };
        if !seen.insert(at) || block.cleanup || runs_guard(block, guards, guarded) {
            continue;
        }
        calls.extend(block.callees().map(|callee| (callee, block.line())));
        todo.extend(graph.next(at));
    }
    calls
}

/// Unguarded calls between bodies: caller → callee → the lines it is called on.
type Calls<'b> = HashMap<&'b str, BTreeMap<&'b str, BTreeSet<u32>>>;

/// Every unguarded call, and every closure or coroutine its parent creates where no guard runs.
fn unguarded_edges<'b>(bodies: &'b [Body], guards: &HashSet<String>) -> Calls<'b> {
    let guarded = entry_guarded(bodies, guards);
    let calls_guard: HashSet<&str> = bodies
        .iter()
        .filter(|body| {
            body.graph
                .blocks
                .iter()
                .any(|block| runs_guard(block, guards, &guarded))
        })
        .map(|body| body.name.as_str())
        .collect();
    let mut calls: Calls<'b> = HashMap::new();
    for body in bodies {
        for (callee, line) in unguarded_calls(body, guards, &guarded) {
            let lines = calls.entry(&body.name).or_default().entry(callee);
            lines.or_default().extend(line);
        }
        let created = matches!(body.kind.as_str(), "closure" | "coroutine");
        if let Some(parent) = body.parent.as_deref().filter(|_| created)
            && !calls_guard.contains(parent)
        {
            let lines = calls.entry(parent).or_default().entry(&body.name);
            lines.or_default().extend(u32::try_from(body.line).ok());
        }
    }
    calls
}

fn unguarded_cycles(root: &Path, guards: &HashSet<String>) -> rusqlite::Result<Vec<Value>> {
    let bodies = load(root)?;
    let calls = unguarded_edges(&bodies, guards);
    let edges: Vec<(String, String)> = calls
        .iter()
        .flat_map(|(caller, callees)| {
            callees
                .keys()
                .map(|callee| (caller.to_string(), callee.to_string()))
        })
        .collect();
    let mut shared: HashMap<&str, usize> = HashMap::new();
    for body in &bodies {
        *shared.entry(body.name.as_str()).or_default() += 1;
    }
    let symbols: Vec<Symbol> = bodies
        .iter()
        .map(|body| Symbol {
            id: body.name.clone(),
            name: body.name.clone(),
            kind: body.kind.clone(),
            file: body.path.clone(),
            line: body.line,
        })
        .collect();
    let graph = CallGraph::new(symbols, &edges);
    let store = crate::mir::store::Store::open_read_only(root);
    let mut current: HashMap<String, bool> = HashMap::new();
    let mut rows = Vec::new();
    for (number, members) in graph.cycles().iter().enumerate() {
        let names: HashSet<&str> = members
            .iter()
            .map(|&at| graph.symbol(at).id.as_str())
            .collect();
        for &member in members {
            let symbol = graph.symbol(member);
            let within: Vec<Value> = calls
                .get(symbol.id.as_str())
                .into_iter()
                .flatten()
                .filter(|(callee, _)| names.contains(*callee))
                .map(|(callee, lines)| json!({"callee": callee, "lines": lines}))
                .collect();
            let is_current = *current.entry(symbol.file.clone()).or_insert_with(|| {
                store
                    .as_ref()
                    .is_some_and(|store| crate::mir::query::is_current(store, root, &symbol.file))
            });
            rows.push(json!({
                "cycle": number + 1,
                "size": members.len(),
                "function": symbol.name,
                "kind": symbol.kind,
                "file": symbol.file,
                "line": symbol.line,
                "current": is_current,
                // Several bodies go by this name (a nested item named like its parent, as
                // `#[tokio::test]` expands): calls to it cannot say which, and the cycle may be
                // the names', not the code's.
                "sharedName": shared.get(symbol.id.as_str()).is_some_and(|&count| count > 1),
                "calls": within,
            }));
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guard_is_named_by_its_last_segment() {
        assert_eq!(
            short_name("codegraph::ensure_sufficient_stack"),
            "ensure_sufficient_stack"
        );
        assert_eq!(short_name("stacker::maybe_grow::<R, F>"), "maybe_grow");
        assert_eq!(short_name("<T as krate::Walk>::walk"), "walk");
        assert_eq!(short_name("Vec::<u8>::push"), "push");
        assert_eq!(short_name("f"), "f");
    }

    fn call(target: &str, to: i64) -> StoredBlock {
        StoredBlock {
            kind: "call".into(),
            label: format!("call {}(..)", short_name(target)),
            succ: vec![StoredEdge {
                to,
                label: "ok".into(),
            }],
            target: Some(StoredTarget {
                name: target.into(),
            }),
            at: Some(to as u32 + 10),
            ..StoredBlock::default()
        }
    }

    fn ret() -> StoredBlock {
        StoredBlock {
            kind: "return".into(),
            ..StoredBlock::default()
        }
    }

    fn body(name: &str, kind: &str, parent: Option<&str>, blocks: Vec<StoredBlock>) -> Body {
        Body {
            name: name.into(),
            path: "src/a.rs".into(),
            kind: kind.into(),
            parent: parent.map(str::to_string),
            line: 1,
            graph: Stored { entry: 0, blocks },
        }
    }

    #[test]
    fn a_guard_before_the_recursive_call_bounds_it_and_a_closure_inherits_it() {
        let guards = HashSet::from(["ensure_sufficient_stack".to_string()]);
        // `walk` calls itself directly: unguarded. `safe` hands its recursion to a closure inside
        // the guard. `checked` calls `prelude`, which runs the guard first, then itself.
        let bodies = vec![
            body("k::walk", "fn", Some("k"), vec![call("k::walk", 1), ret()]),
            body(
                "k::safe",
                "fn",
                Some("k"),
                vec![call("k::ensure_sufficient_stack", 1), ret()],
            ),
            body(
                "k::safe::{closure#0}",
                "closure",
                Some("k::safe"),
                vec![call("k::safe", 1), ret()],
            ),
            body(
                "k::prelude",
                "fn",
                Some("k"),
                vec![call("k::ensure_sufficient_stack", 1), ret()],
            ),
            body(
                "k::checked",
                "fn",
                Some("k"),
                vec![call("k::prelude", 1), call("k::checked", 2), ret()],
            ),
        ];
        let guarded = entry_guarded(&bodies, &guards);
        assert!(guarded.contains("k::prelude") && !guarded.contains("k::walk"));
        let unguarded: Vec<Vec<&str>> = bodies
            .iter()
            .map(|body| {
                unguarded_calls(body, &guards, &guarded)
                    .into_iter()
                    .map(|(callee, _)| callee)
                    .collect()
            })
            .collect();
        assert_eq!(unguarded[0], ["k::walk"]);
        assert!(unguarded[1].is_empty());
        assert!(unguarded[4].is_empty(), "{:?}", unguarded[4]);
    }
}
