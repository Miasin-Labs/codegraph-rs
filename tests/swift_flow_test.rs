//! `flow()` for Swift: graphs from `swiftc -emit-irgen`'s LLVM IR, on real files compiled with
//! their module. Each test skips when `swiftc` or a Swift demangler is missing.

use std::path::{Path, PathBuf};
use std::process::Command;

use codegraph::flow::{FlowError, FlowGraph, FlowOptions, Level, Selector as FlowSelector, flow};
use codegraph::llvm::swift::{Origin, swift_commands};
use codegraph::llvm::{LlvmError, Selector, swift_cfg};
use codegraph::mir::MirOptions;

const A_SWIFT: &str = r#"struct Point {
  var x: Int
  var y: Int
  func sum() -> Int { return x + y }
}
func helper(_ n: Int) -> String {
  guard n != 0 else { fatalError("zero") }
  do { try risky(n) } catch { return "err" }
  let doubled = [1, 2].map { $0 * n }
  return String(doubled.count)
}
func f(_ x: Int) -> Int { x }
func f(_ x: String) -> Int { 0 }
func work() async -> Int { await other() + 1 }
"#;

const B_SWIFT: &str = r#"enum Failure: Error { case bad }
func risky(_ v: Int) throws {
  if v > 100 { throw Failure.bad }
}
func other() async -> Int { 2 }
"#;

fn have_swift() -> bool {
    let runs = |program: &str, args: &[&str]| {
        Command::new(program)
            .args(args)
            .output()
            .is_ok_and(|output| output.status.success())
    };
    runs("swiftc", &["--version"])
        && (runs("swift-demangle", &["--help"]) || runs("swift", &["demangle", "--help"]))
}

/// Two loose Swift files that call into each other (one module, no package).
fn loose_project() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::write(root.join("a.swift"), A_SWIFT).unwrap();
    std::fs::write(root.join("b.swift"), B_SWIFT).unwrap();
    (dir, root)
}

fn raw(root: &Path, file: &str, target: Selector) -> Result<FlowGraph, LlvmError> {
    swift_cfg(root, &root.join(file), &target, None)
}

fn name(target: &str) -> Selector {
    Selector::Name(target.to_string())
}

fn options(refresh: bool) -> FlowOptions {
    FlowOptions {
        level: Level::default(),
        cleanup: false,
        refresh,
        mir: MirOptions::from_env(),
    }
}

fn steps(graph: &FlowGraph) -> Vec<&str> {
    graph
        .blocks
        .iter()
        .flat_map(|block| block.steps.iter().map(String::as_str))
        .collect()
}

#[test]
fn a_swift_function_reads_its_trys_traps_and_noreturn_calls() {
    if !have_swift() {
        eprintln!("skipped: no swiftc");
        return;
    }
    let (_dir, root) = loose_project();
    let helper = raw(&root, "a.swift", name("helper")).unwrap();
    assert_eq!(helper.function, "helper");
    let raise = helper
        .blocks
        .iter()
        .find(|block| block.kind == "raise" && block.label.contains("never returns"))
        .expect("fatalError ends its path");
    assert!(
        raise.label.starts_with("_assertionFailure"),
        "{}",
        raise.label
    );
    let try_block = helper
        .blocks
        .iter()
        .find(|block| block.steps.iter().any(|step| step == "call risky(..)"))
        .expect("the try");
    assert_eq!(try_block.kind, "call");
    let labels: Vec<&str> = try_block.succ.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(labels, ["", "exception"]);
    // The runtime's reference counting and the array literal's buffer are no source calls.
    assert!(
        steps(&helper)
            .iter()
            .all(|step| !step.contains("swift_") && !step.contains("Uninitialized")),
        "{:?}",
        steps(&helper)
    );

    let sum = raw(&root, "a.swift", name("Point.sum")).unwrap();
    assert_eq!(sum.function, "Point.sum");
    let check = sum
        .blocks
        .iter()
        .find(|block| block.kind == "assert")
        .expect("the overflow check");
    let labels: Vec<&str> = check.succ.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(labels, ["ok", "unwind"]);
    assert!(sum.blocks.iter().any(|block| block.cleanup));

    let risky = raw(&root, "b.swift", name("risky")).unwrap();
    assert!(
        risky
            .blocks
            .iter()
            .any(|block| block.kind == "raise" && block.label == "throw")
    );
}

#[test]
fn an_async_function_is_one_body_with_its_awaits() {
    if !have_swift() {
        eprintln!("skipped: no swiftc");
        return;
    }
    let (_dir, root) = loose_project();
    let work = raw(&root, "a.swift", name("work")).unwrap();
    assert_eq!(work.function, "work");
    assert!(
        steps(&work).contains(&"await other(..)"),
        "{:?}",
        steps(&work)
    );
    assert!(work.blocks.iter().any(|block| block.kind == "return"));
    assert!(
        !work
            .blocks
            .iter()
            .any(|block| block.kind == "unreachable" && !block.cleanup)
    );
}

#[test]
fn overloads_are_ambiguous_and_a_line_picks_the_innermost() {
    if !have_swift() {
        eprintln!("skipped: no swiftc");
        return;
    }
    let (_dir, root) = loose_project();
    match raw(&root, "a.swift", name("f")) {
        Err(LlvmError::Ambiguous(candidates)) => {
            assert_eq!(candidates, ["f(_:) (line 12)", "f(_:) (line 13)"]);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(raw(&root, "a.swift", Selector::Line(13)).unwrap().line, 13);
    // The closure on line 9 is its own function, and no namesake of `helper`.
    let closure = raw(&root, "a.swift", Selector::Line(9)).unwrap();
    assert_eq!(closure.function, "closure #1 in helper");
    match raw(&root, "a.swift", name("nothing")) {
        Err(LlvmError::NoFunction(_)) => {}
        other => panic!("{other:?}"),
    }
}

/// Without a compile (the Python binding, a seeded worktree) a Swift function answers from its
/// syntax graph, saying why; no toolchain is needed for it.
#[test]
fn a_caller_that_does_not_compile_gets_the_swift_syntax_graph() {
    let (_dir, root) = loose_project();
    let graph = flow(
        &root,
        "b.swift",
        &FlowSelector::Name("risky".into()),
        &options(false),
    )
    .unwrap();
    assert!(
        graph.source.starts_with("tree-sitter, syntax only:")
            && graph.source.contains("does not compile"),
        "{}",
        graph.source
    );
    assert!(
        graph
            .blocks
            .iter()
            .any(|block| block.kind == "raise" && block.label.starts_with("throw")),
        "{graph:?}"
    );
}

/// A file importing an Apple SDK module never compiles off Apple platforms: its graph is the
/// syntax graph, and the reason says so instead of asking for a build.
#[test]
fn an_apple_sdk_import_falls_back_to_the_syntax_graph() {
    if !have_swift() {
        eprintln!("skipped: no swiftc");
        return;
    }
    if cfg!(target_os = "macos") {
        eprintln!("skipped: an Apple SDK is present");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::write(
        root.join("Screen.swift"),
        "import SwiftUI\nstruct Screen {\n    func tap(_ n: Int) -> Int {\n        guard n > 0 else { return 0 }\n        return n\n    }\n}\n",
    )
    .unwrap();
    let graph = flow(
        &root,
        "Screen.swift",
        &FlowSelector::Name("Screen.tap".into()),
        &options(true),
    )
    .unwrap();
    assert_eq!(graph.function, "Screen.tap");
    assert!(graph.source.contains("Apple SDK"), "{}", graph.source);
    assert!(
        graph
            .blocks
            .iter()
            .any(|block| block.label == "guard n > 0"),
        "{graph:?}"
    );
}

#[test]
fn flow_answers_swift_only_when_it_may_compile() {
    if !have_swift() {
        eprintln!("skipped: no swiftc");
        return;
    }
    let (_dir, root) = loose_project();
    let graph = flow(
        &root,
        "a.swift",
        &FlowSelector::Name("helper".into()),
        &options(true),
    )
    .unwrap();
    assert_eq!(graph.source, "LLVM IR -Onone (swiftc -emit-irgen)");
    assert!(graph.blocks.iter().all(|block| !block.cleanup));
    match flow(
        &root,
        "a.swift",
        &FlowSelector::Name("f".into()),
        &options(true),
    ) {
        Err(FlowError::Ambiguous(candidates)) => assert_eq!(candidates.len(), 2),
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_unbuilt_package_compiles_its_target_directory() {
    if !have_swift() {
        eprintln!("skipped: no swiftc");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let target = root.join("Sources/Lib");
    std::fs::create_dir_all(target.join("Inner")).unwrap();
    std::fs::write(root.join("Package.swift"), "// swift-tools-version:5.9\n").unwrap();
    std::fs::write(
        target.join("Entry.swift"),
        "public func entry(_ n: Int) -> Int {\n  if n > 0 { return inner(n) }\n  return 0\n}\n",
    )
    .unwrap();
    std::fs::write(
        target.join("Inner/Inner.swift"),
        "package func inner(_ n: Int) -> Int { n * 2 }\n",
    )
    .unwrap();
    let commands = swift_commands(&target.join("Entry.swift"));
    assert_eq!(commands[0].origin, Origin::Package);
    let entry = raw(&root, "Sources/Lib/Entry.swift", name("entry")).unwrap();
    assert!(
        steps(&entry).contains(&"call inner(..)"),
        "{:?}",
        steps(&entry)
    );
}

#[test]
fn a_built_package_compiles_as_its_manifest_says() {
    if !have_swift() {
        eprintln!("skipped: no swiftc");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let target = root.join("Sources/Lib");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(root.join(".build")).unwrap();
    std::fs::write(root.join("Package.swift"), "// swift-tools-version:5.9\n").unwrap();
    // Only the manifest's `-DFEATURE` defines `gated`.
    std::fs::write(
        target.join("Gated.swift"),
        "#if FEATURE\nfunc gated(_ n: Int) -> Int {\n  if n > 1 { return 1 }\n  return 0\n}\n#endif\n",
    )
    .unwrap();
    let source = target.join("Gated.swift").display().to_string();
    let manifest = format!(
        "client:\n  name: basic\ncommands:\n  \"C.Lib-debug.module\":\n    tool: shell\n    inputs: [{source:?}]\n    outputs: []\n    args: [\"/usr/bin/swiftc\",\"-module-name\",\"Lib\",\"-parse-as-library\",\"-c\",{source:?},\"-DFEATURE\",\"-Onone\",\"-g\",\"-j8\",\"-index-store-path\",\"/nowhere/index\"]\n"
    );
    std::fs::write(root.join(".build/debug.yaml"), manifest).unwrap();
    let commands = swift_commands(&target.join("Gated.swift"));
    assert_eq!(commands[0].origin, Origin::Manifest);
    let gated = raw(&root, "Sources/Lib/Gated.swift", name("gated")).unwrap();
    assert_eq!(gated.function, "gated");
}
