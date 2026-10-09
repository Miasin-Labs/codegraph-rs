use super::ReferenceResolver;
use crate::types::Node;

impl ReferenceResolver {
    /// Get detected frameworks
    pub fn get_detected_frameworks(&self) -> Vec<String> {
        self.frameworks
            .borrow()
            .iter()
            .map(|framework| framework.name().to_string())
            .collect()
    }

    pub(super) fn get_node_by_id(&self, node_id: &str) -> Option<Node> {
        self.context.queries.get_node_by_id(node_id).ok().flatten()
    }
}
