//! Reference resolution.
//!
//! Re-exports `ReferenceResolver`, `create_resolver` and everything from
//! `types`. Leaf-module functions are not re-exported; reach them via their
//! modules (`crate::resolution::name_matcher::match_reference`, etc.).

pub mod alias_binding;
mod call_target;
pub mod callback_synthesizer;
pub mod external;
pub mod foreign;
pub mod frameworks;
pub mod go_module;
#[cfg(feature = "gpu")]
pub mod gpu;
pub mod import_resolver;
mod jvm_scope;
pub(crate) mod line_index;
pub mod lru_cache;
pub mod name_matcher;
pub mod path_aliases;
pub(crate) mod php_classes;
pub(crate) mod php_functions;
mod python_super;
pub mod resolver;
pub mod rust_deps;
pub mod strip_comments;
pub mod swift_objc_bridge;
pub mod types;
pub mod unresolved_calls;
pub mod workspace_packages;

pub use foreign::{ForeignText, ForeignTypes};
pub use resolver::{ReferenceResolver, ResolverContext, create_resolver};
pub use types::*;
