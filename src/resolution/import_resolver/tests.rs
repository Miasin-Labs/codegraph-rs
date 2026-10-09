use super::imports::strip_js_comments;
use super::normalize::{join_posix, normalize_segments, posix_dirname, relative_posix};
use super::{extract_import_mappings, extract_re_exports};
use crate::resolution::types::ReExport;
use crate::types::Language;

#[test]
fn posix_path_helpers_match_node_semantics() {
    assert_eq!(posix_dirname("src/components/Button.ts"), "src/components");
    assert_eq!(posix_dirname("main.c"), ".");
    assert_eq!(posix_dirname("/a"), "/");
    assert_eq!(join_posix("", "main.c"), "main.c");
    assert_eq!(join_posix("/tmp/x", "src/a.ts"), "/tmp/x/src/a.ts");
    assert_eq!(
        normalize_segments("src/components/../helpers"),
        "src/helpers"
    );
    assert_eq!(normalize_segments("./../x"), "../x");
    assert_eq!(normalize_segments("/tmp/p/../../x"), "/x");
    assert_eq!(relative_posix("", "src/utils"), "src/utils");
    assert_eq!(relative_posix("/tmp/p", "/tmp/p/src/a"), "src/a");
    assert_eq!(relative_posix("/tmp/p", "/x"), "../../x");
    assert_eq!(relative_posix("/tmp/p", "/tmp/p"), "");
}

#[test]
fn strip_js_comments_preserves_strings() {
    let src = "const a = \"// not a comment\"; // real comment\n/* block */ const b = 'x';";
    let out = strip_js_comments(src);
    assert!(out.contains("\"// not a comment\""));
    assert!(!out.contains("real comment"));
    assert!(!out.contains("block"));
    assert!(out.contains("const b = 'x';"));
}

#[test]
fn extract_re_exports_recognises_all_forms() {
    let content = r#"
export { foo } from './a';
export { foo as bar } from './b';
export * from './c';
export * as ns from './d';
export { default as Foo } from './e';
// export { ghost } from './nope';
"#;
    let out = extract_re_exports(content, Language::Typescript);
    assert_eq!(
        out,
        vec![
            ReExport::Wildcard {
                source: "./c".into()
            },
            ReExport::Wildcard {
                source: "./d".into()
            },
            ReExport::Named {
                exported_name: "foo".into(),
                original_name: "foo".into(),
                source: "./a".into(),
            },
            ReExport::Named {
                exported_name: "bar".into(),
                original_name: "foo".into(),
                source: "./b".into(),
            },
            ReExport::Named {
                exported_name: "Foo".into(),
                original_name: "default".into(),
                source: "./e".into(),
            },
        ]
    );
}

#[test]
fn extract_re_exports_non_js_languages_return_empty() {
    assert!(extract_re_exports("export * from './x';", Language::Python).is_empty());
    assert!(extract_re_exports("export * from './x';", Language::Go).is_empty());
}

#[test]
fn java_import_mappings_carry_fqn_and_skip_wildcards() {
    let content = r#"
package com.example.app;

// import com.example.Commented;
import com.example.dao.FooConverter;
import static com.example.util.Strings.join;
import com.example.everything.*;

public class App {}
"#;
    let mappings = extract_import_mappings("App.java", content, Language::Java);
    assert_eq!(mappings.len(), 2);
    assert_eq!(mappings[0].local_name, "FooConverter");
    assert_eq!(mappings[0].exported_name, "FooConverter");
    assert_eq!(mappings[0].source, "com.example.dao.FooConverter");
    assert_eq!(mappings[1].local_name, "join");
    assert_eq!(mappings[1].source, "com.example.util.Strings.join");
}

#[test]
fn kotlin_import_mappings_accept_missing_semicolons_and_aliases() {
    let content = "package com.example.app\nimport com.example.foo.util\nimport com.example.foo.aliased as doUtil\n";

    let mappings = extract_import_mappings("Use.kt", content, Language::Kotlin);

    assert_eq!(mappings.len(), 2);
    assert_eq!(mappings[0].local_name, "util");
    assert_eq!(mappings[0].exported_name, "util");
    assert_eq!(mappings[0].source, "com.example.foo.util");
    assert_eq!(mappings[1].local_name, "doUtil");
    assert_eq!(mappings[1].exported_name, "aliased");
    assert_eq!(mappings[1].source, "com.example.foo.aliased");
}

#[test]
fn go_import_mappings_single_and_block() {
    let content = r#"
package main

import "fmt"
import alias "github.com/example/proj/pkga"

import (
    "strings"
    p2 "github.com/example/proj/pkgb"
)
"#;
    let mappings = extract_import_mappings("main.go", content, Language::Go);
    let names: Vec<(&str, &str)> = mappings
        .iter()
        .map(|m| (m.local_name.as_str(), m.source.as_str()))
        .collect();
    assert!(names.contains(&("fmt", "fmt")));
    assert!(names.contains(&("alias", "github.com/example/proj/pkga")));
    assert!(names.contains(&("strings", "strings")));
    assert!(names.contains(&("p2", "github.com/example/proj/pkgb")));
    assert!(
        mappings
            .iter()
            .all(|m| m.is_namespace && m.exported_name == "*")
    );
}

#[test]
fn php_use_statements_with_alias() {
    let content = "<?php\nuse App\\Models\\User;\nuse App\\Services\\Auth as AuthService;\n";
    let mappings = extract_import_mappings("a.php", content, Language::Php);
    assert_eq!(mappings.len(), 2);
    assert_eq!(mappings[0].local_name, "User");
    assert_eq!(mappings[0].source, "App\\Models\\User");
    assert_eq!(mappings[1].local_name, "AuthService");
    assert_eq!(mappings[1].exported_name, "Auth");
}

#[test]
fn js_require_statements() {
    let content = "const fs = require('fs');\nconst { a, b: c } = require('./lib');\n";
    let mappings = extract_import_mappings("a.js", content, Language::Javascript);
    assert_eq!(mappings.len(), 3);
    assert!(mappings[0].is_default && mappings[0].local_name == "fs");
    assert_eq!(mappings[1].local_name, "a");
    assert_eq!(mappings[2].local_name, "c");
    assert_eq!(mappings[2].exported_name, "b");
}

#[test]
fn svelte_and_vue_reuse_js_import_extraction() {
    let content = "<script>\nimport Button from './Button.svelte';\n</script>\n<div/>";
    for lang in [Language::Svelte, Language::Vue] {
        let mappings = extract_import_mappings("App.svelte", content, lang);
        assert_eq!(mappings.len(), 1, "{lang:?}");
        assert_eq!(mappings[0].local_name, "Button");
        assert!(mappings[0].is_default);
    }
}

#[test]
fn python_line_wrapped_parenthesized_import_list_captures_every_name() {
    // PEP 8 wraps a long `from pkg import (...)` list across physical lines.
    // The old `[^#\n]+` capture stopped at the first newline, so every name
    // after line one produced no ImportMapping at all (#1517). Two names split
    // across two lines is the minimal reproduction; assert BOTH resolve so a
    // fix that only recovers the last name still fails.
    let content =
        "from .services import (echeancier,\n                       rentabilite as rent)\n";
    let mappings = extract_import_mappings("main.py", content, Language::Python);
    let echeancier = mappings
        .iter()
        .find(|m| m.local_name == "echeancier")
        .expect("first wrapped name");
    assert_eq!(echeancier.source, ".services");
    assert_eq!(echeancier.exported_name, "echeancier");
    let rent = mappings
        .iter()
        .find(|m| m.local_name == "rent")
        .expect("aliased name after the wrap");
    assert_eq!(rent.source, ".services");
    assert_eq!(rent.exported_name, "rentabilite");
}

#[test]
fn python_single_line_from_import_still_extracts() {
    // The parenthesized alternation must not break the single-line form.
    let content = "from pkg import module, other as alias\n";
    let mappings = extract_import_mappings("main.py", content, Language::Python);
    let module = mappings
        .iter()
        .find(|m| m.local_name == "module")
        .expect("plain name");
    assert_eq!(module.exported_name, "module");
    let alias = mappings
        .iter()
        .find(|m| m.local_name == "alias")
        .expect("aliased name");
    assert_eq!(alias.exported_name, "other");
}

#[test]
fn import_names_may_be_non_ascii() {
    let content = "from paquete.módulo import función as fn_local\nimport größe as gr\n";
    let mappings = extract_import_mappings("main.py", content, Language::Python);
    let function = mappings
        .iter()
        .find(|m| m.local_name == "fn_local")
        .expect("aliased name");
    assert_eq!(
        (function.exported_name.as_str(), function.source.as_str()),
        ("función", "paquete.módulo")
    );
    assert!(
        mappings
            .iter()
            .any(|m| m.local_name == "gr" && m.source == "größe")
    );
}
