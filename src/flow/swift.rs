//! Swift graphs in source terms: LLVM IR from `swiftc -emit-irgen` with the file's module
//! (`crate::llvm::swift`), compiled per call. Nothing stores Swift graphs, so a caller that does
//! not compile (the Python binding, a seeded worktree) gets no graph, and there is no syntax graph
//! of Swift to fall back on.

use std::path::Path;

use super::tidy::tidy;
use super::{FlowError, FlowGraph, FlowOptions, Selector};
use crate::llvm::{self, LlvmError};

pub(super) fn flow(
    project_root: &Path,
    relative: &str,
    selector: &Selector,
    options: &FlowOptions,
) -> Result<FlowGraph, FlowError> {
    if crate::directory::borrowed_layer_root(project_root).is_some() {
        return Err(FlowError::NoBackend(
            "a Swift graph needs a compile, and a worktree never compiles".to_string(),
        ));
    }
    if !options.refresh {
        return Err(FlowError::NoBackend(
            "a Swift graph needs a compile, and this caller does not compile".to_string(),
        ));
    }
    let target = match selector {
        Selector::Name(name) => llvm::Selector::Name(name.clone()),
        Selector::Line(line, _) => llvm::Selector::Line(*line),
    };
    match llvm::swift_cfg(
        project_root,
        &project_root.join(relative),
        &target,
        options.mir.deadline,
    ) {
        Ok(raw) => {
            let mut graph = tidy(raw, options.cleanup, options.level);
            graph.source = "LLVM IR -Onone (swiftc -emit-irgen)".to_string();
            Ok(graph)
        }
        Err(LlvmError::Ambiguous(candidates)) => Err(FlowError::Ambiguous(candidates)),
        Err(LlvmError::NoFunction(why)) => Err(FlowError::NotFound(why)),
        Err(error @ (LlvmError::Compile(_) | LlvmError::Tool(_))) => {
            Err(FlowError::NoBackend(format!("no Swift graph: {error}")))
        }
    }
}
