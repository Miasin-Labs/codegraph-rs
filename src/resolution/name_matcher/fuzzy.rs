//! Fuzzy fallback matching strategy.

use super::guess::{self, Guess};
use crate::resolution::call_target;
use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::{Node, NodeKind};

/// Fuzzy match - last resort with lower confidence
pub fn match_fuzzy(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let lower_name = reference.reference_name.to_lowercase();

    // Use pre-built lowercase index for O(1) lookup instead of scanning all nodes
    let candidates = context.get_nodes_by_lower_name(&lower_name);

    // Callable kinds named in another case only: the exact name was the
    // exact-name strategy's to take or leave.
    let callable_candidates: Vec<&Node> = candidates
        .iter()
        .filter(|n| {
            n.name != reference.reference_name
                && (n.kind == NodeKind::Function
                    || n.kind == NodeKind::Method
                    || n.kind == NodeKind::Class)
                && call_target::admits(reference, n, ResolvedBy::Fuzzy)
                && call_target::cpp_bare_call_reaches(reference, context, n)
        })
        .collect();

    // Prefer same-language matches
    let same_language_candidates: Vec<&Node> = callable_candidates
        .iter()
        .filter(|n| n.language == reference.language)
        .copied()
        .collect();
    let final_candidates: &[&Node] = if !same_language_candidates.is_empty() {
        &same_language_candidates
    } else {
        &callable_candidates
    };

    let [only] = final_candidates else {
        return None;
    };
    let guess = if only.language == reference.language {
        Guess::OtherCase
    } else {
        Guess::OtherCaseOtherLanguage
    };
    Some(ResolvedRef {
        original: reference.clone(),
        target_node_id: only.id.clone(),
        confidence: guess::confidence(reference.language, guess)?,
        resolved_by: ResolvedBy::Fuzzy,
    })
}
