//! The control-flow graph `flow()` returns: compiler IR (rustc MIR, LLVM IR) or a syntax graph,
//! in one shape for every source. The JSON is API: agents read it through `flow()` in
//! `codegraph sql`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A block id. The exit block a view adds is [`EXIT`].
pub type BlockId = i64;

/// The exit block's id in a view (`return`, `never returns` and `throw` edges go there).
pub const EXIT: BlockId = -1;

/// One function's graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowGraph {
    /// The function as its compiler names it (`crate::m::Type::f`, a C++ demangled name).
    pub function: String,
    /// Absolute path of the source file.
    pub file: String,
    /// The definition's first line.
    pub line: u32,
    pub entry: BlockId,
    pub blocks: Vec<Block>,
    /// Where the graph came from: `rustc MIR (codegraph)`, `LLVM IR -O0`, `tree-sitter, syntax
    /// only: <why>`.
    #[serde(default)]
    pub source: String,
    /// rustc folds `!c` into swapped targets; LLVM keeps every `&&`/`||` operand its own branch.
    #[serde(default = "yes")]
    pub negation_folded: bool,
    /// The driver's def/use events (`line`, `col`, `var`, `kind`, `how`, `block`), Rust only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataflow: Option<Vec<Value>>,
    /// Blocks a view merged away, by the block they went into (the def-use events name blocks).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub merged_into: BTreeMap<BlockId, BlockId>,
    /// The project functions the graph calls, in first-call order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<Call>,
    /// The blocks carry the compiler's own facts (`drop_flag`, `desugar`, `callsite`): views
    /// read those instead of the source text.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub facts: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn yes() -> bool {
    true
}

/// One basic block.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Block {
    pub id: BlockId,
    /// First and last source line, `None` for code with no line of its own (a macro's internals).
    pub lines: Option<[u32; 2]>,
    /// `goto`, `call`, `switch`, `return`, `raise`, `assert`, `drop`, `unreachable`, `exit`.
    pub kind: String,
    pub label: String,
    pub succ: Vec<Edge>,
    /// On an unwind (panic, exception) path only.
    #[serde(default)]
    pub cleanup: bool,
    /// A branch's tested operand: `[line, col, end_line, end_col]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<[u32; 4]>,
    /// What a merged straight-line run did, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
    /// A call's own line (the block's `lines` also cover the statements before it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u32>,
    /// The project function a call block runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    /// The block stands for a macro's condition (the macro has no line of its own here).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub macro_condition: bool,
    /// A switch on a drop flag: the end of a scope, not a branch of the source.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub drop_flag: bool,
    /// The desugaring the terminator comes from: `?`, `for`, `while`, `await`, `async`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desugar: Option<String>,
    /// For code a macro expanded (no line of its own here): the line the macro is called on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callsite: Option<u32>,
    /// A call rustc cannot resolve to one implementation: `dyn` (a trait object) or `generic`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<String>,
    /// The project's implementations such a call may run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub impls: Vec<Target>,
}

/// One edge.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Edge {
    pub to: BlockId,
    /// `""`, `true`/`false`, a variant or value, `unwind`, `exception`, `return`, ...
    pub label: String,
}

/// A called project function.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Target {
    pub name: String,
    pub file: String,
    pub line: u32,
}

/// A project function the graph calls: its name, definition and the lines calling it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Call {
    pub name: String,
    pub file: String,
    pub line: u32,
    pub call_lines: Vec<u32>,
    /// `dyn` or `generic` when the call may run any of `impls`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub impls: Vec<Target>,
}

#[cfg(test)]
impl FlowGraph {
    /// A graph of `blocks` in `src/a.rs`, entered at block 0.
    pub(crate) fn for_test(function: &str, blocks: Vec<Block>) -> FlowGraph {
        FlowGraph {
            function: function.into(),
            file: "src/a.rs".into(),
            line: 1,
            entry: 0,
            blocks,
            source: String::new(),
            negation_folded: true,
            dataflow: None,
            merged_into: BTreeMap::new(),
            calls: Vec::new(),
            facts: 0,
        }
    }
}

impl Block {
    pub fn edge(to: BlockId, label: &str) -> Edge {
        Edge {
            to,
            label: label.to_string(),
        }
    }
}
