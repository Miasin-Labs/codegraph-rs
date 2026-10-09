use super::ReferenceResolver;
use crate::resolution::types::ResolvedRef;
use crate::types::{Edge, EdgeKind, NodeKind};

impl ReferenceResolver {
    /// Create edges from resolved references
    pub fn create_edges(&self, resolved: &[ResolvedRef]) -> Vec<Edge> {
        resolved
            .iter()
            .map(|resolved_ref| {
                let mut kind = resolved_ref.original.reference_kind;
                if kind == EdgeKind::Extends {
                    if let Some(target_node) = self.get_node_by_id(&resolved_ref.target_node_id) {
                        if target_node.kind == NodeKind::Interface
                            || target_node.kind == NodeKind::Protocol
                        {
                            if let Some(source_node) =
                                self.get_node_by_id(&resolved_ref.original.from_node_id)
                            {
                                if source_node.kind != NodeKind::Interface
                                    && source_node.kind != NodeKind::Protocol
                                {
                                    kind = EdgeKind::Implements;
                                }
                            }
                        }
                    }
                }
                // A call that names how it dispatches (Eloquent forwarding
                // `Model::find()` to the model's query) runs on the class
                // rather than constructing it.
                let dispatched = resolved_ref
                    .original
                    .metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata.contains_key("dispatch"));
                if kind == EdgeKind::Calls && !dispatched {
                    if let Some(target_node) = self.get_node_by_id(&resolved_ref.target_node_id) {
                        if target_node.kind == NodeKind::Class
                            || target_node.kind == NodeKind::Struct
                            || target_node.kind == NodeKind::Union
                        {
                            kind = EdgeKind::Instantiates;
                        }
                    }
                }

                let mut metadata = resolved_ref.original.metadata.clone().unwrap_or_default();
                metadata.insert(
                    "confidence".to_string(),
                    serde_json::json!(resolved_ref.confidence),
                );
                metadata.insert(
                    "resolvedBy".to_string(),
                    serde_json::Value::String(resolved_ref.resolved_by.as_str().to_string()),
                );
                // Keep the reference as written when it was qualified
                // (`FileLock::new`, `self.save`). If the target file is
                // re-extracted, this edge is turned back into an unresolved
                // reference; restoring the bare target name (`new`) made it
                // re-resolve to whichever `new` ranked first.
                let written = &resolved_ref.original.reference_name;
                if written.contains("::") || written.contains('.') {
                    metadata.insert(
                        "referenceName".to_string(),
                        serde_json::Value::String(written.clone()),
                    );
                }

                Edge {
                    source: resolved_ref.original.from_node_id.clone(),
                    target: resolved_ref.target_node_id.clone(),
                    kind,
                    line: Some(resolved_ref.original.line),
                    column: Some(resolved_ref.original.column),
                    metadata: Some(metadata),
                    provenance: None,
                }
            })
            .collect()
    }
}
