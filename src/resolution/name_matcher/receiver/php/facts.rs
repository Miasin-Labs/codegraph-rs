//! The types a PHP file writes down, read once per file with tree-sitter
//! and kept by the resolution context (`get_file_derived`): each class's
//! property types, method return types and relations, and each function's
//! parameter types and variable bindings. Types stay as written; the
//! caller resolves them in the file's namespace.

use std::collections::HashMap;
use std::sync::Arc;

use tree_sitter::Node as Syntax;

use super::chain::{self, Chain, Head};
use crate::extraction::grammars::create_parser;
use crate::extraction::languages::php::accesses::string_literal;
use crate::resolution::frameworks::laravel::eloquent::Eloquent;
use crate::resolution::types::ResolutionContext;
use crate::types::Language;

/// One member of a written type: a class name, or a list of a class
/// (`Task[]`, `Collection<int, Task>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Member {
    Class(String),
    Each(String),
}

/// A type as written at `line`; a union lists its non-scalar members.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Written {
    pub(super) line: u32,
    pub(super) members: Vec<Member>,
}

/// What a variable was bound to at a line.
#[derive(Debug, Clone)]
pub(super) enum Binding {
    /// `$x = <expression>`.
    Assigned(String),
    /// `foreach (<expression> as $x)`.
    Each(String),
    /// `/** @var T $x */`.
    Declared(Written),
    /// `$x->scope()->where(..);` as a statement: what it does to a query
    /// builder held in `$x`.
    Applied(String),
}

/// A relation a model method returns: `$this->hasMany(Task::class)`.
#[derive(Debug, Clone)]
pub(super) struct Relation {
    pub(super) many: bool,
    pub(super) related: Written,
}

#[derive(Debug, Default)]
pub(super) struct MethodTypes {
    pub(super) returns: Option<Written>,
    pub(super) relation: Option<Relation>,
}

#[derive(Debug, Default)]
pub(super) struct ClassTypes {
    pub(super) properties: HashMap<String, Written>,
    /// `$this->p = <expression>` anywhere in the class, with its line.
    pub(super) assigned: HashMap<String, Vec<(u32, String)>>,
    pub(super) methods: HashMap<String, MethodTypes>,
    /// A model's `protected $table = '...'`.
    pub(super) table: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScopeKind {
    Function,
    /// `function () use ($a) {}`: sees the enclosing scope's `use`d names.
    Closure,
    /// `fn () => ...`: sees the whole enclosing scope.
    Arrow,
}

#[derive(Debug)]
pub(super) struct Scope {
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) kind: ScopeKind,
    /// A method's name.
    pub(super) name: Option<String>,
    pub(super) first_param: Option<String>,
    pub(super) uses: Vec<String>,
    pub(super) params: HashMap<String, Written>,
    /// Each variable's bindings in line order.
    pub(super) bindings: HashMap<String, Vec<(u32, Binding)>>,
}

#[derive(Debug, Default)]
pub(super) struct FileTypes {
    pub(super) classes: HashMap<String, ClassTypes>,
    /// In source order of their start lines.
    pub(super) scopes: Vec<Scope>,
}

impl FileTypes {
    /// The scope enclosing `line` most closely and its enclosing scopes,
    /// innermost first.
    pub(super) fn scopes_at(&self, line: u32) -> impl Iterator<Item = &Scope> {
        let after = self.scopes.partition_point(|scope| scope.start <= line);
        self.scopes[..after]
            .iter()
            .rev()
            .filter(move |scope| scope.end >= line)
    }
}

/// The type facts of `file`.
pub(super) fn file_types(
    file: &str,
    context: &dyn ResolutionContext,
) -> Arc<dyn std::any::Any + Send + Sync> {
    context.get_file_derived(file, "php-type-facts", &mut || {
        Arc::new(
            context
                .read_file_arc(file)
                .map(|source| read_file_types(&source, Eloquent::of(context)))
                .unwrap_or_default(),
        )
    })
}

pub(super) fn read_file_types(source: &str, eloquent: Eloquent<'_>) -> FileTypes {
    let mut types = FileTypes::default();
    let Some(tree) = create_parser(Language::Php).and_then(|mut parser| parser.parse(source, None))
    else {
        return types;
    };
    let mut walk = Walk {
        source,
        eloquent,
        types: &mut types,
        classes: Vec::new(),
        scopes: Vec::new(),
    };
    walk.children(tree.root_node());
    types.scopes.sort_by_key(|scope| scope.start);
    types
}

struct Walk<'s, 't> {
    source: &'s str,
    eloquent: Eloquent<'t>,
    types: &'t mut FileTypes,
    classes: Vec<String>,
    scopes: Vec<usize>,
}

fn line(node: Syntax<'_>) -> u32 {
    node.start_position().row as u32 + 1
}

impl<'s> Walk<'s, '_> {
    fn text(&self, node: Syntax<'_>) -> &'s str {
        node.utf8_text(self.source.as_bytes()).unwrap_or("")
    }

    /// Visits `node`'s children in order, handing each the docblock
    /// written right before it.
    fn children(&mut self, node: Syntax<'_>) {
        let mut cursor = node.walk();
        let mut doc: Option<Syntax<'_>> = None;
        for child in node.named_children(&mut cursor) {
            if child.kind() == "comment" {
                let is_doc = self.text(child).starts_with("/**");
                if is_doc {
                    self.inline_var_doc(child);
                }
                doc = is_doc.then_some(child);
                continue;
            }
            self.visit(child, doc.take());
        }
    }

    fn visit(&mut self, node: Syntax<'_>, doc: Option<Syntax<'_>>) {
        crate::ensure_sufficient_stack(|| self.visit_inner(node, doc));
    }

    fn visit_inner(&mut self, node: Syntax<'_>, doc: Option<Syntax<'_>>) {
        match node.kind() {
            "class_declaration"
            | "trait_declaration"
            | "interface_declaration"
            | "enum_declaration" => {
                let Some(name) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name).to_string();
                let class = self.types.classes.entry(name.clone()).or_default();
                if let Some(doc) = doc {
                    let text = doc.utf8_text(self.source.as_bytes()).unwrap_or("");
                    for tag in doc_tags(text, line(doc)) {
                        if matches!(tag.tag, "property" | "property-read") {
                            if let Some(var) = tag.var {
                                class
                                    .properties
                                    .entry(var.to_string())
                                    .or_insert(tag.written);
                            }
                        }
                    }
                }
                self.classes.push(name);
                if let Some(body) = node.child_by_field_name("body") {
                    self.children(body);
                }
                self.classes.pop();
            }
            "property_declaration" => self.property(node, doc),
            "method_declaration" | "function_definition" => {
                self.function(node, doc, ScopeKind::Function)
            }
            "anonymous_function" => self.function(node, None, ScopeKind::Closure),
            "arrow_function" => self.function(node, None, ScopeKind::Arrow),
            "expression_statement" => {
                match node
                    .named_child(0)
                    .filter(|child| child.kind() == "assignment_expression")
                {
                    Some(assignment) => {
                        self.assignment(assignment, doc);
                        self.children(assignment);
                    }
                    None => {
                        self.applied(node);
                        self.children(node);
                    }
                }
            }
            "assignment_expression" => {
                self.assignment(node, None);
                self.children(node);
            }
            "foreach_statement" => {
                self.foreach(node);
                self.children(node);
            }
            _ => self.children(node),
        }
    }

    fn class(&mut self) -> Option<&mut ClassTypes> {
        let name = self.classes.last()?;
        self.types.classes.get_mut(name)
    }

    fn scope(&mut self) -> Option<&mut Scope> {
        let index = *self.scopes.last()?;
        self.types.scopes.get_mut(index)
    }

    fn property(&mut self, node: Syntax<'_>, doc: Option<Syntax<'_>>) {
        let mut cursor = node.walk();
        let table = node
            .named_children(&mut cursor)
            .filter(|child| child.kind() == "property_element")
            .find(|element| {
                element
                    .child_by_field_name("name")
                    .is_some_and(|name| self.text(name) == "$table")
            })
            .and_then(|element| element.child_by_field_name("default_value"))
            .and_then(|value| string_literal(value, self.source));
        if let (Some(table), Some(class)) = (table, self.class()) {
            class.table = Some(table.to_string());
        }
        let declared = node
            .child_by_field_name("type")
            .and_then(|written| parse_written(self.text(written), line(written)));
        let documented = doc.and_then(|doc| {
            doc_tags(self.text(doc), line(doc))
                .into_iter()
                .find(|tag| tag.tag == "var")
                .map(|tag| tag.written)
        });
        let Some(written) = declared.or(documented) else {
            return;
        };
        let mut cursor = node.walk();
        let names: Vec<String> = node
            .named_children(&mut cursor)
            .filter(|child| child.kind() == "property_element")
            .filter_map(|element| element.child_by_field_name("name"))
            .map(|name| self.text(name).trim_start_matches('$').to_string())
            .collect();
        if let Some(class) = self.class() {
            for name in names {
                class.properties.insert(name, written.clone());
            }
        }
    }

    fn function(&mut self, node: Syntax<'_>, doc: Option<Syntax<'_>>, kind: ScopeKind) {
        let tags = doc
            .map(|doc| doc_tags(self.text(doc), line(doc)))
            .unwrap_or_default();
        let mut scope = Scope {
            start: line(node),
            end: node.end_position().row as u32 + 1,
            kind,
            name: (node.kind() == "method_declaration")
                .then(|| node.child_by_field_name("name"))
                .flatten()
                .map(|name| self.text(name).to_string()),
            first_param: None,
            uses: Vec::new(),
            params: HashMap::new(),
            bindings: HashMap::new(),
        };
        let mut promoted = Vec::new();
        if let Some(parameters) = node.child_by_field_name("parameters") {
            let mut cursor = parameters.walk();
            for parameter in parameters.named_children(&mut cursor) {
                let Some(name) = parameter.child_by_field_name("name") else {
                    continue;
                };
                let name = self.text(name).trim_start_matches(['&', '$']);
                scope.first_param.get_or_insert_with(|| name.to_string());
                let written = parameter
                    .child_by_field_name("type")
                    .and_then(|written| parse_written(self.text(written), line(written)))
                    .or_else(|| {
                        tags.iter()
                            .find(|tag| tag.tag == "param" && tag.var == Some(name))
                            .map(|tag| tag.written.clone())
                    });
                if let Some(written) = written {
                    if parameter.kind() == "property_promotion_parameter" {
                        promoted.push((name.to_string(), written.clone()));
                    }
                    scope.params.insert(name.to_string(), written);
                }
            }
        }
        if kind == ScopeKind::Closure {
            let mut cursor = node.walk();
            for clause in node
                .named_children(&mut cursor)
                .filter(|child| child.kind() == "anonymous_function_use_clause")
            {
                let mut inner = clause.walk();
                scope.uses.extend(
                    clause
                        .named_children(&mut inner)
                        .map(|used| self.text(used).trim_start_matches(['&', '$']).to_string()),
                );
            }
        }
        if node.kind() == "method_declaration" {
            let name = node
                .child_by_field_name("name")
                .map(|name| self.text(name).to_string());
            let returns = node
                .child_by_field_name("return_type")
                .and_then(|written| parse_written(self.text(written), line(written)))
                .or_else(|| {
                    tags.iter()
                        .find(|tag| tag.tag == "return")
                        .map(|tag| tag.written.clone())
                });
            let relation = node
                .child_by_field_name("body")
                .and_then(|body| self.relation(body));
            if let (Some(name), Some(class)) = (name, self.class()) {
                class.properties.extend(promoted);
                class
                    .methods
                    .insert(name, MethodTypes { returns, relation });
            }
        }
        self.types.scopes.push(scope);
        self.scopes.push(self.types.scopes.len() - 1);
        if let Some(body) = node.child_by_field_name("body") {
            if kind == ScopeKind::Arrow {
                self.visit(body, None);
            } else {
                self.children(body);
            }
        }
        self.scopes.pop();
    }

    /// The relation a method body returns: `return $this->hasMany(X::class)`,
    /// possibly with more calls chained on it.
    fn relation(&self, body: Syntax<'_>) -> Option<Relation> {
        let mut cursor = body.walk();
        let returned = body
            .named_children(&mut cursor)
            .find(|statement| statement.kind() == "return_statement")?
            .named_child(0)?;
        let mut call = returned;
        while call.kind() == "member_call_expression" {
            let object = call.child_by_field_name("object")?;
            if self.text(object) == "$this" {
                break;
            }
            call = object;
        }
        if call.kind() != "member_call_expression" {
            return None;
        }
        let many = self
            .eloquent
            .relation_constructor(self.text(call.child_by_field_name("name")?))?;
        let first = call.child_by_field_name("arguments")?.named_child(0)?;
        let value = first.named_child(0).unwrap_or(first);
        let related = match value.kind() {
            "class_constant_access_expression" => {
                let text = self.text(value);
                text.strip_suffix("::class")?.trim().to_string()
            }
            "string" | "encapsed_string" => {
                let text = self
                    .text(value)
                    .trim_matches(['\'', '"'])
                    .replace("\\\\", "\\");
                format!("\\{}", text.trim_start_matches('\\'))
            }
            _ => return None,
        };
        Some(Relation {
            many,
            related: Written {
                line: line(value),
                members: vec![Member::Class(related)],
            },
        })
    }

    fn assignment(&mut self, node: Syntax<'_>, doc: Option<Syntax<'_>>) {
        let (Some(left), Some(right)) = (
            node.child_by_field_name("left"),
            node.child_by_field_name("right"),
        ) else {
            return;
        };
        let at = line(node);
        let value = self.text(right).to_string();
        match left.kind() {
            "variable_name" => {
                let name = self.text(left).trim_start_matches('$').to_string();
                let declared = doc.and_then(|doc| {
                    doc_tags(self.text(doc), line(doc))
                        .into_iter()
                        .find(|tag| tag.tag == "var" && tag.var.is_none_or(|var| var == name))
                        .map(|tag| tag.written)
                });
                let binding = match declared {
                    Some(written) => Binding::Declared(written),
                    None => Binding::Assigned(value),
                };
                if let Some(scope) = self.scope() {
                    scope.bindings.entry(name).or_default().push((at, binding));
                }
            }
            "member_access_expression" => {
                let object = left.child_by_field_name("object");
                let name = left.child_by_field_name("name");
                if let (Some(object), Some(name)) = (object, name) {
                    if self.text(object) == "$this" && name.kind() == "name" {
                        let property = self.text(name).to_string();
                        if let Some(class) = self.class() {
                            class
                                .assigned
                                .entry(property)
                                .or_default()
                                .push((at, value));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn applied(&mut self, statement: Syntax<'_>) {
        let Some(call) = statement.named_child(0).filter(|call| {
            matches!(
                call.kind(),
                "member_call_expression" | "nullsafe_member_call_expression"
            )
        }) else {
            return;
        };
        let text = self.text(call);
        let Some(Chain {
            head: Head::Var(name),
            ..
        }) = chain::parse(text)
        else {
            return;
        };
        let name = name.to_string();
        let at = line(statement);
        if let Some(scope) = self.scope() {
            scope
                .bindings
                .entry(name)
                .or_default()
                .push((at, Binding::Applied(text.to_string())));
        }
    }

    fn foreach(&mut self, node: Syntax<'_>) {
        let (Some(iterated), Some(mut value)) = (node.named_child(0), node.named_child(1)) else {
            return;
        };
        if value.kind() == "pair" {
            let Some(last) =
                value.named_child((value.named_child_count() as u32).saturating_sub(1))
            else {
                return;
            };
            value = last;
        }
        if value.kind() == "by_ref" {
            let Some(inner) = value.named_child(0) else {
                return;
            };
            value = inner;
        }
        if value.kind() != "variable_name" {
            return;
        }
        let name = self.text(value).trim_start_matches('$').to_string();
        let iterated = self.text(iterated).to_string();
        let at = line(node);
        if let Some(scope) = self.scope() {
            scope
                .bindings
                .entry(name)
                .or_default()
                .push((at, Binding::Each(iterated)));
        }
    }

    /// `/** @var T $x */` on its own: binds `$x` from that line.
    fn inline_var_doc(&mut self, comment: Syntax<'_>) {
        if self.scopes.is_empty() {
            return;
        }
        let at = line(comment);
        let tags = doc_tags(self.text(comment), at);
        for tag in tags {
            if let (Some(var), "var") = (tag.var, tag.tag) {
                let var = var.to_string();
                if let Some(scope) = self.scope() {
                    scope
                        .bindings
                        .entry(var)
                        .or_default()
                        .push((at, Binding::Declared(tag.written)));
                }
            }
        }
    }
}

struct Tag<'a> {
    tag: &'a str,
    written: Written,
    var: Option<&'a str>,
}

/// The `@var`/`@param`/`@return`/`@property` tags of a docblock.
fn doc_tags(doc: &str, start_line: u32) -> Vec<Tag<'_>> {
    let mut tags = Vec::new();
    for (offset, text) in doc.lines().enumerate() {
        let Some(at) = text.find('@') else {
            continue;
        };
        let rest = &text[at + 1..];
        let tag_end = rest
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'))
            .unwrap_or(rest.len());
        let tag = &rest[..tag_end];
        if !matches!(
            tag,
            "var" | "param" | "return" | "property" | "property-read"
        ) {
            continue;
        }
        let rest = rest[tag_end..].trim_start();
        let mut depth = 0i32;
        let type_end = rest
            .char_indices()
            .find(|&(_, ch)| {
                match ch {
                    '<' | '{' | '(' => depth += 1,
                    '>' | '}' | ')' => depth -= 1,
                    _ => {}
                }
                depth <= 0 && ch.is_whitespace()
            })
            .map_or(rest.len(), |(index, _)| index);
        let line = start_line + offset as u32;
        let Some(written) = parse_written(&rest[..type_end], line) else {
            continue;
        };
        let var = rest[type_end..]
            .trim_start()
            .strip_prefix('$')
            .map(|var| {
                let end = var
                    .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                    .unwrap_or(var.len());
                &var[..end]
            })
            .filter(|var| !var.is_empty());
        tags.push(Tag { tag, written, var });
    }
    tags
}

/// The class-typed members of a written type: `?Contact`, `Contact|null`,
/// `Task[]`, `Collection<int, Task>`, `static`. Scalars, `null`,
/// intersections and unknown generics name nothing.
pub(super) fn parse_written(text: &str, line: u32) -> Option<Written> {
    let mut members = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut parts = Vec::new();
    for (index, ch) in text.char_indices() {
        match ch {
            '<' | '{' | '(' => depth += 1,
            '>' | '}' | ')' => depth -= 1,
            '|' if depth == 0 => {
                parts.push(&text[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    for part in parts {
        let part = part.trim().trim_start_matches('?').trim();
        if let Some(element) = part.strip_suffix("[]") {
            if is_class_name(element) {
                members.push(Member::Each(element.to_string()));
            }
        } else if let Some((base, arguments)) = part.split_once('<') {
            let list = base.rsplit('\\').next().unwrap_or(base);
            let element = arguments
                .strip_suffix('>')
                .and_then(|arguments| arguments.rsplit(',').next())
                .map(str::trim);
            if matches!(
                list,
                "Collection"
                    | "EloquentCollection"
                    | "array"
                    | "iterable"
                    | "list"
                    | "LazyCollection"
            ) {
                if let Some(element) = element.filter(|element| is_class_name(element)) {
                    members.push(Member::Each(element.to_string()));
                }
            }
        } else if matches!(part, "static" | "self" | "$this") || is_class_name(part) {
            members.push(Member::Class(part.to_string()));
        }
    }
    (!members.is_empty()).then_some(Written { line, members })
}

fn is_class_name(text: &str) -> bool {
    const SCALARS: &[&str] = &[
        "array", "bool", "boolean", "callable", "false", "float", "int", "integer", "iterable",
        "mixed", "never", "null", "object", "resource", "string", "true", "void", "double",
    ];
    let bare = text.trim_start_matches('\\');
    !bare.is_empty()
        && !SCALARS.contains(&bare.to_ascii_lowercase().as_str())
        && bare.split('\\').all(|segment| {
            segment
                .chars()
                .next()
                .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
                && segment
                    .chars()
                    .all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::rules::models;

    #[test]
    fn reads_written_types() {
        let source = r#"<?php
namespace App;

/**
 * @property-read Contact $owner
 */
class Note extends Model
{
    private ?Mailer $mailer;
    /** @var Clock */
    protected $clock;

    public function __construct(private Repo $repo, $plain) {}

    public function tasks(): HasMany
    {
        return $this->hasMany(Task::class)->orderBy('id');
    }

    /** @return Collection<int, Task> */
    public function open($a)
    {
        $this->mailer = new Mailer();
        /** @var Task $t */
        $t = make();
        foreach ($this->tasks as $k => $task) {
            $task->done();
        }
        $f = function (Task $x) use ($t) { return $x; };
        return $t;
    }
}
"#;
        let types = read_file_types(source, Eloquent::from_models(models::global()));
        let note = &types.classes["Note"];
        let class = |written: &Written| written.members.clone();
        assert_eq!(
            class(&note.properties["owner"]),
            vec![Member::Class("Contact".into())]
        );
        assert_eq!(
            class(&note.properties["mailer"]),
            vec![Member::Class("Mailer".into())]
        );
        assert_eq!(
            class(&note.properties["clock"]),
            vec![Member::Class("Clock".into())]
        );
        assert_eq!(
            class(&note.properties["repo"]),
            vec![Member::Class("Repo".into())]
        );
        assert_eq!(note.assigned["mailer"][0].1, "new Mailer()");
        let tasks = note.methods["tasks"].relation.as_ref().unwrap();
        assert!(tasks.many);
        assert_eq!(tasks.related.members, vec![Member::Class("Task".into())]);
        assert_eq!(
            note.methods["open"].returns.as_ref().unwrap().members,
            vec![Member::Each("Task".into())]
        );
        let open = types.scopes_at(23).next().unwrap();
        assert!(matches!(open.bindings["t"][0].1, Binding::Declared(_)));
        assert!(
            matches!(&open.bindings["task"][0].1, Binding::Each(text) if text == "$this->tasks")
        );
        let closure = types.scopes_at(29).next().unwrap();
        assert_eq!(closure.kind, ScopeKind::Closure);
        assert_eq!(closure.uses, vec!["t".to_string()]);
        assert!(closure.params.contains_key("x"));
    }
}
