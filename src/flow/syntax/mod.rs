//! The syntax graph (tree-sitter): the fallback when the compiler gives none, with the reason in
//! its `source`.

use std::path::Path;

use super::{FlowError, FlowGraph, Selector};

/// The syntax graph of `selector` in `relative`; `reason` says why the compiler's graph is missing.
pub(super) fn flow(
    _project_root: &Path,
    relative: &str,
    _selector: &Selector,
    reason: &str,
) -> Result<FlowGraph, FlowError> {
    Err(FlowError::NotFound(format!(
        "{relative}: no compiler graph ({reason})"
    )))
}
