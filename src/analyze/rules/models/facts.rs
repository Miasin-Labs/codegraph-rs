//! Type facts: what a library's types do that its code does not say
//! plainly — a type that hands calls it lacks to another (`__call`), what a
//! method returns relative to the receiver, which calls build relations or
//! hand out factories, global class aliases. They share the models' file
//! format ([`super::store`]) under their own roles; a framework mechanism
//! (`resolution/frameworks/laravel/eloquent.rs`) reads them.

use std::collections::HashMap;

use super::Pos;

/// What a fact says of its type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FactRole {
    /// The type is a subtype of the type `kind` names.
    Extends,
    /// The type has the method `name` (a name ending in `*`: every method
    /// with that prefix); `kind` is what it returns, relative to the model
    /// the receiver is about (`model`, `collection`, `builder`, `counted`),
    /// or `-`.
    Method,
    /// The type hands the calls it has no method for to the type `kind`
    /// names.
    Forward,
    /// The method builds a relation to the class its `input` names, of one
    /// record (`kind` `one`) or many (`many`).
    Relation,
    /// The static method hands out the factory of the class it runs on:
    /// the class `kind` names, `{name}` standing for that class's name.
    Factory,
    /// The global class name `type` is an alias of the class `kind` names.
    Alias,
}

impl FactRole {
    pub fn as_str(self) -> &'static str {
        match self {
            FactRole::Extends => "extends",
            FactRole::Method => "method",
            FactRole::Forward => "forward",
            FactRole::Relation => "relation",
            FactRole::Factory => "factory",
            FactRole::Alias => "alias",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "extends" => FactRole::Extends,
            "method" => FactRole::Method,
            "forward" => FactRole::Forward,
            "relation" => FactRole::Relation,
            "factory" => FactRole::Factory,
            "alias" => FactRole::Alias,
            _ => return None,
        })
    }
}

/// One type fact; the columns mean what they mean for a [`super::Model`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Fact {
    pub role: FactRole,
    pub namespace: String,
    pub type_name: String,
    pub subtypes: bool,
    /// The method; empty for a fact about the type itself.
    pub name: String,
    pub arity: Option<u8>,
    pub input: Option<Pos>,
    pub output: Option<Pos>,
    pub kind: String,
}

/// How many `forward` hops a lookup follows.
const MAX_FORWARDS: usize = 8;

/// One language's facts, by type.
#[derive(Debug, Default)]
pub struct TypeFacts {
    pub facts: Vec<Fact>,
    /// Lowercase qualified type name → its facts.
    by_type: HashMap<String, Vec<usize>>,
}

impl TypeFacts {
    pub fn new(facts: Vec<Fact>, separator: &str) -> Self {
        let mut by_type: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, fact) in facts.iter().enumerate() {
            let key = if fact.namespace.is_empty() {
                fact.type_name.clone()
            } else {
                format!("{}{separator}{}", fact.namespace, fact.type_name)
            };
            by_type
                .entry(key.to_ascii_lowercase())
                .or_default()
                .push(index);
        }
        Self { facts, by_type }
    }

    /// The facts about the type `qualified` names (case-insensitive).
    pub fn of_type(&self, qualified: &str) -> impl Iterator<Item = &Fact> + use<'_> {
        self.by_type
            .get(&qualified.to_ascii_lowercase())
            .into_iter()
            .flatten()
            .map(|&index| &self.facts[index])
    }

    /// The `role` fact for `name` on `qualified`: the type's own (an exact
    /// name before a prefix), else that of the type it forwards to.
    pub fn member(&self, qualified: &str, role: FactRole, name: &str) -> Option<&Fact> {
        let mut ty = qualified;
        for _ in 0..MAX_FORWARDS {
            let mut prefixed = None;
            for fact in self.of_type(ty).filter(|fact| fact.role == role) {
                if fact.name == name {
                    return Some(fact);
                }
                if fact
                    .name
                    .strip_suffix('*')
                    .is_some_and(|prefix| name.starts_with(prefix))
                {
                    prefixed.get_or_insert(fact);
                }
            }
            if prefixed.is_some() {
                return prefixed;
            }
            ty = &self
                .of_type(ty)
                .find(|fact| fact.role == FactRole::Forward)?
                .kind;
        }
        None
    }

    /// Whether `qualified` is `ancestor` or, by `extends` facts, a subtype.
    pub fn extends(&self, qualified: &str, ancestor: &str) -> bool {
        let mut ty = qualified;
        for _ in 0..MAX_FORWARDS {
            if ty.eq_ignore_ascii_case(ancestor) {
                return true;
            }
            match self.of_type(ty).find(|fact| fact.role == FactRole::Extends) {
                Some(fact) => ty = &fact.kind,
                None => return false,
            }
        }
        false
    }

    /// The class the global name `name` is an alias of.
    pub fn alias(&self, name: &str) -> Option<&str> {
        self.of_type(name)
            .find(|fact| fact.role == FactRole::Alias && fact.namespace.is_empty())
            .map(|fact| fact.kind.as_str())
    }
}
