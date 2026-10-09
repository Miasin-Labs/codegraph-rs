//! Regenerates the method names a language's standard library defines, which
//! name matching keeps member calls on receivers of unknown type off (see
//! `src/resolution/name_matcher/library_methods.rs`), like
//! `tests/std_method_names.rs` does for Rust:
//!
//! - `typescript_library_methods.rs`: every method of TypeScript's ECMAScript
//!   library declarations (`lib.es*.d.ts`, not the DOM's);
//! - `python_library_methods.rs`: every method of typeshed's stubs for
//!   `builtins`, `typing`, `io`, `types`, and `collections`.
//!
//! ```text
//! CODEGRAPH_TS_LIB=<typescript package>/lib \
//!     cargo test --test library_method_names typescript -- --ignored
//! CODEGRAPH_TYPESHED_STDLIB=<typeshed>/stdlib \
//!     cargo test --test library_method_names python -- --ignored
//! ```
//!
//! The declarations are read with codegraph's own extraction, so a name is
//! kept when it becomes a method node.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use codegraph::extraction::extract_from_source;
use codegraph::types::NodeKind;

const PYTHON_STUBS: &[&str] = &[
    "builtins.pyi",
    "typing.pyi",
    "io.pyi",
    "types.pyi",
    "collections/__init__.pyi",
    "_collections_abc.pyi",
];

#[test]
#[ignore = "rewrites a committed source file from TypeScript's lib declarations"]
fn regenerate_typescript_library_methods() {
    let Some(lib) = std::env::var_os("CODEGRAPH_TS_LIB") else {
        eprintln!("set CODEGRAPH_TS_LIB to the typescript package's lib directory");
        return;
    };
    let lib = Path::new(&lib);
    let mut files: Vec<_> = fs::read_dir(lib)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("lib.es") && name.ends_with(".d.ts"))
        .collect();
    files.sort();
    let names = method_names(lib, &files, |file| file.to_string());
    let version = package_version(&lib.join("../package.json"));
    write(
        "typescript_library_methods.rs",
        "TYPESCRIPT_LIBRARY_METHODS",
        "Every method TypeScript's ECMAScript library declares (`lib.es*.d.ts`).",
        &format!("TypeScript {version}"),
        "CODEGRAPH_TS_LIB=<typescript package>/lib cargo test --test library_method_names typescript -- --ignored",
        &names,
    );
}

#[test]
#[ignore = "rewrites a committed source file from typeshed's stdlib stubs"]
fn regenerate_python_library_methods() {
    let Some(stdlib) = std::env::var_os("CODEGRAPH_TYPESHED_STDLIB") else {
        eprintln!("set CODEGRAPH_TYPESHED_STDLIB to typeshed's stdlib directory");
        return;
    };
    let stdlib = Path::new(&stdlib);
    let files: Vec<String> = PYTHON_STUBS.iter().map(|file| file.to_string()).collect();
    // Extraction knows Python by the `.py` extension.
    let names = method_names(stdlib, &files, |file| file.replace(".pyi", ".py"));
    let commit = fs::read_to_string(stdlib.join("../commit.txt"))
        .map(|commit| format!("typeshed {}", commit.trim()))
        .unwrap_or_else(|_| "typeshed".to_string());
    write(
        "python_library_methods.rs",
        "PYTHON_LIBRARY_METHODS",
        "Every method typeshed declares for `builtins`, `typing`, `io`, `types`, and\n//! `collections`.",
        &commit,
        "CODEGRAPH_TYPESHED_STDLIB=<typeshed>/stdlib cargo test --test library_method_names python -- --ignored",
        &names,
    );
}

/// The extraction the lists are read with, on the declaration shapes they
/// come from, so a regeneration cannot silently drift.
#[test]
fn extraction_reads_library_declarations() {
    let typescript = "interface Array<T> {\n    map<U>(f: (value: T) => U): U[];\n    readonly length: number;\n}\n";
    let python = "class list(MutableSequence[_T]):\n    def append(self, object: _T, /) -> None: ...\n    @overload\n    def pop(self) -> _T: ...\n";
    assert_eq!(
        method_names_in("lib.es5.d.ts", typescript),
        BTreeSet::from(["map".to_string()])
    );
    assert_eq!(
        method_names_in("builtins.py", python),
        BTreeSet::from(["append".to_string(), "pop".to_string()])
    );
}

fn method_names(
    dir: &Path,
    files: &[String],
    extraction_path: impl Fn(&str) -> String,
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for file in files {
        let text = fs::read_to_string(dir.join(file))
            .unwrap_or_else(|error| panic!("read {file}: {error}"));
        names.extend(method_names_in(&extraction_path(file), &text));
    }
    assert!(!names.is_empty(), "no methods in {}", dir.display());
    names
}

fn method_names_in(path: &str, text: &str) -> BTreeSet<String> {
    extract_from_source(path, text, None, None)
        .nodes
        .into_iter()
        .filter(|node| node.kind == NodeKind::Method)
        .map(|node| node.name)
        .collect()
}

fn package_version(manifest: &Path) -> String {
    let text = fs::read_to_string(manifest).unwrap_or_default();
    let manifest: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    manifest["version"].as_str().unwrap_or("?").to_string()
}

fn write(
    file: &str,
    constant: &str,
    about: &str,
    source: &str,
    command: &str,
    names: &BTreeSet<String>,
) {
    let mut out = String::new();
    out.push_str("// @generated by tests/library_method_names.rs: do not edit by hand.\n");
    out.push_str(&format!("//! {about}\n"));
    out.push_str("//!\n");
    out.push_str(&format!("//! Generated from {source}. Regenerate:\n"));
    out.push_str("//!\n");
    out.push_str("//! ```text\n");
    out.push_str(&format!("//! {command}\n"));
    out.push_str("//! ```\n\n");
    out.push_str(&format!(
        "/// {} names, sorted for `binary_search`.\n",
        names.len()
    ));
    out.push_str(&format!("pub(super) const {constant}: &[&str] = &[\n"));
    for name in names {
        out.push_str(&format!("    \"{name}\",\n"));
    }
    out.push_str("];\n");
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/resolution/name_matcher")
        .join(file);
    fs::write(&path, out).unwrap();
    eprintln!("wrote {} names to {}", names.len(), path.display());
}
