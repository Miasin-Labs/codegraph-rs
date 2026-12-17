//! Swift calls whose receiver decides the target, never a same-named method elsewhere:
//!
//! - `super.m()`: the `m` of the class the enclosing class inherits, never the caller's own;
//! - `Type.shared.m()`, `Type.standard.m()`, `Type().m()`: the `m` of `Type` (of the member's
//!   declared type when it is written), so `UserDefaults.standard.set` or `JSONEncoder().encode`
//!   run no project method unless the project extends that type with one;
//! - `name.m()` where `name` is a property of the enclosing type: the `m` of its declared type
//!   (`private var player: AVAudioPlayer?` runs AVFoundation's `play`).
//!
//! Before this, an explicit receiver the extraction could not keep fell back to name matching,
//! which picked a namesake: on a SwiftUI app 28 of 76 `X.shared.m()` calls resolved to another
//! type's method, and `super.m()` and `recorder?.stop()` resolved to the calling method itself.

use super::name_matcher::resolve_method_on_type;
use super::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::{EdgeKind, Language, Node, NodeKind, dropped_receiver_text};

/// Static members that hold an instance of their own type by convention, when the declaration
/// doesn't write the type (`static let shared = makeSpeaker()`).
const SINGLETON_MEMBERS: &[&str] = &[
    "shared", "default", "standard", "current", "instance", "main",
];

/// `Some(decision)` when the receiver decides a Swift call (`Some(None)`: no project method
/// runs); `None` leaves the call to the name strategies.
pub(crate) fn decide(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    if reference.language != Language::Swift || reference.reference_kind != EdgeKind::Calls {
        return None;
    }
    if let Some(method) = reference.reference_name.strip_prefix("super.") {
        return Some(super_call(method, reference, context));
    }
    if let Some(text) = dropped_receiver_text(reference.metadata.as_ref()) {
        let ty = written_receiver_type(text, context)?;
        return Some(on_type(&ty, &reference.reference_name, reference, context));
    }
    let (receiver, method) = reference.reference_name.split_once('.')?;
    if !is_identifier(receiver) || !is_identifier(method) || starts_upper(receiver) {
        return None;
    }
    let ty = member_type(receiver, reference, context)?;
    Some(on_type(&ty, method, reference, context))
}

/// `method` on `ty`: the project's declaration (its own or one an extension adds), else none.
fn on_type(
    ty: &str,
    method: &str,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    resolve_method_on_type(
        ty,
        method,
        reference,
        context,
        0.9,
        ResolvedBy::InstanceMethod,
        None,
    )
}

/// The type a receiver written as `Type(..)`, `Type.member` or `Framework.a.b` names; `None`
/// when the text doesn't say (a value such as `store.items`, or a long chain on a project type).
fn written_receiver_type(text: &str, context: &dyn ResolutionContext) -> Option<String> {
    if let Some(open) = text.find('(') {
        let callee = base_type(&text[..open]);
        return (text.ends_with(')') && starts_upper(callee) && is_identifier(callee))
            .then(|| callee.to_string());
    }
    let segments: Vec<&str> = text.split('.').collect();
    let root = *segments.first()?;
    if !segments.iter().all(|s| is_identifier(s)) || !starts_upper(root) || root == "Self" {
        return None;
    }
    let project_types = swift_types_named(root, context);
    if project_types.is_empty() {
        // A framework's type (`UserDefaults.standard`, `Bundle.module.x`): nothing the project
        // declares runs unless an extension adds it, which `on_type` finds on the member's type
        // only when it is the root itself.
        return Some(
            if segments.len() == 2 && SINGLETON_MEMBERS.contains(&segments[1]) {
                root.to_string()
            } else {
                format!("{root}.{}", segments[1..].join("."))
            },
        );
    }
    match segments.as_slice() {
        [_] => Some(root.to_string()),
        [_, member] => project_types
            .iter()
            .find_map(|ty| declared_member_type(ty, member, context))
            .or_else(|| SINGLETON_MEMBERS.contains(member).then(|| root.to_string())),
        _ => None,
    }
}

/// The declared type of `name`, a property of the type enclosing the call.
fn member_type(
    name: &str,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let owner = context
        .scopes_enclosing_line(&reference.file_path, reference.line)
        .into_iter()
        .find(|scope| is_type_kind(scope.kind))?;
    declared_member_type(&owner, name, context)
}

/// The type `owner`'s member `name` is declared with: `var player: AVAudioPlayer?` →
/// `AVAudioPlayer`, `static let shared = Speaker()` → `Speaker`; `[Letter]` and other
/// collection, function and tuple types → that text, which names no project type.
fn declared_member_type(
    owner: &Node,
    name: &str,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let qualified = format!("{}::{name}", owner.qualified_name);
    let member = context
        .get_nodes_in_file_named(&owner.file_path, name)
        .into_iter()
        .find(|node| {
            node.qualified_name == qualified
                && matches!(
                    node.kind,
                    NodeKind::Field | NodeKind::Property | NodeKind::Constant | NodeKind::Variable
                )
        })?;
    let source = context.read_file_arc(&member.file_path)?;
    let line = source
        .lines()
        .nth(member.start_line.checked_sub(1)? as usize)?;
    declaration_type(line, name)
}

/// The type written in a declaration line for `name`: after `name:`, else the constructor
/// after `name =`.
fn declaration_type(line: &str, name: &str) -> Option<String> {
    let at = find_word(line, name)?;
    let rest = line[at + name.len()..].trim_start();
    if let Some(annotated) = rest.strip_prefix(':') {
        let ty = annotated
            .split(['=', '{'])
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches(['?', '!']);
        return (!ty.is_empty()).then(|| {
            if ty.starts_with(['[', '(']) || ty.contains("->") {
                ty.to_string()
            } else {
                base_type(ty).to_string()
            }
        });
    }
    let value = rest.strip_prefix('=')?.trim_start();
    let open = value.find('(')?;
    let callee = base_type(&value[..open]);
    (starts_upper(callee) && is_identifier(callee)).then(|| callee.to_string())
}

/// The class `super` names inside the class enclosing the call: the first type its
/// inheritance clause lists.
fn super_call(
    method: &str,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let class = context
        .scopes_enclosing_line(&reference.file_path, reference.line)
        .into_iter()
        .find(|scope| scope.kind == NodeKind::Class)?;
    let source = context.read_file_arc(&class.file_path)?;
    let header: String = source
        .lines()
        .skip(class.start_line.checked_sub(1)? as usize)
        .take(4)
        .collect::<Vec<_>>()
        .join(" ");
    let after_name = &header[find_word(&header, &class.name)? + class.name.len()..];
    let clause = after_name.trim_start().strip_prefix(':')?;
    let first = clause
        .split([',', '{'])
        .next()?
        .split(" where ")
        .next()?
        .trim();
    let superclass = base_type(first);
    (!superclass.is_empty()).then_some(())?;
    on_type(superclass, method, reference, context)
}

fn swift_types_named(name: &str, context: &dyn ResolutionContext) -> Vec<Node> {
    context
        .get_nodes_by_name(name)
        .into_iter()
        .filter(|node| node.language == Language::Swift && is_type_kind(node.kind))
        .collect()
}

fn is_type_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class
            | NodeKind::Struct
            | NodeKind::Enum
            | NodeKind::Interface
            | NodeKind::Protocol
            | NodeKind::TypeAlias
    )
}

/// `Module.Name<T>` → `Name`.
fn base_type(written: &str) -> &str {
    let written = written.trim();
    let written = written.split('<').next().unwrap_or(written);
    written.rsplit('.').next().unwrap_or(written).trim()
}

fn is_identifier(text: &str) -> bool {
    !text.is_empty()
        && text.chars().all(|c| c.is_alphanumeric() || c == '_')
        && !text.starts_with(|c: char| c.is_ascii_digit())
}

fn starts_upper(text: &str) -> bool {
    text.starts_with(|c: char| c.is_uppercase())
}

/// Byte offset of `word` in `line` as a whole identifier.
fn find_word(line: &str, word: &str) -> Option<usize> {
    let is_name = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(word).map(|(at, _)| at).find(|&at| {
        let before = line[..at].chars().next_back().is_none_or(|c| !is_name(c));
        let after = line[at + word.len()..]
            .chars()
            .next()
            .is_none_or(|c| !is_name(c));
        before && after
    })
}

#[cfg(test)]
mod tests {
    use super::{base_type, declaration_type};

    #[test]
    fn declarations_name_their_type() {
        assert_eq!(
            declaration_type("    private var player: AVAudioPlayer?", "player").as_deref(),
            Some("AVAudioPlayer")
        );
        assert_eq!(
            declaration_type("    static let shared = Speaker()", "shared").as_deref(),
            Some("Speaker")
        );
        assert_eq!(
            declaration_type("    static let letters: [Letter] = [", "letters").as_deref(),
            Some("[Letter]")
        );
        assert_eq!(
            declaration_type("    let cache: Foo.Cache<Int> = .init()", "cache").as_deref(),
            Some("Cache")
        );
        assert_eq!(declaration_type("    var count = 0", "count"), None);
        assert_eq!(base_type("Foundation.Data"), "Data");
    }
}
