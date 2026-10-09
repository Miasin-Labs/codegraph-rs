//! PHP member reads and writes resolved on the receiver's type: `$x->p`
//! is the property `p` its class (or what it inherits) declares, an
//! Eloquent attribute of a model (`$fillable`, `$casts`, `@property`,
//! accessors), a relation read as a property, or the column a migration
//! adds to the model's table. A mass-assignment call writes the model, or
//! the attributes its array literal names.

use serde_json::Value;

use super::facts::{FileTypes, file_types};
use super::{At, Infer, PhpType, chain};
use crate::extraction::languages::php::accesses::{ATTRIBUTE, MASS_ASSIGNMENT};
use crate::extraction::languages::php::attributes::snake;
use crate::resolution::frameworks::laravel::eloquent::is_model;
use crate::resolution::php_classes::{Lineage, class_named, enclosing_class, find_method, lineage};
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
    let infer = Infer { context };
    let at = At {
        file: &reference.file_path,
        line: reference.line,
    };
    let metadata = reference.metadata.as_ref();
    let attribute = metadata
        .and_then(|metadata| metadata.get(ATTRIBUTE))
        .and_then(Value::as_str);
    let massive = metadata.is_some_and(|metadata| metadata.contains_key(MASS_ASSIGNMENT));
    Some(if attribute.is_some() || massive {
        infer
            .written_model(&reference.reference_name, at)
            .and_then(|model| match attribute {
                Some(attribute) => infer
                    .member(&model, attribute)
                    .map(|found| edge(reference, found, ResolvedBy::Framework)),
                None => Some(edge(reference, model, ResolvedBy::Framework)),
            })
    } else if let Some((scope, property)) = reference.reference_name.rsplit_once("::") {
        let class = class_named(scope, at.file, at.line, context);
        property
            .strip_prefix('$')
            .zip(class)
            .and_then(|(property, class)| field(&lineage(class, context), property, context))
            .map(|found| edge(reference, found, ResolvedBy::QualifiedName))
    } else {
        reference
            .reference_name
            .rsplit_once('.')
            .and_then(|(receiver, property)| {
                let receiver = infer.chain(&chain::parse(receiver)?, at, 0)?;
                let PhpType::Object(class) = receiver else {
                    return None;
                };
                infer.member(&class, property)
            })
            .map(|found| edge(reference, found, ResolvedBy::InstanceMethod))
    })
}

impl Infer<'_> {
    /// The model a mass-assignment call (`Model::create`, `$m->update`,
    /// `Model::__construct`, `$this->fill`) writes.
    fn written_model(&self, call: &str, at: At<'_>) -> Option<Node> {
        let model = match call.rsplit_once("::") {
            Some((class, _)) => class_named(class, at.file, at.line, self.context)?,
            None => match call.rsplit_once('.') {
                Some((receiver, _)) => match self.chain(&chain::parse(receiver)?, at, 0)? {
                    PhpType::Object(model)
                    | PhpType::Query { model, .. }
                    | PhpType::Factory { model, .. } => model,
                    PhpType::Many(_) => return None,
                },
                None => enclosing_class(at.file, at.line, self.context)?,
            },
        };
        is_model(&lineage(model.clone(), self.context)).then_some(model)
    }

    /// What `->name` on an instance of `class` reads or writes.
    fn member(&self, class: &Node, name: &str) -> Option<Node> {
        let lineage = lineage(class.clone(), self.context);
        if let Some(found) = field(&lineage, name, self.context) {
            return Some(found);
        }
        if !is_model(&lineage) {
            return None;
        }
        if let Some(method) = find_method(&lineage, name, self.context) {
            let (owner, _) = method.qualified_name.rsplit_once("::")?;
            let is_relation = self.with_types(&method.file_path, |types| {
                Some(
                    types
                        .classes
                        .get(owner)?
                        .methods
                        .get(name)?
                        .relation
                        .is_some(),
                )
            });
            return is_relation.unwrap_or(false).then_some(method);
        }
        self.column(&lineage, name)
    }

    /// The column `name` a migration adds to the model's table.
    fn column(&self, lineage: &Lineage, name: &str) -> Option<Node> {
        let declared = lineage.members.iter().find_map(|member| {
            let types = file_types(&member.file_path, self.context);
            types
                .downcast_ref::<FileTypes>()?
                .classes
                .get(&member.name)?
                .table
                .clone()
        });
        let table = declared.or_else(|| Some(table_name(&lineage.members.first()?.name)))?;
        let qualified = format!("{table}::{name}");
        self.context
            .get_nodes_by_name(name)
            .into_iter()
            .filter(|node| {
                node.kind == NodeKind::Field
                    && node.language == Language::Php
                    && node.qualified_name == qualified
            })
            .min_by(|a, b| (&a.file_path, a.start_line).cmp(&(&b.file_path, b.start_line)))
    }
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

/// Laravel's default table of a model class: its snake-case plural
/// (`UserProfile` → `user_profiles`).
fn table_name(class: &str) -> String {
    let snake = snake(class);
    let (head, last) = snake
        .rsplit_once('_')
        .map_or(("", snake.as_str()), |(head, last)| (head, last));
    let plural = plural(last);
    if head.is_empty() {
        plural
    } else {
        format!("{head}_{plural}")
    }
}

/// An English noun's plural, by the common rules.
fn plural(word: &str) -> String {
    const IRREGULAR: &[(&str, &str)] = &[
        ("child", "children"),
        ("man", "men"),
        ("person", "people"),
        ("woman", "women"),
    ];
    if let Some((_, plural)) = IRREGULAR.iter().find(|(singular, _)| *singular == word) {
        return (*plural).to_string();
    }
    if let Some(stem) = word.strip_suffix('y') {
        if !stem.ends_with(['a', 'e', 'i', 'o', 'u']) {
            return format!("{stem}ies");
        }
    }
    if word.ends_with(['s', 'x', 'z']) || word.ends_with("ch") || word.ends_with("sh") {
        return format!("{word}es");
    }
    format!("{word}s")
}

fn edge(reference: &UnresolvedRef, target: Node, resolved_by: ResolvedBy) -> ResolvedRef {
    ResolvedRef {
        original: reference.clone(),
        target_node_id: target.id,
        confidence: 0.9,
        resolved_by,
    }
}

#[cfg(test)]
mod tests {
    use super::table_name;

    #[test]
    fn names_a_models_table() {
        for (class, table) in [
            ("User", "users"),
            ("UserProfile", "user_profiles"),
            ("Company", "companies"),
            ("Address", "addresses"),
            ("Person", "people"),
            ("Day", "days"),
        ] {
            assert_eq!(table_name(class), table, "{class}");
        }
    }
}
