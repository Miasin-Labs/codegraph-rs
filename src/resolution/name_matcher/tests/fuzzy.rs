use super::{Fixture, make_ref, match_reference, node};
use crate::resolution::types::ResolvedBy;
use crate::types::{EdgeKind, Language, NodeKind};

// -- Rust-side coverage: fuzzy match confidences --------------------------
#[test]
fn fuzzy_match_same_and_cross_language_confidence() {
    // Same language: single callable candidate → 0.5
    let func = node(
        "func:a.cs:myFunc:1",
        NodeKind::Function,
        "myFunc",
        "a.cs::myFunc",
        "a.cs",
        Language::Csharp,
        1,
        2,
    );
    let ctx = Fixture::new(vec![func]);
    let r = make_ref("MYFUNC", EdgeKind::Calls, 5, "main.cs", Language::Csharp);
    let result = match_reference(&r, &ctx).expect("should resolve");
    assert_eq!(result.resolved_by, ResolvedBy::Fuzzy);
    assert_eq!(result.confidence, 0.5);

    // Cross language: single callable candidate → 0.3
    let func = node(
        "func:a.vb:myFunc:1",
        NodeKind::Function,
        "myFunc",
        "a.vb::myFunc",
        "a.vb",
        Language::Vbnet,
        1,
        2,
    );
    let ctx = Fixture::new(vec![func]);
    let r = make_ref("MYFUNC", EdgeKind::Calls, 5, "main.cs", Language::Csharp);
    let result = match_reference(&r, &ctx).expect("should resolve");
    assert_eq!(result.resolved_by, ResolvedBy::Fuzzy);
    assert_eq!(result.confidence, 0.3);

    // JS/TS calls never match another case (6% right, 2026-10).
    let r = make_ref(
        "MYFUNC",
        EdgeKind::Calls,
        5,
        "main.ts",
        Language::Typescript,
    );
    let func = node(
        "func:a.ts:myFunc:1",
        NodeKind::Function,
        "myFunc",
        "a.ts::myFunc",
        "a.ts",
        Language::Typescript,
        1,
        2,
    );
    assert!(match_reference(&r, &Fixture::new(vec![func])).is_none());

    // Non-callable kinds are filtered out
    let var = node(
        "var:a.cs:myFunc:1",
        NodeKind::Variable,
        "myFunc",
        "a.cs::myFunc",
        "a.cs",
        Language::Csharp,
        1,
        1,
    );
    let ctx = Fixture::new(vec![var]);
    let r = make_ref("MYFUNC", EdgeKind::Calls, 5, "main.cs", Language::Csharp);
    assert!(match_reference(&r, &ctx).is_none());
}
