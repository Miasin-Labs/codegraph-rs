//! Cache sizing and snapshot threshold configuration.

use super::ReferenceResolver;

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
