//! PHP member reads and writes: `$x->p`, `$x?->p`, `X::$p`.

use crate::extraction::tree_sitter_helpers::get_node_text;
use crate::extraction::tree_sitter_types::{Access, SyntaxNode};
use crate::types::EdgeKind;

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
