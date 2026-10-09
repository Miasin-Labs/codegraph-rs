//! Name Matcher
//!
//! Handles symbol name matching for reference resolution.
//! Ported from `src/resolution/name-matcher.ts`.
//!
//! Retrieval-quality-critical: the scoring weights, thresholds, and
//! tiebreaks in child strategies are ported EXACTLY from the TS source — do
//! not tweak without re-validating retrieval.

mod arkui;
mod chains;
mod constructed;
mod dependency_names;
mod exact;
pub(crate) mod external;
mod file;
mod fuzzy;
mod method;
mod qualified;
mod razor;
mod receiver;
mod rust_call;
mod rust_generics;
mod rust_method;
mod rust_path;
mod std_method_names;
mod std_methods;
mod support;

#[cfg(test)]
mod tests;

use exact::match_by_exact_name_ranked as exact_ranked;
pub use exact::{match_by_exact_name, match_by_exact_name_ranked};
pub use file::match_by_file_path;
use file::match_by_file_path as file_path;
use fuzzy::match_fuzzy_hinted as fuzzy_hinted;
pub use fuzzy::{match_fuzzy, match_fuzzy_hinted};
use method::match_method_call_hinted as method_hinted;
#[cfg(feature = "gpu")]
pub(crate) use method::{capitalize_first_shared, split_method_call};
pub use method::{match_method_call, match_method_call_hinted};
pub use qualified::match_by_qualified_name;
use qualified::match_by_qualified_name as qualified_name;
pub(crate) use receiver::{infer_receiver_type_from_declaration, resolve_method_on_type};
pub(crate) use rust_call::{rust_call_admits, rust_reference_admits};
pub use rust_path::{
    LocalUse,
    RustUse,
    UseBinding,
    UseLeaf,
    UseVisibility,
    match_rust_path,
    parse_use_leaves,
    rust_fn_local_uses,
    rust_use_leaves,
};

use crate::resolution::call_target;
use crate::resolution::php_classes::{self, StaticCall};
use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::Node;

/// Match all strategies in order of confidence
pub fn match_reference(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    match_reference_ranked(reference, context, None)
}

/// `match_reference` with an optional GPU-precomputed exact-name ranking
/// (consulted only by strategy 3 — earlier strategies are unaffected).
pub fn match_reference_ranked(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    ranked: Option<Option<&Node>>,
) -> Option<ResolvedRef> {
    match_reference_hinted(reference, context, ranked, None)
}

/// Full hint surface: `ranked` feeds strategy 3 (exact-name), `s12` feeds
/// the method-call strategies 1+2.
pub fn match_reference_hinted(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    ranked: Option<Option<&Node>>,
    s12: Option<Option<(&Node, bool)>>,
) -> Option<ResolvedRef> {
    match_reference_full_hints(reference, context, ranked, s12, None)
}

/// Full hint surface incl. the strategy-4 fuzzy verdict.
pub fn match_reference_full_hints(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    ranked: Option<Option<&Node>>,
    s12: Option<Option<(&Node, bool)>>,
    fuzzy: Option<Option<(&Node, bool)>>,
) -> Option<ResolvedRef> {
    // Try strategies in order of confidence

    // Rust `f()`, `self.m()`, `a.b().m()`: the syntax limits what the call
    // can run, and a std method on a dropped receiver is never guessed at
    // (see `rust_call`).
    if let Some(decided) = rust_call::match_rust_call(reference, context) {
        return decided;
    }
    // Rust `impl Eq for T`, `x: String`: the role limits the target kind (a
    // trait; an enum variant only when a `use` brings it into scope).
    if let Some(decided) = rust_call::match_rust_reference(reference, context) {
        return decided;
    }

    // ArkUI attributes never fall through to ordinary name matching: common
    // framework names such as `.width` would otherwise manufacture edges to
    // arbitrary same-named symbols.
    if reference.language == crate::types::Language::Arkts
        && reference.reference_name.starts_with('.')
    {
        return arkui::match_attribute_helper(reference, context);
    }

    // PHP `Class::m()`: the method of that project class or of what it
    // inherits, never a namesake on another class.
    if let Some(call) = php_classes::static_call(reference, context) {
        let StaticCall::Method(method) = call else {
            return None;
        };
        return Some(ResolvedRef {
            original: reference.clone(),
            target_node_id: method.id,
            confidence: 0.95,
            resolved_by: ResolvedBy::QualifiedName,
        });
    }
    // PHP `$x->m()`: the method of the receiver's type, when it can be typed.
    if let Some(decided) = receiver::match_php_instance_call(reference, context) {
        return decided;
    }

    let admitted = |result: Option<ResolvedRef>| {
        result.filter(|r| call_target::admits_resolved(reference, context, r))
    };

    if let Some(result) = admitted(razor::match_via_using(reference, context)) {
        return Some(result);
    }

    // 0. File path match (e.g., "snippets/drawer-menu.liquid" → file node)
    if let Some(result) = admitted(file_path(reference, context)) {
        return Some(result);
    }

    // 1a. Rust `crate::`/`self::`/`super::`/`Self::` paths, resolved against
    // the crate/module layout (qualified names do not carry module paths).
    if let Some(result) = admitted(match_rust_path(reference, context)) {
        return Some(result);
    }

    // 1. Qualified name match (highest confidence). A Rust `Type::m` whose
    // `Type` is another crate's never names a same-named project type's.
    if reference.language == crate::types::Language::Rust {
        if let Some(decided) = rust_method::match_foreign_type_path(reference, context) {
            return decided;
        }
    }
    if let Some(result) = admitted(qualified_name(reference, context)) {
        return Some(result);
    }

    // 1a'. A method of an object constructed in place: `new X().m()` runs
    // `X::m`.
    if let Some(result) = admitted(constructed::match_constructed_call(reference, context)) {
        return Some(result);
    }

    // 1b. Receiver is itself a call (`Factory.create().run`). Resolve the
    // inner call's recorded return type, then validate the outer method on it.
    if let Some(result) = admitted(chains::match_call_chain(reference, context)) {
        return Some(result);
    }

    // 2. Method call pattern
    if let Some(result) = admitted(method_hinted(reference, context, s12)) {
        if !rust_call::guessed_self_recursion(reference, &result) {
            return Some(result);
        }
    }

    // 3. Exact name match
    if let Some(result) = exact_ranked(reference, context, ranked) {
        return Some(result);
    }

    // 4. Fuzzy match (lowest confidence)
    if let Some(result) = fuzzy_hinted(reference, context, fuzzy) {
        return Some(result);
    }

    None
}
