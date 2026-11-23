//! One function's raw control-flow graph from textual LLVM IR: a block per
//! basic block, its calls as steps, its lines from the debug locations.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::compile::resolve;
use super::{LlvmError, Selector, demangle};
use crate::flow::{Block, BlockId, Edge, FlowGraph};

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
static CALL: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"\b(?:call|invoke)\b[^@%]*@"?([\w.$]+)"?\("#));
static INDIRECT: LazyLock<Regex> =
    LazyLock::new(|| regex(r"\b(?:call|invoke)\b[^@]*?\s%[\w.\-$]+\("));
static TARGET: LazyLock<Regex> = LazyLock::new(|| regex(r"label %([\w.\-$]+)"));
static ABI_TAG: LazyLock<Regex> = LazyLock::new(|| regex(r"\[abi:[^\]]*\]"));
static CASE: LazyLock<Regex> = LazyLock::new(|| regex(r"i\d+ (-?\d+), label %([\w.\-$]+)"));
static CASE_LINE: LazyLock<Regex> = LazyLock::new(|| regex(r"^i\d+ -?\d+, label %"));
static INVOKE_TARGETS: LazyLock<Regex> =
    LazyLock::new(|| regex(r"to label %([\w.\-$]+) unwind label %([\w.\-$]+)"));

/// Exception-handling plumbing the source never spells out.
const EH_PLUMBING: &[&str] = &[
    "__cxa_begin_catch",
    "__cxa_end_catch",
    "__cxa_rethrow",
    "__cxa_free_exception",
];

/// The raw graph of the function `target` selects in `ir`, the IR of
/// `file` (absolute, symlinks resolved).
pub fn graph_from_ir(ir: &str, file: &Path, target: &Selector) -> Result<FlowGraph, LlvmError> {
    let ir: Vec<&str> = ir.lines().collect();
    let meta = Metadata::read(&ir);
    let (begin, name, mut readable) = select(&ir, &meta, file, target)?;
    let body = body_of(&ir, begin);
    let called: Vec<&str> = body
        .iter()
        .filter_map(|line| Some(CALL.captures(line)?.get(1)?.as_str()))
        .filter(|name| !readable.contains_key(*name))
        .collect();
    readable.extend(demangle_cpp(called.into_iter())?);

    let (order, text) = basic_blocks(body);
    let builder = Builder {
        meta: &meta,
        readable,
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
    let first_line = blocks
        .iter()
        .filter_map(|block| block.lines.map(|lines| lines[0]))
        .min()
        .unwrap_or(0);
    Ok(FlowGraph {
        function: builder.shown(name),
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
    })
}

/// The `define` line and name of the function `target` selects, with the
/// demangled names of the functions defined (all of them for a name, the
/// chosen one for a line).
fn select<'a>(
    ir: &[&'a str],
    meta: &Metadata<'_>,
    file: &Path,
    target: &Selector,
) -> Result<(usize, &'a str, HashMap<String, String>), LlvmError> {
    let starts: Vec<(usize, &str)> = ir
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("define "))
        .filter_map(|(i, line)| Some((i, DEFINE_NAME.captures(line)?.get(1)?.as_str())))
        .collect();
    match target {
        Selector::Name(wanted) => {
            let readable = demangle_cpp(starts.iter().map(|&(_, name)| name))?;
            // `f[abi:cxx11]` (a function returning `std::string`) is `f`.
            let matches = |name: &str| {
                let shown = without_params(readable.get(name).map_or(name, String::as_str));
                let shown = ABI_TAG.replace_all(shown, "");
                shown == wanted.as_str()
                    || shown.ends_with(&format!("::{wanted}"))
                    || name == wanted
            };
            let Some(&(begin, name)) = starts.iter().find(|(_, name)| matches(name)) else {
                return Err(no_function(target, file));
            };
            Ok((begin, name, readable))
        }
        Selector::Line(line) => {
            let Some((begin, name)) = function_at(ir, &starts, meta, file, *line) else {
                return Err(no_function(target, file));
            };
            Ok((begin, name, demangle_cpp([name].into_iter())?))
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
    readable: HashMap<String, String>,
    ids: HashMap<&'a str, BlockId>,
    exit: BlockId,
}

impl Builder<'_, '_> {
    /// A function's name as the source spells it.
    fn shown(&self, name: &str) -> String {
        without_params(self.readable.get(name).map_or(name, String::as_str)).to_string()
    }

    fn edge(&self, label: &str, edge: &str) -> Option<Edge> {
        self.ids.get(label).map(|&id| Block::edge(id, edge))
    }

    fn block(&self, id: BlockId, instrs: &[&str]) -> Block {
        let mut lines_seen = Vec::new();
        let mut steps = Vec::new();
        let mut noreturn: Option<String> = None;
        for (k, instr) in instrs.iter().enumerate() {
            if let Some(&(line, _)) = self.meta.location_of(instr) {
                lines_seen.push(line);
            }
            let Some(callee) = CALL.captures(instr).and_then(|caps| caps.get(1)) else {
                if INDIRECT.is_match(instr) {
                    steps.push("call (indirect)(..)".to_string());
                }
                continue;
            };
            let callee = callee.as_str();
            if callee.starts_with("llvm.") || EH_PLUMBING.contains(&callee) {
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
        let test = terminator
            .starts_with("br i1")
            .then(|| self.tested_operand(&terminator, &instrs[..start]))
            .flatten();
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
            _ => self.ending(&terminator),
        };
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
        if terminator.starts_with("br i1") {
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

/// A demangled name without its parameter list (`ns::f(int) const` →
/// `ns::f`); `(anonymous namespace)` is part of the name.
fn without_params(shown: &str) -> &str {
    const ANONYMOUS: &str = "(anonymous namespace)";
    let mut from = 0;
    while let Some(offset) = shown[from..].find('(') {
        let at = from + offset;
        if shown[at..].starts_with(ANONYMOUS) {
            from = at + ANONYMOUS.len();
            continue;
        }
        return &shown[..at];
    }
    shown
}

/// The demangled form of the C++ (`_Z…`) names among `names`.
fn demangle_cpp<'a>(
    names: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, String>, LlvmError> {
    let mut mangled: Vec<&str> = names.filter(|name| name.starts_with("_Z")).collect();
    mangled.sort_unstable();
    mangled.dedup();
    demangle(&mangled)
}

/// The function whose debug-info lines hold `line`: from its
/// `DISubprogram`'s line to the last line its instructions carry, in this
/// file; the innermost (latest start) when several do (a lambda in a
/// function), the first in the IR among equals.
fn function_at<'a>(
    ir: &[&'a str],
    starts: &[(usize, &'a str)],
    meta: &Metadata<'_>,
    file: &Path,
    line: u32,
) -> Option<(usize, &'a str)> {
    let mut in_file: HashMap<&str, bool> = HashMap::new();
    let mut best: Option<(u32, usize, &str)> = None;
    for &(begin, name) in starts {
        let Some(subprogram) = DBG
            .captures(ir[begin])
            .and_then(|caps| meta.subprograms.get(caps.get(1)?.as_str()))
        else {
            continue;
        };
        let (first, file_id) = *subprogram;
        if first > line || best.is_some_and(|(start, _, _)| start >= first) {
            continue;
        }
        let ours = *in_file.entry(file_id).or_insert_with(|| {
            meta.files
                .get(file_id)
                .is_some_and(|(name, dir)| resolve(Path::new(dir), name) == file)
        });
        if !ours {
            continue;
        }
        let last = body_of(ir, begin)
            .iter()
            .filter_map(|instr| meta.location_of(instr))
            .map(|&(l, _)| l)
            .max()
            .unwrap_or(first);
        if line <= last {
            best = Some((first, begin, name));
        }
    }
    best.map(|(_, begin, name)| (begin, name))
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
