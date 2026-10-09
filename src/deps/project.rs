//! Recording a project: parse its lockfiles, locate each dependency's
//! source, and store the result in the registry under the project's
//! canonical checkout root.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use super::error::DepsResult;
use super::locate::SourceRoots;
use super::locate::composer::Autoload;
use super::lockfile::{self, Lockfile};
use super::model::{DepSource, Ecosystem, ResolvedDep};
use super::registry::{LocatedDep, RecordSummary, Registry};
use crate::resolution::php_classes;

/// A project's key everywhere in the federation (registry, atlas): its
/// canonical root path. Falls back to the path as given when it can't be
/// canonicalized (it no longer exists).
pub fn canonical_root(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// Per-ecosystem tallies of one recording.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EcosystemCounts {
    pub dependencies: usize,
    pub direct: usize,
    /// Registry/git sources found on this machine.
    pub located: usize,
    /// Registry/git sources not found.
    pub unavailable: usize,
    /// Local path dependencies (the atlas's; no shard).
    pub path: usize,
}

/// What [`record_project`] did.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordReport {
    pub root: String,
    pub lockfiles: Vec<Lockfile>,
    /// The lockfiles were unchanged since the last recording; nothing was
    /// re-parsed.
    pub unchanged: bool,
    pub summary: RecordSummary,
    pub by_ecosystem: BTreeMap<Ecosystem, EcosystemCounts>,
    /// Lockfiles that failed to parse.
    pub errors: Vec<String>,
}

/// Parse, locate and record the dependencies of the project at `root`.
/// With `force` false, a project whose lockfiles are unchanged since it was
/// last recorded is left as is (`unchanged`). A project without lockfiles
/// is only written when it was recorded before (its usages are cleared).
pub fn record_project(
    registry: &mut Registry,
    root: &Path,
    roots: &SourceRoots,
    force: bool,
    now_ms: i64,
) -> DepsResult<RecordReport> {
    let canonical = canonical_root(root);
    let root_path = PathBuf::from(&canonical);
    let lockfiles = lockfile::discover(&root_path);
    // A Rust project also depends on its toolchain's library; a new
    // toolchain is a new dependency even with the lockfile unchanged.
    let toolchain = lockfiles
        .iter()
        .any(|l| l.kind.ecosystem() == Ecosystem::Crates)
        .then(|| roots.toolchain.resolve(&root_path))
        .flatten();
    let mut fingerprint = lockfile::fingerprint(&lockfiles);
    if let Some(toolchain) = &toolchain {
        fingerprint.push_str("+std:");
        fingerprint.push_str(&toolchain.version);
    }
    let previous = registry.project_fingerprint(&canonical)?;
    let mut report = RecordReport {
        root: canonical.clone(),
        lockfiles: lockfiles.clone(),
        ..RecordReport::default()
    };
    if lockfiles.is_empty() && previous.is_none() {
        return Ok(report);
    }
    if !force && previous.as_deref() == Some(fingerprint.as_str()) {
        report.unchanged = true;
        return Ok(report);
    }

    let mut manifest = lockfile::read_project(&root_path);
    report.errors = manifest.errors;
    mark_imported_composer_packages(&root_path, roots, &mut manifest.deps);
    let mut located: Vec<LocatedDep> = manifest
        .deps
        .into_iter()
        .map(|dep| {
            let source_dir = roots.locate(&dep, &root_path);
            LocatedDep { dep, source_dir }
        })
        .collect();
    if let Some(toolchain) = toolchain {
        located.push(LocatedDep {
            dep: toolchain.as_dependency(),
            source_dir: Some(toolchain.library),
        });
    }
    for l in &located {
        let counts = report.by_ecosystem.entry(l.dep.key.ecosystem).or_default();
        counts.dependencies += 1;
        if l.dep.direct == Some(true) {
            counts.direct += 1;
        }
        match (&l.dep.source, &l.source_dir) {
            (DepSource::Path { .. }, _) => counts.path += 1,
            (_, Some(_)) => counts.located += 1,
            (_, None) => counts.unavailable += 1,
        }
    }
    report.summary =
        registry.record_project(&canonical, &fingerprint, lockfiles.len(), &located, now_ms)?;
    Ok(report)
}

/// A transitive Composer package the project's PHP reaches is direct: PHP
/// code may use any installed package's classes. It is reached when the
/// project names one of its classes — a `use` import or a fully qualified
/// `\A\B` (Filament's `forms` and `tables`, pulled in by `filament/filament`)
/// — or when one of its classes or traits is an ancestor of a class reached
/// so (`filament/support`, whose `Component` the `forms` components extend).
/// The names come from the project's index (none before the first index);
/// ancestors from the vendor sources' class heads.
pub fn mark_imported_composer_packages(root: &Path, roots: &SourceRoots, deps: &mut [ResolvedDep]) {
    let mut packages = Vec::new();
    let mut by_prefix: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, dep) in deps.iter().enumerate() {
        if dep.key.ecosystem != Ecosystem::Composer {
            continue;
        }
        let Some(dir) = roots.locate(dep, root) else {
            continue;
        };
        let autoload = Autoload::read(&dir);
        for prefix in &autoload.namespaces {
            if !prefix.is_empty() {
                by_prefix
                    .entry(prefix.clone())
                    .or_default()
                    .push(packages.len());
            }
        }
        packages.push((index, dir, autoload));
    }
    if !packages
        .iter()
        .any(|(index, ..)| deps[*index].direct == Some(false))
    {
        return;
    }
    let mut seen = HashSet::new();
    let mut pending = php_names(root);
    while let Some(name) = pending.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let short = name.rsplit('\\').next().unwrap_or(&name);
        let prefixes = name
            .match_indices('\\')
            .map(|(at, _)| &name[..at])
            .chain([name.as_str()]);
        for package in prefixes
            .filter_map(|prefix| by_prefix.get(prefix))
            .flatten()
        {
            let (index, dir, autoload) = &packages[*package];
            if deps[*index].direct == Some(false) {
                deps[*index].direct = Some(true);
            }
            for file in autoload.class_files(dir, &name) {
                if let Ok(source) = std::fs::read_to_string(&file) {
                    pending.extend(php_classes::declared_ancestors(&source, short));
                }
            }
        }
    }
}

/// The qualified names the project's PHP imports or writes fully
/// qualified, from its index.
fn php_names(root: &Path) -> Vec<String> {
    let Ok(conn) = crate::atlas::ro::open_read_only(
        &crate::db::get_database_path(root),
        Duration::from_millis(500),
    ) else {
        return Vec::new();
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT name FROM nodes WHERE kind = 'import' AND language = 'php'
         UNION
         SELECT DISTINCT substr(reference_name, 2) FROM unresolved_refs
          WHERE language = 'php' AND reference_name LIKE '\\%'
         UNION
         SELECT DISTINCT substr(e.reference_name, 2) FROM external_edges e
          JOIN nodes n ON n.id = e.source
          WHERE n.language = 'php' AND e.reference_name LIKE '\\%'",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.flatten()
        .map(|name| match name.split_once("::") {
            Some((class, _)) => class.to_string(),
            None => name,
        })
        .collect()
}
