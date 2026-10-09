use super::{ReferenceResolver, engine};
use crate::error::Result;
use crate::resolution::types::{ResolutionResult, ResolvedRef, UnresolvedRef};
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

    pub fn resolve_one(&self, r: &UnresolvedRef) -> Option<ResolvedRef> {
        let frameworks = self.frameworks.borrow();
        engine::resolve_one(r, &self.context, frameworks.as_slice(), self)
    }
}
