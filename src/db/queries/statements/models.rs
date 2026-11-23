use crate::types::UnresolvedReference;

/// Lightweight (nodes, edges) count snapshot.
#[derive(Debug, Clone, Copy)]
pub struct NodeEdgeCount {
    pub nodes: u64,
    pub edges: u64,
}

/// A page of unresolved references plus the last stable row id seen.
#[derive(Debug, Clone)]
pub struct UnresolvedBatch {
    pub refs: Vec<UnresolvedReference>,
    pub last_id: i64,
}

/// Key identifying one resolved source location for precise deletion.
#[derive(Debug, Clone)]
pub struct ResolvedRefKey {
    pub from_node_id: String,
    pub reference_name: String,
    pub reference_kind: String,
    pub line: u32,
    pub column: u32,
}
