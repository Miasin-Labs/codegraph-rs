//! Rust graphs: the MIR layer's body of the function, in source terms.

use std::path::Path;

use super::graph::{Call, FlowGraph};
use super::tidy::tidy;
use super::{FlowError, FlowOptions, syntax};
use crate::codegraph::CodeGraph;
use crate::mir::query::{LookupError, Selector, lookup};

/// `relative`'s function `selector` from the MIR layer. A name the compiler's paths do not match is
/// retried by its definition line (from the index); a file the compiler cannot build, or a
/// function it does not build, gets the syntax graph with the reason in its `source`.
pub(super) fn flow(
    project_root: &Path,
    relative: &str,
    selector: &Selector,
    options: &FlowOptions,
) -> Result<FlowGraph, FlowError> {
    let reason = match mir(project_root, relative, selector, options) {
        Ok(graph) => return Ok(graph),
        Err(error) => error,
    };
    let reason = match (&reason, selector) {
        (LookupError::NotFound(_) | LookupError::Ambiguous(_), Selector::Name(name)) => {
            let lines = definition_lines(project_root, relative, name);
            match lines.as_slice() {
                [] => "the compiler builds no such function in this file's targets (a cfg'd-out item?)"
                    .to_string(),
                [(line, _)] => match mir(project_root, relative, &Selector::Line(*line, None), options) {
                    Ok(graph) => return Ok(graph),
                    Err(error) => build_error(&error),
                },
                several => {
                    return Err(FlowError::Ambiguous(
                        several
                            .iter()
                            .map(|(line, name)| format!("{name} (line {line})"))
                            .collect(),
                    ));
                }
            }
        }
        (LookupError::Ambiguous(candidates), Selector::Line(..)) => {
            return Err(FlowError::Ambiguous(candidates.clone()));
        }
        (error, _) => build_error(error),
    };
    syntax::flow(project_root, relative, selector, &reason)
}

fn mir(
    project_root: &Path,
    relative: &str,
    selector: &Selector,
    options: &FlowOptions,
) -> Result<FlowGraph, LookupError> {
    let found = lookup(
        project_root,
        Some(relative),
        selector,
        &options.mir,
        options.refresh,
    )?;
    let raw: FlowGraph = serde_json::from_value(found.graph)
        .map_err(|error| LookupError::NotFound(format!("unreadable MIR graph: {error}")))?;
    let calls = calls(&raw);
    let mut graph = tidy(raw, options.cleanup, options.level);
    graph.source = "rustc MIR (codegraph)".to_string();
    graph.calls = calls;
    Ok(graph)
}

/// The project functions a MIR graph calls, as the compiler resolved them, in first-call order.
fn calls(raw: &FlowGraph) -> Vec<Call> {
    let mut calls: Vec<Call> = Vec::new();
    for block in raw.blocks.iter().filter(|b| !b.cleanup) {
        let Some(target) = &block.target else {
            continue;
        };
        let index = match calls
            .iter()
            .position(|c| c.file == target.file && c.line == target.line)
        {
            Some(index) => index,
            None => {
                calls.push(Call {
                    name: target.name.clone(),
                    file: target.file.clone(),
                    line: target.line,
                    call_lines: Vec::new(),
                    dispatch: block.dispatch.clone(),
                    impls: block.impls.clone(),
                });
                calls.len() - 1
            }
        };
        if let Some(line) = block.at.or(block.lines.map(|[first, _]| first)) {
            calls[index].call_lines.push(line);
        }
    }
    calls
}

/// Why the compiler gave no graph, for the syntax graph's header.
fn build_error(error: &LookupError) -> String {
    let message = error.to_string();
    if message.contains("building the MIR driver failed") {
        return "the MIR driver does not build with this toolchain".to_string();
    }
    // A compile cut off by its budget or a SQL statement's deadline: the
    // crate may build fine, it was not given the time.
    if message.contains("ran out of time") {
        return "compiling the file ran out of time".to_string();
    }
    for line in message.lines() {
        let line = line.trim();
        let summary = line.contains("could not compile") || line.contains("aborting due to");
        if line.starts_with("error") && !summary {
            return format!(
                "the crate does not build ({})",
                line.chars().take(160).collect::<String>()
            );
        }
    }
    match error {
        LookupError::Off | LookupError::Stale(_) => message,
        _ => "the crate does not build".to_string(),
    }
}

/// The definitions in `relative` that `name` (`f`, `Type::f`, `Trait::f`) matches, from the
/// index: `(line, qualified name)`.
fn definition_lines(project_root: &Path, relative: &str, name: &str) -> Vec<(u32, String)> {
    let Ok(cg) = CodeGraph::open(project_root) else {
        return Vec::new();
    };
    let last = name.rsplit("::").next().unwrap_or(name);
    let owner = name.rsplit_once("::").map(|(owner, _)| owner);
    let mut found: Vec<(u32, String)> = cg
        .get_nodes_in_file(relative)
        .unwrap_or_default()
        .into_iter()
        .filter(|node| matches!(node.kind.as_str(), "function" | "method"))
        .filter(|node| node.name == last)
        .filter(|node| {
            owner.is_none_or(|owner| {
                node.qualified_name
                    .rsplit_once("::")
                    .is_some_and(|(parent, _)| {
                        parent == owner || parent.ends_with(&format!("::{owner}"))
                    })
            })
        })
        .map(|node| (node.start_line, node.qualified_name))
        .collect();
    cg.close();
    found.sort();
    found.dedup();
    found
}
