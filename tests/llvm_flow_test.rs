//! `codegraph::llvm`: C/C++ control-flow graphs from clang's LLVM IR and a
//! Rust crate's recursion, on real files compiled by real tools. Each test
//! skips when its tool (clang, cargo with the toolchain) is missing.

use std::path::{Path, PathBuf};
use std::process::Command;

use codegraph::flow::{Block, FlowGraph};
use codegraph::llvm::recursion::recursion;
use codegraph::llvm::{LlvmError, Selector, llvm_cfg};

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

fn graph(file: &Path, target: &str) -> FlowGraph {
    llvm_cfg(file, &Selector::parse(target))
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
    assert!(llvm_cfg(&stray, &Selector::parse("f")).unwrap().is_none());
    match llvm_cfg(&c, &Selector::parse("nowhere")) {
        Err(LlvmError::NoFunction(why)) => {
            assert!(why.contains("no function \"nowhere\""), "{why}")
        }
        other => panic!("{other:?}"),
    }
    std::fs::write(&c, "int broken( {\n").unwrap();
    match llvm_cfg(&c, &Selector::parse("broken")) {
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
fn cli_prints_the_raw_graph_as_json() {
    if !have("clang") {
        eprintln!("skipped: no clang");
        return;
    }
    let (dir, c, _) = project();
    let output = Command::new(env!("CARGO_BIN_EXE_codegraph"))
        .args(["llvm", "show", "classify", "--json", "--file"])
        .arg(&c)
        .env("CODEGRAPH_HOME", dir.path().join("home"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let shown: FlowGraph = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(shown.function, "classify");
    assert_eq!(shown.file, c.display().to_string());
}

const TOOLCHAIN: &str = "rustc-master";

const CRATE_SOURCE: &str = r#"pub fn check_stack() {
    std::hint::black_box(());
}

pub fn walk(n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    check_stack();
    walk(n - 1) + 1
}

pub fn even(n: u32) -> bool {
    if n == 0 { true } else { odd(n - 1) }
}

pub fn odd(n: u32) -> bool {
    if n == 0 { false } else { even(n - 1) }
}

pub fn apply(f: fn(u32) -> u32, n: u32) -> u32 {
    if n == 0 { 0 } else { f(n - 1) }
}

pub fn step(n: u32) -> u32 {
    apply(step, n)
}
"#;

#[test]
fn recursion_reports_unguarded_cycles_with_witness_calls() {
    let toolchain_works = Command::new("cargo")
        .arg(format!("+{TOOLCHAIN}"))
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if !toolchain_works || !have("llvm-cxxfilt") {
        eprintln!("skipped: no cargo +{TOOLCHAIN} or llvm-cxxfilt");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"rec-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .unwrap();
    let lib = root.join("src/lib.rs");
    std::fs::write(&lib, CRATE_SOURCE).unwrap();

    let open = recursion(&lib, &[], false).unwrap();
    assert_eq!(open.crate_name, "rec_fixture");
    assert_eq!(open.profile, "debug");
    let sets: Vec<Vec<&str>> = open
        .cycles
        .iter()
        .map(|c| c.functions.iter().map(String::as_str).collect())
        .collect();
    assert!(sets.contains(&vec!["rec_fixture::walk"]), "{open}");
    assert!(
        sets.contains(&vec!["rec_fixture::even", "rec_fixture::odd"]),
        "{open}"
    );
    assert!(
        sets.contains(&vec!["rec_fixture::apply", "rec_fixture::step"]),
        "{open}"
    );
    assert!(open.indirect_calls >= 1);
    let indirect = open
        .cycles
        .iter()
        .flat_map(|c| &c.calls)
        .find(|call| call.caller == "rec_fixture::apply")
        .expect("apply calls step through its pointer");
    assert!(
        indirect.location.ends_with(":22 (indirect)"),
        "{}",
        indirect.location
    );
    let text = open.to_string();
    assert!(
        text.starts_with("rec_fixture (debug): 3 unguarded recursive cycle(s), guards none;"),
        "{text}"
    );
    assert!(
        text.contains("  rec_fixture::walk  →  rec_fixture::walk    "),
        "{text}"
    );

    let guarded = recursion(&lib, &["check_stack".to_string()], false).unwrap();
    assert!(
        guarded
            .cycles
            .iter()
            .all(|c| c.functions != ["rec_fixture::walk"]),
        "{guarded}"
    );
    assert_eq!(guarded.cycles.len(), 2, "{guarded}");
}
