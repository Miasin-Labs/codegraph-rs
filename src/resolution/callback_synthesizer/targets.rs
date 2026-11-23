//! The node a callback registration names.

use crate::resolution::call_target::share_runtime;
use crate::resolution::import_resolver::resolve_via_import;
use crate::resolution::types::{ResolutionContext, UnresolvedRef};
use crate::types::{EdgeKind, Language, Node};

/// The node `written` (a name, or a qualified `pkg.Name`) runs when a file
/// of `language` registers it: of the nodes named its last segment that
/// `admit` keeps and that share the file's runtime, the one in `file`, else
/// the one `file`'s imports bind, else the only one. When several remain and
/// neither the file nor its imports decide, none.
pub(super) fn registered_target(
    ctx: &dyn ResolutionContext,
    written: &str,
    file: &str,
    language: Language,
    admit: impl Fn(&Node) -> bool,
) -> Option<Node> {
    let name = written.rsplit('.').next().unwrap_or(written);
    let mut candidates: Vec<Node> = ctx
        .get_nodes_by_name(name)
        .into_iter()
        .filter(|node| admit(node) && share_runtime(language, node.language))
        .collect();
    if candidates.len() <= 1 {
        return candidates.pop();
    }
    let mut local = candidates.iter().filter(|node| node.file_path == file);
    if let (Some(only), None) = (local.next(), local.next()) {
        return Some(only.clone());
    }
    let reference = UnresolvedRef {
        from_node_id: String::new(),
        reference_name: written.to_string(),
        reference_kind: EdgeKind::Calls,
        line: 0,
        column: 0,
        file_path: file.to_string(),
        language,
        candidates: None,
        metadata: None,
    };
    let imported = resolve_via_import(&reference, ctx)?;
    candidates
        .into_iter()
        .find(|node| node.id == imported.target_node_id)
}
