//! CodeGraph
//!
//! A local-first code intelligence system that builds a semantic
//! knowledge graph from any codebase.
//!
//! The `CodeGraph` facade wires every layer:
//! extraction → resolution → graph → context, plus lifecycle (init/open/close),
//! cross-process file locking, and the auto-sync file watcher.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;

use tokio::sync::{Mutex, MutexGuard};

// =============================================================================
// Re-exports for consumers (lib.rs surfaces these at the crate root via
// `pub use codegraph::*`). The types module and the core error types are
// re-exported by lib.rs directly.
// =============================================================================

// Storage building blocks for embedded/SDK consumers that drive the graph
// directly (open a DB, run prepared queries) rather than through the CodeGraph
// facade (issue #354). RoutingManifest/TopRouteFile/SqliteBackend appear in
// facade method signatures, so they're surfaced too.
pub use crate::db::{
    CrossFileLink,
    DatabaseConnection,
    QueryBuilder,
    RoutingManifest,
    SqliteBackend,
    TopRouteFile,
    get_database_path,
};
pub use crate::directory::{
    CODEGRAPH_DIR,
    codegraph_dir_name,
    find_nearest_codegraph_root,
    get_codegraph_dir,
    is_codegraph_data_dir,
    is_initialized,
};
use crate::directory::{create_directory, remove_directory, validate_directory};
use crate::error::{CodeGraphError, Result};
pub use crate::error::{DefaultLogger, set_logger};
use crate::extraction::markdown::links::{DocLinkScope, resolve_document_links};
pub use crate::extraction::{
    ChangedFiles,
    EXTRACTION_VERSION,
    IndexProgress,
    IndexResult,
    SyncResult,
    detect_language,
    get_supported_languages,
    is_grammar_loaded,
    is_language_supported,
};
use crate::extraction::{ExtractionOrchestrator, IndexPhase, extract_from_source};
pub use crate::resolution::ResolutionResult;
use crate::resolution::{ReferenceResolver, create_resolver};
use crate::types::{
    Edge,
    ExtractionError,
    ExtractionResult,
    FileRecord,
    GraphStats,
    Language,
    Node,
    NodeKind,
    Severity,
    UnresolvedReference,
};
pub use crate::utils::FileLock;

// =============================================================================
// Options
// =============================================================================

/// Options for initializing a new CodeGraph project.
#[derive(Clone, Copy, Default)]
pub struct InitOptions<'a> {
    /// Progress callback for indexing
    pub on_progress: Option<&'a dyn Fn(&IndexProgress)>,
}

/// Options for opening an existing CodeGraph project.
#[derive(Clone, Copy, Default)]
pub struct OpenOptions {
    /// Whether to run sync if files have changed
    pub sync: bool,
}

/// Options for indexing.
#[derive(Clone, Copy, Default)]
pub struct IndexOptions<'a> {
    /// Progress callback
    pub on_progress: Option<&'a dyn Fn(&IndexProgress)>,
    /// Abort flag for cancellation (`true` = aborted)
    pub signal: Option<&'a AtomicBool>,
    /// Enable verbose logging (worker lifecycle, memory, timeouts)
    pub verbose: bool,
    /// Before resolving, build the dependency API artifacts the project's
    /// `Cargo.lock` calls for and the machine lacks (public method names
    /// read from local crate sources, bounded in time;
    /// [`crate::resolution::rust_deps`]). The CLI's `init`/`index`/`sync`
    /// set it; time-boxed callers (the MCP catch-up sync) leave it off and
    /// resolve with whatever artifacts exist.
    pub dependency_scan: bool,
}

/// Completeness of the most recent full-index run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexState {
    Indexing,
    Complete,
    Partial,
    Failed,
}

impl IndexState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Indexing => "indexing",
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Failed => "failed",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "indexing" => Some(Self::Indexing),
            "complete" => Some(Self::Complete),
            "partial" => Some(Self::Partial),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Engine versions recorded by the last successful, non-empty full index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexBuildInfo {
    pub version: Option<String>,
    pub extraction_version: Option<u32>,
}

// =============================================================================
// Helpers
// =============================================================================

/// Resolve the project root against the current working directory,
/// collapsing `.`/`..` lexically.
fn resolve_root(project_root: &Path) -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    crate::utils::lexical_resolve(&cwd, &project_root.to_string_lossy())
}

/// The result `index_all`/`index_files` return when the cross-process file
/// lock cannot be acquired.
fn lock_failure_index_result() -> IndexResult {
    IndexResult {
        success: false,
        files_indexed: 0,
        files_skipped: 0,
        files_errored: 0,
        files_discovered: None,
        files_skipped_unsupported: None,
        top_unsupported_extensions: None,
        nodes_created: 0,
        edges_created: 0,
        errors: vec![ExtractionError {
            message: "Could not acquire file lock - another process may be indexing".to_string(),
            file_path: None,
            line: None,
            column: None,
            severity: Severity::Error,
            code: None,
        }],
        duration_ms: 0,
    }
}

/// The all-zero result `sync()` returns when the file lock cannot be
/// acquired. The watcher detects this shape to keep pending files (#449):
/// a real empty sync always has `files_checked > 0`.
fn lock_failure_sync_result() -> SyncResult {
    SyncResult {
        files_checked: 0,
        files_added: 0,
        files_modified: 0,
        files_removed: 0,
        nodes_updated: 0,
        duration_ms: 0,
        changed_file_paths: None,
        changed_node_names: None,
    }
}

/// Emit a `resolving`-phase progress event.
fn emit_resolving(on_progress: Option<&dyn Fn(&IndexProgress)>, current: usize, total: usize) {
    if let Some(cb) = on_progress {
        cb(&IndexProgress {
            phase: IndexPhase::Resolving,
            current,
            total,
            current_file: None,
        });
    }
}

/// Dedupe by (from node, reference name, kind, line, column), keeping the
/// FIRST occurrence's position but the LAST occurrence's value.
fn dedupe_unresolved_refs(
    by_file: Vec<UnresolvedReference>,
    by_name: Vec<UnresolvedReference>,
) -> Vec<UnresolvedReference> {
    let mut order: Vec<UnresolvedReference> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for r in by_file.into_iter().chain(by_name) {
        let key = format!(
            "{}\0{}\0{}\0{}\0{}",
            r.from_node_id,
            r.reference_name,
            r.reference_kind.as_str(),
            r.line,
            r.column
        );
        match index.get(&key) {
            Some(&i) => order[i] = r,
            None => {
                index.insert(key, order.len());
                order.push(r);
            }
        }
    }
    order
}

// =============================================================================
// CodeGraph
// =============================================================================

/// Main CodeGraph class.
///
/// Provides the primary interface for interacting with the code knowledge
/// graph. Like the underlying layers (Rc-backed SQLite handle, RefCell
/// caches), a `CodeGraph` instance is **single-threaded** (`!Send`/`!Sync`) —
/// confine each instance to one thread. The file watcher runs syncs on its
/// own worker thread by opening a fresh, short-lived instance per sync (the
/// cross-process `FileLock` serializes the writes).
pub struct CodeGraph {
    db: RefCell<DatabaseConnection>,
    queries: Rc<QueryBuilder>,
    project_root: PathBuf,
    resolver: ReferenceResolver,

    /// Mutex for preventing concurrent indexing operations (in-process).
    /// The instance is `!Sync`, so this mostly powers `is_indexing()`
    /// (observable from progress callbacks).
    index_mutex: Mutex<()>,

    /// File lock for preventing concurrent writes across processes
    /// (CLI, MCP, git hooks).
    file_lock: RefCell<FileLock>,
}

impl CodeGraph {
    fn build(
        db: DatabaseConnection,
        queries: Rc<QueryBuilder>,
        project_root: PathBuf,
    ) -> Result<CodeGraph> {
        let lock_path = get_codegraph_dir(&project_root).join("codegraph.lock");
        Self::build_with_lock(db, queries, project_root, lock_path)
    }

    fn build_with_lock(
        db: DatabaseConnection,
        queries: Rc<QueryBuilder>,
        project_root: PathBuf,
        lock_path: PathBuf,
    ) -> Result<CodeGraph> {
        let resolver = create_resolver(
            project_root.to_string_lossy().to_string(),
            QueryBuilder::new(db.get_db()?),
        );
        let file_lock = FileLock::new(lock_path);
        Ok(CodeGraph {
            db: RefCell::new(db),
            queries,
            project_root,
            resolver,
            index_mutex: Mutex::new(()),
            file_lock: RefCell::new(file_lock),
        })
    }

    // =========================================================================
    // Lifecycle Methods
    // =========================================================================

    /// Initialize a new CodeGraph project.
    ///
    /// Creates the .codegraph directory, database, configuration, and initial
    /// index. Native grammar setup is synchronous; indexing is Tokio-backed.
    pub async fn init(
        project_root: impl AsRef<Path>,
        options: &InitOptions<'_>,
    ) -> Result<CodeGraph> {
        let resolved_root = resolve_root(project_root.as_ref());

        // Check if already initialized
        if is_initialized(&resolved_root) {
            return Err(CodeGraphError::other(format!(
                "CodeGraph already initialized in {}",
                resolved_root.display()
            )));
        }

        // Create directory structure
        create_directory(&resolved_root)?;

        // Initialize database
        let db_path = get_database_path(&resolved_root);
        let db = DatabaseConnection::initialize(db_path)?;
        let queries = Rc::new(QueryBuilder::new(db.get_db()?));

        let instance = Self::build(db, queries, resolved_root)?;

        instance
            .index_all(&IndexOptions {
                on_progress: options.on_progress,
                ..Default::default()
            })
            .await?;

        Ok(instance)
    }

    /// Initialize synchronously (without indexing).
    pub fn init_sync(project_root: impl AsRef<Path>) -> Result<CodeGraph> {
        let resolved_root = resolve_root(project_root.as_ref());

        // Check if already initialized
        if is_initialized(&resolved_root) {
            return Err(CodeGraphError::other(format!(
                "CodeGraph already initialized in {}",
                resolved_root.display()
            )));
        }

        // Create directory structure
        create_directory(&resolved_root)?;

        // Initialize database
        let db_path = get_database_path(&resolved_root);
        let db = DatabaseConnection::initialize(db_path)?;
        let queries = Rc::new(QueryBuilder::new(db.get_db()?));

        Self::build(db, queries, resolved_root)
    }

    /// Open an existing CodeGraph project.
    pub async fn open_async(
        project_root: impl AsRef<Path>,
        options: &OpenOptions,
    ) -> Result<CodeGraph> {
        let resolved_root = resolve_root(project_root.as_ref());

        // Check if initialized
        if !is_initialized(&resolved_root) {
            return Err(CodeGraphError::other(format!(
                "CodeGraph not initialized in {}. Run init() first.",
                resolved_root.display()
            )));
        }

        // Validate directory structure
        let validation = validate_directory(&resolved_root);
        if !validation.valid {
            return Err(CodeGraphError::other(format!(
                "Invalid CodeGraph directory: {}",
                validation.errors.join(", ")
            )));
        }

        // Open database
        let db_path = get_database_path(&resolved_root);
        let db = DatabaseConnection::open(db_path)?;
        let queries = Rc::new(QueryBuilder::new(db.get_db()?));

        let instance = Self::build(db, queries, resolved_root)?;

        // Sync if requested
        if options.sync {
            instance.sync(&IndexOptions::default()).await?;
        }

        Ok(instance)
    }

    /// Open without running an index sync. Use [`Self::open_async`] when
    /// `OpenOptions::sync` is enabled so the caller's Tokio runtime owns the
    /// asynchronous parsing and resolution work.
    pub fn open(project_root: impl AsRef<Path>, options: &OpenOptions) -> Result<CodeGraph> {
        if options.sync {
            return Err(CodeGraphError::other(
                "OpenOptions::sync requires CodeGraph::open_async",
            ));
        }
        Self::open_sync(project_root)
    }

    /// Open synchronously (without sync).
    pub fn open_sync(project_root: impl AsRef<Path>) -> Result<CodeGraph> {
        let resolved_root = resolve_root(project_root.as_ref());

        // Check if initialized
        if !is_initialized(&resolved_root) {
            return Err(CodeGraphError::other(format!(
                "CodeGraph not initialized in {}. Run init() first.",
                resolved_root.display()
            )));
        }

        // Validate directory structure
        let validation = validate_directory(&resolved_root);
        if !validation.valid {
            return Err(CodeGraphError::other(format!(
                "Invalid CodeGraph directory: {}",
                validation.errors.join(", ")
            )));
        }

        // Open database
        let db_path = get_database_path(&resolved_root);
        let db = DatabaseConnection::open(db_path)?;
        let queries = Rc::new(QueryBuilder::new(db.get_db()?));

        Self::build(db, queries, resolved_root)
    }

    /// Create an empty *detached* index: a graph of the tree at
    /// `source_root` whose database and write lock live in `data_dir`
    /// instead of `<source_root>/.codegraph/`. For source trees that must
    /// never be written into — shared dependency sources such as
    /// `~/.cargo/registry/src` or a project's `node_modules` — the tree is
    /// only ever read, and node file paths stay relative to `source_root`.
    /// Fails when `data_dir` already holds an index.
    pub fn init_detached(
        source_root: impl AsRef<Path>,
        data_dir: impl AsRef<Path>,
    ) -> Result<CodeGraph> {
        let source_root = resolve_root(source_root.as_ref());
        let data_dir = resolve_root(data_dir.as_ref());
        let db_path = data_dir.join(crate::db::DATABASE_FILENAME);
        if db_path.exists() {
            return Err(CodeGraphError::other(format!(
                "A detached index already exists in {}",
                data_dir.display()
            )));
        }
        std::fs::create_dir_all(&data_dir)?;
        let db = DatabaseConnection::initialize(&db_path)?;
        let queries = Rc::new(QueryBuilder::new(db.get_db()?));
        Self::build_with_lock(db, queries, source_root, data_dir.join("codegraph.lock"))
    }

    /// Open a detached index made by [`Self::init_detached`] for writing.
    pub fn open_detached(
        source_root: impl AsRef<Path>,
        data_dir: impl AsRef<Path>,
    ) -> Result<CodeGraph> {
        let source_root = resolve_root(source_root.as_ref());
        let data_dir = resolve_root(data_dir.as_ref());
        let db = DatabaseConnection::open(data_dir.join(crate::db::DATABASE_FILENAME))?;
        let queries = Rc::new(QueryBuilder::new(db.get_db()?));
        Self::build_with_lock(db, queries, source_root, data_dir.join("codegraph.lock"))
    }

    /// Check if a directory has been initialized as a CodeGraph project.
    pub fn is_initialized(project_root: impl AsRef<Path>) -> bool {
        is_initialized(&resolve_root(project_root.as_ref()))
    }

    /// Close the CodeGraph instance and release resources.
    pub fn close(&self) {
        // Release file lock if held
        self.file_lock.borrow_mut().release();
        self.db.borrow_mut().close();
    }

    /// Get the project root directory.
    pub fn get_project_root(&self) -> &Path {
        &self.project_root
    }

    // =========================================================================
    // Indexing
    // =========================================================================

    /// Construct the extraction orchestrator over this instance's
    /// QueryBuilder. One is constructed per operation because
    /// `ExtractionOrchestrator<'a>` borrows the QueryBuilder (self-referential
    /// storage otherwise). Its only state — the lazily-detected framework-name
    /// cache — is therefore re-detected per operation.
    fn orchestrator(&self) -> ExtractionOrchestrator<'_> {
        ExtractionOrchestrator::new(self.project_root.clone(), self.queries.as_ref())
    }

    async fn lock_index_mutex(&self) -> MutexGuard<'_, ()> {
        self.index_mutex.lock().await
    }

    /// Index all files in the project.
    ///
    /// Uses a mutex to prevent concurrent indexing operations.
    pub async fn index_all(&self, options: &IndexOptions<'_>) -> Result<IndexResult> {
        let _guard = self.lock_index_mutex().await;
        if self.file_lock.borrow_mut().acquire().is_err() {
            return Ok(lock_failure_index_result());
        }
        // Persist this before the first graph read/write. If the process is
        // killed during extraction, resolution, or maintenance, status can
        // distinguish the truncated database from a completed index.
        let _ = self
            .queries
            .set_metadata("index_state", IndexState::Indexing.as_str());
        let mut result = self.index_all_locked(options).await;
        match result.as_mut() {
            Ok(index_result) => self.finalize_full_index_metadata(index_result),
            Err(_) => {
                let _ = self
                    .queries
                    .set_metadata("index_state", IndexState::Failed.as_str());
            }
        }
        self.file_lock.borrow_mut().release();
        result
    }

    fn finalize_full_index_metadata(&self, result: &mut IndexResult) {
        if !result.success {
            let _ = self
                .queries
                .set_metadata("index_state", IndexState::Failed.as_str());
            return;
        }

        // A targeted sync cannot make an older index current, so these are
        // deliberately written only by this full-index lifecycle.
        if result.files_indexed > 0 {
            let _ = self
                .queries
                .set_metadata("indexed_with_version", env!("CARGO_PKG_VERSION"));
            let _ = self.queries.set_metadata(
                "indexed_with_extraction_version",
                &EXTRACTION_VERSION.to_string(),
            );
        }

        let accounted = result.files_indexed + result.files_skipped + result.files_errored;
        if let Some(discovered) = result.files_discovered {
            let _ = self
                .queries
                .set_metadata("index_files_discovered", &discovered.to_string());
            let _ = self
                .queries
                .set_metadata("index_files_accounted", &accounted.to_string());

            if accounted < discovered {
                let missing = discovered - accounted;
                let _ = self
                    .queries
                    .set_metadata("index_state", IndexState::Partial.as_str());
                result.errors.push(ExtractionError {
                    message: format!(
                        "Index is missing {missing} of {discovered} discovered files (indexed {}, skipped {}, errored {}). The index is PARTIAL - re-run `codegraph index`.",
                        result.files_indexed, result.files_skipped, result.files_errored
                    ),
                    file_path: None,
                    line: None,
                    column: None,
                    severity: Severity::Warning,
                    code: Some("index_partial".to_string()),
                });
                return;
            }
        }

        let _ = self
            .queries
            .set_metadata("index_state", IndexState::Complete.as_str());
    }

    /// Build missing dependency API artifacts when the caller allows it
    /// ([`IndexOptions::dependency_scan`]); resolution reads them.
    fn prepare_dependency_api(&self, options: &IndexOptions<'_>) {
        if !options.dependency_scan {
            return;
        }
        let report = crate::resolution::rust_deps::prepare(&self.project_root);
        if options.verbose
            && let Some(report) = report
        {
            eprintln!(
                "dependency API: {} crates ({} cached, {} built, {} not on this machine, {} deferred)",
                report.crates, report.cached, report.built, report.missing, report.deferred
            );
        }
    }

    async fn index_all_locked(&self, options: &IndexOptions<'_>) -> Result<IndexResult> {
        let before = self.queries.get_node_and_edge_count()?;
        let orchestrator = self.orchestrator();
        let result = orchestrator
            .index_all(options.on_progress, options.signal)
            .await?;
        let reconcile_removed = if result.success {
            orchestrator.reconcile_removed_files()?.files_removed
        } else {
            0
        };
        let touched = result.success && (result.files_indexed > 0 || reconcile_removed > 0);
        self.finish_full_index(result, touched, before, options)
            .await
    }

    /// Index exactly `files` (paths relative to the project root) as a full
    /// build, in place of the directory scan [`Self::index_all`] runs: the
    /// caller decides what belongs in the graph — e.g. a dependency's
    /// library sources, without its tests or generated bindings. Extraction
    /// stops between batches once `options.signal` is set; what was stored
    /// is still resolved, and the index state reads `partial`.
    pub async fn index_file_list(
        &self,
        files: &[String],
        options: &IndexOptions<'_>,
    ) -> Result<IndexResult> {
        let _guard = self.lock_index_mutex().await;
        if self.file_lock.borrow_mut().acquire().is_err() {
            return Ok(lock_failure_index_result());
        }
        let _ = self
            .queries
            .set_metadata("index_state", IndexState::Indexing.as_str());
        let mut result = async {
            let before = self.queries.get_node_and_edge_count()?;
            let result = self
                .orchestrator()
                .index_file_list(files, options.signal)
                .await?;
            let touched = result.success && result.files_indexed > 0;
            self.finish_full_index(result, touched, before, options)
                .await
        }
        .await;
        match result.as_mut() {
            Ok(index_result) => self.finalize_full_index_metadata(index_result),
            Err(_) => {
                let _ = self
                    .queries
                    .set_metadata("index_state", IndexState::Failed.as_str());
            }
        }
        self.file_lock.borrow_mut().release();
        result
    }

    /// The whole-graph passes after a full extraction: framework
    /// re-detection, post-extract finalization, reference resolution,
    /// maintenance, and true node/edge totals.
    async fn finish_full_index(
        &self,
        mut result: IndexResult,
        touched: bool,
        before: crate::db::NodeEdgeCount,
        options: &IndexOptions<'_>,
    ) -> Result<IndexResult> {
        // Re-detect frameworks now that the index is populated. The resolver
        // is constructed with createResolver() before any files exist, so
        // framework resolvers whose detect() consults the indexed file list
        // (e.g. UIKit/SwiftUI scanning for imports, swift-objc-bridge looking
        // for both Swift and ObjC files) all return false on that initial pass
        // and silently drop themselves. Re-initializing here gives them a
        // chance to see the actual project before resolution runs.
        if touched {
            self.prepare_dependency_api(options);
            self.resolver.initialize();
            // Cross-file finalization (e.g. NestJS RouterModule prefixes). Runs
            // before resolution so updated names show up in subsequent reads.
            self.resolver.run_post_extract();
        }

        // Resolve references to create call/import/extends edges
        if touched {
            self.link_documents(DocLinkScope::All);
            // Get count without loading all refs into memory
            let unresolved_count = self.queries.get_unresolved_references_count()? as usize;

            emit_resolving(options.on_progress, 0, unresolved_count);

            let mut cb = |current: usize, total: usize| {
                emit_resolving(options.on_progress, current, total);
            };
            self.resolver
                .resolve_and_persist_batched(Some(&mut cb), None)
                .await?;
        }

        // Refresh planner stats + checkpoint the WAL after bulk writes.
        // Cheap and non-blocking; never load-bearing for correctness.
        if touched {
            self.db.borrow().run_maintenance();
        }

        // The orchestrator only sees extraction-phase counts; resolution and
        // synthesizer edges (often >50% of the graph on JVM repos) come later.
        // Recompute against the DB so the CLI summary reports the true totals.
        if touched {
            let after = self.queries.get_node_and_edge_count()?;
            result.nodes_created = after.nodes.saturating_sub(before.nodes) as usize;
            result.edges_created = after.edges.saturating_sub(before.edges) as usize;
        }

        Ok(result)
    }

    /// Index specific files.
    ///
    /// Uses a mutex to prevent concurrent indexing operations.
    pub async fn index_files(&self, file_paths: &[String]) -> Result<IndexResult> {
        let _guard = self.lock_index_mutex().await;
        if self.file_lock.borrow_mut().acquire().is_err() {
            return Ok(lock_failure_index_result());
        }
        let result = self.index_files_locked(file_paths).await;
        self.file_lock.borrow_mut().release();
        result
    }

    async fn index_files_locked(&self, file_paths: &[String]) -> Result<IndexResult> {
        let before = self.queries.get_node_and_edge_count()?;

        // Symbol names present BEFORE re-indexing. A symbol that the edit
        // removed or renamed only exists in this pre-state — collecting names
        // after the re-index alone would skip it, leaving stale references to
        // the old name unrepaired.
        let mut changed_node_names = Vec::new();
        for file_path in file_paths {
            for node in self.queries.get_nodes_by_file(file_path)? {
                if !changed_node_names.contains(&node.name) {
                    changed_node_names.push(node.name);
                }
            }
        }

        let orchestrator = self.orchestrator();
        let mut result = orchestrator.index_files(file_paths).await?;
        let touched = result.success && result.files_indexed > 0;

        if touched {
            orchestrator.reset_detected_frameworks();
            self.resolver.initialize();
            self.resolver.run_post_extract();

            // Union in the post-index names (newly added or renamed-to
            // symbols) so both sides of a rename get their references
            // re-resolved.
            for file_path in file_paths {
                for node in self.queries.get_nodes_by_file(file_path)? {
                    if !changed_node_names.contains(&node.name) {
                        changed_node_names.push(node.name);
                    }
                }
            }

            self.link_documents(DocLinkScope::for_changed(file_paths));
            let by_file = self
                .queries
                .get_unresolved_references_by_files(file_paths)?;
            let by_name = self
                .queries
                .get_unresolved_references_by_names(&changed_node_names)?;
            let unresolved_refs = dedupe_unresolved_refs(by_file, by_name);
            self.resolver
                .resolve_and_persist(&unresolved_refs, None)
                .await?;

            self.db.borrow().run_maintenance();

            let after = self.queries.get_node_and_edge_count()?;
            result.nodes_created = after.nodes.saturating_sub(before.nodes) as usize;
            result.edges_created = after.edges.saturating_sub(before.edges) as usize;
        }

        Ok(result)
    }

    /// Sync with current file state (incremental update).
    ///
    /// Uses a mutex to prevent concurrent indexing operations.
    pub async fn sync(&self, options: &IndexOptions<'_>) -> Result<SyncResult> {
        let _guard = self.lock_index_mutex().await;
        if self.file_lock.borrow_mut().acquire().is_err() {
            return Ok(lock_failure_sync_result());
        }
        let result = self.sync_locked(options).await;
        self.file_lock.borrow_mut().release();
        result
    }

    async fn sync_locked(&self, options: &IndexOptions<'_>) -> Result<SyncResult> {
        let orchestrator = self.orchestrator();
        let result = orchestrator.sync(options.on_progress).await?;

        let touched =
            result.files_added > 0 || result.files_modified > 0 || result.files_removed > 0;

        if touched {
            orchestrator.reset_detected_frameworks();
            self.prepare_dependency_api(options);
            self.resolver.initialize();
        }

        // Cross-file finalization (e.g. NestJS RouterModule prefixes). Run on
        // every sync that touched files so edits to `app.module.ts` propagate
        // to controllers in unchanged files. The pass is idempotent and cheap
        // (regex over *.module.ts only).
        if touched {
            self.resolver.run_post_extract();
            match &result.changed_file_paths {
                Some(paths) => self.link_documents(DocLinkScope::for_changed(paths)),
                None => self.link_documents(DocLinkScope::All),
            }
        }

        // Resolve references if files were updated
        if result.files_added > 0 || result.files_modified > 0 {
            if result.changed_file_paths.is_some() || result.changed_node_names.is_some() {
                let by_file = match &result.changed_file_paths {
                    Some(paths) => self.queries.get_unresolved_references_by_files(paths)?,
                    None => Vec::new(),
                };
                let by_name = match &result.changed_node_names {
                    Some(names) => self.queries.get_unresolved_references_by_names(names)?,
                    None => Vec::new(),
                };
                let unresolved_refs = dedupe_unresolved_refs(by_file, by_name);

                emit_resolving(options.on_progress, 0, unresolved_refs.len());

                let mut cb = |current: usize, total: usize| {
                    emit_resolving(options.on_progress, current, total);
                };
                self.resolver
                    .resolve_and_persist(&unresolved_refs, Some(&mut cb))
                    .await?;
            } else {
                // No git info — use batched resolution to avoid OOM
                let unresolved_count = self.queries.get_unresolved_references_count()? as usize;

                emit_resolving(options.on_progress, 0, unresolved_count);

                let mut cb = |current: usize, total: usize| {
                    emit_resolving(options.on_progress, current, total);
                };
                self.resolver
                    .resolve_and_persist_batched(Some(&mut cb), None)
                    .await?;
            }
        }

        // Refresh planner stats + checkpoint the WAL after bulk writes.
        if touched {
            self.db.borrow().run_maintenance();
        }

        Ok(result)
    }

    /// The project's Rust files as the index lists them (project-relative).
    pub fn rust_files(&self) -> Result<Vec<String>> {
        Ok(self
            .queries
            .get_all_files()?
            .into_iter()
            .filter(|file| file.language == Language::Rust && file.path.ends_with(".rs"))
            .map(|file| file.path)
            .collect())
    }

    /// Check if an indexing operation is currently in progress.
    pub fn is_indexing(&self) -> bool {
        self.index_mutex.try_lock().is_err()
    }

    // =========================================================================
    // File Watching
    // =========================================================================

    /// Files that changed since the last index (what the next `sync` reads).
    pub fn get_changed_files(&self) -> Result<ChangedFiles> {
        self.orchestrator().get_changed_files()
    }

    /// Most recent index timestamp (ms since epoch) across all tracked files,
    /// or `None` when nothing is indexed yet. Lets library consumers check
    /// index freshness without shelling out to `codegraph status --json`. (#329)
    pub fn get_last_indexed_at(&self) -> Result<Option<i64>> {
        self.queries.get_last_indexed_at()
    }

    /// Completeness marker left by the most recent full-index attempt.
    pub fn get_index_state(&self) -> Result<Option<IndexState>> {
        Ok(self
            .queries
            .get_metadata("index_state")?
            .as_deref()
            .and_then(IndexState::parse))
    }

    /// Engine and extraction versions stamped by the most recent non-empty
    /// successful full index.
    pub fn get_index_build_info(&self) -> Result<IndexBuildInfo> {
        let version = self.queries.get_metadata("indexed_with_version")?;
        let extraction_version = self
            .queries
            .get_metadata("indexed_with_extraction_version")?
            .and_then(|value| value.parse::<u32>().ok());
        Ok(IndexBuildInfo {
            version,
            extraction_version,
        })
    }

    /// Whether an existing graph predates the current extraction semantics.
    ///
    /// MCP tools ask this on every call, so a current stamp answers from the
    /// metadata alone; only an unstamped or older index pays for the scan of
    /// `files` that tells an empty index apart.
    pub fn is_index_stale(&self) -> Result<bool> {
        let current = self
            .get_index_build_info()?
            .extraction_version
            .is_some_and(|version| version >= EXTRACTION_VERSION);
        if current {
            return Ok(false);
        }
        Ok(self.get_last_indexed_at()?.is_some())
    }

    /// Extract nodes and edges from source code (without storing).
    pub fn extract_from_source(&self, file_path: &str, source: &str) -> ExtractionResult {
        let config = crate::project_config::load_project_config(&self.project_root);
        let language = crate::extraction::detect_language_with_overrides(
            file_path,
            Some(source),
            config.extension_overrides(),
        );
        extract_from_source(file_path, source, Some(language), None)
    }

    // =========================================================================
    // Reference Resolution
    // =========================================================================

    /// Resolve unresolved references and create edges.
    ///
    /// This method takes unresolved references from extraction and attempts
    /// to resolve them using multiple strategies:
    /// - Framework-specific patterns (React, Express, Laravel)
    /// - Import-based resolution
    /// - Name-based symbol matching
    pub async fn resolve_references(
        &self,
        on_progress: Option<&mut dyn FnMut(usize, usize)>,
    ) -> Result<ResolutionResult> {
        self.link_documents(DocLinkScope::All);
        // Get all unresolved references from the database
        let unresolved_refs = self.queries.get_unresolved_references()?;
        self.resolver
            .resolve_and_persist(&unresolved_refs, on_progress)
            .await
    }

    /// Resolve references in batches to keep memory bounded on large
    /// codebases. Processes chunks of unresolved refs, persisting results
    /// after each batch.
    pub async fn resolve_references_batched(
        &self,
        on_progress: Option<&mut dyn FnMut(usize, usize)>,
    ) -> Result<ResolutionResult> {
        self.link_documents(DocLinkScope::All);
        self.resolver
            .resolve_and_persist_batched(on_progress, None)
            .await
    }

    /// Link documents' references (RFC numbers, Markdown links, feature
    /// gates) before general resolution runs. Best effort: a failure is
    /// logged and leaves the references for the next pass.
    fn link_documents(&self, scope: DocLinkScope<'_>) {
        if let Err(error) = resolve_document_links(&self.queries, scope) {
            crate::error::log_warn(
                "Document link pass failed",
                Some(&serde_json::json!({ "error": error.to_string() })),
            );
        }
    }

    /// Get detected frameworks in the project.
    pub fn get_detected_frameworks(&self) -> Vec<String> {
        self.resolver.get_detected_frameworks()
    }

    /// Re-initialize the resolver (useful after adding new files).
    pub fn reinitialize_resolver(&self) {
        self.resolver.initialize();
    }

    // =========================================================================
    // Graph Statistics
    // =========================================================================

    /// Get statistics about the knowledge graph.
    pub fn get_stats(&self) -> Result<GraphStats> {
        let mut stats = self.queries.get_stats()?;
        stats.db_size_bytes = self.db.borrow().get_size()?;
        Ok(stats)
    }

    /// Active SQLite backend for this project's connection (`"native"`).
    /// Surfaced via `codegraph status` and the `codegraph_status` MCP tool
    /// alongside the effective journal mode.
    pub fn get_backend(&self) -> SqliteBackend {
        self.db.borrow().get_backend()
    }

    /// The journal mode actually in effect ('wal', 'delete', …). 'wal' means
    /// readers never block on a concurrent writer; anything else means they
    /// can, which is the precondition for the "database is locked" failures in
    /// issue #238. Surfaced via `codegraph status` and the `codegraph_status`
    /// MCP tool.
    pub fn get_journal_mode(&self) -> Result<String> {
        self.db.borrow().get_journal_mode()
    }

    // =========================================================================
    // Resolution benchmarking
    // =========================================================================

    // =========================================================================
    // Node Operations
    // =========================================================================

    /// Get a node by ID.
    pub fn get_node(&self, id: &str) -> Result<Option<Node>> {
        self.queries.get_node_by_id(id)
    }

    /// Get all nodes in a file.
    pub fn get_nodes_in_file(&self, file_path: &str) -> Result<Vec<Node>> {
        self.queries.get_nodes_by_file(file_path)
    }

    /// Get all nodes of a specific kind.
    pub fn get_nodes_by_kind(&self, kind: NodeKind) -> Result<Vec<Node>> {
        self.queries.get_nodes_by_kind(kind)
    }

    /// Get ALL nodes with an exact name (direct index lookup, not
    /// FTS-ranked/capped). Used to enumerate every overload of a
    /// heavily-overloaded name so the specific definition the caller wants is
    /// never dropped below a search cut.
    pub fn get_nodes_by_name(&self, name: &str) -> Result<Vec<Node>> {
        self.queries.get_nodes_by_name(name)
    }

    // =========================================================================
    // Edge Operations
    // =========================================================================

    /// Get outgoing edges from a node.
    pub fn get_outgoing_edges(&self, node_id: &str) -> Result<Vec<Edge>> {
        self.queries.get_outgoing_edges(node_id, None, None)
    }

    /// Get incoming edges to a node.
    pub fn get_incoming_edges(&self, node_id: &str) -> Result<Vec<Edge>> {
        self.queries.get_incoming_edges(node_id, None)
    }

    // =========================================================================
    // File Operations
    // =========================================================================

    /// Get a file record by path.
    pub fn get_file(&self, file_path: &str) -> Result<Option<FileRecord>> {
        self.queries.get_file_by_path(file_path)
    }

    /// Get all tracked files.
    pub fn get_files(&self) -> Result<Vec<FileRecord>> {
        self.queries.get_all_files()
    }

    /// Path and language of the tracked files at or under `prefix` (all of
    /// them for an empty prefix), in path order.
    pub fn get_file_languages_under(&self, prefix: &str) -> Result<Vec<(String, Language)>> {
        self.queries.get_file_languages_under(prefix)
    }

    /// Build a generated-file predicate over a bounded candidate path set.
    pub fn generated_file_predicate(
        &self,
        file_paths: &[String],
    ) -> Result<crate::extraction::GeneratedFilePredicate> {
        self.queries.generated_file_predicate(file_paths)
    }

    /// Count indexed files whose persisted source metadata marks them generated.
    pub fn get_generated_file_count(&self) -> Result<i64> {
        self.queries.count_generated_files()
    }

    // =========================================================================
    // Graph Query Methods
    // =========================================================================

    // =========================================================================
    // Context Building
    // =========================================================================

    // =========================================================================
    // Database Management
    // =========================================================================

    /// Optimize the database (vacuum and analyze).
    pub fn optimize(&self) -> Result<()> {
        self.db.borrow().optimize()
    }

    /// Clear all data from the graph.
    pub fn clear(&self) -> Result<()> {
        self.queries.clear()
    }

    /// Alias for close() for backwards compatibility.
    #[deprecated(note = "Use close() instead")]
    pub fn destroy(&self) {
        self.close();
    }

    /// Completely remove CodeGraph from the project.
    /// This closes the database and deletes the .codegraph directory.
    ///
    /// WARNING: This permanently deletes all CodeGraph data for the project.
    pub fn uninitialize(&self) -> Result<()> {
        self.close();
        remove_directory(&self.project_root)
    }
}

impl std::fmt::Debug for CodeGraph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeGraph")
            .field("project_root", &self.project_root)
            .finish_non_exhaustive()
    }
}

impl Drop for CodeGraph {
    fn drop(&mut self) {
        // Release the file lock for callers that never call close().
        // close() is idempotent.
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::EdgeKind;

    #[test]
    fn dedupe_preserves_location_distinct_references() {
        let make = |from: &str, name: &str, line: u32| UnresolvedReference {
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line,
            column: 0,
            file_path: None,
            language: None,
            candidates: None,
            metadata: None,
        };
        let by_file = vec![make("a", "x", 1), make("b", "y", 2)];
        let by_name = vec![make("a", "x", 9), make("c", "z", 3)];
        let merged = dedupe_unresolved_refs(by_file, by_name);
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0].from_node_id, "a");
        assert_eq!(merged[0].line, 1);
        assert_eq!(merged[1].from_node_id, "b");
        assert_eq!(merged[2].line, 9);
        assert_eq!(merged[3].from_node_id, "c");
    }

    #[test]
    fn lock_failure_shapes_match_ts() {
        let index = lock_failure_index_result();
        assert!(!index.success);
        assert_eq!(
            index.errors[0].message,
            "Could not acquire file lock - another process may be indexing"
        );
        assert_eq!(index.errors[0].severity, Severity::Error);

        let sync = lock_failure_sync_result();
        assert_eq!(sync.files_checked, 0);
        assert_eq!(sync.duration_ms, 0);
        assert!(sync.changed_file_paths.is_none());
    }
}
