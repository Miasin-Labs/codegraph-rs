//! `codegraph flow`: one function's control-flow graph in source terms (`codegraph::flow`).

use codegraph::flow::{FlowGraph, FlowOptions, Selector, flow, syntax_flow};
use codegraph::mir::MirOptions;
use serde_json::json;

use super::cli::FlowArgs;
use super::mir::{print_pretty, project_relative};
use super::{error_msg, process, resolve_project_path};

pub(crate) fn cmd_flow(args: &FlowArgs) {
    let project_path = resolve_project_path(args.path.as_deref());
    let relative = project_relative(&project_path, &args.file);
    let selector = Selector::parse(&args.target);
    let options = FlowOptions {
        level: args.level,
        cleanup: args.cleanup,
        refresh: !args.no_refresh,
        mir: MirOptions::from_env(),
    };
    let result = if args.syntax {
        syntax_flow(
            &project_path,
            &relative,
            &selector,
            "asked for with --syntax",
        )
    } else {
        flow(&project_path, &relative, &selector, &options)
    };
    match result {
        Ok(graph) if args.json => print_pretty(&graph),
        Ok(graph) => print_graph(&graph),
        Err(error) if args.json => {
            print_pretty(&json!({"notFound": true, "error": error, "message": error.to_string()}));
            process::exit(1);
        }
        Err(error) => {
            error_msg(&error.to_string());
            process::exit(1);
        }
    }
}

/// The graph as text: a header, then each block with its lines, label and edges.
fn print_graph(graph: &FlowGraph) {
    println!(
        "{}  {}:{}   [{} blocks, {}]",
        graph.function,
        graph.file,
        graph.line,
        graph.blocks.len(),
        graph.source
    );
    for block in &graph.blocks {
        let lines = match block.lines {
            Some([first, last]) if first == last => format!(":{first}"),
            Some([first, last]) => format!(":{first}-{last}"),
            None => String::new(),
        };
        println!(
            "B{:<4} {:<10} {}  {}",
            block.id, lines, block.kind, block.label
        );
        for edge in &block.succ {
            let label = if edge.label.is_empty() {
                String::new()
            } else {
                format!("{} ", edge.label)
            };
            println!("        {label}→ B{}", edge.to);
        }
    }
}
