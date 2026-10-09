//! Search module — field-qualified FTS query parsing plus shared term
//! extraction / scoring helpers.
//!
//! Everything public is re-exported here for convenience.

pub mod identifier_segments;
pub mod query_parser;
pub mod query_utils;

pub use identifier_segments::split_identifier_segments;
pub use query_parser::{ParsedQuery, bounded_edit_distance, parse_query};
pub use query_utils::{
    STOP_WORDS,
    extract_search_terms,
    extract_search_terms_opts,
    get_stem_variants,
    is_distinctive_identifier,
    is_test_file,
    is_test_source_file,
    is_test_symbol,
    kind_bonus,
    name_match_bonus,
    node_bonus,
    score_path_relevance,
};
