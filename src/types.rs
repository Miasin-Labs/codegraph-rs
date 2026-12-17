//! CodeGraph Type Definitions
//!
//! Core types for the semantic knowledge graph system.
//! Serde renames keep JSON output camelCase.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

// =============================================================================
// Union Types
// =============================================================================

/// Types of nodes in the knowledge graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    File,
    Module,
    Class,
    Struct,
    Interface,
    Trait,
    Protocol,
    Function,
    Method,
    Property,
    Field,
    Variable,
    Constant,
    Enum,
    EnumMember,
    TypeAlias,
    Namespace,
    Parameter,
    Import,
    Export,
    Route,
    Component,
    /// A named global data symbol in decompiled binary output — IDA's
    /// `off_`/`dword_`/`qword_`/`byte_`/`stru_`/`unk_`/`asc_`/`*_vtable` etc.
    DataSymbol,
    /// A string / format literal in decompiled binary output.
    StringLiteral,
    /// A macro definition (Rust `macro_rules!`, C `#define`-style, etc.).
    /// Macro *expansion* is out of scope — this is the definition symbol only,
    /// so the analysis bridge maps it to `None` (it is not callable code).
    Macro,
    Union,
    /// A heading of a Markdown document and the text under it, nested by
    /// level (`#` contains `##`). Documents, not code: the analysis bridge
    /// maps it to `None` and resolution never sees it.
    Section,
}

/// Runtime-iterable list of all node kinds.
pub const NODE_KINDS: [NodeKind; 27] = [
    NodeKind::File,
    NodeKind::Module,
    NodeKind::Class,
    NodeKind::Struct,
    NodeKind::Interface,
    NodeKind::Trait,
    NodeKind::Protocol,
    NodeKind::Function,
    NodeKind::Method,
    NodeKind::Property,
    NodeKind::Field,
    NodeKind::Variable,
    NodeKind::Constant,
    NodeKind::Enum,
    NodeKind::EnumMember,
    NodeKind::TypeAlias,
    NodeKind::Namespace,
    NodeKind::Parameter,
    NodeKind::Import,
    NodeKind::Export,
    NodeKind::Route,
    NodeKind::Component,
    NodeKind::DataSymbol,
    NodeKind::StringLiteral,
    NodeKind::Macro,
    NodeKind::Union,
    NodeKind::Section,
];

impl NodeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            NodeKind::File => "file",
            NodeKind::Module => "module",
            NodeKind::Class => "class",
            NodeKind::Struct => "struct",
            NodeKind::Interface => "interface",
            NodeKind::Trait => "trait",
            NodeKind::Protocol => "protocol",
            NodeKind::Function => "function",
            NodeKind::Method => "method",
            NodeKind::Property => "property",
            NodeKind::Field => "field",
            NodeKind::Variable => "variable",
            NodeKind::Constant => "constant",
            NodeKind::Enum => "enum",
            NodeKind::EnumMember => "enum_member",
            NodeKind::TypeAlias => "type_alias",
            NodeKind::Namespace => "namespace",
            NodeKind::Parameter => "parameter",
            NodeKind::Import => "import",
            NodeKind::Export => "export",
            NodeKind::Route => "route",
            NodeKind::Component => "component",
            NodeKind::Union => "union",
            NodeKind::DataSymbol => "data_symbol",
            NodeKind::StringLiteral => "string_literal",
            NodeKind::Macro => "macro",
            NodeKind::Section => "section",
        }
    }
}

impl fmt::Display for NodeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for NodeKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        NODE_KINDS
            .iter()
            .find(|k| k.as_str() == s)
            .copied()
            .ok_or_else(|| format!("unknown node kind: {s}"))
    }
}

/// Types of edges (relationships) between nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    /// Parent contains child (file→class, class→method)
    Contains,
    /// Function/method calls another
    Calls,
    /// File imports from another
    Imports,
    /// File exports a symbol
    Exports,
    /// Class/interface extends another
    Extends,
    /// Class implements interface
    Implements,
    /// Generic reference to another symbol
    References,
    /// Variable/parameter has type
    TypeOf,
    /// Function returns type
    Returns,
    /// Creates instance of class
    Instantiates,
    /// Method overrides parent method
    Overrides,
    /// Decorator applied to symbol
    Decorates,
    /// Symbol reads a data symbol (decompiled binary: load from `dword_`/…)
    Reads,
    /// Symbol writes a data symbol (decompiled binary: store to `qword_`/…)
    Writes,
    /// Thunk/trampoline forwards to its real target (alias, not a real call)
    Aliases,
}

/// Runtime-iterable list of all edge kinds.
pub const EDGE_KINDS: [EdgeKind; 15] = [
    EdgeKind::Contains,
    EdgeKind::Calls,
    EdgeKind::Imports,
    EdgeKind::Exports,
    EdgeKind::Extends,
    EdgeKind::Implements,
    EdgeKind::References,
    EdgeKind::TypeOf,
    EdgeKind::Returns,
    EdgeKind::Instantiates,
    EdgeKind::Overrides,
    EdgeKind::Decorates,
    EdgeKind::Reads,
    EdgeKind::Writes,
    EdgeKind::Aliases,
];

impl EdgeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            EdgeKind::Contains => "contains",
            EdgeKind::Calls => "calls",
            EdgeKind::Imports => "imports",
            EdgeKind::Exports => "exports",
            EdgeKind::Extends => "extends",
            EdgeKind::Implements => "implements",
            EdgeKind::References => "references",
            EdgeKind::TypeOf => "type_of",
            EdgeKind::Returns => "returns",
            EdgeKind::Instantiates => "instantiates",
            EdgeKind::Overrides => "overrides",
            EdgeKind::Decorates => "decorates",
            EdgeKind::Reads => "reads",
            EdgeKind::Writes => "writes",
            EdgeKind::Aliases => "aliases",
        }
    }
}

impl fmt::Display for EdgeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EdgeKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        EDGE_KINDS
            .iter()
            .find(|k| k.as_str() == s)
            .copied()
            .ok_or_else(|| format!("unknown edge kind: {s}"))
    }
}

/// Supported programming languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Typescript,
    Javascript,
    Tsx,
    Jsx,
    Arkts,
    Python,
    Go,
    Rust,
    Java,
    C,
    Cpp,
    Csharp,
    Razor,
    Php,
    Ruby,
    Swift,
    Kotlin,
    Dart,
    Svelte,
    Vue,
    Astro,
    Liquid,
    Pascal,
    Scala,
    Lua,
    Luau,
    Objc,
    R,
    Solidity,
    Vyper,
    Move,
    Cairo,
    Sway,
    Fe,
    Nix,
    Apex,
    Bash,
    Zsh,
    Fish,
    Html,
    Visualforce,
    Aura,
    Yaml,
    Twig,
    Xml,
    Properties,
    Toml,
    Markdown,
    Gitignore,
    Cfml,
    Cfscript,
    Cfquery,
    Cobol,
    Vbnet,
    Erlang,
    Terraform,
    Unknown,
}

/// Runtime-iterable list of all languages.
pub const LANGUAGES: [Language; 57] = [
    Language::Typescript,
    Language::Javascript,
    Language::Tsx,
    Language::Jsx,
    Language::Arkts,
    Language::Python,
    Language::Go,
    Language::Rust,
    Language::Java,
    Language::C,
    Language::Cpp,
    Language::Csharp,
    Language::Razor,
    Language::Php,
    Language::Ruby,
    Language::Swift,
    Language::Kotlin,
    Language::Dart,
    Language::Svelte,
    Language::Vue,
    Language::Astro,
    Language::Liquid,
    Language::Pascal,
    Language::Scala,
    Language::Lua,
    Language::Luau,
    Language::Objc,
    Language::R,
    Language::Solidity,
    Language::Vyper,
    Language::Move,
    Language::Cairo,
    Language::Sway,
    Language::Fe,
    Language::Nix,
    Language::Apex,
    Language::Bash,
    Language::Zsh,
    Language::Fish,
    Language::Html,
    Language::Visualforce,
    Language::Aura,
    Language::Yaml,
    Language::Twig,
    Language::Xml,
    Language::Properties,
    Language::Toml,
    Language::Markdown,
    Language::Gitignore,
    Language::Cfml,
    Language::Cfscript,
    Language::Cfquery,
    Language::Cobol,
    Language::Vbnet,
    Language::Erlang,
    Language::Terraform,
    Language::Unknown,
];

impl Language {
    pub fn as_str(&self) -> &'static str {
        match self {
            Language::Typescript => "typescript",
            Language::Javascript => "javascript",
            Language::Tsx => "tsx",
            Language::Jsx => "jsx",
            Language::Arkts => "arkts",
            Language::Python => "python",
            Language::Go => "go",
            Language::Rust => "rust",
            Language::Java => "java",
            Language::C => "c",
            Language::Cpp => "cpp",
            Language::Csharp => "csharp",
            Language::Razor => "razor",
            Language::Php => "php",
            Language::Ruby => "ruby",
            Language::Swift => "swift",
            Language::Kotlin => "kotlin",
            Language::Dart => "dart",
            Language::Svelte => "svelte",
            Language::Vue => "vue",
            Language::Astro => "astro",
            Language::Liquid => "liquid",
            Language::Pascal => "pascal",
            Language::Scala => "scala",
            Language::Lua => "lua",
            Language::Luau => "luau",
            Language::Objc => "objc",
            Language::R => "r",
            Language::Solidity => "solidity",
            Language::Vyper => "vyper",
            Language::Move => "move",
            Language::Cairo => "cairo",
            Language::Sway => "sway",
            Language::Fe => "fe",
            Language::Nix => "nix",
            Language::Apex => "apex",
            Language::Bash => "bash",
            Language::Zsh => "zsh",
            Language::Fish => "fish",
            Language::Html => "html",
            Language::Visualforce => "visualforce",
            Language::Aura => "aura",
            Language::Yaml => "yaml",
            Language::Twig => "twig",
            Language::Xml => "xml",
            Language::Properties => "properties",
            Language::Toml => "toml",
            Language::Markdown => "markdown",
            Language::Gitignore => "gitignore",
            Language::Cfml => "cfml",
            Language::Cfscript => "cfscript",
            Language::Cfquery => "cfquery",
            Language::Cobol => "cobol",
            Language::Vbnet => "vbnet",
            Language::Erlang => "erlang",
            Language::Terraform => "terraform",
            Language::Unknown => "unknown",
        }
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Language {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        LANGUAGES
            .iter()
            .find(|l| l.as_str() == s)
            .copied()
            .ok_or_else(|| format!("unknown language: {s}"))
    }
}

/// Visibility modifier on a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Private,
    Protected,
    Internal,
}

/// How an edge was created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Provenance {
    #[serde(rename = "tree-sitter")]
    TreeSitter,
    #[serde(rename = "heuristic")]
    Heuristic,
    /// A call rustc resolved (the MIR store's), written over the name rules' edges.
    #[serde(rename = "compiler")]
    Compiler,
}

impl Provenance {
    pub fn as_str(&self) -> &'static str {
        match self {
            Provenance::TreeSitter => "tree-sitter",
            Provenance::Heuristic => "heuristic",
            Provenance::Compiler => "compiler",
        }
    }
}

impl FromStr for Provenance {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "tree-sitter" => Ok(Provenance::TreeSitter),
            "heuristic" => Ok(Provenance::Heuristic),
            "compiler" => Ok(Provenance::Compiler),
            other => Err(format!("unknown provenance: {other}")),
        }
    }
}

// =============================================================================
// Core Graph Types
// =============================================================================

/// A node in the knowledge graph representing a code symbol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    /// Unique identifier (hash of file path + qualified name)
    pub id: String,
    /// Type of code element
    pub kind: NodeKind,
    /// Simple name (e.g., "calculateTotal")
    pub name: String,
    /// Fully qualified name (e.g., "src/utils.ts::MathHelper.calculateTotal")
    pub qualified_name: String,
    /// File path relative to project root
    pub file_path: String,
    /// Programming language
    pub language: Language,
    /// Starting line number (1-indexed)
    pub start_line: u32,
    /// Ending line number (1-indexed)
    pub end_line: u32,
    /// Starting column (0-indexed)
    pub start_column: u32,
    /// Ending column (0-indexed)
    pub end_column: u32,
    /// Starting byte offset in the source file (tree-sitter `start_byte()`).
    ///
    /// `None` for rows indexed before schema v5 and for extractors that do
    /// not track byte offsets (some standalone non-tree-sitter extractors,
    /// synthetic nodes such as routes). `skip_serializing_if` keeps the JSON
    /// wire shape unchanged when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_byte: Option<u32>,
    /// Ending byte offset (exclusive) in the source file (tree-sitter
    /// `end_byte()`). Present iff [`Self::start_byte`] is present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_byte: Option<u32>,
    /// Virtual address of the symbol in the binary, when known. Populated from
    /// decompiled IDA/Hex-Rays output (the `// Address:` header or the
    /// `sub_<HEX>` name); `None` for source-language nodes. This is the
    /// binary-level join key for manifests and cross-decompiler parity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<u64>,
    /// Size in bytes of the symbol in the binary, when known (IDA `// Size:` /
    /// `// Function size:`). Pairs with [`Self::address`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    /// Documentation string if present
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docstring: Option<String>,
    /// Function/method signature
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Normalized function/method result type used for receiver inference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_type: Option<String>,
    /// Visibility modifier
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
    /// Whether symbol is exported
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_exported: Option<bool>,
    /// Whether symbol is async
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_async: Option<bool>,
    /// Whether symbol is static
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_static: Option<bool>,
    /// Whether symbol is abstract
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_abstract: Option<bool>,
    /// Decorators/annotations applied
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decorators: Option<Vec<String>>,
    /// Generic type parameters
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_parameters: Option<Vec<String>>,
    /// When the node was last updated (epoch milliseconds)
    pub updated_at: i64,
}

impl Node {
    /// Minimal constructor with required fields; optional fields default to None.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<String>,
        kind: NodeKind,
        name: impl Into<String>,
        qualified_name: impl Into<String>,
        file_path: impl Into<String>,
        language: Language,
        start_line: u32,
        end_line: u32,
    ) -> Self {
        Node {
            id: id.into(),
            kind,
            name: name.into(),
            qualified_name: qualified_name.into(),
            file_path: file_path.into(),
            language,
            start_line,
            end_line,
            start_column: 0,
            end_column: 0,
            start_byte: None,
            end_byte: None,
            address: None,
            size: None,
            docstring: None,
            signature: None,
            return_type: None,
            visibility: None,
            is_exported: None,
            is_async: None,
            is_static: None,
            is_abstract: None,
            decorators: None,
            type_parameters: None,
            updated_at: 0,
        }
    }

    /// The node's byte range in its source file, when both offsets are
    /// known and well-formed (`start <= end`). `None` for rows indexed
    /// before schema v5 or by extractors that don't track byte offsets.
    pub fn byte_range(&self) -> Option<std::ops::Range<usize>> {
        match (self.start_byte, self.end_byte) {
            (Some(s), Some(e)) if s <= e => Some(s as usize..e as usize),
            _ => None,
        }
    }
}

/// Arbitrary JSON metadata attached to an edge.
pub type Metadata = serde_json::Map<String, serde_json::Value>;

/// Reference metadata key set on a method call whose receiver expression was
/// not a plain identifier (`v.iter().next()`, `self.map.get(k)`) and was
/// dropped, leaving only the bare method name to resolve. Resolution copies it
/// onto the edge like any other reference metadata.
pub const RECEIVER_DROPPED: &str = "receiverDropped";

/// Reference metadata key holding the dropped receiver as written, compacted
/// (`self.cache.borrow_mut()`, `Rule::new(..)`; see
/// `extraction::languages::rust::receiver_text`), so resolution can follow
/// the chain's types without re-reading the source.
pub const RECEIVER_TEXT: &str = "receiver";

/// Metadata marking a reference's receiver as dropped.
pub fn receiver_dropped_metadata() -> Metadata {
    Metadata::from_iter([(RECEIVER_DROPPED.to_string(), serde_json::Value::Bool(true))])
}

/// Metadata marking a reference's receiver as dropped, with the receiver's
/// compacted text when it could be written down.
pub fn dropped_receiver_metadata(receiver: Option<String>) -> Metadata {
    let mut metadata = receiver_dropped_metadata();
    if let Some(receiver) = receiver {
        metadata.insert(
            RECEIVER_TEXT.to_string(),
            serde_json::Value::String(receiver),
        );
    }
    metadata
}

/// Whether `metadata` marks the reference's receiver as dropped.
pub fn receiver_was_dropped(metadata: Option<&Metadata>) -> bool {
    metadata
        .and_then(|metadata| metadata.get(RECEIVER_DROPPED))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// The dropped receiver's compacted text, when extraction recorded it.
pub fn dropped_receiver_text(metadata: Option<&Metadata>) -> Option<&str> {
    metadata
        .filter(|metadata| receiver_was_dropped(Some(metadata)))
        .and_then(|metadata| metadata.get(RECEIVER_TEXT))
        .and_then(serde_json::Value::as_str)
}

/// Reference metadata key set on a PHP bare function call (`f()`, `\A\f()`).
/// `$this->m()` is also named by its bare method, so only this marker tells
/// resolution that PHP's function-name rules apply.
pub const PHP_FUNCTION_CALL: &str = "phpFunction";

/// Metadata marking a PHP bare function call.
pub fn php_function_call_metadata() -> Metadata {
    Metadata::from_iter([(PHP_FUNCTION_CALL.to_string(), serde_json::Value::Bool(true))])
}

/// Whether `metadata` marks a PHP bare function call.
pub fn is_php_function_call(metadata: Option<&Metadata>) -> bool {
    metadata
        .and_then(|metadata| metadata.get(PHP_FUNCTION_CALL))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// Reference metadata key set on a Rust path passed as a value (`map_err(db_error)`): it
/// resolves as a bare call's name would (locals shadow items), and one that names nothing in
/// the project (a local) is dropped, not kept unresolved.
pub const FN_VALUE: &str = "fnValue";

/// Metadata marking a Rust path passed as a value.
pub fn fn_value_metadata() -> Metadata {
    Metadata::from_iter([(FN_VALUE.to_string(), serde_json::Value::Bool(true))])
}

/// Whether `metadata` marks a Rust path passed as a value.
pub fn is_fn_value(metadata: Option<&Metadata>) -> bool {
    metadata
        .and_then(|metadata| metadata.get(FN_VALUE))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// Reference metadata key set on a C++ operator written infix or as a subscript (`a < b`,
/// `OB += x`, `v[i]`, recorded as `a.operator<`): one that reaches no project operator is a
/// built-in operator on a built-in type, and is dropped, not kept unresolved.
pub const OPERATOR_CALL: &str = "operatorCall";

/// Metadata marking a C++ infix or subscript operator.
pub fn operator_call_metadata() -> Metadata {
    Metadata::from_iter([(OPERATOR_CALL.to_string(), serde_json::Value::Bool(true))])
}

/// Reference metadata key set on a C++ constructor's initializer (`D() : Base(k) {}`): it
/// constructs a base, resolved only to a class the constructor's class derives from (or is,
/// delegating); a member's initializer names a field and resolves to nothing.
pub const BASE_INITIALIZER: &str = "baseInitializer";

/// Reference metadata key set on the destructor call a C++ local object makes at the end of its
/// block (`~T` at the `}`): resolved only to a project destructor, else dropped.
pub const SCOPE_EXIT: &str = "scopeExit";

/// Reference metadata key on a Swift call: its argument labels in order, `_` for an
/// unlabeled argument and `{}` for a trailing closure (`f(x, by: 2) { .. }` → `["_", "by",
/// "{}"]`). Overloads that differ only by labels are told apart by them.
pub const ARGUMENT_LABELS: &str = "argumentLabels";

/// The argument labels a Swift call carries ([`ARGUMENT_LABELS`]).
pub fn argument_labels(metadata: Option<&Metadata>) -> Option<Vec<&str>> {
    metadata?
        .get(ARGUMENT_LABELS)?
        .as_array()?
        .iter()
        .map(serde_json::Value::as_str)
        .collect()
}

/// Metadata carrying one boolean marker.
pub fn marker_metadata(key: &str) -> Metadata {
    Metadata::from_iter([(key.to_string(), serde_json::Value::Bool(true))])
}

/// Whether `metadata` carries the boolean marker `key`.
pub fn has_marker(metadata: Option<&Metadata>, key: &str) -> bool {
    metadata
        .and_then(|metadata| metadata.get(key))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// Whether `metadata` marks a reference that names nothing worth keeping when it resolves
/// nowhere: a Rust path passed as a value (a local), a C++ operator (a built-in one), a C++
/// initializer (a member's) or a local's destructor (a type without one in the project).
pub fn is_dropped_when_unresolved(metadata: Option<&Metadata>) -> bool {
    [FN_VALUE, OPERATOR_CALL, BASE_INITIALIZER, SCOPE_EXIT]
        .into_iter()
        .any(|key| has_marker(metadata, key))
}

/// An edge representing a relationship between two nodes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Edge {
    /// Source node ID
    pub source: String,
    /// Target node ID
    pub target: String,
    /// Type of relationship
    pub kind: EdgeKind,
    /// Additional context about the relationship
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    /// Line number where relationship occurs (e.g., call site)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// Column number where relationship occurs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    /// How this edge was created
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Provenance>,
}

impl Edge {
    pub fn new(source: impl Into<String>, target: impl Into<String>, kind: EdgeKind) -> Self {
        Edge {
            source: source.into(),
            target: target.into(),
            kind,
            metadata: None,
            line: None,
            column: None,
            provenance: None,
        }
    }
}

/// Metadata about a tracked file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRecord {
    /// File path relative to project root
    pub path: String,
    /// Content hash for change detection
    pub content_hash: String,
    /// Detected language
    pub language: Language,
    /// File size in bytes
    pub size: u64,
    /// Last modification timestamp (epoch milliseconds)
    pub modified_at: i64,
    /// When last indexed (epoch milliseconds)
    pub indexed_at: i64,
    /// Number of nodes extracted
    pub node_count: u32,
    /// Any extraction errors
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<ExtractionError>>,
}

// =============================================================================
// Extraction Types
// =============================================================================

/// Result from parsing a source file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractionResult {
    /// Extracted nodes
    pub nodes: Vec<Node>,
    /// Extracted edges
    pub edges: Vec<Edge>,
    /// References that couldn't be resolved yet
    pub unresolved_references: Vec<UnresolvedReference>,
    /// Any errors during extraction
    pub errors: Vec<ExtractionError>,
    /// Extraction duration in milliseconds
    pub duration_ms: f64,
}

/// Error severity for extraction errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

/// Error during code extraction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractionError {
    /// Error message
    pub message: String,
    /// File path where the error occurred
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    /// Line number if available
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// Column number if available
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    /// Error severity
    pub severity: Severity,
    /// Error code for categorization
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// A reference that couldn't be resolved during extraction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnresolvedReference {
    /// ID of the node containing the reference
    pub from_node_id: String,
    /// Name being referenced
    pub reference_name: String,
    /// Type of reference (call, type, import, etc.)
    pub reference_kind: EdgeKind,
    /// Location of the reference
    pub line: u32,
    pub column: u32,
    /// File path where reference occurs (denormalized for performance)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    /// Language of the source file (denormalized for performance)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<Language>,
    /// Possible qualified names it might resolve to
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidates: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
}

// =============================================================================
// Database Types
// =============================================================================

/// Database schema version info.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaVersion {
    /// Current schema version
    pub version: u32,
    /// When schema was created/updated (epoch milliseconds)
    pub applied_at: i64,
    /// Description of this version
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Statistics about the knowledge graph.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphStats {
    /// Total number of nodes
    pub node_count: u64,
    /// Total number of edges
    pub edge_count: u64,
    /// Number of tracked files
    pub file_count: u64,
    /// Node counts by kind
    pub nodes_by_kind: HashMap<String, u64>,
    /// Edge counts by kind
    pub edges_by_kind: HashMap<String, u64>,
    /// File counts by language
    pub files_by_language: HashMap<String, u64>,
    /// Database size in bytes
    pub db_size_bytes: u64,
    /// Last update timestamp (epoch milliseconds)
    pub last_updated: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_kind_round_trips_as_snake_case() {
        for kind in NODE_KINDS {
            let json = serde_json::to_string(&kind).unwrap();
            assert_eq!(json, format!("\"{}\"", kind.as_str()));
            let back: NodeKind = serde_json::from_str(&json).unwrap();
            assert_eq!(back, kind);
            assert_eq!(kind.as_str().parse::<NodeKind>().unwrap(), kind);
        }
    }

    #[test]
    fn edge_kind_round_trips() {
        for kind in EDGE_KINDS {
            let json = serde_json::to_string(&kind).unwrap();
            assert_eq!(json, format!("\"{}\"", kind.as_str()));
            let back: EdgeKind = serde_json::from_str(&json).unwrap();
            assert_eq!(back, kind);
        }
    }

    #[test]
    fn language_round_trips() {
        for lang in LANGUAGES {
            let json = serde_json::to_string(&lang).unwrap();
            assert_eq!(json, format!("\"{}\"", lang.as_str()));
            let back: Language = serde_json::from_str(&json).unwrap();
            assert_eq!(back, lang);
        }
    }

    #[test]
    fn node_serializes_camel_case() {
        let node = Node::new(
            "abc",
            NodeKind::Function,
            "f",
            "src/a.ts::f",
            "src/a.ts",
            Language::Typescript,
            1,
            2,
        );
        let v = serde_json::to_value(&node).unwrap();
        assert_eq!(v["qualifiedName"], "src/a.ts::f");
        assert_eq!(v["filePath"], "src/a.ts");
        assert_eq!(v["startLine"], 1);
        assert!(v.get("docstring").is_none());
    }

    #[test]
    fn node_kind_union_round_trips_without_breaking_persisted_kinds() {
        assert_eq!("union".parse::<NodeKind>(), Ok(NodeKind::Union));
        assert_eq!(serde_json::to_value(NodeKind::Union).unwrap(), "union");
        assert_eq!("struct".parse::<NodeKind>(), Ok(NodeKind::Struct));
        assert_eq!(
            serde_json::from_str::<NodeKind>("\"struct\"").unwrap(),
            NodeKind::Struct
        );
    }

    #[test]
    fn provenance_uses_hyphenated_tree_sitter() {
        assert_eq!(
            serde_json::to_string(&Provenance::TreeSitter).unwrap(),
            "\"tree-sitter\""
        );
    }
}
