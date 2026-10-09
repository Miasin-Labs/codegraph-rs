//! The guesses name matching makes for JS/TS, Python and Go calls.

use super::{Fixture, make_ref, match_reference, node};
use crate::resolution::types::UnresolvedRef;
use crate::types::{EdgeKind, Language, Node, NodeKind, receiver_dropped_metadata};

fn ts(kind: NodeKind, qualified_name: &str, file_path: &str, lines: (u32, u32)) -> Node {
    let name = qualified_name.rsplit("::").next().unwrap();
    node(
        &format!("{}:{file_path}:{qualified_name}", kind.as_str()),
        kind,
        name,
        qualified_name,
        file_path,
        Language::Typescript,
        lines.0,
        lines.1,
    )
}

/// A call at `line`, column 4 (the fixture sources indent calls by four).
fn call(name: &str, line: u32, file_path: &str, language: Language) -> UnresolvedRef {
    UnresolvedRef {
        column: 4,
        ..make_ref(name, EdgeKind::Calls, line, file_path, language)
    }
}

fn target(ctx: &Fixture, reference: &UnresolvedRef) -> Option<String> {
    match_reference(reference, ctx).map(|resolved| resolved.target_node_id)
}

/// `this.render()` in a subclass runs the base class's `render`, not a
/// sibling subclass's override.
#[test]
fn this_calls_resolve_on_the_class_lineage() {
    let mut ctx = Fixture::new(vec![
        ts(NodeKind::Class, "Base", "src/base.ts", (1, 3)),
        ts(NodeKind::Method, "Base::render", "src/base.ts", (2, 2)),
        ts(NodeKind::Class, "A", "src/a.ts", (1, 5)),
        ts(NodeKind::Method, "A::update", "src/a.ts", (2, 4)),
        ts(NodeKind::Class, "B", "src/b.ts", (1, 3)),
        ts(NodeKind::Method, "B::render", "src/b.ts", (2, 2)),
        ts(NodeKind::Class, "Bus", "src/bus.ts", (1, 3)),
        ts(NodeKind::Method, "Bus::emit", "src/bus.ts", (2, 2)),
    ]);
    ctx.files.insert(
        "src/base.ts".into(),
        "class Base {\n  render() {}\n}\n".into(),
    );
    ctx.files.insert(
        "src/a.ts".into(),
        "class A extends Base {\n  update() {\n    this.render();\n    this.emit();\n  }\n}\n"
            .into(),
    );
    ctx.files.insert(
        "src/b.ts".into(),
        "class B extends Base {\n  render() {}\n}\n".into(),
    );
    ctx.files
        .insert("src/bus.ts".into(), "class Bus {\n  emit() {}\n}\n".into());

    let render = call("render", 3, "src/a.ts", Language::Typescript);
    assert_eq!(
        target(&ctx, &render).as_deref(),
        Some("method:src/base.ts:Base::render")
    );
    // The lineage, known to its end, has no `emit`: no other class's.
    let emit = call("emit", 4, "src/a.ts", Language::Typescript);
    assert_eq!(target(&ctx, &emit), None);
}

/// `self.run()` in a class whose base is a library's: the library's method,
/// not the one project class's `run`.
#[test]
fn self_calls_on_a_library_base_stay_unresolved() {
    let python = |kind, qualified_name: &str, file_path: &str, lines: (u32, u32)| Node {
        language: Language::Python,
        ..ts(kind, qualified_name, file_path, lines)
    };
    let mut ctx = Fixture::new(vec![
        python(NodeKind::Class, "Worker", "pkg/worker.py", (1, 3)),
        python(NodeKind::Method, "Worker::start", "pkg/worker.py", (2, 3)),
        python(NodeKind::Class, "Runner", "pkg/runner.py", (1, 2)),
        python(NodeKind::Method, "Runner::run", "pkg/runner.py", (2, 2)),
    ]);
    ctx.files.insert(
        "pkg/worker.py".into(),
        "class Worker(threading.Thread):\n  def start(self):\n    self.run()\n".into(),
    );
    let run = call("run", 3, "pkg/worker.py", Language::Python);
    assert_eq!(target(&ctx, &run), None);
}

/// `[a, b].map(f)`: a standard library method on a receiver of unknown type
/// is not the one project `map`; a project-specific name still resolves,
/// unless several project methods share it.
#[test]
fn dropped_receivers_guess_neither_library_names_nor_among_several() {
    let ctx = Fixture::new(vec![
        ts(NodeKind::Method, "RGBA::map", "src/rgba.ts", (2, 2)),
        ts(
            NodeKind::Method,
            "Editor::gotoLine",
            "src/editor.ts",
            (2, 2),
        ),
        ts(NodeKind::Method, "Timeline::add", "src/timeline.ts", (2, 2)),
        ts(NodeKind::Method, "Group::add", "src/group.ts", (2, 2)),
    ]);
    let dropped = |name: &str| UnresolvedRef {
        metadata: Some(receiver_dropped_metadata()),
        ..call(name, 5, "src/main.ts", Language::Typescript)
    };
    assert_eq!(target(&ctx, &dropped("map")), None);
    assert_eq!(target(&ctx, &dropped("add")), None);
    assert_eq!(
        target(&ctx, &dropped("gotoLine")).as_deref(),
        Some("method:src/editor.ts:Editor::gotoLine")
    );
}

/// `check(x)` runs a function in scope: never a method, nor a function
/// nested in another function's body.
#[test]
fn bare_calls_run_functions_in_scope() {
    let mut ctx = Fixture::new(vec![
        ts(NodeKind::Method, "Checker::check", "src/checker.ts", (2, 2)),
        ts(NodeKind::Function, "factory", "src/tags.ts", (1, 3)),
        ts(NodeKind::Function, "factory::path", "src/tags.ts", (2, 2)),
    ]);
    ctx.files.insert(
        "src/main.ts".into(),
        "\n\n\n\n    check(x);\n    path(y);\n".into(),
    );
    assert_eq!(
        target(&ctx, &call("check", 5, "src/main.ts", Language::Typescript)),
        None
    );
    assert_eq!(
        target(&ctx, &call("path", 6, "src/main.ts", Language::Typescript)),
        None
    );
}

/// Go has no implicit receiver: `check(x)` is never some type's method.
#[test]
fn go_bare_calls_never_run_methods() {
    let ctx = Fixture::new(vec![node(
        "method:parser.go:duplicateCaseChecker::check",
        NodeKind::Method,
        "check",
        "duplicateCaseChecker::check",
        "parser.go",
        Language::Go,
        2,
        2,
    )]);
    assert_eq!(
        target(&ctx, &call("check", 5, "main_test.go", Language::Go)),
        None
    );
}

/// `new Logger("x").error()` in a `.tsx` file runs the `.ts` class's method.
#[test]
fn constructed_receivers_reach_across_js_dialects() {
    let ctx = Fixture::new(vec![ts(
        NodeKind::Method,
        "Logger::error",
        "src/logger.ts",
        (2, 2),
    )]);
    let reference = call(r#"new Logger("x").error"#, 5, "src/app.tsx", Language::Tsx);
    assert_eq!(
        target(&ctx, &reference).as_deref(),
        Some("method:src/logger.ts:Logger::error")
    );
}
