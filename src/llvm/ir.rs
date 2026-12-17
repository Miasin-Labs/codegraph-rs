//! LLVM IR read as source facts: one function's raw control-flow graph (a block per
//! basic block, its calls as steps, its lines from the debug locations), and for the LLVM layer
//! every function a module defines with the calls it makes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use super::compile::resolve;
use super::{LlvmError, Selector, demangle, demangle_swift};
use crate::flow::{Block, BlockId, Edge, FlowGraph};
#[cfg(test)]
use crate::utils::lexical_resolve;

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid regex")
}

static DILOCATION: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^!(\d+) = (?:distinct )?!DILocation\(line: (\d+), column: (\d+)"));
static INLINED_AT: LazyLock<Regex> = LazyLock::new(|| regex(r"inlinedAt: !(\d+)"));
static SUBPROGRAM: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^!(\d+) = (?:distinct )?!DISubprogram\("));
static SUBPROGRAM_LINE: LazyLock<Regex> = LazyLock::new(|| regex(r"[(,] line: (\d+)"));
static SUBPROGRAM_FILE: LazyLock<Regex> = LazyLock::new(|| regex(r"[(,] file: !(\d+)"));
static DIFILE: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"^!(\d+) = (?:distinct )?!DIFile\(filename: "([^"]*)", directory: "([^"]*)""#)
});
static DEFINE_NAME: LazyLock<Regex> = LazyLock::new(|| regex(r#"@"?([\w.$]+)"?\("#));
static LABEL: LazyLock<Regex> = LazyLock::new(|| regex(r"^([\w.\-$]+):(?:\s|$)"));
static DBG: LazyLock<Regex> = LazyLock::new(|| regex(r"!dbg !(\d+)"));
/// A `call`/`invoke` instruction up to its return type.
static CALL_HEAD: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^(?:%\S+ = )?(?:(?:tail|musttail|notail) )?(?:call|invoke) "));
/// The called value: the first `@symbol(` or `%register(` (a return type is never followed by
/// `(`; a varargs call's function type `(ptr, ...)` has no name in front).
static CALLEE: LazyLock<Regex> = LazyLock::new(|| regex(r#"([@%])(?:"([^"]*)"|([\w.$\-]+))\("#));
static TARGET: LazyLock<Regex> = LazyLock::new(|| regex(r"label %([\w.\-$]+)"));
static ABI_TAG: LazyLock<Regex> = LazyLock::new(|| regex(r"\[abi:[^\]]*\]"));
static CASE: LazyLock<Regex> = LazyLock::new(|| regex(r"i\d+ (-?\d+), label %([\w.\-$]+)"));
static CASE_LINE: LazyLock<Regex> = LazyLock::new(|| regex(r"^i\d+ -?\d+, label %"));
static INVOKE_TARGETS: LazyLock<Regex> =
    LazyLock::new(|| regex(r"to label %([\w.\-$]+) unwind label %([\w.\-$]+)"));

/// A function symbol passed as a `ptr` argument.
static SYMBOL_ARG: LazyLock<Regex> = LazyLock::new(|| regex(r#"ptr @(?:"([^"]+)"|([\w$]+))"#));

/// Exception-handling plumbing the source never spells out.
const EH_PLUMBING: &[&str] = &[
    "__cxa_begin_catch",
    "__cxa_end_catch",
    "__cxa_rethrow",
    "__cxa_free_exception",
];

/// Demangled Swift callees that are code generation, not source (beside the `swift_*` runtime).
const SWIFT_PLUMBING: &[&str] = &[
    "type metadata accessor for ",
    "lazy protocol witness table accessor ",
    "outlined ",
    "default argument ",
    "one-time initialization ",
    "_allocateUninitializedArray",
    "_finalizeUninitializedArray",
    "String.init(_builtinStringLiteral:",
    "Array._endMutation()",
];

/// The label of a Swift runtime trap (overflow, a failed check): `llvm.trap`, no message.
const SWIFT_TRAP: &str = "runtime trap";

/// What a `call` or `invoke` instruction runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Callee<'a> {
    /// A function, by its symbol.
    Direct(&'a str),
    /// A pointer in a register: a function pointer or a virtual slot.
    Indirect,
}

/// What the instruction `instr` (trimmed) calls; `None` when it is no call, calls inline
/// assembly, or calls an `llvm.*` intrinsic or exception-handling plumbing.
pub fn callee(instr: &str) -> Option<Callee<'_>> {
    let head = CALL_HEAD.find(instr)?;
    let rest = &instr[head.end()..];
    let caps = CALLEE.captures(rest)?;
    let before = &rest[..caps.get(0)?.start()];
    if before.split_whitespace().any(|word| word == "asm") {
        return None;
    }
    if &caps[1] == "%" {
        return Some(Callee::Indirect);
    }
    let symbol = caps.get(2).or(caps.get(3))?.as_str();
    let plumbing = symbol.starts_with("llvm.") || EH_PLUMBING.contains(&symbol);
    (!plumbing).then_some(Callee::Direct(symbol))
}

/// What a Swift `await` (an `llvm.coro.suspend.async` of IR before LLVM's passes) runs: the
/// first function among its arguments that is neither runtime context plumbing nor the
/// dispatch thunk (a `….N` piece of the caller). `None` for a hop between executors, which
/// names no function.
fn awaited(instr: &str) -> Option<&str> {
    let at = instr.find("@llvm.coro.suspend.async")?;
    SYMBOL_ARG
        .captures_iter(&instr[at..])
        .filter_map(|caps| caps.get(1).or(caps.get(2)))
        .map(|symbol| symbol.as_str())
        .find(|symbol| !symbol.starts_with("__swift_") && !symbol.contains('.'))
}

/// Whether a Swift block's conditional branch is a `try`: the block calls a function that can
/// throw (its error register passed `swifterror`) and the branch tests that register for an
/// error (`icmp ne ptr %e, null`).
fn tests_swift_error(before: &[&str], terminator: &str) -> bool {
    let Some(tested) = terminator
        .strip_prefix("br i1 ")
        .and_then(|rest| rest.split(',').next())
    else {
        return false;
    };
    let compare = format!("{tested} = icmp ne ptr ");
    before
        .iter()
        .any(|instr| instr.starts_with(&compare) && instr.contains(", null"))
        && before
            .iter()
            .any(|instr| callee(instr).is_some() && instr.contains(" swifterror "))
}

/// One call a function makes: where (its outermost source position: code inlined into the
/// function counts at its call site) and what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrCall {
    pub line: u32,
    pub col: u32,
    /// The symbol called; `None` through a register (`indirect`).
    pub callee: Option<String>,
}

/// A function a module defines.
#[derive(Debug, Clone, Copy)]
pub struct Define<'a> {
    /// The `define` line's index in the IR.
    begin: usize,
    pub symbol: &'a str,
    /// `internal` or `private` linkage: another module's function of the same symbol is another
    /// function (a `static` helper, an anonymous namespace).
    pub internal: bool,
}

/// A module's IR by line, its debug metadata and its functions.
pub struct Module<'a> {
    ir: Vec<&'a str>,
    meta: Metadata<'a>,
    pub defines: Vec<Define<'a>>,
}

impl<'a> Module<'a> {
    pub fn read(ir: &'a str) -> Module<'a> {
        let ir: Vec<&str> = ir.lines().collect();
        let meta = Metadata::read(&ir);
        let defines = ir
            .iter()
            .enumerate()
            .filter(|(_, line)| line.starts_with("define "))
            .filter_map(|(begin, line)| {
                let symbol = DEFINE_NAME.captures(line)?.get(1)?;
                let internal = line[..symbol.start()]
                    .split_whitespace()
                    .any(|word| word == "internal" || word == "private");
                Some(Define {
                    begin,
                    symbol: symbol.as_str(),
                    internal,
                })
            })
            .collect();
        Module { ir, meta, defines }
    }

    fn body(&self, define: &Define<'_>) -> &[&'a str] {
        body_of(&self.ir, define.begin)
    }

    /// A define's `DISubprogram`: its first line and its `DIFile` id.
    fn subprogram(&self, define: &Define<'_>) -> Option<(u32, &'a str)> {
        let id = DBG.captures(self.ir[define.begin])?.get(1)?.as_str();
        self.meta.subprograms.get(id).copied()
    }

    /// A define's source file (its `DIFile` against its directory, symlinks resolved) and
    /// first line; `files` caches the resolved files by id.
    pub fn origin(
        &self,
        define: &Define<'_>,
        files: &mut HashMap<&'a str, PathBuf>,
    ) -> Option<(PathBuf, u32)> {
        let (line, file_id) = self.subprogram(define)?;
        if let Some(path) = files.get(file_id) {
            return Some((path.clone(), line));
        }
        let (name, dir) = self.meta.files.get(file_id)?;
        let path = resolve(Path::new(dir), name);
        files.insert(file_id, path.clone());
        Some((path, line))
    }

    /// The last source line a define's instructions carry.
    pub fn last_line(&self, define: &Define<'_>) -> Option<u32> {
        self.body(define)
            .iter()
            .filter_map(|instr| self.meta.location_of(instr))
            .map(|&(line, _)| line)
            .max()
    }

    /// The symbols a define calls directly (a Swift `await` included).
    pub fn callees(&self, define: &Define<'_>) -> Vec<&'a str> {
        self.body(define)
            .iter()
            .filter_map(|instr| match callee(instr.trim()) {
                Some(Callee::Direct(symbol)) => Some(symbol),
                _ => awaited(instr),
            })
            .collect()
    }

    /// Every call a define makes outside its cleanup blocks (`graph`, its raw graph, marks
    /// them), in order; a call with no debug location of its own counts at `fallback_line`.
    pub fn calls(&self, define: &Define<'_>, graph: &FlowGraph, fallback_line: u32) -> Vec<IrCall> {
        let (order, text) = basic_blocks(self.body(define));
        let mut calls = Vec::new();
        for (index, label) in order.iter().enumerate() {
            if graph.blocks.get(index).is_some_and(|block| block.cleanup) {
                continue;
            }
            let instrs = &text[label];
            for (k, instr) in instrs.iter().enumerate() {
                let Some(callee) = callee(instr) else {
                    continue;
                };
                // An invoke's location is on its `to label … unwind label …` line.
                let location = self.meta.location_of(instr).or_else(|| {
                    instrs
                        .get(k + 1)
                        .filter(|next| next.starts_with("to label"))
                        .and_then(|next| self.meta.location_of(next))
                });
                let (line, col) = location.copied().unwrap_or((fallback_line, 0));
                calls.push(IrCall {
                    line,
                    col,
                    callee: match callee {
                        Callee::Direct(symbol) => Some(symbol.to_string()),
                        Callee::Indirect => None,
                    },
                });
            }
        }
        calls
    }

    /// The raw graph of a define of `file` (absolute); `readable` holds the demangled names of
    /// the define and its callees.
    pub fn graph(
        &self,
        define: &Define<'_>,
        readable: &HashMap<String, String>,
        file: &Path,
    ) -> FlowGraph {
        let (order, text) = basic_blocks(self.body(define));
        let swift = is_swift_symbol(define.symbol);
        let builder = Builder {
            meta: &self.meta,
            readable,
            swift,
            ids: order
                .iter()
                .enumerate()
                .map(|(n, label)| (*label, n as BlockId))
                .collect(),
            exit: order.len() as BlockId,
        };
        let mut blocks: Vec<Block> = order
            .iter()
            .map(|label| builder.block(builder.ids[label], &text[label]))
            .collect();
        blocks.push(Block {
            id: builder.exit,
            kind: "exit".to_string(),
            label: "exit".to_string(),
            ..Block::default()
        });
        mark_cleanup(&mut blocks, builder.exit);
        if swift {
            mark_traps(&mut blocks);
        }
        let first_line = blocks
            .iter()
            .filter_map(|block| block.lines.map(|lines| lines[0]))
            .min()
            .unwrap_or(0);
        FlowGraph {
            function: builder.shown(define.symbol),
            file: file.display().to_string(),
            line: first_line,
            entry: 0,
            blocks,
            source: "LLVM IR -O0".to_string(),
            negation_folded: false,
            dataflow: None,
            merged_into: std::collections::BTreeMap::new(),
            calls: Vec::new(),
            facts: 0,
        }
    }
}

/// The raw graph of the function `target` selects in `ir`, the IR of
/// `file` (absolute, symlinks resolved).
pub fn graph_from_ir(ir: &str, file: &Path, target: &Selector) -> Result<FlowGraph, LlvmError> {
    let module = Module::read(ir);
    let (define, mut readable) = select(&module, file, target)?;
    let called: Vec<&str> = module
        .callees(&define)
        .into_iter()
        .filter(|name| !readable.contains_key(*name))
        .collect();
    readable.extend(demangle_symbols(called.into_iter())?);
    Ok(module.graph(&define, &readable, file))
}

/// The raw graph of the Swift function `target` selects in `ir`, the IR of `file` (absolute,
/// symlinks resolved). Only a function whose debug info places it in `file` counts (not the
/// stdlib code and thunks the module also defines); overloads one name fits are
/// [`LlvmError::Ambiguous`], each with its line.
pub fn swift_graph_from_ir(
    ir: &str,
    file: &Path,
    target: &Selector,
) -> Result<FlowGraph, LlvmError> {
    let module = Module::read(ir);
    let (define, mut readable) = match target {
        Selector::Name(wanted) => {
            let mut files = HashMap::new();
            // A symbol with a `.` suffix is a piece LLVM split off a function.
            let ours: Vec<(Define<'_>, u32)> = module
                .defines
                .iter()
                .filter(|define| !define.symbol.contains('.'))
                .filter_map(|define| {
                    let (path, line) = module.origin(define, &mut files)?;
                    (path == file && line > 0).then_some((*define, line))
                })
                .collect();
            let readable = demangle_symbols(ours.iter().map(|(define, _)| define.symbol))?;
            let shown = |symbol: &str| readable.get(symbol).map(String::as_str);
            let found: Vec<&(Define<'_>, u32)> = ours
                .iter()
                .filter(|(define, _)| name_matches(define.symbol, shown(define.symbol), wanted))
                .collect();
            let define = match found.as_slice() {
                [] => return Err(no_function(target, file)),
                [(define, _)] => *define,
                several => {
                    return Err(LlvmError::Ambiguous(
                        several
                            .iter()
                            .map(|(define, line)| {
                                let name = shown(define.symbol).unwrap_or(define.symbol);
                                format!("{name} (line {line})")
                            })
                            .collect(),
                    ));
                }
            };
            (define, readable)
        }
        Selector::Line(line) => {
            let Some(define) = function_at(&module, file, *line) else {
                return Err(no_function(target, file));
            };
            (define, demangle_symbols([define.symbol].into_iter())?)
        }
    };
    let called: Vec<&str> = module
        .callees(&define)
        .into_iter()
        .filter(|name| !readable.contains_key(*name))
        .collect();
    readable.extend(demangle_symbols(called.into_iter())?);
    Ok(module.graph(&define, &readable, file))
}

/// Whether the function `symbol` (demangled `shown`, for C++) is the one `wanted` names: its
/// demangled name without parameters and `[abi:…]` tags (`f[abi:cxx11]`, a function returning
/// `std::string`, is `f`) is `wanted` or ends in `::wanted`, or its symbol is `wanted`.
pub fn name_matches(symbol: &str, shown: Option<&str>, wanted: &str) -> bool {
    if is_swift_symbol(symbol) {
        return swift_name_matches(symbol, shown, wanted);
    }
    let shown = without_params(shown.unwrap_or(symbol));
    let shown = ABI_TAG.replace_all(shown, "");
    shown == wanted || shown.ends_with(&format!("::{wanted}")) || symbol == wanted
}

/// The define `target` selects, with the demangled names of the functions defined (all of them
/// for a name, the chosen one for a line).
fn select<'a>(
    module: &Module<'a>,
    file: &Path,
    target: &Selector,
) -> Result<(Define<'a>, HashMap<String, String>), LlvmError> {
    match target {
        Selector::Name(wanted) => {
            let readable = demangle_symbols(module.defines.iter().map(|define| define.symbol))?;
            let Some(define) = module.defines.iter().find(|define| {
                name_matches(
                    define.symbol,
                    readable.get(define.symbol).map(String::as_str),
                    wanted,
                )
            }) else {
                return Err(no_function(target, file));
            };
            Ok((*define, readable))
        }
        Selector::Line(line) => {
            let Some(define) = function_at(module, file, *line) else {
                return Err(no_function(target, file));
            };
            Ok((define, demangle_symbols([define.symbol].into_iter())?))
        }
    }
}

/// The body's basic blocks in order, each with its instruction lines
/// (trimmed, no comments).
fn basic_blocks<'a>(body: &[&'a str]) -> (Vec<&'a str>, HashMap<&'a str, Vec<&'a str>>) {
    let mut order: Vec<&str> = Vec::new();
    let mut text: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut current = "entry";
    for line in body {
        if let Some(label) = LABEL.captures(line).and_then(|caps| caps.get(1)) {
            current = label.as_str();
            continue;
        }
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.starts_with(';') {
            text.entry(current)
                .or_insert_with(|| {
                    order.push(current);
                    Vec::new()
                })
                .push(trimmed);
        }
    }
    (order, text)
}

/// How a block ends: kind, label and successors.
type Ending = (&'static str, String, Vec<Edge>);

/// What turns one function's blocks into graph blocks.
struct Builder<'m, 'a> {
    meta: &'m Metadata<'a>,
    readable: &'m HashMap<String, String>,
    /// A Swift function: its runtime calls are plumbing, its `try`s branch on the error register.
    swift: bool,
    ids: HashMap<&'a str, BlockId>,
    exit: BlockId,
}

impl Builder<'_, '_> {
    /// A function's name as the source spells it.
    fn shown(&self, name: &str) -> String {
        without_params(self.readable.get(name).map_or(name, String::as_str)).to_string()
    }

    /// A call Swift's code generation adds and the source never spells: the runtime's reference
    /// counting, exclusivity and allocation, type metadata, outlined copies, literal buffers.
    fn swift_plumbing(&self, symbol: &str) -> bool {
        symbol.starts_with("swift_")
            || symbol.starts_with("__swift_")
            || self.readable.get(symbol).is_some_and(|name| {
                SWIFT_PLUMBING.iter().any(|prefix| name.starts_with(prefix))
                    || name.ends_with(".unsafeMutableAddressor")
            })
    }

    fn edge(&self, label: &str, edge: &str) -> Option<Edge> {
        self.ids.get(label).map(|&id| Block::edge(id, edge))
    }

    fn block(&self, id: BlockId, instrs: &[&str]) -> Block {
        let mut lines_seen = Vec::new();
        let mut steps = Vec::new();
        let mut noreturn: Option<String> = None;
        let (mut throws, mut traps, mut async_return) = (false, false, false);
        for (k, instr) in instrs.iter().enumerate() {
            if let Some(&(line, _)) = self.meta.location_of(instr) {
                lines_seen.push(line);
            }
            if self.swift {
                traps |= instr.contains("@llvm.trap()");
                async_return |= instr.contains("@llvm.coro.end.async(");
                if let Some(symbol) = awaited(instr) {
                    steps.push(format!("await {}(..)", self.shown(symbol)));
                    continue;
                }
            }
            let callee = match callee(instr) {
                Some(Callee::Direct(symbol)) => symbol,
                Some(Callee::Indirect) => {
                    steps.push("call (indirect)(..)".to_string());
                    continue;
                }
                None => continue,
            };
            if self.swift && self.swift_plumbing(callee) {
                throws |= callee == "swift_willThrow";
                continue;
            }
            let callee = self.shown(callee);
            steps.push(format!("call {callee}(..)"));
            if instrs
                .get(k + 1)
                .is_some_and(|next| next.starts_with("unreachable"))
            {
                noreturn = Some(callee);
            }
        }
        // A terminator can span lines: a switch's cases and closing `]`, an
        // invoke's `to label … unwind label …`.
        let mut start = instrs.len() - 1;
        while start > 0 && is_continuation(instrs[start]) {
            start -= 1;
        }
        let terminator = instrs[start..].join(" ");
        // An async function returns by ending its coroutine.
        let async_return = async_return && terminator.starts_with("unreachable");
        let (kind, label, succ) = match &noreturn {
            Some(callee) if terminator.starts_with("unreachable") => {
                let call = format!("call {callee}(..)");
                steps.retain(|step| *step != call);
                (
                    "raise",
                    format!("{callee} never returns"),
                    vec![Block::edge(self.exit, "never returns")],
                )
            }
            _ if throws && (async_return || terminator.starts_with("ret")) => (
                "raise",
                "throw".to_string(),
                vec![Block::edge(self.exit, "throw")],
            ),
            _ if async_return => (
                "return",
                "return".to_string(),
                vec![Block::edge(self.exit, "return")],
            ),
            _ if traps && terminator.starts_with("unreachable") => (
                "raise",
                SWIFT_TRAP.to_string(),
                vec![Block::edge(self.exit, "trap")],
            ),
            _ if self.swift && tests_swift_error(&instrs[..start], &terminator) => {
                // `br i1 %error, label %thrown, label %ok`
                let targets: Vec<&str> = TARGET
                    .captures_iter(&terminator)
                    .filter_map(|caps| caps.get(1).map(|m| m.as_str()))
                    .collect();
                let succ = [(targets.get(1), ""), (targets.first(), "exception")]
                    .into_iter()
                    .filter_map(|(label, edge)| self.edge(label?, edge))
                    .collect();
                ("call", String::new(), succ)
            }
            _ => self.ending(&terminator),
        };
        let test = (kind == "switch" && terminator.starts_with("br i1"))
            .then(|| self.tested_operand(&terminator, &instrs[..start]))
            .flatten();
        Block {
            id,
            lines: lines_seen
                .iter()
                .min()
                .zip(lines_seen.iter().max())
                .map(|(&first, &last)| [first, last]),
            kind: kind.to_string(),
            label,
            succ,
            test: test.map(|(line, column)| [line, column, line, 0]),
            steps,
            ..Block::default()
        }
    }

    /// Where a conditional branch's tested operand starts: the leftmost
    /// instruction on the branch's line (the block holds that operand's
    /// loads and compare). Not the branch itself: in a macro it carries the
    /// macro body's column, while the operand's instructions carry the
    /// argument's spelled column.
    fn tested_operand(&self, branch: &str, before: &[&str]) -> Option<(u32, u32)> {
        let &(line, column) = self.meta.location_of(branch)?;
        let leftmost = before
            .iter()
            .filter_map(|instr| self.meta.location_of(instr))
            .filter(|(l, _)| *l == line)
            .map(|&(_, c)| c)
            .min();
        Some((line, leftmost.unwrap_or(column)))
    }

    /// The kind, label and successors of a block ending in `terminator`
    /// (a call that never returns is decided by the caller).
    fn ending(&self, terminator: &str) -> Ending {
        let targets = || {
            TARGET
                .captures_iter(terminator)
                .filter_map(|caps| caps.get(1).map(|m| m.as_str()))
        };
        let constant = match terminator.split([' ', ',']).nth(2) {
            Some("true") => Some(0),
            Some("false") => Some(1),
            _ => None,
        };
        if let Some(taken) = constant.filter(|_| terminator.starts_with("br i1")) {
            let succ = targets()
                .nth(taken)
                .and_then(|label| self.edge(label, ""))
                .into_iter()
                .collect();
            ("goto", String::new(), succ)
        } else if terminator.starts_with("br i1") {
            let succ = targets()
                .zip(["true", "false"])
                .filter_map(|(label, edge)| self.edge(label, edge))
                .collect();
            ("switch", String::new(), succ)
        } else if terminator.starts_with("br ") {
            let succ = targets()
                .next()
                .and_then(|label| self.edge(label, ""))
                .into_iter()
                .collect();
            ("goto", String::new(), succ)
        } else if terminator.starts_with("switch ") {
            let mut succ: Vec<Edge> = CASE
                .captures_iter(terminator)
                .filter_map(|caps| self.edge(caps.get(2)?.as_str(), &format!("case {}", &caps[1])))
                .collect();
            succ.extend(
                targets()
                    .next()
                    .and_then(|label| self.edge(label, "default")),
            );
            ("switch", String::new(), succ)
        } else if terminator.starts_with("ret") {
            let succ = vec![Block::edge(self.exit, "return")];
            ("return", "return".to_string(), succ)
        } else if terminator.starts_with("unreachable") {
            ("unreachable", "unreachable".to_string(), Vec::new())
        } else if let Some(caps) = INVOKE_TARGETS
            .captures(terminator)
            .filter(|_| terminator.contains("invoke"))
        {
            let succ = [(&caps[1], ""), (&caps[2], "exception")]
                .into_iter()
                .filter_map(|(label, edge)| self.edge(label, edge))
                .collect();
            ("call", String::new(), succ)
        } else if terminator.starts_with("resume") {
            let succ = vec![Block::edge(self.exit, "throw")];
            ("raise", "rethrow".to_string(), succ)
        } else {
            let first = terminator.split_whitespace().next().unwrap_or("");
            ("goto", first.to_string(), Vec::new())
        }
    }
}

fn no_function(target: &Selector, file: &Path) -> LlvmError {
    LlvmError::NoFunction(format!(
        "no function {target} in the LLVM IR of {} (inlined away, unused static, or misspelled)",
        file.display()
    ))
}

/// The lines between a `define … {` at `begin` and its closing `}`.
fn body_of<'b, 'a>(ir: &'b [&'a str], begin: usize) -> &'b [&'a str] {
    let end = ir[begin..]
        .iter()
        .position(|line| *line == "}")
        .map_or(ir.len(), |offset| begin + offset);
    &ir[begin + 1..end]
}

/// A line that continues the instruction above it.
fn is_continuation(line: &str) -> bool {
    line.starts_with(']') || line.starts_with("to label") || CASE_LINE.is_match(line)
}

/// A demangled name without its own parameter list and qualifiers
/// (`ns::f(int) const` → `ns::f`). Only the last list goes: a lambda of `f`
/// is `ns::f()::$_0::operator()`, not `ns::f`, and `(anonymous namespace)`
/// stays part of the name.
fn without_params(shown: &str) -> &str {
    let mut end = shown.trim_end();
    loop {
        let before = end;
        for qualifier in ["const", "volatile", "noexcept"] {
            if let Some(rest) = end.strip_suffix(qualifier)
                && (rest.ends_with(' ') || rest.ends_with(')'))
            {
                end = rest.trim_end();
            }
        }
        end = end.trim_end_matches('&').trim_end();
        if end == before {
            break;
        }
    }
    if !end.ends_with(')') {
        return shown;
    }
    let mut depth = 0;
    for (at, c) in end.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' => {
                depth -= 1;
                if depth == 0 {
                    return &end[..at];
                }
            }
            _ => {}
        }
    }
    shown
}

/// The demangled form of the C++ (`_Z…`) and Swift (`$s…`) names among `names`; a Swift name
/// reads as [`swift_shown`] makes it.
pub(super) fn demangle_symbols<'a>(
    names: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, String>, LlvmError> {
    let (mut cpp, mut swift): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
    for name in names {
        if name.starts_with("_Z") {
            cpp.push(name);
        } else if is_swift_symbol(name) {
            swift.push(name);
        }
    }
    for list in [&mut cpp, &mut swift] {
        list.sort_unstable();
        list.dedup();
    }
    let mut shown = demangle(&cpp)?;
    shown.extend(
        demangle_swift(&swift)?
            .into_iter()
            .map(|(symbol, name)| (symbol, swift_shown(&name))),
    );
    Ok(shown)
}

/// A Swift-mangled symbol (`$s…`, `_$s…`; `$S` before Swift 5).
pub(super) fn is_swift_symbol(symbol: &str) -> bool {
    let symbol = symbol.strip_prefix('_').unwrap_or(symbol);
    symbol.starts_with("$s") || symbol.starts_with("$S")
}

/// A simplified Swift name as the source spells it: no `static`, a protocol requirement's
/// dispatch thunk as the requirement, no generic clauses (`Array<A>.total()` →
/// `Array.total()`). An operator's `<` stays (`V.< infix(_:_:)`).
fn swift_shown(simplified: &str) -> String {
    let text = simplified
        .strip_prefix("dispatch thunk of ")
        .unwrap_or(simplified);
    let text = text.strip_prefix("static ").unwrap_or(text);
    let mut shown = String::with_capacity(text.len());
    let mut depth = 0usize;
    for (at, c) in text.char_indices() {
        let opens_generics = c == '<'
            && text[at..].contains('>')
            && shown
                .chars()
                .next_back()
                .is_some_and(|before| before.is_alphanumeric() || before == '_' || before == ' ');
        match c {
            '<' if depth > 0 || opens_generics => depth += 1,
            '>' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            _ => shown.push(c),
        }
    }
    shown
}

/// Whether the Swift function `symbol` (shown as [`swift_shown`] makes it) is the one `wanted`
/// names: its name with or without its argument labels is `wanted` or ends in `.wanted`
/// (`sum`, `Point.sum`, `f(_:)`; `Point::sum` reads as `Point.sum`), or its symbol is `wanted`.
/// What has no name of its own (`closure #1 in f(_:)`, `$defer #1 () in f()`, `default argument
/// 1 of f(_:)`) matches only when spelled whole.
fn swift_name_matches(symbol: &str, shown: Option<&str>, wanted: &str) -> bool {
    let wanted = wanted.replace("::", ".");
    let full = shown.unwrap_or(symbol);
    let bare = without_params(full);
    if symbol == wanted || full == wanted || bare == wanted {
        return true;
    }
    let dotted = format!(".{wanted}");
    !bare.contains(' ') && (full.ends_with(&dotted) || bare.ends_with(&dotted))
}

/// The function whose debug-info lines hold `line`: from its
/// `DISubprogram`'s line to the last line its instructions carry, in this
/// file; the innermost (latest start) when several do (a lambda in a
/// function), the first in the IR among equals.
fn function_at<'a>(module: &Module<'a>, file: &Path, line: u32) -> Option<Define<'a>> {
    let mut in_file: HashMap<&str, bool> = HashMap::new();
    let mut best: Option<(u32, Define<'a>)> = None;
    for define in &module.defines {
        let Some((first, file_id)) = module.subprogram(define) else {
            continue;
        };
        if first > line || best.is_some_and(|(start, _)| start >= first) {
            continue;
        }
        let ours = *in_file.entry(file_id).or_insert_with(|| {
            module
                .meta
                .files
                .get(file_id)
                .is_some_and(|(name, dir)| resolve(Path::new(dir), name) == file)
        });
        if ours && line <= module.last_line(define).unwrap_or(first) {
            best = Some((first, *define));
        }
    }
    best.map(|(_, define)| define)
}

/// The debug metadata the graph reads.
struct Metadata<'a> {
    /// A `DILocation`'s line and column, those of the outermost call site
    /// for code inlined into the function.
    locations: HashMap<&'a str, (u32, u32)>,
    /// A `DISubprogram`'s line and `DIFile`.
    subprograms: HashMap<&'a str, (u32, &'a str)>,
    /// A `DIFile`'s name and directory.
    files: HashMap<&'a str, (&'a str, &'a str)>,
}

impl<'a> Metadata<'a> {
    fn read(ir: &[&'a str]) -> Metadata<'a> {
        let mut locations = HashMap::new();
        let mut inlined_at: HashMap<&str, &str> = HashMap::new();
        let mut subprograms = HashMap::new();
        let mut files = HashMap::new();
        for line in ir.iter().filter(|line| line.starts_with('!')) {
            if let Some(caps) = DILOCATION.captures(line) {
                let id = caps.get(1).map_or("", |m| m.as_str());
                locations.insert(
                    id,
                    (caps[2].parse().unwrap_or(0), caps[3].parse().unwrap_or(0)),
                );
                if let Some(outer) = INLINED_AT.captures(line).and_then(|caps| caps.get(1)) {
                    inlined_at.insert(id, outer.as_str());
                }
            } else if let Some(caps) = SUBPROGRAM.captures(line) {
                let id = caps.get(1).map_or("", |m| m.as_str());
                let first = SUBPROGRAM_LINE
                    .captures(line)
                    .and_then(|caps| caps[1].parse().ok());
                let file = SUBPROGRAM_FILE.captures(line).and_then(|caps| caps.get(1));
                if let (Some(first), Some(file)) = (first, file) {
                    subprograms.insert(id, (first, file.as_str()));
                }
            } else if let Some(caps) = DIFILE.captures(line) {
                let field = |n| caps.get(n).map_or("", |m| m.as_str());
                files.insert(field(1), (field(2), field(3)));
            }
        }
        // Header code inlined into the function (an always_inline
        // constructor) carries the header's line; its line in this function
        // is at the end of its inlinedAt chain.
        let resolved = locations
            .iter()
            .map(|(&id, &own)| {
                let mut outer = id;
                while let Some(&next) = inlined_at.get(outer) {
                    outer = next;
                }
                (id, locations.get(outer).copied().unwrap_or(own))
            })
            .collect();
        Metadata {
            locations: resolved,
            subprograms,
            files,
        }
    }

    /// The location an instruction's `!dbg` names.
    fn location_of(&self, instr: &str) -> Option<&(u32, u32)> {
        let id = DBG.captures(instr)?.get(1)?.as_str();
        self.locations.get(id)
    }
}

/// Landing pads that only run destructors and rethrow are cleanup (Rust's
/// unwind paths): marked so a view can hide them, and the exception edge
/// into them becomes `unwind`. An exception edge into a real `catch` stays.
fn mark_cleanup(blocks: &mut [Block], exit: BlockId) {
    let index: HashMap<BlockId, usize> = blocks
        .iter()
        .enumerate()
        .map(|(i, block)| (block.id, i))
        .collect();
    // Blocks that can end some other way than a rethrow: a return, a
    // never-returning call, a catch.
    let mut alive: HashSet<BlockId> = blocks
        .iter()
        .filter(|block| {
            matches!(block.kind.as_str(), "return" | "unreachable")
                || (block.kind == "raise" && block.label != "rethrow")
        })
        .map(|block| block.id)
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for block in blocks.iter() {
            if !alive.contains(&block.id)
                && block.id != exit
                && block.succ.iter().any(|edge| alive.contains(&edge.to))
            {
                alive.insert(block.id);
                changed = true;
            }
        }
    }
    for b in 0..blocks.len() {
        for e in 0..blocks[b].succ.len() {
            let edge = &blocks[b].succ[e];
            if edge.label != "exception" || alive.contains(&edge.to) {
                continue;
            }
            let mut todo = vec![edge.to];
            blocks[b].succ[e].label = "unwind".to_string();
            while let Some(n) = todo.pop() {
                let Some(&i) = index.get(&n) else {
                    continue;
                };
                if n == exit || blocks[i].cleanup {
                    continue;
                }
                blocks[i].cleanup = true;
                todo.extend(blocks[i].succ.iter().map(|edge| edge.to));
            }
        }
    }
}

/// Swift's runtime checks (arithmetic overflow, a `try` whose error type is `Never`) branch to a
/// block that only traps: the check reads as an `assert` whose `ok` edge goes on and whose
/// failing edge is `unwind` into a cleanup block, as rustc's overflow asserts do.
fn mark_traps(blocks: &mut [Block]) {
    let traps: HashSet<BlockId> = blocks
        .iter()
        .filter(|block| {
            (block.kind == "raise" && block.label == SWIFT_TRAP)
                || (block.kind == "unreachable" && block.steps.is_empty())
        })
        .map(|block| block.id)
        .collect();
    let mut cleanup = HashSet::new();
    for block in blocks.iter_mut() {
        let into_trap = block
            .succ
            .iter()
            .filter(|edge| traps.contains(&edge.to))
            .count();
        if into_trap == 0 || into_trap == block.succ.len() {
            continue;
        }
        // A multi-way switch keeps its cases; only its trapping default goes.
        let check = block.kind == "switch" && block.succ.len() == 2;
        if check {
            block.kind = "assert".to_string();
            block.label = "assert: runtime check".to_string();
        }
        for edge in &mut block.succ {
            if traps.contains(&edge.to) {
                edge.label = "unwind".to_string();
                cleanup.insert(edge.to);
            } else if check {
                edge.label = "ok".to_string();
            }
        }
        block.succ.sort_by_key(|edge| edge.label == "unwind");
    }
    for block in blocks
        .iter_mut()
        .filter(|block| cleanup.contains(&block.id))
    {
        block.cleanup = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_instruction_names_its_callee_or_a_register() {
        let direct = [
            (
                "%call = call noundef i32 @_Z5twicei(i32 noundef 1), !dbg !7",
                "_Z5twicei",
            ),
            (
                "%call1 = call i32 (ptr, ...) @printf(ptr noundef @.str, i32 %4), !dbg !8",
                "printf",
            ),
            (
                "%r = call %struct.Pair @make_pair(i32 1), !dbg !9",
                "make_pair",
            ),
            ("tail call void @exit(i32 1) #3", "exit"),
            ("invoke void @_Z9may_throwv()", "_Z9may_throwv"),
            (r#"call void @"\01_odd.name"()"#, r"\01_odd.name"),
            ("call void @_Z1fPFviE(ptr noundef @_Z1gi)", "_Z1fPFviE"),
        ];
        for (instr, symbol) in direct {
            assert_eq!(callee(instr), Some(Callee::Direct(symbol)), "{instr}");
        }
        let indirect = [
            "%call2 = call noundef i32 %6(ptr noundef nonnull align 8 %5), !dbg !251",
            "invoke void %vfn(ptr %this)",
        ];
        for instr in indirect {
            assert_eq!(callee(instr), Some(Callee::Indirect), "{instr}");
        }
        let none = [
            "call void @llvm.dbg.declare(metadata ptr %x, metadata !12, metadata !DIExpression())",
            "%0 = call ptr @__cxa_begin_catch(ptr %exn)",
            r#"call void asm sideeffect "nop", ""()"#,
            "store i32 %call, ptr %x, align 4",
            "%5 = load ptr, ptr %call.fn, align 8",
        ];
        for instr in none {
            assert_eq!(callee(instr), None, "{instr}");
        }
    }

    const MODULE: &str = r#"define dso_local noundef i32 @_Z4mainv() #0 personality ptr @__gxx_personality_v0 !dbg !10 {
entry:
  %call = call noundef i32 @_ZL5locali(i32 noundef 1), !dbg !20
  %0 = load ptr, ptr %fp, align 8, !dbg !21
  %call1 = call noundef i32 %0(i32 noundef 2), !dbg !21
  %call2 = invoke noundef i32 @_Z5totalv()
          to label %invoke.cont unwind label %lpad, !dbg !22
invoke.cont:
  call void @_Z6inlinev(), !dbg !23
  ret i32 0, !dbg !24
lpad:
  %1 = landingpad { ptr, i32 }
          cleanup
  call void @_ZN5GuardD2Ev(ptr %g), !dbg !25
  resume { ptr, i32 } %1, !dbg !25
}

define internal noundef i32 @_ZL5locali(i32 noundef %x) #1 !dbg !30 {
entry:
  ret i32 %x, !dbg !31
}

!1 = !DIFile(filename: "main.cpp", directory: "/proj")
!2 = !DIFile(filename: "/usr/include/x.h", directory: "/proj")
!10 = distinct !DISubprogram(name: "main", scope: !1, file: !1, line: 4, type: !11, scopeLine: 4, spFlags: DISPFlagDefinition, unit: !0)
!20 = !DILocation(line: 5, column: 10, scope: !10)
!21 = !DILocation(line: 6, column: 3, scope: !10)
!22 = !DILocation(line: 7, column: 12, scope: !10)
!23 = !DILocation(line: 40, column: 5, scope: !26, inlinedAt: !27)
!27 = !DILocation(line: 8, column: 7, scope: !10)
!24 = !DILocation(line: 9, column: 3, scope: !10)
!25 = !DILocation(line: 9, column: 1, scope: !10)
!30 = distinct !DISubprogram(name: "local", scope: !2, file: !2, line: 2, type: !11, scopeLine: 2, spFlags: DISPFlagLocalToUnit | DISPFlagDefinition, unit: !0)
!31 = !DILocation(line: 2, column: 30, scope: !30)
"#;

    #[test]
    fn a_module_lists_its_functions_their_origin_and_their_calls() {
        let module = Module::read(MODULE);
        let symbols: Vec<(&str, bool)> = module
            .defines
            .iter()
            .map(|define| (define.symbol, define.internal))
            .collect();
        assert_eq!(symbols, [("_Z4mainv", false), ("_ZL5locali", true)]);
        let main = module.defines[0];
        let mut files = HashMap::new();
        assert_eq!(
            module.origin(&main, &mut files),
            Some((lexical_resolve(Path::new("/proj"), "main.cpp"), 4))
        );
        assert_eq!(
            module.origin(&module.defines[1], &mut files),
            Some((PathBuf::from("/usr/include/x.h"), 2))
        );
        assert_eq!(module.last_line(&main), Some(9));
        assert_eq!(
            module.callees(&main),
            ["_ZL5locali", "_Z5totalv", "_Z6inlinev", "_ZN5GuardD2Ev"]
        );
        let graph = module.graph(&main, &HashMap::new(), Path::new("main.cpp"));
        let calls: Vec<(u32, u32, Option<String>)> = module
            .calls(&main, &graph, 4)
            .into_iter()
            .map(|call| (call.line, call.col, call.callee))
            .collect();
        // The invoke's location is on its continuation line, inlined code counts at its call
        // site, and the landing pad's destructor (cleanup) is no call of the function.
        assert_eq!(
            calls,
            [
                (5, 10, Some("_ZL5locali".to_string())),
                (6, 3, None),
                (7, 12, Some("_Z5totalv".to_string())),
                (8, 7, Some("_Z6inlinev".to_string())),
            ]
        );
    }

    /// `throwing(_:)`: an awaited call, a `try` of a throwing call, an overflow check, a throw,
    /// and the coroutine end an async function returns by.
    const SWIFT_MODULE: &str = r#"define hidden swifttailcc void @"$s1M8throwingyS2iYaKF"(ptr swiftasync %0, i64 %1) #0 !dbg !10 {
entry:
  %9 = call ptr @llvm.coro.async.resume(), !dbg !20
  %11 = call { ptr, i64 } (i32, ptr, ptr, ...) @llvm.coro.suspend.async.sl_p0i64s(i32 0, ptr %9, ptr @__swift_async_resume_project_context, ptr @"$s1M8throwingyS2iYaKF.0", ptr @"$s1M5otherSiyYaF", ptr %6), !dbg !20
  call void @swift_release(ptr %6), !dbg !20
  br i1 true, label %ok, label %hop, !dbg !20
hop:
  br label %ok, !dbg !20
ok:
  call swiftcc void @"$s1M5riskyyySiKF"(i64 %1, ptr swiftself undef, ptr noalias swifterror captures(none) dereferenceable(8) %swifterror), !dbg !21
  %e = load ptr, ptr %swifterror, align 8, !dbg !21
  %failed = icmp ne ptr %e, null, !dbg !21
  br i1 %failed, label %thrown, label %sum, !dbg !21
sum:
  %s = call { i64, i1 } @llvm.sadd.with.overflow.i64(i64 %1, i64 1), !dbg !22
  %v = extractvalue { i64, i1 } %s, 1, !dbg !22
  br i1 %v, label %trap, label %done, !dbg !22
done:
  %r = call i1 (ptr, i1, ...) @llvm.coro.end.async(ptr %3, i1 false, ptr @"$s1M8throwingyS2iYaKF.0.1", ptr %4), !dbg !23
  unreachable, !dbg !23
thrown:
  call swiftcc void @swift_willThrow(ptr swiftself undef, ptr noalias readonly swifterror captures(none) dereferenceable(8) %2), !dbg !24
  %t = call i1 (ptr, i1, ...) @llvm.coro.end.async(ptr %3, i1 false, ptr @"$s1M8throwingyS2iYaKF.0.1", ptr %4), !dbg !24
  unreachable, !dbg !24
trap:
  call void @llvm.trap(), !dbg !22
  unreachable, !dbg !22
}

!1 = !DIFile(filename: "a.swift", directory: "/proj")
!10 = distinct !DISubprogram(name: "throwing", linkageName: "$s1M8throwingyS2iYaKF", scope: !4, file: !1, line: 1, type: !11, scopeLine: 1, spFlags: DISPFlagDefinition, unit: !0)
!20 = !DILocation(line: 2, column: 11, scope: !10)
!21 = !DILocation(line: 3, column: 7, scope: !10)
!22 = !DILocation(line: 4, column: 12, scope: !10)
!23 = !DILocation(line: 4, column: 3, scope: !10)
!24 = !DILocation(line: 3, column: 3, scope: !10)
"#;

    #[test]
    fn a_swift_body_reads_its_awaits_trys_checks_and_throws() {
        let module = Module::read(SWIFT_MODULE);
        let throwing = module.defines[0];
        assert_eq!(
            module.callees(&throwing),
            [
                "$s1M5otherSiyYaF",
                "swift_release",
                "$s1M5riskyyySiKF",
                "swift_willThrow"
            ]
        );
        let readable = HashMap::from([
            ("$s1M5otherSiyYaF".to_string(), "other()".to_string()),
            ("$s1M5riskyyySiKF".to_string(), "risky(_:)".to_string()),
        ]);
        let graph = module.graph(&throwing, &readable, Path::new("/proj/a.swift"));
        let shape: Vec<(&str, &str, Vec<(BlockId, &str)>, bool)> = graph
            .blocks
            .iter()
            .map(|block| {
                (
                    block.kind.as_str(),
                    block.label.as_str(),
                    block
                        .succ
                        .iter()
                        .map(|edge| (edge.to, edge.label.as_str()))
                        .collect(),
                    block.cleanup,
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                // The executor hop's constant branch is no branch.
                ("goto", "", vec![(2, "")], false),
                ("goto", "", vec![(2, "")], false),
                ("call", "", vec![(3, ""), (5, "exception")], false),
                (
                    "assert",
                    "assert: runtime check",
                    vec![(4, "ok"), (6, "unwind")],
                    false
                ),
                ("return", "return", vec![(7, "return")], false),
                ("raise", "throw", vec![(7, "throw")], false),
                ("raise", SWIFT_TRAP, vec![(7, "trap")], true),
                ("exit", "exit", vec![], false),
            ]
        );
        assert_eq!(graph.blocks[0].steps, ["await other(..)"]);
        assert_eq!(graph.blocks[2].steps, ["call risky(..)"]);
        assert!(
            graph.blocks[5].steps.is_empty(),
            "swift_willThrow is plumbing"
        );
    }

    #[test]
    fn a_swift_name_reads_as_the_source_spells_it() {
        assert_eq!(swift_shown("Array<A>.total()"), "Array.total()");
        assert_eq!(swift_shown("gen<A>(_:_:)"), "gen(_:_:)");
        assert_eq!(swift_shown("static V.< infix(_:_:)"), "V.< infix(_:_:)");
        assert_eq!(
            swift_shown("dispatch thunk of static Equatable.== infix(_:_:)"),
            "Equatable.== infix(_:_:)"
        );
        let matches =
            |shown: &str, wanted: &str| swift_name_matches("$s1M1fyyF", Some(shown), wanted);
        assert!(matches("Point.sum()", "sum"));
        assert!(matches("Point.sum()", "Point.sum"));
        assert!(matches("Point.sum()", "Point::sum"));
        assert!(matches("f(_:)", "f(_:)"));
        assert!(matches("Point.init(x:y:)", "init(x:y:)"));
        assert!(!matches("Point.sum()", "um"));
        assert!(!matches("closure #1 in helper(_:)", "helper"));
        assert!(!matches("default argument 1 of C.f(_:x:)", "f"));
        assert!(matches(
            "closure #1 in helper(_:)",
            "closure #1 in helper(_:)"
        ));
        assert!(is_swift_symbol("$s1M1fyyF") && is_swift_symbol("_$s1M1fyyF"));
        assert!(!is_swift_symbol("_Z1fv") && !is_swift_symbol("s"));
    }

    #[test]
    fn a_name_matches_the_demangled_name_without_parameters_or_the_symbol() {
        let shown = Some("ns::Network::getNetworkState[abi:cxx11]() const");
        assert!(name_matches(
            "_ZNK2ns7Network15getNetworkStateB5cxx11Ev",
            shown,
            "getNetworkState"
        ));
        assert!(name_matches(
            "_ZNK2ns7Network15getNetworkStateB5cxx11Ev",
            shown,
            "Network::getNetworkState"
        ));
        assert!(!name_matches(
            "_ZNK2ns7Network15getNetworkStateB5cxx11Ev",
            shown,
            "State"
        ));
        assert!(name_matches("pick", None, "pick"));
        // A lambda inside `update` is not `update`.
        let lambda = "waybar::Battery::update()::$_0::operator()(char) const";
        assert!(!name_matches(
            "_ZZN6waybar7Battery6updateEvENK3$_0clEc",
            Some(lambda),
            "update"
        ));
        assert_eq!(
            without_params(lambda),
            "waybar::Battery::update()::$_0::operator()"
        );
        assert_eq!(
            without_params("(anonymous namespace)::f(int) &&"),
            "(anonymous namespace)::f"
        );
        assert_eq!(without_params("printf"), "printf");
        assert!(name_matches("_Z1fv", Some("f()"), "_Z1fv"));
    }
}
