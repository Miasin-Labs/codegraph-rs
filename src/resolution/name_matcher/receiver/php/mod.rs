//! PHP instance calls resolved on the receiver's type, the way a
//! decompiler propagates types to resolve indirect calls. The receiver a
//! reference carries (`this->contact->tasks()`) is read as a chain; its
//! head is typed from `$this`, a parameter's or property's declared type
//! (hints, promoted constructor parameters, `@var`/`@param`/`@property`
//! docblocks), an assignment (`new X`, `X::find(..)`, `$y->m()`) or a
//! `foreach`; each link then by a project method's declared return type
//! (`static`/`self` = the receiver), a property's type, or Eloquent's
//! rules (`frameworks/laravel/eloquent.rs`): a model's builder methods
//! return a query over it, a relation method a query over the related
//! model, a magic relation property the related model or a list of it. A
//! typed receiver runs its class's method (lineage order), or the
//! Eloquent call it forwards; nothing else is guessed. An untyped one is
//! left to the name rules.

mod access;
mod chain;
mod facts;

pub(crate) use access::match_access;
use chain::{Chain, Head, Link};
use facts::{Binding, FileTypes, Member, ScopeKind, Written, file_types};

use crate::resolution::frameworks::laravel::auth::{
    is_auth_facade,
    is_request,
    is_request_class,
    user_model,
};
use crate::resolution::frameworks::laravel::eloquent::{
    self,
    Eloquent,
    FactoryCall,
    Over,
    Returns,
    local_scope,
};
use crate::resolution::php_classes::{
    class_named,
    enclosing_class,
    find_declared,
    find_method,
    lineage,
    qualified_name,
};
use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::{EdgeKind, Language, Node, NodeKind, is_php_function_call};

/// How many bindings, assignments and calls a type is followed through.
const MAX_DEPTH: u8 = 8;

#[derive(Clone, Debug)]
enum PhpType {
    /// An instance of a project class.
    Object(Node),
    /// An Eloquent query (or relation) over `model`, narrowed by `scopes`.
    Query {
        model: Node,
        relation: bool,
        scopes: Vec<String>,
    },
    /// A collection of `model`s.
    Many(Node),
    /// The model's factory; `many` after `count(n)`.
    Factory { model: Node, many: bool },
    /// Laravel's auth guard (`auth()`, the `Auth` facade).
    Guard,
    /// Laravel's current request.
    Request,
}

/// What a variable name stands for in a scope.
enum Found {
    Param(Written),
    /// The query a local scope `scopeX($query)` is handed, in the method
    /// starting at the line.
    ScopeQuery(u32),
    Bound(u32, Binding),
}

/// Where an expression is written.
#[derive(Clone, Copy)]
struct At<'a> {
    file: &'a str,
    line: u32,
}

/// What a PHP `recv.m` call runs when its receiver's type is known
/// (`Some(None)`: known, and nothing in the project runs); `None` when the
/// receiver cannot be typed.
pub(in crate::resolution::name_matcher) fn match_instance_call(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    if reference.language != Language::Php || reference.reference_kind != EdgeKind::Calls {
        return None;
    }
    // `$this->m()` reaches resolution as `m`, unlike a function call `m()`.
    let (receiver, method) = match reference.reference_name.rsplit_once('.') {
        Some(split) => split,
        None if !is_php_function_call(reference.metadata.as_ref()) => {
            ("$this", reference.reference_name.as_str())
        }
        None => return None,
    };
    if !is_identifier(method) {
        return None;
    }
    let chain = chain::parse(receiver)?;
    let infer = Infer {
        context,
        eloquent: Eloquent::of(context),
    };
    let at = At {
        file: &reference.file_path,
        line: reference.line,
    };
    let receiver = infer.chain(&chain, at, 0)?;
    // In a trait `$this` is whichever class uses it, with that class's
    // other traits and parents.
    let in_trait = matches!(&receiver, PhpType::Object(class) if class.kind == NodeKind::Trait);
    // A record reached by a call (`Contact::find($id)->update(..)`) shares
    // the chain's edge identity with that lookup, which must keep it.
    let loaded = matches!(chain.head, Head::This | Head::Var(_))
        && chain
            .links
            .iter()
            .all(|link| matches!(link, Link::Property(_)));
    match infer.call(receiver, method, loaded, reference) {
        None if in_trait => None,
        decided => Some(decided),
    }
}

struct Infer<'c> {
    context: &'c dyn ResolutionContext,
    eloquent: Eloquent<'c>,
}

impl Infer<'_> {
    fn chain(&self, chain: &Chain<'_>, at: At<'_>, depth: u8) -> Option<PhpType> {
        if depth > MAX_DEPTH {
            return None;
        }
        let ty = match chain.head {
            Head::This => PhpType::Object(enclosing_class(at.file, at.line, self.context)?),
            Head::Var(name) => self.variable(name, at, depth)?,
            Head::Static { class, method } => {
                match class_named(class, at.file, at.line, self.context) {
                    Some(class) => self.static_call(class, method)?,
                    None if is_auth_facade(&qualified_name(
                        class,
                        at.file,
                        at.line,
                        self.context,
                    )) =>
                    {
                        self.returns(&PhpType::Guard, method)?
                    }
                    None => return None,
                }
            }
            Head::New(class) => {
                PhpType::Object(class_named(class, at.file, at.line, self.context)?)
            }
            Head::Function("auth") => PhpType::Guard,
            Head::Function("request") => PhpType::Request,
            Head::Function(_) => return None,
        };
        self.links(ty, &chain.links, depth)
    }

    fn links(&self, mut ty: PhpType, links: &[Link<'_>], depth: u8) -> Option<PhpType> {
        for link in links {
            ty = match *link {
                Link::Property(name) => self.property(&ty, name, depth)?,
                Link::Call(name) => self.returns(&ty, name)?,
            };
        }
        Some(ty)
    }

    fn with_types<T>(&self, file: &str, read: impl FnOnce(&FileTypes) -> Option<T>) -> Option<T> {
        let types = file_types(file, self.context);
        read(types.downcast_ref::<FileTypes>()?)
    }

    /// `$name` at `at`: its latest binding before that line in the
    /// innermost scope that has one, else its parameter type. A closure
    /// sees the enclosing scope's names it `use`s, an arrow function all
    /// of them, as they were where it was written.
    fn variable(&self, name: &str, at: At<'_>, depth: u8) -> Option<PhpType> {
        let found = self.with_types(at.file, |types| {
            let mut found = Vec::new();
            let mut line = at.line;
            for scope in types.scopes_at(at.line) {
                if let Some(bindings) = scope.bindings.get(name) {
                    found.extend(
                        bindings
                            .iter()
                            .rev()
                            .filter(|(bound_at, _)| *bound_at < line)
                            .map(|(bound_at, binding)| Found::Bound(*bound_at, binding.clone())),
                    );
                }
                let scope_query = scope.first_param.as_deref() == Some(name)
                    && scope
                        .name
                        .as_deref()
                        .is_some_and(|method| method.len() > 5 && method.starts_with("scope"));
                if scope_query {
                    found.push(Found::ScopeQuery(scope.start));
                    break;
                }
                if let Some(written) = scope.params.get(name) {
                    found.push(Found::Param(written.clone()));
                    break;
                }
                match scope.kind {
                    ScopeKind::Function => break,
                    ScopeKind::Closure if !scope.uses.iter().any(|used| used == name) => break,
                    ScopeKind::Closure | ScopeKind::Arrow => line = scope.start,
                }
            }
            Some(found)
        })?;
        let mut applied = Vec::new();
        let mut base = None;
        for found in found {
            match found {
                Found::Bound(_, Binding::Applied(value)) => applied.push(value),
                found => {
                    base = Some(found);
                    break;
                }
            }
        }
        let mut ty = match base? {
            Found::Param(written) => self.written(&written, at.file, None)?,
            Found::ScopeQuery(line) => {
                let model = enclosing_class(at.file, line, self.context)?;
                if !self
                    .eloquent
                    .is_model(&lineage(model.clone(), self.context))
                {
                    return None;
                }
                PhpType::Query {
                    model,
                    relation: false,
                    scopes: Vec::new(),
                }
            }
            Found::Bound(line, binding) => {
                let at = At {
                    file: at.file,
                    line,
                };
                match binding {
                    Binding::Assigned(value) => {
                        self.chain(&chain::parse(&value)?, at, depth + 1)?
                    }
                    Binding::Each(value) => {
                        match self.chain(&chain::parse(&value)?, at, depth + 1)? {
                            PhpType::Many(model) => PhpType::Object(model),
                            _ => return None,
                        }
                    }
                    Binding::Declared(written) => self.written(&written, at.file, None)?,
                    Binding::Applied(_) => return None,
                }
            }
        };
        // A statement on a query builder narrows it in place; one on
        // anything else leaves the variable as it was.
        for value in applied.iter().rev() {
            if !matches!(ty, PhpType::Query { .. }) {
                break;
            }
            let narrowed =
                chain::parse(value).and_then(|chain| self.links(ty.clone(), &chain.links, depth));
            if let Some(query @ PhpType::Query { .. }) = narrowed {
                ty = query;
            }
        }
        Some(ty)
    }

    /// The one project type `written` (in `file`) names; `static`/`self`/
    /// `$this` are `receiver`, else the class enclosing the line.
    fn written(&self, written: &Written, file: &str, receiver: Option<&Node>) -> Option<PhpType> {
        let mut found: Option<PhpType> = None;
        for member in &written.members {
            let ty = match member {
                Member::Class(name) if matches!(name.as_str(), "static" | "self" | "$this") => {
                    match receiver {
                        Some(receiver) => Some(PhpType::Object(receiver.clone())),
                        None => {
                            enclosing_class(file, written.line, self.context).map(PhpType::Object)
                        }
                    }
                }
                Member::Class(name) => match class_named(name, file, written.line, self.context) {
                    Some(class) => Some(PhpType::Object(class)),
                    None => {
                        is_request_class(&qualified_name(name, file, written.line, self.context))
                            .then_some(PhpType::Request)
                    }
                },
                Member::Each(name) => {
                    class_named(name, file, written.line, self.context).map(PhpType::Many)
                }
            };
            let Some(ty) = ty else {
                continue;
            };
            if found.is_some() {
                return None;
            }
            found = Some(ty);
        }
        found
    }

    /// `Class::m(..)` on a project class.
    fn static_call(&self, class: Node, method: &str) -> Option<PhpType> {
        let lineage = lineage(class.clone(), self.context);
        if let Some(found) = find_declared(&lineage, method, self.context) {
            return self.method_returns(&found, &class);
        }
        if !self.eloquent.is_model(&lineage) {
            return None;
        }
        if self.eloquent.is_factory_method(method) {
            return Some(PhpType::Factory {
                model: class,
                many: false,
            });
        }
        if local_scope(&lineage, method, self.context).is_some() {
            return Some(PhpType::Query {
                model: class,
                relation: false,
                scopes: vec![method.to_string()],
            });
        }
        Some(of_model(self.eloquent.record_returns(method)?, class))
    }

    /// What project method `method` returns when called on `receiver`.
    fn method_returns(&self, method: &Node, receiver: &Node) -> Option<PhpType> {
        let (owner, name) = method.qualified_name.rsplit_once("::")?;
        let owner = owner.rsplit("::").next().unwrap_or(owner);
        let (relation, returns) = self.with_types(&method.file_path, |types| {
            let facts = types.classes.get(owner)?.methods.get(name)?;
            Some((facts.relation.clone(), facts.returns.clone()))
        })?;
        if let Some(relation) = relation {
            let Some(PhpType::Object(related)) =
                self.written(&relation.related, &method.file_path, None)
            else {
                return None;
            };
            return Some(PhpType::Query {
                model: related,
                relation: true,
                scopes: Vec::new(),
            });
        }
        self.written(&returns?, &method.file_path, Some(receiver))
    }

    /// The type of `->name` on `ty`: a declared or assigned property of the
    /// class or what it inherits, else a model's relation.
    fn property(&self, ty: &PhpType, name: &str, depth: u8) -> Option<PhpType> {
        let PhpType::Object(class) = ty else {
            return None;
        };
        let lineage = lineage(class.clone(), self.context);
        for member in &lineage.members {
            let (declared, assigned) = self
                .with_types(&member.file_path, |types| {
                    let facts = types.classes.get(&member.name)?;
                    Some((
                        facts.properties.get(name).cloned(),
                        facts.assigned.get(name).cloned().unwrap_or_default(),
                    ))
                })
                .unwrap_or_default();
            if let Some(declared) = declared {
                return self.written(&declared, &member.file_path, Some(class));
            }
            for (line, value) in assigned {
                let at = At {
                    file: &member.file_path,
                    line,
                };
                if let Some(ty) =
                    chain::parse(&value).and_then(|chain| self.chain(&chain, at, depth + 1))
                {
                    return Some(ty);
                }
            }
        }
        if !self.eloquent.is_model(&lineage) {
            return None;
        }
        let method = find_method(&lineage, name, self.context)?;
        let (owner, _) = method.qualified_name.rsplit_once("::")?;
        let relation = self.with_types(&method.file_path, |types| {
            types
                .classes
                .get(owner)?
                .methods
                .get(name)?
                .relation
                .clone()
        })?;
        match self.written(&relation.related, &method.file_path, None)? {
            PhpType::Object(related) if relation.many => Some(PhpType::Many(related)),
            related => Some(related),
        }
    }

    /// The type of `->m(..)` on `ty`.
    fn returns(&self, ty: &PhpType, method: &str) -> Option<PhpType> {
        match ty {
            PhpType::Object(class) => {
                let lineage = lineage(class.clone(), self.context);
                if let Some(found) = find_declared(&lineage, method, self.context) {
                    return self.method_returns(&found, class);
                }
                if is_request(&lineage) {
                    return self.returns(&PhpType::Request, method);
                }
                if !self.eloquent.is_model(&lineage) {
                    return None;
                }
                if local_scope(&lineage, method, self.context).is_some() {
                    return Some(PhpType::Query {
                        model: class.clone(),
                        relation: false,
                        scopes: vec![method.to_string()],
                    });
                }
                Some(of_model(
                    self.eloquent.record_returns(method)?,
                    class.clone(),
                ))
            }
            PhpType::Query {
                model,
                relation,
                scopes,
            } => {
                let lineage = lineage(model.clone(), self.context);
                if local_scope(&lineage, method, self.context).is_some() {
                    let mut scopes = scopes.clone();
                    scopes.push(method.to_string());
                    return Some(PhpType::Query {
                        model: model.clone(),
                        relation: *relation,
                        scopes,
                    });
                }
                match self.eloquent.query_returns(method)? {
                    Returns::Query => Some(ty.clone()),
                    returns => Some(of_model(returns, model.clone())),
                }
            }
            PhpType::Many(model) => Some(of_model(
                self.eloquent.collection_returns(method)?,
                model.clone(),
            )),
            PhpType::Guard if method == "guard" => Some(PhpType::Guard),
            PhpType::Guard | PhpType::Request if method == "user" => {
                user_model(self.context).map(PhpType::Object)
            }
            PhpType::Guard | PhpType::Request => None,
            PhpType::Factory { model, many } => Some(match self.eloquent.factory_call(method) {
                FactoryCall::Build if *many => PhpType::Many(model.clone()),
                FactoryCall::Build => PhpType::Object(model.clone()),
                FactoryCall::BuildMany => PhpType::Many(model.clone()),
                FactoryCall::Count => PhpType::Factory {
                    model: model.clone(),
                    many: true,
                },
                FactoryCall::Configure => ty.clone(),
            }),
        }
    }

    /// The edge of `->method(..)` on a receiver of type `ty`; `loaded`: the
    /// receiver is a variable or property, not a call.
    fn call(
        &self,
        ty: PhpType,
        method: &str,
        loaded: bool,
        reference: &UnresolvedRef,
    ) -> Option<ResolvedRef> {
        match ty {
            PhpType::Object(class) => {
                let lineage = lineage(class.clone(), self.context);
                if let Some(found) = find_declared(&lineage, method, self.context) {
                    return Some(method_edge(reference, found));
                }
                if !self.eloquent.is_model(&lineage) {
                    return None;
                }
                if let Some(scope) = local_scope(&lineage, method, self.context) {
                    let scopes = [method.to_string()];
                    return Some(eloquent::edge(
                        reference,
                        &scope,
                        method,
                        Over::LocalScope,
                        &scopes,
                    ));
                }
                let queries = self.eloquent.query_returns(method).is_some()
                    || self.eloquent.record_returns(method) == Some(Returns::Query);
                if queries {
                    Some(eloquent::edge(reference, &class, method, Over::Model, &[]))
                } else if loaded
                    && self.eloquent.is_forwarded(method)
                    && self.eloquent.relation_constructor(method).is_none()
                {
                    Some(eloquent::edge(reference, &class, method, Over::Record, &[]))
                } else {
                    None
                }
            }
            PhpType::Query {
                model,
                relation,
                mut scopes,
            } => {
                let lineage = lineage(model.clone(), self.context);
                let scope = local_scope(&lineage, method, self.context);
                if scope.is_some() {
                    scopes.push(method.to_string());
                }
                let over = if relation {
                    Over::Relation
                } else if scopes.is_empty() {
                    Over::Model
                } else {
                    Over::LocalScope
                };
                let target = match scope {
                    Some(scope) => scope,
                    None if self.eloquent.is_forwarded(method)
                        || self.eloquent.query_returns(method).is_some()
                        || (relation && self.eloquent.is_relation_method(method)) =>
                    {
                        model
                    }
                    None => return None,
                };
                Some(eloquent::edge(reference, &target, method, over, &scopes))
            }
            PhpType::Many(_) | PhpType::Guard | PhpType::Request => None,
            PhpType::Factory { model, .. } => {
                let factory = class_named(
                    &self.eloquent.factory_class_name(&model)?,
                    &model.file_path,
                    model.start_line,
                    self.context,
                )?;
                find_declared(&lineage(factory, self.context), method, self.context)
                    .map(|found| method_edge(reference, found))
            }
        }
    }
}

fn method_edge(reference: &UnresolvedRef, method: Node) -> ResolvedRef {
    ResolvedRef {
        original: reference.clone(),
        target_node_id: method.id,
        confidence: 0.9,
        resolved_by: ResolvedBy::InstanceMethod,
    }
}

fn of_model(returns: Returns, model: Node) -> PhpType {
    match returns {
        Returns::Query => PhpType::Query {
            model,
            relation: false,
            scopes: Vec::new(),
        },
        Returns::One => PhpType::Object(model),
        Returns::Many => PhpType::Many(model),
    }
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}
