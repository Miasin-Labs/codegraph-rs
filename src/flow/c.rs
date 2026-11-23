//! C and C++ graphs: LLVM IR from clang with the file's compile command (`crate::llvm`), in
//! source terms; the syntax graph when the file has no compile command or does not compile.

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
    let target = match selector {
        Selector::Name(name) => llvm::Selector::Name(name.clone()),
        Selector::Line(line, _) => llvm::Selector::Line(*line),
    };
    let reason = match llvm::llvm_cfg_by(&project_root.join(relative), &target, options.mir.deadline) {
        Ok(Some(raw)) => return Ok(tidy(raw, options.cleanup, options.level)),
        Ok(None) => "no compile_commands.json (CMake: -DCMAKE_EXPORT_COMPILE_COMMANDS=ON; Meson writes one; \
                     otherwise `intercept-build make`)"
            .to_string(),
        Err(LlvmError::NoFunction(why) | LlvmError::Compile(why) | LlvmError::Tool(why)) => {
            why.lines().next().unwrap_or_default().chars().take(240).collect()
        }
    };
    syntax::flow(project_root, relative, selector, &reason)
}
