//! Laravel Framework Resolver
//!
//! Handles Laravel-specific patterns for reference resolution.
//! Ported from `src/resolution/frameworks/laravel.ts`.

pub(crate) mod auth;
pub(crate) mod eloquent;
mod eloquent_api;
mod routes;

use std::sync::LazyLock;

use regex::Regex;

use crate::resolution::php_classes::{self, StaticCall};
use crate::resolution::types::{
    FrameworkExtractionResult,
    FrameworkResolver,
    ResolutionContext,
    ResolvedRef,
    UnresolvedRef,
};
use crate::types::{Language, Node};

static MODEL_CALL_CLAIM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:self|static|parent|\\?[A-Za-z_]\w*(?:\\[A-Za-z_]\w*)+)::\w+$").unwrap()
});

const LARAVEL_HELPERS: &[&str] = &[
    "route", "view", "config", "env", "app", "abort", "redirect", "response", "request", "session",
    "url", "asset", "mix",
];

/// Laravel framework resolver (TS `laravelResolver`).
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
    /// pre-filter would drop them before resolve() runs (Pattern 3). Claim them —
    /// same hook the django ORM / Rails routing work needed. So does an
    /// Eloquent call whose class the pre-filter can't read as a name
    /// (`static::where`, `\App\Models\User::find`).
    /// So does an instance call, which may be Eloquent's on a typed receiver
    /// (`$contact->tasks()->findOrFail`, `$query->active()` of `scopeActive`).
    fn claims_reference(&self, name: &str) -> bool {
        routes::is_handler_ref(name) || MODEL_CALL_CLAIM_RE.is_match(name) || name.contains('.')
    }

    fn resolve(
        &self,
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        let name = reference.reference_name.as_str();

        // Pattern 1: Model::method() - Eloquent static calls
        if let Some(StaticCall::Undeclared(lineage)) = php_classes::static_call(reference, context)
        {
            let (_, method) = name.rsplit_once("::")?;
            return eloquent::resolve_model_call(reference, method, &lineage, context);
        }

        // Pattern 2: Helper function calls - route(), view(), config()
        if LARAVEL_HELPERS.contains(&name) {
            // These are Laravel helpers - external
            return None;
        }

        // Pattern 3: route handlers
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
