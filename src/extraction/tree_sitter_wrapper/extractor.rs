//! Tree-sitter Parser Wrapper
//!
//! Handles parsing source code and extracting structural information.
//!
//! The `extract_from_source` dispatcher that routes to the standalone
//! extractors (svelte/vue/liquid/mybatis/dfm/ida) lives in the orchestrator.
//!
//! - Positions: tree-sitter rows are 0-based; stored `startLine` is 1-based.
//! - Text indices are byte offsets into UTF-8.

use std::collections::HashMap;

use super::siblings::SiblingIndex;
use super::value_references::ValueReferenceState;
use crate::extraction::grammars::detect_language;
use crate::extraction::tree_sitter_types::{
    ExtractorContext,
    LanguageExtractor,
    NodeExtra,
    SyntaxNode,
};
use crate::types::{Edge, ExtractionError, Language, Node, NodeKind, UnresolvedReference};

/// TreeSitterExtractor - Main extraction class
pub struct TreeSitterExtractor<'a> {
    pub(super) file_path: String,
    pub(super) language: Language,
    pub(super) source: &'a str,
    pub(super) nodes: Vec<Node>,
    pub(super) edges: Vec<Edge>,
    pub(super) unresolved_references: Vec<UnresolvedReference>,
    pub(super) errors: Vec<ExtractionError>,
    pub(super) extractor: Option<&'a dyn LanguageExtractor>,
    /// Stack of parent node IDs
    pub(super) node_stack: Vec<String>,
    /// lookup key → node ID for Pascal defProc lookup
    pub(super) method_index: Option<HashMap<String, String>>,
    pub(super) value_references: ValueReferenceState,
    pub(super) value_references_enabled: bool,
    /// Go: the package identifiers this file imports (alias when given,
    /// otherwise the import path's last segment). Memoized lazily — the
    /// extractor instance is per-file. Used to tell a package-qualified
    /// factory chain (`service.Order().Method()`) from an instance chain
    /// (`obj.Method().Other()`), which share the `selector_expression`
    /// inner-callee shape.
    pub(super) go_imported_pkgs: Option<std::collections::HashSet<String>>,
    /// Declarations' parents' named children, read once per parent
    /// (preceding decorators and doc comments; see `siblings.rs`).
    pub(super) siblings: SiblingIndex,
    /// Rust: the Self type of the `impl` block being walked when that type
    /// is not defined in this file (`impl Visitor for Map<K, V>`,
    /// `impl de::Deserializer for &mut Deserializer<R>`), with the node
    /// stack depth of its body. Its associated `type`/`const` items are
    /// qualified `Type::item`, as a same-file impl's are through the type
    /// node on the stack.
    pub(super) rust_impl_owner: Option<(String, usize)>,
    /// C++: the namespaces around the declaration being walked, outermost first
    /// (`namespace llvm { namespace sys::fs {` → `llvm`, `sys`, `fs`); they lead its qualified
    /// name.
    pub(super) cpp_namespaces: Vec<String>,
}

impl<'a> TreeSitterExtractor<'a> {
    /// Create an extractor. `language: None` detects from the file path +
    /// source.
    ///
    /// `extractor` is the per-language config (typically
    /// `languages::extractor_for(language)`).
    pub fn new(
        file_path: impl Into<String>,
        source: &'a str,
        language: Option<Language>,
        extractor: Option<&'a dyn LanguageExtractor>,
    ) -> Self {
        let file_path = file_path.into();
        let language = language.unwrap_or_else(|| detect_language(&file_path, Some(source)));
        TreeSitterExtractor {
            file_path,
            language,
            source,
            nodes: Vec::new(),
            edges: Vec::new(),
            unresolved_references: Vec::new(),
            errors: Vec::new(),
            extractor,
            node_stack: Vec::new(),
            method_index: None,
            value_references: ValueReferenceState::default(),
            value_references_enabled: super::value_references::value_references_enabled(
                std::env::var_os("CODEGRAPH_VALUE_REFS").as_deref(),
            ),
            go_imported_pkgs: None,
            siblings: SiblingIndex::default(),
            rust_impl_owner: None,
            cpp_namespaces: Vec::new(),
        }
    }
}

impl ExtractorContext for TreeSitterExtractor<'_> {
    fn create_node(
        &mut self,
        kind: NodeKind,
        name: &str,
        node: SyntaxNode<'_>,
        extra: NodeExtra,
    ) -> Option<Node> {
        TreeSitterExtractor::create_node(self, kind, name, node, extra)
    }

    fn visit_node(&mut self, node: SyntaxNode<'_>) {
        TreeSitterExtractor::visit_node(self, node);
    }

    fn visit_function_body(&mut self, body: SyntaxNode<'_>, function_id: &str) {
        TreeSitterExtractor::visit_function_body(self, body, function_id);
    }

    fn add_unresolved_reference(&mut self, reference: UnresolvedReference) {
        self.unresolved_references.push(reference);
    }

    fn push_scope(&mut self, node_id: String) {
        self.node_stack.push(node_id);
    }

    fn pop_scope(&mut self) {
        self.node_stack.pop();
    }

    fn file_path(&self) -> &str {
        &self.file_path
    }

    fn source(&self) -> &str {
        self.source
    }

    fn node_stack(&self) -> &[String] {
        &self.node_stack
    }

    fn nodes(&self) -> &[Node] {
        &self.nodes
    }
}
