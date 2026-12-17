use super::SnapshotContext;
use crate::resolution::resolver::context::{
    is_js_ts_language,
    is_low_value_js_ts_resolution_source,
};
use crate::resolution::resolver::policy::{
    APEX_BUILT_IN_METHODS,
    APEX_SYSTEM_TYPES,
    BASH_BUILT_INS,
    C_BUILT_INS,
    C_CPP_STDLIB_CALLS,
    CPP_BUILT_INS,
    GO_BUILT_INS,
    GO_STDLIB_PACKAGES,
    JS_BUILT_INS,
    JVM_NAMESPACE_SEGMENTS,
    JVM_STDLIB_EXTERNAL_CALLS,
    JVM_STDLIB_IMPORT_PREFIXES,
    JVM_STDLIB_TYPES,
    PASCAL_BUILT_INS,
    PASCAL_UNIT_PREFIXES,
    PYTHON_BUILT_IN_METHODS,
    PYTHON_BUILT_IN_TYPES,
    PYTHON_BUILT_INS,
    REACT_HOOKS,
    capitalize_first,
    has_any_possible_match_by,
};
use crate::resolution::types::{ResolutionContext, UnresolvedRef};
use crate::types::{EdgeKind, Language};

impl SnapshotContext {
    pub(in crate::resolution::resolver) fn is_built_in_or_external(
        &self,
        reference: &UnresolvedRef,
    ) -> bool {
        let name = reference.reference_name.as_str();
        if is_low_value_js_ts_resolution_source(reference) {
            return true;
        }
        let is_js_ts = is_js_ts_language(reference.language);

        if is_js_ts && JS_BUILT_INS.contains(name) {
            return true;
        }
        if is_js_ts
            && (name.starts_with("console.")
                || name.starts_with("Math.")
                || name.starts_with("JSON."))
        {
            return true;
        }
        if is_js_ts && REACT_HOOKS.contains(name) {
            return true;
        }
        if reference.language == Language::Arkts && matches!(name, "$r" | "$rawfile") {
            return true;
        }
        if reference.language == Language::Python && PYTHON_BUILT_INS.contains(name) {
            return true;
        }
        if reference.language == Language::Python {
            if let Some(dot_idx) = name.find('.')
                && dot_idx > 0
            {
                let receiver = &name[..dot_idx];
                let method = &name[dot_idx + 1..];
                if PYTHON_BUILT_IN_TYPES.contains(receiver) {
                    return true;
                }
                if PYTHON_BUILT_IN_METHODS.contains(method) {
                    let capitalized = capitalize_first(receiver);
                    if !self.known_has(&capitalized) {
                        return true;
                    }
                }
            }
            if PYTHON_BUILT_IN_METHODS.contains(name) && !self.known_has(name) {
                return true;
            }
        }

        if reference.language == Language::Go {
            if let Some(dot_idx) = name.find('.')
                && dot_idx > 0
            {
                let pkg = &name[..dot_idx];
                if GO_STDLIB_PACKAGES.contains(pkg) {
                    return true;
                }
            }
            if GO_BUILT_INS.contains(name) {
                return true;
            }
        }
        if (reference.language == Language::C || reference.language == Language::Cpp)
            && reference.reference_kind == EdgeKind::Calls
            && C_CPP_STDLIB_CALLS.contains(name)
            && !self.known_has(name)
        {
            return true;
        }
        if (reference.language == Language::Java || reference.language == Language::Kotlin)
            && reference.reference_kind == EdgeKind::Calls
            && JVM_STDLIB_EXTERNAL_CALLS.contains(name)
            && !self.known_has(name)
        {
            return true;
        }
        if (reference.language == Language::Java || reference.language == Language::Kotlin)
            && reference.reference_kind == EdgeKind::Imports
            && JVM_STDLIB_IMPORT_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
        {
            return true;
        }
        if (reference.language == Language::Java || reference.language == Language::Kotlin)
            && (reference.reference_kind == EdgeKind::References
                || reference.reference_kind == EdgeKind::Instantiates)
            && JVM_STDLIB_TYPES.contains(name)
            && !self.known_has(name)
        {
            return true;
        }
        if (reference.language == Language::Java || reference.language == Language::Kotlin)
            && reference.reference_kind == EdgeKind::References
            && JVM_NAMESPACE_SEGMENTS.contains(name)
        {
            return true;
        }
        if reference.language == Language::Pascal {
            if PASCAL_UNIT_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
            {
                return true;
            }
            if PASCAL_BUILT_INS.contains(name) {
                return true;
            }
        }
        if reference.language == Language::Bash && BASH_BUILT_INS.contains(name) {
            return true;
        }
        if reference.language == Language::Apex
            && let Some(dot_idx) = name.find('.')
            && dot_idx > 0
        {
            let receiver = &name[..dot_idx];
            let method = &name[dot_idx + 1..];
            if APEX_SYSTEM_TYPES.contains(receiver.to_lowercase().as_str())
                && !self.known_has(receiver)
                && !self.known_has(&capitalize_first(receiver))
            {
                return true;
            }
            if APEX_BUILT_IN_METHODS.contains(method.to_lowercase().as_str()) {
                let capitalized = capitalize_first(receiver);
                if !self.known_has(receiver) && !self.known_has(&capitalized) {
                    return true;
                }
            }
        }
        if reference.language == Language::C || reference.language == Language::Cpp {
            if name.starts_with("std::") {
                return true;
            }
            if C_BUILT_INS.contains(name) || CPP_BUILT_INS.contains(name) {
                return !self.has_any_possible_match(name);
            }
        }

        false
    }

    pub(in crate::resolution::resolver) fn has_any_possible_match(&self, name: &str) -> bool {
        has_any_possible_match_by(|candidate| self.known_has(candidate), name)
    }

    pub(in crate::resolution::resolver) fn has_any_possible_match_ci(&self, name: &str) -> bool {
        let lower = name.to_lowercase();
        let probe = |value: &str| !self.get_nodes_by_lower_name(value).is_empty();
        if probe(&lower) {
            return true;
        }
        if let Some(dot_idx) = lower.find('.')
            && dot_idx > 0
        {
            let receiver = &lower[..dot_idx];
            let member = &lower[dot_idx + 1..];
            if probe(receiver) || probe(member) {
                return true;
            }
            let last_dot = lower.rfind('.').unwrap_or(0);
            if last_dot > dot_idx && probe(&lower[last_dot + 1..]) {
                return true;
            }
        }
        false
    }

    pub(in crate::resolution::resolver) fn matches_any_import(
        &self,
        reference: &UnresolvedRef,
    ) -> bool {
        // A Rust path whose first segment a `use` binds (`use rustc_hir as hir;` then
        // `hir::…`), at file or fn level: the module tree decides what it names.
        if reference.language == Language::Rust
            && let Some((head, _)) = reference.reference_name.split_once("::")
        {
            let binds =
                |leaf: &crate::resolution::name_matcher::UseLeaf| leaf.bound_name() == Some(head);
            if self
                .get_rust_use_leaves(&reference.file_path)
                .iter()
                .any(|entry| binds(&entry.leaf))
                || self
                    .get_rust_fn_local_uses(&reference.file_path)
                    .iter()
                    .any(|local| binds(&local.leaf))
            {
                return true;
            }
        }
        let imports = self.get_import_mappings(&reference.file_path, reference.language);
        if imports.is_empty() {
            return false;
        }
        imports.iter().any(|import| {
            import.local_name == reference.reference_name
                || reference
                    .reference_name
                    .starts_with(&format!("{}.", import.local_name))
                || (reference.language == Language::Php
                    && reference
                        .reference_name
                        .starts_with(&format!("{}::", import.local_name)))
        })
    }
}
