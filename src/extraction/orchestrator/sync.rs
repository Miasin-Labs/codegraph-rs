use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use tokio_util::sync::CancellationToken;

use super::parse::{
    BatchItem,
    BatchOutcome,
    FILE_IO_BATCH_SIZE,
    extraction_error_result,
    parse_batch,
};
use super::pipeline::ExtractionOrchestrator;
use super::progress::{FileStats, IndexPhase, IndexProgress, SyncResult, emit, is_aborted};
use super::reconcile::{restore_unresolved_refs_for_removed_targets, restored_reference_names};
use super::scan::scan_directory_with_config;
use super::store::hash_content;
use crate::db::QueryBuilder;
use crate::error::{Result, log_debug};
use crate::extraction::grammars::detect_language_with_overrides;
use crate::project_config::ProjectConfig;
use crate::types::{ExtractionResult, FileRecord};
use crate::utils::now_ms;

// =============================================================================
// Filesystem-vs-index diff
// =============================================================================

struct FileDiffResult {
    files_checked: usize,
    added: Vec<String>,
    modified: Vec<String>,
    metadata_only: Vec<FileRecord>,
    removed: Vec<String>,
}

/// Compare the current filesystem against the DB's tracked file state.
/// This is the freshness source of truth: git status is not enough because
/// pull/checkout/merge can change files and leave a clean working tree.
/// `None` when `signal` is raised during the walk: the diff is read-only, so
/// nothing has been written and the caller returns with the index as it was.
fn diff_filesystem_against_index(
    root_dir: &Path,
    queries: &QueryBuilder,
    project_config: &ProjectConfig,
    signal: Option<&AtomicBool>,
) -> Result<Option<FileDiffResult>> {
    let current_files = scan_directory_with_config(root_dir, None, project_config);
    if is_aborted(signal) {
        return Ok(None);
    }
    let current_set: HashSet<&str> = current_files.iter().map(|s| s.as_str()).collect();
    let tracked_files = queries.get_all_files()?;
    let tracked_map: HashMap<&str, &FileRecord> =
        tracked_files.iter().map(|f| (f.path.as_str(), f)).collect();

    let mut added: Vec<String> = Vec::new();
    let mut modified: Vec<String> = Vec::new();
    let mut metadata_only: Vec<FileRecord> = Vec::new();
    let mut removed: Vec<String> = Vec::new();

    for tracked in &tracked_files {
        if !current_set.contains(tracked.path.as_str()) || !root_dir.join(&tracked.path).exists() {
            removed.push(tracked.path.clone());
        }
    }

    for file_path in &current_files {
        if is_aborted(signal) {
            return Ok(None);
        }
        let full_path = root_dir.join(file_path);
        let tracked = tracked_map.get(file_path.as_str()).copied();
        let mut current_stats: Option<FileStats> = None;

        if let Some(tracked) = tracked {
            match fs::metadata(&full_path) {
                Ok(stat) => {
                    let stats = FileStats::from_metadata(&stat);
                    if stats.size == tracked.size && stats.modified_at_ms == tracked.modified_at {
                        continue;
                    }
                    current_stats = Some(stats);
                }
                Err(error) => {
                    log_debug(
                        "Skipping unstattable file while detecting changes",
                        Some(&serde_json::json!({
                            "filePath": file_path,
                            "error": error.to_string(),
                        })),
                    );
                    continue;
                }
            }
        }

        let content = match fs::read(&full_path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) => {
                log_debug(
                    "Skipping unreadable file while detecting changes",
                    Some(&serde_json::json!({
                        "filePath": file_path,
                        "error": error.to_string(),
                    })),
                );
                continue;
            }
        };

        let content_hash = hash_content(&content);
        match tracked {
            None => added.push(file_path.clone()),
            Some(t) if t.content_hash != content_hash => modified.push(file_path.clone()),
            Some(t) => {
                if let Some(stats) = current_stats {
                    metadata_only.push(FileRecord {
                        path: t.path.clone(),
                        content_hash: t.content_hash.clone(),
                        language: t.language,
                        size: stats.size,
                        modified_at: stats.modified_at_ms,
                        indexed_at: now_ms(),
                        node_count: t.node_count,
                        errors: t.errors.clone(),
                    });
                }
            }
        }
    }

    Ok(Some(FileDiffResult {
        files_checked: current_files.len(),
        added,
        modified,
        metadata_only,
        removed,
    }))
}

impl<'a> ExtractionOrchestrator<'a> {
    /// Sync the index with the current file state.
    ///
    /// Change detection is filesystem-based, never git: a (size, mtime) stat
    /// pre-filter skips unchanged files, then a content-hash compare confirms real
    /// changes. This works in non-git projects and catches committed changes from
    /// `git pull`/`checkout`/`merge`/`rebase` that `git status` cannot see.
    ///
    /// `signal` is polled during the read-only scan only: parse and store are
    /// not interruptible, since a stop between files would leave references
    /// unresolved.
    pub async fn sync(
        &self,
        on_progress: Option<&dyn Fn(&IndexProgress)>,
        signal: Option<&AtomicBool>,
    ) -> Result<SyncResult> {
        let start_time = now_ms();
        let mut nodes_updated = 0usize;
        let mut changed_file_paths: Vec<String> = Vec::new();
        // Deduplicated, in first-insertion order.
        let mut changed_node_names: Vec<String> = Vec::new();
        let mut changed_seen: HashSet<String> = HashSet::new();

        emit(
            on_progress,
            IndexProgress {
                phase: IndexPhase::Scanning,
                current: 0,
                total: 0,
                current_file: None,
            },
        );

        let Some(diff) = diff_filesystem_against_index(
            &self.root_dir,
            self.queries,
            &self.project_config,
            signal,
        )?
        else {
            return Ok(SyncResult {
                aborted: true,
                files_checked: 0,
                files_added: 0,
                files_modified: 0,
                files_removed: 0,
                nodes_updated: 0,
                duration_ms: now_ms() - start_time,
                changed_file_paths: None,
                changed_node_names: None,
            });
        };
        let files_checked = diff.files_checked;
        let files_added = diff.added.len();
        let files_modified = diff.modified.len();
        let files_removed = diff.removed.len();
        let files_to_index: Vec<String> = diff
            .added
            .iter()
            .chain(diff.modified.iter())
            .cloned()
            .collect();
        changed_file_paths.extend(files_to_index.iter().cloned());

        for file_record in &diff.metadata_only {
            self.queries.upsert_file(file_record)?;
        }

        for file_path in &diff.removed {
            let removed_nodes = self.queries.get_nodes_by_file(file_path)?;
            for node in &removed_nodes {
                if changed_seen.insert(node.name.clone()) {
                    changed_node_names.push(node.name.clone());
                }
            }
            for name in restored_reference_names(self.queries, file_path, &removed_nodes)? {
                if changed_seen.insert(name.clone()) {
                    changed_node_names.push(name);
                }
            }
            restore_unresolved_refs_for_removed_targets(self.queries, file_path, &removed_nodes)?;
            self.queries.delete_file(file_path)?;
        }

        // Capture the old state before any changed file is replaced. A rename
        // needs both the removed and added symbol names for targeted repair.
        let total = files_to_index.len();
        let mut before_files = HashMap::with_capacity(total);
        for file_path in &files_to_index {
            before_files.insert(file_path.clone(), self.queries.get_file_by_path(file_path)?);
            let existing_nodes = self.queries.get_nodes_by_file(file_path)?;
            // Inbound references restored when this file is replaced must be
            // retried under the names they are restored as.
            for name in restored_reference_names(self.queries, file_path, &existing_nodes)? {
                if changed_seen.insert(name.clone()) {
                    changed_node_names.push(name);
                }
            }
            for node in existing_nodes {
                if changed_seen.insert(node.name.clone()) {
                    changed_node_names.push(node.name);
                }
            }
        }

        // Parse changed files through the same bounded Tokio blocking pool used
        // by a full index; persistence remains ordered on the SQLite owner.
        let framework_names = self.ensure_detected_frameworks(None);
        let cancellation = CancellationToken::new();
        let mut processed = 0usize;
        for batch in files_to_index.chunks(FILE_IO_BATCH_SIZE) {
            let items = parse_batch(
                &self.root_dir,
                batch,
                &framework_names,
                &self.project_config,
                &cancellation,
            )
            .await?;
            for item in items {
                processed += 1;
                let file_path = item.file_path.clone();
                emit(
                    on_progress,
                    IndexProgress {
                        phase: IndexPhase::Parsing,
                        current: processed,
                        total,
                        current_file: Some(file_path.clone()),
                    },
                );

                let result = self.persist_batch_item(item)?;
                nodes_updated += result.nodes.len();
                for node in &result.nodes {
                    if changed_seen.insert(node.name.clone()) {
                        changed_node_names.push(node.name.clone());
                    }
                }

                // If a previously-indexed file is now unreadable or otherwise
                // unindexable, remove its old graph state. Missing beats stale.
                let before_file = before_files.remove(&file_path).flatten();
                let after_file = self.queries.get_file_by_path(&file_path)?;
                if let (Some(before), Some(after)) = (&before_file, &after_file)
                    && after.content_hash == before.content_hash
                {
                    self.queries.delete_file(&file_path)?;
                }
            }
        }

        Ok(SyncResult {
            aborted: false,
            files_checked,
            files_added,
            files_modified,
            files_removed,
            nodes_updated,
            duration_ms: now_ms() - start_time,
            changed_file_paths: if changed_file_paths.is_empty() {
                None
            } else {
                Some(changed_file_paths)
            },
            changed_node_names: if changed_node_names.is_empty() {
                None
            } else {
                Some(changed_node_names)
            },
        })
    }

    fn persist_batch_item(&self, item: BatchItem) -> Result<ExtractionResult> {
        match item.outcome {
            BatchOutcome::ReadError(failure) => {
                let code = failure.code();
                let message = failure.extraction_message();
                Ok(extraction_error_result(message, &item.file_path, code))
            }
            BatchOutcome::Parsed {
                content,
                stats,
                result,
            } => {
                let language = detect_language_with_overrides(
                    &item.file_path,
                    Some(&content),
                    self.project_config.extension_overrides(),
                );
                if !result.nodes.is_empty() || result.errors.is_empty() {
                    self.store_extraction_result(
                        &item.file_path,
                        &content,
                        language,
                        &stats,
                        &result,
                    )?;
                }
                Ok(result)
            }
        }
    }
}
