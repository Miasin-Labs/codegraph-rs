//! Reference resolution (ported from `src/resolution/`).
//!
//! `src/resolution/index.ts` exports `ReferenceResolver`, `createResolver`
//! and re-exports everything from `./types` — mirrored below. Leaf-module
//! functions (`matchReference`, `resolveViaImport`, …) were NOT re-exported
//! by the TS barrel; reach them via their modules
//! (`crate::resolution::name_matcher::match_reference`, etc.).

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
pub mod resolver;
pub mod rust_deps;
pub mod strip_comments;
pub mod swift_objc_bridge;
pub mod types;
pub mod unresolved_calls;
pub mod workspace_packages;

// Re-export types (TS `export * from './types'`)
// The module's public classes/functions (TS `export class ReferenceResolver`
// / `export function createResolver`).
pub use foreign::{ForeignText, ForeignTypes};
pub use resolver::{ReferenceResolver, ResolverContext, create_resolver};
pub use types::*;
