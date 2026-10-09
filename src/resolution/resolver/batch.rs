use std::sync::Arc;

use super::ReferenceResolver;
use super::snapshot::{ResolverSnapshot, SnapshotContext};
use crate::error::Result;
use crate::resolution::types::{ResolutionResult, UnresolvedRef};
use crate::types::{Language, UnresolvedReference};

impl ReferenceResolver {
    fn materialize_refs_with_snapshot(
        &self,
        unresolved_refs: &[UnresolvedReference],
        snapshot: &SnapshotContext,
    ) -> Vec<UnresolvedRef> {
        unresolved_refs
            .iter()
            .map(|r| UnresolvedRef {
                from_node_id: r.from_node_id.clone(),
                reference_name: r.reference_name.clone(),
                reference_kind: r.reference_kind,
                line: r.line,
                column: r.column,
                file_path: match &r.file_path {
                    Some(path) if !path.is_empty() => path.clone(),
                    _ => snapshot
                        .get_node_by_id(&r.from_node_id)
                        .map(|node| node.file_path.clone())
                        .unwrap_or_default(),
                },
                language: match r.language {
                    Some(language) => language,
                    None => snapshot
                        .get_node_by_id(&r.from_node_id)
                        .map(|node| node.language)
                        .unwrap_or(Language::Unknown),
                },
                candidates: r.candidates.clone(),
                metadata: r.metadata.clone(),
            })
            .collect()
    }

    pub(super) async fn resolve_snapshot_batch(
        &self,
        unresolved_refs: &[UnresolvedReference],
        snapshot: &ResolverSnapshot,
        on_progress: Option<&mut dyn FnMut(usize, usize)>,
    ) -> Result<ResolutionResult> {
        let refs = self.materialize_refs_with_snapshot(unresolved_refs, snapshot.context());
        let frameworks = Arc::clone(&self.frameworks.borrow());
        super::parallel::resolve_all(refs, snapshot.shared_context(), frameworks, on_progress).await
    }

    /// Resolve over an immutable in-memory snapshot. This is the benchmarkable
    /// CPU path used by full-index batched resolution; persistence still happens
    /// serially on the SQLite connection.
    pub async fn resolve_all_parallel(
        &self,
        unresolved_refs: &[UnresolvedReference],
        on_progress: Option<&mut dyn FnMut(usize, usize)>,
    ) -> Result<ResolutionResult> {
        let snapshot = ResolverSnapshot::build(&self.context.project_root, &self.context.queries)?;
        self.resolve_snapshot_batch(unresolved_refs, &snapshot, on_progress)
            .await
    }
}
