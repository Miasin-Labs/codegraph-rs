use std::sync::atomic::{AtomicBool, Ordering};

use tokio_util::sync::CancellationToken;

use super::parse::{
    BatchItem,
    BatchOutcome,
    FILE_IO_BATCH_SIZE,
    extract_from_source,
    extraction_error_result,
    extraction_error_result_with_severity,
    max_file_size,
    parse_batch,
};
use super::pipeline::ExtractionOrchestrator;
use super::progress::{FileStats, IndexResult};
use crate::error::{CodeGraphError, Result, log_warn};
use crate::extraction::grammars::{
    detect_language_with_overrides,
    init_grammars,
    is_file_level_only_language,
    is_language_supported,
};
use crate::types::{ExtractionError, ExtractionResult, Severity};
use crate::utils::{now_ms, validate_path_within_root};

impl<'a> ExtractionOrchestrator<'a> {
    /// Index specific files.
    pub async fn index_files(&self, file_paths: &[String]) -> Result<IndexResult> {
        let framework_names = self.ensure_detected_frameworks(None);
        self.index_batches(file_paths, &framework_names, None).await
    }

    /// Index an explicit file list as a complete build of the root: the
    /// list replaces the directory scan (frameworks are detected from it,
    /// nothing else under the root is read), and `signal` stops the run
    /// between batches. Files stored before the stop stay stored;
    /// `files_discovered` is the whole list, so an early stop reads as a
    /// partial index.
    pub async fn index_file_list(
        &self,
        file_paths: &[String],
        signal: Option<&AtomicBool>,
    ) -> Result<IndexResult> {
        init_grammars();
        self.reset_detected_frameworks();
        let framework_names = self.ensure_detected_frameworks(Some(file_paths));
        let mut result = self
            .index_batches(file_paths, &framework_names, signal)
            .await?;
        result.files_discovered = Some(file_paths.len());
        Ok(result)
    }

    async fn index_batches(
        &self,
        file_paths: &[String],
        framework_names: &[String],
        signal: Option<&AtomicBool>,
    ) -> Result<IndexResult> {
        let start_time = now_ms();
        let mut errors: Vec<ExtractionError> = Vec::new();
        let mut files_indexed = 0usize;
        let mut files_skipped = 0usize;
        let mut files_errored = 0usize;
        let mut total_nodes = 0usize;
        let mut total_edges = 0usize;

        let cancellation = CancellationToken::new();
        for batch in file_paths.chunks(FILE_IO_BATCH_SIZE) {
            if signal.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                break;
            }
            let items = parse_batch(
                &self.root_dir,
                batch,
                framework_names,
                &self.project_config,
                &cancellation,
            )
            .await?;
            for item in items {
                let file_path = item.file_path.clone();
                let result = self.persist_batch_item(item)?;

                if !result.errors.is_empty() {
                    errors.extend(result.errors.iter().cloned());
                }

                if !result.nodes.is_empty() {
                    files_indexed += 1;
                    total_nodes += result.nodes.len();
                    total_edges += result.edges.len();
                } else if result.errors.iter().any(|e| e.severity == Severity::Error) {
                    files_errored += 1;
                } else {
                    let tracked = self.queries.get_file_by_path(&file_path)?;
                    match tracked {
                        Some(t) if is_file_level_only_language(t.language) => files_indexed += 1,
                        _ => files_skipped += 1,
                    }
                }
            }
        }

        Ok(IndexResult {
            success: files_indexed > 0 || !errors.iter().any(|e| e.severity == Severity::Error),
            files_indexed,
            files_skipped,
            files_errored,
            files_discovered: None,
            files_skipped_unsupported: None,
            top_unsupported_extensions: None,
            nodes_created: total_nodes,
            edges_created: total_edges,
            errors,
            duration_ms: now_ms() - start_time,
        })
    }

    /// Index a single file.
    pub async fn index_file(&self, relative_path: &str) -> Result<ExtractionResult> {
        let framework_names = self.ensure_detected_frameworks(None);
        let cancellation = CancellationToken::new();
        let mut items = parse_batch(
            &self.root_dir,
            &[relative_path.to_string()],
            &framework_names,
            &self.project_config,
            &cancellation,
        )
        .await?;
        self.persist_batch_item(items.pop().expect("single-file parse result"))
    }

    /// Index a single file with pre-read content and stats.
    /// Used by the parallel batch reader to avoid redundant file I/O.
    pub async fn index_file_with_content(
        &self,
        relative_path: &str,
        content: &str,
        stats: &FileStats,
    ) -> Result<ExtractionResult> {
        // Prevent path traversal
        if validate_path_within_root(&self.root_dir, relative_path).is_none() {
            log_warn(
                "Path traversal blocked in indexFileWithContent",
                Some(&serde_json::json!({ "relativePath": relative_path })),
            );
            return Ok(extraction_error_result(
                "Path traversal blocked".to_string(),
                relative_path,
                "path_traversal",
            ));
        }

        // Honour MAX_FILE_SIZE (TS parity) — skip oversized inputs with a
        // `size_exceeded` warning. `content` is already in memory here, so the
        // guard bounds only extraction work, not I/O.
        let size_cap = max_file_size();
        if size_cap > 0 && content.len() as u64 > size_cap {
            return Ok(extraction_error_result_with_severity(
                format!("File exceeds max size ({} > {})", content.len(), size_cap),
                relative_path,
                "size_exceeded",
                Severity::Warning,
            ));
        }

        // Detect language
        let language = detect_language_with_overrides(
            relative_path,
            Some(content),
            self.project_config.extension_overrides(),
        );
        if !is_language_supported(language) {
            return Ok(ExtractionResult::default());
        }

        // Extract from source. Use cached framework names if index_all has run,
        // otherwise detect on the spot so single-file re-index paths still emit
        // route nodes / middleware / etc.
        let framework_names = self.ensure_detected_frameworks(None);
        let task_path = relative_path.to_string();
        let task_content = content.to_string();
        let result = tokio::task::spawn_blocking(move || {
            extract_from_source(
                &task_path,
                &task_content,
                Some(language),
                Some(&framework_names),
            )
        })
        .await
        .map_err(|error| {
            CodeGraphError::other(format!("Tokio single-file parse worker failed: {error}"))
        })?;

        // Store in database
        if !result.nodes.is_empty() || result.errors.is_empty() {
            self.store_extraction_result(relative_path, content, language, stats, &result)?;
        }

        Ok(result)
    }

    pub(super) fn persist_batch_item(&self, item: BatchItem) -> Result<ExtractionResult> {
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
