//! Laravel Framework Resolver
//!
//! Handles Laravel-specific patterns for reference resolution.

pub(crate) mod auth;
mod routes;

use crate::resolution::types::{
    FrameworkExtractionResult,
    FrameworkResolver,
    ResolutionContext,
    ResolvedRef,
    UnresolvedRef,
};
use crate::types::{Language, Node};

const LARAVEL_HELPERS: &[&str] = &[
    "route", "view", "config", "env", "app", "abort", "redirect", "response", "request", "session",
    "url", "asset", "mix",
];

/// Laravel framework resolver.
pub struct LaravelResolver;

impl FrameworkResolver for LaravelResolver {
    fn name(&self) -> &str {
        "laravel"
    }

    fn languages(&self) -> Option<&[Language]> {
        Some(&[Language::Php])
    }

    fn detect(&self, context: &dyn ResolutionContext) -> bool {
        // Check for artisan file (Laravel signature)
        context.file_exists("artisan") || context.file_exists("app/Http/Kernel.php")
    }

    /// `Class@method` route refs name no declared symbol, so resolveOne's
    /// pre-filter would drop them before resolve() runs (Pattern 2). Claim them —
    /// same hook the django ORM / Rails routing work needed.
    fn claims_reference(&self, name: &str) -> bool {
        routes::is_handler_ref(name)
    }

    fn resolve(
        &self,
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        let name = reference.reference_name.as_str();

        // Pattern 1: Helper function calls - route(), view(), config()
        if LARAVEL_HELPERS.contains(&name) {
            // These are Laravel helpers - external
            return None;
        }

        // Pattern 2: route handlers
        routes::resolve_handler(reference, context)
    }

    fn extract_parsed(
        &self,
        file_path: &str,
        content: &str,
        tree: &tree_sitter::Tree,
    ) -> Option<FrameworkExtractionResult> {
        Some(routes::extract(file_path, content, tree))
    }

    fn post_extract(&self, context: &dyn ResolutionContext) -> Option<Vec<Node>> {
        Some(routes::post_extract(context))
    }
}
