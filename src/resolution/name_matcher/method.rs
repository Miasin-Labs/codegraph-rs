//! Method-call matching strategy.

use super::guess::{self, Guess};
use super::library_methods::is_library_method_name;
use super::receiver::{
    infer_cpp_receiver_type,
    infer_java_field_receiver_type,
    infer_local_receiver_type,
    match_go_field_chain_call,
    resolve_method_on_type,
};
use super::rust_method;
use super::support::{
    capitalize_first,
    colon_call_re,
    cpp_operator_call_re,
    dot_call_re,
    lua_colon_call_re,
    php_property_call_re,
    r_dollar_call_re,
    split_camel_case,
};
use crate::resolution::jvm_scope;
use crate::resolution::types::{ResolutionContext, ResolvedBy, ResolvedRef, UnresolvedRef};
use crate::types::{Language, Node, NodeKind};

/// True when `type_name` names a project type node (a class/struct/union/
/// interface/trait/protocol/enum) in a compatible language — i.e. the graph
/// actually indexed such a type. When receiver-type inference yields a type
/// that is NOT a project type (an external/built-in such as `Map`/`Set`/
/// `Promise`), a same-named project method must not become a guessed edge
/// (#1566).
fn is_project_type(
    type_name: &str,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> bool {
    context.get_nodes_by_name(type_name).iter().any(|node| {
        node.language == reference.language
            && matches!(
                node.kind,
                NodeKind::Class
                    | NodeKind::Struct
                    | NodeKind::Union
                    | NodeKind::Interface
                    | NodeKind::Trait
                    | NodeKind::Protocol
                    | NodeKind::Enum
                    | NodeKind::TypeAlias
            )
    })
}

/// Try to resolve by method name on a class/object
pub fn match_method_call(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    // Parse method call patterns like "obj.method" or "Class::method".
    // C++ operator overloads reach the resolver as `a.operator+` (explicit
    // `a.operator+(b)` #1247, and infix/subscript `a + b` / `a[i]` #1258) —
    // the operator's symbol chars fail the word-only method part, so admit the
    // C++ operator form explicitly (tried after the plain pattern).
    let dot_match = dot_call_re()
        .captures(&reference.reference_name)
        .or_else(|| {
            (reference.language == Language::Cpp)
                .then(|| cpp_operator_call_re().captures(&reference.reference_name))
                .flatten()
        });
    let is_dot_match = dot_match.is_some();
    let colon_match = colon_call_re().captures(&reference.reference_name);
    let lua_colon_match = matches!(reference.language, Language::Lua | Language::Luau)
        .then(|| lua_colon_call_re().captures(&reference.reference_name))
        .flatten();
    let r_dollar_match = (reference.language.as_str() == "r")
        .then(|| r_dollar_call_re().captures(&reference.reference_name))
        .flatten();
    if reference.language == Language::Php
        && let Some(captures) = php_property_call_re().captures(&reference.reference_name)
    {
        let receiver = captures.get(1)?.as_str();
        let method = captures.get(2)?.as_str();
        let inferred_type = infer_local_receiver_type(receiver, reference, context)?;
        return resolve_method_on_type(
            &inferred_type,
            method,
            reference,
            context,
            0.9,
            ResolvedBy::InstanceMethod,
            None,
        );
    }
    let inferable_receiver = is_dot_match || lua_colon_match.is_some() || r_dollar_match.is_some();

    let caps = dot_match
        .or(colon_match)
        .or(lua_colon_match)
        .or(r_dollar_match)?;

    let object_or_class = caps.get(1).map(|m| m.as_str()).unwrap_or("");
    let method_name = caps.get(2).map(|m| m.as_str()).unwrap_or("");

    // Apex identifiers are case-insensitive; every method-name comparison in
    // the strategies below folds case for Apex references and stays exact for
    // everything else.
    let apex = reference.language == Language::Apex;
    let names_eq = |a: &str, b: &str| -> bool {
        if apex {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };

    // Rust: resolve on the receiver's or path's type, and never guess a
    // std-named method onto another type (see `rust_method`).
    if reference.language == Language::Rust {
        let decided = if is_dot_match {
            rust_method::match_instance_call(object_or_class, method_name, reference, context)
        } else {
            rust_method::match_type_path_call(object_or_class, method_name, reference, context)
        };
        if let Some(decided) = decided {
            return decided;
        }
    } else if inferable_receiver {
        let inferred_type = if reference.language == Language::Cpp && is_dot_match {
            infer_cpp_receiver_type(object_or_class, reference, context)
        } else {
            infer_local_receiver_type(object_or_class, reference, context)
        };
        if let Some(inferred_type) = inferred_type {
            let imports = context.get_import_mappings(&reference.file_path, reference.language);
            let imported_fqn = matches!(reference.language, Language::Java | Language::Kotlin)
                .then(|| {
                    imports
                        .iter()
                        .find(|mapping| mapping.local_name == inferred_type)
                        .map(|mapping| mapping.source.as_str())
                })
                .flatten();
            let typed_match = resolve_method_on_type(
                &inferred_type,
                method_name,
                reference,
                context,
                0.9,
                ResolvedBy::InstanceMethod,
                imported_fqn,
            );
            if typed_match.is_some() {
                return typed_match;
            }
            // #1566: receiver-type inference proved the receiver's type, but no
            // project method lives on it. When that type is NOT a project class
            // (an external/built-in such as `Map`/`Set`/`Promise` — a local
            // `const values = new Map(); values.get(...)`), the receiver is
            // external, so a sole same-named project method must not become a
            // guessed edge. Stay unresolved instead of falling through to the
            // name-similarity strategies below. A genuine project type whose
            // method simply wasn't found here still falls through, preserving
            // its existing recall.
            if !is_project_type(&inferred_type, reference, context) {
                return None;
            }
        }
    }

    if reference.language == Language::Go && is_dot_match && object_or_class.contains('.') {
        return match_go_field_chain_call(object_or_class, method_name, reference, context);
    }

    // Java/Kotlin: receiver may be a field whose name doesn't match the type by
    // Java naming convention (`userbo` → class `UserBO`, abbreviated). Look up
    // the field in the enclosing class to get its declared type, then resolve
    // the method on that type. Covers Spring `@Resource`/`@Autowired` field
    // injection where the field type is the concrete bean class.
    if (reference.language == Language::Java || reference.language == Language::Kotlin)
        && is_dot_match
        && let Some(inferred_type) =
            infer_java_field_receiver_type(object_or_class, reference, context)
    {
        // When two classes share the same simple name, the caller file's
        // import is the only signal that names WHICH one — pass the
        // imported FQN so resolve_method_on_type can disambiguate (#314).
        let imports = context.get_import_mappings(&reference.file_path, reference.language);
        let imported_fqn = imports
            .iter()
            .find(|i| i.local_name == inferred_type)
            .map(|i| i.source.clone());
        let typed_match = resolve_method_on_type(
            &inferred_type,
            method_name,
            reference,
            context,
            0.9,
            ResolvedBy::InstanceMethod,
            imported_fqn.as_deref(),
        );
        if typed_match.is_some() {
            return typed_match;
        }
    }

    // The receiver names a class (`Store.get`), or is an instance named
    // after its class (`permissionEngine.check` on `PermissionEngine`).
    let mut class_candidates = context.get_nodes_by_name(object_or_class);
    class_candidates.sort_by_key(|node| node.file_path != reference.file_path);

    // Apex: case-folded receiver lookup when the exact one finds nothing
    // (`accountservice.create` → class `AccountService`). Restricted to Apex
    // nodes; this also covers instance variables (`acctService` folds onto
    // `AcctService`).
    if apex && class_candidates.is_empty() {
        class_candidates = context
            .get_nodes_by_lower_name(&object_or_class.to_lowercase())
            .into_iter()
            .filter(|n| n.language == Language::Apex)
            .collect();
    }

    let mut class_candidate_order: Vec<&Node> = Vec::new();
    if let Some(scoped) = jvm_scope::scoped_candidates(reference, context, &class_candidates) {
        class_candidate_order.extend(scoped.nodes);
    }
    for class_node in &class_candidates {
        if !class_candidate_order
            .iter()
            .any(|ordered| ordered.id == class_node.id)
        {
            class_candidate_order.push(class_node);
        }
    }

    let capitalized_receiver = capitalize_first(object_or_class);
    let mut instance_classes = if capitalized_receiver != object_or_class {
        context.get_nodes_by_name(&capitalized_receiver)
    } else {
        Vec::new()
    };
    instance_classes.sort_by_key(|node| node.file_path != reference.file_path);

    let receiver_classes = [
        (
            class_candidate_order,
            Guess::ClassNamed,
            ResolvedBy::QualifiedName,
        ),
        (
            instance_classes.iter().collect(),
            Guess::InstanceNamed,
            ResolvedBy::InstanceMethod,
        ),
    ];
    for (classes, guess, resolved_by) in receiver_classes {
        for class_node in classes {
            if !matches!(
                class_node.kind,
                NodeKind::Class
                    | NodeKind::Struct
                    | NodeKind::Union
                    | NodeKind::Interface
                    | NodeKind::Enum
            ) || class_node.language != reference.language
            {
                continue;
            }
            let candidates =
                methods_named_in_file(context, &class_node.file_path, method_name, apex);
            // The class is a whole segment of the method's qualified name: `T` names
            // `T::log`, never `Telemetry::log`.
            let method_node = candidates.iter().find(|n| {
                n.kind == NodeKind::Method
                    && names_eq(&n.name, method_name)
                    && n.qualified_name
                        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                        .any(|segment| names_eq(segment, &class_node.name))
            });
            if let Some(method_node) = method_node {
                return Some(ResolvedRef {
                    original: reference.clone(),
                    target_node_id: method_node.id.clone(),
                    confidence: guess::confidence(reference.language, guess)?,
                    resolved_by,
                });
            }
        }
    }

    // The method of that name elsewhere: the only one, else the one whose
    // class shares the most words with the receiver (`permissionEngine` →
    // `PermissionRuleEngine`). Not when the standard library has a method of
    // that name: an untyped receiver more likely runs it.
    if !method_name.is_empty() {
        let mut method_candidates = context.get_nodes_by_name(method_name);
        // Apex case-folded fallback, mirroring the receiver retry above.
        if apex && method_candidates.is_empty() {
            method_candidates = context
                .get_nodes_by_lower_name(&method_name.to_lowercase())
                .into_iter()
                .filter(|n| n.language == Language::Apex)
                .collect();
        }
        let methods: Vec<&Node> = method_candidates
            .iter()
            .filter(|n| n.kind == NodeKind::Method && names_eq(&n.name, method_name))
            .collect();

        // Filter to same-language candidates first
        let same_language_methods: Vec<&Node> = methods
            .iter()
            .filter(|m| m.language == reference.language)
            .copied()
            .collect();
        let target_methods: &[&Node] = if !same_language_methods.is_empty() {
            &same_language_methods
        } else {
            &methods
        };

        let library = is_library_method_name(reference.language, method_name);
        if target_methods.len() == 1 && target_methods[0].language == reference.language {
            let confidence =
                guess::confidence(reference.language, Guess::SoleMethod).filter(|_| !library)?;
            return Some(ResolvedRef {
                original: reference.clone(),
                target_node_id: target_methods[0].id.clone(),
                confidence,
                resolved_by: ResolvedBy::InstanceMethod,
            });
        }

        let word_overlap = guess::confidence(reference.language, Guess::WordOverlap)
            .filter(|_| !library && target_methods.len() > 1);
        if let Some(confidence) = word_overlap {
            let receiver_words = split_camel_case(object_or_class);
            let mut best_match: Option<&Node> = None;
            let mut best_score: i64 = 0;

            for &method in target_methods {
                let class_words = split_camel_case(&method.qualified_name);
                let mut score = receiver_words
                    .iter()
                    .filter(|w| {
                        class_words
                            .iter()
                            .any(|cw| cw.to_lowercase() == w.to_lowercase())
                    })
                    .count() as i64;
                // Bonus for same language
                if method.language == reference.language {
                    score += 1;
                }
                if score > best_score {
                    best_score = score;
                    best_match = Some(method);
                }
            }

            if let Some(best) = best_match
                && best_score >= 2
            {
                return Some(ResolvedRef {
                    original: reference.clone(),
                    target_node_id: best.id.clone(),
                    confidence,
                    resolved_by: ResolvedBy::InstanceMethod,
                });
            }
        }
    }

    None
}

/// The nodes of `file_path` that may be `method_name` (any case for Apex),
/// by name lookup — per reference and class candidate, so never a copy of
/// every node in the file. Callers still compare names exactly.
fn methods_named_in_file(
    context: &dyn ResolutionContext,
    file_path: &str,
    method_name: &str,
    ignore_case: bool,
) -> Vec<Node> {
    if ignore_case {
        let mut nodes = context.get_nodes_by_lower_name(&method_name.to_lowercase());
        nodes.retain(|node| node.file_path == file_path);
        nodes
    } else {
        context.get_nodes_in_file_named(file_path, method_name)
    }
}
