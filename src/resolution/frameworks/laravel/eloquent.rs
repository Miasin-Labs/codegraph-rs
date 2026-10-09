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
//! (`record`). What the framework declares is data: the PHP type facts of
//! the loaded models (`analyze/rules/models`, `models import-laravel`).

use serde_json::Value;

use crate::analyze::rules::models::{FactRole, ModelDb, ModelLanguage, TypeFacts};
use crate::resolution::php_classes::{Lineage, find_method};
use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::Node;

/// The framework types the facts are about.
const MODEL: &str = "Illuminate\\Database\\Eloquent\\Model";
const BUILDER: &str = "Illuminate\\Database\\Eloquent\\Builder";
const COLLECTION: &str = "Illuminate\\Database\\Eloquent\\Collection";
const FACTORY: &str = "Illuminate\\Database\\Eloquent\\Factories\\Factory";
const RELATION: &str = "Illuminate\\Database\\Eloquent\\Relations\\Relation";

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

/// Eloquent as the loaded PHP type facts describe it; knows nothing when
/// models are off.
#[derive(Clone, Copy)]
pub(crate) struct Eloquent<'m> {
    facts: Option<&'m TypeFacts>,
}

impl<'m> Eloquent<'m> {
    pub(crate) fn of(context: &'m dyn ResolutionContext) -> Self {
        Self::from_models(context.models())
    }

    pub(crate) fn from_models(db: Option<&'m ModelDb>) -> Self {
        Eloquent {
            facts: db
                .and_then(|db| db.language(ModelLanguage::Php))
                .map(|models| &models.facts),
        }
    }

    fn returns(&self, ty: &str, method: &str) -> Option<&'m str> {
        self.facts?
            .member(ty, FactRole::Method, method)
            .map(|fact| fact.kind.as_str())
    }

    /// Whether `lineage`'s class is an Eloquent model: its chain reaches
    /// the framework's model base.
    pub(crate) fn is_model(&self, lineage: &Lineage) -> bool {
        let (Some(facts), Some(base)) = (self.facts, lineage.external_parent.as_deref()) else {
            return false;
        };
        facts.extends(base.trim_start_matches('\\'), MODEL)
    }

    /// What `m` returns when called on a query over a model (also a
    /// model's static `Model::m()`, which runs it on a new query).
    pub(crate) fn query_returns(&self, method: &str) -> Option<Returns> {
        shape(self.returns(BUILDER, method)?)
    }

    /// What `m` returns when called on one model record.
    pub(crate) fn record_returns(&self, method: &str) -> Option<Returns> {
        shape(self.returns(MODEL, method)?)
    }

    /// What `m` returns when called on a collection of models.
    pub(crate) fn collection_returns(&self, method: &str) -> Option<Returns> {
        shape(self.returns(COLLECTION, method)?)
    }

    pub(crate) fn factory_call(&self, method: &str) -> FactoryCall {
        match self.returns(FACTORY, method) {
            Some("model") => FactoryCall::Build,
            Some("collection") => FactoryCall::BuildMany,
            Some("counted") => FactoryCall::Count,
            _ => FactoryCall::Configure,
        }
    }

    /// Whether `Model::m()` hands out the model's factory.
    pub(crate) fn is_factory_method(&self, method: &str) -> bool {
        self.facts
            .is_some_and(|facts| facts.member(MODEL, FactRole::Factory, method).is_some())
    }

    /// The class name the framework gives `model`'s factory.
    pub(crate) fn factory_class_name(&self, model: &Node) -> Option<String> {
        let fact = self
            .facts?
            .of_type(MODEL)
            .find(|fact| fact.role == FactRole::Factory)?;
        Some(format!("\\{}", fact.kind.replace("{name}", &model.name)))
    }

    /// Whether `$this->name(..)` constructs a relation, and to many models.
    pub(crate) fn relation_constructor(&self, name: &str) -> Option<bool> {
        match self
            .facts?
            .member(MODEL, FactRole::Relation, name)?
            .kind
            .as_str()
        {
            "many" => Some(true),
            "one" => Some(false),
            _ => None,
        }
    }

    /// Whether `m` is a method a model forwards to Eloquent (its own, its
    /// builder's, a dynamic `where*`).
    pub(crate) fn is_forwarded(&self, method: &str) -> bool {
        self.returns(MODEL, method).is_some()
    }

    /// Whether `m` is a method relations declare (`attach`, `sync`, ...).
    pub(crate) fn is_relation_method(&self, method: &str) -> bool {
        self.returns(RELATION, method).is_some()
    }
}

fn shape(kind: &str) -> Option<Returns> {
    match kind {
        "builder" => Some(Returns::Query),
        "model" => Some(Returns::One),
        "collection" => Some(Returns::Many),
        _ => None,
    }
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
    let eloquent = Eloquent::of(context);
    if !eloquent.is_model(lineage) {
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
    eloquent
        .is_forwarded(method)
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
