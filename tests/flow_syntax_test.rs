//! The syntax graph (`codegraph::flow::syntax_flow`) on small Rust, C and C++ fixtures, and an
//! ignored old-vs-new differential against codeflow's Python walkers.

use std::path::Path;

use codegraph::flow::{FlowError, FlowGraph, Selector, syntax_flow};
use serde_json::Value;

// --- the differential --------------------------------------------------------------------------

/// The first place two JSON values differ, as a path, or `None` when equal.
fn first_difference(path: &str, ours: &Value, theirs: &Value) -> Option<String> {
    match (ours, theirs) {
        (Value::Object(a), Value::Object(b)) => {
            let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
            keys.sort();
            keys.dedup();
            keys.into_iter()
                .find_map(|key| match (a.get(key), b.get(key)) {
                    (Some(x), Some(y)) => first_difference(&format!("{path}.{key}"), x, y),
                    _ => Some(format!("{path}.{key}: present on one side only")),
                })
        }
        (Value::Array(a), Value::Array(b)) => a
            .iter()
            .zip(b)
            .enumerate()
            .find_map(|(n, (x, y))| first_difference(&format!("{path}[{n}]"), x, y))
            .or_else(|| {
                (a.len() != b.len()).then(|| format!("{path}: {} entries vs {}", a.len(), b.len()))
            }),
        _ => (ours != theirs).then(|| format!("{path}: ours {ours} vs python {theirs}")),
    }
}

/// One case: the Python script's answer and ours, compared.
fn differ(scripts: &Path, file: &str, selector: &str) -> Option<String> {
    let path = Path::new(file);
    let script = if path.extension().is_some_and(|e| e == "rs") {
        "rcfg.py"
    } else {
        "ccfg.py"
    };
    let output = std::process::Command::new("uv")
        .args(["run", "--quiet", "--script"])
        .arg(scripts.join(script))
        .args([file, selector])
        .output()
        .expect("uv runs");
    let root = path.parent().expect("an absolute file path");
    let name = path.file_name().unwrap().to_str().unwrap();
    let ours = syntax_flow(root, name, &Selector::parse(selector), "differential");
    match (output.status.success(), ours) {
        (true, Ok(graph)) => {
            let theirs: Value = serde_json::from_slice(&output.stdout).expect("python JSON");
            let mut ours = serde_json::to_value(&graph).unwrap();
            let object = ours.as_object_mut().unwrap();
            // The two fields the Python never printed.
            assert_eq!(
                object.remove("source"),
                Some(Value::from("tree-sitter, syntax only: differential"))
            );
            assert_eq!(object.remove("negation_folded"), Some(Value::from(true)));
            first_difference("", &ours, &theirs)
        }
        (false, Err(_)) => None,
        (true, Err(error)) => Some(format!("ours fails: {error}")),
        (false, Ok(_)) => Some(format!(
            "python fails: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

/// `FLOW_SYNTAX_CASES=<file of "path<TAB>NAME|LINE" lines> CODEFLOW_SCRIPTS=<dir of rcfg.py and
/// ccfg.py> cargo test --test flow_syntax_test -- --ignored --nocapture`: every case's whole
/// graph JSON from both, with each difference printed.
#[test]
#[ignore = "needs codeflow's Python scripts, uv and the corpora the cases name"]
fn syntax_graph_matches_codeflow_python() {
    let cases = std::env::var("FLOW_SYNTAX_CASES").expect("FLOW_SYNTAX_CASES");
    let scripts = std::env::var("CODEFLOW_SCRIPTS").expect("CODEFLOW_SCRIPTS");
    let cases: Vec<(String, String)> = std::fs::read_to_string(cases)
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(file, selector)| (file.to_string(), selector.to_string()))
        .collect();
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    let chunk = cases.len().div_ceil(workers).max(1);
    let results: Vec<(usize, Option<String>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = cases
            .chunks(chunk)
            .enumerate()
            .map(|(n, part)| {
                let scripts = Path::new(&scripts);
                scope.spawn(move || {
                    part.iter()
                        .enumerate()
                        .map(|(k, (file, selector))| {
                            (n * chunk + k, differ(scripts, file, selector))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect()
    });
    let mut different = 0;
    for (n, difference) in &results {
        if let Some(difference) = difference {
            different += 1;
            let (file, selector) = &cases[*n];
            println!("DIFF {file}\t{selector}\t{difference}");
        }
    }
    println!(
        "{} cases: {} identical, {different} different",
        results.len(),
        results.len() - different
    );
    assert_eq!(different, 0);
}

// --- fixtures ----------------------------------------------------------------------------------

/// The graph of `selector` in a file `name` holding `code`.
fn walk(name: &str, code: &str, selector: &str) -> Result<FlowGraph, FlowError> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(name), code).unwrap();
    syntax_flow(dir.path(), name, &Selector::parse(selector), "a test")
}

/// The block labelled `label`.
fn block<'g>(graph: &'g FlowGraph, label: &str) -> &'g codegraph::flow::Block {
    graph
        .blocks
        .iter()
        .find(|b| b.label == label)
        .unwrap_or_else(|| panic!("no block `{label}` in {:#?}", graph.blocks))
}

/// Where the edge labelled `edge` out of the block labelled `from` goes.
fn follow<'g>(graph: &'g FlowGraph, from: &str, edge: &str) -> &'g codegraph::flow::Block {
    let to = block(graph, from)
        .succ
        .iter()
        .find(|e| e.label == edge)
        .unwrap_or_else(|| panic!("no edge `{edge}` out of `{from}`"))
        .to;
    graph.blocks.iter().find(|b| b.id == to).unwrap()
}

/// The labels of the edges out of the block labelled `from`.
fn edges(graph: &FlowGraph, from: &str) -> Vec<String> {
    block(graph, from)
        .succ
        .iter()
        .map(|e| e.label.clone())
        .collect()
}

const RUST: &str = r#"mod m {
    struct Runner;
    impl Runner {
        fn run(&self, items: &[u32]) -> Result<u32, String> {
            let mut total = 0;
            for x in items {
                if *x == 0 {
                    continue;
                }
                total += parse(x)?;
            }
            Ok(total)
        }
    }
}

fn pick(v: Option<u32>) -> u32 {
    let Some(x) = v else {
        return 0;
    };
    match x {
        0 => panic!("zero"),
        1 | 2 => 1,
        _ => x,
    }
}

fn outer() {
    'outer: loop {
        while cond() {
            break 'outer;
        }
    }
    done();
}

fn closures(v: Vec<u32>) -> u32 {
    let f = |x: &str| -> Result<u32, ()> { Ok(x.parse()?) };
    if v.is_empty() {
        return 0;
        cleanup();
    }
    v.len() as u32
}

struct A;
struct B;
impl A {
    fn new() -> A {
        A
    }
}
impl B {
    fn new() -> B {
        B
    }
}
"#;

#[test]
fn rust_for_continue_and_try() {
    let graph = walk("lib.rs", RUST, "Runner::run").unwrap();
    assert_eq!(graph.function, "m::run");
    assert_eq!(graph.line, 4);
    assert_eq!(graph.source, "tree-sitter, syntax only: a test");
    assert_eq!(graph.file, graph.file.trim_end_matches('/'));
    let exit = &graph.blocks[0];
    assert_eq!((exit.id, exit.kind.as_str()), (0, "exit"));
    assert_eq!(edges(&graph, "for x in items"), ["loop", "done"]);
    assert_eq!(block(&graph, "for x in items").kind, "switch");
    let header = block(&graph, "for x in items").id;
    assert_eq!(follow(&graph, "continue", "continue").id, header);
    assert_eq!(follow(&graph, "if *x == 0", "true").label, "continue");
    let tried = graph
        .blocks
        .iter()
        .find(|b| b.succ.iter().any(|e| e.label == "? returns the error"))
        .expect("a `?` edge");
    assert_eq!(tried.lines, Some([10, 10]));
    let tail = block(&graph, "return Ok(total)");
    assert_eq!(tail.kind, "return");
    assert_eq!(tail.succ, [codegraph::flow::Block::edge(0, "fall off")]);
}

#[test]
fn rust_let_else_match_and_panics() {
    let graph = walk("lib.rs", RUST, "pick").unwrap();
    assert_eq!(edges(&graph, "let Some(x) else"), ["matches", "else"]);
    assert_eq!(follow(&graph, "let Some(x) else", "else").label, "return 0");
    assert_eq!(edges(&graph, "match x"), ["case 0", "case 1 | 2", "case _"]);
    let panics = follow(&graph, "match x", "case 0");
    assert_eq!(
        (panics.kind.as_str(), panics.label.as_str()),
        ("raise", "panic!")
    );
    assert_eq!(panics.succ, [codegraph::flow::Block::edge(0, "panics")]);
}

#[test]
fn rust_labelled_break_leaves_the_outer_loop() {
    let graph = walk("lib.rs", RUST, "outer").unwrap();
    // `loop {}` has no `done` edge: only the `break 'outer` leaves it.
    assert_eq!(edges(&graph, "loop"), ["loop"]);
    assert_eq!(edges(&graph, "while cond()"), ["loop", "done"]);
    let after = follow(&graph, "break 'outer", "break");
    assert_eq!(after.lines, Some([34, 34]));
    assert_eq!(after.succ, [codegraph::flow::Block::edge(0, "fall off")]);
}

#[test]
fn rust_closures_are_not_walked_and_dead_code_is_unreachable() {
    let graph = walk("lib.rs", RUST, "closures").unwrap();
    assert!(
        graph
            .blocks
            .iter()
            .all(|b| b.succ.iter().all(|e| !e.label.starts_with('?')))
    );
    assert_eq!(block(&graph, "unreachable").lines, Some([41, 41]));
    assert_eq!(block(&graph, "return v.len() as u32").kind, "return");
}

#[test]
fn rust_selectors() {
    let by_line = walk("lib.rs", RUST, "21").unwrap();
    assert_eq!(by_line.function, "pick");
    assert_eq!(walk("lib.rs", RUST, "A::new").unwrap().line, 49);
    assert_eq!(
        walk("lib.rs", RUST, "new").unwrap_err(),
        FlowError::Ambiguous(vec!["A::new (line 49)".into(), "B::new (line 54)".into()])
    );
    assert_eq!(
        walk("lib.rs", RUST, "missing").unwrap_err(),
        FlowError::NotFound("no function missing in lib.rs".into())
    );
    assert_eq!(
        walk("lib.rs", RUST, "16").unwrap_err(),
        FlowError::NotFound("no function around lib.rs:16".into())
    );
}

const C: &str = r#"int classify(int c) {
    switch (c) {
    case 0:
        c++;
    case 1:
        return 1;
    default:
        break;
    }
    for (int i = 0; i < c; i++) {
        if (i == 3)
            continue;
        if (i == 5)
            goto out;
    }
    do {
        c--;
    } while (c > 0);
out:
    return c;
}

void quiet(void) {
    work();
}
"#;

#[test]
fn c_switch_loops_and_goto() {
    let graph = walk("x.c", C, "classify").unwrap();
    assert_eq!(graph.function, "classify");
    assert_eq!(edges(&graph, "switch (c)"), ["case 0", "case 1", "default"]);
    let zero = follow(&graph, "switch (c)", "case 0");
    assert_eq!(zero.succ[0].label, "fall through");
    assert_eq!(follow(&graph, "switch (c)", "case 1").label, "return 1");
    assert_eq!(edges(&graph, "for i < c"), ["loop", "done"]);
    assert_eq!(block(&graph, "for i < c").lines, Some([10, 10]));
    let header = block(&graph, "for i < c").id;
    assert_eq!(follow(&graph, "continue", "continue").id, header);
    // The label's block starts at the label and holds what follows it.
    let label = follow(&graph, "goto out", "goto");
    assert_eq!(
        (label.label.as_str(), label.lines),
        ("return c", Some([19, 20]))
    );
    assert_eq!(edges(&graph, "do … while (c > 0)"), ["loop", "done"]);
    assert_eq!(
        block(&graph, "return c").succ,
        [codegraph::flow::Block::edge(0, "return")]
    );
}

#[test]
fn c_falls_off_the_end_and_selects_by_line() {
    let graph = walk("x.h", C, "24").unwrap();
    assert_eq!(graph.function, "quiet");
    let end = block(&graph, "return (falls off the end)");
    assert_eq!(end.lines, Some([24, 24]));
    assert_eq!(
        walk("x.c", C, "nothing").unwrap_err(),
        FlowError::NotFound("no function nothing in x.c".into())
    );
}

const CPP: &str = r#"namespace ns {
int Parser::parse(const std::vector<int>& items) {
    try {
        for (auto item : items) {
            if (item < 0)
                throw std::invalid_argument("negative");
        }
    } catch (const std::exception& e) {
        failed = true;
    }
    return failed ? -1 : 0;
}
}
"#;

#[test]
fn cpp_try_catch_throw_and_range_for() {
    let graph = walk("p.cpp", CPP, "Parser::parse").unwrap();
    assert_eq!(graph.function, "Parser::parse");
    assert_eq!(edges(&graph, "try"), ["", "exception"]);
    assert_eq!(
        follow(&graph, "try", "exception").label,
        "catch (const std::exception& e)"
    );
    assert_eq!(edges(&graph, "for items"), ["loop", "done"]);
    let thrown = follow(&graph, "if (item < 0)", "true");
    assert_eq!(
        (thrown.kind.as_str(), thrown.label.as_str()),
        ("raise", "throw std::invalid_argument(\"negative\")")
    );
    assert_eq!(thrown.succ, [codegraph::flow::Block::edge(0, "throw")]);
    assert_eq!(graph.line, walk("p.cpp", CPP, "6").unwrap().line);
}

#[test]
fn other_languages_have_no_syntax_graph() {
    assert!(matches!(
        walk("x.py", "def f(): pass\n", "f"),
        Err(FlowError::NoBackend(_))
    ));
}
