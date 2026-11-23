//! Rust control-flow graphs (`flow()`) end to end: the driver's facts shape the source
//! view (`?` and `for` plumbing, drop flags), calls resolve to the
//! implementation the types pick or list the candidates, a test is found by
//! its own line (not the closure `#[test]` wraps it in), and a file in no
//! cargo target is compiled on its own.
//!
//! Needs a toolchain with `rustc-dev` (see `codegraph::mir::driver`); skips
//! without one.

use std::path::{Path, PathBuf};

use codegraph::flow::{FlowGraph, FlowOptions, Level, Selector, flow};
use codegraph::mir::sync::sync;
use codegraph::mir::{MirOptions, SyncStatus, driver};

const LIB: &str = r#"pub trait Shape {
    fn area(&self) -> u32;
}

pub struct Square(pub u32);

impl Shape for Square {
    fn area(&self) -> u32 {
        self.0 * self.0
    }
}

pub struct Circle(pub u32);

impl Shape for Circle {
    fn area(&self) -> u32 {
        3 * self.0 * self.0
    }
}

pub fn total(shapes: &[Box<dyn Shape>], square: &Square) -> Result<u32, std::num::ParseIntError> {
    let extra: u32 = "7".parse()?;
    let mut sum = square.area() + extra;
    for shape in shapes {
        sum += shape.area();
    }
    Ok(sum)
}

#[cfg(test)]
mod tests {
    #[test]
    fn totals() {
        let square = super::Square(2);
        assert_eq!(super::total(&[], &square).unwrap(), 11);
    }
}
"#;

const LOOSE: &str = "fn main() {\n    let n = std::env::args().count();\n    if n > 1 {\n        println!(\"many\");\n    }\n}\n";

fn options() -> Option<FlowOptions> {
    let mut mir = MirOptions::from_env();
    if let Err(why) = driver::toolchain(mir.toolchain.as_deref()) {
        eprintln!("skipping: {why}");
        return None;
    }
    mir.driver_home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("mir-home");
    Some(FlowOptions {
        level: Level::Source,
        cleanup: false,
        refresh: true,
        mir,
    })
}

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"flowfix\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(root.join("src/lib.rs"), LIB).unwrap();
    std::fs::write(root.join("scripts/loose.rs"), LOOSE).unwrap();
    (dir, root)
}

fn edges(graph: &FlowGraph) -> Vec<&str> {
    graph
        .blocks
        .iter()
        .flat_map(|b| b.succ.iter().map(|e| e.label.as_str()))
        .collect()
}

fn labels(graph: &FlowGraph) -> String {
    graph
        .blocks
        .iter()
        .map(|b| b.label.as_str())
        .collect::<Vec<_>>()
        .join(" | ")
}

/// The `mir_calls` rows of the project at `root` as (caller, line, target,
/// dispatch, path), in file and line order.
fn mir_calls(root: &Path) -> Vec<(String, u64, String, Option<String>, String)> {
    // The SQL surface reads an index; the fixture has only the MIR store.
    if !codegraph::is_initialized(root) {
        codegraph::CodeGraph::init_sync(root).unwrap();
    }
    let rows = codegraph::sql::query(
        root,
        "SELECT caller, line, target, dispatch, path FROM mir_calls ORDER BY path, line, target",
        &codegraph::sql::SqlOptions::default(),
    )
    .unwrap();
    let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
    rows.rows
        .iter()
        .map(|row| {
            (
                text(&row[0]),
                row[1].as_u64().unwrap(),
                text(&row[2]),
                row[3].as_str().map(str::to_string),
                text(&row[4]),
            )
        })
        .collect()
}

#[test]
fn rust_graphs_come_from_the_compiler_in_source_terms() {
    let Some(options) = options() else { return };
    let (_dir, root) = fixture();
    let outcome = sync(&root, &["src/lib.rs".to_string()], &options.mir);
    assert_eq!(outcome.status, SyncStatus::Ran, "{outcome:#?}");

    let total = flow(
        &root,
        "src/lib.rs",
        &Selector::Name("total".into()),
        &options,
    )
    .unwrap();
    assert_eq!(total.source, "rustc MIR (codegraph)");
    assert_eq!(total.facts, 1);
    let shown = labels(&total);
    for plumbing in ["branch", "from_residual", "into_iter", "Iterator>::next"] {
        assert!(!shown.contains(plumbing), "{plumbing} in {shown}");
    }
    let edges = edges(&total);
    for edge in ["? returns early", "next", "done"] {
        assert!(edges.contains(&edge), "{edge} not in {edges:?}");
    }
    // `square.area()`: the types pick `Square`'s; `shape.area()` on a trait
    // object may run either implementation.
    let square = total
        .calls
        .iter()
        .find(|c| c.name.contains("Square"))
        .expect("Square::area");
    assert!(square.dispatch.is_none() && square.impls.is_empty());
    let dynamic = total
        .calls
        .iter()
        .find(|c| c.dispatch.as_deref() == Some("dyn"))
        .expect("dyn call");
    let mut impls: Vec<&str> = dynamic.impls.iter().map(|t| t.name.as_str()).collect();
    impls.sort_unstable();
    assert_eq!(impls.len(), 2, "{impls:?}");
    assert!(
        impls[0].contains("Circle") && impls[1].contains("Square"),
        "{impls:?}"
    );

    // The compiler's call rows (the `mir_calls` view): `total` calls
    // `Square::area` directly and, through `dyn Shape`, maybe; the test
    // calls `total`.
    let line_of = |needle: &str| LIB.lines().position(|l| l.contains(needle)).unwrap() as u64 + 1;
    let rows = mir_calls(&root);
    let calls_square_area = |line: u64, dispatch: Option<&str>| {
        rows.iter().any(|row| {
            row.0.ends_with("::total")
                && row.1 == line
                && row.2.contains("Square")
                && row.2.ends_with("area")
                && row.3.as_deref() == dispatch
        })
    };
    assert!(
        calls_square_area(line_of("square.area()"), None),
        "{rows:?}"
    );
    assert!(
        calls_square_area(line_of("shape.area()"), Some("dyn")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.0.ends_with("tests::totals") && row.2.ends_with("::total")),
        "{rows:?}"
    );

    // The test by its own line, not the closure `#[test]` wraps it in.
    let line = LIB.lines().position(|l| l.contains("fn totals")).unwrap() as u32 + 1;
    let test = flow(&root, "src/lib.rs", &Selector::Line(line, None), &options).unwrap();
    assert!(
        test.function.ends_with("tests::totals"),
        "{}",
        test.function
    );
}

/// A call into another crate of the workspace is a call of the project.
#[test]
fn a_call_into_another_workspace_crate_is_a_caller() {
    let Some(options) = options() else { return };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"core\", \"app\"]\nresolver = \"3\"\n",
    );
    write(
        "core/Cargo.toml",
        "[package]\nname = \"core_fx\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(
        "core/src/lib.rs",
        "pub fn double(n: u32) -> u32 {\n    n * 2\n}\n\nmod inner {\n    pub fn triple(n: u32) -> u32 {\n        n * 3\n    }\n}\n\npub use inner::triple;\n",
    );
    write(
        "app/Cargo.toml",
        "[package]\nname = \"app_fx\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\ncore_fx = { path = \"../core\" }\n",
    );
    write(
        "app/src/lib.rs",
        "pub fn quadruple(n: u32) -> u32 {\n    core_fx::double(core_fx::double(n))\n}\n\npub fn sextuple(n: u32) -> u32 {\n    core_fx::triple(core_fx::double(n))\n}\n",
    );
    let files = vec!["core/src/lib.rs".to_string(), "app/src/lib.rs".to_string()];
    let outcome = sync(root, &files, &options.mir);
    assert_eq!(outcome.status, SyncStatus::Ran, "{outcome:#?}");
    let callers: Vec<(String, String, u64)> = mir_calls(root)
        .into_iter()
        .filter(|row| row.2 == "core_fx::double")
        .map(|row| (row.0, row.4, row.1))
        .collect();
    assert_eq!(
        callers,
        [
            (
                "app_fx::quadruple".to_string(),
                "app/src/lib.rs".to_string(),
                2
            ),
            (
                "app_fx::quadruple".to_string(),
                "app/src/lib.rs".to_string(),
                2
            ),
            (
                "app_fx::sextuple".to_string(),
                "app/src/lib.rs".to_string(),
                6
            )
        ],
        "{callers:?}"
    );
    let graph = flow(
        root,
        "app/src/lib.rs",
        &Selector::Name("quadruple".into()),
        &options,
    )
    .unwrap();
    assert_eq!(graph.calls.len(), 1, "{:?}", graph.calls);
    assert_eq!(graph.calls[0].call_lines, [2, 2]);
    // A re-exported function is named where it is defined, as its own body is: the name finds it.
    let graph = flow(
        root,
        "app/src/lib.rs",
        &Selector::Name("sextuple".into()),
        &options,
    )
    .unwrap();
    let triple = graph
        .calls
        .iter()
        .find(|c| c.name.ends_with("triple"))
        .expect("triple");
    assert_eq!(triple.name, "core_fx::inner::triple");
    let body = flow(
        root,
        "core/src/lib.rs",
        &Selector::Name(triple.name.clone()),
        &options,
    )
    .unwrap();
    assert_eq!(body.function, "core_fx::inner::triple");
}

#[test]
fn a_file_in_no_cargo_target_is_compiled_on_its_own() {
    let Some(options) = options() else { return };
    let (_dir, root) = fixture();
    let graph = flow(
        &root,
        "scripts/loose.rs",
        &Selector::Name("main".into()),
        &options,
    )
    .unwrap();
    assert_eq!(graph.source, "rustc MIR (codegraph)", "{graph:#?}");
    assert!(edges(&graph).contains(&"true"));
}
