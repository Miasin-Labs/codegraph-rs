//! LLVM IR as a source of control-flow graphs and call graphs: the C/C++
//! counterpart of the MIR layer, and `flow()`'s graphs of Swift ([`swift`]).
//!
//! A C or C++ file is compiled with its own flags (its
//! `compile_commands.json` entry) by clang at `-O0 -g`, and a function's IR
//! becomes a raw [`FlowGraph`]: macros expanded, a call to a `noreturn`
//! function ends its path, landing pads that only run destructors are
//! marked cleanup. The LLVM layer ([`sync`], the hidden `codegraph llvm
//! sync` that `init`/`index`/`sync` start) compiles every translation unit
//! of the project's database and stores each function's graph and the calls
//! it makes in `.codegraph/llvm/llvm.db` ([`store`]); `flow()` answers from
//! there while the file is unchanged, else compiles the one file (CLI only).
//! Every subprocess is bounded. Detail: docs/architecture/llvm.md.

mod compile;
mod configure;
mod ir;
pub mod store;
pub mod swift;
pub mod sync;

use std::collections::HashMap;
use std::fmt;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

pub use compile::{CompileCommand, compile_command};
pub use ir::{Callee, callee, graph_from_ir, swift_graph_from_ir};
pub use swift::swift_cfg;
pub use sync::{LlvmOutcome, SyncStatus};

use crate::flow::FlowGraph;
use crate::sync::background::BackgroundSync;

/// `.codegraph/llvm/` of a project.
pub fn llvm_dir(project_root: &Path) -> std::path::PathBuf {
    crate::directory::get_codegraph_dir(project_root).join("llvm")
}

/// `CODEGRAPH_LLVM=0` (or `false`/`off`) turns the layer off.
pub fn llvm_layer_allowed() -> bool {
    !crate::layer::switched_off("CODEGRAPH_LLVM")
}

/// `.codegraph/llvm.off`: the layer is off for the project while it exists
/// (an explicit `codegraph llvm sync` removes it).
pub fn off_marker(project_root: &Path) -> std::path::PathBuf {
    crate::directory::get_codegraph_dir(project_root).join("llvm.off")
}

/// Whether the layer is on for the project: it is allowed (`CODEGRAPH_LLVM`,
/// [`off_marker`]) and either an earlier sync filled a store, or the index
/// has C or C++ files and the project has a compile database or a CMake or
/// Meson build at its root.
pub fn layer_enabled(project_root: &Path) -> bool {
    if !llvm_layer_allowed()
        || off_marker(project_root).exists()
        || crate::directory::borrowed_layer_root(project_root).is_some()
    {
        return false;
    }
    if store::db_path(project_root).is_file() {
        return true;
    }
    let buildable = !compile::project_databases(project_root).is_empty()
        || configure::configurable(project_root);
    buildable && indexes_c_family(project_root)
}

/// Whether the project's index lists a C or C++ file.
fn indexes_c_family(project_root: &Path) -> bool {
    let index = crate::directory::get_codegraph_dir(project_root).join("codegraph.db");
    let Ok(conn) = crate::db::ro::open_read_only(&index, Duration::from_secs(2)) else {
        return false;
    };
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM files WHERE language IN ('c', 'cpp'))",
        [],
        |row| row.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

/// Start `codegraph llvm sync --quiet <root>` detached (the CLI's `init`,
/// `index` and `sync` do when the layer is on and files changed).
pub fn spawn_background_llvm_sync(project_root: &Path) -> BackgroundSync {
    crate::layer::spawn_sync("llvm", &sync::lock_path(project_root), project_root)
}

/// Which function of a file: its name (bare, `Class::method` or the whole
/// demangled name) or a source line inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    Name(String),
    Line(u32),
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
    /// Several functions fit the name, each with its line.
    Ambiguous(Vec<String>),
}

impl fmt::Display for LlvmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LlvmError::Compile(why) | LlvmError::NoFunction(why) | LlvmError::Tool(why) => {
                f.write_str(why)
            }
            LlvmError::Ambiguous(candidates) => {
                write!(f, "several functions match: {}", candidates.join(", "))
            }
        }
    }
}

impl std::error::Error for LlvmError {}

/// The graph of one function of a C or C++ file, from the LLVM IR of the
/// file compiled with its own flags; `None` when no `compile_commands.json`
/// holds the file. The graph is raw: no view has merged or hidden anything.
pub fn llvm_cfg(file: &Path, target: &Selector) -> Result<Option<FlowGraph>, LlvmError> {
    llvm_cfg_by(file, target, None)
}

/// [`llvm_cfg`], with no tool run past `deadline` (a SQL statement's).
pub fn llvm_cfg_by(
    file: &Path,
    target: &Selector,
    deadline: Option<std::time::Instant>,
) -> Result<Option<FlowGraph>, LlvmError> {
    let file = std::fs::canonicalize(file)
        .map_err(|error| LlvmError::Tool(format!("cannot read {}: {error}", file.display())))?;
    let Some(command) = compile::compile_command_by(&file, deadline) else {
        return Ok(None);
    };
    let ir = compile::emit_ir(&file, &command, deadline, None)?;
    graph_from_ir(&ir, &file, target).map(Some)
}

/// The stored graph of the function `target` selects in `relative` (a
/// project path), when the file reads as it was compiled; `Ok(None)` when the
/// store has no current answer (compile instead), and the candidates, each
/// with its line, when a name or a line fits several functions. Never
/// compiles and never writes.
pub fn stored_cfg(
    project_root: &Path,
    relative: &str,
    target: &Selector,
) -> Result<Option<FlowGraph>, Vec<String>> {
    if !llvm_layer_allowed() || off_marker(project_root).exists() {
        return Ok(None);
    }
    let Some(store) = store::Store::open_read_only(project_root) else {
        return Ok(None);
    };
    let stored = store.file_hash(relative).ok().flatten();
    if stored.is_none() || stored != crate::layer::hash_file(&project_root.join(relative)) {
        return Ok(None);
    }
    let rows = store.bodies_in(relative).unwrap_or_default();
    let found: Vec<&store::BodyRow> = match target {
        Selector::Name(wanted) => rows
            .iter()
            .filter(|row| ir::name_matches(&row.symbol, Some(&row.name), wanted))
            .collect(),
        Selector::Line(line) => {
            let holding = rows
                .iter()
                .filter(|row| row.line <= *line && *line <= row.end_line);
            // The innermost: a lambda's line is the lambda, not the function around it.
            let innermost = holding.clone().map(|row| row.line).max();
            holding.filter(|row| Some(row.line) == innermost).collect()
        }
    };
    let row = match found.as_slice() {
        [] => return Ok(None),
        [row] => *row,
        // One source function emitted as several symbols (a constructor's or a
        // destructor's variants): the base-object variant (`C2`/`D2`) holds its code.
        [first, rest @ ..]
            if rest
                .iter()
                .all(|row| row.name == first.name && row.line == first.line) =>
        {
            found
                .iter()
                .find(|row| row.symbol.contains("C2E") || row.symbol.contains("D2E"))
                .copied()
                .unwrap_or(first)
        }
        several => {
            return Err(several
                .iter()
                .map(|row| format!("{} (line {})", row.name, row.line))
                .collect());
        }
    };
    let Ok(mut graph) = store.graph(&row.key) else {
        return Ok(None);
    };
    graph.file = project_root.join(&row.path).display().to_string();
    graph.calls = store.callees(&row.key, project_root).unwrap_or_default();
    Ok(Some(graph))
}

/// `budget`, cut to the time left before `deadline`.
pub(crate) fn within(budget: Duration, deadline: Option<std::time::Instant>) -> Duration {
    deadline.map_or(budget, |deadline| {
        budget.min(deadline.saturating_duration_since(std::time::Instant::now()))
    })
}

/// How long one compile to IR may take.
const CLANG_BUDGET: Duration = Duration::from_secs(600);
/// How long one demangler run may take.
const DEMANGLE_BUDGET: Duration = Duration::from_secs(120);

/// What a bounded subprocess left: `status` is `None` when it ran out of time.
pub(crate) struct Captured {
    pub(crate) success: Option<bool>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

/// Run `command` with `stdin` as its input, its output collected in
/// anonymous files (a pipe nobody reads would stall it), killed with its
/// process group after `budget`.
pub(crate) fn run_captured(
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
    demangle_by(Command::new("llvm-cxxfilt"), "llvm-cxxfilt", names)
}

/// Swift names by `swift-demangle --simplified` (`Point.sum()`, `closure #1 in f(_:)`), else by
/// `swift demangle` when the toolchain installs no `swift-demangle`.
fn demangle_swift(names: &[&str]) -> Result<HashMap<String, String>, LlvmError> {
    let mut tool = Command::new("swift-demangle");
    tool.args(["--simplified", "--compact"]);
    match demangle_by(tool, "swift-demangle", names) {
        Err(LlvmError::Tool(why)) if why.starts_with("cannot run") => {
            let mut tool = Command::new("swift");
            tool.args(["demangle", "--simplified", "--compact"]);
            demangle_by(tool, "swift demangle", names)
        }
        result => result,
    }
}

fn demangle_by(
    mut tool: Command,
    shown: &str,
    names: &[&str],
) -> Result<HashMap<String, String>, LlvmError> {
    if names.is_empty() {
        return Ok(HashMap::new());
    }
    let mut input = names.join("\n");
    input.push('\n');
    let run = run_captured(&mut tool, Some(&input), DEMANGLE_BUDGET)
        .map_err(|error| LlvmError::Tool(format!("cannot run {shown}: {error}")))?;
    if run.success != Some(true) {
        return Err(LlvmError::Tool(format!(
            "{shown} failed: {}",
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
