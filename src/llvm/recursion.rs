//! Unguarded recursion in a Rust crate, from the call graph of its LLVM IR.
//!
//! A cycle in the call graph is unguarded when some path around it never
//! passes a guard: a call to a guard function, or code inlined from one.
//! Release builds are checked too, where inlining moves guards into their
//! callers, through the debug locations inlined code keeps.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::Serialize;
use toml::de::{DeTable, DeValue};

use super::{Captured, LlvmError, demangle, run_captured};

/// The toolchain cargo builds with (`CODEGRAPH_LLVM_TOOLCHAIN` overrides).
const DEFAULT_TOOLCHAIN: &str = "rustc-master";
/// How long building the crate may take.
const BUILD_BUDGET: Duration = Duration::from_secs(1800);
/// How long locating the workspace may take.
const LOCATE_BUDGET: Duration = Duration::from_secs(120);

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid regex")
}

static DEFINE: LazyLock<Regex> = LazyLock::new(|| regex(r#"@("?[^"(\s]+"?)\("#));
static CALL: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?:call|invoke)\b[^@%]*?(?:@("?[^"(\s]+"?)|(%[\w.]+))\("#));
static CALL_KEYWORD: LazyLock<Regex> = LazyLock::new(|| regex(r"^(call|invoke)"));
static LABEL: LazyLock<Regex> = LazyLock::new(|| regex(r"label %([\w.\-]+)"));
static BLOCK: LazyLock<Regex> = LazyLock::new(|| regex(r"^([\w.\-]+):"));
static DBG: LazyLock<Regex> = LazyLock::new(|| regex(r"!dbg (!\d+)"));
static META: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^(!\d+) = (?:distinct )?!(\w+)\((.*)\)\s*$"));
static FIELD: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(\w+): ("(?:[^"\\]|\\.)*"|![\d]+|[^,]+)"#));
static GLOBAL_REF: LazyLock<Regex> = LazyLock::new(|| regex(r#"@("?[_A-Za-z$.][^"(\s,\]}]*"?)"#));
/// Attributes, linkage and calling conventions: not part of a type.
static ATTRS: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"\b(noundef|nonnull|zeroext|signext|noalias|nocapture|readonly|writeonly|immarg|nofree|",
        r"dead_on_unwind|writable|fastcc|coldcc|tail|internal|private|hidden|unnamed_addr|",
        r"dso_local|linkonce_odr|weak_odr|align \d+|range\([^)]*\)|",
        r"dereferenceable(?:_or_null)?\(\d+\)|captures\([^)]*\)|initializes\([^)]*\)|",
        r"sret\([^)]*\)|byval\([^)]*\))",
    ))
});

/// One strongly connected set of functions, with a witness call for each
/// step around it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Cycle {
    pub functions: Vec<String>,
    pub calls: Vec<CycleCall>,
    /// Monomorphized copies with the same functions.
    pub instances: usize,
}

/// One step around a cycle: `caller` calls `callee` at `location`
/// (`file:line`, `(indirect)` for a call through a pointer).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CycleCall {
    pub caller: String,
    pub callee: String,
    pub location: String,
}

/// The unguarded cycles of one crate.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Recursion {
    #[serde(rename = "crate")]
    pub crate_name: String,
    /// `debug` or `release`.
    pub profile: String,
    pub guards: Vec<String>,
    pub cycles: Vec<Cycle>,
    /// Calls through a pointer.
    pub indirect_calls: usize,
    /// Indirect calls no address-taken function of the crate can take, as
    /// `caller  file:line`.
    pub unresolved_indirect: Vec<String>,
    /// The IR file read.
    pub ir: PathBuf,
}

impl fmt::Display for Cycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let copies = if self.instances > 1 {
            format!(" (×{} instances)", self.instances)
        } else {
            String::new()
        };
        let steps: Vec<String> = self
            .calls
            .iter()
            .map(|call| format!("  {}  →  {}    {}", call.caller, call.callee, call.location))
            .collect();
        write!(
            f,
            "{}{copies}\n{}",
            self.functions.join(", "),
            steps.join("\n")
        )
    }
}

impl fmt::Display for Recursion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guards = if self.guards.is_empty() {
            "none".to_string()
        } else {
            self.guards.join(", ")
        };
        write!(
            f,
            "{} ({}): {} unguarded recursive cycle(s), guards {guards}; {} indirect call sites",
            self.crate_name,
            self.profile,
            self.cycles.len(),
            self.indirect_calls
        )?;
        if !self.unresolved_indirect.is_empty() {
            write!(
                f,
                ", {} with no address-taken target of their type",
                self.unresolved_indirect.len()
            )?;
        }
        for (i, cycle) in self.cycles.iter().enumerate() {
            write!(f, "\n\n#{} {cycle}", i + 1)?;
        }
        Ok(())
    }
}

/// Recursive cycles in the crate of `file` that some path goes around
/// without a guard.
///
/// `guards` are function names (the last path segment, `check_stack`). A
/// path is guarded once it runs a guard: a call to one, code inlined from
/// one, or a call to a function that runs a guard before its first branch.
/// Indirect calls go to every address-taken function of the crate with the
/// same LLVM type. Only cycles with a function of the crate itself are
/// reported. `release` checks the optimized build.
pub fn recursion(file: &Path, guards: &[String], release: bool) -> Result<Recursion, LlvmError> {
    let file = std::fs::canonicalize(file)
        .map_err(|error| LlvmError::Tool(format!("cannot read {}: {error}", file.display())))?;
    let (ir_path, crate_name) = emit(&file, release)?;
    let ir = std::fs::read_to_string(&ir_path)
        .map_err(|error| LlvmError::Tool(format!("cannot read {}: {error}", ir_path.display())))?;
    let found = analyze(&ir, &crate_name, guards)?;
    Ok(Recursion {
        crate_name,
        profile: if release { "release" } else { "debug" }.to_string(),
        guards: guards.to_vec(),
        cycles: found.cycles,
        indirect_calls: found.indirect_calls,
        unresolved_indirect: found.unresolved_indirect,
        ir: ir_path,
    })
}

/// The `[package]` that holds `file`: its directory and name.
fn package_of(file: &Path) -> Result<(PathBuf, String), LlvmError> {
    for directory in file.ancestors().skip(1) {
        let Ok(text) = std::fs::read_to_string(directory.join("Cargo.toml")) else {
            continue;
        };
        let Ok(doc) = DeTable::parse(&text) else {
            continue;
        };
        let name = match doc.get_ref().get("package").map(|value| value.get_ref()) {
            Some(DeValue::Table(package)) => match package.get("name").map(|v| v.get_ref()) {
                Some(DeValue::String(name)) => Some(name.to_string()),
                _ => None,
            },
            _ => None,
        };
        if let Some(name) = name {
            return Ok((directory.to_path_buf(), name));
        }
    }
    Err(LlvmError::Tool(format!(
        "no Cargo.toml with [package] above {}",
        file.display()
    )))
}

/// The `cargo rustc` target selector of `file`: a `src/bin/` binary, the
/// package's binary for `main.rs` or a package without a library, else the
/// library.
fn target_of(file: &Path, package_dir: &Path, package: &str) -> Vec<String> {
    let rel: Vec<String> = file
        .strip_prefix(package_dir)
        .map(|rel| {
            rel.components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    if rel.len() > 2 && rel[0] == "src" && rel[1] == "bin" {
        let name = rel[2].strip_suffix(".rs").unwrap_or(&rel[2]);
        return vec!["--bin".to_string(), name.to_string()];
    }
    let manifest = std::fs::read_to_string(package_dir.join("Cargo.toml")).unwrap_or_default();
    let declares_lib = DeTable::parse(&manifest).is_ok_and(|doc| doc.get_ref().contains_key("lib"));
    let has_lib = declares_lib || package_dir.join("src/lib.rs").exists();
    if file.file_name().is_some_and(|name| name == "main.rs") || !has_lib {
        return vec!["--bin".to_string(), package.to_string()];
    }
    vec!["--lib".to_string()]
}

/// The environment bootstrap (`./x`) gives the compiler crates, for a
/// workspace that is a rust-lang/rust checkout: their sources read these
/// with `env!`, and their build scripts refuse to run outside bootstrap
/// unless `RUSTC_BOOTSTRAP` is set. Empty for any other workspace.
fn rust_checkout_env(workspace: &Path) -> Vec<(&'static str, String)> {
    if !workspace.join("x.py").is_file() || !workspace.join("src/bootstrap").is_dir() {
        return Vec::new();
    }
    let read = |path: &str| {
        std::fs::read_to_string(workspace.join(path))
            .map(|text| text.trim().to_string())
            .unwrap_or_default()
    };
    vec![
        ("RUSTC_BOOTSTRAP", "1".to_string()),
        ("CFG_RELEASE", read("src/version")),
        ("CFG_RELEASE_CHANNEL", read("src/ci/channel")),
        ("RUSTC_INSTALL_BINDIR", "bin".to_string()),
    ]
}

fn cargo(toolchain: &str, args: &[&str], cwd: &Path) -> Command {
    let mut command = Command::new("cargo");
    command
        .arg(format!("+{toolchain}"))
        .args(args)
        .current_dir(cwd);
    command
}

/// Run a cargo command to its end, its stdout or why it failed.
fn run_cargo(command: &mut Command, budget: Duration) -> Result<String, LlvmError> {
    let shown = format!(
        "{} {}",
        command.get_program().to_string_lossy(),
        command
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    );
    let Captured {
        success,
        stdout,
        stderr,
    } = run_captured(command, None, budget)
        .map_err(|error| LlvmError::Tool(format!("cannot run cargo: {error}")))?;
    match success {
        Some(true) => Ok(stdout),
        None => Err(LlvmError::Tool(format!(
            "{shown} ran out of time ({} s)",
            budget.as_secs()
        ))),
        Some(false) => {
            let lines: Vec<&str> = stderr.lines().collect();
            let tail = lines[lines.len().saturating_sub(40)..].join("\n");
            Err(LlvmError::Compile(format!("{shown} failed:\n{tail}")))
        }
    }
}

/// Build the crate of `file` with `--emit=llvm-ir` into
/// `<workspace>/target/codegraph-llvm-ir`: the IR file and the crate name.
fn emit(file: &Path, release: bool) -> Result<(PathBuf, String), LlvmError> {
    let toolchain = std::env::var("CODEGRAPH_LLVM_TOOLCHAIN")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| DEFAULT_TOOLCHAIN.to_string());
    let (package_dir, package) = package_of(file)?;
    let located = run_cargo(
        &mut cargo(
            &toolchain,
            &["locate-project", "--workspace", "--message-format", "plain"],
            &package_dir,
        ),
        LOCATE_BUDGET,
    )?;
    let workspace = Path::new(located.trim())
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or(package_dir.clone());
    let target_dir = workspace.join("target/codegraph-llvm-ir");
    // A cfg no build has used makes cargo run rustc, so the IR is written
    // even when the crate is fresh.
    let marker = format!(
        "codegraph_probe_{:012x}",
        crate::utils::now_ms().unsigned_abs() ^ u64::from(std::process::id()) << 40
    );
    let mut build = cargo(&toolchain, &["rustc", "-p", &package], &workspace);
    build.args(target_of(file, &package_dir, &package));
    if release {
        build.arg("--release");
    }
    build
        .args([
            "--",
            "--emit=llvm-ir",
            "-C",
            "codegen-units=1",
            "-C",
            "debuginfo=line-tables-only",
            "--cfg",
            &marker,
        ])
        .env("CARGO_TARGET_DIR", &target_dir)
        // Never read or fill a shared unit cache (patched cargo's
        // `-Zunit-cache`) from a one-off build.
        .env("CARGO_UNSTABLE_UNIT_CACHE", "false")
        .envs(rust_checkout_env(&workspace));
    run_cargo(&mut build, BUILD_BUDGET)?;
    let crate_name = package.replace('-', "_");
    let prefix = format!("{crate_name}-");
    let newest = walkdir::WalkDir::new(&target_dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy();
            entry.file_type().is_file() && name.starts_with(&prefix) && name.ends_with(".ll")
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.into_path())))
        .max_by_key(|(modified, _)| *modified);
    let Some((_, ir)) = newest else {
        return Err(LlvmError::Tool(format!(
            "cargo finished but wrote no LLVM IR for {crate_name} under {}",
            target_dir.display()
        )));
    };
    Ok((ir, crate_name))
}

/// What [`analyze`] found in a crate's IR.
#[derive(Debug, Default)]
struct Found {
    cycles: Vec<Cycle>,
    indirect_calls: usize,
    unresolved_indirect: Vec<String>,
}

/// One defined function.
struct Function<'a> {
    name: String,
    /// Basic blocks in order, by label, with their lines.
    blocks: Vec<(&'a str, Vec<&'a str>)>,
    signature: Signature,
}

/// A function's LLVM type: return type and parameter types.
type Signature = (String, Vec<String>);

impl Function<'_> {
    fn has_block(&self, label: &str) -> bool {
        self.blocks.iter().any(|(name, _)| *name == label)
    }

    fn block(&self, label: &str) -> Option<&[&str]> {
        self.blocks
            .iter()
            .find(|(name, _)| *name == label)
            .map(|(_, lines)| lines.as_slice())
    }
}

/// Metadata nodes: kind and fields, by id (`!12`).
type Meta<'a> = HashMap<&'a str, (&'a str, HashMap<&'a str, &'a str>)>;

struct Parsed<'a> {
    functions: Vec<Function<'a>>,
    meta: Meta<'a>,
    /// Functions whose address is taken (named anywhere but as a callee).
    referenced: HashSet<String>,
}

fn unquote(name: &str) -> &str {
    name.trim_matches('"')
}

fn parse(ir: &str) -> Parsed<'_> {
    let mut functions: Vec<Function<'_>> = Vec::new();
    let mut meta: Meta<'_> = HashMap::new();
    let mut referenced = HashSet::new();
    let mut inside = false;
    for line in ir.lines() {
        if line.starts_with("define ") {
            let Some(m) = DEFINE.captures(line) else {
                continue;
            };
            let whole = m.get(0).expect("match");
            let name = unquote(&m[1]).to_string();
            let before = &line[..whole.start()];
            let ret = ATTRS
                .replace_all(before.strip_prefix("define ").unwrap_or(before), "")
                .replace(' ', "");
            let params = types(paren_body(line, whole.end() - 1));
            functions.push(Function {
                name,
                blocks: vec![("%entry", Vec::new())],
                signature: (ret, params),
            });
            inside = true;
        } else if inside {
            if line.starts_with('}') {
                inside = false;
                continue;
            }
            let function = functions.last_mut().expect("inside a function");
            if let Some(label) = BLOCK.captures(line).and_then(|caps| caps.get(1)) {
                if function.blocks.len() == 1 && function.blocks[0].1.is_empty() {
                    function.blocks.clear();
                }
                function.blocks.push((label.as_str(), Vec::new()));
                continue;
            }
            if let Some((_, lines)) = function.blocks.last_mut() {
                lines.push(line);
            }
            let called: HashSet<&str> = CALL
                .captures_iter(line)
                .filter_map(|caps| caps.get(1).map(|m| m.as_str()))
                .collect();
            for reference in GLOBAL_REF.captures_iter(line) {
                let reference = &reference[1];
                if !called.contains(reference) {
                    referenced.insert(unquote(reference).to_string());
                }
            }
        } else if line.starts_with('!') {
            if let Some(caps) = META.captures(line) {
                let (id, kind, body) = (
                    caps.get(1).expect("group").as_str(),
                    caps.get(2).expect("group").as_str(),
                    caps.get(3).expect("group").as_str(),
                );
                let fields = FIELD
                    .captures_iter(body)
                    .map(|field| {
                        (
                            field.get(1).expect("group").as_str(),
                            field.get(2).expect("group").as_str(),
                        )
                    })
                    .collect();
                meta.insert(id, (kind, fields));
            }
        } else if !line.starts_with("declare ") {
            for reference in GLOBAL_REF.captures_iter(line) {
                referenced.insert(unquote(&reference[1]).to_string());
            }
        }
    }
    Parsed {
        functions,
        meta,
        referenced,
    }
}

/// The text inside the parentheses that open at byte `start` of `line`.
fn paren_body(line: &str, start: usize) -> &str {
    let mut depth = 0i32;
    for (i, byte) in line.bytes().enumerate().skip(start) {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return &line[start + 1..i];
                }
            }
            _ => {}
        }
    }
    ""
}

/// The types of a parameter or argument list, attributes and names
/// dropped.
fn types(args: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for ch in args.chars() {
        if "([{<".contains(ch) {
            depth += 1;
        }
        if ")]}>".contains(ch) {
            depth -= 1;
        }
        if ch == ',' && depth == 0 {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    parts.push(current);
    parts
        .iter()
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            ATTRS
                .replace_all(part, "")
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_string()
        })
        .collect()
}

/// `text` without generic arguments (`<…>`).
fn strip_generics(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

/// `Type::method` for a demangled method path (the self type's last
/// segment, no generic arguments), the path without generic arguments for
/// anything else.
fn short(name: &str) -> String {
    if !name.starts_with('<') {
        return strip_generics(name).trim_end_matches(':').to_string();
    }
    let mut depth = 0i32;
    for (i, byte) in name.bytes().enumerate() {
        match byte {
            b'<' => depth += 1,
            b'>' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            let (inner, rest) = (&name[1..i], &name[i + 1..]);
            let self_type = strip_generics(inner.split(" as ").next().unwrap_or(inner));
            let self_type = self_type.rsplit("::").next().unwrap_or("");
            return format!("{self_type}{}", strip_generics(rest))
                .trim_end_matches(':')
                .to_string();
        }
    }
    name.to_string()
}

/// Debug locations: where an instruction is and what it was inlined from.
struct Locations<'m, 'a> {
    meta: &'m Meta<'a>,
}

impl Locations<'_, '_> {
    fn field(&self, id: &str, name: &str) -> Option<&str> {
        self.meta.get(id)?.1.get(name).copied()
    }

    /// The subprogram names of a location and of every location it was
    /// inlined at, without generic arguments.
    fn inlined_from(&self, loc: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut current = self.meta.get(loc);
        while let Some((_, fields)) = current {
            let mut scope = fields.get("scope").copied();
            while let Some(id) = scope
                && let Some((kind, scope_fields)) = self.meta.get(id)
                && *kind != "DISubprogram"
            {
                scope = scope_fields.get("scope").copied();
            }
            if let Some(id) = scope
                && self.meta.contains_key(id)
            {
                names.push(strip_generics(unquote(
                    self.field(id, "name").unwrap_or_default(),
                )));
            }
            current = fields
                .get("inlinedAt")
                .and_then(|outer| self.meta.get(outer));
        }
        names
    }

    /// `file:line` of a location.
    fn file_line(&self, loc: &str) -> String {
        let Some((_, fields)) = self.meta.get(loc) else {
            return "?".to_string();
        };
        let mut scope = fields.get("scope").copied();
        while let Some(id) = scope
            && let Some((_, scope_fields)) = self.meta.get(id)
            && !scope_fields.contains_key("file")
        {
            scope = scope_fields.get("scope").copied();
        }
        let file = scope
            .and_then(|id| self.field(id, "file"))
            .and_then(|file| self.meta.get(file))
            .map(|(_, fields)| fields);
        let name = unquote(
            file.and_then(|f| f.get("filename"))
                .copied()
                .unwrap_or("\"?\""),
        );
        let directory = unquote(
            file.and_then(|f| f.get("directory"))
                .copied()
                .unwrap_or("\"\""),
        );
        let path = if name.starts_with('/') || directory.is_empty() {
            name.to_string()
        } else if directory.ends_with('/') {
            format!("{directory}{name}")
        } else {
            format!("{directory}/{name}")
        };
        format!("{path}:{}", fields.get("line").copied().unwrap_or("?"))
    }
}

fn is_branch(line: &str) -> bool {
    let line = line.trim_start();
    ["br ", "switch ", "ret ", "invoke ", "unreachable"]
        .iter()
        .any(|start| line.starts_with(start))
}

/// The unguarded cycles of the crate `crate_name` in its IR.
fn analyze(ir: &str, crate_name: &str, guards: &[String]) -> Result<Found, LlvmError> {
    let parsed = parse(ir);
    let mut all: Vec<&str> = parsed.functions.iter().map(|f| f.name.as_str()).collect();
    for function in &parsed.functions {
        for (_, lines) in &function.blocks {
            for line in lines {
                all.extend(
                    CALL.captures_iter(line)
                        .filter_map(|caps| Some(unquote(caps.get(1)?.as_str()))),
                );
            }
        }
    }
    all.sort_unstable();
    all.dedup();
    let graph = CallGraph {
        index: parsed
            .functions
            .iter()
            .enumerate()
            .map(|(i, function)| (function.name.as_str(), i))
            .collect(),
        names: demangle(&all)?,
        guards: guards.iter().map(String::as_str).collect(),
        locations: Locations { meta: &parsed.meta },
        parsed: &parsed,
    };
    let entry_guarded = graph.entry_guarded();
    let (edges, indirect_calls, unresolved_indirect) = graph.edges(&entry_guarded);
    Ok(Found {
        cycles: graph.cycles(&edges, crate_name),
        indirect_calls,
        unresolved_indirect,
    })
}

/// Calls between a crate's functions, with what a guard needs.
struct CallGraph<'p, 'a> {
    parsed: &'p Parsed<'a>,
    index: HashMap<&'p str, usize>,
    /// Demangled names.
    names: HashMap<String, String>,
    guards: HashSet<&'p str>,
    locations: Locations<'p, 'a>,
}

/// Each function's callees in first-call order, with the call's location.
type Edges = Vec<Vec<(usize, String)>>;

/// One function's callees so far, in first-call order.
#[derive(Default)]
struct Callees {
    calls: Vec<(usize, String)>,
    seen: HashSet<usize>,
}

/// What the call-edge walk carries across functions.
struct Walk<'s> {
    /// Address-taken functions and their types, in definition order.
    taken: Vec<(usize, &'s Signature)>,
    indirect_calls: usize,
    unresolved: Vec<String>,
}

impl CallGraph<'_, '_> {
    fn shown(&self, symbol: &str) -> String {
        short(self.names.get(symbol).map_or(symbol, String::as_str))
    }

    /// Whether a line runs a guard: calls one (or a function that runs one
    /// first) or holds code inlined from one.
    fn guard_line(&self, line: &str, entry_guarded: &HashSet<usize>) -> bool {
        let calls_guard = CALL.captures_iter(line).any(|caps| {
            caps.get(1).is_some_and(|callee| {
                let callee = unquote(callee.as_str());
                let short = self.shown(callee);
                self.guards
                    .contains(short.rsplit("::").next().unwrap_or(""))
                    || self
                        .index
                        .get(callee)
                        .is_some_and(|i| entry_guarded.contains(i))
            })
        });
        calls_guard
            || DBG.captures(line).is_some_and(|caps| {
                self.locations
                    .inlined_from(&caps[1])
                    .iter()
                    .any(|name| self.guards.contains(name.as_str()))
            })
    }

    /// Functions that run a guard before their first branch, to a fixed
    /// point: a call to one guards the path through it like a guard does.
    fn entry_guarded(&self) -> HashSet<usize> {
        let mut guarded: HashSet<usize> = HashSet::new();
        let mut changed = true;
        while changed {
            changed = false;
            for (i, function) in self.parsed.functions.iter().enumerate() {
                if guarded.contains(&i) {
                    continue;
                }
                let first = function.blocks.first().map_or(&[][..], |(_, lines)| lines);
                for line in first {
                    if self.guard_line(line, &guarded) {
                        guarded.insert(i);
                        changed = true;
                        break;
                    }
                    if is_branch(line) {
                        break;
                    }
                }
            }
        }
        guarded
    }

    /// The calls each function makes on paths that have not passed a guard
    /// yet; indirect calls go to every address-taken function (definition
    /// order) of the call's type. Also the number of indirect call sites,
    /// and those no function can take.
    fn edges(&self, entry_guarded: &HashSet<usize>) -> (Edges, usize, Vec<String>) {
        let functions = &self.parsed.functions;
        let taken: Vec<(usize, &Signature)> = functions
            .iter()
            .enumerate()
            .filter(|(_, function)| self.parsed.referenced.contains(&function.name))
            .map(|(i, function)| (i, &function.signature))
            .collect();
        let mut walk = Walk {
            taken,
            indirect_calls: 0,
            unresolved: Vec::new(),
        };
        let edges = functions
            .iter()
            .map(|function| self.function_edges(function, entry_guarded, &mut walk))
            .collect();
        (edges, walk.indirect_calls, walk.unresolved)
    }

    /// One function's calls: its blocks from the entry, depth first, a
    /// block's successors left out once it runs a guard.
    fn function_edges(
        &self,
        function: &Function<'_>,
        entry_guarded: &HashSet<usize>,
        walk: &mut Walk<'_>,
    ) -> Vec<(usize, String)> {
        let mut out = Callees::default();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut queue: Vec<&str> = function
            .blocks
            .first()
            .map(|(label, _)| *label)
            .into_iter()
            .collect();
        while let Some(label) = queue.pop() {
            if !seen.insert(label) {
                continue;
            }
            let lines = function.block(label).unwrap_or_default();
            let mut loc = "?".to_string();
            let guarded = lines.iter().any(|line| {
                if self.guard_line(line, entry_guarded) {
                    return true;
                }
                if let Some(caps) = DBG.captures(line) {
                    loc = self.locations.file_line(&caps[1]);
                }
                self.line_calls(function, line, &loc, walk, &mut out);
                false
            });
            if !guarded {
                queue.extend(
                    lines
                        .iter()
                        .flat_map(|line| LABEL.captures_iter(line))
                        .filter_map(|caps| caps.get(1).map(|m| m.as_str()))
                        .filter(|label| function.has_block(label)),
                );
            }
        }
        out.calls
    }

    /// The calls of one line into `out` (each callee once, at its first
    /// call).
    fn line_calls(
        &self,
        function: &Function<'_>,
        line: &str,
        loc: &str,
        walk: &mut Walk<'_>,
        out: &mut Callees,
    ) {
        let mut add = |callee: &str, at: String| {
            if let Some(&i) = self.index.get(callee)
                && out.seen.insert(i)
            {
                out.calls.push((i, at));
            }
        };
        for caps in CALL.captures_iter(line) {
            if let Some(callee) = caps.get(1) {
                add(unquote(callee.as_str()), loc.to_string());
                continue;
            }
            let Some(signature) = indirect_signature(line, &caps) else {
                continue;
            };
            walk.indirect_calls += 1;
            let targets: Vec<usize> = walk
                .taken
                .iter()
                .filter(|(_, s)| **s == signature)
                .map(|(i, _)| *i)
                .collect();
            if targets.is_empty() {
                walk.unresolved
                    .push(format!("{}  {loc}", self.shown(&function.name)));
            }
            for target in targets {
                add(
                    &self.parsed.functions[target].name,
                    format!("{loc} (indirect)"),
                );
            }
        }
    }

    /// The cycles with a function of the crate, one per set of names (a
    /// generic function's monomorphized copies count as instances), each
    /// with a shortest witness path.
    fn cycles(&self, edges: &Edges, crate_name: &str) -> Vec<Cycle> {
        let functions = &self.parsed.functions;
        let ours = |i: usize| {
            let name = &functions[i].name;
            let shown = self.names.get(name).map_or(name.as_str(), String::as_str);
            shown.starts_with(crate_name)
                || shown.contains(&format!("<{crate_name}::"))
                || shown.contains(&format!(" {crate_name}::"))
        };
        let mut cycles: Vec<Cycle> = Vec::new();
        let mut by_key: HashMap<Vec<String>, usize> = HashMap::new();
        for component in components(edges) {
            if !component.iter().any(|&f| ours(f)) {
                continue;
            }
            let mut key: Vec<String> = component
                .iter()
                .map(|&f| self.shown(&functions[f].name))
                .collect();
            key.sort();
            key.dedup();
            if let Some(&at) = by_key.get(&key) {
                cycles[at].instances += 1;
                continue;
            }
            let members: HashSet<usize> = component.iter().copied().collect();
            let calls = witness(edges, &members, component[0])
                .windows(2)
                .map(|pair| CycleCall {
                    caller: self.shown(&functions[pair[0]].name),
                    callee: self.shown(&functions[pair[1]].name),
                    location: edges[pair[0]]
                        .iter()
                        .find(|(to, _)| *to == pair[1])
                        .map(|(_, loc)| loc.clone())
                        .unwrap_or_default(),
                })
                .collect();
            by_key.insert(key.clone(), cycles.len());
            cycles.push(Cycle {
                functions: key,
                calls,
                instances: 1,
            });
        }
        cycles
    }
}

/// The LLVM type of an indirect call (`caps` matched [`CALL`] with a
/// pointer callee); `None` for inline assembly.
fn indirect_signature(line: &str, caps: &regex::Captures<'_>) -> Option<Signature> {
    let pointer = caps.get(2)?;
    if line[..pointer.start()].contains("asm ") {
        return None;
    }
    let whole = caps.get(0)?;
    let before = &line[whole.start()..pointer.start()];
    let ret = ATTRS
        .replace_all(&CALL_KEYWORD.replace(before, ""), "")
        .replace(' ', "");
    Some((ret, types(paren_body(line, whole.end() - 1))))
}

/// The strongly connected components with a cycle (Kosaraju), each in the
/// order its reverse walk reached it.
fn components(edges: &[Vec<(usize, String)>]) -> Vec<Vec<usize>> {
    let mut order = Vec::with_capacity(edges.len());
    let mut seen = vec![false; edges.len()];
    for start in 0..edges.len() {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        while let Some((node, next)) = stack.last_mut() {
            let node = *node;
            match edges[node][*next..].iter().position(|(to, _)| !seen[*to]) {
                Some(offset) => {
                    let to = edges[node][*next + offset].0;
                    *next += offset + 1;
                    seen[to] = true;
                    stack.push((to, 0));
                }
                None => {
                    stack.pop();
                    order.push(node);
                }
            }
        }
    }
    let mut reverse: Vec<Vec<usize>> = vec![Vec::new(); edges.len()];
    for (from, out) in edges.iter().enumerate() {
        for (to, _) in out {
            reverse[*to].push(from);
        }
    }
    let mut assigned = vec![false; edges.len()];
    let mut found = Vec::new();
    for &start in order.iter().rev() {
        if assigned[start] {
            continue;
        }
        assigned[start] = true;
        let mut component = Vec::new();
        let mut stack = vec![start];
        while let Some(node) = stack.pop() {
            component.push(node);
            for &prev in &reverse[node] {
                if !assigned[prev] {
                    assigned[prev] = true;
                    stack.push(prev);
                }
            }
        }
        if component.len() > 1 || edges[start].iter().any(|(to, _)| *to == start) {
            found.push(component);
        }
    }
    found
}

/// A shortest path from `start` around the cycle back to `start`.
fn witness(edges: &[Vec<(usize, String)>], members: &HashSet<usize>, start: usize) -> Vec<usize> {
    let mut prev: HashMap<usize, Option<usize>> = HashMap::from([(start, None)]);
    let mut queue = vec![start];
    let mut at = 0;
    while at < queue.len() {
        let node = queue[at];
        at += 1;
        for (next, _) in &edges[node] {
            if *next == start {
                let mut path = vec![node];
                while let Some(&Some(before)) = prev.get(path.last().expect("non-empty")) {
                    path.push(before);
                }
                path.reverse();
                path.push(start);
                return path;
            }
            if members.contains(next) && !prev.contains_key(next) {
                prev.insert(*next, Some(node));
                queue.push(*next);
            }
        }
    }
    vec![start]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names_keep_the_self_type_and_drop_generics() {
        assert_eq!(short("<foo::Bar<T> as core::fmt::Debug>::fmt"), "Bar::fmt");
        assert_eq!(short("foo::walk<u8>::h0123"), "foo::walk::h0123");
        assert_eq!(short("alloc::vec::Vec<T>::"), "alloc::vec::Vec");
    }

    #[test]
    fn types_drop_attributes_and_names() {
        assert_eq!(
            types("ptr noalias noundef align 8 %self, i32 noundef %n, { i64, i64 } %pair"),
            ["ptr", "i32", "{"]
        );
        let call = "call void %f(ptr (i8) %x) #3";
        assert_eq!(paren_body(call, call.find('(').unwrap()), "ptr (i8) %x");
    }

    fn graph(edges: &[&[usize]]) -> Vec<Vec<(usize, String)>> {
        edges
            .iter()
            .map(|out| out.iter().map(|&to| (to, String::new())).collect())
            .collect()
    }

    #[test]
    fn components_find_cycles_and_self_loops_only() {
        // 0 -> 1 -> 2 -> 0, 3 -> 3, 4 -> 0
        let edges = graph(&[&[1], &[2], &[0], &[3], &[0]]);
        let mut found: Vec<Vec<usize>> = components(&edges)
            .into_iter()
            .map(|mut c| {
                c.sort();
                c
            })
            .collect();
        found.sort();
        assert_eq!(found, vec![vec![0, 1, 2], vec![3]]);
        let members = HashSet::from([0, 1, 2]);
        assert_eq!(witness(&edges, &members, 1), vec![1, 2, 0, 1]);
    }

    #[test]
    fn calls_on_unguarded_paths_make_cycles() {
        let ir = r#"define void @walk(ptr %n) !dbg !3 {
start:
  %c = icmp eq ptr %n, null
  br i1 %c, label %done, label %go
go:
  call void @check_stack(), !dbg !10
  call void @walk(ptr %n), !dbg !11
  br label %done
done:
  call void @spin(), !dbg !12
  ret void
}
define void @spin() !dbg !4 {
start:
  call void @spin(), !dbg !13
  ret void
}
declare void @check_stack()
!1 = !DIFile(filename: "src/lib.rs", directory: "/w")
!3 = distinct !DISubprogram(name: "walk", scope: !1, file: !1, line: 1)
!4 = distinct !DISubprogram(name: "spin", scope: !1, file: !1, line: 9)
!10 = !DILocation(line: 4, column: 5, scope: !3)
!11 = !DILocation(line: 5, column: 5, scope: !3)
!12 = !DILocation(line: 6, column: 5, scope: !3)
!13 = !DILocation(line: 10, column: 5, scope: !4)
"#;
        if Command::new("llvm-cxxfilt")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: no llvm-cxxfilt");
            return;
        }
        let guarded = analyze(ir, "walk", &["check_stack".to_string()]).unwrap();
        assert!(guarded.cycles.is_empty(), "{:?}", guarded.cycles);
        let open = analyze(ir, "walk", &[]).unwrap();
        assert_eq!(open.cycles.len(), 1);
        assert_eq!(
            open.cycles[0].calls,
            [CycleCall {
                caller: "walk".into(),
                callee: "walk".into(),
                location: "/w/src/lib.rs:5".into(),
            }]
        );
    }
}
