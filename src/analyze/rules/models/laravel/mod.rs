//! The Laravel importer: what laravel/framework's Eloquent declares, read
//! from a checkout's source into type [`Fact`]s (`models import-laravel`),
//! the data `resolution/frameworks/laravel/eloquent.rs` runs on.
//!
//! Read from the source, by these rules:
//! - `extends`: every framework class whose parents reach Eloquent's
//!   `Model` (`Pivot`, `Illuminate\Foundation\Auth\User`, ...).
//! - `method` on `Model`: the public methods of `Model`, of those
//!   subclasses and of every trait under `Illuminate\Database\Eloquent`
//!   outside `Relations` that the Eloquent builder does not use (the
//!   traits a model may use: `SoftDeletes`, `HasFactory`, ...) — any model
//!   may have them.
//! - `method` on the Eloquent `Builder`: its public methods, then the base
//!   query builder's as its `__call` hands them on: the call's own result
//!   for the builder's `$passthru` methods, the Eloquent builder for every
//!   other; the dynamic `where*` the base builder's `__call` answers; the
//!   macros Eloquent's scopes register (`withTrashed`), by what their
//!   closure returns.
//! - `method` on Eloquent's `Collection`, its `Factory` and `Relation`
//!   (the public methods of every class extending it).
//! - A method's kind is its `@return` type (else its declared one), with
//!   the class's generic parameters bound as its `@extends`/`@use` tags
//!   bind them: the model (`TModel`, a model's `static`) is `model`, a
//!   collection of it `collection`, a query over it `builder`, `$this`/
//!   `static` the receiver's own kind; a conditional return type is read
//!   for the parameter's default (`pop($count = 1)` → one model), else for
//!   its last branch (`find($id)` with a scalar id). A factory method that
//!   sets `count` is `counted`.
//! - `forward`: the type a `__call` forwards to (`forwardCallTo($this->x)`).
//! - `relation`: `HasRelationships` methods returning a relation class,
//!   `one` or `many` by what that class's `getResults` returns.
//! - `factory`: `HasFactory`'s static methods returning a factory, named
//!   in `Factory::$namespace`.
//! - `alias`: `Facade::defaultAliases()`.

mod classes;
mod types;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use self::classes::{Class, read_classes};
use self::types::{Receiver, substitute};
use super::facts::{Fact, FactRole};
use super::{Pos, write_facts};

const ELOQUENT: &str = "Illuminate\\Database\\Eloquent";
const MODEL: &str = "Illuminate\\Database\\Eloquent\\Model";
const BUILDER: &str = "Illuminate\\Database\\Eloquent\\Builder";
const QUERY_BUILDER: &str = "Illuminate\\Database\\Query\\Builder";
const COLLECTION: &str = "Illuminate\\Database\\Eloquent\\Collection";
const FACTORY: &str = "Illuminate\\Database\\Eloquent\\Factories\\Factory";
const HAS_FACTORY: &str = "Illuminate\\Database\\Eloquent\\Factories\\HasFactory";
const RELATIONS: &str = "Illuminate\\Database\\Eloquent\\Relations";
const RELATION: &str = "Illuminate\\Database\\Eloquent\\Relations\\Relation";
const HAS_RELATIONSHIPS: &str = "Illuminate\\Database\\Eloquent\\Concerns\\HasRelationships";
const FACADE: &str = "Illuminate\\Support\\Facades\\Facade";

/// An import's facts and where they came from.
#[derive(Debug, Default)]
pub struct LaravelImport {
    pub facts: Vec<Fact>,
    pub commit: Option<String>,
    pub classes: usize,
}

impl LaravelImport {
    /// Facts per role.
    pub fn report(&self) -> String {
        let mut by: BTreeMap<&str, usize> = BTreeMap::new();
        for fact in &self.facts {
            *by.entry(fact.role.as_str()).or_default() += 1;
        }
        let mut out = format!(
            "laravel/framework @ {}: {} classes read, {} facts\n",
            self.commit.as_deref().unwrap_or("unknown"),
            self.classes,
            self.facts.len()
        );
        for (role, n) in by {
            out.push_str(&format!("  {role:<9} {n:>5}\n"));
        }
        out
    }

    /// The facts as a models file.
    pub fn file(&self) -> String {
        let preamble = format!(
            "Laravel's Eloquent as type facts, imported by `codegraph models import-laravel`.\n\
             Source: https://github.com/laravel/framework @ {}",
            self.commit.as_deref().unwrap_or("unknown")
        );
        write_facts(&preamble, &self.facts)
    }
}

/// The facts of the laravel/framework checkout at `checkout` (or of its
/// `src/Illuminate` directory given directly).
pub fn import_laravel(checkout: &Path) -> std::io::Result<LaravelImport> {
    let source = checkout.join("src").join("Illuminate");
    let dir = if source.is_dir() {
        source
    } else {
        checkout.to_path_buf()
    };
    let classes = Classes(read_classes(&dir)?);
    if !classes.0.contains_key(MODEL) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} holds no {MODEL}", dir.display()),
        ));
    }
    let mut facts = Vec::new();
    classes.models(&mut facts);
    classes.builder(&mut facts);
    classes.collection(&mut facts);
    classes.factory(&mut facts);
    classes.relations(&mut facts);
    classes.forwards(&mut facts);
    classes.aliases(&mut facts);
    facts.sort();
    facts.dedup();
    Ok(LaravelImport {
        facts,
        commit: super::mad::checkout_commit(checkout),
        classes: classes.0.len(),
    })
}

/// A fact about the type `qualified`.
fn fact(role: FactRole, qualified: &str, name: &str, kind: &str) -> Fact {
    let (namespace, type_name) = qualified.rsplit_once('\\').unwrap_or(("", qualified));
    Fact {
        role,
        namespace: namespace.to_string(),
        type_name: type_name.to_string(),
        subtypes: role != FactRole::Alias,
        name: name.to_string(),
        arity: None,
        input: None,
        output: None,
        kind: kind.to_string(),
    }
}

/// A type name without its generic arguments.
fn base(ty: &str) -> &str {
    ty.split('<').next().unwrap_or(ty).trim()
}

/// A method name → its kind, first declaration first.
type Methods = BTreeMap<String, &'static str>;

struct Classes(HashMap<String, Class>);

impl Classes {
    /// `root`, then its traits (theirs too), then its parent likewise, each
    /// with its generic parameters bound in `root`'s terms.
    fn lineage(&self, root: &str) -> Vec<(&Class, HashMap<String, String>)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let Some(class) = self.0.get(root) else {
            return out;
        };
        let binding = class
            .templates
            .iter()
            .map(|t| (t.clone(), t.clone()))
            .collect();
        self.visit(root, binding, &mut seen, &mut out);
        out
    }

    fn visit<'c>(
        &'c self,
        name: &str,
        binding: HashMap<String, String>,
        seen: &mut HashSet<String>,
        out: &mut Vec<(&'c Class, HashMap<String, String>)>,
    ) {
        let Some(class) = self.0.get(name) else {
            return;
        };
        if !seen.insert(name.to_string()) {
            return;
        }
        let bind = |target: &Class, args: Option<&Vec<String>>| -> HashMap<String, String> {
            target
                .templates
                .iter()
                .zip(args.into_iter().flatten())
                .map(|(param, arg)| (param.clone(), substitute(arg, &binding)))
                .collect()
        };
        let mut next = Vec::new();
        for used in &class.traits {
            if let Some(target) = self.0.get(used) {
                next.push((used.clone(), bind(target, class.use_args.get(used))));
            }
        }
        let parent = class.parent.as_ref().filter(|_| !class.is_trait);
        if let Some((parent, target)) = parent.and_then(|p| Some((p, self.0.get(p)?))) {
            next.push((parent.clone(), bind(target, Some(&class.extends_args))));
        }
        out.push((class, binding));
        for (name, binding) in next {
            self.visit(&name, binding, seen, out);
        }
    }

    /// The public methods of `roots`' lineages and their kinds; a method
    /// that states no return type (`@inheritDoc`) has the one it overrides.
    fn methods(&self, roots: &[&str], receiver: &Receiver<'_>) -> Methods {
        let mut found: BTreeMap<String, Option<&'static str>> = BTreeMap::new();
        for root in roots {
            for (class, binding) in self.lineage(root) {
                for method in &class.methods {
                    if !method.public || method.name.starts_with("__") {
                        continue;
                    }
                    let kind = found.entry(method.name.clone()).or_default();
                    if kind.is_none() {
                        *kind = method
                            .returns
                            .as_deref()
                            .map(|ty| receiver.kind(&substitute(ty, &binding), &method.defaults));
                    }
                }
            }
        }
        found
            .into_iter()
            .map(|(name, kind)| (name, kind.unwrap_or("-")))
            .collect()
    }

    fn reaches(&self, name: &str, ancestor: &str) -> bool {
        let mut current = name;
        for _ in 0..16 {
            if current == ancestor {
                return true;
            }
            match self
                .0
                .get(current)
                .and_then(|class| class.parent.as_deref())
            {
                Some(parent) => current = parent,
                None => return false,
            }
        }
        false
    }

    /// The framework's subclasses of `Model`, sorted.
    fn model_subclasses(&self) -> Vec<&str> {
        let mut out: Vec<&str> = self
            .0
            .iter()
            .filter(|(name, class)| !class.is_trait && *name != MODEL && self.reaches(name, MODEL))
            .map(|(name, _)| name.as_str())
            .collect();
        out.sort();
        out
    }

    fn models(&self, facts: &mut Vec<Fact>) {
        let subclasses = self.model_subclasses();
        for name in &subclasses {
            if let Some(parent) = self.0[*name].parent.as_deref() {
                facts.push(fact(FactRole::Extends, name, "", parent));
            }
        }
        let builder_traits: HashSet<&str> = self
            .lineage(BUILDER)
            .iter()
            .filter(|(class, _)| class.is_trait)
            .filter_map(|(class, _)| self.name_of(class))
            .collect();
        let mut traits: Vec<&str> = self
            .0
            .iter()
            .filter(|(name, class)| {
                class.is_trait
                    && name.starts_with(&format!("{ELOQUENT}\\"))
                    && !name.starts_with(&format!("{RELATIONS}\\"))
                    && !builder_traits.contains(name.as_str())
            })
            .map(|(name, _)| name.as_str())
            .collect();
        traits.sort();
        let mut roots = vec![MODEL];
        roots.extend(subclasses);
        roots.extend(traits);
        let receiver = Receiver {
            this: "model",
            item: "static",
            collection: COLLECTION,
            builder: BUILDER,
            one_or_many_is_model: false,
        };
        for (name, kind) in self.methods(&roots, &receiver) {
            facts.push(fact(FactRole::Method, MODEL, &name, kind));
        }
    }

    fn name_of(&self, class: &Class) -> Option<&str> {
        self.0
            .iter()
            .find(|(_, other)| std::ptr::eq(*other, class))
            .map(|(name, _)| name.as_str())
    }

    fn builder(&self, facts: &mut Vec<Fact>) {
        let receiver = Receiver {
            this: "builder",
            item: "TModel",
            collection: COLLECTION,
            builder: BUILDER,
            one_or_many_is_model: false,
        };
        let mut methods = self.methods(&[BUILDER], &receiver);
        let passthru: HashSet<String> = self.0[BUILDER]
            .properties
            .get("passthru")
            .and_then(|p| p.default.as_deref())
            .map(quoted)
            .unwrap_or_default()
            .into_iter()
            .collect();
        let base = self.methods(&[QUERY_BUILDER], &receiver);
        for (name, kind) in &base {
            let kind = if passthru.contains(&name.to_ascii_lowercase()) {
                kind
            } else {
                &"builder"
            };
            methods.entry(name.clone()).or_insert(kind);
        }
        if let Some(call) = self.0[QUERY_BUILDER].method("__call") {
            for prefix in DYNAMIC_RE.captures_iter(&call.body) {
                let kind = base.get(&prefix[2]).copied().unwrap_or("-");
                methods.insert(format!("{}*", &prefix[1]), kind);
            }
        }
        let macros = self.macros();
        for _ in 0..macros.len() {
            for (name, (param, returned)) in &macros {
                let kind = macro_kind(returned, param, &methods);
                methods.insert(name.clone(), kind);
            }
        }
        for (name, kind) in methods {
            facts.push(fact(FactRole::Method, BUILDER, &name, kind));
        }
    }

    /// `$builder->macro('name', function (Builder $b, ...) { ... return x; })`
    /// in Eloquent's classes: name → (`b`, the last returned expression).
    fn macros(&self) -> BTreeMap<String, (String, String)> {
        let mut out = BTreeMap::new();
        for (name, class) in &self.0 {
            if !name.starts_with(&format!("{ELOQUENT}\\")) {
                continue;
            }
            for method in &class.methods {
                for found in MACRO_RE.captures_iter(&method.body) {
                    let start = found.get(0).map_or(0, |m| m.end());
                    let closure = braced(&method.body[start..]);
                    if let Some(returned) = last_return(closure) {
                        out.insert(found[1].to_string(), (found[2].to_string(), returned));
                    }
                }
            }
        }
        out
    }

    fn collection(&self, facts: &mut Vec<Fact>) {
        let receiver = Receiver {
            this: "collection",
            item: "TModel",
            collection: COLLECTION,
            builder: BUILDER,
            one_or_many_is_model: false,
        };
        for (name, kind) in self.methods(&[COLLECTION], &receiver) {
            facts.push(fact(FactRole::Method, COLLECTION, &name, kind));
        }
    }

    fn factory(&self, facts: &mut Vec<Fact>) {
        let receiver = Receiver {
            this: "-",
            item: "TModel",
            collection: COLLECTION,
            builder: BUILDER,
            one_or_many_is_model: true,
        };
        for (name, kind) in self.methods(&[FACTORY], &receiver) {
            let counts = self.0[FACTORY].method(&name).is_some_and(|method| {
                let returns_factory = matches!(method.returns.as_deref(), Some("static" | "$this"));
                let returned = last_return(braced(&method.body)).unwrap_or_default();
                returns_factory
                    && (returned.contains("'count' =>") || returned.contains("->count("))
            });
            let kind = if counts { "counted" } else { kind };
            facts.push(fact(FactRole::Method, FACTORY, &name, kind));
        }
        let namespace = self.0[FACTORY]
            .properties
            .get("namespace")
            .and_then(|p| p.default.as_deref())
            .map(|text| text.trim_matches(['\'', '"']).replace("\\\\", "\\"))
            .unwrap_or_default();
        for method in &self.0[HAS_FACTORY].methods {
            let returns_factory = method
                .returns
                .as_deref()
                .is_some_and(|ty| ty.contains("Factory"));
            if method.public && method.is_static && returns_factory {
                let mut made = fact(
                    FactRole::Factory,
                    MODEL,
                    &method.name,
                    &format!("{namespace}{{name}}Factory"),
                );
                made.output = Some(Pos::Ret);
                facts.push(made);
            }
        }
    }

    fn relations(&self, facts: &mut Vec<Fact>) {
        let mut classes: Vec<&str> = self
            .0
            .iter()
            .filter(|(name, class)| !class.is_trait && self.reaches(name, RELATION))
            .map(|(name, _)| name.as_str())
            .collect();
        classes.sort();
        let receiver = Receiver {
            this: "builder",
            item: "TRelatedModel",
            collection: COLLECTION,
            builder: BUILDER,
            one_or_many_is_model: false,
        };
        for name in self.methods(&classes, &receiver).into_keys() {
            facts.push(fact(FactRole::Method, RELATION, &name, "-"));
        }
        let concern = &self.0[HAS_RELATIONSHIPS];
        for method in &concern.methods {
            let Some(returns) = method.returns.as_deref() else {
                continue;
            };
            let relation = concern.names.qualify(base(returns));
            if !method.public || !relation.starts_with(&format!("{RELATIONS}\\")) {
                continue;
            }
            let results = self.methods(&[&relation], &receiver);
            let kind = match results.get("getResults").copied() {
                Some("model") => "one",
                Some("collection") => "many",
                _ => continue,
            };
            let mut made = fact(FactRole::Relation, MODEL, &method.name, kind);
            made.input = Some(Pos::arg(0));
            made.output = Some(Pos::Ret);
            facts.push(made);
        }
    }

    /// What `Model`'s and `Relation`'s `__call` forward to.
    fn forwards(&self, facts: &mut Vec<Fact>) {
        for ty in [MODEL, RELATION] {
            let Some(call) = self.0[ty].method("__call") else {
                continue;
            };
            let Some(found) = FORWARD_RE.captures(&call.body) else {
                continue;
            };
            let class = &self.0[ty];
            let target = if found.get(2).is_some() {
                class.method(&found[1]).and_then(|m| m.returns.clone())
            } else {
                class.properties.get(&found[1]).and_then(|p| p.ty.clone())
            };
            if let Some(target) = target {
                facts.push(fact(
                    FactRole::Forward,
                    ty,
                    "",
                    &class.names.qualify(base(&target)),
                ));
            }
        }
    }

    fn aliases(&self, facts: &mut Vec<Fact>) {
        let Some(facade) = self.0.get(FACADE) else {
            return;
        };
        let Some(method) = facade.method("defaultAliases") else {
            return;
        };
        for alias in ALIAS_RE.captures_iter(&method.body) {
            facts.push(fact(
                FactRole::Alias,
                &alias[1],
                "",
                &facade.names.qualify(&alias[2]),
            ));
        }
    }
}

static DYNAMIC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"str_starts_with\(\$method,\s*'(\w+)'\)\)\s*\{\s*return\s+\$this->(\w+)\(")
        .expect("valid regex")
});
static MACRO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"->macro\('(\w+)',\s*function\s*\(\s*Builder\s+\$(\w+)[^)]*\)\s*")
        .expect("valid regex")
});
static FORWARD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"forward(?:Decorated)?CallTo\(\s*\$this->(\w+)(\(\))?").expect("valid regex")
});
static ALIAS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"'(\w+)'\s*=>\s*([\w\\]+)::class").expect("valid regex"));
static QUOTED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"'([^']*)'").expect("valid regex"));

fn quoted(text: &str) -> Vec<String> {
    QUOTED_RE
        .captures_iter(text)
        .map(|c| c[1].to_string())
        .collect()
}

/// The `{ ... }` block `text` starts with, without its braces.
fn braced(text: &str) -> &str {
    let mut depth = 0i32;
    for (at, ch) in text.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &text[1..at];
                }
            }
            _ => {}
        }
    }
    text
}

/// The expression of a block's last top-level `return`.
fn last_return(block: &str) -> Option<String> {
    let mut depth = 0i32;
    let mut found = None;
    for (at, ch) in block.char_indices() {
        match ch {
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' => depth -= 1,
            'r' if depth == 0 && block[at..].starts_with("return ") => found = Some(at),
            _ => {}
        }
    }
    let rest = &block[found? + "return ".len()..];
    let mut depth = 0i32;
    for (at, ch) in rest.char_indices() {
        match ch {
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' => depth -= 1,
            ';' if depth == 0 => return Some(rest[..at].trim().to_string()),
            _ => {}
        }
    }
    None
}

/// The kind of a macro's returned expression: the builder it is handed,
/// `tap(x, ..)` as `x`, a call on the builder as the method's kind.
fn macro_kind(returned: &str, param: &str, methods: &Methods) -> &'static str {
    let returned = returned.trim();
    if returned == format!("${param}") {
        return "builder";
    }
    if let Some(args) = returned
        .strip_prefix("tap(")
        .and_then(|r| r.strip_suffix(')'))
    {
        let first = types::split_top(args, ',').first().copied().unwrap_or("");
        return macro_kind(first, param, methods);
    }
    if !returned.starts_with(&format!("${param}->")) {
        return "-";
    }
    let Some(call) = returned.strip_suffix(')') else {
        return "-";
    };
    let mut depth = 0i32;
    let mut open = None;
    for (at, ch) in call.char_indices().rev() {
        match ch {
            ')' => depth += 1,
            '(' if depth == 0 => {
                open = Some(at);
                break;
            }
            '(' => depth -= 1,
            _ => {}
        }
    }
    let Some(name) = open.and_then(|at| call[..at].rsplit("->").next()) else {
        return "-";
    };
    methods.get(name).copied().unwrap_or("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macro_returns() {
        let body = "{
            $builder->withTrashed();

            return tap($builder->firstOrCreate($attributes, $values), function ($instance) {
                $instance->restore();
            });
        }";
        let returned = last_return(braced(body)).unwrap();
        let methods: Methods = [("firstOrCreate".to_string(), "model")]
            .into_iter()
            .collect();
        assert_eq!(macro_kind(&returned, "builder", &methods), "model");
        assert_eq!(macro_kind("$builder", "builder", &methods), "builder");
        assert_eq!(macro_kind("$builder->update([])", "builder", &methods), "-");
    }

    /// A miniature of the framework: each rule reads what it should.
    #[test]
    fn imports_a_framework_checkout() {
        let dir = std::env::temp_dir().join(format!("cg-laravel-import-{}", std::process::id()));
        let files: &[(&str, &str)] = &[
            (
                "Database/Eloquent/Model.php",
                r#"<?php
namespace Illuminate\Database\Eloquent;
abstract class Model
{
    use Concerns\HasRelationships;
    /** @return $this */
    public function fresh() {}
    /** @return \Illuminate\Database\Eloquent\Builder<static> */
    public static function query() {}
    /** @return \Illuminate\Database\Eloquent\Builder<static> */
    public function newQuery() {}
    public function __call($method, $parameters)
    {
        return $this->forwardCallTo($this->newQuery(), $method, $parameters);
    }
}
"#,
            ),
            (
                "Foundation/Auth/User.php",
                r#"<?php
namespace Illuminate\Foundation\Auth;
use Illuminate\Database\Eloquent\Model;
class User extends Model {}
"#,
            ),
            (
                "Database/Eloquent/Concerns/HasRelationships.php",
                r#"<?php
namespace Illuminate\Database\Eloquent\Concerns;
trait HasRelationships
{
    /** @return \Illuminate\Database\Eloquent\Relations\HasMany<TRelatedModel, $this> */
    public function hasMany($related) {}
}
"#,
            ),
            (
                "Database/Eloquent/Relations/Relation.php",
                r#"<?php
namespace Illuminate\Database\Eloquent\Relations;
/**
 * @template TRelatedModel
 * @template TResult
 */
abstract class Relation
{
    /** @return TResult */
    public function getResults() {}
}
"#,
            ),
            (
                "Database/Eloquent/Relations/HasMany.php",
                r#"<?php
namespace Illuminate\Database\Eloquent\Relations;
/**
 * @template TRelatedModel
 * @extends \Illuminate\Database\Eloquent\Relations\Relation<TRelatedModel, \Illuminate\Database\Eloquent\Collection<int, TRelatedModel>>
 */
class HasMany extends Relation
{
    /** @inheritDoc */
    public function getResults() {}
    public function saveMany($models) {}
}
"#,
            ),
            (
                "Database/Concerns/BuildsQueries.php",
                r#"<?php
namespace Illuminate\Database\Concerns;
/** @template TValue */
trait BuildsQueries
{
    /** @return TValue|null */
    public function first() {}
}
"#,
            ),
            (
                "Database/Eloquent/Builder.php",
                r#"<?php
namespace Illuminate\Database\Eloquent;
use Illuminate\Database\Concerns\BuildsQueries;
/** @template TModel */
class Builder
{
    /** @use BuildsQueries<TModel> */
    use BuildsQueries;
    protected $passthru = ['count'];
    /** @return ($id is array ? \Illuminate\Database\Eloquent\Collection<int, TModel> : TModel|null) */
    public function find($id) {}
    /** @return \Illuminate\Database\Eloquent\Collection<int, TModel> */
    public function get() {}
}
"#,
            ),
            (
                "Database/Eloquent/SoftDeletingScope.php",
                r#"<?php
namespace Illuminate\Database\Eloquent;
class SoftDeletingScope
{
    protected function addWithTrashed(Builder $builder)
    {
        $builder->macro('withTrashed', function (Builder $builder) {
            return $builder->orderBy('x');
        });
    }
}
"#,
            ),
            (
                "Database/Query/Builder.php",
                r#"<?php
namespace Illuminate\Database\Query;
class Builder
{
    /** @return $this */
    public function orderBy($column) {}
    /** @return int */
    public function count() {}
    /** @return array */
    public function cleanBindings() {}
    public function __call($method, $parameters)
    {
        if (str_starts_with($method, 'where')) {
            return $this->dynamicWhere($method, $parameters);
        }
    }
    /** @return $this */
    public function dynamicWhere($method, $parameters) {}
}
"#,
            ),
            (
                "Database/Eloquent/Collection.php",
                r#"<?php
namespace Illuminate\Database\Eloquent;
/**
 * @template TKey
 * @template TModel
 */
class Collection
{
    /** @return ($count is 1 ? TModel|null : static<int, TModel>) */
    public function pop($count = 1) {}
    /** @return static<TKey, TMapValue> */
    public function map($callback) {}
}
"#,
            ),
            (
                "Database/Eloquent/Factories/Factory.php",
                r#"<?php
namespace Illuminate\Database\Eloquent\Factories;
/** @template TModel */
abstract class Factory
{
    public static $namespace = 'Database\\Factories\\';
    /** @return \Illuminate\Database\Eloquent\Collection<int, TModel>|TModel */
    public function create() {}
    /** @return static */
    public function count($count) { return $this->newInstance(['count' => $count]); }
    /** @return static */
    public function state($state) { return $this->newInstance(['states' => $state]); }
}
"#,
            ),
            (
                "Database/Eloquent/Factories/HasFactory.php",
                r#"<?php
namespace Illuminate\Database\Eloquent\Factories;
trait HasFactory
{
    /** @return TFactory */
    public static function factory($count = null) {}
}
"#,
            ),
            (
                "Support/Facades/Facade.php",
                r#"<?php
namespace Illuminate\Support\Facades;
abstract class Facade
{
    public static function defaultAliases()
    {
        return new Collection(['DB' => DB::class]);
    }
}
"#,
            ),
        ];
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let import = import_laravel(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let facts = super::super::TypeFacts::new(import.facts, "\\");
        let kind = |ty: &str, name: &str| {
            facts
                .member(
                    &format!("Illuminate\\Database\\Eloquent\\{ty}"),
                    FactRole::Method,
                    name,
                )
                .map(|fact| fact.kind.clone())
        };
        assert_eq!(kind("Model", "fresh").as_deref(), Some("model"));
        assert_eq!(kind("Model", "query").as_deref(), Some("builder"));
        assert_eq!(kind("Model", "get").as_deref(), Some("collection"));
        assert_eq!(kind("Builder", "find").as_deref(), Some("model"));
        assert_eq!(kind("Builder", "first").as_deref(), Some("model"));
        assert_eq!(kind("Builder", "orderBy").as_deref(), Some("builder"));
        assert_eq!(kind("Builder", "cleanBindings").as_deref(), Some("builder"));
        assert_eq!(kind("Builder", "count").as_deref(), Some("-"));
        assert_eq!(kind("Builder", "whereEmail").as_deref(), Some("builder"));
        assert_eq!(kind("Builder", "withTrashed").as_deref(), Some("builder"));
        assert_eq!(kind("Collection", "pop").as_deref(), Some("model"));
        assert_eq!(kind("Collection", "map").as_deref(), Some("-"));
        assert_eq!(
            kind("Factories\\Factory", "create").as_deref(),
            Some("model")
        );
        assert_eq!(
            kind("Factories\\Factory", "count").as_deref(),
            Some("counted")
        );
        assert_eq!(kind("Factories\\Factory", "state").as_deref(), Some("-"));
        assert!(kind("Relations\\Relation", "saveMany").is_some());
        let relation = facts.member(MODEL, FactRole::Relation, "hasMany").unwrap();
        assert_eq!(relation.kind, "many");
        let factory = facts.member(MODEL, FactRole::Factory, "factory").unwrap();
        assert_eq!(factory.kind, "Database\\Factories\\{name}Factory");
        assert!(facts.extends("Illuminate\\Foundation\\Auth\\User", MODEL));
        assert_eq!(facts.alias("DB"), Some("Illuminate\\Support\\Facades\\DB"));
    }
}
