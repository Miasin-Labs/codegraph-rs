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
        walk("x.go", "package x\nfunc f() {}\n", "f"),
        Err(FlowError::NoBackend(_))
    ));
}

// --- Python and JavaScript/TypeScript --------------------------------------------------------

/// The block with id `id`.
fn by_id(graph: &FlowGraph, id: i64) -> &codegraph::flow::Block {
    graph.blocks.iter().find(|b| b.id == id).unwrap()
}

/// The block covering exactly `lines`.
fn at_lines(graph: &FlowGraph, lines: [u32; 2]) -> &codegraph::flow::Block {
    graph
        .blocks
        .iter()
        .find(|b| b.lines == Some(lines))
        .unwrap_or_else(|| panic!("no block on {lines:?} in {:#?}", graph.blocks))
}

/// Where the edge `edge` out of `from` goes.
fn out<'g>(
    graph: &'g FlowGraph,
    from: &codegraph::flow::Block,
    edge: &str,
) -> &'g codegraph::flow::Block {
    let to = from
        .succ
        .iter()
        .find(|e| e.label == edge)
        .unwrap_or_else(|| panic!("no edge `{edge}` out of {from:#?}"))
        .to;
    by_id(graph, to)
}

/// The lines of the blocks with an edge `edge` into `to`, in block order.
fn sources(graph: &FlowGraph, to: i64, edge: &str) -> Vec<Option<[u32; 2]>> {
    graph
        .blocks
        .iter()
        .filter(|b| b.succ.iter().any(|e| e.to == to && e.label == edge))
        .map(|b| b.lines)
        .collect()
}

/// A `finally` copy's way on: its body, then the edge `edge` out of the body.
fn after_finally<'g>(graph: &'g FlowGraph, copy: &str, edge: &str) -> &'g codegraph::flow::Block {
    let body = follow(graph, copy, "");
    out(graph, body, edge)
}

const PY_TRY: &str = r#"def reassigned():
    x = 0
    try:
        x = first()
        x = second(x)
        done = True
    except ValueError as e:
        log(x)
    except:
        raise
    return x
"#;

#[test]
fn python_every_raising_statement_in_a_try_reaches_the_handler() {
    let graph = walk("t.py", PY_TRY, "reassigned").unwrap();
    assert_eq!(graph.function, "reassigned");
    assert_eq!(edges(&graph, "except"), ["ValueError", "any"]);
    let dispatch = block(&graph, "except").id;
    // Each assignment that may raise is its own block with its own edge, so the handler sees
    // both definitions of `x`; `done = True` cannot raise and `x = 0` is outside the try.
    assert_eq!(
        sources(&graph, dispatch, "exception"),
        [Some([4, 4]), Some([5, 5])]
    );
    let first = at_lines(&graph, [4, 4]);
    assert_eq!(out(&graph, first, "").lines, Some([5, 5]));
    assert_eq!(
        follow(&graph, "except", "ValueError").label,
        "except ValueError as e"
    );
    let reraised = block(&graph, "raise");
    assert_eq!(reraised.kind, "raise");
    assert_eq!(reraised.succ, [codegraph::flow::Block::edge(0, "raise")]);
}

const PY_FINALLY: &str = r#"def jumps(items):
    for i in items:
        try:
            if i == 1:
                break
            if i == 2:
                continue
            if i == 3:
                return i
        finally:
            close(i)
    else:
        nothing()
    return None
"#;

#[test]
fn python_break_continue_and_return_run_finally_first() {
    let graph = walk("f.py", PY_FINALLY, "jumps").unwrap();
    let header = block(&graph, "for i in items").id;
    assert_eq!(follow(&graph, "break", "break").label, "finally (break)");
    // `break` leaves through the finally and skips the loop's `else`.
    assert_eq!(
        after_finally(&graph, "finally (break)", "break").label,
        "return None"
    );
    assert_eq!(
        follow(&graph, "continue", "continue").label,
        "finally (continue)"
    );
    assert_eq!(
        after_finally(&graph, "finally (continue)", "continue").id,
        header
    );
    assert_eq!(
        follow(&graph, "return i", "return").label,
        "finally (return)"
    );
    assert_eq!(after_finally(&graph, "finally (return)", "return").id, 0);
    // The normal way out runs its own copy, then loops.
    assert_eq!(after_finally(&graph, "finally", "next").id, header);
    assert_eq!(by_id(&graph, header).succ.len(), 2);
    let otherwise = follow(&graph, "for i in items", "done");
    assert_eq!(otherwise.lines, Some([13, 13]));
    assert_eq!(out(&graph, otherwise, "").label, "return None");
}

const PY_FLOW: &str = r#"import sys

async def fetch(urls):
    async with session() as s:
        async for u in urls:
            r = await s.get(u)
            if r is None:
                return None
    return r

def gen(items):
    for i in items:
        yield i
        if i < 0:
            return
    sys.exit(1)

def pick(cmd):
    match cmd:
        case "go" | "run":
            go()
        case Point(x=0) if ready:
            stop()
    while cmd:
        cmd = step(cmd)
    else:
        finish()
    assert cmd, "empty"

def chain(x):
    if x == 1:
        return "a"
    elif x == 2:
        return "b"
    else:
        x = 3
    while True:
        pass
"#;

#[test]
fn python_with_runs_its_exit_on_every_way_out() {
    let graph = walk("w.py", PY_FLOW, "fetch").unwrap();
    assert_eq!(
        follow(&graph, "async with session() as s", "").label,
        "async for u in urls"
    );
    assert_eq!(
        edges(&graph, "async for u in urls"),
        ["loop", "done", "exception"]
    );
    let raised = follow(&graph, "async for u in urls", "exception");
    assert_eq!(raised.label, "__exit__ session() as s (exception)");
    assert_eq!(raised.succ, [codegraph::flow::Block::edge(0, "raise")]);
    assert_eq!(
        sources(&graph, raised.id, "exception"),
        [Some([5, 5]), Some([6, 6])]
    );
    let returned = follow(&graph, "return None", "return");
    assert_eq!(returned.label, "__exit__ session() as s (return)");
    assert_eq!(returned.succ, [codegraph::flow::Block::edge(0, "return")]);
    let normal = follow(&graph, "async for u in urls", "done");
    assert_eq!(normal.label, "__exit__ session() as s");
    assert_eq!(out(&graph, normal, "").label, "return r");
}

#[test]
fn python_generators_raise_and_calls_that_never_return() {
    let graph = walk("w.py", PY_FLOW, "gen").unwrap();
    // `yield` suspends; the path goes on.
    let yielded = at_lines(&graph, [13, 13]);
    assert_eq!(out(&graph, yielded, "").label, "if i < 0");
    let returned = follow(&graph, "if i < 0", "true");
    assert_eq!(
        (returned.kind.as_str(), returned.label.as_str()),
        ("return", "return")
    );
    assert_eq!(returned.succ, [codegraph::flow::Block::edge(0, "return")]);
    let exit = follow(&graph, "for i in items", "done");
    assert_eq!(
        (exit.kind.as_str(), exit.label.as_str()),
        ("raise", "sys.exit never returns")
    );
    assert_eq!(
        exit.succ,
        [codegraph::flow::Block::edge(0, "never returns")]
    );
}

#[test]
fn python_match_while_else_and_assert() {
    let graph = walk("w.py", PY_FLOW, "pick").unwrap();
    assert_eq!(
        edges(&graph, "match cmd"),
        [
            "case \"go\" | \"run\"",
            "case Point(x=0) if ready",
            "no case"
        ]
    );
    assert_eq!(follow(&graph, "match cmd", "no case").label, "while cmd");
    assert_eq!(edges(&graph, "while cmd"), ["loop", "done"]);
    let otherwise = follow(&graph, "while cmd", "done");
    assert_eq!(otherwise.lines, Some([27, 27]));
    let check = out(&graph, otherwise, "");
    assert_eq!(check.kind, "assert");
    assert_eq!(check.label, "assert cmd, \"empty\"");
    assert_eq!(
        check
            .succ
            .iter()
            .map(|e| e.label.as_str())
            .collect::<Vec<_>>(),
        ["ok", "fails"]
    );
    assert_eq!(out(&graph, check, "fails").id, 0);
}

#[test]
fn python_elif_chain_and_an_endless_loop() {
    let graph = walk("w.py", PY_FLOW, "chain").unwrap();
    assert_eq!(follow(&graph, "if x == 1", "false").label, "elif x == 2");
    assert_eq!(follow(&graph, "elif x == 2", "true").label, "return \"b\"");
    assert_eq!(follow(&graph, "elif x == 2", "false").lines, Some([36, 36]));
    // `while True` has no way out: nothing falls off the end.
    assert_eq!(edges(&graph, "while True"), ["loop"]);
    assert!(
        graph
            .blocks
            .iter()
            .all(|b| b.succ.iter().all(|e| e.label != "fall off"))
    );
}

const PY_NAMES: &str = r#"class A:
    def m(self):
        return 1
class B:
    def m(self):
        def helper():
            return 2
        return helper()
def helper():
    return 3
square = lambda v: v * v
"#;

#[test]
fn python_names_lines_and_ambiguity() {
    assert_eq!(
        walk("n.py", PY_NAMES, "m").unwrap_err(),
        FlowError::Ambiguous(vec!["A.m (line 2)".into(), "B.m (line 5)".into()])
    );
    assert_eq!(walk("n.py", PY_NAMES, "A.m").unwrap().line, 2);
    assert_eq!(walk("n.py", PY_NAMES, "A::m").unwrap().line, 2);
    assert_eq!(walk("n.py", PY_NAMES, "B.m").unwrap().function, "B.m");
    assert_eq!(
        walk("n.py", PY_NAMES, "helper").unwrap_err(),
        FlowError::Ambiguous(vec!["B.m.helper (line 6)".into(), "helper (line 9)".into()])
    );
    // A line in the nested function picks it, not the first `helper` by name.
    let nested = walk("n.py", PY_NAMES, "7").unwrap();
    assert_eq!((nested.function.as_str(), nested.line), ("B.m.helper", 6));
    assert_eq!(walk("n.py", PY_NAMES, "B.m.helper").unwrap().line, 6);
    let lambda = walk("n.py", PY_NAMES, "square").unwrap();
    assert_eq!(lambda.blocks.len(), 2);
    assert_eq!(block(&lambda, "return v * v").kind, "return");
    assert_eq!(walk("n.py", PY_NAMES, "11:12").unwrap().function, "square");
}

const JS_FLOW: &str = r#"function control(items) {
  let x = 0;
  outer: for (const i of items) {
    for (let j = 0; j < i; j++) {
      switch (j) {
        case 0:
          continue;
        case 1:
          x++;
        case 2:
          break;
        default:
          continue outer;
      }
      if (x > 9) break outer;
    }
  }
  block: {
    if (x) break block;
    x = 2;
  }
  do {
    x--;
  } while (x > 0);
  return x;
}
"#;

#[test]
fn js_continue_in_a_switch_targets_the_loop_and_break_leaves_the_switch() {
    let graph = walk("c.js", JS_FLOW, "control").unwrap();
    assert_eq!(
        edges(&graph, "switch j"),
        ["case 0", "case 1", "case 2", "default"]
    );
    // `continue` in the switch goes to the inner loop's update, then its test.
    let update = follow(&graph, "continue", "continue");
    assert_eq!(update.lines, Some([4, 4]));
    assert_eq!(out(&graph, update, "").label, "for j < i");
    assert_eq!(follow(&graph, "break", "break").label, "if x > 9");
    let one = follow(&graph, "switch j", "case 1");
    assert_eq!(out(&graph, one, "fall through").label, "break");
}

#[test]
fn js_labels_name_loops_and_blocks() {
    let graph = walk("c.js", JS_FLOW, "control").unwrap();
    assert_eq!(
        follow(&graph, "continue outer", "continue").label,
        "for i of items"
    );
    assert_eq!(follow(&graph, "break outer", "break").label, "if x");
    // `break block` leaves the labelled block, skipping `x = 2`.
    let after = follow(&graph, "break block", "break");
    assert_eq!(after.lines, Some([23, 23]));
    assert_eq!(out(&graph, at_lines(&graph, [20, 20]), "").id, after.id);
}

#[test]
fn js_do_while_runs_the_body_before_the_test() {
    let graph = walk("c.js", JS_FLOW, "control").unwrap();
    let test = block(&graph, "do … while x > 0");
    assert_eq!(edges(&graph, "do … while x > 0"), ["loop", "done"]);
    let body = out(&graph, test, "loop");
    assert_eq!(body.lines, Some([23, 23]));
    assert_eq!(body.succ, [codegraph::flow::Block::edge(test.id, "")]);
    // Only the body reaches the test.
    assert_eq!(sources(&graph, test.id, ""), [Some([23, 23])]);
    assert!(sources(&graph, body.id, "break").contains(&Some([19, 19])));
    assert_eq!(out(&graph, test, "done").label, "return x");
}

const JS_TRY: &str = r#"async function load(ids) {
  let v = 0;
  for (const id of ids) {
    try {
      v = await fetch(id);
      v = parse(v);
      if (!v) continue;
      if (v < 0) return v;
      if (v > 9) break;
    } catch {
      log(v);
    } finally {
      done(id);
    }
  }
  if (!ids) throw new Error("none");
  process.exit(0);
}
const square = (v) => v * v;
"#;

#[test]
fn js_try_catch_finally_and_throw() {
    let graph = walk("t.js", JS_TRY, "load").unwrap();
    let caught = block(&graph, "catch").id;
    assert_eq!(
        sources(&graph, caught, "exception"),
        [Some([5, 5]), Some([6, 6])]
    );
    let header = block(&graph, "for id of ids").id;
    assert_eq!(edges(&graph, "for id of ids"), ["loop", "done"]);
    assert_eq!(
        after_finally(&graph, "finally (continue)", "continue").id,
        header
    );
    assert_eq!(
        follow(&graph, "continue", "continue").label,
        "finally (continue)"
    );
    assert_eq!(
        follow(&graph, "return v", "return").label,
        "finally (return)"
    );
    assert_eq!(after_finally(&graph, "finally (return)", "return").id, 0);
    assert_eq!(follow(&graph, "break", "break").label, "finally (break)");
    assert_eq!(
        after_finally(&graph, "finally (break)", "break").label,
        "if !ids"
    );
    // An exception in the catch block runs the finally, then leaves the function.
    let logged = at_lines(&graph, [11, 11]);
    assert_eq!(
        out(&graph, logged, "exception").label,
        "finally (exception)"
    );
    assert_eq!(after_finally(&graph, "finally (exception)", "raise").id, 0);
    let thrown = follow(&graph, "if !ids", "true");
    assert_eq!(
        (thrown.kind.as_str(), thrown.label.as_str()),
        ("raise", "throw new Error(\"none\")")
    );
    assert_eq!(thrown.succ, [codegraph::flow::Block::edge(0, "throw")]);
    let exit = follow(&graph, "if !ids", "false");
    assert_eq!(exit.label, "process.exit never returns");
    assert_eq!(
        exit.succ,
        [codegraph::flow::Block::edge(0, "never returns")]
    );

    let arrow = walk("t.js", JS_TRY, "square").unwrap();
    assert_eq!(
        block(&arrow, "return v * v").succ,
        [codegraph::flow::Block::edge(0, "return")]
    );
}

const JS_NAMES: &str = r#"class A { m() { return 1; } }
class B {
  m() {
    const helper = () => 2;
    return helper();
  }
}
function helper() { return 3; }
const obj = { run() { return 4; }, stop: function () { return 5; } };
const a = () => 1, b = () => 2;
"#;

#[test]
fn js_names_lines_and_ambiguity() {
    assert_eq!(
        walk("n.mjs", JS_NAMES, "m").unwrap_err(),
        FlowError::Ambiguous(vec!["A.m (line 1)".into(), "B.m (line 3)".into()])
    );
    assert_eq!(walk("n.mjs", JS_NAMES, "A::m").unwrap().function, "A.m");
    assert_eq!(walk("n.mjs", JS_NAMES, "4").unwrap().function, "B.m.helper");
    assert_eq!(
        walk("n.mjs", JS_NAMES, "helper").unwrap_err(),
        FlowError::Ambiguous(vec!["B.m.helper (line 4)".into(), "helper (line 8)".into()])
    );
    let run = walk("n.mjs", JS_NAMES, "obj.run").unwrap();
    assert_eq!(
        block(&run, "return 4").succ,
        [codegraph::flow::Block::edge(0, "return")]
    );
    assert_eq!(walk("n.mjs", JS_NAMES, "obj.stop").unwrap().line, 9);
    assert_eq!(walk("n.mjs", JS_NAMES, "9:20").unwrap().function, "obj.run");
    assert_eq!(walk("n.mjs", JS_NAMES, "10:12").unwrap().function, "a");
    assert_eq!(walk("n.mjs", JS_NAMES, "10:26").unwrap().function, "b");
}

const TS: &str = r#"namespace N {
  export abstract class Repo<T> {
    handle = async (id: string): Promise<T | undefined> => {
      for await (const row of this.rows()) {
        if (row.id === id) return row as T;
      }
      return this.cache.get(id)!;
    };
    abstract find(id: string): T;
    load(): void {
      label: while (more()) {
        try { continue label; } finally { flush(); }
      }
    }
  }
}
"#;

#[test]
fn typescript_classes_namespaces_and_labelled_continue_through_finally() {
    let graph = walk("r.ts", TS, "Repo.handle").unwrap();
    assert_eq!(graph.function, "N.Repo.handle");
    assert_eq!(
        edges(&graph, "for await row of this.rows()"),
        ["loop", "done"]
    );
    assert_eq!(
        follow(&graph, "if row.id === id", "true").label,
        "return row as T"
    );
    let load = walk("r.ts", TS, "N.Repo.load").unwrap();
    assert_eq!(
        follow(&load, "continue label", "continue").label,
        "finally (continue label)"
    );
    assert_eq!(
        after_finally(&load, "finally (continue label)", "continue").label,
        "while more()"
    );
    assert!(matches!(
        walk("r.ts", TS, "find"),
        Err(FlowError::NotFound(_))
    ));
    let tsx = walk(
        "a.tsx",
        "export function App(p: Props) { if (!p.x) { return <div/>; } return <b>{p.y?.z}</b>; }\n",
        "App",
    )
    .unwrap();
    assert_eq!(edges(&tsx, "if !p.x"), ["true", "false"]);
    assert_eq!(
        follow(&tsx, "if !p.x", "false").label,
        "return <b>{p.y?.z}</b>"
    );
}

/// Runs `body` on a thread with a small stack: what the graph code needs must not grow with the
/// input.
fn on_small_stack(body: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn long_and_deep_functions_do_not_exhaust_the_stack() {
    on_small_stack(|| {
        let mut python = String::from("def big(x):\n");
        for n in 0..600 {
            python.push_str(&format!("    if x == {n}:\n        x += 1\n"));
        }
        python.push_str("    return x\n");
        let graph = walk("big.py", &python, "big").unwrap();
        assert_eq!(
            graph.blocks.iter().filter(|b| b.kind == "switch").count(),
            600
        );
        let js = format!(
            "function deep(x) {{ {} x++; {} }}\n",
            "if (x) {".repeat(400),
            "}".repeat(400)
        );
        let graph = walk("deep.js", &js, "deep").unwrap();
        assert_eq!(
            graph.blocks.iter().filter(|b| b.kind == "switch").count(),
            400
        );
    });
}
