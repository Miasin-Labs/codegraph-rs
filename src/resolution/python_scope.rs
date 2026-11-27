//! Which module-level definitions a Python bare call `f()` can run.
//!
//! Python has no ambient scope across files: `f` names a definition in the
//! caller's own file, one bound by `from m import f` (or `from m import *`),
//! or a builtin. A same-named function in a file the caller never imports is
//! not what runs, however near it sits in the tree (a test helper `bash`
//! attracted every `bash()` call of the neighbouring test files, 2026-11).
//!
//! The import's module is matched to a file by dotted path segments, loosely
//! enough for a package that re-exports from its submodules (`from rlm import
//! bash` reaches `rlm/bash.py`) and for a source layout (`src/rlm/...`).

use std::sync::OnceLock;

use regex::Regex;

use crate::resolution::types::{ResolutionContext, UnresolvedRef};
use crate::types::{Language, Node};

/// How many files a name is followed through (`a` imports it from `b`, which
/// imports it from `c`).
const MAX_HOPS: usize = 3;

/// Whether the file of `node` is one `reference`'s file can bring its name in
/// from: the same file, or a file the name is imported (or wildcard-imported)
/// from, directly or through modules that re-import it.
pub(crate) fn file_reachable(
    node: &Node,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> bool {
    node.file_path == reference.file_path
        || brings(
            &reference.file_path,
            &reference.reference_name,
            &module_segments(&node.file_path),
            context,
            MAX_HOPS,
        )
}

/// Whether `importer` imports `name` from the module `target`, or from a
/// project module that imports it from there (`hops` more levels).
fn brings(
    importer: &str,
    name: &str,
    target: &[&str],
    context: &dyn ResolutionContext,
    hops: usize,
) -> bool {
    let mappings = context.get_import_mappings(importer, Language::Python);
    let mut sources: Vec<(String, String)> = mappings
        .iter()
        .filter(|m| m.local_name == name)
        .map(|m| (m.source.clone(), m.exported_name.clone()))
        .collect();
    if sources.is_empty() {
        let Some(text) = context.read_file_arc(importer) else {
            return false;
        };
        sources = wildcard_re()
            .captures_iter(&text)
            .map(|c| (c[1].to_string(), name.to_string()))
            .collect();
    }
    if sources
        .iter()
        .any(|(source, _)| names_module(source, importer, target))
    {
        return true;
    }
    if hops == 0 {
        return false;
    }
    let files = context.get_all_files();
    sources.iter().any(|(source, exported)| {
        files.iter().any(|file| {
            file != importer
                && file.ends_with(".py")
                && names_module(source, importer, &module_segments(file))
                && brings(file, exported, target, context, hops - 1)
        })
    })
}

fn wildcard_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*from\s+([\w.]+)\s+import\s+\*").expect("valid regex"))
}

/// `rlm/bash.py` -> `[rlm, bash]`; `rlm/__init__.py` -> `[rlm]`.
fn module_segments(path: &str) -> Vec<&str> {
    let stem = path.rsplit_once('.').map_or(path, |(stem, _)| stem);
    let mut segments: Vec<&str> = stem.split('/').filter(|s| !s.is_empty()).collect();
    if segments.last() == Some(&"__init__") {
        segments.pop();
    }
    segments
}

/// Whether `source` (the module of an import, maybe relative) can name the
/// module whose path segments are `target`, or a package above it.
fn names_module(source: &str, importer: &str, target: &[&str]) -> bool {
    let dots = source.chars().take_while(|c| *c == '.').count();
    let wanted: Vec<&str> = source[dots..]
        .split('.')
        .filter(|s| !s.is_empty())
        .collect();
    if dots > 0 {
        // Relative: the importer's package, `dots - 1` levels up.
        let mut base = module_segments(importer);
        if !importer.ends_with("__init__.py") {
            base.pop();
        }
        for _ in 1..dots {
            base.pop();
        }
        return target.len() >= base.len()
            && target[..base.len()] == base[..]
            && target[base.len()..].starts_with(&wanted);
    }
    if wanted.is_empty() {
        return false;
    }
    target.windows(wanted.len()).any(|w| w == wanted.as_slice())
}

#[cfg(test)]
mod tests {
    use super::{module_segments, names_module};

    #[test]
    fn a_package_import_reaches_its_submodules_and_source_layouts() {
        let bash = module_segments("src/rlm/bash.py");
        assert!(names_module("rlm", "test/test_a.py", &bash));
        assert!(names_module("rlm.bash", "test/test_a.py", &bash));
        assert!(!names_module("rlm.other", "test/test_a.py", &bash));
        assert!(!names_module(
            "other",
            "test/test_a.py",
            &module_segments("test/test_b.py")
        ));
    }

    #[test]
    fn a_relative_import_reaches_the_importers_package() {
        let util = module_segments("pkg/util.py");
        assert!(names_module(".util", "pkg/main.py", &util));
        assert!(names_module(".", "pkg/main.py", &util));
        assert!(!names_module(
            "..util",
            "pkg/sub/main.py",
            &module_segments("pkg/sub/util.py")
        ));
        assert!(names_module("..util", "pkg/sub/main.py", &util));
    }
}
