use crate::extraction_test::fixture::*;

// =============================================================================
// describe('Directory Exclusion')
// =============================================================================

#[tokio::test(flavor = "current_thread")]
async fn directory_exclusion_excludes_directories_listed_in_gitignore() {
    let temp_dir = tempfile::tempdir().unwrap();
    // Create structure: src/index.ts + node_modules/pkg/index.js, gitignore node_modules
    let src_dir = temp_dir.path().join("src");
    let nm_dir = temp_dir.path().join("node_modules").join("pkg");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&nm_dir).unwrap();
    fs::write(src_dir.join("index.ts"), "export const x = 1;").unwrap();
    fs::write(nm_dir.join("index.js"), "module.exports = {};").unwrap();
    fs::write(temp_dir.path().join(".gitignore"), "node_modules/\n").unwrap();

    let files = scan_directory(temp_dir.path(), None);

    assert!(files.iter().any(|i| i == "src/index.ts"));
    assert!(files.iter().all(|f| !f.contains("node_modules")));
}

#[tokio::test(flavor = "current_thread")]
async fn directory_exclusion_excludes_nested_node_modules_via_a_root_gitignore() {
    let temp_dir = tempfile::tempdir().unwrap();
    // A trailing-slash pattern with no leading slash matches at any depth.
    let src_dir = temp_dir.path().join("packages").join("app").join("src");
    let nm_dir = temp_dir
        .path()
        .join("packages")
        .join("app")
        .join("node_modules")
        .join("pkg");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&nm_dir).unwrap();
    fs::write(src_dir.join("index.ts"), "export const x = 1;").unwrap();
    fs::write(nm_dir.join("index.js"), "module.exports = {};").unwrap();
    fs::write(temp_dir.path().join(".gitignore"), "node_modules/\n").unwrap();

    let files = scan_directory(temp_dir.path(), None);

    assert!(files.iter().any(|i| i == "packages/app/src/index.ts"));
    assert!(files.iter().all(|f| !f.contains("node_modules")));
}

#[tokio::test(flavor = "current_thread")]
async fn directory_exclusion_excludes_tracked_files_listed_in_codegraphignore() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "test@test.com"]);
    git(root, &["config", "user.name", "Test"]);

    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("research/decompiled-references/all")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
    fs::write(
        root.join("research/decompiled-references/all/generated.c"),
        "int generated(void) { return 1; }",
    )
    .unwrap();
    fs::write(
        root.join(".codegraphignore"),
        "research/decompiled-references/\n",
    )
    .unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "tracked corpus"]);

    let files = scan_directory(root, None);

    assert!(files.iter().any(|i| i == "src/main.rs"));
    assert!(
        !files
            .iter()
            .any(|i| i == "research/decompiled-references/all/generated.c")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn directory_exclusion_applies_a_nested_gitignore_only_to_its_own_subtree() {
    let temp_dir = tempfile::tempdir().unwrap();
    let app_src = temp_dir.path().join("app").join("src");
    fs::create_dir_all(&app_src).unwrap();
    fs::write(app_src.join("keep.ts"), "export const a = 1;").unwrap();
    fs::write(app_src.join("skip.ts"), "export const b = 2;").unwrap();
    fs::write(
        temp_dir.path().join("app").join(".gitignore"),
        "src/skip.ts\n",
    )
    .unwrap();
    // A sibling with the same name outside app/ must NOT be ignored.
    let other_dir = temp_dir.path().join("other").join("src");
    fs::create_dir_all(&other_dir).unwrap();
    fs::write(other_dir.join("skip.ts"), "export const c = 3;").unwrap();

    let files = scan_directory(temp_dir.path(), None);

    assert!(files.iter().any(|i| i == "app/src/keep.ts"));
    assert!(!files.iter().any(|i| i == "app/src/skip.ts"));
    assert!(files.iter().any(|i| i == "other/src/skip.ts"));
}

#[tokio::test(flavor = "current_thread")]
async fn directory_exclusion_nested_gitignore_negation_reincludes_file() {
    let temp_dir = tempfile::tempdir().unwrap();
    let app_dir = temp_dir.path().join("app");
    fs::create_dir_all(&app_dir).unwrap();
    fs::write(temp_dir.path().join(".gitignore"), "*.ts\n").unwrap();
    fs::write(app_dir.join(".gitignore"), "!keep.ts\n").unwrap();
    fs::write(app_dir.join("keep.ts"), "export const keep = 1;").unwrap();
    fs::write(app_dir.join("drop.ts"), "export const drop = 1;").unwrap();

    let files = scan_directory(temp_dir.path(), None);

    assert!(files.iter().any(|i| i == "app/keep.ts"), "got {files:?}");
    assert!(!files.iter().any(|i| i == "app/drop.ts"), "got {files:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn directory_exclusion_always_skips_git_directories() {
    let temp_dir = tempfile::tempdir().unwrap();
    let src_dir = temp_dir.path().join("src");
    let git_dir = temp_dir.path().join(".git").join("objects");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&git_dir).unwrap();
    fs::write(src_dir.join("index.ts"), "export const x = 1;").unwrap();
    fs::write(git_dir.join("pack.ts"), "export const y = 2;").unwrap();

    let files = scan_directory(temp_dir.path(), None);

    assert!(files.iter().any(|i| i == "src/index.ts"));
    assert!(files.iter().all(|f| !f.contains(".git")));
}

#[tokio::test(flavor = "current_thread")]
async fn directory_exclusion_returns_forward_slash_paths_on_all_platforms() {
    let temp_dir = tempfile::tempdir().unwrap();
    let src_dir = temp_dir.path().join("src").join("components");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("Button.tsx"), "export function Button() {}").unwrap();

    let files = scan_directory(temp_dir.path(), None);

    assert_eq!(files.len(), 1);
    assert_eq!(files[0], "src/components/Button.tsx");
    assert!(!files[0].contains('\\'));
}

#[test]
fn directory_scan_indexes_file_level_context_and_shebang_scripts() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    fs::create_dir_all(root.join("scripts")).unwrap();
    fs::create_dir_all(root.join("ci")).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    fs::write(root.join("Cargo.lock"), "# generated\n").unwrap();
    fs::write(root.join("README.md"), "# Demo\n").unwrap();
    fs::write(root.join("README.SETUP"), "setup\n").unwrap();
    fs::write(root.join(".gitignore"), "target/\n").unwrap();
    fs::write(root.join("complete.zsh"), "compdef _demo demo\n").unwrap();
    fs::write(root.join("complete.fish"), "complete -c demo\n").unwrap();
    fs::write(root.join("scripts/build"), "#!/bin/bash\necho build\n").unwrap();
    fs::write(
        root.join("scripts/task.runner"),
        "#!/usr/bin/env python3\nprint('task')\n",
    )
    .unwrap();
    fs::write(root.join("ci/test"), "#!/usr/bin/env zsh\necho test\n").unwrap();
    fs::write(root.join("Makefile"), "all:\n\ttrue\n").unwrap();

    let files = scan_directory(root, None);

    for expected in [
        "Cargo.toml",
        "Cargo.lock",
        "README.md",
        "README.SETUP",
        ".gitignore",
        "complete.zsh",
        "complete.fish",
        "scripts/build",
        "scripts/task.runner",
        "ci/test",
    ] {
        assert!(
            files.iter().any(|i| i == expected),
            "missing {expected}: {files:?}"
        );
    }
    assert!(!files.iter().any(|i| i == "Makefile"));
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn directory_scan_skips_symlinked_source_files_outside_root() {
    let temp_dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp_dir.path().join("src")).unwrap();
    fs::write(outside.path().join("secret.ts"), "export const secret = 1;").unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.ts"),
        temp_dir.path().join("src").join("secret.ts"),
    )
    .unwrap();

    let files = scan_directory(temp_dir.path(), None);

    assert!(!files.iter().any(|i| i == "src/secret.ts"));
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn git_directory_scan_skips_tracked_symlinked_source_files_outside_root() {
    let temp_dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = temp_dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "test@test.com"]);
    git(root, &["config", "user.name", "Test"]);
    fs::write(root.join("real.ts"), "export const real = 1;").unwrap();
    fs::write(outside.path().join("secret.ts"), "export const secret = 1;").unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.ts"), root.join("secret.ts")).unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "tracked symlink"]);

    let files = scan_directory(root, None);

    assert!(files.iter().any(|i| i == "real.ts"));
    assert!(!files.iter().any(|i| i == "secret.ts"));
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn symlinks_inside_root_are_indexed_once_at_the_real_path() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();
    fs::create_dir_all(root.join("src/internal")).unwrap();
    fs::create_dir_all(root.join("packages/a/src")).unwrap();
    fs::write(root.join("src/internal/h.ts"), "export const h = 1;").unwrap();
    fs::write(root.join("src/main.ts"), "export const m = 1;").unwrap();
    std::os::unix::fs::symlink(
        "../../../src/internal",
        root.join("packages/a/src/internal"),
    )
    .unwrap();
    std::os::unix::fs::symlink("main.ts", root.join("src/alias.ts")).unwrap();
    let expected = ["src/internal/h.ts", "src/main.ts"];

    let mut files = scan_directory(root, None);
    files.sort();
    assert_eq!(files, expected);

    git(root, &["init", "-q"]);
    git(root, &["add", "-A"]);
    let mut files = scan_directory(root, None);
    files.sort();
    assert_eq!(files, expected);
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn index_file_blocks_symlinked_source_files_outside_root() {
    let temp_dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(
        outside.path().join("secret.ts"),
        "export function leakedSecret() { return 1; }",
    )
    .unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.ts"),
        temp_dir.path().join("link.ts"),
    )
    .unwrap();

    let (_conn, queries) = open_graph(temp_dir.path());
    let orch = ExtractionOrchestrator::new(temp_dir.path(), &queries);
    let result = orch.index_file("link.ts").await.unwrap();

    assert!(result.errors.iter().any(|e| {
        e.code.as_deref() == Some("path_traversal") && e.message.contains("Path traversal blocked")
    }));
    assert!(queries.get_file_by_path("link.ts").unwrap().is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn index_file_reports_read_error_for_missing_files_inside_root() {
    let temp_dir = tempfile::tempdir().unwrap();
    let (_conn, queries) = open_graph(temp_dir.path());
    let orch = ExtractionOrchestrator::new(temp_dir.path(), &queries);
    let result = orch.index_file("missing.ts").await.unwrap();

    assert!(result.errors.iter().any(|e| {
        e.code.as_deref() == Some("read_error") && e.message.contains("Failed to read file")
    }));
    assert!(queries.get_file_by_path("missing.ts").unwrap().is_none());
}
