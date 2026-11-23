//! The MIR layer end to end on a small crate: a workspace sync stores every
//! body (closures, an async fn, a method, `#[cfg(test)]` code), lookups by
//! name and by line answer from it, an edited file is recompiled alone, and
//! a file of a crate that stops compiling is reported as changed, never
//! answered from its old graphs.
//!
//! It needs a nightly toolchain with the `rustc-dev` component (see
//! `codegraph::mir::driver::toolchain`); without one it skips, like the
//! other tool-dependent tests. Drivers are built under
//! `CARGO_TARGET_TMPDIR`, once.

use std::path::{Path, PathBuf};
use std::process::Command;

use codegraph::mir::query::{LookupError, Selector, is_current, lookup};
use codegraph::mir::store::Store;
use codegraph::mir::sync::sync;
use codegraph::mir::{MirOptions, SyncStatus, driver};

const LIB: &str = r#"mod other;
pub use other::helper;

pub fn classify(n: i32) -> &'static str {
    if n < 0 {
        "negative"
    } else if n == 0 {
        "zero"
    } else {
        helper(n)
    }
}

pub fn sum_even(values: &[i32]) -> i32 {
    values.iter().filter(|v| *v % 2 == 0).sum()
}

pub async fn later(n: i32) -> i32 {
    n + 1
}

pub fn with_async_closure() -> i32 {
    let add = async |n: i32| n + 1;
    drop(add);
    1
}

pub struct Counter {
    pub count: u32,
}

impl Counter {
    pub fn bump(&mut self) -> u32 {
        self.count += 1;
        self.count
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn classifies() {
        assert_eq!(super::classify(0), "zero");
    }
}
"#;

const OTHER: &str = r#"pub fn helper(n: i32) -> &'static str {
    if n > 100 { "big" } else { "small" }
}
"#;

const FILES: [&str; 2] = ["src/lib.rs", "src/other.rs"];

/// The codegraph home of these tests (the CLI's `CODEGRAPH_HOME`): drivers
/// are built there once and shared.
fn driver_home() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("mir-home")
}

fn options() -> Option<MirOptions> {
    let mut options = MirOptions::from_env();
    if let Err(why) = driver::toolchain(options.toolchain.as_deref()) {
        eprintln!("skipping: {why}");
        return None;
    }
    options.driver_home = driver_home();
    Some(options)
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"mirfix\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), LIB).unwrap();
    std::fs::write(dir.path().join("src/other.rs"), OTHER).unwrap();
    dir
}

fn files() -> Vec<String> {
    FILES.iter().map(|file| file.to_string()).collect()
}

fn labels(graph: &serde_json::Value) -> Vec<String> {
    graph["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["label"].as_str().unwrap_or("").to_string())
        .collect()
}

fn line_of(text: &str, needle: &str) -> u32 {
    text.lines().position(|line| line.contains(needle)).unwrap() as u32 + 1
}

#[test]
fn a_sync_stores_every_body_and_an_edited_file_is_recompiled_alone() {
    let Some(options) = options() else { return };
    let project = fixture();
    let root = project.path();

    let outcome = sync(root, &files(), &options);
    assert_eq!(outcome.status, SyncStatus::Ran, "{outcome:#?}");
    // An async closure rustc_public cannot convert costs its bodies, never the
    // crate.
    assert!(outcome.failed_crates.is_empty(), "{outcome:#?}");
    assert_eq!(outcome.files_updated, 2);
    assert!(
        outcome
            .bodies_skipped
            .iter()
            .all(|name| name.contains("with_async_closure")),
        "{outcome:#?}"
    );

    let classify = lookup(
        root,
        None,
        &Selector::Name("classify".into()),
        &options,
        false,
    )
    .unwrap();
    assert_eq!(classify.row.path, "src/lib.rs");
    assert_eq!(classify.row.kind, "fn");
    let blocks = classify.graph["blocks"].as_array().unwrap();
    assert!(blocks.iter().any(|block| block["kind"] == "switch"));
    // The call to `helper` names the local function it runs.
    let call = blocks
        .iter()
        .find(|block| {
            block["target"]["name"]
                .as_str()
                .is_some_and(|name| name.ends_with("helper"))
        })
        .expect("a call to helper");
    assert!(
        call["target"]["file"]
            .as_str()
            .unwrap()
            .ends_with("src/other.rs")
    );

    let bump = lookup(
        root,
        None,
        &Selector::Name("Counter::bump".into()),
        &options,
        false,
    )
    .unwrap();
    assert!(bump.row.name.ends_with("bump"));

    // An async fn answers with its state machine's body.
    let later = lookup(root, None, &Selector::Name("later".into()), &options, false).unwrap();
    assert!(later.row.is_async);
    assert!(
        labels(&later.graph)
            .iter()
            .any(|label| label.contains("async state"))
    );

    // The closure in `sum_even`, by its line.
    let line = line_of(LIB, ".filter(");
    let closure = lookup(
        root,
        Some("src/lib.rs"),
        &Selector::Line(line, None),
        &options,
        false,
    )
    .unwrap();
    assert_eq!(closure.row.kind, "closure");
    assert!(closure.row.name.contains("sum_even::{closure#0}"));

    // `#[cfg(test)]` code is compiled too (the test harness unit).
    let test = lookup(
        root,
        None,
        &Selector::Name("tests::classifies".into()),
        &options,
        false,
    )
    .unwrap();
    assert_eq!(test.row.path, "src/lib.rs");

    // Nothing changed: nothing runs.
    assert_eq!(sync(root, &files(), &options).status, SyncStatus::Cached);

    // An edit to other.rs: its graphs are no longer answered, until the file
    // is recompiled; lib.rs's stay current.
    std::fs::write(
        root.join("src/other.rs"),
        format!("{OTHER}\npub fn extra() -> u8 {{\n    7\n}}\n"),
    )
    .unwrap();
    let store = Store::open(root, false).unwrap().unwrap();
    assert!(!is_current(&store, root, "src/other.rs"));
    assert!(is_current(&store, root, "src/lib.rs"));
    let stale = lookup(
        root,
        Some("src/other.rs"),
        &Selector::Name("helper".into()),
        &options,
        false,
    );
    assert!(matches!(stale, Err(LookupError::Stale(_))), "{stale:?}");
    let extra = lookup(
        root,
        Some("src/other.rs"),
        &Selector::Name("extra".into()),
        &options,
        true,
    )
    .unwrap();
    assert!(extra.refreshed.is_some());
    assert!(is_current(&store, root, "src/other.rs"));
    assert!(is_current(&store, root, "src/lib.rs"));

    // lib.rs stops compiling: the sync reports the crate, and lib.rs's old
    // graphs are not answered.
    std::fs::write(
        root.join("src/lib.rs"),
        format!("{LIB}\npub fn broken() -> u8 {{ \"no\" }}\n"),
    )
    .unwrap();
    let broken = sync(root, &files(), &options);
    assert!(!broken.failed_crates.is_empty(), "{broken:#?}");
    let old = lookup(
        root,
        None,
        &Selector::Name("classify".into()),
        &options,
        false,
    );
    assert!(matches!(old, Err(LookupError::Stale(_))), "{old:?}");
}

#[test]
fn the_cli_syncs_and_query_reads_the_graphs() {
    let Some(_) = options() else { return };
    let project = fixture();
    let root = project.path();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_codegraph"))
            .args(args)
            .current_dir(root)
            .env("CODEGRAPH_HOME", driver_home())
            .env("CODEGRAPH_NO_BACKGROUND_SYNC", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let rows = |sql: &str| {
        let answer: serde_json::Value =
            serde_json::from_str(&run(&["query", "--no-sync", "--json", sql])).unwrap();
        answer["rows"].clone()
    };
    run(&["init", "."]);
    let outcome: serde_json::Value =
        serde_json::from_str(&run(&["mir", "sync", "--json", "."])).unwrap();
    assert_eq!(outcome["status"]["status"], "ran", "{outcome}");

    let graph = rows("SELECT flow('src/other.rs', 'helper')");
    let graph: serde_json::Value = serde_json::from_str(graph[0][0].as_str().unwrap()).unwrap();
    assert_eq!(graph["function"], "mirfix::other::helper");
    assert_eq!(graph["line"], 1);
    assert!(!graph["blocks"].as_array().unwrap().is_empty());
    assert_eq!(
        rows("SELECT count(DISTINCT path), sum(current = 0) FROM mir_bodies"),
        serde_json::json!([[2, 0]])
    );
}

#[test]
fn rust_in_subdirectory_workspaces_is_synced_workspace_by_workspace() {
    let Some(options) = options() else { return };
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    // No Cargo.toml at the root: a workspace under `engine/` and a
    // standalone package under `tools/check/`.
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "engine/Cargo.toml",
        "[workspace]\nmembers = [\"core\"]\nresolver = \"3\"\n",
    );
    write(
        "engine/core/Cargo.toml",
        "[package]\nname = \"core-lib\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(
        "engine/core/src/lib.rs",
        "pub mod consts;\n\npub fn engine(n: u8) -> u8 {\n    n.wrapping_add(consts::STEP)\n}\n",
    );
    // A file with no function bodies: compiled, so current too.
    write("engine/core/src/consts.rs", "pub const STEP: u8 = 1;\n");
    write(
        "tools/check/Cargo.toml",
        "[package]\nname = \"check\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    );
    write(
        "tools/check/src/main.rs",
        "fn main() {\n    println!(\"ok\");\n}\n",
    );
    // Its build script: cargo names that unit by directory, not by suffix.
    write(
        "tools/check/build.rs",
        "fn main() {\n    if std::env::var_os(\"X\").is_none() {\n        println!(\"cargo:rerun-if-changed=build.rs\");\n    }\n}\n",
    );
    let files = vec![
        "engine/core/src/consts.rs".to_string(),
        "engine/core/src/lib.rs".to_string(),
        "tools/check/build.rs".to_string(),
        "tools/check/src/main.rs".to_string(),
    ];

    let outcome = sync(root, &files, &options);
    assert_eq!(outcome.status, SyncStatus::Ran, "{outcome:#?}");
    assert_eq!(outcome.workspaces, 2, "{outcome:#?}");
    assert_eq!(outcome.files_updated, 4, "{outcome:#?}");
    let store = Store::open(root, false).unwrap().unwrap();
    assert!(is_current(&store, root, "engine/core/src/consts.rs"));
    let build = lookup(
        root,
        Some("tools/check/build.rs"),
        &Selector::Name("main".into()),
        &options,
        false,
    )
    .unwrap();
    assert_eq!(build.row.name, "build_script_build::main");
    let engine = lookup(
        root,
        None,
        &Selector::Name("engine".into()),
        &options,
        false,
    )
    .unwrap();
    assert_eq!(engine.row.path, "engine/core/src/lib.rs");
    let main = lookup(
        root,
        Some("tools/check/src/main.rs"),
        &Selector::Name("main".into()),
        &options,
        false,
    )
    .unwrap();
    assert_eq!(main.row.name, "check::main");

    // A file of the nested workspace is recompiled from its own workspace.
    std::fs::write(
        root.join("engine/core/src/lib.rs"),
        "pub mod consts;\n\npub fn engine(n: u8) -> u8 {\n    n.wrapping_add(2)\n}\n\npub fn added() {}\n",
    )
    .unwrap();
    let added = lookup(
        root,
        Some("engine/core/src/lib.rs"),
        &Selector::Name("added".into()),
        &options,
        true,
    )
    .unwrap();
    assert!(added.refreshed.is_some());
}

#[test]
fn a_project_without_rust_in_a_cargo_package_has_nothing_to_compile() {
    // No toolchain is needed to say there is nothing to compile.
    let mut options = MirOptions::from_env();
    options.driver_home = driver_home();

    // No Rust at all (a C++ project): no store is created either.
    let none = tempfile::tempdir().unwrap();
    std::fs::write(none.path().join("main.cpp"), "int main() { return 0; }\n").unwrap();
    let outcome = sync(none.path(), &[], &options);
    assert!(
        matches!(outcome.status, SyncStatus::NothingToCompile(_)),
        "{outcome:#?}"
    );
    assert!(!none.path().join(".codegraph/mir").exists());

    // A Rust file no cargo package holds.
    let Some(options) = self::options() else {
        return;
    };
    let loose = tempfile::tempdir().unwrap();
    std::fs::write(loose.path().join("script.rs"), "fn main() {}\n").unwrap();
    let outcome = sync(loose.path(), &["script.rs".to_string()], &options);
    match &outcome.status {
        SyncStatus::NothingToCompile(why) => assert!(why.contains("cargo package"), "{why}"),
        other => panic!("{other:?}"),
    }
}
