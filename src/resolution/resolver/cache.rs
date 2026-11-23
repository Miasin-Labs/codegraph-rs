//! Cache sizing and snapshot threshold configuration.

use super::ReferenceResolver;
use crate::error::log_warn;

/// Cache size limits. Each per-resolver cache is bounded so memory
/// stays flat on large codebases (20k+ files). Sizes were chosen to
/// cover the working set for typical resolution batches without
/// exceeding a few hundred MB worst-case. Override via the env var
/// `CODEGRAPH_RESOLVER_CACHE_SIZE` (single integer applied to all
/// caches) when tuning for very large or very small projects.
const DEFAULT_CACHE_LIMIT: usize = 5_000;

/// The cache limit `CODEGRAPH_RESOLVER_CACHE_SIZE` asks for: a positive
/// integer, else the default (unset, empty, zero or not a number).
pub(super) fn resolve_cache_limit() -> usize {
    std::env::var("CODEGRAPH_RESOLVER_CACHE_SIZE")
        .ok()
        .as_deref()
        .and_then(parse_cache_limit)
        .unwrap_or(DEFAULT_CACHE_LIMIT)
}

fn parse_cache_limit(raw: &str) -> Option<usize> {
    raw.trim().parse::<usize>().ok().filter(|&n| n > 0)
}

impl ReferenceResolver {
    /// Pre-build lightweight caches for resolution.
    /// Node lookups are now handled by indexed SQLite queries instead of
    /// loading all nodes into memory (which caused OOM on large codebases).
    /// We cache the set of known symbol names for fast pre-filtering.
    pub fn warm_caches(&self) {
        if self.context.caches_warmed.get() {
            return;
        }

        match self.context.queries.get_all_file_paths() {
            Ok(paths) => {
                *self.context.known_files.borrow_mut() = Some(paths.into_iter().collect());
            }
            Err(error) => {
                log_warn(
                    "Failed to warm known-files cache",
                    Some(&serde_json::json!({ "error": error.to_string() })),
                );
                *self.context.known_files.borrow_mut() = None;
            }
        }

        match self.context.queries.get_all_node_names() {
            Ok(names) => {
                *self.context.known_names.borrow_mut() = Some(names.into_iter().collect());
            }
            Err(error) => {
                log_warn(
                    "Failed to warm known-names cache",
                    Some(&serde_json::json!({ "error": error.to_string() })),
                );
                *self.context.known_names.borrow_mut() = None;
            }
        }

        self.context.caches_warmed.set(true);
    }

    /// Clear internal caches
    pub fn clear_caches(&self) {
        self.context.clear_caches();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_limit_is_a_positive_integer_or_nothing() {
        assert_eq!(parse_cache_limit("123"), Some(123));
        assert_eq!(parse_cache_limit("  42  "), Some(42));
        assert_eq!(parse_cache_limit("123abc"), None);
        assert_eq!(parse_cache_limit("-7"), None);
        assert_eq!(parse_cache_limit("abc"), None);
        assert_eq!(parse_cache_limit(""), None);
        assert_eq!(parse_cache_limit("0"), None);
    }
}
