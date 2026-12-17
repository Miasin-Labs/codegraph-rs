//! What a call can land on.
//!
//! A `calls` edge names code that runs. Name-based strategies find every node
//! sharing the callee's name, and without a filter they pick bindings and
//! data: a PHP `use function config;` import node attracted every `config()`
//! in the project, a global `session()` landed on some class's `$session`
//! field, and `redirect()` in PHP landed on a Vue function. Strategies admit a
//! candidate only when [`admits`] holds, so the resolver tries the next
//! candidate or leaves the call unresolved.
//!
//! Framework resolvers are not held to this: they are the deliberate bridges
//! between languages (Tauri IPC, Swift/ObjC, React Native, Salesforce LWC).
//! The template synthesizers (JSX children, Vue tags and handlers) keep to
//! [`share_runtime`]: a `<Divider>` in a Vue template is never a PHP class.

use crate::resolution::line_index::Lines;
use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::{
    BASE_INITIALIZER,
    EdgeKind,
    Language,
    Node,
    NodeKind,
    SCOPE_EXIT,
    has_marker,
    receiver_was_dropped,
};

/// Whether `reference` may resolve to `target` when found by `resolved_by`.
/// Only calls are constrained.
pub(crate) fn admits(reference: &UnresolvedRef, target: &Node, resolved_by: ResolvedBy) -> bool {
    if reference.reference_kind != EdgeKind::Calls {
        return true;
    }
    let kind_admitted = match target.kind {
        // A binding of a name, never its definition.
        NodeKind::Import | NodeKind::Export => false,
        // A value is called only where it is in scope: its own file, or
        // brought in by an import. PHP and Java call syntax never runs one.
        NodeKind::Field | NodeKind::Property | NodeKind::Constant | NodeKind::Variable => {
            !matches!(reference.language, Language::Php | Language::Java)
                && (target.file_path == reference.file_path || resolved_by == ResolvedBy::Import)
        }
        // Go has no implicit receiver: `check(x)` runs a function or a
        // closure, never some type's `check` method.
        NodeKind::Method if reference.language == Language::Go => {
            reference.reference_name.contains('.')
                || receiver_was_dropped(reference.metadata.as_ref())
        }
        // `FuncClass(FC_Far | FC_Private)` converts to the enum: it runs nothing.
        NodeKind::Enum if is_c_family(reference.language) => false,
        // A macro `#define`d in a source file exists only in that translation unit, and so does
        // a `static` free function defined there (internal linkage).
        NodeKind::Macro if is_c_family(target.language) && !is_c_header(&target.file_path) => {
            target.file_path == reference.file_path
        }
        NodeKind::Function
            if is_c_family(target.language)
                && target.is_static == Some(true)
                && !is_c_header(&target.file_path) =>
        {
            target.file_path == reference.file_path
        }
        _ => true,
    };
    // Rust reaches C only through an `extern` block, whose declaration is the Rust item a call
    // lands on; a C function itself is never one (`@call(..)` in a macro is no call of a test's
    // `call` in `test.c`).
    let rust_into_c = reference.language == Language::Rust
        && matches!(
            target.language,
            Language::C | Language::Cpp | Language::Objc
        );
    kind_admitted && !rust_into_c && share_runtime(reference.language, target.language)
}

/// Whether a strategy's `result` may stand: [`admits`] and [`call_reaches`] for its target.
pub(crate) fn admits_resolved(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    result: &ResolvedRef,
) -> bool {
    reference.reference_kind != EdgeKind::Calls
        || context
            .get_node_by_id(&result.target_node_id)
            .is_none_or(|target| {
                admits(reference, &target, result.resolved_by)
                    && call_reaches(reference, context, &target)
            })
}

/// The per-language rules a call's written shape puts on its target: a bare C/C++ call
/// ([`cpp_bare_call_reaches`]), a Swift initializer ([`swift_init_reaches`]).
pub(crate) fn call_reaches(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    target: &Node,
) -> bool {
    cpp_bare_call_reaches(reference, context, target)
        && swift_init_reaches(reference, context, target)
}

/// A Swift initializer runs only for the type the call names: `Foo.init(..)` one of `Foo`'s,
/// `self.init(..)` (recorded as bare `init`) one of the enclosing type's, an extension's
/// included. `.init(..)` and `value.init(..)` name no type the index knows; a type whose
/// initializer is synthesized (memberwise) has none to land on.
fn swift_init_reaches(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    target: &Node,
) -> bool {
    if reference.language != Language::Swift || target.name != "init" {
        return true;
    }
    let named = match reference.reference_name.rsplit_once('.') {
        Some((owner, _)) if owner.starts_with(char::is_uppercase) => owner.to_string(),
        Some(_) => return false,
        None => match context
            .scopes_enclosing_line(&reference.file_path, reference.line)
            .into_iter()
            .find(|scope| {
                matches!(
                    scope.kind,
                    NodeKind::Class | NodeKind::Struct | NodeKind::Enum | NodeKind::Interface
                )
            }) {
            Some(scope) => scope.name,
            None => return false,
        },
    };
    let last = |path: &str| path.rsplit(['.', ':']).next().unwrap_or(path).to_string();
    owner_of(&target.qualified_name).is_some_and(|owner| last(owner) == last(&named))
}

fn is_c_family(language: Language) -> bool {
    matches!(language, Language::C | Language::Cpp)
}

/// A file other files `#include`: a header, or an include fragment (`.inc`, `.def`).
fn is_c_header(path: &str) -> bool {
    let extension = path.rsplit_once('.').map_or("", |(_, ext)| ext);
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "h" | "hh" | "hpp" | "hxx" | "h++" | "inc" | "def" | "ipp" | "tpp" | "inl" | "cuh"
    )
}

/// How many classes up a C++ lineage is followed.
const MAX_CPP_LINEAGE: usize = 8;

/// A bare C/C++ call `f(..)` runs a method only through the implicit `this`: from a method of
/// the method's own class or of a class deriving from it. A parameter or local named `F`, or a
/// free function's call, never runs another class's `F`.
fn cpp_bare_call_reaches(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    target: &Node,
) -> bool {
    let metadata = reference.metadata.as_ref();
    // `D() : Base(k)` constructs a base: a class `D` derives from (or `D`, delegating).
    if has_marker(metadata, BASE_INITIALIZER) {
        return matches!(target.kind, NodeKind::Class | NodeKind::Struct)
            && in_caller_lineage(reference, context, &target.name);
    }
    // A local's end of scope runs its type's destructor, nothing else of the name.
    if has_marker(metadata, SCOPE_EXIT) {
        return target.kind == NodeKind::Method && target.name == reference.reference_name;
    }
    let name = reference.reference_name.as_str();
    if !is_c_family(reference.language)
        || target.kind != NodeKind::Method
        || name.contains("::")
        || name.contains('.')
        || name.contains("->")
        || receiver_was_dropped(metadata)
    {
        return true;
    }
    let Some(wanted) = owner_of(&target.qualified_name) else {
        return true;
    };
    // An owner that is no project class is a namespace: its functions are free functions.
    if cpp_classes(wanted, &target.file_path, context).is_empty()
        || !written_bare(reference, context)
    {
        return true;
    }
    in_caller_lineage(reference, context, wanted)
}

/// Whether the class of the method holding `reference` is `wanted` or derives from it.
fn in_caller_lineage(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    wanted: &str,
) -> bool {
    let caller = context.get_node_by_id(&reference.from_node_id);
    let Some(caller) = caller.filter(|caller| caller.kind == NodeKind::Method) else {
        return false;
    };
    let Some(start) = owner_of(&caller.qualified_name) else {
        return false;
    };
    start == wanted
        || cpp_lineage(start, &caller.file_path, context)
            .iter()
            .any(|base| base == wanted)
}

/// The classes `class` derives from, nearest first, up to [`MAX_CPP_LINEAGE`] of them (bases
/// read from the class headers; `file` picks among same-named classes).
pub(crate) fn cpp_lineage(class: &str, file: &str, context: &dyn ResolutionContext) -> Vec<String> {
    let mut lineage: Vec<String> = Vec::new();
    let mut pending: std::collections::VecDeque<String> = cpp_bases(class, file, context).into();
    while let Some(base) = pending.pop_front() {
        if base == class || lineage.contains(&base) || lineage.len() >= MAX_CPP_LINEAGE {
            continue;
        }
        pending.extend(cpp_bases(&base, file, context));
        lineage.push(base);
    }
    lineage
}

/// The class owning `qualified` (`Outer::Type<T>::f` → `Type`).
fn owner_of(qualified: &str) -> Option<&str> {
    let (owner, _) = qualified.rsplit_once("::")?;
    let owner = owner.rsplit("::").next().unwrap_or(owner);
    Some(owner.split('<').next().unwrap_or(owner).trim())
}

/// Whether the call is written as a bare name at its recorded position (`f(..)`), not after a
/// receiver extraction left out (`Elements[I]->f(..)` is recorded as `f` too).
fn written_bare(reference: &UnresolvedRef, context: &dyn ResolutionContext) -> bool {
    let Some(source) = context.read_file_arc(&reference.file_path) else {
        return false;
    };
    let lines = Lines::of(&source);
    let Some(line) = (reference.line as usize)
        .checked_sub(1)
        .and_then(|index| lines.get(index))
    else {
        return false;
    };
    line.get(reference.column as usize..)
        .and_then(|at| at.strip_prefix(reference.reference_name.as_str()))
        .is_some_and(|after| !after.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
}

/// The project's C/C++ classes and structs named `class`: the ones defined in `file` when there
/// are any, else all.
fn cpp_classes(class: &str, file: &str, context: &dyn ResolutionContext) -> Vec<Node> {
    let mut found: Vec<Node> = [NodeKind::Class, NodeKind::Struct]
        .into_iter()
        .flat_map(|kind| context.get_nodes_by_name_and_kind(class, kind))
        .filter(|node| is_c_family(node.language))
        .collect();
    if found.iter().any(|node| node.file_path == file) {
        found.retain(|node| node.file_path == file);
    }
    found
}

/// The base classes named in `class`'s header (`class D : public B<T>, private C {`), each by
/// its last segment.
fn cpp_bases(class: &str, file: &str, context: &dyn ResolutionContext) -> Vec<String> {
    let mut bases = Vec::new();
    for node in cpp_classes(class, file, context) {
        let (Some(start), Some(source)) = (node.start_byte, context.read_file_arc(&node.file_path))
        else {
            continue;
        };
        let header = source.get(start as usize..).unwrap_or_default();
        let header = &header[..header.find(['{', ';']).unwrap_or(header.len())];
        bases.extend(base_clause(header));
    }
    bases
}

/// The base names after a class header's top-level `:`.
fn base_clause(header: &str) -> Vec<String> {
    let mut depth = 0usize;
    let mut colon = None;
    let bytes = header.as_bytes();
    for (at, c) in header.char_indices() {
        match c {
            '<' | '(' => depth += 1,
            '>' | ')' => depth = depth.saturating_sub(1),
            ':' if depth == 0
                && bytes.get(at + 1) != Some(&b':')
                && (at == 0 || bytes[at - 1] != b':') =>
            {
                colon = Some(at);
                break;
            }
            _ => {}
        }
    }
    let Some(colon) = colon else {
        return Vec::new();
    };
    let mut bases = Vec::new();
    let mut current = String::new();
    depth = 0;
    for c in header[colon + 1..].chars().chain(std::iter::once(',')) {
        match c {
            '<' => {
                depth += 1;
                current.push(c);
            }
            '>' => {
                depth = depth.saturating_sub(1);
                current.push(c);
            }
            ',' if depth == 0 => {
                let name = current
                    .split_whitespace()
                    .find(|word| !matches!(*word, "public" | "protected" | "private" | "virtual"))
                    .unwrap_or_default();
                let name = name.split('<').next().unwrap_or(name);
                let name = name.rsplit("::").next().unwrap_or(name);
                if !name.is_empty() {
                    bases.push(name.to_string());
                }
                current.clear();
            }
            _ => current.push(c),
        }
    }
    bases
}

/// Whether code in `a` can call code in `b` by name. A reference stored
/// without a language reads back as `Unknown`, which excludes nothing.
pub(crate) fn share_runtime(a: Language, b: Language) -> bool {
    a == Language::Unknown || b == Language::Unknown || runtime(a) == runtime(b)
}

/// The languages that call each other's code by name share a runtime: JS and
/// TS with the component formats that embed them, the JVM and .NET languages,
/// and C, C++, Objective-C, Swift and Rust through the C ABI. Every other
/// language calls only itself.
#[derive(PartialEq, Eq)]
enum Runtime {
    Web,
    Jvm,
    Dotnet,
    Native,
    Lua,
    Shell,
    Cfml,
    Evm,
    Salesforce,
    Own(Language),
}

fn runtime(language: Language) -> Runtime {
    match language {
        Language::Typescript
        | Language::Javascript
        | Language::Tsx
        | Language::Jsx
        | Language::Arkts
        | Language::Vue
        | Language::Svelte
        | Language::Astro
        | Language::Html
        | Language::Aura => Runtime::Web,
        Language::Java | Language::Kotlin | Language::Scala => Runtime::Jvm,
        Language::Csharp | Language::Razor | Language::Vbnet => Runtime::Dotnet,
        Language::C | Language::Cpp | Language::Objc | Language::Swift | Language::Rust => {
            Runtime::Native
        }
        Language::Lua | Language::Luau => Runtime::Lua,
        Language::Bash | Language::Zsh | Language::Fish => Runtime::Shell,
        Language::Cfml | Language::Cfscript | Language::Cfquery => Runtime::Cfml,
        Language::Solidity | Language::Vyper | Language::Fe => Runtime::Evm,
        Language::Apex | Language::Visualforce => Runtime::Salesforce,
        other => Runtime::Own(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_class_header_names_its_bases() {
        assert_eq!(
            base_clause("class Derived : public Base<T, U>, private ns::Mixin "),
            ["Base", "Mixin"]
        );
        assert_eq!(
            base_clause("template <typename D, typename A> struct AbstractManglingParser "),
            Vec::<String>::new()
        );
        assert_eq!(base_clause("struct X : virtual public std::Y"), ["Y"]);
        assert_eq!(base_clause("class ns::Outer::Inner : Base"), ["Base"]);
    }

    #[test]
    fn a_method_is_owned_by_its_last_class() {
        assert_eq!(
            owner_of("AbstractManglingParser<D, A>::make"),
            Some("AbstractManglingParser")
        );
        assert_eq!(owner_of("Outer::Inner::f"), Some("Inner"));
        assert_eq!(owner_of("free"), None);
    }
}
