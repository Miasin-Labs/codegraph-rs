//! Swift graphs in source terms: LLVM IR from `swiftc -emit-irgen` with the file's module
//! (`crate::llvm::swift`), compiled per call; else the syntax graph (`flow/syntax/swift.rs`) with
//! the reason in its `source`: a file that does not compile here (an app's `import SwiftUI` on
//! Linux), a caller that does not compile (the Python binding, a seeded worktree), a closure the
//! IR does not name.

use std::path::Path;

use super::tidy::tidy;
use super::{FlowError, FlowGraph, FlowOptions, Selector, syntax};
use crate::llvm::{self, LlvmError};

pub(super) fn flow(
    project_root: &Path,
    relative: &str,
    selector: &Selector,
    options: &FlowOptions,
) -> Result<FlowGraph, FlowError> {
    if crate::directory::borrowed_layer_root(project_root).is_some() {
        let why = "a Swift graph needs a compile, and a worktree never compiles";
        return syntax::flow(project_root, relative, selector, why);
    }
    if !options.refresh {
        let why = "a Swift graph needs a compile, and this caller does not compile";
        return syntax::flow(project_root, relative, selector, why);
    }
    let target = match selector {
        Selector::Name(name) => llvm::Selector::Name(name.clone()),
        Selector::Line(line, _) => llvm::Selector::Line(*line),
    };
    let reason = match llvm::swift_cfg(
        project_root,
        &project_root.join(relative),
        &target,
        options.mir.deadline,
    ) {
        Ok(raw) => {
            let mut graph = tidy(raw, options.cleanup, options.level);
            graph.source = "LLVM IR -Onone (swiftc -emit-irgen)".to_string();
            return Ok(graph);
        }
        Err(LlvmError::Ambiguous(candidates)) => return Err(FlowError::Ambiguous(candidates)),
        Err(error @ (LlvmError::NoFunction(_) | LlvmError::Compile(_) | LlvmError::Tool(_))) => {
            short_reason(&error.to_string(), project_root)
        }
    };
    syntax::flow(project_root, relative, selector, &reason)
}

/// The compiler's first line, its paths made project-relative, cut to 240 characters.
fn short_reason(why: &str, project_root: &Path) -> String {
    let root = format!("{}/", project_root.display());
    why.lines()
        .next()
        .unwrap_or_default()
        .replace(&root, "")
        .chars()
        .take(240)
        .collect()
}
