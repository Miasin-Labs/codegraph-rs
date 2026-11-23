use super::ReferenceResolver;
use crate::error::Result;
use crate::resolution::types::ResolutionResult;
use crate::types::UnresolvedReference;

impl ReferenceResolver {
    pub async fn resolve_all(
        &self,
        unresolved_refs: &[UnresolvedReference],
        on_progress: Option<&mut dyn FnMut(usize, usize)>,
    ) -> Result<ResolutionResult> {
        self.resolve_all_parallel(unresolved_refs, on_progress)
            .await
    }
}
