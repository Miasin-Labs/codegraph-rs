//! Which crates of the project a path's first segment can name.
//!
//! `use tree_sitter::Node` and `use codegraph_analysis::graph::CodeGraph`
//! look alike; only the manifests say that the second names a crate of the
//! project. Workspace members come from `[workspace] members`, the root
//! package from its `[package]` and `[lib]` names.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use crate::resolution::frameworks::cargo_workspace::{
    get_cargo_workspace_crate_map,
    get_root_package_crate_names,
};
use crate::resolution::types::ResolutionContext;

type CrateDirs = Arc<HashMap<String, String>>;

/// Crate source directories, per project root and root-manifest contents.
static CRATE_DIRS: LazyLock<Mutex<HashMap<(String, u64), CrateDirs>>> =
    LazyLock::new(Default::default);

/// The source directory (`analysis/src/`) of the project crate `name`, or
/// `None` when `name` is not a crate of the project.
pub(in crate::resolution::name_matcher) fn project_crate_dir(
    name: &str,
    context: &dyn ResolutionContext,
) -> Option<String> {
    crate_dirs(context).get(name).cloned()
}

/// Whether `file` is in a crate of the workspace (a member, a path dependency, the root
/// package); `None` when the manifests name no crate at all.
pub(in crate::resolution::name_matcher) fn in_workspace_crate(
    file: &str,
    context: &dyn ResolutionContext,
) -> Option<bool> {
    let dirs = workspace_dirs(context);
    (!dirs.is_empty()).then(|| dirs.iter().any(|dir| file.starts_with(dir.as_str())))
}

/// The workspace crates' source directories, read once per project on each thread: the check
/// runs per candidate of every call, and [`crate_dirs`] reads and hashes the root manifest.
fn workspace_dirs(context: &dyn ResolutionContext) -> Arc<Vec<String>> {
    thread_local! {
        static DIRS: std::cell::RefCell<Option<(String, Arc<Vec<String>>)>> =
            const { std::cell::RefCell::new(None) };
    }
    let root = context.get_project_root();
    if let Some(dirs) = DIRS.with(|cached| {
        cached
            .borrow()
            .as_ref()
            .filter(|(known, _)| known == root)
            .map(|(_, dirs)| Arc::clone(dirs))
    }) {
        return dirs;
    }
    let dirs = Arc::new(crate_dirs(context).values().cloned().collect::<Vec<_>>());
    DIRS.with(|cached| *cached.borrow_mut() = Some((root.to_string(), Arc::clone(&dirs))));
    dirs
}

/// What [`crate_reaches`] needs of one file.
struct FileCrates {
    /// The crates it is a module of (several when several crate roots mount it).
    keys: Vec<String>,
    /// Its first crate is a one-file crate (an integration test, an example, a `tests/ui` file).
    one_file: bool,
    in_workspace: Option<bool>,
    directory: String,
}

/// [`FileCrates`] of `file`, kept per thread: a call's candidates are checked one by one, and
/// the module tree sits behind a lock shared by every resolver thread.
fn file_crates(file: &str, context: &dyn ResolutionContext) -> Arc<FileCrates> {
    use crate::resolution::name_matcher::rust_path::crate_keys;
    thread_local! {
        static FILES: std::cell::RefCell<(String, HashMap<String, Arc<FileCrates>>)> =
            std::cell::RefCell::new((String::new(), HashMap::new()));
    }
    const MAX_REMEMBERED: usize = 1 << 18;
    let root = context.get_project_root();
    if let Some(known) = FILES.with(|cache| {
        let cache = cache.borrow();
        (cache.0 == root)
            .then(|| cache.1.get(file).cloned())
            .flatten()
    }) {
        return known;
    }
    let keys = crate_keys(context, file);
    let crates = Arc::new(FileCrates {
        one_file: keys.first().is_some_and(|key| key.ends_with(".rs")),
        keys,
        in_workspace: in_workspace_crate(file, context),
        directory: file.rsplit_once('/').map_or("", |(dir, _)| dir).to_string(),
    });
    FILES.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.0 != root || cache.1.len() >= MAX_REMEMBERED {
            *cache = (root.to_string(), HashMap::new());
        }
        cache.1.insert(file.to_string(), Arc::clone(&crates));
    });
    crates
}

/// Whether code in `from` can reach an item in `to`: one crate, or `to` in a crate of the
/// workspace. Only a workspace crate's code is held to it (a separate workspace or loose crate
/// under the root, which the root manifest does not list, keeps its own reach), and a project
/// whose manifests name no crate reaches everything.
pub(in crate::resolution::name_matcher) fn crate_reaches(
    from: &str,
    to: &str,
    context: &dyn ResolutionContext,
) -> bool {
    let (from, to) = (file_crates(from, context), file_crates(to, context));
    if to.in_workspace == Some(true) && from.in_workspace == Some(true) {
        return true;
    }
    // (A file several crates mount, `tests/common/mod.rs`, is in each.)
    if from.keys.iter().any(|key| to.keys.contains(key)) {
        return true;
    }
    // A one-file crate is no crate's dependency; a file no crate mounts beside the caller may
    // still be its sibling module.
    if to.one_file && from.directory != to.directory {
        return false;
    }
    from.in_workspace != Some(true) || to.in_workspace == Some(true)
}

fn crate_dirs(context: &dyn ResolutionContext) -> CrateDirs {
    let manifest = context.read_file("Cargo.toml").unwrap_or_default();
    let mut hasher = DefaultHasher::new();
    manifest.hash(&mut hasher);
    let key = (context.get_project_root().to_string(), hasher.finish());
    if let Some(dirs) = CRATE_DIRS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
    {
        return Arc::clone(dirs);
    }
    let dirs = Arc::new(build(&manifest, context));
    CRATE_DIRS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key, Arc::clone(&dirs));
    dirs
}

fn build(manifest: &str, context: &dyn ResolutionContext) -> HashMap<String, String> {
    let mut dirs: HashMap<String, String> = get_cargo_workspace_crate_map(context)
        .into_iter()
        .map(|(name, member)| (name.replace('-', "_"), source_dir(&member)))
        .collect();
    for name in get_root_package_crate_names(manifest) {
        dirs.entry(name).or_insert_with(|| source_dir(""));
    }
    dirs
}

fn source_dir(member: &str) -> String {
    let member = member.trim_start_matches("./").trim_end_matches('/');
    if member.is_empty() || member == "." {
        "src/".to_string()
    } else {
        format!("{member}/src/")
    }
}
