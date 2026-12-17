//! `this.m()` (JS/TS) and `self.m()` (Python): the method of the enclosing
//! class or of a class it extends, never a namesake on a sibling class.
//!
//! Extraction records these calls as a bare `m`, like a function call `m()`;
//! the call site's text tells the two apart. The class's parents are read
//! from its header (`class A extends B`, `class A(B, C):`) and looked up by
//! name. When the lineage is known to its end (or to a class outside the
//! project) and declares no `m`, the call stays unresolved: another class's
//! `m` is not what runs. A parent that names no single project class leaves
//! the call to the other strategies.

use std::sync::OnceLock;

use regex::Regex;

use crate::resolution::line_index::Lines;
use crate::resolution::python_scope;
use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::{EdgeKind, Language, Node, NodeKind, receiver_was_dropped};

/// How many classes up a lineage is followed.
const MAX_DEPTH: usize = 16;

/// How a JS/TS or Python call recorded under a bare name is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::resolution::name_matcher) enum BareCall {
    /// `this.m()` / `self.m()`.
    OnOwnInstance,
    /// `m()`: a function, a class, or a callable value; never a method.
    Function,
}

impl BareCall {
    /// The shape of a JS/TS or Python call recorded under a bare name; `None`
    /// for other references, or when the call site cannot be read.
    pub(in crate::resolution::name_matcher) fn of(
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
    ) -> Option<BareCall> {
        let receiver = match reference.language {
            Language::Typescript | Language::Tsx | Language::Javascript | Language::Jsx => "this",
            Language::Python => "self",
            _ => return None,
        };
        let name = reference.reference_name.as_str();
        if reference.reference_kind != EdgeKind::Calls
            || receiver_was_dropped(reference.metadata.as_ref())
            || name.is_empty()
            || !name.chars().all(is_name_char)
        {
            return None;
        }
        let source = context.read_file_arc(&reference.file_path)?;
        let lines = Lines::of(&source);
        let line = lines.get((reference.line as usize).checked_sub(1)?)?;
        let at = line.get(reference.column as usize..)?;
        if ends_name(at.strip_prefix(name)) {
            return Some(BareCall::Function);
        }
        let rest = at.strip_prefix(receiver)?.trim_start();
        let rest = rest
            .strip_prefix("?.")
            .or_else(|| rest.strip_prefix('.'))?
            .trim_start();
        ends_name(rest.strip_prefix(name)).then_some(BareCall::OnOwnInstance)
    }
}

/// Whether a bare call can run `node`: not a method, and not a function
/// nested in another function unless the call is inside that function.
pub(in crate::resolution::name_matcher) fn bare_call_reaches(
    node: &Node,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> bool {
    if node.kind == NodeKind::Method {
        return false;
    }
    if reference.language == Language::Python
        && !python_scope::file_reachable(node, reference, context)
    {
        return false;
    }
    let outer = context
        .scopes_enclosing_line(&node.file_path, node.start_line)
        .into_iter()
        .find(|scope| scope.id != node.id);
    match outer {
        Some(outer) if matches!(outer.kind, NodeKind::Function | NodeKind::Method) => {
            outer.file_path == reference.file_path
                && (outer.start_line..=outer.end_line).contains(&reference.line)
        }
        _ => true,
    }
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The text after a name, if any, starts no longer name.
fn ends_name(after: Option<&str>) -> bool {
    after.is_some_and(|after| !after.starts_with(is_name_char))
}

/// Decide a Swift `Self.m()` call: `m` of the type the call is written in (one of its
/// extensions included), else nothing. `None` for any other reference.
pub(in crate::resolution::name_matcher) fn match_swift_self_type_call(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    if reference.language != Language::Swift || reference.reference_kind != EdgeKind::Calls {
        return None;
    }
    let method = reference.reference_name.strip_prefix("Self.")?;
    if method.is_empty() || !method.chars().all(is_name_char) {
        return None;
    }
    let owner = context
        .scopes_enclosing_line(&reference.file_path, reference.line)
        .into_iter()
        .find(|scope| {
            matches!(
                scope.kind,
                NodeKind::Class | NodeKind::Struct | NodeKind::Enum | NodeKind::Interface
            )
        });
    Some(owner.and_then(|owner| {
        super::resolve_method_on_type(
            &owner.name,
            method,
            reference,
            context,
            0.9,
            ResolvedBy::InstanceMethod,
            None,
        )
    }))
}

/// Decide a `this.m()` / `self.m()` call: `Some(result)` is final, `None`
/// leaves the call to the other strategies.
pub(in crate::resolution::name_matcher) fn match_own_instance_call(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    if BareCall::of(reference, context)? != BareCall::OnOwnInstance {
        return None;
    }
    let name = reference.reference_name.as_str();
    let class = context
        .scopes_enclosing_line(&reference.file_path, reference.line)
        .into_iter()
        .find(|scope| scope.kind == NodeKind::Class)?;
    let mut pending = vec![class];
    let mut seen: Vec<String> = Vec::new();
    while let Some(class) = pending.pop() {
        if seen.len() == MAX_DEPTH {
            return None;
        }
        if seen.contains(&class.id) {
            continue;
        }
        seen.push(class.id.clone());
        let qualified = format!("{}::{name}", class.qualified_name);
        if let Some(method) = context
            .get_nodes_in_file_named(&class.file_path, name)
            .into_iter()
            .find(|node| {
                node.qualified_name == qualified
                    && matches!(node.kind, NodeKind::Method | NodeKind::Property)
            })
        {
            return Some(Some(ResolvedRef {
                original: reference.clone(),
                target_node_id: method.id,
                confidence: 0.9,
                resolved_by: ResolvedBy::InstanceMethod,
            }));
        }
        for parent in parents(&class, context)? {
            match project_class(&parent, &class, context) {
                Parent::Project(node) => pending.push(*node),
                Parent::Outside => {}
                Parent::Unknown => return None,
            }
        }
    }
    Some(None)
}

/// The names `class`'s header gives as its parents, last path segment only;
/// `None` when the header cannot be read.
fn parents(class: &Node, context: &dyn ResolutionContext) -> Option<Vec<String>> {
    let source = context.read_file_arc(&class.file_path)?;
    let lines = Lines::of(&source);
    let start = (class.start_line as usize).checked_sub(1)?;
    let header = lines.join(start..start + 8);
    if class.language == Language::Python {
        let Some(bases) = python_header_re()
            .captures(&header)
            .filter(|captures| captures[1] == class.name)
        else {
            return Some(Vec::new());
        };
        let Some(bases) = bases.get(2) else {
            return Some(Vec::new());
        };
        let bases = brackets_re().replace_all(bases.as_str(), "");
        return Some(
            bases
                .split(',')
                .map(str::trim)
                .filter(|base| !base.is_empty() && !base.contains('=') && *base != "object")
                .map(last_segment)
                .collect(),
        );
    }
    let captures = class_name_re().captures(&header)?;
    if captures[1] != class.name {
        return None;
    }
    let rest = &header[captures.get(0)?.end()..];
    let rest = &rest[..rest.find('{')?];
    let rest = skip_type_parameters(rest.trim_start());
    Some(
        extends_re()
            .captures(rest)
            .map(|parent| vec![last_segment(&parent[1])])
            .unwrap_or_default(),
    )
}

/// `text` past a leading `<…>`.
fn skip_type_parameters(text: &str) -> &str {
    if !text.starts_with('<') {
        return text;
    }
    let mut depth = 0usize;
    for (at, c) in text.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return &text[at + 1..];
                }
            }
            _ => {}
        }
    }
    ""
}

fn last_segment(path: &str) -> String {
    path.rsplit('.').next().unwrap_or(path).trim().to_string()
}

enum Parent {
    Project(Box<Node>),
    /// No project class has the name: a library's.
    Outside,
    /// Several project classes have it.
    Unknown,
}

fn project_class(name: &str, child: &Node, context: &dyn ResolutionContext) -> Parent {
    let classes: Vec<Node> = context
        .get_nodes_by_name(name)
        .into_iter()
        .filter(|node| {
            node.kind == NodeKind::Class
                && crate::resolution::call_target::share_runtime(node.language, child.language)
        })
        .collect();
    let mut same_file = classes
        .iter()
        .filter(|node| node.file_path == child.file_path);
    match (same_file.next(), same_file.next(), classes.as_slice()) {
        (_, _, []) => Parent::Outside,
        (Some(node), None, _) | (None, None, [node]) => Parent::Project(Box::new(node.clone())),
        _ => Parent::Unknown,
    }
}

/// `class Name`, in a JS/TS class header.
fn class_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bclass\s+([A-Za-z_$][\w$]*)").expect("valid regex"))
}

/// `extends Base`, after the class name and its type parameters.
fn extends_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*extends\s+([A-Za-z_$][\w$.]*)").expect("valid regex"))
}

/// `class Name(Base, metaclass=M):`: the name and the bases.
fn python_header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\bclass\s+([A-Za-z_]\w*)\s*(?:\[[^\]]*\])?\s*(?:\(([^)]*)\))?\s*:")
            .expect("valid regex")
    })
}

/// A subscript (`Generic[K, V]`), whose commas separate no bases.
fn brackets_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[[^\[\]]*\]").expect("valid regex"))
}
