//! Tree-sitter Extraction Types
//!
//! Defines the [`LanguageExtractor`] trait and related types used by
//! the core `TreeSitterExtractor` and per-language extraction configs.
//!
//! The array/scalar config properties are required methods; the optional
//! hooks are default-implemented methods returning "absent" values (`None` /
//! `false` / empty slices), so a per-language extractor only overrides what
//! it actually provides. Hooks receive `source: &str` alongside the node
//! because tree-sitter nodes cannot produce their text without it.

use std::borrow::Cow;

use crate::types::{
    EdgeKind,
    Metadata,
    Node,
    NodeKind,
    UnresolvedReference,
    Visibility,
    dropped_receiver_metadata,
};

/// The tree-sitter node type used throughout extraction.
pub type SyntaxNode<'tree> = tree_sitter::Node<'tree>;

/// Conservative cross-language normalization for a declared return type.
/// The resolver always validates the resulting type actually owns the outer
/// method, so an unsupported shape returns no edge rather than a wrong one.
pub fn normalize_return_type_text(raw: &str) -> Option<String> {
    let mut value = raw.trim().trim_start_matches("->").trim();
    value = value.trim_start_matches(':').trim();
    value = value.trim_start_matches('?').trim();
    if value.is_empty() || value.contains('|') || value.contains(',') {
        return None;
    }

    let end = value.find(['<', '[', '(', '{']).unwrap_or(value.len());
    value = value[..end].trim();
    value = value
        .trim_matches(|ch: char| matches!(ch, '*' | '&' | '?' | '!' | '[' | ']'))
        .trim();
    let candidate = value
        .split(|ch: char| ch.is_whitespace() || matches!(ch, '.' | ':' | '\\' | '/'))
        .rfind(|part| !part.is_empty())?;
    let candidate = if candidate == "Self" || candidate == "static" {
        "self"
    } else {
        candidate
    };
    const NON_RECEIVER_TYPES: [&str; 22] = [
        "void", "bool", "boolean", "byte", "char", "short", "int", "integer", "long", "float",
        "double", "number", "numeric", "string", "str", "object", "any", "unit", "never", "none",
        "nil", "null",
    ];
    if candidate.is_empty()
        || NON_RECEIVER_TYPES
            .iter()
            .any(|primitive| candidate.eq_ignore_ascii_case(primitive))
        || !candidate
            .chars()
            .all(|ch| ch == '_' || ch == '$' || ch.is_alphanumeric())
    {
        return None;
    }
    Some(candidate.to_string())
}

/// Information returned by a language's `extract_import` hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportInfo {
    /// The module/package name being imported
    pub module_name: String,
    /// Full import statement text for display
    pub signature: String,
    /// If true, the hook already created unresolved references itself.
    pub handled_refs: bool,
}

impl ImportInfo {
    pub fn new(module_name: impl Into<String>, signature: impl Into<String>) -> Self {
        ImportInfo {
            module_name: module_name.into(),
            signature: signature.into(),
            handled_refs: false,
        }
    }
}

/// Tri-state result of [`LanguageExtractor::extract_import`].
///
/// A hook that declines a node ("I didn't handle this") suppresses the
/// generic fallback import node, while a language without the hook gets the
/// generic fallback:
///
/// - [`ImportOutcome::NotHandled`] — the default: language has no
///   `extract_import` hook. Multi-import inline handlers AND the generic
///   fallback may run.
/// - [`ImportOutcome::Declined`] — hook exists but declined this node
///   Multi-import inline handlers may run, but
///   the generic fallback must NOT.
/// - [`ImportOutcome::Info`] — hook produced import info.
#[derive(Debug, Clone, Default)]
pub enum ImportOutcome {
    #[default]
    NotHandled,
    Declined,
    Info(ImportInfo),
}

/// A call site recovered from tokens the grammar leaves unparsed, such as the
/// arguments of a Rust macro invocation (`assert_eq!(helper(), 1)`).
/// Returned by [`LanguageExtractor::extract_token_calls`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenCall {
    /// The callee, named as the equivalent parsed call would be: `f`,
    /// `a::b`, `recv.m`, or a bare `m`.
    pub name: String,
    /// 1-based line of the call shape's first token.
    pub line: u32,
    /// 0-based column of the call shape's first token.
    pub column: u32,
    /// A method call whose receiver was more than a plain identifier or
    /// `self`, so `name` is the bare method (see
    /// [`RECEIVER_DROPPED`](crate::types::RECEIVER_DROPPED)).
    pub receiver_dropped: bool,
    /// The dropped receiver's compacted text, when it could be written down
    /// (see [`RECEIVER_TEXT`](crate::types::RECEIVER_TEXT)).
    pub receiver: Option<String>,
}

impl TokenCall {
    /// A call named `name` whose shape starts at `anchor`.
    pub fn at(name: String, anchor: SyntaxNode<'_>) -> Self {
        let start = anchor.start_position();
        TokenCall {
            name,
            line: start.row as u32 + 1,
            column: start.column as u32,
            receiver_dropped: false,
            receiver: None,
        }
    }

    /// The same call, marked as having dropped its receiver, which reads
    /// `receiver` when it could be written down.
    pub fn with_dropped_receiver(self, receiver: Option<String>) -> Self {
        TokenCall {
            receiver_dropped: true,
            receiver,
            ..self
        }
    }

    /// The `Calls` reference this call site contributes from `from_node_id`.
    pub fn into_reference(self, from_node_id: String) -> UnresolvedReference {
        UnresolvedReference {
            from_node_id,
            reference_name: self.name,
            reference_kind: EdgeKind::Calls,
            line: self.line,
            column: self.column,
            file_path: None,
            language: None,
            candidates: None,
            metadata: self
                .receiver_dropped
                .then(|| dropped_receiver_metadata(self.receiver)),
        }
    }
}

/// A path passed as a value (`map_err(db_error)`, `iter().map(Some)`), recorded as a
/// `References` reference marked [`FN_VALUE`](crate::types::FN_VALUE). Returned by
/// [`LanguageExtractor::extract_value_arguments`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueArgument {
    /// The path as written: `db_error`, `crate::utils::now_ms`, `Self::helper`.
    pub name: String,
    /// 1-based line of the path.
    pub line: u32,
    /// 0-based column of the path.
    pub column: u32,
}

impl ValueArgument {
    /// The marked `References` reference this argument contributes from `from_node_id`.
    pub fn into_reference(self, from_node_id: String) -> UnresolvedReference {
        UnresolvedReference {
            from_node_id,
            reference_name: self.name,
            reference_kind: EdgeKind::References,
            line: self.line,
            column: self.column,
            file_path: None,
            language: None,
            candidates: None,
            metadata: Some(crate::types::fn_value_metadata()),
        }
    }
}

/// A member read or written (`$user->is_admin = true` writes `is_admin` of
/// `$user`), recorded as a `Reads`/`Writes` reference from the enclosing
/// scope. Returned by [`LanguageExtractor::extract_accesses`].
#[derive(Debug, Clone, PartialEq)]
pub struct Access {
    pub name: String,
    /// `Reads` or `Writes`.
    pub kind: EdgeKind,
    /// 1-based line of the member's name.
    pub line: u32,
    /// 0-based column of the member's name.
    pub column: u32,
    pub metadata: Option<Metadata>,
}

impl Access {
    /// An access named `name` whose member is written at `anchor`.
    pub fn at(name: String, kind: EdgeKind, anchor: SyntaxNode<'_>) -> Self {
        let start = anchor.start_position();
        Access {
            name,
            kind,
            line: start.row as u32 + 1,
            column: start.column as u32,
            metadata: None,
        }
    }

    pub fn into_reference(self, from_node_id: String) -> UnresolvedReference {
        UnresolvedReference {
            from_node_id,
            reference_name: self.name,
            reference_kind: self.kind,
            line: self.line,
            column: self.column,
            file_path: None,
            language: None,
            candidates: None,
            metadata: self.metadata,
        }
    }
}

/// Classification returned by [`LanguageExtractor::classify_class_node`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClassLikeKind {
    #[default]
    Class,
    Struct,
    Enum,
    Interface,
    Trait,
}

/// Classification for grammars that reuse a method-shaped node for stored
/// properties (TypeScript/ArkTS `public_field_definition`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassMemberKind {
    Method,
    Property,
}

/// Optional per-node attributes passed to `create_node`. `None` fields are
/// left unset on the created node.
#[derive(Debug, Clone, Default)]
pub struct NodeExtra {
    pub docstring: Option<String>,
    pub signature: Option<String>,
    pub return_type: Option<String>,
    pub visibility: Option<Visibility>,
    pub is_exported: Option<bool>,
    pub is_async: Option<bool>,
    pub is_static: Option<bool>,
    pub is_abstract: Option<bool>,
    pub decorators: Option<Vec<String>>,
    /// Overrides the qualified name built from the scope stack
    /// (used for receiver methods and type-alias members).
    pub qualified_name: Option<String>,
}

/// Context object passed to language hooks that need to call back into the
/// core extractor. Provides a controlled API surface — hooks can create
/// nodes, visit children, and add references without accessing the full
/// `TreeSitterExtractor` internals. The core extractor implements this trait.
pub trait ExtractorContext {
    /// Create a node and add it to the extraction result.
    /// Returns a clone of the created node (`None` when the name is empty).
    fn create_node(
        &mut self,
        kind: NodeKind,
        name: &str,
        node: SyntaxNode<'_>,
        extra: NodeExtra,
    ) -> Option<Node>;
    /// Visit a child node (dispatches through the standard visit_node logic)
    fn visit_node(&mut self, node: SyntaxNode<'_>);
    /// Visit a function body to extract calls
    fn visit_function_body(&mut self, body: SyntaxNode<'_>, function_id: &str);
    /// Add an unresolved reference
    fn add_unresolved_reference(&mut self, reference: UnresolvedReference);
    /// Push a node ID onto the scope stack (for containment/qualified name building)
    fn push_scope(&mut self, node_id: String);
    /// Pop the last node ID from the scope stack
    fn pop_scope(&mut self);
    /// Current file path
    fn file_path(&self) -> &str;
    /// Current source text
    fn source(&self) -> &str;
    /// Stack of parent node IDs (current scope)
    fn node_stack(&self) -> &[String];
    /// All nodes extracted so far
    fn nodes(&self) -> &[Node];
}

/// Language-specific extraction configuration.
///
/// Each supported language provides an implementation of this trait that
/// configures which AST node types to look for and how to extract
/// language-specific details like signatures, visibility, and imports.
///
/// Implementations are stateless (typically unit structs) and registered as
/// `&'static dyn LanguageExtractor` in `languages/mod.rs`.
pub trait LanguageExtractor: Send + Sync {
    /// Offset-preserving normalization applied before tree-sitter parses.
    /// Extraction reads the original source through the resulting byte ranges.
    fn pre_parse<'a>(&self, source: &'a str, _file_path: &str) -> Cow<'a, str> {
        Cow::Borrowed(source)
    }

    // --- Node type mappings ---

    /// Node types that represent functions
    fn function_types(&self) -> &[&str];
    /// Node types that represent classes
    fn class_types(&self) -> &[&str];
    /// Node types that represent methods
    fn method_types(&self) -> &[&str];
    /// Node types that represent interfaces/protocols/traits
    fn interface_types(&self) -> &[&str];
    /// Node types that represent structs
    fn struct_types(&self) -> &[&str];
    /// Node types that represent unions
    fn union_types(&self) -> &[&str] {
        &[]
    }
    /// Node types that represent enums
    fn enum_types(&self) -> &[&str];
    /// Node types that represent enum members/cases (e.g. Swift: `enum_entry`, Rust: `enum_variant`)
    fn enum_member_types(&self) -> &[&str] {
        &[]
    }
    /// Node types that represent type aliases (e.g. `type X = ...`)
    fn type_alias_types(&self) -> &[&str];
    /// Node types that represent imports
    fn import_types(&self) -> &[&str];
    /// Node types that represent function calls
    fn call_types(&self) -> &[&str];
    /// Node types that represent variable declarations (const, let, var, etc.)
    fn variable_types(&self) -> &[&str];
    /// Node types that represent class fields (extracted as `field` kind inside class bodies)
    fn field_types(&self) -> &[&str] {
        &[]
    }
    /// Node types that represent class properties (extracted as `property` kind inside class bodies)
    fn property_types(&self) -> &[&str] {
        &[]
    }

    // --- Field name mappings ---

    /// Field name for identifier/name
    fn name_field(&self) -> &str;
    /// Field name for body
    fn body_field(&self) -> &str;
    /// Field name for parameters
    fn params_field(&self) -> &str;
    /// Field name for return type
    fn return_field(&self) -> Option<&str> {
        None
    }

    // --- Existing hooks ---

    /// Override symbol name extraction (e.g. ObjC multi-part selectors).
    fn resolve_name(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<String> {
        None
    }

    /// Extract property name when the generic name walk fails (e.g. ObjC @property).
    fn extract_property_name(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<String> {
        None
    }

    /// Extract signature from node
    fn get_signature(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<String> {
        None
    }
    /// Extract visibility from node
    fn get_visibility(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<Visibility> {
        None
    }
    /// Check if node is exported. `None` means the language has no notion
    /// of exports — the node's `is_exported` stays unset.
    fn is_exported(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<bool> {
        None
    }
    /// Check if node is async
    fn is_async(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<bool> {
        None
    }
    /// Check if node is static
    fn is_static(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<bool> {
        None
    }
    /// Check if variable declaration is a constant (const vs let/var)
    fn is_const(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<bool> {
        None
    }

    /// Persist language-specific declaration modifiers on the graph node.
    fn extract_modifiers(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<Vec<String>> {
        None
    }

    // --- New config properties ---

    /// Additional node types to treat as class declarations (e.g. Dart: `mixin_declaration`)
    fn extra_class_node_types(&self) -> &[&str] {
        &[]
    }
    /// Whether methods can be top-level without enclosing class (Go: true)
    fn methods_are_top_level(&self) -> bool {
        false
    }
    /// Whether a `Module` scope counts as "class-like" for method/field/
    /// variable dispatch. Ruby modules hold methods directly (→ `true`, the
    /// default); Rust modules are namespaces whose free `fn`s are functions and
    /// whose `const`/`static` are module-level variables, not type members
    /// (→ `false`). Only consulted when the immediate scope is a `Module`.
    fn module_is_class_like(&self) -> bool {
        true
    }
    /// Whether a struct node with no body field is still a complete definition.
    /// Rust unit structs (`struct Unit;`) and tuple structs have no
    /// `field_declaration_list` but are real definitions (→ `true`). C/C++
    /// `struct Foo;` is a forward declaration to skip (→ `false`, the default).
    fn struct_is_definition_without_body(&self) -> bool {
        false
    }
    /// Whether `variable_types` nodes are extracted even when they appear inside
    /// a class-like scope. Rust trait/impl associated `const`/`static` are real
    /// members (`Trait::ASSOC`) and need this (→ `true`); most languages model
    /// in-type data as `field`/`property` and keep the default (→ `false`, which
    /// preserves the "no function-local/member variables" behavior). Note this
    /// does NOT pull in function-local `let`s: those sit in a `Function` scope,
    /// which is not class-like.
    fn extract_member_variables(&self) -> bool {
        false
    }
    /// NodeKind to use for interface-like declarations (Rust: `trait`). Default: `interface`
    fn interface_kind(&self) -> NodeKind {
        NodeKind::Interface
    }

    // --- New hooks ---

    /// Custom node visitor. Return true if the node was fully handled (skip default dispatch).
    /// Used by languages with fundamentally different AST structures (e.g. ObjC, Scala).
    fn visit_node(&self, _node: SyntaxNode<'_>, _ctx: &mut dyn ExtractorContext) -> bool {
        false
    }

    /// Synthesize compile-time members after explicit class members are extracted.
    fn synthesize_members(&self, _class_node: SyntaxNode<'_>, _ctx: &mut dyn ExtractorContext) {}

    /// Classify a class_declaration node when the grammar reuses one node type
    /// for multiple concepts (e.g. Swift uses class_declaration for classes, structs, and enums).
    fn classify_class_node(&self, _node: SyntaxNode<'_>, _source: &str) -> ClassLikeKind {
        ClassLikeKind::Class
    }

    /// Classify a node listed in `method_types` when it may actually be a
    /// stored property (TypeScript/ArkTS class fields).
    fn classify_method_node(&self, _node: SyntaxNode<'_>, _source: &str) -> ClassMemberKind {
        ClassMemberKind::Method
    }

    /// Resolve the body node for a function/method/class when it's not a child field.
    /// (e.g. Dart puts function_body as a sibling, not a child.)
    /// Returning `None` falls back to `child_by_field_name(body_field)`.
    fn resolve_body<'t>(&self, _node: SyntaxNode<'t>, _body_field: &str) -> Option<SyntaxNode<'t>> {
        None
    }

    /// Extract import information from an import node. See [`ImportOutcome`]
    /// for the tri-state semantics.
    fn extract_import(&self, _node: SyntaxNode<'_>, _source: &str) -> ImportOutcome {
        ImportOutcome::NotHandled
    }

    /// Extract receiver/owner type name from a method declaration.
    /// Used by Go to get the struct receiver (e.g., "scrapeLoop" from
    /// `func (sl *scrapeLoop) run()`). When present, the receiver type is
    /// included in the qualified name for better searchability.
    fn get_receiver_type(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<String> {
        None
    }

    /// Extract a normalized result type for function/method receiver inference.
    fn get_return_type(&self, node: SyntaxNode<'_>, source: &str) -> Option<String> {
        let field = self.return_field()?;
        let type_node = node.child_by_field_name(field)?;
        normalize_return_type_text(source.get(type_node.byte_range())?)
    }

    /// Resolve the actual node kind for a type alias declaration.
    /// Used by Go where `type_spec` is the named declaration wrapper for
    /// structs/interfaces. Returns `struct`, `interface`, etc. to override
    /// the default `type_alias` kind, or `None` to keep it as a type alias.
    fn resolve_type_alias_kind(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<NodeKind> {
        None
    }

    /// Check if a function/method name is a misparse artifact that should be
    /// skipped. Used by C/C++ where macros cause tree-sitter to misparse
    /// namespace blocks as function_definitions. When this returns true, the
    /// function node is NOT created, but the body is still visited for calls
    /// and structural nodes (classes, structs, enums).
    fn is_misparsed_function(&self, _name: &str, _node: SyntaxNode<'_>) -> bool {
        false
    }

    /// Detect bare method calls that don't use call expression syntax.
    /// Used by Ruby where `reset` (no parens, no receiver) is a method call
    /// but tree-sitter parses it as a plain `identifier` node. Returns the
    /// callee name if this node is a bare call, or `None` if not.
    fn extract_bare_call(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<String> {
        None
    }

    /// Detect calls written inside tokens the grammar leaves unparsed. Used by
    /// Rust, whose macro invocations keep their arguments as a raw
    /// `token_tree` (`assert_eq!(helper(), 1)` holds no `call_expression`).
    /// The body walker records each as a `Calls` reference from the enclosing
    /// scope.
    fn extract_token_calls(&self, _node: SyntaxNode<'_>, _source: &str) -> Vec<TokenCall> {
        Vec::new()
    }

    /// Detect the member reads and writes `node` itself makes (not its
    /// children's). Both walkers record each from the enclosing scope.
    fn extract_accesses(&self, _node: SyntaxNode<'_>, _source: &str) -> Vec<Access> {
        Vec::new()
    }

    /// Detect a value-path reference in a declaration — e.g. Rust
    /// `let p = UnitStruct;` / `let v = Enum::Variant;`, where a bare path
    /// initializer constructs/aliases a symbol the variable walk doesn't link.
    /// Returns the referenced symbol name (the core emits a `References` edge
    /// from the enclosing scope), or `None`.
    fn extract_value_reference(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<String> {
        None
    }

    /// The plain paths `node` itself passes as arguments (Rust `map_err(db_error)`): each may
    /// name a function handed over to be called later. The body walker records each from the
    /// enclosing scope; resolution decides whether it names a project item or a local.
    fn extract_value_arguments(&self, _node: SyntaxNode<'_>, _source: &str) -> Vec<ValueArgument> {
        Vec::new()
    }

    /// Node types representing a file-level package/namespace declaration
    /// (e.g. Kotlin `package_header`, Java `package_declaration`). When set,
    /// the core wraps every top-level declaration in an implicit `namespace`
    /// node carrying the FQN, so cross-file import resolution can match by
    /// qualified name instead of filename (Kotlin filename ≠ class name).
    fn package_types(&self) -> &[&str] {
        &[]
    }

    /// Extract the dotted package name from a package declaration node.
    fn extract_package(&self, _node: SyntaxNode<'_>, _source: &str) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_return_type_text;

    #[test]
    fn normalizes_common_declared_return_type_shapes() {
        assert_eq!(
            normalize_return_type_text("-> &mut client::Client"),
            Some("Client".into())
        );
        assert_eq!(
            normalize_return_type_text(": Repository<User>"),
            Some("Repository".into())
        );
        assert_eq!(
            normalize_return_type_text("?\\App\\Service"),
            Some("Service".into())
        );
        assert_eq!(normalize_return_type_text("Self"), Some("self".into()));
        assert_eq!(normalize_return_type_text("void"), None);
        assert_eq!(normalize_return_type_text("Foo | null"), None);
    }
}
