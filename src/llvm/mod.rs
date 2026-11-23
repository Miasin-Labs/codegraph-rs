//! LLVM IR as a source of control-flow graphs and call graphs.
//!
//! C and C++: the file is compiled with its own flags (its
//! `compile_commands.json` entry) by clang at `-O0 -g`, and one function's
//! IR becomes a raw [`FlowGraph`]: macros expanded, a call to a `noreturn`
//! function ends its path, landing pads that only run destructors are
//! marked cleanup. [`recursion`] reads a Rust crate's IR for cycles in its
//! call graph that no guard function breaks. CLI-only (`codegraph llvm`);
//! every subprocess is bounded. Detail: docs/architecture/llvm.md.

mod compile;
mod ir;
pub mod recursion;

use std::collections::HashMap;
use std::fmt;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

pub use compile::{CompileCommand, compile_command};
pub use ir::graph_from_ir;

use crate::flow::FlowGraph;

/// Which function of a file: its name (bare, `Class::method` or the whole
/// demangled name) or a source line inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    Name(String),
    Line(u32),
}

impl Selector {
    /// `LINE` or `LINE:COL` is a line (the column is not needed: C and C++
    /// functions do not nest); anything else is a name.
    pub fn parse(text: &str) -> Selector {
        let line = text.split_once(':').map_or(text, |(line, col)| {
            if col.bytes().all(|b| b.is_ascii_digit()) && !col.is_empty() {
                line
            } else {
                text
            }
        });
        match line.parse::<u32>() {
            Ok(line) if line > 0 => Selector::Line(line),
            _ => Selector::Name(text.to_string()),
        }
    }
}

impl fmt::Display for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Selector::Name(name) => write!(f, "{name:?}"),
            Selector::Line(line) => write!(f, "at line {line}"),
        }
    }
}

/// Why no graph or call graph came out. Each says it in one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlvmError {
    /// The compiler rejected the file (its first error).
    Compile(String),
    /// The IR has no such function.
    NoFunction(String),
    /// A tool is missing, failed or ran out of time.
    Tool(String),
}

impl fmt::Display for LlvmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LlvmError::Compile(why) | LlvmError::NoFunction(why) | LlvmError::Tool(why) => {
                f.write_str(why)
            }
        }
    }
}

impl std::error::Error for LlvmError {}

/// The graph of one function of a C or C++ file, from the LLVM IR of the
/// file compiled with its own flags; `None` when no `compile_commands.json`
/// holds the file. The graph is raw: no view has merged or hidden anything.
pub fn llvm_cfg(file: &Path, target: &Selector) -> Result<Option<FlowGraph>, LlvmError> {
    let file = std::fs::canonicalize(file)
        .map_err(|error| LlvmError::Tool(format!("cannot read {}: {error}", file.display())))?;
    let Some(command) = compile_command(&file) else {
        return Ok(None);
    };
    let ir = compile::emit_ir(&file, &command)?;
    graph_from_ir(&ir, &file, target).map(Some)
}

/// How long one compile to IR may take.
const CLANG_BUDGET: Duration = Duration::from_secs(600);
/// How long one demangler run may take.
const DEMANGLE_BUDGET: Duration = Duration::from_secs(120);

/// What a bounded subprocess left: `status` is `None` when it ran out of time.
struct Captured {
    success: Option<bool>,
    stdout: String,
    stderr: String,
}

/// Run `command` with `stdin` as its input, its output collected in
/// anonymous files (a pipe nobody reads would stall it), killed with its
/// process group after `budget`.
fn run_captured(
    command: &mut Command,
    stdin: Option<&str>,
    budget: Duration,
) -> std::io::Result<Captured> {
    let mut out = tempfile::tempfile()?;
    let mut err = tempfile::tempfile()?;
    let input = match stdin {
        Some(text) => {
            let mut file = tempfile::tempfile()?;
            file.write_all(text.as_bytes())?;
            file.seek(SeekFrom::Start(0))?;
            Stdio::from(file)
        }
        None => Stdio::null(),
    };
    command
        .stdin(input)
        .stdout(Stdio::from(out.try_clone()?))
        .stderr(Stdio::from(err.try_clone()?));
    let status = crate::utils::run_bounded(command, budget)?;
    let read = |file: &mut std::fs::File| -> std::io::Result<String> {
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(0))?;
        file.read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    Ok(Captured {
        success: status.map(|status| status.success()),
        stdout: read(&mut out)?,
        stderr: read(&mut err)?,
    })
}

/// Demangled names (C++ and Rust) by `llvm-cxxfilt`, one per input name; a
/// name it does not know comes back unchanged.
fn demangle(names: &[&str]) -> Result<HashMap<String, String>, LlvmError> {
    if names.is_empty() {
        return Ok(HashMap::new());
    }
    let mut input = names.join("\n");
    input.push('\n');
    let run = run_captured(
        &mut Command::new("llvm-cxxfilt"),
        Some(&input),
        DEMANGLE_BUDGET,
    )
    .map_err(|error| LlvmError::Tool(format!("cannot run llvm-cxxfilt: {error}")))?;
    if run.success != Some(true) {
        return Err(LlvmError::Tool(format!(
            "llvm-cxxfilt failed: {}",
            first_line(&run.stderr)
        )));
    }
    Ok(names
        .iter()
        .zip(run.stdout.lines())
        .map(|(name, shown)| ((*name).to_string(), shown.to_string()))
        .collect())
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

#[cfg(test)]
mod tests {
    use super::Selector;

    #[test]
    fn selector_reads_lines_and_names() {
        assert_eq!(Selector::parse("2511"), Selector::Line(2511));
        assert_eq!(Selector::parse("12:5"), Selector::Line(12));
        assert_eq!(Selector::parse("main"), Selector::Name("main".into()));
        assert_eq!(
            Selector::parse("Foo::bar"),
            Selector::Name("Foo::bar".into())
        );
        assert_eq!(Selector::parse("0"), Selector::Name("0".into()));
    }
}
