//! C and C++ graphs in source terms: the LLVM layer's stored graph while the file is unchanged,
//! else LLVM IR from clang with the file's compile command (`crate::llvm`, only when the caller
//! may compile); the syntax graph when the file has no compile command or does not compile.

use std::path::Path;

use super::tidy::tidy;
use super::{FlowError, FlowGraph, FlowOptions, Selector, gcc, syntax};
use crate::llvm::{self, LlvmError};

pub(super) fn flow(
    project_root: &Path,
    relative: &str,
    selector: &Selector,
    options: &FlowOptions,
) -> Result<FlowGraph, FlowError> {
    let target = match selector {
        Selector::Name(name) => llvm::Selector::Name(name.clone()),
        Selector::Line(line, _) => llvm::Selector::Line(*line),
    };
    match llvm::stored_cfg(project_root, relative, &target) {
        Ok(Some(raw)) => {
            let mut graph = tidy(raw, options.cleanup, options.level);
            graph.source = "LLVM IR -O0 (codegraph)".to_string();
            return Ok(graph);
        }
        Err(candidates) => return Err(FlowError::Ambiguous(candidates)),
        Ok(None) => {}
    }
    if crate::directory::borrowed_layer_root(project_root).is_some() {
        let why = format!(
            "{relative} changed in this worktree since the main checkout compiled it (a worktree \
             never compiles)"
        );
        return syntax::flow(project_root, relative, selector, &why);
    }
    if !options.refresh {
        let why = "no current graph of it in the LLVM layer (`codegraph llvm sync`), and this \
                   caller does not compile";
        return syntax::flow(project_root, relative, selector, why);
    }
    let mut reason = match llvm::llvm_cfg_by(&project_root.join(relative), &target, options.mir.deadline) {
        Ok(Some(raw)) => return Ok(tidy(raw, options.cleanup, options.level)),
        Ok(None) => "no compile_commands.json (CMake: -DCMAKE_EXPORT_COMPILE_COMMANDS=ON; Meson writes one; \
                     otherwise `intercept-build make`)"
            .to_string(),
        Err(LlvmError::NoFunction(why) | LlvmError::Compile(why) | LlvmError::Tool(why)) => {
            why.lines().next().unwrap_or_default().chars().take(240).collect()
        }
        Err(LlvmError::Ambiguous(candidates)) => return Err(FlowError::Ambiguous(candidates)),
    };
    if let Some(command) = llvm::compile_command(&project_root.join(relative)) {
        match gcc::cfg(
            &project_root.join(relative),
            &command,
            &target,
            options.mir.deadline,
        ) {
            Ok(Some(raw)) => return Ok(tidy(raw, options.cleanup, options.level)),
            Ok(None) => {}
            Err(why) => reason = format!("{reason}; gcc: {why}"),
        }
    }
    syntax::flow(project_root, relative, selector, &reason)
}
