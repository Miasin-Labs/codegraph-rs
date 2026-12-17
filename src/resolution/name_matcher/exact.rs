//! Exact-name matching strategy.

use super::guess::{self, Guess};
use super::library_methods::is_library_method_name;
use super::receiver::{BareCall, bare_call_reaches};
use super::support::{compute_path_proximity, find_best_match};
use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::resolution::{call_target, jvm_scope, swift_labels};
use crate::types::{Language, Node, receiver_was_dropped};

/// Try to resolve a reference by exact name match
pub fn match_by_exact_name(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let mut candidates = context.get_nodes_by_name(&reference.reference_name);

    // Apex symbols are case-insensitive — `MyClass` and `myclass` name the
    // same declaration. When the case-exact lookup finds nothing, retry
    // through the lowercase index, restricted to Apex nodes so a symbol from
    // a case-sensitive language that happens to fold equal can't hijack the
    // match. The exact (case-correct) path above stays untouched.
    if candidates.is_empty() && reference.language == Language::Apex {
        candidates = context
            .get_nodes_by_lower_name(&reference.reference_name.to_lowercase())
            .into_iter()
            .filter(|n| n.language == Language::Apex)
            .collect();
    }

    candidates.retain(|n| {
        call_target::admits(reference, n, ResolvedBy::ExactMatch)
            && call_target::call_reaches(reference, context, n)
    });
    if BareCall::of(reference, context) == Some(BareCall::Function) {
        candidates.retain(|n| bare_call_reaches(n, reference, context));
    }
    if candidates.is_empty() {
        return None;
    }
    collapse_preprocessor_alternatives(&mut candidates);
    swift_labels::keep_fitting(reference, &mut candidates);

    if candidates.len() > 1
        && (reference.language == Language::Java || reference.language == Language::Kotlin)
        && let Some(jvm_match) = jvm_scope::match_exact_name(reference, context, &candidates)
    {
        return Some(jvm_match);
    }

    guess_exact(reference, &candidates, context)
}

/// C/C++ candidates that are one function written under `#if`/`#else` (one file, one qualified
/// name, one kind, one signature) are that function: its first definition. Overloads differ in
/// their signature and stay several.
pub(super) fn collapse_preprocessor_alternatives(candidates: &mut Vec<Node>) {
    let Some(first) = candidates.first() else {
        return;
    };
    let alternatives = candidates.len() > 1
        && matches!(first.language, Language::C | Language::Cpp)
        && first.signature.is_some()
        && candidates.iter().all(|n| {
            n.file_path == first.file_path
                && n.qualified_name == first.qualified_name
                && n.kind == first.kind
                && n.signature == first.signature
        });
    if alternatives {
        candidates.sort_by_key(|n| n.start_line);
        candidates.truncate(1);
    }
}

/// The name guess among `candidates`, all named like the reference. A method
/// call whose receiver extraction dropped (`a.b().m()`) is no guess when the
/// standard library has a method of that name, and it never takes the
/// nearest of several: nearness says nothing about an unknown receiver's
/// type (one of several was right 7-30% of the time, 2026-10).
pub(super) fn guess_exact(
    reference: &UnresolvedRef,
    candidates: &[Node],
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if receiver_was_dropped(reference.metadata.as_ref())
        && (candidates.len() > 1
            || is_library_method_name(reference.language, &reference.reference_name))
    {
        return None;
    }
    pick_exact(reference, candidates, context)
}

/// Pick the target among `candidates`, all named like the reference: the
/// only one, else the best-ranked by [`find_best_match`], with confidence by
/// how near it is.
pub(super) fn pick_exact(
    reference: &UnresolvedRef,
    candidates: &[Node],
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let (target, guess) = match candidates {
        [] => return None,
        [only] if only.language == reference.language => {
            if receiver_was_dropped(reference.metadata.as_ref()) {
                (only, Guess::SoleOnUnknownReceiver)
            } else {
                (only, Guess::Sole)
            }
        }
        [only] => (only, Guess::SoleOtherLanguage),
        _ => {
            let best = find_best_match(reference, candidates, context)?;
            let near = compute_path_proximity(&reference.file_path, &best.file_path) >= 30;
            (best, if near { Guess::Near } else { Guess::Far })
        }
    };
    Some(ResolvedRef {
        original: reference.clone(),
        target_node_id: target.id.clone(),
        confidence: guess::confidence(reference.language, guess)?,
        resolved_by: ResolvedBy::ExactMatch,
    })
}
