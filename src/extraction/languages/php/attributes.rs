//! Eloquent attributes as `field` nodes. A model's attributes are not
//! declared as PHP properties; they are listed in `$fillable`, `$guarded`,
//! `$hidden`, `$casts`/`casts()`, documented as `@property`, defined by
//! accessors and mutators, and created as table columns by migrations.

use std::collections::HashSet;

use super::accesses::string_literal;
use crate::extraction::tree_sitter_helpers::get_node_text;
use crate::extraction::tree_sitter_types::{ExtractorContext, NodeExtra, SyntaxNode};
use crate::types::NodeKind;

/// Blueprint methods whose first argument names the column they add.
const COLUMN_METHODS: &[&str] = &[
    "bigIncrements",
    "bigInteger",
    "binary",
    "boolean",
    "char",
    "date",
    "dateTime",
    "dateTimeTz",
    "decimal",
    "double",
    "enum",
    "float",
    "foreignId",
    "foreignUlid",
    "foreignUuid",
    "geography",
    "geometry",
    "id",
    "increments",
    "integer",
    "ipAddress",
    "json",
    "jsonb",
    "longText",
    "macAddress",
    "mediumIncrements",
    "mediumInteger",
    "mediumText",
    "set",
    "smallIncrements",
    "smallInteger",
    "softDeletes",
    "softDeletesTz",
    "string",
    "text",
    "time",
    "timeTz",
    "timestamp",
    "timestampTz",
    "tinyIncrements",
    "tinyInteger",
    "tinyText",
    "ulid",
    "unsignedBigInteger",
    "unsignedDecimal",
    "unsignedInteger",
    "unsignedMediumInteger",
    "unsignedSmallInteger",
    "unsignedTinyInteger",
    "uuid",
    "vector",
    "year",
];

/// Blueprint methods that add `<name>_id` and `<name>_type`.
const MORPH_METHODS: &[&str] = &[
    "morphs",
    "nullableMorphs",
    "nullableUlidMorphs",
    "nullableUuidMorphs",
    "ulidMorphs",
    "uuidMorphs",
];

/// Blueprint methods that add fixed columns when given no name.
const FIXED_COLUMNS: &[(&str, &[&str])] = &[
    ("id", &["id"]),
    ("nullableTimestamps", &["created_at", "updated_at"]),
    ("rememberToken", &["remember_token"]),
    ("softDeletes", &["deleted_at"]),
    ("softDeletesTz", &["deleted_at"]),
    ("timestamps", &["created_at", "updated_at"]),
    ("timestampsTz", &["created_at", "updated_at"]),
];

/// One attribute and where the class declares it.
struct Declared<'t> {
    anchor: SyntaxNode<'t>,
    sources: Vec<String>,
}

/// The attributes `class` declares, as `field` nodes under it; a name it
/// declares as a PHP property is that property already.
pub(super) fn synthesize<'t>(class: SyntaxNode<'t>, ctx: &mut dyn ExtractorContext) {
    let source = ctx.source();
    let mut found: Vec<(String, Declared<'t>)> = Vec::new();
    let mut add = |name: String, anchor: SyntaxNode<'t>, source: String| {
        if name.is_empty() || name == "*" {
            return;
        }
        match found.iter_mut().find(|(known, _)| *known == name) {
            Some((_, declared)) => declared.sources.push(source),
            None => found.push((
                name,
                Declared {
                    anchor,
                    sources: vec![source],
                },
            )),
        }
    };
    if let Some(doc) = class
        .prev_named_sibling()
        .filter(|doc| doc.kind() == "comment")
    {
        for line in get_node_text(doc, source).lines() {
            if let Some((tag, name, written)) = property_tag(line) {
                add(name.to_string(), doc, format!("@{tag} {written}"));
            }
        }
    }
    let Some(body) = class.child_by_field_name("body") else {
        return;
    };
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "property_declaration" => {
                let mut inner = member.walk();
                for element in member
                    .named_children(&mut inner)
                    .filter(|child| child.kind() == "property_element")
                {
                    let (Some(name), Some(value)) = (
                        element.child_by_field_name("name"),
                        element.child_by_field_name("default_value"),
                    ) else {
                        continue;
                    };
                    let list = get_node_text(name, source).trim_start_matches('$');
                    if matches!(list, "fillable" | "guarded" | "hidden" | "casts") {
                        listed(list, value, source, &mut add);
                    }
                }
            }
            "method_declaration" => {
                let Some(name) = member.child_by_field_name("name") else {
                    continue;
                };
                let method = get_node_text(name, source);
                if method == "casts" {
                    if let Some(returned) = returned_array(member) {
                        listed("casts", returned, source, &mut add);
                    }
                    continue;
                }
                let accessed = method
                    .strip_prefix("get")
                    .or_else(|| method.strip_prefix("set"))
                    .and_then(|rest| rest.strip_suffix("Attribute"))
                    .filter(|middle| middle.starts_with(|c: char| c.is_ascii_uppercase()));
                if let Some(middle) = accessed {
                    add(snake(middle), name, format!("{method}()"));
                    continue;
                }
                let returns_attribute =
                    member
                        .child_by_field_name("return_type")
                        .is_some_and(|written| {
                            let written = get_node_text(written, source);
                            written.rsplit('\\').next() == Some("Attribute")
                        });
                if returns_attribute {
                    add(snake(method), name, format!("{method}(): Attribute"));
                }
            }
            _ => {}
        }
    }
    let Some(class_id) = ctx.node_stack().last().cloned() else {
        return;
    };
    let Some(prefix) = ctx
        .nodes()
        .iter()
        .rev()
        .find(|node| node.id == class_id)
        .map(|class| format!("{}::", class.qualified_name))
    else {
        return;
    };
    for (name, declared) in found {
        let qualified = format!("{prefix}{name}");
        let is_property = ctx
            .nodes()
            .iter()
            .any(|node| node.kind == NodeKind::Field && node.qualified_name == qualified);
        if is_property {
            continue;
        }
        ctx.create_node(
            NodeKind::Field,
            &name,
            declared.anchor,
            NodeExtra {
                signature: Some(declared.sources.join(", ")),
                ..Default::default()
            },
        );
    }
}

/// `@property-read Type $name` in a docblock line: the tag, name and type.
fn property_tag(line: &str) -> Option<(&str, &str, &str)> {
    let rest = &line[line.find("@property")? + 1..];
    let (tag, rest) = rest.split_once(char::is_whitespace)?;
    if !matches!(tag, "property" | "property-read" | "property-write") {
        return None;
    }
    let rest = rest.trim_start();
    let (written, name) = match rest.strip_prefix('$') {
        Some(name) => ("", name),
        None => {
            let (written, name) = rest.split_once(char::is_whitespace)?;
            (written, name.trim_start().strip_prefix('$')?)
        }
    };
    let end = name
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(name.len());
    Some((tag, &name[..end], written))
}

/// The names an attribute list (`$fillable = ['a']`, `$casts = ['a' =>
/// 'bool']`) holds.
fn listed<'t>(
    list: &str,
    value: SyntaxNode<'t>,
    source: &str,
    add: &mut impl FnMut(String, SyntaxNode<'t>, String),
) {
    if value.kind() != "array_creation_expression" {
        return;
    }
    let mut cursor = value.walk();
    for element in value.named_children(&mut cursor) {
        let Some(first) = element.named_child(0) else {
            continue;
        };
        let Some(name) = string_literal(first, source) else {
            continue;
        };
        let described = match element.named_child(1) {
            Some(cast) => format!("${list} {}", get_node_text(cast, source)),
            None => format!("${list}"),
        };
        add(name.to_string(), first, described);
    }
}

/// The array literal a method body returns first.
fn returned_array(method: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    let body = method.child_by_field_name("body")?;
    let mut cursor = body.walk();
    let returned = body
        .named_children(&mut cursor)
        .find(|statement| statement.kind() == "return_statement")?
        .named_child(0)?;
    (returned.kind() == "array_creation_expression").then_some(returned)
}

/// The columns the migrations in `method` add (`Schema::create('users',
/// function (Blueprint $table) { $table->boolean('is_admin'); })`), as
/// `field` nodes named `users::is_admin`.
pub(super) fn migration_columns<'t>(method: SyntaxNode<'t>, ctx: &mut dyn ExtractorContext) {
    let source = ctx.source();
    let Some(body) = method.child_by_field_name("body") else {
        return;
    };
    if !get_node_text(body, source).contains("Schema::") {
        return;
    }
    let mut columns: Vec<(String, SyntaxNode<'t>, String)> = Vec::new();
    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
        let Some((table, blueprint, closure_body)) = schema_call(node, source) else {
            continue;
        };
        let mut inner = vec![closure_body];
        while let Some(node) = inner.pop() {
            let mut cursor = node.walk();
            inner.extend(node.named_children(&mut cursor));
            for (column, anchor) in added_columns(node, blueprint, source) {
                let call = get_node_text(node, source).to_string();
                columns.push((format!("{table}::{column}"), anchor, call));
            }
        }
    }
    columns.sort_by_key(|(_, anchor, _)| anchor.start_byte());
    let mut seen = HashSet::new();
    for (qualified, anchor, call) in columns {
        if !seen.insert(qualified.clone()) {
            continue;
        }
        let column = qualified
            .rsplit("::")
            .next()
            .unwrap_or(&qualified)
            .to_string();
        ctx.create_node(
            NodeKind::Field,
            &column,
            anchor,
            NodeExtra {
                signature: Some(call),
                qualified_name: Some(qualified),
                ..Default::default()
            },
        );
    }
}

/// `Schema::create|table('t', function (Blueprint $b) {..})`: the table, the
/// blueprint parameter (`$b`) and the closure body.
fn schema_call<'t, 's>(
    node: SyntaxNode<'t>,
    source: &'s str,
) -> Option<(&'s str, &'s str, SyntaxNode<'t>)> {
    if node.kind() != "scoped_call_expression" {
        return None;
    }
    let scope = get_node_text(node.child_by_field_name("scope")?, source);
    let method = get_node_text(node.child_by_field_name("name")?, source);
    if scope.rsplit('\\').next() != Some("Schema") || !matches!(method, "create" | "table") {
        return None;
    }
    let arguments = node.child_by_field_name("arguments")?;
    let table = string_literal(arguments.named_child(0)?.named_child(0)?, source)?;
    let closure = arguments.named_child(1)?.named_child(0)?;
    if !matches!(closure.kind(), "anonymous_function" | "arrow_function") {
        return None;
    }
    let blueprint = closure
        .child_by_field_name("parameters")?
        .named_child(0)?
        .child_by_field_name("name")?;
    let body = closure.child_by_field_name("body")?;
    Some((table, get_node_text(blueprint, source), body))
}

/// The columns a `$blueprint->m(..)` call adds, each with the node naming it.
fn added_columns<'t>(
    call: SyntaxNode<'t>,
    blueprint: &str,
    source: &str,
) -> Vec<(String, SyntaxNode<'t>)> {
    if call.kind() != "member_call_expression" {
        return Vec::new();
    }
    let (Some(object), Some(name)) = (
        call.child_by_field_name("object"),
        call.child_by_field_name("name"),
    ) else {
        return Vec::new();
    };
    if get_node_text(object, source) != blueprint {
        return Vec::new();
    }
    let method = get_node_text(name, source);
    let first = call
        .child_by_field_name("arguments")
        .and_then(|arguments| arguments.named_child(0))
        .and_then(|argument| argument.named_child(0));
    let named = first.and_then(|first| string_literal(first, source).map(|text| (first, text)));
    match named {
        Some((anchor, column)) if COLUMN_METHODS.contains(&method) => {
            vec![(column.to_string(), anchor)]
        }
        Some((anchor, base)) if MORPH_METHODS.contains(&method) => vec![
            (format!("{base}_id"), anchor),
            (format!("{base}_type"), anchor),
        ],
        Some(_) if method == "renameColumn" => call
            .child_by_field_name("arguments")
            .and_then(|arguments| arguments.named_child(1))
            .and_then(|argument| argument.named_child(0))
            .and_then(|to| string_literal(to, source).map(|text| vec![(text.to_string(), to)]))
            .unwrap_or_default(),
        Some(_) => Vec::new(),
        None if method == "foreignIdFor" => first
            .map(|first| get_node_text(first, source))
            .and_then(|class| class.strip_suffix("::class"))
            .map(|class| {
                let base = class.rsplit('\\').next().unwrap_or(class);
                vec![(format!("{}_id", snake(base)), name)]
            })
            .unwrap_or_default(),
        None if first.is_none() => FIXED_COLUMNS
            .iter()
            .find(|(fixed, _)| *fixed == method)
            .map(|(_, columns)| {
                columns
                    .iter()
                    .map(|column| (column.to_string(), name))
                    .collect()
            })
            .unwrap_or_default(),
        None => Vec::new(),
    }
}

/// Laravel's `Str::snake`: `FirstName` → `first_name`.
pub(crate) fn snake(studly: &str) -> String {
    let mut out = String::with_capacity(studly.len() + 4);
    for (index, ch) in studly.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if index > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}
