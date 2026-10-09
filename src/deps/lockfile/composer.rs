//! `composer.lock` (PHP).
//!
//! `packages` and `packages-dev` list every package with its locked version
//! and where it came from (`dist`/`source`; a `path` repository's dist is a
//! local directory). Composer installs each one in `vendor/<vendor>/<name>`
//! and records what it installed there in `vendor/composer/installed.json`.
//! PHP runs `vendor/`, and a checkout's `vendor/` often lags its lock (a
//! pull without `composer install`), so an installed package is keyed by
//! the version installed — the code a shard of it holds — and the lock's
//! version is kept as `lock_version`. A `dev-…`/`….x-dev` version names a
//! branch, not code: it is keyed by the commit (`9.x-dev+git.<rev12>`).
//! Direct: named in the adjacent `composer.json`'s `require` or
//! `require-dev`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::deps::model::{DepKey, DepSource, Ecosystem, ResolvedDep};

/// Parse the composer.lock at `lockfile` (relative to the project root; `dir`
/// is its directory, `abs_dir` the same on disk).
pub(crate) fn parse(
    text: &str,
    lockfile: &str,
    dir: &str,
    abs_dir: &Path,
) -> Result<Vec<ResolvedDep>, String> {
    let doc: Value = serde_json::from_str(text).map_err(|e| format!("{lockfile}: {e}"))?;
    let declared = declared_names(abs_dir);
    let installed = installed_packages(abs_dir);
    let mut out = Vec::new();
    for section in ["packages", "packages-dev"] {
        for package in doc
            .get(section)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let field = |k: &str| package.get(k).and_then(Value::as_str);
            let (Some(name), Some(lock_version)) = (field("name"), field("version")) else {
                continue;
            };
            let installed = installed.get(name);
            let (entry, version) = match installed {
                Some(entry) => (entry, entry.get("version").and_then(Value::as_str)),
                None => (package, Some(lock_version)),
            };
            let Some(version) = version else { continue };
            let source = source_of(entry, version);
            out.push(ResolvedDep {
                key: DepKey::for_source(Ecosystem::Composer, name, version, &source),
                lock_version: lock_version.to_string(),
                direct: match source {
                    DepSource::Path { .. } => None,
                    _ => Some(declared.contains(name)),
                },
                source,
                lockfile: lockfile.to_string(),
                install_path: installed.map(|_| join_dir(dir, &format!("vendor/{name}"))),
            });
        }
    }
    Ok(out)
}

/// A `path` repository's dist is a local directory; a branch (`dev-main`,
/// `9.x-dev`) is pinned to the commit its `source` (else `dist`) names.
fn source_of(package: &Value, version: &str) -> DepSource {
    let field = |section: &str, k: &str| {
        package
            .get(section)
            .and_then(|s| s.get(k))
            .and_then(Value::as_str)
    };
    if field("dist", "type") == Some("path") {
        return DepSource::Path {
            path: field("dist", "url").map(str::to_string),
        };
    }
    if !(version.starts_with("dev-") || version.ends_with("-dev")) {
        return DepSource::Registry;
    }
    let pinned = ["source", "dist"]
        .into_iter()
        .find_map(|section| Some((field(section, "url")?, field(section, "reference")?)));
    match pinned {
        Some((url, rev)) => DepSource::Git {
            url: url.to_string(),
            rev: rev.to_string(),
        },
        None => DepSource::Registry,
    }
}

fn declared_names(dir: &Path) -> HashSet<String> {
    let Some(manifest) = fs::read_to_string(dir.join("composer.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    else {
        return HashSet::new();
    };
    ["require", "require-dev"]
        .iter()
        .filter_map(|k| manifest.get(*k).and_then(Value::as_object))
        .flat_map(|deps| deps.keys().cloned())
        .collect()
}

/// Package name → its `installed.json` entry (Composer 2 wraps the list in
/// `{"packages": [...]}`, Composer 1 writes the bare list).
fn installed_packages(dir: &Path) -> HashMap<String, Value> {
    let Some(doc) = fs::read_to_string(dir.join("vendor/composer/installed.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    else {
        return HashMap::new();
    };
    let packages = doc.get("packages").unwrap_or(&doc);
    packages
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p.get("name")?.as_str()?.to_string(), p.clone())))
        .collect()
}

fn join_dir(dir: &str, rel: &str) -> String {
    if dir.is_empty() {
        rel.to_string()
    } else {
        format!("{dir}/{rel}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_packages_with_their_installed_paths() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("composer.json"),
            r#"{"require": {"php": "^8.1", "laravel/framework": "^9.0"}}"#,
        )
        .unwrap();
        fs::create_dir_all(dir.path().join("vendor/composer")).unwrap();
        fs::write(
            dir.path().join("vendor/composer/installed.json"),
            r#"{"packages": [
                {"name": "laravel/framework", "version": "9.x-dev",
                 "source": {"type": "git", "url": "https://l", "reference": "fedcba9876543210"}},
                {"name": "nesbot/carbon", "version": "2.72.6"}
            ]}"#,
        )
        .unwrap();
        let lock = r#"{
            "packages": [
                {"name": "laravel/framework", "version": "v9.52.21",
                 "dist": {"type": "zip", "url": "https://x"}},
                {"name": "nesbot/carbon", "version": "2.72.6",
                 "dist": {"type": "zip", "url": "https://y"}},
                {"name": "acme/local", "version": "dev-main",
                 "dist": {"type": "path", "url": "../local"}}
            ],
            "packages-dev": [
                {"name": "acme/forked", "version": "dev-fix",
                 "source": {"type": "git", "url": "https://z", "reference": "0123456789abcdef"}}
            ]
        }"#;
        let deps = parse(lock, "composer.lock", "", dir.path()).unwrap();
        let summary: Vec<(String, Option<bool>, Option<String>)> = deps
            .iter()
            .map(|d| (d.key.to_string(), d.direct, d.install_path.clone()))
            .collect();
        assert_eq!(
            summary,
            vec![
                // vendor/ lags the lock: keyed by what is installed.
                (
                    "composer:laravel/framework@9.x-dev+git.fedcba987654".into(),
                    Some(true),
                    Some("vendor/laravel/framework".into())
                ),
                (
                    "composer:nesbot/carbon@2.72.6".into(),
                    Some(false),
                    Some("vendor/nesbot/carbon".into())
                ),
                ("composer:acme/local@dev-main+path".into(), None, None),
                (
                    "composer:acme/forked@dev-fix+git.0123456789ab".into(),
                    Some(false),
                    None
                ),
            ]
        );
    }
}
