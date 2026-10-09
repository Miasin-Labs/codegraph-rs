mod context;
mod policy;
mod scopes;

use std::any::Any;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use crate::analyze::rules::models::{self, ModelDb};
use crate::db::QueryBuilder;
use crate::error::Result;
use crate::resolution::go_module::load_go_module;
use crate::resolution::import_resolver::load_cpp_include_dirs;
use crate::resolution::name_matcher::{LocalUse, RustUse};
use crate::resolution::path_aliases::load_project_aliases;
use crate::resolution::rust_deps::{self, RustDependencyApi};
use crate::resolution::types::{AliasMap, GoModule, ImportMapping, ReExport, WorkspacePackages};
use crate::resolution::workspace_packages::load_workspace_packages;
use crate::types::{Language, Node, NodeKind};

pub(super) struct ResolverSnapshot {
    context: Arc<SnapshotContext>,
}

type ImportCacheKey = (String, Language);
type NodeIndex = u32;
type LookupIndex = HashMap<u64, IndexBucket>;

/// Most lookup keys identify a single node. Keeping that index inline avoids a
/// heap allocation per symbol while still supporting overloaded names and the
/// (rare) hash collision.
enum IndexBucket {
    One(NodeIndex),
    Many(Vec<NodeIndex>),
}

impl IndexBucket {
    fn push(&mut self, index: NodeIndex) {
        match self {
            Self::One(previous) => {
                *self = Self::Many(vec![*previous, index]);
            }
            Self::Many(indices) => indices.push(index),
        }
    }

    fn as_slice(&self) -> &[NodeIndex] {
        match self {
            Self::One(index) => std::slice::from_ref(index),
            Self::Many(indices) => indices,
        }
    }
}

fn fingerprint(value: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn add_lookup(index: &mut LookupIndex, key: &str, node_index: NodeIndex) {
    match index.entry(fingerprint(key)) {
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert(IndexBucket::One(node_index));
        }
        std::collections::hash_map::Entry::Occupied(mut entry) => {
            entry.get_mut().push(node_index);
        }
    }
}

pub(super) struct SnapshotContext {
    project_root: String,
    nodes: Vec<Node>,
    nodes_by_id: LookupIndex,
    nodes_by_file: LookupIndex,
    nodes_by_name: LookupIndex,
    nodes_by_qualified_name: LookupIndex,
    nodes_by_kind: HashMap<NodeKind, IndexBucket>,
    nodes_by_lower_name: LookupIndex,
    scopes: scopes::ScopeIndex,
    all_files: Vec<String>,
    known_files: LookupIndex,
    project_aliases: Option<AliasMap>,
    models: Option<Arc<ModelDb>>,
    go_module: Option<GoModule>,
    workspace_packages: Option<WorkspacePackages>,
    cpp_include_dirs: Vec<String>,
    rust_dependency_api: Option<RustDependencyApi>,
    file_cache: Mutex<HashMap<String, Option<Arc<str>>>>,
    import_mapping_cache: Mutex<HashMap<ImportCacheKey, Vec<ImportMapping>>>,
    re_export_cache: Mutex<HashMap<ImportCacheKey, Vec<ReExport>>>,
    rust_use_cache: Mutex<HashMap<String, Arc<[RustUse]>>>,
    rust_fn_use_cache: Mutex<HashMap<String, Arc<[LocalUse]>>>,
    file_derived_cache: Mutex<HashMap<(String, &'static str), Arc<dyn Any + Send + Sync>>>,
}

impl ResolverSnapshot {
    pub(super) fn build(project_root: &str, queries: &QueryBuilder) -> Result<Self> {
        let nodes = queries.get_all_nodes()?;
        let all_files = queries.get_all_file_paths()?;
        let context = SnapshotContext::from_nodes(project_root, nodes, all_files)?;

        Ok(Self {
            context: Arc::new(context),
        })
    }

    pub(super) fn context(&self) -> &SnapshotContext {
        &self.context
    }

    pub(super) fn shared_context(&self) -> Arc<SnapshotContext> {
        Arc::clone(&self.context)
    }
}

impl SnapshotContext {
    /// Every lookup returns its nodes in source order — file path, position,
    /// then id — so a strategy that keeps the first of equally ranked
    /// candidates picks the same one whatever order parallel extraction
    /// stored them in.
    pub(super) fn from_nodes(
        project_root: &str,
        mut nodes: Vec<Node>,
        all_files: Vec<String>,
    ) -> Result<Self> {
        nodes.sort_unstable_by(|a, b| {
            (&a.file_path, a.start_line, a.start_column, &a.id).cmp(&(
                &b.file_path,
                b.start_line,
                b.start_column,
                &b.id,
            ))
        });
        let mut nodes_by_id = HashMap::with_capacity(nodes.len());
        let mut nodes_by_file = HashMap::new();
        let mut nodes_by_name = HashMap::new();
        let mut nodes_by_qualified_name = HashMap::new();
        let mut nodes_by_kind = HashMap::new();
        let mut nodes_by_lower_name = HashMap::new();

        for (offset, node) in nodes.iter().enumerate() {
            let index = NodeIndex::try_from(offset).map_err(|_| {
                crate::error::CodeGraphError::other(
                    "resolver snapshot exceeds the supported node count",
                )
            })?;
            add_lookup(&mut nodes_by_id, &node.id, index);
            add_lookup(&mut nodes_by_file, &node.file_path, index);
            add_lookup(&mut nodes_by_name, &node.name, index);
            add_lookup(&mut nodes_by_qualified_name, &node.qualified_name, index);
            match nodes_by_kind.entry(node.kind) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(IndexBucket::One(index));
                }
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    entry.get_mut().push(index);
                }
            }
            add_lookup(&mut nodes_by_lower_name, &node.name.to_lowercase(), index);
        }

        let mut known_files = HashMap::with_capacity(all_files.len());
        for (offset, file_path) in all_files.iter().enumerate() {
            let index = NodeIndex::try_from(offset).map_err(|_| {
                crate::error::CodeGraphError::other(
                    "resolver snapshot exceeds the supported file count",
                )
            })?;
            add_lookup(&mut known_files, file_path, index);
        }

        let scopes = scopes::ScopeIndex::build(&nodes);
        Ok(Self {
            project_root: project_root.to_string(),
            scopes,
            nodes,
            nodes_by_id,
            nodes_by_file,
            nodes_by_name,
            nodes_by_qualified_name,
            nodes_by_kind,
            nodes_by_lower_name,
            all_files,
            known_files,
            project_aliases: load_project_aliases(project_root),
            models: models::for_project(std::path::Path::new(project_root)),
            go_module: load_go_module(project_root),
            workspace_packages: load_workspace_packages(project_root),
            cpp_include_dirs: load_cpp_include_dirs(project_root),
            rust_dependency_api: rust_deps::load(std::path::Path::new(project_root)),
            file_cache: Mutex::new(HashMap::new()),
            import_mapping_cache: Mutex::new(HashMap::new()),
            re_export_cache: Mutex::new(HashMap::new()),
            rust_use_cache: Mutex::new(HashMap::new()),
            rust_fn_use_cache: Mutex::new(HashMap::new()),
            file_derived_cache: Mutex::new(HashMap::new()),
        })
    }

    pub(super) fn get_node_by_id(&self, node_id: &str) -> Option<&Node> {
        self.nodes_by_id
            .get(&fingerprint(node_id))
            .into_iter()
            .flat_map(IndexBucket::as_slice)
            .filter_map(|index| self.nodes.get(*index as usize))
            .find(|node| node.id == node_id)
    }

    fn known_has(&self, name: &str) -> bool {
        self.lookup_node_refs(&self.nodes_by_name, name, |node, key| node.name == key)
            .next()
            .is_some()
    }

    fn lookup_node_refs<'a, F>(
        &'a self,
        index: &'a LookupIndex,
        key: &'a str,
        matches: F,
    ) -> impl Iterator<Item = &'a Node> + 'a
    where
        F: Fn(&Node, &str) -> bool + 'a,
    {
        index
            .get(&fingerprint(key))
            .into_iter()
            .flat_map(IndexBucket::as_slice)
            .filter_map(|index| self.nodes.get(*index as usize))
            .filter(move |node| matches(node, key))
    }

    fn lookup_nodes<F>(&self, index: &LookupIndex, key: &str, matches: F) -> Vec<Node>
    where
        F: Fn(&Node, &str) -> bool,
    {
        self.lookup_node_refs(index, key, matches)
            .cloned()
            .collect()
    }

    fn known_file(&self, file_path: &str) -> bool {
        self.known_files
            .get(&fingerprint(file_path))
            .into_iter()
            .flat_map(IndexBucket::as_slice)
            .filter_map(|index| self.all_files.get(*index as usize))
            .any(|candidate| candidate == file_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolution::types::ResolutionContext;

    fn node(id: &str, name: &str, qualified_name: &str, file_path: &str) -> Node {
        Node::new(
            id,
            NodeKind::Function,
            name,
            qualified_name,
            file_path,
            Language::Rust,
            1,
            2,
        )
    }

    #[test]
    fn compact_indexes_share_one_node_arena() {
        let context = SnapshotContext::from_nodes(
            "/missing",
            vec![
                node("n1", "run", "a::run", "src/a.rs"),
                node("n2", "run", "b::run", "src/b.rs"),
            ],
            vec!["src/a.rs".into(), "src/b.rs".into()],
        )
        .unwrap();

        assert_eq!(context.nodes.len(), 2);
        assert!(std::ptr::eq(
            context.get_node_by_id("n1").unwrap(),
            &context.nodes[0]
        ));
        assert_eq!(context.get_nodes_by_name("run"), context.nodes);
        assert!(context.file_exists("src/a.rs"));
        assert!(!context.file_exists("src/missing.rs"));

        // The old layout retained six complete `Node` values per symbol.
        // The compact layout retains one Node plus six four-byte indices.
        assert!(std::mem::size_of::<Node>() > 6 * std::mem::size_of::<NodeIndex>());
    }

    #[test]
    fn lookups_list_nodes_in_source_order_whatever_the_stored_order() {
        let a = node("n1", "run", "a::run", "src/a.rs");
        let b = node("n2", "run", "b::run", "src/b.rs");
        let ids = |nodes: Vec<Node>| {
            let context = SnapshotContext::from_nodes("/missing", nodes, Vec::new()).unwrap();
            context
                .get_nodes_by_name("run")
                .into_iter()
                .map(|node| node.id)
                .collect::<Vec<_>>()
        };

        assert_eq!(ids(vec![b.clone(), a.clone()]), ["n1", "n2"]);
        assert_eq!(ids(vec![a, b]), ["n1", "n2"]);
    }

    #[test]
    fn compact_indexes_keep_exact_lookup_semantics() {
        let context = SnapshotContext::from_nodes(
            "/missing",
            vec![
                node("n1", "Run", "a::Run", "src/a.rs"),
                node("n2", "run", "b::run", "src/a.rs"),
            ],
            vec!["src/a.rs".into()],
        )
        .unwrap();

        assert_eq!(context.get_nodes_by_name("Run").len(), 1);
        assert_eq!(context.get_nodes_by_qualified_name("b::run").len(), 1);
        assert_eq!(context.get_nodes_by_lower_name("run").len(), 2);
        assert_eq!(context.get_nodes_in_file("src/a.rs").len(), 2);
        assert!(context.get_node_by_id("unknown").is_none());
    }

    // Regression for upstream #1631: the filesystem fallback in `file_exists`
    // must stay inside the project root. A crafted relative import can hand the
    // resolver a path carrying `../` segments; `Path::join` does not clamp, so
    // an unguarded probe would `stat` arbitrary absolute paths outside the root.
    #[test]
    fn file_exists_refuses_paths_escaping_the_root_even_when_target_exists() {
        let base = tempfile::tempdir().unwrap();
        // Layout: <base>/proj (the root) and <base>/outside/secret.js.
        let root = base.path().join("proj");
        let outside = base.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let secret = outside.join("secret.js");
        std::fs::write(&secret, "export const x = 42;\n").unwrap();

        // The escaping target really exists on disk, so a `false` result can
        // only come from the containment guard, not from a missing file.
        assert!(secret.exists());

        let context = SnapshotContext::from_nodes(
            &root.to_string_lossy(),
            vec![node("n1", "x", "a::x", "src/a.rs")],
            vec!["src/a.rs".into()],
        )
        .unwrap();

        assert!(
            !context.file_exists("../outside/secret.js"),
            "escaping relative path must be refused despite existing on disk"
        );
    }

    #[test]
    fn file_exists_still_resolves_files_inside_the_root() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        std::fs::write(root.path().join("src/present.js"), "export const y = 1;\n").unwrap();

        let context = SnapshotContext::from_nodes(
            &root.path().to_string_lossy(),
            vec![node("n1", "y", "a::y", "src/a.rs")],
            vec!["src/a.rs".into()],
        )
        .unwrap();

        // Present and absent in-root files both behave normally.
        assert!(context.file_exists("src/present.js"));
        assert!(!context.file_exists("src/absent.js"));
        // Indexed files still resolve regardless of the disk probe.
        assert!(context.file_exists("src/a.rs"));
    }

    // Guards the #935 behavior: an in-root symlink whose target lives outside
    // the root still resolves, because containment here is lexical only.
    #[cfg(unix)]
    #[test]
    fn file_exists_follows_in_root_symlink_pointing_outside() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("proj");
        let outside = base.path().join("vendor");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("lib.js"), "export const z = 3;\n").unwrap();
        // In-root symlink `proj/vendored` -> outside `vendor` directory.
        std::os::unix::fs::symlink(&outside, root.join("vendored")).unwrap();

        let context = SnapshotContext::from_nodes(
            &root.to_string_lossy(),
            vec![node("n1", "z", "a::z", "src/a.rs")],
            vec!["src/a.rs".into()],
        )
        .unwrap();

        assert!(
            context.file_exists("vendored/lib.js"),
            "in-root symlink to an outside target must still resolve (#935)"
        );
    }
}
