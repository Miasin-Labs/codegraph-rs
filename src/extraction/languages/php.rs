//! PHP language extraction config.

pub mod accesses;
pub mod attributes;

use super::{find_named_child, named_children};
use crate::extraction::tree_sitter_helpers::get_node_text;
use crate::extraction::tree_sitter_types::{
    Access,
    ClassLikeKind,
    ExtractorContext,
    ImportInfo,
    ImportOutcome,
    LanguageExtractor,
    NodeExtra,
    SyntaxNode,
};
use crate::types::{EdgeKind, NodeKind, UnresolvedReference, Visibility};

pub struct PhpExtractor;

impl LanguageExtractor for PhpExtractor {
    fn function_types(&self) -> &[&str] {
        &["function_definition"]
    }
    fn class_types(&self) -> &[&str] {
        &["class_declaration", "trait_declaration"]
    }
    fn method_types(&self) -> &[&str] {
        &["method_declaration"]
    }
    fn interface_types(&self) -> &[&str] {
        &["interface_declaration"]
    }
    fn struct_types(&self) -> &[&str] {
        &[]
    }
    fn enum_types(&self) -> &[&str] {
        &["enum_declaration"]
    }
    fn enum_member_types(&self) -> &[&str] {
        &["enum_case"]
    }
    fn type_alias_types(&self) -> &[&str] {
        &[]
    }
    fn import_types(&self) -> &[&str] {
        &["namespace_use_declaration"]
    }
    fn call_types(&self) -> &[&str] {
        &[
            "function_call_expression",
            "member_call_expression",
            "nullsafe_member_call_expression",
            "scoped_call_expression",
        ]
    }
    fn variable_types(&self) -> &[&str] {
        &["const_declaration"]
    }
    fn field_types(&self) -> &[&str] {
        &["property_declaration"]
    }
    fn name_field(&self) -> &str {
        "name"
    }
    fn body_field(&self) -> &str {
        "body"
    }
    fn params_field(&self) -> &str {
        "parameters"
    }
    fn return_field(&self) -> Option<&str> {
        Some("return_type")
    }
    /// A `method_declaration` is a method even in an anonymous class
    /// (`return new class extends Migration { public function up() … }`),
    /// never a free function a bare `up()` could call.
    fn methods_are_top_level(&self) -> bool {
        true
    }

    fn classify_class_node(&self, node: SyntaxNode<'_>, _source: &str) -> ClassLikeKind {
        if node.kind() == "trait_declaration" {
            ClassLikeKind::Trait
        } else {
            ClassLikeKind::Class
        }
    }

    fn get_visibility(&self, node: SyntaxNode<'_>, source: &str) -> Option<Visibility> {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.kind() == "visibility_modifier" {
                match get_node_text(child, source) {
                    "public" => return Some(Visibility::Public),
                    "private" => return Some(Visibility::Private),
                    "protected" => return Some(Visibility::Protected),
                    _ => {}
                }
            }
        }
        // PHP defaults to public
        Some(Visibility::Public)
    }

    fn is_static(&self, node: SyntaxNode<'_>, _source: &str) -> Option<bool> {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.kind() == "static_modifier" {
                return Some(true);
            }
        }
        Some(false)
    }

    fn synthesize_members(&self, class_node: SyntaxNode<'_>, ctx: &mut dyn ExtractorContext) {
        promoted_properties(class_node, ctx);
        attributes::synthesize(class_node, ctx);
    }

    fn extract_accesses(&self, node: SyntaxNode<'_>, source: &str) -> Vec<Access> {
        accesses::accesses(node, source)
    }

    fn visit_node(&self, node: SyntaxNode<'_>, ctx: &mut dyn ExtractorContext) -> bool {
        if node.kind() == "method_declaration" {
            attributes::migration_columns(node, ctx);
            return false;
        }
        // Handle class constants: const_declaration inside classes
        // These are skipped by the main visitor because the `variable_types` check
        // excludes class-like contexts
        if node.kind() == "const_declaration" {
            let const_elements: Vec<_> = named_children(node)
                .into_iter()
                .filter(|c| c.kind() == "const_element")
                .collect();
            for elem in const_elements {
                let Some(name_node) = find_named_child(elem, "name") else {
                    continue;
                };
                let name = get_node_text(name_node, ctx.source()).to_string();
                ctx.create_node(NodeKind::Constant, &name, elem, NodeExtra::default());
            }
            return true; // handled
        }

        // Handle trait usage: use TraitName, OtherTrait; inside classes
        // Creates unresolved references that will be resolved to 'implements' edges
        if node.kind() == "use_declaration" {
            let names: Vec<_> = named_children(node)
                .into_iter()
                .filter(|c| c.kind() == "name" || c.kind() == "qualified_name")
                .collect();
            let parent_id = ctx.node_stack().last().cloned();
            if let Some(parent_id) = parent_id {
                for name_node in names {
                    let trait_name = get_node_text(name_node, ctx.source()).to_string();
                    let file_path = ctx.file_path().to_string();
                    ctx.add_unresolved_reference(UnresolvedReference {
                        from_node_id: parent_id.clone(),
                        reference_name: trait_name,
                        reference_kind: EdgeKind::Implements,
                        file_path: Some(file_path),
                        line: node.start_position().row as u32 + 1,
                        column: node.start_position().column as u32,
                        language: None,
                        candidates: None,
                        metadata: None,
                    });
                }
            }
            return true; // handled
        }

        false
    }

    fn extract_import(&self, node: SyntaxNode<'_>, source: &str) -> ImportOutcome {
        let import_text = get_node_text(node, source).trim();

        // Check for grouped imports: use X\{A, B} - return null for core fallback
        let namespace_prefix = find_named_child(node, "namespace_name");
        let use_group = find_named_child(node, "namespace_use_group");
        if namespace_prefix.is_some() && use_group.is_some() {
            // Grouped imports create multiple nodes - let core handle
            return ImportOutcome::Declined;
        }

        // Single import - find namespace_use_clause
        if let Some(use_clause) = find_named_child(node, "namespace_use_clause") {
            if let Some(qualified_name) = find_named_child(use_clause, "qualified_name") {
                return ImportOutcome::Info(ImportInfo::new(
                    get_node_text(qualified_name, source),
                    import_text,
                ));
            }
            if let Some(name) = find_named_child(use_clause, "name") {
                return ImportOutcome::Info(ImportInfo::new(
                    get_node_text(name, source),
                    import_text,
                ));
            }
        }
        ImportOutcome::Declined
    }
}

/// The properties a constructor declares by promoting its parameters
/// (`__construct(private Repo $repo)`).
fn promoted_properties(class: SyntaxNode<'_>, ctx: &mut dyn ExtractorContext) {
    let Some(constructor) = class.child_by_field_name("body").and_then(|body| {
        named_children(body).into_iter().find(|member| {
            member.kind() == "method_declaration"
                && member
                    .child_by_field_name("name")
                    .is_some_and(|name| get_node_text(name, ctx.source()) == "__construct")
        })
    }) else {
        return;
    };
    let Some(parameters) = constructor.child_by_field_name("parameters") else {
        return;
    };
    for parameter in named_children(parameters)
        .into_iter()
        .filter(|parameter| parameter.kind() == "property_promotion_parameter")
    {
        let Some(name) = parameter.child_by_field_name("name") else {
            continue;
        };
        let source = ctx.source();
        let name = get_node_text(name, source)
            .trim_start_matches(['&', '$'])
            .to_string();
        let visibility = parameter
            .child_by_field_name("visibility")
            .map(|visibility| match get_node_text(visibility, source) {
                "private" => Visibility::Private,
                "protected" => Visibility::Protected,
                _ => Visibility::Public,
            });
        let signature = get_node_text(parameter, source).to_string();
        ctx.create_node(
            NodeKind::Field,
            &name,
            parameter,
            NodeExtra {
                signature: Some(signature),
                visibility,
                ..Default::default()
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extraction::tree_sitter_wrapper::TreeSitterExtractor;
    use crate::types::{Language, NodeKind};

    #[test]
    fn php_smoke_extraction() {
        let source = "<?php\nuse App\\Services\\Mailer;\n\ntrait Loggable {\n    public function log() {}\n}\n\nclass Order {\n    use Loggable;\n    const STATUS = 'open';\n\n    private static function persist() {\n        save();\n    }\n}\n\nfunction save() {}\n";
        let result = TreeSitterExtractor::new(
            "src/Order.php",
            source,
            Some(Language::Php),
            Some(&PhpExtractor),
        )
        .extract();
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);

        let class = result.nodes.iter().find(|n| n.name == "Order").unwrap();
        assert_eq!(class.kind, NodeKind::Class);

        // trait_declaration classified as trait via classify_class_node
        let loggable = result.nodes.iter().find(|n| n.name == "Loggable").unwrap();
        assert_eq!(loggable.kind, NodeKind::Trait);

        let persist = result.nodes.iter().find(|n| n.name == "persist").unwrap();
        assert_eq!(persist.kind, NodeKind::Method);
        assert_eq!(persist.visibility, Some(Visibility::Private));
        assert_eq!(persist.is_static, Some(true));

        // class constant via visit_node hook
        let status = result.nodes.iter().find(|n| n.name == "STATUS").unwrap();
        assert_eq!(status.kind, NodeKind::Constant);

        // `use Loggable;` inside the class → implements reference
        let implements_ref = result
            .unresolved_references
            .iter()
            .find(|r| r.reference_kind == EdgeKind::Implements)
            .expect("implements ref from trait use");
        assert_eq!(implements_ref.reference_name, "Loggable");

        let import = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Import)
            .expect("import node");
        assert_eq!(import.name, "App\\Services\\Mailer");
    }

    fn extract(path: &str, source: &str) -> crate::types::ExtractionResult {
        TreeSitterExtractor::new(path, source, Some(Language::Php), Some(&PhpExtractor)).extract()
    }

    #[test]
    fn member_accesses_are_reads_or_writes() {
        let source = r#"<?php
function f($a, $request) {
    $a->tags['x'] = 1;
    unset($a->nick);
    $a->hits++;
    $a->total += $a?->price;
    Cache::$hits = 1;
    Attribute::make(get: fn () => 1);
    $a->update($request->all());
}
"#;
        let accesses: Vec<_> = extract("src/f.php", source)
            .unresolved_references
            .into_iter()
            .filter(|r| matches!(r.reference_kind, EdgeKind::Reads | EdgeKind::Writes))
            .map(|r| {
                let mass = r
                    .metadata
                    .is_some_and(|m| m.contains_key(accesses::MASS_ASSIGNMENT));
                format!(
                    "{} {}{}",
                    r.reference_kind,
                    r.reference_name,
                    if mass { " mass" } else { "" }
                )
            })
            .collect();
        assert_eq!(
            accesses,
            [
                "writes a.tags",
                "writes a.nick",
                "writes a.hits",
                "writes a.total",
                "reads a.price",
                "writes Cache::$hits",
                "writes a.update mass",
            ]
        );
    }

    #[test]
    fn eloquent_attributes_and_migration_columns_are_fields() {
        let model = r#"<?php
class Post extends Model
{
    protected $guarded = ['*'];
    public function __construct(private ?Clock $clock = null) {}
    protected function casts(): array { return ['published_at' => 'datetime']; }
    protected function title(): Attribute { return Attribute::make(); }
    public function setSlugTextAttribute($value) {}
}
"#;
        let fields: Vec<_> = extract("app/Post.php", model)
            .nodes
            .into_iter()
            .filter(|n| n.kind == NodeKind::Field)
            .map(|n| format!("{} {}", n.qualified_name, n.signature.unwrap_or_default()))
            .collect();
        assert_eq!(
            fields,
            [
                "Post::guarded $guarded",
                "Post::clock private ?Clock $clock = null",
                "Post::published_at $casts 'datetime'",
                "Post::title title(): Attribute",
                "Post::slug_text setSlugTextAttribute()",
            ]
        );
        let migration = r#"<?php
return new class extends Migration {
    public function up() {
        Schema::table('posts', function (Blueprint $t) {
            $t->id();
            $t->nullableMorphs('owner');
            $t->foreignIdFor(\App\Models\Author::class)->constrained();
            $t->index('slug');
        });
    }
};
"#;
        let columns: Vec<_> = extract("database/migrations/m.php", migration)
            .nodes
            .into_iter()
            .filter(|n| n.kind == NodeKind::Field)
            .map(|n| n.qualified_name)
            .collect();
        assert_eq!(
            columns,
            [
                "posts::id",
                "posts::owner_id",
                "posts::owner_type",
                "posts::author_id"
            ]
        );
    }
}
