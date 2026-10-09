//! PHP member reads and writes: `$x->p`, `$x?->p`, `X::$p`, and the
//! attributes an Eloquent mass-assignment call writes
//! (`User::create(['is_admin' => true])`, `$user->update($request->all())`).

use serde_json::Value;

use crate::extraction::tree_sitter_helpers::get_node_text;
use crate::extraction::tree_sitter_types::{Access, SyntaxNode};
use crate::types::{EdgeKind, Metadata};

/// Metadata of a mass-assignment write whose attributes are not written
/// out: the reference names the call, its target is the model.
pub const MASS_ASSIGNMENT: &str = "massAssignment";
/// Metadata naming the attribute a mass-assignment call's array literal
/// writes; the reference names the call.
pub const ATTRIBUTE: &str = "attribute";

/// Eloquent calls whose arguments are attributes to write, with how many
/// leading arguments are (`firstOrCreate($match, $values)`).
const MASS_ASSIGNMENT_CALLS: &[(&str, usize)] = &[
    ("create", 1),
    ("createOrFirst", 2),
    ("createQuietly", 1),
    ("fill", 1),
    ("firstOrCreate", 2),
    ("firstOrNew", 2),
    ("forceCreate", 1),
    ("forceCreateQuietly", 1),
    ("forceFill", 1),
    ("make", 1),
    ("update", 1),
    ("updateOrCreate", 2),
    ("updateQuietly", 1),
];

/// Expressions that may hold an array of attributes (literals and closures
/// do not).
const OPAQUE_VALUES: &[&str] = &[
    "function_call_expression",
    "member_access_expression",
    "member_call_expression",
    "nullsafe_member_access_expression",
    "nullsafe_member_call_expression",
    "scoped_call_expression",
    "scoped_property_access_expression",
    "subscript_expression",
    "variable_name",
];

pub(super) fn accesses(node: SyntaxNode<'_>, source: &str) -> Vec<Access> {
    match node.kind() {
        "member_access_expression" | "nullsafe_member_access_expression" => {
            let (Some(object), Some(name)) = (
                node.child_by_field_name("object"),
                node.child_by_field_name("name")
                    .filter(|name| name.kind() == "name"),
            ) else {
                return Vec::new();
            };
            let receiver = get_node_text(object, source);
            let receiver = receiver.strip_prefix('$').unwrap_or(receiver);
            let written = format!("{receiver}.{}", get_node_text(name, source));
            vec![Access::at(written, access_kind(node), name)]
        }
        "scoped_property_access_expression" => {
            let (Some(scope), Some(name)) = (
                node.child_by_field_name("scope"),
                node.child_by_field_name("name")
                    .filter(|name| name.kind() == "variable_name"),
            ) else {
                return Vec::new();
            };
            let written = format!(
                "{}::{}",
                get_node_text(scope, source),
                get_node_text(name, source)
            );
            vec![Access::at(written, access_kind(node), name)]
        }
        "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression" => {
            mass_assignment_call(node, source)
        }
        "object_creation_expression" => constructed(node, source),
        _ => Vec::new(),
    }
}

/// Whether the member `node` is assigned (`=`, `+=`, `[..] =`, `++`) or
/// unset, else read.
fn access_kind(node: SyntaxNode<'_>) -> EdgeKind {
    let mut target = node;
    while let Some(parent) = target.parent() {
        let written = match parent.kind() {
            "subscript_expression" if parent.named_child(0) == Some(target) => {
                target = parent;
                continue;
            }
            "assignment_expression"
            | "augmented_assignment_expression"
            | "reference_assignment_expression" => {
                parent.child_by_field_name("left") == Some(target)
            }
            "update_expression" | "unset_statement" => true,
            _ => false,
        };
        return if written {
            EdgeKind::Writes
        } else {
            EdgeKind::Reads
        };
    }
    EdgeKind::Reads
}

/// `$model->update([...])`, `Model::create($data)`: the call's name as a
/// call reference writes it (`model.update`, `Model::create`).
fn mass_assignment_call(node: SyntaxNode<'_>, source: &str) -> Vec<Access> {
    let Some(name) = node.child_by_field_name("name") else {
        return Vec::new();
    };
    let method = get_node_text(name, source);
    let Some(&(_, count)) = MASS_ASSIGNMENT_CALLS
        .iter()
        .find(|(candidate, _)| *candidate == method)
    else {
        return Vec::new();
    };
    let Some(receiver) = node
        .child_by_field_name("object")
        .or_else(|| node.child_by_field_name("scope"))
    else {
        return Vec::new();
    };
    let receiver = get_node_text(receiver, source);
    let call = if node.kind() == "scoped_call_expression" {
        format!("{receiver}::{method}")
    } else {
        match receiver.strip_prefix('$').unwrap_or(receiver) {
            "this" => method.to_string(),
            receiver => format!("{receiver}.{method}"),
        }
    };
    let arguments = node.child_by_field_name("arguments");
    written_attributes(&call, name, arguments, count, source)
}

/// `new Model([...])`, written as `Model::__construct`. Only an array
/// literal counts: most constructors take other arguments.
fn constructed(node: SyntaxNode<'_>, source: &str) -> Vec<Access> {
    let mut cursor = node.walk();
    let children: Vec<_> = node.named_children(&mut cursor).collect();
    let Some(class) = children
        .iter()
        .find(|child| matches!(child.kind(), "name" | "qualified_name" | "relative_name"))
    else {
        return Vec::new();
    };
    let arguments = children
        .iter()
        .find(|child| child.kind() == "arguments")
        .copied();
    let literal = arguments
        .and_then(|arguments| arguments.named_child(0))
        .and_then(|argument| argument.named_child(0))
        .is_some_and(|value| value.kind() == "array_creation_expression");
    if !literal {
        return Vec::new();
    }
    let call = format!("{}::__construct", get_node_text(*class, source));
    written_attributes(&call, *class, arguments, 1, source)
}

/// The writes of a call named `call` whose first `count` arguments are
/// attributes: one per string key of an array literal, and one mass
/// assignment (at `anchor`) when any of them is not written out.
fn written_attributes(
    call: &str,
    anchor: SyntaxNode<'_>,
    arguments: Option<SyntaxNode<'_>>,
    count: usize,
    source: &str,
) -> Vec<Access> {
    let Some(arguments) = arguments else {
        return Vec::new();
    };
    let mut cursor = arguments.walk();
    let values: Vec<_> = arguments
        .named_children(&mut cursor)
        .filter(|argument| {
            argument.kind() == "argument" && argument.child_by_field_name("name").is_none()
        })
        .take(count)
        .filter_map(|argument| argument.named_child(0))
        .collect();
    let mut accesses = Vec::new();
    let mut opaque = false;
    for value in values {
        if value.kind() != "array_creation_expression" {
            opaque |= OPAQUE_VALUES.contains(&value.kind());
            continue;
        }
        let mut cursor = value.walk();
        for element in value.named_children(&mut cursor) {
            let key = element
                .named_child(0)
                .filter(|_| element.named_child_count() == 2)
                .and_then(|key| string_literal(key, source).map(|text| (key, text)));
            match key {
                Some((key, attribute)) => {
                    let mut access = Access::at(call.to_string(), EdgeKind::Writes, key);
                    access.metadata = Some(Metadata::from_iter([(
                        ATTRIBUTE.to_string(),
                        Value::String(attribute.to_string()),
                    )]));
                    accesses.push(access);
                }
                None => opaque = true,
            }
        }
    }
    if opaque {
        let mut access = Access::at(call.to_string(), EdgeKind::Writes, anchor);
        access.metadata = Some(Metadata::from_iter([(
            MASS_ASSIGNMENT.to_string(),
            Value::Bool(true),
        )]));
        accesses.push(access);
    }
    accesses
}

/// The text of a plain `'...'`/`"..."` literal.
pub(crate) fn string_literal<'s>(node: SyntaxNode<'_>, source: &'s str) -> Option<&'s str> {
    if !matches!(node.kind(), "string" | "encapsed_string") {
        return None;
    }
    let mut cursor = node.walk();
    let mut parts = node.named_children(&mut cursor);
    match (parts.next(), parts.next()) {
        (Some(content), None) if content.kind() == "string_content" => {
            Some(get_node_text(content, source))
        }
        _ => None,
    }
}
