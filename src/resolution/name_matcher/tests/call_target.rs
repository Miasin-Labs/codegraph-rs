use super::{Fixture, make_ref, match_reference, node};
use crate::types::{EdgeKind, Language, Node, NodeKind};

fn named(kind: NodeKind, name: &str, file_path: &str, language: Language) -> Node {
    node(
        &format!("{}:{file_path}:{name}", kind.as_str()),
        kind,
        name,
        &format!("{file_path}::{name}"),
        file_path,
        language,
        3,
        3,
    )
}

fn resolve(ctx: &Fixture, name: &str, file_path: &str, language: Language) -> Option<String> {
    let r = make_ref(name, EdgeKind::Calls, 5, file_path, language);
    match_reference(&r, ctx).map(|resolved| resolved.target_node_id)
}

#[test]
fn a_call_skips_import_bindings_for_the_definition() {
    let import = named(
        NodeKind::Import,
        "config",
        "app/Support/a.php",
        Language::Php,
    );
    let function = named(
        NodeKind::Function,
        "config",
        "app/helpers.php",
        Language::Php,
    );
    let ctx = Fixture::new(vec![import.clone(), function.clone()]);
    assert_eq!(
        resolve(&ctx, "config", "app/Support/a.php", Language::Php),
        Some(function.id)
    );

    let ctx = Fixture::new(vec![import]);
    assert_eq!(
        resolve(&ctx, "config", "app/Support/a.php", Language::Php),
        None
    );
    assert_eq!(
        resolve(&ctx, "config", "app/Http/b.php", Language::Php),
        None
    );
}

#[test]
fn a_call_lands_on_a_value_only_where_it_is_in_scope() {
    let field = named(NodeKind::Field, "session", "app/Body.php", Language::Php);
    let ctx = Fixture::new(vec![field]);
    assert_eq!(
        resolve(&ctx, "session", "app/Http/c.php", Language::Php),
        None
    );
    assert_eq!(
        resolve(&ctx, "session", "app/Body.php", Language::Php),
        None
    );

    let local = named(NodeKind::Constant, "emit", "src/Modal.vue", Language::Vue);
    let ctx = Fixture::new(vec![local.clone()]);
    assert_eq!(
        resolve(&ctx, "emit", "src/Modal.vue", Language::Vue),
        Some(local.id)
    );
    assert_eq!(resolve(&ctx, "emit", "src/Other.vue", Language::Vue), None);
}

#[test]
fn a_call_stays_within_the_languages_that_can_call_each_other() {
    let vue = named(
        NodeKind::Function,
        "redirect",
        "resources/js/nav.vue",
        Language::Vue,
    );
    let js = named(
        NodeKind::Function,
        "redirect",
        "resources/js/nav.js",
        Language::Javascript,
    );
    let ctx = Fixture::new(vec![vue.clone()]);
    assert_eq!(
        resolve(&ctx, "redirect", "app/Http/d.php", Language::Php),
        None
    );

    let ctx = Fixture::new(vec![js.clone()]);
    assert_eq!(
        resolve(&ctx, "redirect", "resources/js/Page.vue", Language::Vue),
        Some(js.id)
    );
}
