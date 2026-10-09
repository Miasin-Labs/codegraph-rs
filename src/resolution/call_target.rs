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

use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::{EdgeKind, Language, Node, NodeKind, receiver_was_dropped};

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
        // `a.b().m()` runs a method: JS/TS and Go have no nested namespaces
        // a function could be reached through.
        NodeKind::Function => {
            !(receiver_was_dropped(reference.metadata.as_ref())
                && matches!(
                    reference.language,
                    Language::Typescript
                        | Language::Tsx
                        | Language::Javascript
                        | Language::Jsx
                        | Language::Go
                ))
        }
        _ => true,
    };
    kind_admitted && share_runtime(reference.language, target.language)
}

/// Whether a strategy's `result` may stand: [`admits`] for its target.
pub(crate) fn admits_resolved(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
    result: &ResolvedRef,
) -> bool {
    reference.reference_kind != EdgeKind::Calls
        || context
            .get_node_by_id(&result.target_node_id)
            .is_none_or(|target| admits(reference, &target, result.resolved_by))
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
