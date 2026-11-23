//! `codegraph::llvm`: C/C++ control-flow graphs from clang's LLVM IR, on
//! real files compiled by clang. Each test skips when clang is missing.

use std::path::{Path, PathBuf};
use std::process::Command;

use codegraph::flow::{Block, FlowGraph, FlowOptions, Level, Selector as FlowSelector, flow};
use codegraph::llvm::{LlvmError, Selector, llvm_cfg};
use codegraph::mir::MirOptions;

const C_SOURCE: &str = r#"#include <stdlib.h>
int pick(int a, int b) {
  if (a > 0 && b > 0) {
    return 1;
  } else if (a < 0 || b < 0) {
    return -1;
  }
  return 0;
}
int classify(int x) {
  switch (x) {
  case 1: return 10;
  case 2: return 20;
  default: break;
  }
  return 0;
}
int sum(int n) {
  int s = 0;
  for (int i = 0; i < n; i++)
    s += i;
  return s;
}
void die(int code) {
  if (code)
    abort();
}
"#;

const CPP_SOURCE: &str = r#"struct Guard { ~Guard(); };
void may_throw();
int catcher() {
  try {
    may_throw();
  } catch (int e) {
    return e;
  }
  return 0;
}
void cleanup_only() {
  Guard g;
  may_throw();
}
int main() {
  auto f = [](int x) {
    return x + 1;
  };
  return f(1) + catcher();
}
"#;

fn have(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// A project with `flow.c`, `flow.cpp` and a `compile_commands.json` (the
/// C++ entry behind a compiler launcher, as Meson writes it).
fn project() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::write(root.join("flow.c"), C_SOURCE).unwrap();
    std::fs::write(root.join("flow.cpp"), CPP_SOURCE).unwrap();
    std::fs::create_dir(root.join("build")).unwrap();
    let database = serde_json::json!([
        {
            "directory": root.join("build"),
            "file": "../flow.c",
            "arguments": ["cc", "-O2", "-Wall", "-c", "../flow.c", "-o", "flow.o"],
        },
        {
            "directory": root.join("build"),
            "file": "../flow.cpp",
            "command": "ccache c++ -std=c++17 -O2 -fdiagnostics-color=always -c ../flow.cpp -o flow.o",
        },
    ]);
    std::fs::write(
        root.join("build/compile_commands.json"),
        serde_json::to_string_pretty(&database).unwrap(),
    )
    .unwrap();
    let (c, cpp) = (root.join("flow.c"), root.join("flow.cpp"));
    (dir, c, cpp)
}

/// The graph of `target` in `file`: a function's name, or `LINE` / `LINE:COL`.
fn graph(file: &Path, target: &str) -> FlowGraph {
    let selector = match target.split(':').next().unwrap_or(target).parse() {
        Ok(line) => Selector::Line(line),
        Err(_) => Selector::Name(target.to_string()),
    };
    llvm_cfg(file, &selector)
        .unwrap_or_else(|error| panic!("{target}: {error}"))
        .unwrap_or_else(|| panic!("{target}: no compile command"))
}

fn exit(graph: &FlowGraph) -> &Block {
    graph.blocks.last().unwrap()
}

fn edge_labels(graph: &FlowGraph) -> Vec<&str> {
    graph
        .blocks
        .iter()
        .flat_map(|block| block.succ.iter().map(|edge| edge.label.as_str()))
        .collect()
}

#[test]
fn every_short_circuit_operand_is_its_own_branch() {
    if !have("clang") {
        eprintln!("skipped: no clang");
        return;
    }
    let (_dir, c, _) = project();
    let pick = graph(&c, "pick");
    assert_eq!(pick.function, "pick");
    assert_eq!(pick.source, "LLVM IR -O0");
    assert!(!pick.negation_folded);
    assert_eq!(pick.entry, 0);
    assert_eq!(exit(&pick).kind, "exit");
    assert_eq!(exit(&pick).id, pick.blocks.len() as i64 - 1);
    let branches: Vec<&Block> = pick.blocks.iter().filter(|b| b.kind == "switch").collect();
    assert_eq!(branches.len(), 4, "a > 0, b > 0, a < 0, b < 0");
    for branch in &branches {
        let labels: Vec<&str> = branch.succ.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["true", "false"]);
    }
    let tests: Vec<[u32; 4]> = branches.iter().filter_map(|b| b.test).collect();
    assert_eq!(tests.len(), 4);
    assert!(
        tests
            .iter()
            .all(|t| (t[0] == 3 || t[0] == 5) && t[2] == t[0] && t[3] == 0)
    );
    // The leftmost operand of each `&&`/`||` starts at its own column.
    let mut on_line_3: Vec<u32> = tests.iter().filter(|t| t[0] == 3).map(|t| t[1]).collect();
    on_line_3.sort();
    assert_eq!(on_line_3, [7, 16]);
    let returns = pick.blocks.iter().filter(|b| b.kind == "return").count();
    assert!(returns >= 1);
}

#[test]
fn switches_loops_and_noreturn_calls() {
    if !have("clang") {
        eprintln!("skipped: no clang");
        return;
    }
    let (_dir, c, _) = project();
    let classify = graph(&c, "classify");
    let switch = classify
        .blocks
        .iter()
        .find(|b| b.succ.iter().any(|e| e.label == "default"))
        .expect("the switch");
    let labels: Vec<&str> = switch.succ.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(labels, ["case 1", "case 2", "default"]);
    assert_eq!(switch.kind, "switch");

    let sum = graph(&c, "sum");
    let back_edge = sum
        .blocks
        .iter()
        .any(|b| b.succ.iter().any(|e| e.to <= b.id && b.kind == "goto"));
    assert!(back_edge, "the loop's latch jumps back");

    let die = graph(&c, "die");
    let raise = die
        .blocks
        .iter()
        .find(|b| b.kind == "raise")
        .expect("abort ends its path");
    assert_eq!(raise.label, "abort never returns");
    assert_eq!(raise.succ, [Block::edge(exit(&die).id, "never returns")]);
    assert!(!raise.steps.iter().any(|s| s.contains("abort")));
}

#[test]
fn a_function_is_selected_by_a_line_inside_it() {
    if !have("clang") {
        eprintln!("skipped: no clang");
        return;
    }
    let (_dir, c, cpp) = project();
    assert_eq!(graph(&c, "6").function, "pick");
    assert_eq!(graph(&c, "20:5").function, "sum");
    // A lambda's line is the lambda, not the function around it.
    let lambda = graph(&cpp, "17");
    assert!(lambda.function.starts_with("main::"), "{}", lambda.function);
    assert_eq!(graph(&cpp, "19").function, "main");
    assert!(matches!(
        llvm_cfg(&c, &Selector::Line(99)),
        Err(LlvmError::NoFunction(_))
    ));
}

#[test]
fn exception_edges_into_a_catch_stay_and_destructor_pads_are_cleanup() {
    if !have("clang++") {
        eprintln!("skipped: no clang++");
        return;
    }
    // flow.cpp's command is `ccache c++ …`: the launcher is not the
    // compiler (and not an input file).
    let (_dir, _, cpp) = project();
    let catcher = graph(&cpp, "catcher");
    assert!(edge_labels(&catcher).contains(&"exception"));
    assert!(!edge_labels(&catcher).contains(&"unwind"));

    let cleanup = graph(&cpp, "cleanup_only");
    assert!(edge_labels(&cleanup).contains(&"unwind"));
    let rethrow = cleanup
        .blocks
        .iter()
        .find(|b| b.label == "rethrow")
        .expect("the landing pad rethrows");
    assert!(rethrow.cleanup);
    assert!(
        cleanup
            .blocks
            .iter()
            .any(|b| !b.cleanup && b.kind == "return")
    );
    assert!(
        cleanup
            .blocks
            .iter()
            .any(|b| b.steps.iter().any(|s| s == "call Guard::~Guard(..)"))
    );
}

#[test]
fn files_without_a_command_and_failures_say_why() {
    if !have("clang") {
        eprintln!("skipped: no clang");
        return;
    }
    let (dir, c, _) = project();
    let stray = dir.path().join("stray.c");
    std::fs::write(&stray, "int f(void) { return 0; }\n").unwrap();
    assert!(
        llvm_cfg(&stray, &Selector::Name("f".into()))
            .unwrap()
            .is_none()
    );
    match llvm_cfg(&c, &Selector::Name("nowhere".into())) {
        Err(LlvmError::NoFunction(why)) => {
            assert!(why.contains("no function \"nowhere\""), "{why}")
        }
        other => panic!("{other:?}"),
    }
    std::fs::write(&c, "int broken( {\n").unwrap();
    match llvm_cfg(&c, &Selector::Name("broken".into())) {
        Err(LlvmError::Compile(why)) => {
            assert!(
                why.starts_with("clang could not compile the file to LLVM IR: "),
                "{why}"
            );
            assert!(!why.contains('\n') && !why.contains('\u{1b}'), "{why}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn query_answers_the_llvm_graph_through_flow() {
    if !have("clang") {
        eprintln!("skipped: no clang");
        return;
    }
    let (dir, c, _) = project();
    let root = c.parent().unwrap();
    let file = c.file_name().unwrap().to_string_lossy().into_owned();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_codegraph"))
            .args(args)
            .current_dir(root)
            .env("CODEGRAPH_HOME", dir.path().join("home"))
            .env("CODEGRAPH_NO_BACKGROUND_SYNC", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    run(&["init", "."]);
    let sql = format!("SELECT flow('{file}', 'classify') AS graph");
    let rows: serde_json::Value = serde_json::from_slice(&run(&["query", &sql, "--json"])).unwrap();
    let graph = rows["rows"][0][0].as_str().expect("a graph");
    let shown: FlowGraph = serde_json::from_str(graph).unwrap();
    assert_eq!(shown.function, "classify");
}

#[test]
fn a_negated_condition_keeps_its_true_edge_on_the_body() {
    if !have("clang") {
        eprintln!("skipped: no clang");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::write(
        root.join("n.c"),
        "int f(int x, int *p) {\n  if (!x)\n    return 1;\n  if (p && !*p)\n    return 2;\n  return 0;\n}\n",
    )
    .unwrap();
    let database = serde_json::json!([{
        "directory": root,
        "file": "n.c",
        "arguments": ["cc", "-c", "n.c", "-o", "n.o"],
    }]);
    std::fs::write(root.join("compile_commands.json"), database.to_string()).unwrap();
    let options = FlowOptions {
        level: Level::default(),
        cleanup: false,
        refresh: true,
        mir: MirOptions::from_env(),
    };
    let graph = flow(&root, "n.c", &FlowSelector::Name("f".into()), &options).unwrap();
    // Where each branch's `true` edge goes, by the label of the block it reaches.
    let label_of = |id: i64| {
        graph
            .blocks
            .iter()
            .find(|block| block.id == id)
            .map_or("", |block| block.label.as_str())
    };
    let true_target = |test: &str| {
        let branch = graph
            .blocks
            .iter()
            .find(|block| block.label.ends_with(test))
            .unwrap_or_else(|| panic!("no branch {test}: {graph:?}"));
        let edge = branch
            .succ
            .iter()
            .find(|edge| edge.label == "true")
            .unwrap();
        label_of(edge.to).to_string()
    };
    assert_eq!(true_target("if (!x)"), "return 1");
    assert_eq!(true_target("[tests !*p]"), "return 2");
}
