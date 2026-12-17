//! Rust calls whose syntax decides what they can run.
//!
//! - A method call (`a.b().m()`, `self.m()`) runs a method: never a free
//!   fn, a field, or a local.
//! - A bare call (`f(..)`) runs a local closure or fn pointer, a free fn, or
//!   a tuple struct or tuple variant constructor: never a method or an
//!   associated fn, which need a receiver, `Self::`, or `Type::`.
//!
//! Extraction names `self.m()` and `m()` alike as a bare `m`, so the source
//! at the call site tells them apart. Beyond the kind of target, a bare call
//! resolves to nothing when its name is a local of the enclosing fn
//! ([`is_local_at_call`]), and it runs a std prelude value (`Ok(..)`,
//! `Some(..)`, `drop(..)`) unless the file brings a same-named project item
//! into scope. A tuple variant is callable bare only where a `use` brings it
//! into scope (`use Kind::*`, `use Kind::{Leaf}`).
//!
//! A method call on a dropped receiver resolves on the receiver's type when
//! the chain extraction recorded can be typed link by link (`self.field`,
//! `Type::new(..).build()`, `self.cache.borrow_mut()`; see
//! [`infer_rust_chain_type`]), and otherwise stays unresolved when std
//! defines a method of its name (see [`is_receiverless_std_method_call`]);
//! one a direct dependency defines reaches only a method of a type the file
//! names (see `dependency_names`).
//!
//! The same scope rules gate bare-named references ([`match_rust_reference`]):
//! an `impl`/derive/supertrait target must be a trait, and an enum variant is
//! reachable unqualified only through a `use`.

use super::dependency_names::FileText;
use super::exact::{guess_exact, pick_exact};
use super::receiver::{
    RustType,
    external_path,
    file_is_module,
    fn_local_uses,
    infer_rust_chain_type,
    is_deref_wrapper,
    is_local_at_call,
    self_field_receiver_type,
};
use super::rust_generics::is_generic_param;
use super::rust_method::match_typed_call;
use super::rust_path::{
    BareBinding,
    BuildCfg,
    bare_binding,
    block_scope_admits,
    keep_active,
    keep_built,
    node_active,
    same_crate,
};
use super::std_methods::{is_receiverless_dependency_method_call, is_receiverless_std_method_call};
use super::{UseBinding, UseLeaf};
use crate::resolution::line_index::Lines;
use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::{
    EdgeKind,
    Language,
    Node,
    NodeKind,
    dropped_receiver_text,
    is_fn_value,
    receiver_was_dropped,
};

/// Values the std prelude brings into every module that a bare call can
/// run: the `Option`/`Result` variants and the prelude fns.
const PRELUDE_VALUES: &[&str] = &[
    "Err",
    "None",
    "Ok",
    "Some",
    "align_of",
    "align_of_val",
    "drop",
    "size_of",
    "size_of_val",
];

/// The confidence of a method call resolved on its receiver's inferred type.
pub(super) const TYPED_CONFIDENCE: f64 = 0.9;

/// Types the std prelude brings into every module: a bare reference to one
/// names std's unless the file defines or imports a project namesake (as
/// `crate::error::Result` is).
pub(in crate::resolution::name_matcher) const PRELUDE_TYPES: &[&str] =
    &["Box", "Option", "Result", "String", "Vec"];

/// The traits the std prelude (2021/2024 editions) brings into every module.
pub(in crate::resolution::name_matcher) const PRELUDE_TRAITS: &[&str] = &[
    "AsMut",
    "AsRef",
    "Clone",
    "Copy",
    "Default",
    "DoubleEndedIterator",
    "Drop",
    "Eq",
    "ExactSizeIterator",
    "Extend",
    "Fn",
    "FnMut",
    "FnOnce",
    "From",
    "FromIterator",
    "Into",
    "IntoIterator",
    "Iterator",
    "Ord",
    "PartialEq",
    "PartialOrd",
    "Send",
    "Sized",
    "Sync",
    "ToOwned",
    "ToString",
    "TryFrom",
    "TryInto",
    "Unpin",
];

/// Crates whose `use` paths never name a project item.
const STD_CRATES: &[&str] = &["alloc", "core", "std"];

/// Decide a Rust call by its syntax: `Some(result)` is final, `None` leaves
/// the call to the other strategies.
pub(super) fn match_rust_call(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    let syntax = Syntax::of(reference, context)?;
    if syntax == Syntax::DroppedReceiver {
        // No project method has the name: nothing to type the chain for.
        let named = context.get_nodes_by_name(&reference.reference_name);
        if !named
            .iter()
            .any(|node| node.language == Language::Rust && node.kind == NodeKind::Method)
        {
            return Some(None);
        }
        // `self.graph.get(x)`, `self.cache.borrow_mut().clear()`: the
        // receiver's type, followed link by link, decides as for a typed
        // local.
        let typed = dropped_receiver_type(reference, context)
            .and_then(|ty| match_typed_call(&ty, &reference.reference_name, reference, context));
        if let Some(decided) = typed {
            return Some(decided);
        }
    }
    // `self.m()` runs `m` on the enclosing impl's type, as a typed local's
    // call does.
    if syntax == Syntax::OnSelf {
        // (`impl Schedule for Arc<Handle>` reaches `Handle`'s methods
        // through `Deref`, which `Self` = `Arc` does not say.)
        let typed = infer_rust_chain_type("self", reference, context)
            .filter(|ty| !is_deref_wrapper(&ty.name))
            .and_then(|ty| match_typed_call(&ty, &reference.reference_name, reference, context));
        if let Some(decided) = typed {
            return Some(decided);
        }
    }
    if is_receiverless_std_method_call(reference) {
        return Some(None);
    }
    let mut scope = FileScope::new(reference, context);
    // `f(..)` runs what its module binds `f` to, when a `use` or an item
    // of the module binds it (see `rust_path::bare`).
    if syntax == Syntax::Bare {
        match bare_binding(reference, context) {
            BareBinding::Item { node, imported } => {
                // The module tree bound the name to this variant: it is in scope, through
                // however many globs (`use super::prelude::*` re-exporting `Policy::Allow`).
                let bound_variant =
                    node.kind == NodeKind::EnumMember && node.language == Language::Rust;
                let runs = (bound_variant || syntax.admits(&node, &mut scope))
                    && !syntax.names_local(reference, context);
                return Some(runs.then(|| bound_to(reference, context, &node, imported)));
            }
            // `cfg` alternatives: one of them, as the name rules pick.
            BareBinding::Ambiguous(nodes) => {
                if syntax.names_local(reference, context) {
                    return Some(None);
                }
                let admitted: Vec<Node> = nodes
                    .into_iter()
                    .filter(|node| syntax.admits(node, &mut scope))
                    .collect();
                return Some(pick_alternative(reference, &admitted, context));
            }
            BareBinding::External | BareBinding::Unindexed => return Some(None),
            // A name passed as a value is in scope or names nothing: rustc binds it as it
            // binds any path, so no same-named fn elsewhere in the crate is a candidate.
            BareBinding::Unbound if is_fn_value(reference.metadata.as_ref()) => {
                return Some(None);
            }
            BareBinding::Unbound => {}
        }
    }
    // (After the module's own binding: an inline `mod tests`' `fn ptr`
    // shadows the file's `use core::ptr`.)
    if imports_from_another_crate(syntax, reference, context) {
        return Some(None);
    }
    // A dependency's method name reaches only types the file names.
    let file = is_receiverless_dependency_method_call(reference, context)
        .then(|| FileText::read(reference, context));
    let candidates: Vec<Node> = context
        .get_nodes_by_name(&reference.reference_name)
        .into_iter()
        .filter(|node| {
            syntax.admits(node, &mut scope)
                && in_scope(syntax, reference, context, node)
                && file
                    .as_ref()
                    .is_none_or(|file| file.names_owner_of(node, reference, context))
                // `self.inner.m()` inside `fn m` delegates to the field's
                // `m`: an untyped receiver is not taken for `self`.
                && !(syntax == Syntax::DroppedReceiver && node.id == reference.from_node_id)
        })
        .collect();
    if candidates.is_empty() || syntax.names_local(reference, context) {
        return Some(None);
    }
    let candidates = built_alternatives(reference, context, candidates, false);
    Some(guess_exact(reference, &candidates, context))
}

/// Whether a Rust call could run `target` given its syntax: always for a
/// call whose syntax says nothing (`recv.m`, `a::b`) or another language.
pub(crate) fn rust_call_admits(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    target: &Node,
) -> bool {
    let Some(syntax) = Syntax::of(reference, context) else {
        return true;
    };
    !is_receiverless_std_method_call(reference)
        && (syntax != Syntax::Bare || binding_admits(reference, context, target))
        && (!is_receiverless_dependency_method_call(reference, context)
            || FileText::read(reference, context).names_owner_of(target, reference, context))
        && syntax.admits(target, &mut FileScope::new(reference, context))
        && !syntax.names_local(reference, context)
}

/// Whether a name nothing binds could still mean `node` where it is
/// written: never an item declared in the body of a fn not holding the
/// reference, and for a bare name never another crate's item (a `use`
/// would have bound it).
fn in_scope(
    syntax: Syntax,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    node: &Node,
) -> bool {
    node.language != Language::Rust
        || (block_scope_admits(reference, context, node)
            && (syntax != Syntax::Bare
                || same_crate(context, &reference.file_path, &node.file_path)))
}

/// A bare `f(..)` whose name a `use` brings in from another crate (`use
/// axum::routing::get; get(handler)`) runs that crate's item, never a
/// project fn that happens to share the name.
fn imports_from_another_crate(
    syntax: Syntax,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> bool {
    syntax == Syntax::Bare
        && !reference.reference_name.contains("::")
        && external_path(&reference.reference_name, &reference.file_path, context).is_some()
}

/// `recv.m()` inside `fn m`, `recv` not `self`, resolved to that `m` by a
/// name rule rather than the receiver's type: a wrapper delegating to what
/// it wraps (`self.inner.poll_read()`), not recursion.
pub(super) fn guessed_self_recursion(reference: &UnresolvedRef, result: &ResolvedRef) -> bool {
    reference.language == Language::Rust
        && reference.reference_kind == EdgeKind::Calls
        && result.target_node_id == reference.from_node_id
        && !(result.resolved_by == ResolvedBy::InstanceMethod
            && result.confidence >= TYPED_CONFIDENCE)
        && reference
            .reference_name
            .rsplit_once('.')
            .is_some_and(|(receiver, _)| receiver != "self")
}

/// The type of the receiver a Rust method call dropped: its recorded text
/// followed link by link, else (no text recorded) a `self.field` read from
/// the call site.
pub(super) fn dropped_receiver_type(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<RustType> {
    dropped_receiver_text(reference.metadata.as_ref())
        .and_then(|receiver| infer_rust_chain_type(receiver, reference, context))
        .or_else(|| self_field_receiver_type(reference, context))
}

/// Decide a bare-named Rust reference whose role limits its target: an
/// `impl Trait for T`, derive or supertrait names a trait, and an enum
/// variant is visible unqualified only where a `use` brings it in (a bare
/// `String` or `Path` in a type is std's, not some `Value::String`).
/// `Some(result)` is final; `None` when no candidate is ruled out, leaving
/// the reference to the other strategies unchanged.
pub(super) fn match_rust_reference(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    if !is_role_gated_reference(reference) {
        return None;
    }
    // `include!(…)`, `vec![…]`: a macro, from the macro namespace alone.
    if invokes_macro(reference, context) {
        let macros: Vec<Node> = context
            .get_nodes_by_name_and_kind(&reference.reference_name, NodeKind::Macro)
            .into_iter()
            .filter(|node| node.language == Language::Rust)
            .collect();
        return Some(pick_exact(reference, &macros, context));
    }
    // A generic parameter (`R` in `impl<R: Read>`) shadows every item.
    if names_generic_param(reference, context) {
        return Some(None);
    }
    let mut scope = FileScope::new(reference, context);
    // A name its module binds (a `use`, an item) names that item alone.
    match bare_binding(reference, context) {
        BareBinding::Item { node, imported } => {
            let admitted = reference_admits(reference.reference_kind, &node, &mut scope);
            return Some(admitted.then(|| bound_to(reference, context, &node, imported)));
        }
        BareBinding::Ambiguous(nodes) => {
            let admitted: Vec<Node> = nodes
                .into_iter()
                .filter(|node| reference_admits(reference.reference_kind, node, &mut scope))
                .collect();
            return Some(pick_alternative(reference, &admitted, context));
        }
        BareBinding::External | BareBinding::Unindexed => return Some(None),
        BareBinding::Unbound => {}
    }
    let (admitted, ruled_out): (Vec<Node>, Vec<Node>) = context
        .get_nodes_by_name(&reference.reference_name)
        .into_iter()
        .partition(|node| {
            reference_admits(reference.reference_kind, node, &mut scope)
                && in_scope(Syntax::Bare, reference, context, node)
        });
    if ruled_out.is_empty() {
        return None;
    }
    if admitted.is_empty() {
        return Some(None);
    }
    let admitted = built_alternatives(reference, context, admitted, false);
    Some(pick_exact(reference, &admitted, context))
}

/// Whether a bare-named Rust reference could name `target` given its role:
/// always for other references and languages.
pub(crate) fn rust_reference_admits(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    target: &Node,
) -> bool {
    if is_role_gated_reference(reference) && invokes_macro(reference, context) {
        return target.kind == NodeKind::Macro;
    }
    !is_role_gated_reference(reference)
        || (!names_generic_param(reference, context)
            && binding_admits(reference, context, target)
            && reference_admits(
                reference.reference_kind,
                target,
                &mut FileScope::new(reference, context),
            ))
}

/// A reference written as a macro invocation: `name!` at its position.
fn invokes_macro(reference: &UnresolvedRef, context: &dyn ResolutionContext) -> bool {
    if reference.reference_kind != EdgeKind::References {
        return false;
    }
    let Some(source) = context.read_file_arc(&reference.file_path) else {
        return false;
    };
    let Some(index) = (reference.line as usize).checked_sub(1) else {
        return false;
    };
    let lines = Lines::of(&source);
    if index >= lines.len() {
        return false;
    }
    let line = lines.raw_text(index..index + 1);
    line.get(reference.column as usize..)
        .and_then(|at| strip_word(at, &reference.reference_name))
        .is_some_and(|rest| rest.trim_start().starts_with('!'))
}

/// A type reference naming a generic parameter of an enclosing item.
fn names_generic_param(reference: &UnresolvedRef, context: &dyn ResolutionContext) -> bool {
    reference.reference_kind == EdgeKind::References
        && is_generic_param(&reference.reference_name, reference, context)
}

/// Whether what the reference's module binds its bare name to allows
/// `target`: the bound item itself, or anything when nothing binds it.
fn binding_admits(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    target: &Node,
) -> bool {
    match bare_binding(reference, context) {
        BareBinding::Item { node, .. } => {
            node.id == target.id
                || (node.file_path == target.file_path
                    && node.qualified_name == target.qualified_name)
        }
        BareBinding::Ambiguous(nodes) => nodes.iter().any(|node| {
            node.id == target.id
                || (node.file_path == target.file_path
                    && node.qualified_name == target.qualified_name)
        }),
        BareBinding::External | BareBinding::Unindexed => false,
        // Nothing the module tree reads binds it: a `use` of another
        // crate's item still rules the project out.
        BareBinding::Unbound => !imports_from_another_crate(Syntax::Bare, reference, context),
    }
}

/// One of the `cfg` alternatives a module binds a name to, picked by the
/// name rules' nearness (and resolved by the `use`s, as an import).
fn pick_alternative(
    reference: &UnresolvedRef,
    alternatives: &[Node],
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    // The one the default build has, when a `cfg` rules the others out.
    let alternatives = built_alternatives(reference, context, alternatives.to_vec(), true);
    pick_exact(reference, &alternatives, context).map(|picked| ResolvedRef {
        resolved_by: ResolvedBy::Import,
        ..picked
    })
}

/// Of several `alternatives`, those the host build compiles (see
/// `rust_path::cfg`); with `by_features`, of those still tied, the ones
/// the crate's default features compile (distinct items a `use` could
/// mean — not `cfg` twins of one item, either of which stands for it). All
/// of them when the reference is itself in code the build leaves out (a
/// `#[cfg(loom)]` test calls the loom-only helper).
fn built_alternatives(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    alternatives: Vec<Node>,
    by_features: bool,
) -> Vec<Node> {
    if alternatives.len() < 2 {
        return alternatives;
    }
    let caller_built = context
        .get_node_by_id(&reference.from_node_id)
        .is_none_or(|caller| node_active(context, &caller) != Some(false));
    if !caller_built {
        return alternatives;
    }
    if by_features {
        keep_built(alternatives, |node| BuildCfg::of_node(context, node))
    } else {
        keep_active(alternatives, |node| node_active(context, node))
    }
}

/// The reference resolved to the item its module binds the name to.
/// Definitions that differ only by `cfg` (same file, qualified name and
/// kind) are one item; the name rules pick which of them stands for it.
fn bound_to(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    node: &Node,
    imported: bool,
) -> ResolvedRef {
    let twins: Vec<Node> = context
        .get_nodes_in_file_named(&node.file_path, &node.name)
        .into_iter()
        .filter(|twin| twin.qualified_name == node.qualified_name && twin.kind == node.kind)
        .collect();
    let twins = built_alternatives(reference, context, twins, false);
    let target = (twins.len() > 1)
        .then(|| pick_exact(reference, &twins, context))
        .flatten()
        .map_or_else(|| node.id.clone(), |picked| picked.target_node_id);
    ResolvedRef {
        original: reference.clone(),
        target_node_id: target,
        confidence: 0.95,
        resolved_by: if imported {
            ResolvedBy::Import
        } else {
            ResolvedBy::ExactMatch
        },
    }
}

fn is_role_gated_reference(reference: &UnresolvedRef) -> bool {
    reference.language == Language::Rust
        && matches!(
            reference.reference_kind,
            EdgeKind::References
                | EdgeKind::Implements
                | EdgeKind::Extends
                | EdgeKind::Instantiates
        )
        && is_identifier(&reference.reference_name)
}

fn reference_admits(kind: EdgeKind, node: &Node, scope: &mut FileScope<'_>) -> bool {
    match kind {
        EdgeKind::Implements | EdgeKind::Extends => {
            node.language == Language::Rust && node.kind == NodeKind::Trait
        }
        _ => {
            let visible = node.kind != NodeKind::EnumMember
                || (node.language == Language::Rust && scope.variant_in_scope(node));
            let prelude = PRELUDE_VALUES.contains(&node.name.as_str())
                || PRELUDE_TYPES.contains(&node.name.as_str());
            visible
                && !is_associated_item(node)
                && (!prelude || node.kind == NodeKind::EnumMember || scope.item_in_scope(node))
        }
    }
}

/// An impl's or trait's associated item (`UdpSocket::Error`, `Pool::MAX`,
/// `Type::m`): reachable through its owner (`Self::Error`, `T::Error`),
/// never by its bare name.
fn is_associated_item(node: &Node) -> bool {
    node.language == Language::Rust
        && matches!(
            node.kind,
            NodeKind::TypeAlias | NodeKind::Constant | NodeKind::Method
        )
        && node
            .qualified_name
            .rsplit_once("::")
            .is_some_and(|(owner, _)| {
                owner
                    .rsplit("::")
                    .next()
                    .is_some_and(|segment| segment.starts_with(|c: char| c.is_ascii_uppercase()))
            })
}

/// How a call spells its callee.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Syntax {
    /// `f(..)`.
    Bare,
    /// `self.m(..)`.
    OnSelf,
    /// `a.b().m(..)`, recorded as `m`.
    DroppedReceiver,
}

impl Syntax {
    /// The syntax of a Rust call recorded under a plain name, or of a name passed as a value
    /// (`map_err(db_error)`, read like a bare call's name); `None` for anything else, or when
    /// the call site cannot be read.
    fn of(reference: &UnresolvedRef, context: &dyn ResolutionContext) -> Option<Syntax> {
        let value = reference.reference_kind == EdgeKind::References
            && is_fn_value(reference.metadata.as_ref());
        if reference.language != Language::Rust
            || !(reference.reference_kind == EdgeKind::Calls || value)
        {
            return None;
        }
        if receiver_was_dropped(reference.metadata.as_ref()) {
            return Some(Syntax::DroppedReceiver);
        }
        let name = reference.reference_name.as_str();
        if !is_identifier(name) {
            return None;
        }
        let source = context.read_file_arc(&reference.file_path)?;
        // Every Rust call reference: an indexed line, not a split file.
        let index = (reference.line as usize).checked_sub(1)?;
        let lines = Lines::of(&source);
        let line = (index < lines.len()).then(|| lines.raw_text(index..index + 1))?;
        let at = line.get(reference.column as usize..)?;
        if strip_word(at, name).is_some() {
            return Some(Syntax::Bare);
        }
        // `self.m()`, or `self` ending the line before a `.m()` below it.
        let after_self = strip_word(at, "self")?.trim_start();
        (after_self.is_empty() || after_self.starts_with('.')).then_some(Syntax::OnSelf)
    }

    /// A call spelled this way can run `node`.
    fn admits(self, node: &Node, scope: &mut FileScope<'_>) -> bool {
        match self {
            Syntax::OnSelf | Syntax::DroppedReceiver => {
                node.language == Language::Rust && node.kind == NodeKind::Method
            }
            Syntax::Bare => {
                let callable = match node.kind {
                    // An `extern "C"` fn is called through its declaration in the `extern`
                    // block, a Rust item; never a C function of the same name.
                    NodeKind::Function => node.language == Language::Rust,
                    // A fn item nested in a method body is indexed as a
                    // method of the impl; it is callable bare where its
                    // enclosing fn's body is.
                    NodeKind::Method => {
                        node.language == Language::Rust && scope.nested_fn_in_scope(node)
                    }
                    NodeKind::Struct | NodeKind::Variable | NodeKind::Constant => {
                        node.language == Language::Rust
                    }
                    NodeKind::EnumMember => {
                        node.language == Language::Rust && scope.variant_in_scope(node)
                    }
                    _ => false,
                };
                callable
                    && (!PRELUDE_VALUES.contains(&node.name.as_str())
                        || node.kind == NodeKind::EnumMember
                        || scope.item_in_scope(node))
            }
        }
    }

    /// A bare call naming a local of the enclosing fn.
    fn names_local(self, reference: &UnresolvedRef, context: &dyn ResolutionContext) -> bool {
        self == Syntax::Bare && is_local_at_call(&reference.reference_name, reference, context)
    }
}

/// What is in scope at the call site: the referencing file's `use`
/// declarations (read on first need) and the fns holding the call.
struct FileScope<'a> {
    reference: &'a UnresolvedRef,
    context: &'a dyn ResolutionContext,
    leaves: Option<Vec<UseLeaf>>,
}

impl<'a> FileScope<'a> {
    fn new(reference: &'a UnresolvedRef, context: &'a dyn ResolutionContext) -> Self {
        FileScope {
            reference,
            context,
            leaves: None,
        }
    }

    /// `node` is a fn item nested in the body of a fn that also holds the
    /// call (`fn resolve() { fn helper() {} … helper() }`), which the index
    /// records as a method when the outer fn is one.
    fn nested_fn_in_scope(&mut self, node: &Node) -> bool {
        if node.file_path != self.reference.file_path {
            return false;
        }
        // The fns holding the call line, from the context's scope index.
        self.context
            .scopes_enclosing_line(&self.reference.file_path, self.reference.line)
            .into_iter()
            .any(|outer| {
                outer.language == Language::Rust
                    && matches!(outer.kind, NodeKind::Function | NodeKind::Method)
                    && outer.id != node.id
                    && outer.start_line < node.start_line
                    && node.end_line <= outer.end_line.max(outer.start_line)
            })
    }

    /// The file's `use` leaves not rooted in a std crate, those inside fn
    /// bodies included.
    fn leaves(&mut self) -> &[UseLeaf] {
        self.leaves.get_or_insert_with(|| {
            let file = &self.reference.file_path;
            let mut leaves: Vec<UseLeaf> = self
                .context
                .get_rust_use_leaves(file)
                .iter()
                .map(|found| found.leaf.clone())
                .collect();
            leaves.extend(
                fn_local_uses(file, self.context)
                    .iter()
                    .map(|local| local.leaf.clone()),
            );
            leaves.retain(|leaf| {
                leaf.path
                    .first()
                    .is_none_or(|root| !STD_CRATES.contains(&root.as_str()))
            });
            leaves
        })
    }

    /// The tuple variant `node` (`Kind::Leaf`) is in scope unqualified:
    /// `use …Kind::*` or `use …Kind::Leaf`.
    fn variant_in_scope(&mut self, node: &Node) -> bool {
        let Some((enum_path, variant)) = node.qualified_name.rsplit_once("::") else {
            return false;
        };
        let enum_name = enum_path.rsplit("::").next().unwrap_or(enum_path);
        self.leaves().iter().any(|leaf| {
            let mut path = leaf.path.iter().rev();
            match &leaf.binding {
                UseBinding::Glob => path.next().is_some_and(|last| last == enum_name),
                UseBinding::Name(bound) => {
                    bound == variant
                        && path.next().is_some_and(|last| last == variant)
                        && path.next().is_some_and(|owner| owner == enum_name)
                }
                UseBinding::Module(_) => false,
            }
        })
    }

    /// The fn or struct `node` is defined in the referencing file, or a `use`
    /// names it or glob-imports its module.
    fn item_in_scope(&mut self, node: &Node) -> bool {
        if node.file_path == self.reference.file_path {
            return true;
        }
        self.leaves().iter().any(|leaf| match &leaf.binding {
            UseBinding::Name(bound) => {
                *bound == node.name && leaf.path.last().is_some_and(|last| *last == node.name)
            }
            UseBinding::Glob => leaf
                .path
                .last()
                .is_some_and(|module| file_is_module(&node.file_path, module)),
            UseBinding::Module(_) => false,
        })
    }
}

/// `text` starts with the identifier `word`: the rest after it.
fn strip_word<'t>(text: &'t str, word: &str) -> Option<&'t str> {
    let rest = text.strip_prefix(word)?;
    let continues = rest
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    (!continues).then_some(rest)
}

fn is_identifier(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}
