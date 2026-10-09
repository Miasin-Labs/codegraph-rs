//! Extraction module: source files → nodes, edges, and unresolved references.
//!
//! Re-exports the orchestrator (`ExtractionOrchestrator`, `extract_from_source`,
//! `scan_directory`, `hash_content`, `build_default_ignore`), the grammar
//! helpers, the standalone extractors, the `LanguageExtractor` contract,
//! `generate_node_id`, and `is_generated_file`.

pub mod astro_extractor;
pub mod cfml_extractor;
pub mod dfm_extractor;
pub mod extraction_version;
pub(crate) mod file_selection;
pub mod generated_detection;
pub mod grammars;
pub mod ida_c_extractor;
pub mod ida_manifest;
pub mod languages;
pub mod liquid_extractor;
pub mod lwc_template;
pub mod markdown;
pub mod mybatis_extractor;
pub mod orchestrator;
pub mod razor_extractor;
pub mod salesforce_markup;
pub mod svelte_extractor;
pub mod tree_sitter_helpers;
pub mod tree_sitter_types;
pub mod tree_sitter_wrapper;
pub mod unlace_extractor;
pub mod vue_extractor;

pub use astro_extractor::AstroExtractor;
pub use cfml_extractor::CfmlExtractor;
pub use dfm_extractor::DfmExtractor;
pub use extraction_version::EXTRACTION_VERSION;
pub use generated_detection::{
    GeneratedFilePredicate,
    GenerationStatus,
    detect_generated_file,
    has_generated_header,
    is_generated_file,
};
pub use grammars::*;
pub use ida_c_extractor::{IdaCExtractor, is_ida_generated_c};
pub use ida_manifest::{FuncManifest, parse_failed_addrs, synthesize_stub_nodes};
pub use languages::extractor_for;
pub use liquid_extractor::LiquidExtractor;
pub use lwc_template::LwcTemplateExtractor;
pub use markdown::MarkdownExtractor;
pub use mybatis_extractor::MyBatisExtractor;
pub use orchestrator::{
    ChangedFiles,
    ExtractionOrchestrator,
    FileStats,
    IndexPhase,
    IndexProgress,
    IndexResult,
    ReconcileResult,
    SyncResult,
    UnsupportedExtension,
    build_default_ignore,
    extract_from_source,
    hash_content,
    scan_directory,
};
pub use razor_extractor::RazorExtractor;
pub use salesforce_markup::SalesforceMarkupExtractor;
pub use svelte_extractor::{ScriptExtractorLookup, SvelteExtractor};
pub use tree_sitter_helpers::{
    generate_node_id,
    get_child_by_field,
    get_node_text,
    get_preceding_docstring,
};
pub use tree_sitter_types::*;
pub use tree_sitter_wrapper::TreeSitterExtractor;
pub use unlace_extractor::{UnlaceCExtractor, is_unlace_c};
pub use vue_extractor::VueExtractor;
