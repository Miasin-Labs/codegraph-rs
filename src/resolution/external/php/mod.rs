//! PHP references into Composer packages' shards.
//!
//! A class name means the class its file's `use` imports or namespace put
//! there ([`php_classes::resolve_class_name`]); one the project does not
//! define is looked up in the package whose autoload namespace holds it
//! (`composer.json` `psr-4`/`psr-0`), as PHP's autoloader would. Its
//! methods are found PHP's way — the class, its traits, its parents, across
//! packages ([`Packages::method`]). Resolved:
//!
//! - `Class::m()` on a vendor class (`Arr::get`, `Carbon::parse`);
//! - a call the project class does not declare but its vendor ancestor or
//!   trait does (`$this->belongsTo()`, `Job::dispatch()`, `parent::boot()`);
//! - a call a class forwards by `__callStatic`/`__call` to the classes its
//!   docblock names with `@see`/`@mixin` — Laravel's facades and managers
//!   (`Auth::login` → `SessionGuard::login`, `DB::table` →
//!   `Connection::table`), read from the vendor code, not a table;
//! - a bare call no project function answers, to the one function of that
//!   name in a package's `autoload.files` (`collect`, `data_get`);
//! - a class named in `extends`/`implements`/`new`.
//!
//! Receivers of unknown type and chains resolve to nothing.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::context::ExternalContext;
use super::graphs::GraphLocation;
use super::open::GraphCache;
use super::rust::lookup::Found;
use super::rust::{Attempt, ExternalResolvedBy, Resolved};
use crate::resolution::line_index::Lines;
use crate::resolution::php_classes::{self, ClassName, StaticCall};
use crate::resolution::php_functions;
use crate::resolution::types::{ResolutionContext, UnresolvedRef};
use crate::types::{EdgeKind, Language, Node, NodeKind, is_php_function_call};

/// How many ancestors and forwarding hops a method lookup follows across
/// packages.
const MAX_HOPS: u8 = 8;

static DOC_TARGET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"@(see|mixin)\s+(\\?[A-Za-z_][\w\\]*)").expect("valid docblock regex")
});

/// A node and the reachable graph (by index) it is in.
type InGraph = (usize, Node);

/// Lookups already answered this pass (graphs are immutable while it runs).
#[derive(Default)]
pub(crate) struct PhpMemo {
    /// `(namespace prefix, graph)`, longest prefix first.
    namespaces: OnceCell<Vec<(String, usize)>>,
    /// Lowercase qualified name (PHP compares function names that way) →
    /// the functions of that name in packages' autoloaded files.
    functions: OnceCell<HashMap<String, Vec<InGraph>>>,
    classes: RefCell<HashMap<String, Option<InGraph>>>,
    methods: RefCell<HashMap<(String, String, Lookup), Option<InGraph>>>,
}

/// What a method lookup on a class may follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Lookup {
    /// The class's own lineage (itself, its traits, its parents).
    Declared,
    /// What its `__callStatic` forwards to (`@see`, then `@mixin`).
    Static,
    /// What its `__call` forwards to (`@mixin`).
    Instance,
}

/// Resolve one PHP reference into the reachable Composer packages.
pub(crate) fn resolve(reference: &UnresolvedRef, context: &ExternalContext<'_>) -> Attempt {
    if reference.language != Language::Php {
        return Attempt::NotOurs;
    }
    let packages = Packages {
        cache: context.declarations.cache(),
    };
    let project = context.project;
    let name = reference.reference_name.as_str();
    match reference.reference_kind {
        EdgeKind::Calls if name.contains("::") => static_call(reference, project, &packages),
        EdgeKind::Calls
            if is_identifier(name) || is_php_function_call(reference.metadata.as_ref()) =>
        {
            bare_call(reference, project, &packages)
        }
        EdgeKind::Extends
        | EdgeKind::Implements
        | EdgeKind::Instantiates
        | EdgeKind::References
            if is_class_path(name) =>
        {
            match php_classes::resolve_class_name(
                name,
                &reference.file_path,
                reference.line,
                project,
            ) {
                Some(ClassName::External(fqn)) => {
                    packages.class(&fqn).map_or(Attempt::NotOurs, |found| {
                        resolved(&packages, found, 0.95, ExternalResolvedBy::QualifiedName)
                    })
                }
                _ => Attempt::NotOurs,
            }
        }
        _ => Attempt::NotOurs,
    }
}

/// `Scope::m()`: on a vendor class, or undeclared on a project class whose
/// vendor ancestors or traits declare it.
fn static_call(
    reference: &UnresolvedRef,
    project: &dyn ResolutionContext,
    packages: &Packages<'_>,
) -> Attempt {
    let Some((scope, method)) = reference.reference_name.rsplit_once("::") else {
        return Attempt::NotOurs;
    };
    match php_classes::static_call(reference, project) {
        Some(StaticCall::Undeclared(lineage)) => inherited(&lineage, method, packages),
        Some(StaticCall::Unknown) if scope == "parent" => {
            let enclosing = project
                .scopes_enclosing_line(&reference.file_path, reference.line)
                .into_iter()
                .find(|node| node.kind == NodeKind::Class);
            let Some(class) = enclosing else {
                return Attempt::NotOurs;
            };
            let lineage = php_classes::lineage(class, project);
            match lineage.external_parent.as_deref() {
                Some(parent) if packages.class(parent).is_some() => {
                    match packages.method(parent, method, Lookup::Declared, 0) {
                        Some(found) => {
                            resolved(packages, found, 0.9, ExternalResolvedBy::Inherited)
                        }
                        None => Attempt::Missed(format!("{parent}::{method}")),
                    }
                }
                _ => Attempt::NotOurs,
            }
        }
        Some(StaticCall::Unknown)
            if !matches!(scope, "self" | "static") && is_class_path(scope) =>
        {
            let Some(ClassName::External(fqn)) = php_classes::resolve_class_name(
                scope,
                &reference.file_path,
                reference.line,
                project,
            ) else {
                return Attempt::NotOurs;
            };
            if packages.class(&fqn).is_none() {
                return Attempt::NotOurs;
            }
            if let Some(found) = packages.method(&fqn, method, Lookup::Declared, 0) {
                return resolved(packages, found, 0.9, ExternalResolvedBy::QualifiedName);
            }
            match packages.method(&fqn, method, Lookup::Static, 0) {
                Some(found) => resolved(packages, found, 0.75, ExternalResolvedBy::Forwarded),
                None => Attempt::Missed(format!("{fqn}::{method}")),
            }
        }
        _ => Attempt::NotOurs,
    }
}

/// A bare name is recorded for `m()` and for `$this->m()`: `$this->m()`
/// runs what the enclosing project class inherits from a vendor ancestor or
/// trait, `m()` the function PHP's name rules pick among those packages
/// autoload ([`php_functions::candidate_names`]).
fn bare_call(
    reference: &UnresolvedRef,
    project: &dyn ResolutionContext,
    packages: &Packages<'_>,
) -> Attempt {
    if is_php_function_call(reference.metadata.as_ref()) {
        function_call(reference, project, packages)
    } else if written_on_this(reference, project) {
        this_call(reference, project, packages)
    } else {
        Attempt::NotOurs
    }
}

/// The call site's text from the reference's column (the call's start) is
/// `$this->m` / `$this?->m`.
fn written_on_this(reference: &UnresolvedRef, project: &dyn ResolutionContext) -> bool {
    let Some(source) = project.read_file_arc(&reference.file_path) else {
        return false;
    };
    let lines = Lines::of(&source);
    let at = (reference.line as usize)
        .checked_sub(1)
        .and_then(|index| lines.get(index))
        .and_then(|line| line.get(reference.column as usize..));
    at.and_then(|at| at.strip_prefix("$this"))
        .map(str::trim_start)
        .and_then(|rest| rest.strip_prefix("?->").or_else(|| rest.strip_prefix("->")))
        .is_some_and(|member| {
            member
                .trim_start()
                .starts_with(reference.reference_name.as_str())
        })
}

fn function_call(
    reference: &UnresolvedRef,
    project: &dyn ResolutionContext,
    packages: &Packages<'_>,
) -> Attempt {
    let names = php_functions::candidate_names(
        &reference.reference_name,
        &reference.file_path,
        reference.line,
        project,
    );
    let functions = packages.functions();
    let found = names
        .iter()
        .find_map(|name| functions.get(&name.to_ascii_lowercase()));
    match found.map(Vec::as_slice) {
        Some([(graph, node)]) => resolved(
            packages,
            (*graph, node.clone()),
            0.9,
            ExternalResolvedBy::Function,
        ),
        _ => Attempt::NotOurs,
    }
}

fn this_call(
    reference: &UnresolvedRef,
    project: &dyn ResolutionContext,
    packages: &Packages<'_>,
) -> Attempt {
    let name = reference.reference_name.as_str();
    let enclosing = project
        .scopes_enclosing_line(&reference.file_path, reference.line)
        .into_iter()
        .find(|node| {
            matches!(
                node.kind,
                NodeKind::Class | NodeKind::Trait | NodeKind::Enum
            )
        });
    let Some(class) = enclosing else {
        return Attempt::NotOurs;
    };
    let lineage = php_classes::lineage(class, project);
    if php_classes::find_method(&lineage, name, project).is_some() {
        return Attempt::NotOurs;
    }
    inherited(&lineage, name, packages)
}

/// `method` of the vendor traits and ancestor of a project class.
fn inherited(lineage: &php_classes::Lineage, method: &str, packages: &Packages<'_>) -> Attempt {
    let vendor = lineage
        .external_traits
        .iter()
        .chain(&lineage.external_parent)
        .filter(|fqn| packages.class(fqn).is_some());
    let mut missed = None;
    for fqn in vendor {
        if let Some(found) = packages.method(fqn, method, Lookup::Declared, 0) {
            return resolved(packages, found, 0.9, ExternalResolvedBy::Inherited);
        }
        missed.get_or_insert_with(|| format!("{fqn}::{method}"));
    }
    if let Some(parent) = lineage.external_parent.as_deref() {
        if let Some(found) = packages.method(parent, method, Lookup::Instance, 0) {
            return resolved(packages, found, 0.75, ExternalResolvedBy::Forwarded);
        }
    }
    missed.map_or(Attempt::NotOurs, Attempt::Missed)
}

fn resolved(
    packages: &Packages<'_>,
    (graph, node): InGraph,
    confidence: f64,
    by: ExternalResolvedBy,
) -> Attempt {
    match packages.cache.get_index(graph) {
        Some(graph) => Attempt::Resolved(Box::new(Resolved {
            found: Found {
                graph,
                node,
                confidence,
                reexported: false,
            },
            by,
        })),
        None => Attempt::NotOurs,
    }
}

/// The reachable Composer packages of one pass.
struct Packages<'c> {
    cache: &'c GraphCache<'c>,
}

impl Packages<'_> {
    fn memo(&self) -> &PhpMemo {
        &self.cache.memo.php
    }

    /// The class `fqn` in the package whose autoload namespace holds it.
    fn class(&self, fqn: &str) -> Option<InGraph> {
        if let Some(known) = self.memo().classes.borrow().get(fqn) {
            return known.clone();
        }
        let found = self
            .namespaces()
            .iter()
            .filter(|(prefix, _)| {
                prefix.is_empty()
                    || fqn
                        .strip_prefix(prefix.as_str())
                        .is_some_and(|rest| rest.starts_with('\\'))
            })
            .find_map(|(_, index)| {
                let graph = self.cache.get_index(*index)?;
                match php_classes::resolve_class_name(&format!("\\{fqn}"), "", 0, &graph.context) {
                    Some(ClassName::Project(class)) => Some((*index, *class)),
                    _ => None,
                }
            });
        self.memo()
            .classes
            .borrow_mut()
            .insert(fqn.to_string(), found.clone());
        found
    }

    /// The method `method` a call on the vendor class `fqn` runs: declared
    /// in its lineage (traits and parents in other packages included), or
    /// where its magic forwarding sends it.
    fn method(&self, fqn: &str, method: &str, lookup: Lookup, hops: u8) -> Option<InGraph> {
        if hops > MAX_HOPS {
            return None;
        }
        let key = (fqn.to_string(), method.to_string(), lookup);
        if let Some(known) = self.memo().methods.borrow().get(&key) {
            return known.clone();
        }
        let found = match lookup {
            Lookup::Declared => self.declared(fqn, method, hops),
            Lookup::Static | Lookup::Instance => self.forwarded(fqn, method, lookup, hops),
        };
        self.memo().methods.borrow_mut().insert(key, found.clone());
        found
    }

    fn declared(&self, fqn: &str, method: &str, hops: u8) -> Option<InGraph> {
        let (index, class) = self.class(fqn)?;
        let graph = self.cache.get_index(index)?;
        let lineage = php_classes::lineage(class, &graph.context);
        if let Some(found) = php_classes::find_method(&lineage, method, &graph.context) {
            return Some((index, found));
        }
        lineage
            .external_traits
            .iter()
            .chain(&lineage.external_parent)
            .find_map(|ancestor| self.method(ancestor, method, Lookup::Declared, hops + 1))
    }

    /// `fqn` forwards calls it does not declare with `__callStatic`
    /// (`Static`) or `__call` (`Instance`) to the classes its docblocks
    /// name, `@see` (static only) before `@mixin`; each answers by what it
    /// declares, then by what it forwards in turn. A method of a class
    /// answers before an interface's (the `@mixin` of a contract), and test
    /// doubles (a `Testing` namespace: Laravel's `MailFake`) only when no
    /// other target answers.
    fn forwarded(&self, fqn: &str, method: &str, lookup: Lookup, hops: u8) -> Option<InGraph> {
        let magic = match lookup {
            Lookup::Static => "__callStatic",
            _ => "__call",
        };
        self.method(fqn, magic, Lookup::Declared, hops + 1)?;
        let (index, class) = self.class(fqn)?;
        let graph = self.cache.get_index(index)?;
        let lineage = php_classes::lineage(class, &graph.context);
        let mut targets: Vec<String> = Vec::new();
        for tag in ["see", "mixin"] {
            if tag == "see" && lookup != Lookup::Static {
                continue;
            }
            for member in &lineage.members {
                let Some(doc) = member.docstring.as_deref() else {
                    continue;
                };
                for captures in DOC_TARGET_RE.captures_iter(doc) {
                    if &captures[1] != tag {
                        continue;
                    }
                    let target = php_classes::qualified_name(
                        &captures[2],
                        &member.file_path,
                        member.start_line,
                        &graph.context,
                    );
                    if target != fqn && !targets.contains(&target) {
                        targets.push(target);
                    }
                }
            }
        }
        let (doubles, real): (Vec<String>, Vec<String>) = targets
            .into_iter()
            .partition(|target| target.split('\\').any(|segment| segment == "Testing"));
        [real, doubles].into_iter().find_map(|targets| {
            let mut contract = None;
            for target in targets {
                let found = self
                    .method(&target, method, Lookup::Declared, hops + 1)
                    .or_else(|| self.method(&target, method, Lookup::Instance, hops + 1));
                match found {
                    Some(found) if self.on_interface(&found) => {
                        contract.get_or_insert(found);
                    }
                    Some(found) => return Some(found),
                    None => {}
                }
            }
            contract
        })
    }

    /// `method` is declared by an interface.
    fn on_interface(&self, (index, method): &InGraph) -> bool {
        let Some((owner, _)) = method.qualified_name.rsplit_once("::") else {
            return false;
        };
        self.cache.get_index(*index).is_some_and(|graph| {
            graph
                .context
                .get_nodes_in_file_named(&method.file_path, owner)
                .iter()
                .any(|node| node.kind == NodeKind::Interface)
        })
    }

    /// Autoload namespace prefixes of every reachable Composer package.
    fn namespaces(&self) -> &[(String, usize)] {
        self.memo().namespaces.get_or_init(|| {
            let mut prefixes: Vec<(String, usize)> = Vec::new();
            for (index, graph) in self.cache.reach().graphs().iter().enumerate() {
                if !graph.is_composer() {
                    continue;
                }
                for prefix in autoload(graph).namespaces {
                    prefixes.push((prefix, index));
                }
            }
            prefixes.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.1.cmp(&b.1)));
            prefixes
        })
    }

    /// Functions declared in the files packages autoload, by lowercase
    /// qualified name.
    fn functions(&self) -> &HashMap<String, Vec<InGraph>> {
        self.memo().functions.get_or_init(|| {
            let mut functions: HashMap<String, Vec<InGraph>> = HashMap::new();
            for (index, reachable) in self.cache.reach().graphs().iter().enumerate() {
                if !reachable.is_composer() {
                    continue;
                }
                let files = autoload(reachable).files;
                if files.is_empty() {
                    continue;
                }
                let Some(graph) = self.cache.get_index(index) else {
                    continue;
                };
                for file in files {
                    for node in graph.context.get_nodes_in_file(&file) {
                        if node.kind != NodeKind::Function {
                            continue;
                        }
                        let qualified =
                            match php_classes::namespace_at(&file, node.start_line, &graph.context)
                            {
                                Some(namespace) => format!("{namespace}\\{}", node.name),
                                None => node.name.clone(),
                            };
                        functions
                            .entry(qualified.to_ascii_lowercase())
                            .or_default()
                            .push((index, node));
                    }
                }
            }
            functions
        })
    }
}

/// What a package's `composer.json` autoloads.
#[derive(Default)]
struct Autoload {
    /// `psr-4`/`psr-0` namespace prefixes, without the trailing `\`; `""`
    /// for any class (a `classmap`, or a fallback directory).
    namespaces: Vec<String>,
    /// `files`, relative to the package root.
    files: Vec<String>,
}

fn autoload(graph: &super::graphs::ReachableGraph) -> Autoload {
    let GraphLocation::Shard { source_dir, .. } = &graph.location else {
        return Autoload::default();
    };
    let Some(manifest) = std::fs::read_to_string(source_dir.join("composer.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return Autoload::default();
    };
    let Some(section) = manifest.get("autoload") else {
        return Autoload::default();
    };
    let mut namespaces: Vec<String> = ["psr-4", "psr-0"]
        .iter()
        .filter_map(|standard| section.get(*standard).and_then(Value::as_object))
        .flat_map(|map| map.keys())
        .map(|prefix| prefix.trim_end_matches('\\').to_string())
        .collect();
    if section.get("classmap").is_some() {
        namespaces.push(String::new());
    }
    namespaces.dedup();
    let files = section
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|file| file.trim_start_matches("./").to_string())
        .collect();
    Autoload { namespaces, files }
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn is_class_path(text: &str) -> bool {
    text.strip_prefix('\\')
        .unwrap_or(text)
        .split('\\')
        .all(is_identifier)
}
