//! CodeGraph
//!
//! A local-first code intelligence system that builds a semantic
//! knowledge graph from any codebase.
//!
//! The `CodeGraph` facade builds and syncs the index (extraction → resolution →
//! SQLite), with its lifecycle (init/open/close) and cross-process file
//! locking. Reads go through [`crate::sql`].

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;

use tokio::sync::{Mutex, MutexGuard};

// Re-exported at the crate root (`pub use codegraph::*` in lib.rs) for the
// CLI, the Python binding and the tests.
pub use crate::db::DatabaseConnection;
use crate::db::{QueryBuilder, get_database_path};
use crate::directory::{create_directory, get_codegraph_dir, validate_directory};
pub use crate::directory::{find_nearest_codegraph_root, is_initialized};
use crate::error::{CodeGraphError, Result};
use crate::extraction::markdown::links::{DocLinkScope, resolve_document_links};
pub use crate::extraction::{
    EXTRACTION_VERSION,
    IndexProgress,
    IndexResult,
    SyncResult,
    detect_language,
};
use crate::extraction::{ExtractionOrchestrator, IndexPhase};
use crate::resolution::{ReferenceResolver, create_resolver};
use crate::types::{
    Edge,
    ExtractionError,
    GraphStats,
    Language,
    Node,
    NodeKind,
    Severity,
    UnresolvedReference,
};
use crate::utils::FileLock;

// =============================================================================
// Options
// =============================================================================

/// Options for initializing a new CodeGraph project.
#[derive(Clone, Copy, Default)]
pub struct InitOptions<'a> {
    /// Progress callback for indexing
    pub on_progress: Option<&'a dyn Fn(&IndexProgress)>,
}

/// Options for indexing.
#[derive(Clone, Copy, Default)]
pub struct IndexOptions<'a> {
    /// Progress callback
    pub on_progress: Option<&'a dyn Fn(&IndexProgress)>,
    /// Abort flag for cancellation (`true` = aborted). A full index polls it per
    /// batch; a sync polls it during its read-only scan, before any write.
    pub signal: Option<&'a AtomicBool>,
    /// Enable verbose logging (worker lifecycle, memory, timeouts)
    pub verbose: bool,
    /// Before resolving, build the dependency API artifacts the project's
    /// `Cargo.lock` calls for and the machine lacks (public method names
    /// read from local crate sources, bounded in time;
    /// [`crate::resolution::rust_deps`]). The CLI's `init`/`index`/`sync`
    /// (and the sync before a `query`) set it; left off, resolution uses
    /// whatever artifacts exist.
    pub dependency_scan: bool,
    /// How long `index_all`/`sync` wait for another process's write to
    /// finish before giving up on the file lock (zero: give up at once).
    pub lock_wait: std::time::Duration,
}

/// What [`CodeGraph::rebuild_if_stale`] did.
#[derive(Debug)]
pub enum Rebuild {
    /// The index was current (perhaps rebuilt meanwhile by another process):
    /// nothing was cleared.
    Current,
    /// The index was cleared and rebuilt from scratch.
    Rebuilt(IndexResult),
    /// Another process held the file lock past `lock_wait`: nothing was
    /// touched.
    Locked,
}

/// Completeness of the most recent full-index run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexState {
    Indexing,
    Complete,
    Partial,
    Failed,
}

impl IndexState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Indexing => "indexing",
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Failed => "failed",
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

/// The result `index_all` returns when the cross-process file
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
/// acquired: a real empty sync always has `files_checked > 0`.
fn lock_failure_sync_result() -> SyncResult {
    SyncResult {
        aborted: false,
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
/// confine each instance to one thread; work on another thread opens its own
/// instance (the cross-process `FileLock` serializes the writes).
pub struct CodeGraph {
    db: RefCell<DatabaseConnection>,
    queries: Rc<QueryBuilder>,
    project_root: PathBuf,
    resolver: ReferenceResolver,

    /// Serializes this instance's index and sync calls: two futures on one
    /// thread can interleave at an `.await`.
    index_mutex: Mutex<()>,

    /// File lock for preventing concurrent writes across processes.
    file_lock: RefCell<FileLock>,
}

impl CodeGraph {
    fn build(
        db: DatabaseConnection,
        queries: Rc<QueryBuilder>,
        project_root: PathBuf,
    ) -> Result<CodeGraph> {
        let resolver = create_resolver(
            project_root.to_string_lossy().to_string(),
            QueryBuilder::new(db.get_db()?),
        );
        let file_lock = FileLock::new(get_codegraph_dir(&project_root).join("codegraph.lock"));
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

        // Check if already initialized (this directory's own index: a linked
        // worktree's seeded one does not count, `init` there makes a full private index)
        if crate::directory::has_local_index(&resolved_root) {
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

        // Check if already initialized (this directory's own index: a linked
        // worktree's seeded one does not count, `init` there makes a full private index)
        if crate::directory::has_local_index(&resolved_root) {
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

    /// Open an existing index for building and syncing.
    pub fn open(project_root: impl AsRef<Path>) -> Result<CodeGraph> {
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

    /// Close the CodeGraph instance and release resources.
    pub fn close(&self) {
        // Release file lock if held
        self.file_lock.borrow_mut().release();
        self.db.borrow_mut().close();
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
        if self
            .file_lock
            .borrow_mut()
            .acquire_within(options.lock_wait)
            .is_err()
        {
            return Ok(lock_failure_index_result());
        }
        let result = self.index_all_holding_lock(options).await;
        self.file_lock.borrow_mut().release();
        result
    }

    /// Rebuild an index an older extractor built, from scratch: the
    /// staleness is decided under the file lock, so a process that waited for
    /// another's rebuild finds the index current and clears nothing, and no
    /// `clear` ever runs beside another process's write.
    pub async fn rebuild_if_stale(&self, options: &IndexOptions<'_>) -> Result<Rebuild> {
        let _guard = self.lock_index_mutex().await;
        if self
            .file_lock
            .borrow_mut()
            .acquire_within(options.lock_wait)
            .is_err()
        {
            return Ok(Rebuild::Locked);
        }
        let outcome = match self.is_index_stale() {
            Ok(false) => Ok(Rebuild::Current),
            Ok(true) => match self.queries.clear() {
                Ok(()) => self
                    .index_all_holding_lock(options)
                    .await
                    .map(Rebuild::Rebuilt),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        self.file_lock.borrow_mut().release();
        outcome
    }

    /// The full index, with the file lock already held by the caller.
    async fn index_all_holding_lock(&self, options: &IndexOptions<'_>) -> Result<IndexResult> {
        crate::directory::refresh_gitignore(&self.project_root);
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

    /// Sync with current file state (incremental update).
    ///
    /// Uses a mutex to prevent concurrent indexing operations.
    pub async fn sync(&self, options: &IndexOptions<'_>) -> Result<SyncResult> {
        let _guard = self.lock_index_mutex().await;
        if self
            .file_lock
            .borrow_mut()
            .acquire_within(options.lock_wait)
            .is_err()
        {
            return Ok(lock_failure_sync_result());
        }
        let result = self.sync_locked(options).await;
        self.file_lock.borrow_mut().release();
        result
    }

    async fn sync_locked(&self, options: &IndexOptions<'_>) -> Result<SyncResult> {
        crate::directory::refresh_gitignore(&self.project_root);
        let orchestrator = self.orchestrator();
        let result = orchestrator
            .sync(options.on_progress, options.signal)
            .await?;
        if result.aborted {
            return Ok(result);
        }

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

    /// The project's files a SCIP indexer reads (Rust, TypeScript/JavaScript, Python, Go), as
    /// the index lists them.
    pub fn scip_files(&self) -> Result<Vec<String>> {
        Ok(self
            .queries
            .get_all_files()?
            .into_iter()
            .filter(|file| crate::scip::indexed_language(file.language))
            .map(|file| file.path)
            .collect())
    }

    /// The project's C and C++ files as the index lists them (project-relative).
    pub fn c_family_files(&self) -> Result<Vec<String>> {
        Ok(self
            .queries
            .get_all_files()?
            .into_iter()
            .filter(|file| matches!(file.language, Language::C | Language::Cpp))
            .map(|file| file.path)
            .collect())
    }

    // =========================================================================
    // Index State
    // =========================================================================

    /// Most recent index timestamp (ms since epoch) across all tracked files,
    /// or `None` when nothing is indexed yet.
    pub fn get_last_indexed_at(&self) -> Result<Option<i64>> {
        self.queries.get_last_indexed_at()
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
    /// A current stamp answers from the metadata alone; only an unstamped or
    /// older index pays for the scan of `files` that tells an empty index
    /// apart.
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

    // =========================================================================
    // Reference Resolution
    // =========================================================================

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

    // =========================================================================
    // Graph Statistics
    // =========================================================================

    /// Get statistics about the knowledge graph.
    pub fn get_stats(&self) -> Result<GraphStats> {
        let mut stats = self.queries.get_stats()?;
        stats.db_size_bytes = self.db.borrow().get_size()?;
        Ok(stats)
    }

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

    /// Get ALL nodes with an exact name (direct index lookup, uncapped).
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
    // Database Management
    // =========================================================================

    /// Rust call edges from rustc: each static call the MIR store holds for a file still as it
    /// was compiled replaces the name rules' edges of its line (`resolvedBy: "rustc"`). Under the
    /// file lock; a project without a MIR store changes nothing.
    pub fn apply_mir_calls(&self) -> Result<crate::db::CompilerCallsApplied> {
        let Some(store) = crate::mir::store::Store::open_read_only(&self.project_root) else {
            return Ok(Default::default());
        };
        let calls = store.current_static_calls()?;
        drop(store);
        self.apply_calls(&calls, crate::db::CallSource::Rustc)
    }

    /// Calls a SCIP indexer resolved (`rust-analyzer scip`, `scip-typescript`, …), for files
    /// still as indexed: each settles a call the index recorded by that name on that line
    /// (`resolvedBy: "scip"`), never one rustc settled. Under the file lock.
    pub fn apply_scip_calls(&self) -> Result<crate::db::CompilerCallsApplied> {
        let calls = crate::scip::store::current_calls(&self.project_root)?;
        self.apply_calls(&calls, crate::db::CallSource::Scip)
    }

    fn apply_calls(
        &self,
        calls: &[crate::db::CompilerCall],
        source: crate::db::CallSource,
    ) -> Result<crate::db::CompilerCallsApplied> {
        if calls.is_empty() {
            return Ok(Default::default());
        }
        if self.file_lock.borrow().is_held() {
            return self.queries.apply_compiler_calls(calls, source);
        }
        self.file_lock.borrow_mut().acquire()?;
        let result = self.queries.apply_compiler_calls(calls, source);
        self.file_lock.borrow_mut().release();
        result
    }

    /// Clear all data from the graph.
    /// Delete every row of the graph, under the file lock: never beside
    /// another process's write.
    pub fn clear(&self) -> Result<()> {
        if self.file_lock.borrow().is_held() {
            return self.queries.clear();
        }
        self.file_lock.borrow_mut().acquire()?;
        let result = self.queries.clear();
        self.file_lock.borrow_mut().release();
        result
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
