//! PHP instance calls resolved on the receiver's type, the way a
//! analyzer propagates types to resolve indirect calls. The receiver a
//! reference carries (`this->contact->tasks()`) is read as a chain; its
//! head is typed from `$this`, a parameter's or property's declared type
//! (hints, promoted constructor parameters, `@var`/`@param`/`@property`
//! docblocks), an assignment (`new X`, `X::make(..)`, `$y->m()`) or a
//! `foreach` over a list type; each link then by a project method's
//! declared return type (`static`/`self` = the receiver) or a property's
//! type. A typed receiver runs its class's method (lineage order); nothing
//! else is guessed. An untyped one is left to the name rules.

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
use crate::resolution::php_classes::{
    class_named,
    enclosing_class,
    find_declared,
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
    /// A list of instances of a project class (`Task[]`,
    /// `Collection<int, Task>`).
    Many(Node),
    /// Laravel's auth guard (`auth()`, the `Auth` facade).
    Guard,
    /// Laravel's current request.
    Request,
}

/// What a variable name stands for in a scope.
enum Found {
    Param(Written),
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
    let infer = Infer { context };
    let at = At {
        file: &reference.file_path,
        line: reference.line,
    };
    let receiver = infer.chain(&chain, at, 0)?;
    // In a trait `$this` is whichever class uses it, with that class's
    // other traits and parents.
    let in_trait = matches!(&receiver, PhpType::Object(class) if class.kind == NodeKind::Trait);
    match infer.call(receiver, method, reference) {
        None if in_trait => None,
        decided => Some(decided),
    }
}

struct Infer<'c> {
    context: &'c dyn ResolutionContext,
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
            let mut line = at.line;
            for scope in types.scopes_at(at.line) {
                let bound = scope.bindings.get(name).and_then(|bindings| {
                    bindings.iter().rev().find(|(bound_at, _)| *bound_at < line)
                });
                if let Some((bound_at, binding)) = bound {
                    return Some(Found::Bound(*bound_at, binding.clone()));
                }
                if let Some(written) = scope.params.get(name) {
                    return Some(Found::Param(written.clone()));
                }
                match scope.kind {
                    ScopeKind::Function => return None,
                    ScopeKind::Closure if !scope.uses.iter().any(|used| used == name) => {
                        return None;
                    }
                    ScopeKind::Closure | ScopeKind::Arrow => line = scope.start,
                }
            }
            None
        })?;
        match found {
            Found::Param(written) => self.written(&written, at.file, None),
            Found::Bound(line, binding) => {
                let at = At {
                    file: at.file,
                    line,
                };
                match binding {
                    Binding::Assigned(value) => self.chain(&chain::parse(&value)?, at, depth + 1),
                    Binding::Each(value) => {
                        match self.chain(&chain::parse(&value)?, at, depth + 1)? {
                            PhpType::Many(class) => Some(PhpType::Object(class)),
                            _ => None,
                        }
                    }
                    Binding::Declared(written) => self.written(&written, at.file, None),
                }
            }
        }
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
        let found = find_declared(&lineage(class.clone(), self.context), method, self.context)?;
        self.method_returns(&found, &class)
    }

    /// What project method `method` returns when called on `receiver`.
    fn method_returns(&self, method: &Node, receiver: &Node) -> Option<PhpType> {
        let (owner, name) = method.qualified_name.rsplit_once("::")?;
        let owner = owner.rsplit("::").next().unwrap_or(owner);
        let returns = self.with_types(&method.file_path, |types| {
            types.classes.get(owner)?.returns.get(name).cloned()
        })?;
        self.written(&returns, &method.file_path, Some(receiver))
    }

    /// The type of `->name` on `ty`: a declared or assigned property of the
    /// class or what it inherits.
    fn property(&self, ty: &PhpType, name: &str, depth: u8) -> Option<PhpType> {
        let PhpType::Object(class) = ty else {
            return None;
        };
        for member in &lineage(class.clone(), self.context).members {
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
        None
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
                None
            }
            PhpType::Guard if method == "guard" => Some(PhpType::Guard),
            PhpType::Guard | PhpType::Request if method == "user" => {
                user_model(self.context).map(PhpType::Object)
            }
            PhpType::Many(_) | PhpType::Guard | PhpType::Request => None,
        }
    }

    /// The edge of `->method(..)` on a receiver of type `ty`.
    fn call(&self, ty: PhpType, method: &str, reference: &UnresolvedRef) -> Option<ResolvedRef> {
        let PhpType::Object(class) = ty else {
            return None;
        };
        let found = find_declared(&lineage(class, self.context), method, self.context)?;
        Some(ResolvedRef {
            original: reference.clone(),
            target_node_id: found.id,
            confidence: 0.9,
            resolved_by: ResolvedBy::InstanceMethod,
        })
    }
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}
