//! Qualified-name matching strategy.

use super::exact::collapse_preprocessor_alternatives;
use super::receiver::in_workspace_crate;
use super::rust_path::same_crate;
use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::{Language, Node};

/// Try to resolve by qualified name
pub fn match_by_qualified_name(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    // Check if the reference name looks qualified (contains :: or .)
    if !reference.reference_name.contains("::") && !reference.reference_name.contains('.') {
        return None;
    }

    let mut candidates = context.get_nodes_by_qualified_name(&reference.reference_name);
    if reference.language == Language::Rust {
        candidates.retain(|candidate| rust_path_reaches(reference, candidate, context));
    }

    if candidates.len() == 1 {
        return Some(ResolvedRef {
            original: reference.clone(),
            target_node_id: candidates[0].id.clone(),
            confidence: 0.95,
            resolved_by: ResolvedBy::QualifiedName,
        });
    }

    // Try partial qualified name match
    let parts: Vec<&str> = reference.reference_name.split([':', '.']).collect();
    let last_name = parts.last().filter(|s| !s.is_empty())?;
    let mut partial_candidates: Vec<Node> = context
        .get_nodes_by_name(last_name)
        .into_iter()
        .filter(|candidate| {
            ends_at_name_boundary(&candidate.qualified_name, &reference.reference_name)
                && (reference.language != Language::Rust
                    || rust_path_reaches(reference, candidate, context))
        })
        .collect();
    // `sandbox::f` written under `#if`/`#else` twice is one function.
    collapse_preprocessor_alternatives(&mut partial_candidates);
    // `APFloat::IEEEdouble()` names a static method `APFloat` inherits from `APFloatBase`.
    if partial_candidates.is_empty()
        && matches!(reference.language, Language::C | Language::Cpp)
        && let Some((owner, method)) = reference.reference_name.rsplit_once("::")
    {
        let owner = owner.rsplit("::").next().unwrap_or(owner);
        return super::receiver::resolve_method_on_type(
            owner,
            method,
            reference,
            context,
            0.85,
            ResolvedBy::QualifiedName,
            None,
        );
    }
    let mut matches: Vec<&Node> = partial_candidates.iter().collect();
    // `Type::m(self)` inside a trait impl's `m` delegates to the inherent
    // `Type::m` it shares a name with: the caller is not its own target
    // while another `Type::m` exists.
    if reference.language == Language::Rust
        && matches.len() > 1
        && matches
            .iter()
            .any(|candidate| candidate.id != reference.from_node_id)
    {
        matches.retain(|candidate| candidate.id != reference.from_node_id);
    }
    one_candidate(&matches, reference).map(|candidate| ResolvedRef {
        original: reference.clone(),
        target_node_id: candidate.id.clone(),
        confidence: 0.85,
        resolved_by: ResolvedBy::QualifiedName,
    })
}

/// A Rust path names an item of the caller's own crate or of a crate of the workspace (a type
/// imported from another member: `ConstraintCategory::CallArgument`); never a namesake a crate
/// outside it declares (`libc::printf` is the `libc` crate's, not a `tests/ui` file's own
/// `mod libc`).
fn rust_path_reaches(
    reference: &UnresolvedRef,
    candidate: &Node,
    context: &dyn ResolutionContext,
) -> bool {
    let directory = |file: &str| file.rsplit_once('/').map_or("", |(dir, _)| dir).to_string();
    same_crate(context, &reference.file_path, &candidate.file_path)
        || in_workspace_crate(&candidate.file_path, context).unwrap_or(true)
        // A crate outside the workspace whose root the module tree does not know (cranelift's
        // `build_system/main.rs`): its own directory.
        || (in_workspace_crate(&reference.file_path, context) != Some(true)
            && directory(&reference.file_path) == directory(&candidate.file_path))
}

/// The single match, or the single one in the referencing file. Several
/// same-named definitions elsewhere (a test `Ctx::new` in two modules) are
/// left to the strategies that can weigh imports and scope, rather than
/// resolved to whichever came first.
fn one_candidate<'a>(matches: &[&'a Node], reference: &UnresolvedRef) -> Option<&'a Node> {
    if let [only] = matches {
        return Some(only);
    }
    let mut local = matches
        .iter()
        .filter(|candidate| candidate.file_path == reference.file_path);
    match (local.next(), local.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    }
}

/// `qualified` ends with the whole path `suffix`: equal, or the suffix starts
/// right after a path separator. A raw `ends_with` let `Value::from` match
/// `TomlValue::from` and `Map::new` match `OrderedNodeMap::new`.
fn ends_at_name_boundary(qualified: &str, suffix: &str) -> bool {
    qualified
        .strip_suffix(suffix)
        .is_some_and(|head| head.is_empty() || head.ends_with([':', '.', '/', '\\']))
}
