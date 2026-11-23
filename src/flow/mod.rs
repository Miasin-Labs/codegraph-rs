//! `codegraph flow`: one function's control-flow graph in source terms, from the best source the
//! file has: rustc's MIR (the MIR layer) for Rust, LLVM IR (clang with the file's compile command)
//! for C and C++, else the syntax graph. Detail: docs/architecture/flow.md.

pub mod graph;

pub use graph::{Block, BlockId, Call, EXIT, Edge, FlowGraph, Target};
