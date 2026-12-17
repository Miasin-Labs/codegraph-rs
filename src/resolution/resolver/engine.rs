use std::collections::HashMap;

use super::snapshot::SnapshotContext;
use crate::resolution::import_resolver::{resolve_jvm_import, resolve_via_import};
use crate::resolution::types::{
    FrameworkResolver,
    ResolutionContext,
    ResolutionResult,
    ResolutionStats,
    ResolvedBy,
    ResolvedRef,
    UnresolvedRef,
};
use crate::resolution::{
    alias_binding,
    call_target,
    name_matcher,
    php_functions,
    python_super,
    swift_receivers,
};
use crate::types::{EdgeKind, Language, NodeKind, is_fn_value};

/// Resolve one reference, then forward calls that landed on an alias binding
/// to the symbol the alias names (see [`crate::resolution::alias_binding`]).
///
/// The strategies resolve `alias()` to the BINDING, which is one hop short of
/// the truth: the real function then reports zero callers even though the edge
/// was built. The hop is applied here rather than inside each strategy because
/// every strategy can produce such a target - import, name-match, or framework.
pub(super) fn resolve_one(
    reference: &UnresolvedRef,
    context: &SnapshotContext,
    frameworks: &[Box<dyn FrameworkResolver>],
) -> Option<ResolvedRef> {
    let resolved = resolve_one_strategies(reference, context, frameworks)?;
    if reference.reference_kind != EdgeKind::Calls {
        return Some(resolved);
    }

    let Some(target) = context.get_node_by_id(&resolved.target_node_id) else {
        return Some(resolved);
    };
    // A Rust call names a value (fn, method, constructor), never a module,
    // import, or file — rustc resolves calls in the value namespace only.
    // Without this, calls to local closures (`let probe = |s| …; probe(x)`)
    // landed on unrelated modules that happened to share the name.
    if reference.language == Language::Rust
        && matches!(
            target.kind,
            NodeKind::Module | NodeKind::Import | NodeKind::File
        )
    {
        return None;
    }

    let member_name = reference
        .reference_name
        .rsplit_once('.')
        .map(|(_, member)| member);
    let Some(forwarded) = alias_binding::resolve_alias_binding(target, member_name, context) else {
        return Some(resolved);
    };
    if forwarded.id == resolved.target_node_id {
        return Some(resolved);
    }

    Some(ResolvedRef {
        target_node_id: forwarded.id,
        confidence: resolved.confidence.min(0.85),
        ..resolved
    })
}

fn resolve_one_strategies(
    reference: &UnresolvedRef,
    context: &SnapshotContext,
    frameworks: &[Box<dyn FrameworkResolver>],
) -> Option<ResolvedRef> {
    // Before the built-in filter: a base's `close` is not `IO.close`.
    if let Some(call) = python_super::super_call(reference, context) {
        return call.map(|method| ResolvedRef {
            original: reference.clone(),
            target_node_id: method.id,
            confidence: 0.9,
            resolved_by: ResolvedBy::QualifiedName,
        });
    }

    // Swift `super.m()`, `Type.shared.m()`, `property.m()`: the receiver's type decides, never a
    // namesake on another type (before the built-in filter, like Python's `super()`).
    if let Some(decided) = swift_receivers::decide(reference, context) {
        return decided;
    }

    // PHP `$x->p`, `X::$p`: the member the receiver's type has, else none.
    if let Some(access) = name_matcher::match_php_access(reference, context) {
        return access;
    }
    if context.is_built_in_or_external(reference) {
        return None;
    }
    // A path passed as a value (`map_err(db_error)`) is a function or nothing: the Rust name
    // rules alone decide, never a framework's or an import's pick of a module or file.
    if is_fn_value(reference.metadata.as_ref()) {
        return name_matcher::match_reference(reference, context).filter(|result| {
            context
                .get_node_by_id(&result.target_node_id)
                .is_some_and(|node| matches!(node.kind, NodeKind::Function | NodeKind::Method))
        });
    }

    // PHP `f()`: PHP's function-name rules alone decide — an alias, a
    // qualified or differently-cased name the name index can't see, and
    // never a namesake method, class or function of another namespace.
    if let Some(call) = php_functions::function_call(reference, context) {
        return call.map(|function| ResolvedRef {
            original: reference.clone(),
            target_node_id: function.id,
            confidence: 0.95,
            resolved_by: ResolvedBy::QualifiedName,
        });
    }

    let existence_name = if reference.language == Language::Arkts {
        reference
            .reference_name
            .strip_prefix('.')
            .unwrap_or(&reference.reference_name)
    } else {
        &reference.reference_name
    };
    if !context.has_any_possible_match(existence_name)
        && !(reference.language == Language::Apex
            && context.has_any_possible_match_ci(&reference.reference_name))
        && !context.matches_any_import(reference)
        && !frameworks
            .iter()
            .any(|f| f.claims_reference(&reference.reference_name))
    {
        return None;
    }

    let jvm_import = resolve_jvm_import(reference, context)
        .filter(|r| call_target::admits_resolved(reference, context, r));
    if jvm_import.is_some() {
        return jvm_import;
    }

    let mut candidates: Vec<ResolvedRef> = Vec::new();

    for framework in frameworks {
        if let Some(result) = framework.resolve(reference, context) {
            // A framework's name-based pick is held to what the Rust call's
            // syntax can run, like the name matcher's (see `rust_call`).
            if !framework_target_admitted(reference, context, &result) {
                continue;
            }
            if result.confidence >= 0.9 {
                return Some(result);
            }
            candidates.push(result);
        }
    }

    if let Some(import_result) = resolve_via_import(reference, context)
        .filter(|r| call_target::admits_resolved(reference, context, r))
    {
        if import_result.confidence >= 0.9 {
            return Some(import_result);
        }
        candidates.push(import_result);
    }

    if let Some(name_result) = name_matcher::match_reference(reference, context) {
        candidates.push(name_result);
    }

    candidates.into_iter().reduce(|best, curr| {
        if curr.confidence > best.confidence {
            curr
        } else {
            best
        }
    })
}

/// A Rust call or reference a framework resolved: the target is one the
/// syntax or role can name (a bare call never runs a method or shadows a
/// local; an `impl` names a trait; an enum variant needs a `use`). Other
/// languages pass unchecked.
fn framework_target_admitted(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    result: &ResolvedRef,
) -> bool {
    if reference.language != Language::Rust {
        return true;
    }
    context
        .get_node_by_id(&result.target_node_id)
        .is_none_or(|target| {
            if reference.reference_kind == EdgeKind::Calls {
                name_matcher::rust_call_admits(reference, context, &target)
            } else {
                name_matcher::rust_reference_admits(reference, context, &target)
            }
        })
}

pub(super) fn result_from_parts(
    total: usize,
    resolved: Vec<ResolvedRef>,
    unresolved: Vec<UnresolvedRef>,
) -> ResolutionResult {
    let mut by_method: HashMap<String, usize> = HashMap::new();
    for result in &resolved {
        *by_method
            .entry(result.resolved_by.as_str().to_string())
            .or_insert(0) += 1;
    }

    ResolutionResult {
        stats: ResolutionStats {
            total,
            resolved: resolved.len(),
            unresolved: unresolved.len(),
            by_method,
        },
        resolved,
        unresolved,
    }
}
