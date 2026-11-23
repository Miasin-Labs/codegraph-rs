//! `codegraph llvm` (`codegraph::llvm`): graphs from LLVM IR. CLI only.

use std::path::Path;

use codegraph::flow::FlowGraph;
use codegraph::llvm::recursion::recursion;
use codegraph::llvm::{Selector, llvm_cfg};

use super::{LlvmCommands, error_msg, process};

pub(crate) fn cmd_llvm(command: LlvmCommands) {
    match command {
        LlvmCommands::Show { target, file, json } => cmd_show(&target, Path::new(&file), json),
        LlvmCommands::Recursion {
            file,
            guards,
            release,
            json,
        } => cmd_recursion(Path::new(&file), &guards, release, json),
    }
}

fn print_pretty<T: serde::Serialize>(value: &T) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

/// codegraph llvm show <function|line> --file F
fn cmd_show(target: &str, file: &Path, json: bool) {
    let graph = match llvm_cfg(file, &Selector::parse(target)) {
        Ok(Some(graph)) => graph,
        Ok(None) => {
            error_msg(&format!(
                "no compile_commands.json holds {} (CMake: -DCMAKE_EXPORT_COMPILE_COMMANDS=ON; \
                 Meson writes one; otherwise `intercept-build make`)",
                file.display()
            ));
            process::exit(1);
        }
        Err(error) => {
            error_msg(&error.to_string());
            process::exit(1);
        }
    };
    if json {
        print_pretty(&graph);
    } else {
        print_graph(&graph);
    }
}

fn print_graph(graph: &FlowGraph) {
    println!(
        "{} ({}:{}, {})",
        graph.function, graph.file, graph.line, graph.source
    );
    for block in &graph.blocks {
        let lines = block
            .lines
            .map(|[first, last]| {
                if first == last {
                    format!("L{first}")
                } else {
                    format!("L{first}-{last}")
                }
            })
            .unwrap_or_else(|| "-".to_string());
        let cleanup = if block.cleanup { " cleanup" } else { "" };
        let label = if block.label.is_empty() {
            String::new()
        } else {
            format!(" {}", block.label)
        };
        println!("  b{} [{lines}] {}{label}{cleanup}", block.id, block.kind);
        for step in &block.steps {
            println!("      {step}");
        }
        for edge in &block.succ {
            let label = if edge.label.is_empty() {
                String::new()
            } else {
                format!(" ({})", edge.label)
            };
            println!("    -> b{}{label}", edge.to);
        }
    }
}

/// codegraph llvm recursion <file> [--guard NAME]... [--release]
fn cmd_recursion(file: &Path, guards: &[String], release: bool, json: bool) {
    match recursion(file, guards, release) {
        Ok(found) if json => print_pretty(&found),
        Ok(found) => println!("{found}"),
        Err(error) => {
            error_msg(&error.to_string());
            process::exit(1);
        }
    }
}
