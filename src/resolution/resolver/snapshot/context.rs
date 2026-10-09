use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{ImportCacheKey, SnapshotContext};
use crate::error::log_debug;
use crate::resolution::import_resolver::{extract_import_mappings, extract_re_exports};
use crate::resolution::name_matcher::{LocalUse, RustUse, rust_fn_local_uses, rust_use_leaves};
use crate::resolution::resolver::context::is_js_family_path;
use crate::resolution::types::{
    AliasMap,
    GoModule,
    ImportMapping,
    ReExport,
    ResolutionContext,
    WorkspacePackages,
};
use crate::types::{Language, Node, NodeKind};

impl ResolutionContext for SnapshotContext {
    fn get_nodes_in_file(&self, file_path: &str) -> Vec<Node> {
        self.lookup_nodes(&self.nodes_by_file, file_path, |node, key| {
            node.file_path == key
        })
    }

    fn get_node_by_id(&self, id: &str) -> Option<Node> {
        SnapshotContext::get_node_by_id(self, id).cloned()
    }

    fn get_nodes_by_name(&self, name: &str) -> Vec<Node> {
        self.lookup_nodes(&self.nodes_by_name, name, |node, key| node.name == key)
    }

    fn get_nodes_by_name_and_kind(&self, name: &str, kind: NodeKind) -> Vec<Node> {
        self.lookup_nodes(&self.nodes_by_name, name, |node, key| {
            node.kind == kind && node.name == key
        })
    }

    fn get_nodes_in_file_named(&self, file_path: &str, name: &str) -> Vec<Node> {
        self.lookup_nodes(&self.nodes_by_name, name, |node, key| {
            node.name == key && node.file_path == file_path
        })
    }

    fn scopes_enclosing_line(&self, file_path: &str, line: u32) -> Vec<Node> {
        self.scopes
            .enclosing(file_path, line)
            .into_iter()
            .filter_map(|index| self.nodes.get(index as usize).cloned())
            .collect()
    }

    fn get_nodes_by_qualified_name(&self, qualified_name: &str) -> Vec<Node> {
        self.lookup_nodes(
            &self.nodes_by_qualified_name,
            qualified_name,
            |node, key| node.qualified_name == key,
        )
    }

    fn get_nodes_by_kind(&self, kind: NodeKind) -> Vec<Node> {
        self.nodes_by_kind
            .get(&kind)
            .into_iter()
            .flat_map(super::IndexBucket::as_slice)
            .filter_map(|index| self.nodes.get(*index as usize))
            .cloned()
            .collect()
    }

    fn file_exists(&self, file_path: &str) -> bool {
        let normalized = file_path.replace('\\', "/");
        if self.known_file(file_path) || self.known_file(&normalized) {
            return true;
        }
        // Bound the filesystem fallback to the project root. Relative-import
        // resolution can hand us paths carrying `../` segments, and `Path::join`
        // does not clamp, so an unguarded probe would `stat` arbitrary absolute
        // paths outside the root. A path outside the root can never be an
        // indexed project file, so refusing it here is the correct answer, not
        // a new restriction. Lexical-only containment mirrors the indexing
        // tier's `allowSymlinkEscape` behavior: in-root symlinks still resolve.
        if !crate::utils::is_path_within_root(file_path, Path::new(&self.project_root)) {
            return false;
        }
        Path::new(&self.project_root).join(file_path).exists()
    }

    fn read_file(&self, file_path: &str) -> Option<String> {
        self.read_file_arc(file_path).map(|arc| arc.to_string())
    }

    fn read_file_arc(&self, file_path: &str) -> Option<Arc<str>> {
        {
            let cache = self
                .file_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = cache.get(file_path) {
                // Refcount bump only — no file-body copy. Hot receiver-type
                // inference reads the same files once per reference, so cloning
                // the whole String here was the resolving-phase blowup.
                return cached.clone();
            }
        }
        let full_path = Path::new(&self.project_root).join(file_path);
        let content: Option<Arc<str>> = match fs::read(&full_path) {
            Ok(bytes) => Some(Arc::from(String::from_utf8_lossy(&bytes).as_ref())),
            Err(error) => {
                log_debug(
                    "Failed to read file for snapshot resolution",
                    Some(&serde_json::json!({
                        "filePath": file_path,
                        "error": error.to_string()
                    })),
                );
                None
            }
        };
        self.file_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(file_path.to_string(), content.clone());
        content
    }

    fn get_project_root(&self) -> &str {
        &self.project_root
    }

    fn get_all_files(&self) -> Vec<String> {
        self.all_files.clone()
    }

    fn get_nodes_by_lower_name(&self, lower_name: &str) -> Vec<Node> {
        self.lookup_nodes(&self.nodes_by_lower_name, lower_name, |node, key| {
            node.name.to_lowercase() == key
        })
    }

    fn get_import_mappings(&self, file_path: &str, language: Language) -> Vec<ImportMapping> {
        let key: ImportCacheKey = (file_path.to_string(), language);
        {
            let cache = self
                .import_mapping_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = cache.get(&key) {
                return cached.clone();
            }
        }
        let mappings = match self.read_file(file_path) {
            Some(content) if !content.is_empty() => {
                extract_import_mappings(file_path, &content, language)
            }
            _ => Vec::new(),
        };
        self.import_mapping_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, mappings.clone());
        mappings
    }

    fn get_project_aliases(&self) -> Option<&AliasMap> {
        self.project_aliases.as_ref()
    }

    fn models(&self) -> Option<&crate::analyze::rules::models::ModelDb> {
        self.models.as_deref()
    }

    fn get_go_module(&self) -> Option<&GoModule> {
        self.go_module.as_ref()
    }

    fn get_workspace_packages(&self) -> Option<&WorkspacePackages> {
        self.workspace_packages.as_ref()
    }

    fn get_re_exports(&self, file_path: &str, language: Language) -> Vec<ReExport> {
        let parse_language = if is_js_family_path(file_path) {
            Language::Typescript
        } else {
            language
        };
        let key: ImportCacheKey = (file_path.to_string(), parse_language);
        {
            let cache = self
                .re_export_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = cache.get(&key) {
                return cached.clone();
            }
        }
        let re_exports = match self.read_file(file_path) {
            Some(content) if !content.is_empty() => extract_re_exports(&content, parse_language),
            _ => Vec::new(),
        };
        self.re_export_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, re_exports.clone());
        re_exports
    }

    fn get_rust_use_leaves(&self, file_path: &str) -> Arc<[RustUse]> {
        {
            let cache = self
                .rust_use_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = cache.get(file_path) {
                return Arc::clone(cached);
            }
        }
        let leaves: Arc<[RustUse]> = rust_use_leaves(self.lookup_node_refs(
            &self.nodes_by_file,
            file_path,
            |node, key| node.file_path == key,
        ))
        .into();
        self.rust_use_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(file_path.to_string(), Arc::clone(&leaves));
        leaves
    }

    fn get_file_derived(
        &self,
        file_path: &str,
        kind: &'static str,
        derive: &mut dyn FnMut() -> Arc<dyn std::any::Any + Send + Sync>,
    ) -> Arc<dyn std::any::Any + Send + Sync> {
        let key = (file_path.to_string(), kind);
        if let Some(cached) = self
            .file_derived_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
        {
            return Arc::clone(cached);
        }
        // Derived without the lock held: deriving reads other caches.
        let derived = derive();
        self.file_derived_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, Arc::clone(&derived));
        derived
    }

    fn get_rust_fn_local_uses(&self, file_path: &str) -> Arc<[LocalUse]> {
        {
            let cache = self
                .rust_fn_use_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = cache.get(file_path) {
                return Arc::clone(cached);
            }
        }
        let leaves: Arc<[LocalUse]> = self
            .read_file_arc(file_path)
            .map(|source| rust_fn_local_uses(&source).into())
            .unwrap_or_else(|| Arc::from(Vec::new()));
        self.rust_fn_use_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(file_path.to_string(), Arc::clone(&leaves));
        leaves
    }

    fn list_directories(&self, relative_path: &str) -> Vec<String> {
        let target: PathBuf = if relative_path == "." || relative_path.is_empty() {
            PathBuf::from(&self.project_root)
        } else {
            Path::new(&self.project_root).join(relative_path)
        };
        match fs::read_dir(&target) {
            Ok(entries) => entries
                .filter_map(|entry| entry.ok())
                .filter(|entry| {
                    entry
                        .file_type()
                        .map(|file_type| file_type.is_dir())
                        .unwrap_or(false)
                })
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect(),
            Err(error) => {
                log_debug(
                    "Failed to list directory for snapshot resolution",
                    Some(&serde_json::json!({
                        "relativePath": relative_path,
                        "error": error.to_string()
                    })),
                );
                Vec::new()
            }
        }
    }

    fn get_cpp_include_dirs(&self) -> Vec<String> {
        self.cpp_include_dirs.clone()
    }

    fn is_rust_dependency_method(&self, name: &str) -> bool {
        self.rust_dependency_api
            .as_ref()
            .is_some_and(|api| api.has_method(name))
    }
}
