//! PHP classes as resolution sees them. A class name written in a file
//! means the class its `use` imports or its namespace put there, and
//! `Class::m()` runs `m` of that class, of a trait it uses, or of an
//! ancestor — PHP's own lookup order. A name that is not a project class
//! (a Laravel facade, a vendor class) runs no project method.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use regex::Regex;

use super::import_resolver::extract_import_mappings;
use super::line_index::LineStarts;
use super::strip_comments::{CommentLang, strip_comments_for_regex};
use super::types::{ImportMapping, ResolutionContext, UnresolvedRef};
use crate::analyze::rules::models::ModelLanguage;
use crate::types::{EdgeKind, Language, Node, NodeKind};

static NAMESPACE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\s*namespace\s+([A-Za-z_][\w\\]*)\s*[;{]").expect("valid namespace regex")
});
static EXTENDS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bextends\s+(\\?[A-Za-z_][\w\\]*)").expect("valid extends regex")
});
static INTERFACES_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(implements|extends)\s+(\\?[A-Za-z_][\w\\]*(?:\s*,\s*\\?[A-Za-z_][\w\\]*)*)")
        .expect("valid interfaces regex")
});
static TRAIT_USE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\s*use\s+(\\?[A-Za-z_][\w\\]*(?:\s*,\s*\\?[A-Za-z_][\w\\]*)*)\s*[;{]")
        .expect("valid trait-use regex")
});

/// What a class name written in a file denotes.
pub(crate) enum ClassName {
    Project(Box<Node>),
    /// Not defined in the project: the fully qualified name.
    External(String),
}

/// A class with what it inherits from inside the project, in method
/// lookup order: the class, the traits it uses (and theirs), then its
/// parent and the parent's traits, and so on. `external_parent` is the
/// first ancestor the project does not define; `external_traits` the
/// traits members use that the project does not define, in lookup order.
pub(crate) struct Lineage {
    pub(crate) members: Vec<Node>,
    pub(crate) external_parent: Option<String>,
    pub(crate) external_traits: Vec<String>,
}

/// What a PHP `Scope::m()` call runs.
pub(crate) enum StaticCall {
    Method(Box<Node>),
    /// `m` is not declared on the project class or what it inherits from
    /// in the project.
    Undeclared(Lineage),
    /// The class is not a project class, or not known at all
    /// (`$class::m()`).
    Unknown,
}

#[derive(Default)]
struct ClassHead {
    extends: Option<String>,
    traits: Vec<String>,
    /// What a class `implements`, or an interface `extends`.
    interfaces: Vec<String>,
}

/// A PHP file's namespace declarations (by line) and the heads of its
/// class-like declarations (by node id), read once per file.
#[derive(Default)]
struct FileFacts {
    namespaces: Vec<(u32, String)>,
    heads: HashMap<String, ClassHead>,
}

fn is_class_like(node: &Node) -> bool {
    node.language == Language::Php
        && matches!(
            node.kind,
            NodeKind::Class | NodeKind::Trait | NodeKind::Interface | NodeKind::Enum
        )
}

fn with_facts<T>(
    file: &str,
    context: &dyn ResolutionContext,
    read: impl FnOnce(&FileFacts) -> T,
) -> T {
    let facts = context.get_file_derived(file, "php-file-facts", &mut || {
        Arc::new(derive_file_facts(file, context))
    });
    match facts.downcast_ref::<FileFacts>() {
        Some(facts) => read(facts),
        None => read(&FileFacts::default()),
    }
}

fn derive_file_facts(file: &str, context: &dyn ResolutionContext) -> FileFacts {
    let Some(source) = context.read_file_arc(file) else {
        return FileFacts::default();
    };
    let source = strip_comments_for_regex(&source, CommentLang::Php);
    let line_starts = LineStarts::new(&source);
    let namespaces = NAMESPACE_RE
        .captures_iter(&source)
        .filter_map(|captures| {
            let name = captures.get(1)?;
            Some((line_starts.line_of(name.start()), name.as_str().to_string()))
        })
        .collect();
    let heads = context
        .get_nodes_in_file(file)
        .into_iter()
        .filter(is_class_like)
        .map(|node| {
            let start = (node.start_byte.unwrap_or(0) as usize).min(source.len());
            let end = node
                .end_byte
                .map_or(source.len(), |end| (end as usize).min(source.len()));
            let span = source.get(start..end).unwrap_or("");
            let (header, body) = span.split_once('{').unwrap_or((span, ""));
            let interface_keyword = if node.kind == NodeKind::Interface {
                "extends"
            } else {
                "implements"
            };
            let head = ClassHead {
                interfaces: INTERFACES_RE
                    .captures_iter(header)
                    .filter(|captures| &captures[1] == interface_keyword)
                    .flat_map(|captures| {
                        captures[2]
                            .split(',')
                            .map(|name| name.trim().to_string())
                            .collect::<Vec<_>>()
                    })
                    .collect(),
                extends: (node.kind == NodeKind::Class)
                    .then(|| EXTENDS_RE.captures(header))
                    .flatten()
                    .map(|captures| captures[1].to_string()),
                traits: TRAIT_USE_RE
                    .captures_iter(body)
                    .flat_map(|captures| {
                        captures[1]
                            .split(',')
                            .map(|name| name.trim().to_string())
                            .collect::<Vec<_>>()
                    })
                    .collect(),
            };
            (node.id, head)
        })
        .collect();
    FileFacts { namespaces, heads }
}

fn with_head<T>(
    node: &Node,
    context: &dyn ResolutionContext,
    read: impl FnOnce(&ClassHead) -> T,
) -> T {
    with_facts(&node.file_path, context, |facts| {
        match facts.heads.get(&node.id) {
            Some(head) => read(head),
            None => read(&ClassHead::default()),
        }
    })
}

/// The namespace the code at `line` of `file` is in.
pub(crate) fn namespace_at(
    file: &str,
    line: u32,
    context: &dyn ResolutionContext,
) -> Option<String> {
    with_facts(file, context, |facts| {
        facts
            .namespaces
            .iter()
            .take_while(|(start, _)| *start <= line)
            .last()
            .map(|(_, name)| name.clone())
    })
}

/// The class `written` names in `file` at `line` ([`qualified_name`]).
/// `None` when several project classes share the qualified name.
pub(crate) fn resolve_class_name(
    written: &str,
    file: &str,
    line: u32,
    context: &dyn ResolutionContext,
) -> Option<ClassName> {
    let qualified = qualified_name(written, file, line, context);
    let (namespace, name) = qualified
        .rsplit_once('\\')
        .map_or(("", qualified.as_str()), |(namespace, name)| {
            (namespace, name)
        });
    let mut matches: Vec<Node> = context
        .get_nodes_by_name(name)
        .into_iter()
        .filter(|node| {
            is_class_like(node)
                && namespace_at(&node.file_path, node.start_line, context)
                    .unwrap_or_default()
                    .eq_ignore_ascii_case(namespace)
        })
        .collect();
    if matches.len() > 1 {
        matches.retain(|node| node.file_path == file);
    }
    match matches.len() {
        0 => Some(ClassName::External(
            global_alias(&qualified, context).unwrap_or(qualified),
        )),
        1 => matches
            .pop()
            .map(|class| ClassName::Project(Box::new(class))),
        _ => None,
    }
}

/// The class a global name no class answers is an alias of (Laravel's
/// `AliasLoader`: `DB`, `Log` in a file with no namespace or import), by the
/// loaded models' `alias` facts.
fn global_alias(qualified: &str, context: &dyn ResolutionContext) -> Option<String> {
    if qualified.contains('\\') {
        return None;
    }
    context
        .models()?
        .language(ModelLanguage::Php)?
        .facts
        .alias(qualified)
        .map(str::to_string)
}

/// The fully qualified name `written` denotes in `file` at `line`: `\A\B`
/// as is, a name whose first segment a `use` imports through that import,
/// anything else inside the file's namespace.
pub(crate) fn qualified_name(
    written: &str,
    file: &str,
    line: u32,
    context: &dyn ResolutionContext,
) -> String {
    qualify(
        written,
        &context.get_import_mappings(file, Language::Php),
        || namespace_at(file, line, context),
    )
}

fn qualify(
    written: &str,
    imports: &[ImportMapping],
    namespace: impl FnOnce() -> Option<String>,
) -> String {
    if let Some(absolute) = written.strip_prefix('\\') {
        return absolute.to_string();
    }
    let (first, rest) = written
        .split_once('\\')
        .map_or((written, ""), |(first, rest)| (first, rest));
    // A bare `use Name;` is a class body using a trait (the import scan
    // sees those too), not where `Name` lives.
    let imported = imports.iter().find(|import| {
        import.source.contains('\\') && import.local_name.eq_ignore_ascii_case(first)
    });
    match imported {
        Some(import) if rest.is_empty() => import.source.clone(),
        Some(import) => format!("{}\\{rest}", import.source),
        None => match namespace() {
            Some(namespace) => format!("{namespace}\\{written}"),
            None => written.to_string(),
        },
    }
}

/// The parent class and the traits that the declaration of the class or
/// trait `name` in the PHP `source` names, fully qualified — read from the
/// text alone (a vendor file outside any index).
pub(crate) fn declared_ancestors(source: &str, name: &str) -> Vec<String> {
    static DECLARATION_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:class|trait)\s+([A-Za-z_]\w*)").expect("valid declaration regex")
    });
    let source = strip_comments_for_regex(source, CommentLang::Php);
    let Some(at) = DECLARATION_RE
        .captures_iter(&source)
        .find(|captures| captures[1].eq_ignore_ascii_case(name))
        .and_then(|captures| captures.get(0))
    else {
        return Vec::new();
    };
    let declaration = &source[at.start()..];
    let (header, body) = declaration.split_once('{').unwrap_or((declaration, ""));
    let imports = extract_import_mappings("", &source[..at.start()], Language::Php);
    let namespace = || {
        NAMESPACE_RE
            .captures(&source)
            .map(|captures| captures[1].to_string())
    };
    EXTENDS_RE
        .captures(header)
        .map(|captures| captures[1].to_string())
        .into_iter()
        .chain(TRAIT_USE_RE.captures_iter(body).flat_map(|captures| {
            captures[1]
                .split(',')
                .map(|name| name.trim().to_string())
                .collect::<Vec<_>>()
        }))
        .map(|written| qualify(&written, &imports, namespace))
        .collect()
}

/// `class` and what it inherits from in the project; see [`Lineage`].
pub(crate) fn lineage(class: Node, context: &dyn ResolutionContext) -> Lineage {
    let mut lineage = Lineage {
        members: Vec::new(),
        external_parent: None,
        external_traits: Vec::new(),
    };
    let mut seen = HashSet::new();
    let mut next = Some(class);
    while let Some(class) = next.take() {
        if !seen.insert(class.id.clone()) {
            break;
        }
        let (extends, traits) = with_head(&class, context, |head| {
            (head.extends.clone(), head.traits.clone())
        });
        let file = class.file_path.clone();
        let line = class.start_line;
        lineage.members.push(class);
        add_traits(&traits, &file, line, context, &mut seen, &mut lineage);
        match extends.and_then(|parent| resolve_class_name(&parent, &file, line, context)) {
            Some(ClassName::Project(parent)) => next = Some(*parent),
            Some(ClassName::External(parent)) => lineage.external_parent = Some(parent),
            None => {}
        }
    }
    lineage
}

fn add_traits(
    traits: &[String],
    file: &str,
    line: u32,
    context: &dyn ResolutionContext,
    seen: &mut HashSet<String>,
    lineage: &mut Lineage,
) {
    for name in traits {
        let used = match resolve_class_name(name, file, line, context) {
            Some(ClassName::Project(used)) => used,
            Some(ClassName::External(used)) => {
                if !lineage.external_traits.contains(&used) {
                    lineage.external_traits.push(used);
                }
                continue;
            }
            None => continue,
        };
        if !seen.insert(used.id.clone()) {
            continue;
        }
        let used = *used;
        let nested = with_head(&used, context, |head| head.traits.clone());
        let (used_file, used_line) = (used.file_path.clone(), used.start_line);
        lineage.members.push(used);
        add_traits(&nested, &used_file, used_line, context, seen, lineage);
    }
}

/// The method `method` that a call on `lineage`'s class runs.
pub(crate) fn find_method(
    lineage: &Lineage,
    method: &str,
    context: &dyn ResolutionContext,
) -> Option<Node> {
    lineage.members.iter().find_map(|member| {
        let qualified = format!("{}::{method}", member.name);
        context
            .get_nodes_in_file_named(&member.file_path, method)
            .into_iter()
            .find(|node| node.kind == NodeKind::Method && node.qualified_name == qualified)
    })
}

/// The class-like declaration enclosing `line` of `file`.
pub(crate) fn enclosing_class(
    file: &str,
    line: u32,
    context: &dyn ResolutionContext,
) -> Option<Node> {
    context
        .scopes_enclosing_line(file, line)
        .into_iter()
        .find(is_class_like)
}

/// What `written` names at `line` of `file`: `self`/`static` the enclosing
/// class, `parent` its parent, else [`resolve_class_name`].
fn class_name_at(
    written: &str,
    file: &str,
    line: u32,
    context: &dyn ResolutionContext,
) -> Option<ClassName> {
    match written {
        "self" | "static" => {
            enclosing_class(file, line, context).map(|class| ClassName::Project(Box::new(class)))
        }
        "parent" => {
            let enclosing = enclosing_class(file, line, context)?;
            let parent = with_head(&enclosing, context, |head| head.extends.clone())?;
            resolve_class_name(&parent, &enclosing.file_path, enclosing.start_line, context)
        }
        _ => resolve_class_name(written, file, line, context),
    }
}

/// The project class `written` names at `line` of `file`, as
/// [`class_name_at`] reads it.
pub(crate) fn class_named(
    written: &str,
    file: &str,
    line: u32,
    context: &dyn ResolutionContext,
) -> Option<Node> {
    match class_name_at(written, file, line, context)? {
        ClassName::Project(class) => Some(*class),
        ClassName::External(_) => None,
    }
}

/// The method `method` that a call on `lineage`'s class runs, else its
/// declaration in an interface the class or an ancestor implements (an
/// abstract class need not declare it).
pub(crate) fn find_declared(
    lineage: &Lineage,
    method: &str,
    context: &dyn ResolutionContext,
) -> Option<Node> {
    if let Some(found) = find_method(lineage, method, context) {
        return Some(found);
    }
    let mut seen = HashSet::new();
    let mut pending: Vec<Node> = lineage.members.clone();
    while let Some(class) = pending.pop() {
        let interfaces = with_head(&class, context, |head| head.interfaces.clone());
        for name in interfaces {
            let Some(ClassName::Project(interface)) =
                resolve_class_name(&name, &class.file_path, class.start_line, context)
            else {
                continue;
            };
            if !seen.insert(interface.id.clone()) {
                continue;
            }
            let qualified = format!("{}::{method}", interface.name);
            let declared = context
                .get_nodes_in_file_named(&interface.file_path, method)
                .into_iter()
                .find(|node| node.kind == NodeKind::Method && node.qualified_name == qualified);
            if declared.is_some() {
                return declared;
            }
            pending.push(*interface);
        }
    }
    None
}

/// A PHP `Scope::m()` call (`None` for any other reference, a chain
/// `A::b().c` included): what it runs. `self::`/`static::` name the
/// enclosing class, `parent::` its parent; `$class::m()` is unknown.
pub(crate) fn static_call(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<StaticCall> {
    if reference.language != Language::Php || reference.reference_kind != EdgeKind::Calls {
        return None;
    }
    let (scope, method) = reference.reference_name.rsplit_once("::")?;
    if !is_identifier(method) {
        return None;
    }
    let class = match scope {
        _ if scope.starts_with('$') => None,
        "self" | "static" | "parent" => {
            class_name_at(scope, &reference.file_path, reference.line, context)
        }
        _ if is_class_path(scope) => {
            class_name_at(scope, &reference.file_path, reference.line, context)
        }
        _ => return None,
    };
    let Some(ClassName::Project(class)) = class else {
        return Some(StaticCall::Unknown);
    };
    let lineage = lineage(*class, context);
    Some(match find_method(&lineage, method, context) {
        Some(method) => StaticCall::Method(Box::new(method)),
        None => StaticCall::Undeclared(lineage),
    })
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
