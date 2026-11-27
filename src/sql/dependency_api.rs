//! `dependency_api(crate[, name_pattern])`: the method names each locked
//! version of a dependency defines, read from the dependency scan's cached
//! artifacts. This is the names-only first step: no owner type, signature or
//! file. The typed version is the follow-up in docs/architecture/dependency-api.md.
//!
//! Read only: a version whose artifact is not cached is reported as
//! `cached: false`, never scanned here. Indexing (`init`/`index`/`sync`)
//! builds the artifacts.

use std::path::Path;

use rusqlite::Connection;
use rusqlite::functions::{Context, FunctionFlags};
use serde_json::{Value, json};

use super::user_error;
use crate::resolution::rust_deps::{DepsEnv, LockedMethods, locked_methods};

/// Register `dependency_api` on `conn` for the project at `project_root`;
/// the store is found from the environment the way indexing finds it.
pub(super) fn register(conn: &Connection, project_root: &Path) -> rusqlite::Result<()> {
    let root = project_root.to_path_buf();
    let env = DepsEnv::from_env();
    conn.create_scalar_function(
        "dependency_api",
        -1,
        FunctionFlags::SQLITE_UTF8,
        move |ctx| dependency_api(&root, env.as_ref(), ctx),
    )
}

fn dependency_api(
    root: &Path,
    env: Option<&DepsEnv>,
    ctx: &Context<'_>,
) -> rusqlite::Result<Option<String>> {
    if !(1..=2).contains(&ctx.len()) {
        return Err(user_error(
            "dependency_api takes (crate) or (crate, name_pattern)".into(),
        ));
    }
    // A NULL crate answers NULL; a NULL pattern filters nothing.
    let Some(krate) = ctx.get::<Option<String>>(0)? else {
        return Ok(None);
    };
    let pattern = match ctx.len() {
        2 => ctx.get::<Option<String>>(1)?,
        _ => None,
    };
    let versions = locked_methods(root, env, &krate);
    let rows = rows(&krate, &versions, pattern.as_deref());
    serde_json::to_string(&rows)
        .map(Some)
        .map_err(|error| user_error(error.to_string()))
}

/// One row per method name of each version that matches `pattern`. A version
/// with no cached artifact is one row with a NULL `name` and `cached: false`,
/// so an empty answer and an unscanned version are told apart.
pub(crate) fn rows(krate: &str, versions: &[LockedMethods], pattern: Option<&str>) -> Vec<Value> {
    let mut out = Vec::new();
    for locked in versions {
        match &locked.methods {
            None => out.push(json!({
                "crate": krate,
                "version": locked.version,
                "name": null,
                "cached": false,
            })),
            Some(methods) => out.extend(
                methods
                    .iter()
                    .filter(|name| pattern.is_none_or(|pattern| like(pattern, name)))
                    .map(|name| {
                        json!({
                            "crate": krate,
                            "version": locked.version,
                            "name": name,
                            "cached": true,
                        })
                    }),
            ),
        }
    }
    out
}

/// SQLite's `LIKE` without an `ESCAPE` clause: `%` matches any run of
/// characters, `_` any one, and ASCII letters fold case. Written here because
/// the names are not in a table SQLite can match.
fn like(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let text: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut p, mut t) = (0, 0);
    // The last `%` and the text position it has absorbed up to.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == '%' {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() && (pattern[p] == '_' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if let Some((star_p, star_t)) = star {
            // Let the last `%` absorb one more character and retry.
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&ch| ch == '%')
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{LockedMethods, like, rows};

    #[test]
    fn like_matches_sqlite_without_escape() {
        let cases = [
            ("walk%", "walk_next", true),
            ("%parse", "try_parse", true),
            ("p_rse", "parse", true),
            ("PARSE", "parse", true),
            ("pars", "parse", false),
            ("%", "", true),
            ("", "", true),
            ("", "a", false),
            ("a%b%c", "axxbyyc", true),
            ("a%b", "ba", false),
            ("_", "", false),
            ("%as%", "as_str", true),
        ];
        for (pattern, text, expected) in cases {
            assert_eq!(like(pattern, text), expected, "{pattern} vs {text}");
        }
    }

    #[test]
    fn rows_name_each_cached_method_and_flag_uncached_versions() {
        let versions = [
            LockedMethods {
                version: "1.2.3".into(),
                methods: Some(vec!["as_str".into(), "parse".into()]),
            },
            LockedMethods {
                version: "2.0.0".into(),
                methods: None,
            },
        ];
        assert_eq!(
            rows("fixture", &versions, None),
            vec![
                json!({"crate": "fixture", "version": "1.2.3", "name": "as_str", "cached": true}),
                json!({"crate": "fixture", "version": "1.2.3", "name": "parse", "cached": true}),
                json!({"crate": "fixture", "version": "2.0.0", "name": null, "cached": false}),
            ]
        );
        // A pattern filters cached names; an uncached version still answers.
        assert_eq!(
            rows("fixture", &versions, Some("as%")),
            vec![
                json!({"crate": "fixture", "version": "1.2.3", "name": "as_str", "cached": true}),
                json!({"crate": "fixture", "version": "2.0.0", "name": null, "cached": false}),
            ]
        );
        assert_eq!(rows("fixture", &versions, Some("nope")).len(), 1);
    }
}
