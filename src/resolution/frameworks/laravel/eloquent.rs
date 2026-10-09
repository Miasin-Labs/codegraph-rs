//! Eloquent's dynamic calls. `Model::m()` with no `m` declared on the
//! model reaches `Model::__callStatic`, which runs `m` on a new instance;
//! `__call` forwards what the model lacks to its query builder, whose own
//! `__call` applies a local scope (`scopeM`) or forwards to the base query
//! builder (where `whereEmail(..)` is a dynamic `where`). Such a call is a
//! `calls` edge to the model class (`dispatch: eloquent`), so the model's
//! callers list every `Contact::find(..)`; a local scope is a call of the
//! scope method. The edge says which method ran (`eloquentMethod`) and over
//! what (`eloquentScope`): the whole table (`model`), the records of a
//! parent's relation (`relation`), a query narrowed by local scopes
//! (`local-scope`, named in `eloquentScopes`), or one loaded record
//! (`record`). What the framework declares is the data in `eloquent_api`.

use serde_json::Value;

use super::eloquent_api::{
    COLLECTION_ITEM_METHODS,
    COLLECTION_METHODS,
    FACTORY_BUILD_MANY_METHODS,
    FACTORY_BUILD_METHODS,
    FACTORY_COUNT_METHODS,
    FACTORY_METHOD,
    FACTORY_NAMESPACE,
    FIND_METHODS,
    FORWARDED_METHODS,
    LIST_METHODS,
    MODEL_BASES,
    QUERY_METHODS,
    RECORD_METHODS,
    RELATION_METHODS,
    TO_MANY_RELATIONS,
    TO_ONE_RELATIONS,
};
use crate::resolution::php_classes::{Lineage, find_method};
use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::Node;

/// What an Eloquent method hands back, relative to the model it runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Returns {
    /// A query builder (or relation) over the model.
    Query,
    /// One model.
    One,
    /// A collection of models.
    Many,
}

/// What an Eloquent call runs over; see the module docs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Over {
    Model,
    Relation,
    LocalScope,
    Record,
}

impl Over {
    fn as_str(self) -> &'static str {
        match self {
            Over::Model => "model",
            Over::Relation => "relation",
            Over::LocalScope => "local-scope",
            Over::Record => "record",
        }
    }
}

fn listed(list: &[&str], method: &str) -> bool {
    list.binary_search(&method).is_ok()
}

/// Whether `lineage`'s class is an Eloquent model: its chain reaches a
/// framework model base.
pub(crate) fn is_model(lineage: &Lineage) -> bool {
    lineage.external_parent.as_deref().is_some_and(|base| {
        MODEL_BASES
            .iter()
            .any(|model| model.eq_ignore_ascii_case(base.trim_start_matches('\\')))
    })
}

/// What `m` returns when called on a query over a model (also a model's
/// static `Model::m()`, which runs it on a new query).
pub(crate) fn query_returns(method: &str) -> Option<Returns> {
    if method.starts_with("where") || method.starts_with("orWhere") || listed(QUERY_METHODS, method)
    {
        Some(Returns::Query)
    } else if listed(FIND_METHODS, method) {
        Some(Returns::One)
    } else if listed(LIST_METHODS, method) {
        Some(Returns::Many)
    } else {
        None
    }
}

/// What `m` returns when called on one model record.
pub(crate) fn record_returns(method: &str) -> Option<Returns> {
    if listed(RECORD_METHODS, method) {
        Some(Returns::One)
    } else {
        query_returns(method)
    }
}

/// What `m` returns when called on a collection of models.
pub(crate) fn collection_returns(method: &str) -> Option<Returns> {
    if listed(COLLECTION_ITEM_METHODS, method) {
        Some(Returns::One)
    } else if listed(COLLECTION_METHODS, method) {
        Some(Returns::Many)
    } else {
        None
    }
}

/// What a call on a model factory does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FactoryCall {
    /// Builds the model, or a collection of them after `count(n)`.
    Build,
    /// Builds a collection of models.
    BuildMany,
    /// Makes it build several models.
    Count,
    /// Anything else hands the factory back (states, `for`, `has`, ...).
    Configure,
}

/// Whether `Model::m()` hands out the model's factory.
pub(crate) fn is_factory_method(method: &str) -> bool {
    method == FACTORY_METHOD
}

/// The class name `HasFactory` gives `model`'s factory.
pub(crate) fn factory_class_name(model: &Node) -> String {
    format!("\\{FACTORY_NAMESPACE}\\{}Factory", model.name)
}

pub(crate) fn factory_call(method: &str) -> FactoryCall {
    if FACTORY_BUILD_METHODS.contains(&method) {
        FactoryCall::Build
    } else if FACTORY_BUILD_MANY_METHODS.contains(&method) {
        FactoryCall::BuildMany
    } else if FACTORY_COUNT_METHODS.contains(&method) {
        FactoryCall::Count
    } else {
        FactoryCall::Configure
    }
}

/// Whether `$this->name(..)` constructs a relation, and to many models.
pub(crate) fn relation_constructor(name: &str) -> Option<bool> {
    if listed(TO_MANY_RELATIONS, name) {
        Some(true)
    } else if listed(TO_ONE_RELATIONS, name) {
        Some(false)
    } else {
        None
    }
}

/// Whether `m` is a method a model forwards to Eloquent (its own, its
/// builder's, a dynamic `where*`).
pub(crate) fn is_forwarded(method: &str) -> bool {
    method.starts_with("where")
        || method.starts_with("orWhere")
        || listed(FORWARDED_METHODS, method)
}

/// Whether `m` is a method only relations declare (`attach`, `sync`, ...).
pub(crate) fn is_relation_method(method: &str) -> bool {
    listed(RELATION_METHODS, method)
}

/// The local scope `m` of the model: `scopeM`.
pub(crate) fn local_scope(
    lineage: &Lineage,
    method: &str,
    context: &dyn ResolutionContext,
) -> Option<Node> {
    find_method(lineage, &format!("scope{}", upper_first(method)), context)
}

/// The `calls` edge of an Eloquent call of `method` landing on `target`
/// (the model class, or its local scope).
pub(crate) fn edge(
    reference: &UnresolvedRef,
    target: &Node,
    method: &str,
    over: Over,
    scopes: &[String],
) -> ResolvedRef {
    let mut original = reference.clone();
    let metadata = original.metadata.get_or_insert_with(Default::default);
    metadata.insert("dispatch".to_string(), Value::from("eloquent"));
    metadata.insert("eloquentMethod".to_string(), Value::from(method));
    metadata.insert("eloquentScope".to_string(), Value::from(over.as_str()));
    if !scopes.is_empty() {
        metadata.insert("eloquentScopes".to_string(), Value::from(scopes.to_vec()));
    }
    ResolvedRef {
        original,
        target_node_id: target.id.clone(),
        confidence: 0.9,
        resolved_by: ResolvedBy::Framework,
    }
}

/// `Model::m()` with `m` undeclared on the model's `lineage`.
pub(super) fn resolve_model_call(
    reference: &UnresolvedRef,
    method: &str,
    lineage: &Lineage,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if !is_model(lineage) {
        return None;
    }
    if let Some(scope) = local_scope(lineage, method, context) {
        return Some(edge(
            reference,
            &scope,
            method,
            Over::LocalScope,
            &[method.to_string()],
        ));
    }
    is_forwarded(method)
        .then(|| lineage.members.first())
        .flatten()
        .map(|model| edge(reference, model, method, Over::Model, &[]))
}

fn upper_first(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::super::eloquent_api::*;

    #[test]
    fn method_lists_are_sorted_for_binary_search() {
        for list in [
            FORWARDED_METHODS,
            QUERY_METHODS,
            FIND_METHODS,
            LIST_METHODS,
            RECORD_METHODS,
            RELATION_METHODS,
            TO_ONE_RELATIONS,
            TO_MANY_RELATIONS,
            COLLECTION_ITEM_METHODS,
            COLLECTION_METHODS,
        ] {
            assert!(list.windows(2).all(|pair| pair[0] < pair[1]), "{list:?}");
        }
    }
}
