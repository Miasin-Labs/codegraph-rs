//! A Python bare call `f()` resolves to a definition its file can reach (its
//! own file, an import, a re-export), never to a same-named function in a file
//! it does not import, however near that file sits.

use crate::fixture::*;

const LIB: &str = "lib/util.py";
const NEAR: &str = "app/helpers.py";

fn func(id: &str, name: &str, file: &str, line: u32) -> Node {
    node(
        id,
        NodeKind::Function,
        name,
        &format!("{file}::{name}"),
        file,
        Language::Python,
        line,
        line + 1,
    )
}

fn call(from: &Node, name: &str, file: &str) -> UnresolvedReference {
    let mut r = uref(
        &from.id,
        name,
        EdgeKind::Calls,
        from.start_line + 1,
        file,
        Language::Python,
    );
    r.column = 4;
    r
}

struct Case {
    fx: Fx,
    lib_shared: Node,
    near_shared: Node,
}

/// `lib/util.py` and `app/helpers.py` both define `shared`; `app/` holds the
/// callers, so `app/helpers.py` is the nearest namesake of every one.
fn case(callers: &[(&str, &str, &str)]) -> (Case, Vec<(Node, UnresolvedReference)>) {
    let fx = Fx::new();
    let q = fx.q();
    fx.write(LIB, "def shared():\n    pass\n");
    fx.write(NEAR, "def shared():\n    pass\n");
    let lib_shared = func("fn:lib:shared", "shared", LIB, 1);
    let near_shared = func("fn:near:shared", "shared", NEAR, 1);
    let mut nodes = vec![lib_shared.clone(), near_shared.clone()];
    let mut refs = Vec::new();
    fx.track(&q, LIB, Language::Python);
    fx.track(&q, NEAR, Language::Python);
    for (file, source, callee) in callers {
        fx.write(file, source);
        fx.track(&q, file, Language::Python);
        let caller = func(
            &format!("fn:{file}"),
            "caller",
            file,
            source.lines().count() as u32 - 1,
        );
        refs.push((caller.clone(), call(&caller, callee, file)));
        nodes.push(caller);
    }
    q.insert_nodes(&nodes).unwrap();
    let stored: Vec<_> = refs.iter().map(|(_, r)| r.clone()).collect();
    q.insert_unresolved_refs_batch(&stored).unwrap();
    (
        Case {
            fx,
            lib_shared,
            near_shared,
        },
        refs,
    )
}

fn targets(case: &Case, id: &str) -> Vec<String> {
    let q = case.fx.q();
    outgoing(&q, id, EdgeKind::Calls)
        .into_iter()
        .map(|e| e.target)
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn a_call_resolves_through_its_import_not_to_the_nearest_namesake() {
    let (case, refs) = case(&[(
        "app/main.py",
        "from lib.util import shared\n\ndef caller():\n    shared()\n",
        "shared",
    )]);
    case.fx
        .resolver()
        .resolve_and_persist_batched(None, None)
        .await
        .unwrap();
    assert_eq!(
        targets(&case, &refs[0].0.id),
        vec![case.lib_shared.id.clone()]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_call_resolves_through_a_re_importing_module() {
    let (case, refs) = case(&[(
        "app/main.py",
        "from app.facade import shared\n\ndef caller():\n    shared()\n",
        "shared",
    )]);
    case.fx
        .write("app/facade.py", "from lib.util import shared\n");
    case.fx
        .track(&case.fx.q(), "app/facade.py", Language::Python);
    case.fx
        .resolver()
        .resolve_and_persist_batched(None, None)
        .await
        .unwrap();
    assert_eq!(
        targets(&case, &refs[0].0.id),
        vec![case.lib_shared.id.clone()]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_call_to_a_name_the_file_never_imports_stays_unresolved() {
    let (case, refs) = case(&[(
        "app/orphan.py",
        "import os\n\ndef caller():\n    shared()\n",
        "shared",
    )]);
    case.fx
        .resolver()
        .resolve_and_persist_batched(None, None)
        .await
        .unwrap();
    assert_eq!(targets(&case, &refs[0].0.id), Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn a_call_to_an_undefined_name_stays_unresolved() {
    let (case, refs) = case(&[(
        "app/ghost.py",
        "from lib.util import shared\n\ndef caller():\n    undefined_thing()\n",
        "undefined_thing",
    )]);
    case.fx
        .resolver()
        .resolve_and_persist_batched(None, None)
        .await
        .unwrap();
    assert_eq!(targets(&case, &refs[0].0.id), Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn a_wildcard_import_reaches_its_module_only() {
    let (case, refs) = case(&[(
        "app/star.py",
        "from lib.util import *\n\ndef caller():\n    shared()\n",
        "shared",
    )]);
    case.fx
        .resolver()
        .resolve_and_persist_batched(None, None)
        .await
        .unwrap();
    assert_eq!(
        targets(&case, &refs[0].0.id),
        vec![case.lib_shared.id.clone()]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_definition_in_the_callers_own_file_wins() {
    let (case, refs) = case(&[(
        NEAR,
        "def shared():\n    pass\n\ndef caller():\n    shared()\n",
        "shared",
    )]);
    case.fx
        .resolver()
        .resolve_and_persist_batched(None, None)
        .await
        .unwrap();
    assert_eq!(
        targets(&case, &refs[0].0.id),
        vec![case.near_shared.id.clone()]
    );
}
