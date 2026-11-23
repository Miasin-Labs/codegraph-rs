//! PHP member reads and writes resolved on the receiver's type: `$x->p`
//! and `X::$p` are the property `p` the class (or what it inherits)
//! declares.

use super::{At, Infer, PhpType, chain};
use crate::resolution::php_classes::{Lineage, class_named, lineage};
use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::{EdgeKind, Language, Node, NodeKind};

/// What a PHP read or write reaches, decided by its receiver's type
/// (`Some(None)`: nothing in the project); `None` for other references.
pub(crate) fn match_access(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    if reference.language != Language::Php
        || !matches!(reference.reference_kind, EdgeKind::Reads | EdgeKind::Writes)
    {
        return None;
    }
    let at = At {
        file: &reference.file_path,
        line: reference.line,
    };
    let name = reference.reference_name.as_str();
    Some(if let Some((receiver, property)) = name.rsplit_once('.') {
        chain::parse(receiver)
            .and_then(
                |receiver| match (Infer { context }).chain(&receiver, at, 0)? {
                    PhpType::Object(class) => field(&lineage(class, context), property, context),
                    _ => None,
                },
            )
            .map(|found| edge(reference, found, ResolvedBy::InstanceMethod))
    } else {
        name.rsplit_once("::$")
            .and_then(|(scope, property)| {
                let class = class_named(scope, at.file, at.line, context)?;
                field(&lineage(class, context), property, context)
            })
            .map(|found| edge(reference, found, ResolvedBy::QualifiedName))
    })
}

/// The property `name` declared on the class or what it inherits, in
/// lookup order.
fn field(lineage: &Lineage, name: &str, context: &dyn ResolutionContext) -> Option<Node> {
    lineage.members.iter().find_map(|member| {
        let qualified = format!("{}::{name}", member.name);
        context
            .get_nodes_in_file_named(&member.file_path, name)
            .into_iter()
            .find(|node| node.kind == NodeKind::Field && node.qualified_name == qualified)
    })
}

fn edge(reference: &UnresolvedRef, target: Node, resolved_by: ResolvedBy) -> ResolvedRef {
    ResolvedRef {
        original: reference.clone(),
        target_node_id: target.id,
        confidence: 0.9,
        resolved_by,
    }
}
