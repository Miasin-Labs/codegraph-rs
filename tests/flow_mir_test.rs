//! `codegraph flow` on Rust end to end: the driver's facts shape the source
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

    // The test by its own line, not the closure `#[test]` wraps it in.
    let line = LIB.lines().position(|l| l.contains("fn totals")).unwrap() as u32 + 1;
    let test = flow(&root, "src/lib.rs", &Selector::Line(line, None), &options).unwrap();
    assert!(
        test.function.ends_with("tests::totals"),
        "{}",
        test.function
    );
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
