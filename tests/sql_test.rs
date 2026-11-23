//! `codegraph::sql`: read-only SQL over a real index (a fixture project
//! indexed with `CodeGraph::init` + `index_all`) and a real MIR store.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use codegraph::mir::store::{Body, FileBodies, Store};
use codegraph::sql::{SqlFailure, SqlOptions, SqlRows, query};
use codegraph::{CodeGraph, IndexOptions};
use serde_json::{Value, json};
use tempfile::TempDir;

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

async fn indexed_fixture() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write(
        &root.join("src/util.ts"),
        "export function helper() { return 1; }\nexport function compute() { return helper() + 2; }\n",
    );
    write(
        &root.join("src/main.ts"),
        "import { compute } from './util';\nexport function main() { return compute(); }\n",
    );
    write(
        &root.join("src/lib.rs"),
        "pub fn pick(x: bool) -> u32 {\n    if x { 1 } else { 2 }\n}\n",
    );
    let cg = CodeGraph::init_sync(root).expect("init");
    cg.index_all(&IndexOptions::default())
        .await
        .expect("index_all");
    cg.close();
    dir
}

fn run(root: &Path, sql: &str) -> Result<SqlRows, SqlFailure> {
    query(root, sql, &SqlOptions::default())
}

fn rows(root: &Path, sql: &str) -> Vec<Vec<Value>> {
    run(root, sql)
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows
}

#[tokio::test]
async fn the_calls_view_names_both_ends_of_a_call() {
    let dir = indexed_fixture().await;
    let found = rows(
        dir.path(),
        "SELECT caller, caller_file, callee, callee_file FROM calls WHERE callee = 'helper'",
    );
    assert_eq!(
        found,
        vec![vec![
            json!("compute"),
            json!("src/util.ts"),
            json!("helper"),
            json!("src/util.ts")
        ]]
    );
}

#[tokio::test]
async fn a_query_is_one_read_only_statement() {
    let dir = indexed_fixture().await;
    let root = dir.path();
    for sql in [
        "SELECT 1; SELECT 2",
        "DELETE FROM nodes",
        "CREATE TEMP TABLE t(x)",
    ] {
        assert!(
            matches!(run(root, sql), Err(SqlFailure::NotOneQuery(_))),
            "{sql} ran"
        );
    }
    // What a text check would refuse: `;` inside a literal, a comment, a
    // trailing `;`, VALUES and EXPLAIN.
    assert_eq!(
        rows(root, "-- why\nSELECT 'a;b';"),
        vec![vec![json!("a;b")]]
    );
    assert_eq!(rows(root, "VALUES (1)"), vec![vec![json!(1)]]);
    assert!(
        !rows(
            root,
            "EXPLAIN QUERY PLAN SELECT * FROM nodes WHERE name = 'x'"
        )
        .is_empty()
    );
}

#[tokio::test]
async fn no_other_database_can_be_attached() {
    let dir = indexed_fixture().await;
    let other = dir.path().join("other.db");
    let sql = format!("ATTACH DATABASE '{}' AS other", other.display());
    let refused = run(dir.path(), &sql).unwrap_err();
    assert!(
        matches!(&refused, SqlFailure::NotOneQuery(why) if why.contains("read-only")),
        "{refused}"
    );
    assert!(!other.exists());
}

#[tokio::test]
async fn a_runaway_statement_stops_at_its_deadline() {
    let dir = indexed_fixture().await;
    let options = SqlOptions {
        timeout: Duration::from_millis(200),
        ..SqlOptions::default()
    };
    let started = Instant::now();
    let answer = query(
        dir.path(),
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c",
        &options,
    )
    .unwrap();
    assert!(answer.timed_out);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn rows_stop_at_the_row_budget_and_say_so() {
    let dir = indexed_fixture().await;
    let options = SqlOptions {
        max_rows: 2,
        ..SqlOptions::default()
    };
    let answer = query(dir.path(), "SELECT name FROM nodes", &options).unwrap();
    assert_eq!(answer.rows.len(), 2);
    assert!(answer.truncated);
}

#[tokio::test]
async fn file_text_reads_lines_of_project_files_only() {
    let dir = indexed_fixture().await;
    let root = dir.path();
    assert_eq!(
        rows(root, "SELECT file_text('src/util.ts', 2, 2)"),
        vec![vec![json!(
            "export function compute() { return helper() + 2; }"
        )]]
    );
    assert_eq!(
        rows(
            root,
            "SELECT file_text(file_path, start_line, end_line) FROM nodes WHERE name = 'pick'"
        ),
        vec![vec![json!(
            "pub fn pick(x: bool) -> u32 {\n    if x { 1 } else { 2 }\n}"
        )]]
    );
    assert!(run(root, "SELECT file_text('../outside.txt')").is_err());
    assert!(run(root, "SELECT file_text('/etc/hostname')").is_err());
}

#[tokio::test]
async fn reading_creates_no_file() {
    let dir = indexed_fixture().await;
    let entries = || {
        let mut names: Vec<String> = fs::read_dir(dir.path().join(".codegraph"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let before = entries();
    rows(dir.path(), "SELECT count(*) FROM nodes");
    assert_eq!(entries(), before);
}

#[tokio::test]
async fn flow_answers_the_syntax_graph_without_a_compiler() {
    let dir = indexed_fixture().await;
    let found = rows(
        dir.path(),
        "SELECT json_extract(flow('src/lib.rs', 'pick'), '$.function'), \
         json_extract(flow('src/lib.rs', 'pick'), '$.source') LIKE 'tree-sitter, syntax only%'",
    );
    assert_eq!(found, vec![vec![json!("pick"), json!(1)]]);
    let missing = run(dir.path(), "SELECT flow('src/lib.rs', 'nope')").unwrap_err();
    assert!(missing.to_string().contains("nope"), "{missing}");
}

#[tokio::test]
async fn flow_answers_a_python_function_from_its_syntax_graph() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write(
        &root.join("app/greeter.py"),
        "class Greeter:\n    def greet(self, name):\n        if not name:\n            raise ValueError(name)\n        return f'hi {name}'\n",
    );
    let cg = CodeGraph::init_sync(root).expect("init");
    cg.index_all(&IndexOptions::default())
        .await
        .expect("index_all");
    cg.close();
    let found = rows(
        root,
        "SELECT json_extract(flow('app/greeter.py', 'Greeter::greet'), '$.function'), \
         json_extract(flow('app/greeter.py', 'Greeter.greet'), '$.source')",
    );
    assert_eq!(
        found,
        vec![vec![
            json!("Greeter.greet"),
            json!("tree-sitter, syntax only: no compiler graph for .py files")
        ]]
    );
    let blocks = rows(
        root,
        "SELECT json_extract(value, '$.kind'), json_extract(value, '$.label') \
         FROM json_each(flow('app/greeter.py', 'greet'), '$.blocks') ORDER BY key",
    );
    assert_eq!(
        blocks,
        vec![
            vec![json!("exit"), json!("exit")],
            vec![json!("switch"), json!("if not name")],
            vec![json!("return"), json!("return f'hi {name}'")],
            vec![json!("raise"), json!("raise ValueError(name)")],
        ]
    );
}

#[tokio::test]
async fn mir_rows_say_whether_their_file_is_unchanged() {
    let dir = indexed_fixture().await;
    let root = dir.path();
    let hash = rows(
        root,
        "SELECT content_hash FROM files WHERE path = 'src/lib.rs'",
    )[0][0]
        .as_str()
        .unwrap()
        .to_string();
    let body = |name: &str| {
        let record = json!({
            "name": name, "kind": "fn", "async": false, "parent": "lib",
            "file": root.join("src/lib.rs").to_string_lossy(),
            "def": [1, 1, 1, 28], "body": [1, 1, 3, 2],
            "entry": 0, "blocks": [{"kind": "return", "succ": [], "label": "return", "lines": [3, 3]}]
        });
        Body::parse(serde_json::value::to_raw_value(&record).unwrap()).unwrap()
    };
    let mut store = Store::open(root, true).unwrap().unwrap();
    let mut files = BTreeMap::new();
    files.insert(
        "src/lib.rs".to_string(),
        FileBodies {
            hash,
            bodies: vec![body("lib::pick")],
        },
    );
    files.insert(
        "src/old.rs".to_string(),
        FileBodies {
            hash: "stale".into(),
            bodies: vec![body("lib::old")],
        },
    );
    store.replace_files(&files).unwrap();
    drop(store);

    let found = rows(
        root,
        "SELECT name, current, json_extract(graph, '$.blocks[0].kind') FROM mir_bodies ORDER BY name",
    );
    assert_eq!(
        found,
        vec![
            vec![json!("lib::old"), json!(0), json!("return")],
            vec![json!("lib::pick"), json!(1), json!("return")],
        ]
    );

    // An edit on disk the index has not seen (no sync: `--no-sync`, the
    // Python binding) still makes the rows stale: `current` reads the file.
    write(
        &root.join("src/lib.rs"),
        "pub fn pick(x: bool) -> u32 {\n    if x { 3 } else { 2 }\n}\n",
    );
    assert_eq!(
        rows(root, "SELECT name, current FROM mir_bodies ORDER BY name"),
        vec![
            vec![json!("lib::old"), json!(0)],
            vec![json!("lib::pick"), json!(0)],
        ]
    );
}

/// A symbolic link inside the project that leads out of it is not a path
/// inside the project: `file_text` and `flow` refuse it, a file or a
/// directory alike, while a link that stays inside reads as usual.
#[cfg(unix)]
#[tokio::test]
async fn file_text_and_flow_refuse_links_that_lead_out_of_the_project() {
    let dir = indexed_fixture().await;
    let root = dir.path();
    let outside = TempDir::new().unwrap();
    write(&outside.path().join("secret.txt"), "secret\n");
    write(&outside.path().join("lib.rs"), "pub fn leak() {}\n");
    std::os::unix::fs::symlink(
        outside.path().join("secret.txt"),
        root.join("src/secret.txt"),
    )
    .unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("src/outside")).unwrap();
    std::os::unix::fs::symlink(root.join("src/util.ts"), root.join("src/alias.ts")).unwrap();
    for sql in [
        "SELECT file_text('src/secret.txt')",
        "SELECT file_text('src/outside/secret.txt')",
        "SELECT flow('src/outside/lib.rs', 'leak')",
    ] {
        let refused = run(root, sql).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("is not a path inside the project"),
            "{sql}: {refused}"
        );
    }
    assert_eq!(
        rows(root, "SELECT file_text('src/alias.ts', 1, 1)"),
        vec![vec![json!("export function helper() { return 1; }")]]
    );
}

/// A NULL line bound is no bound, a NULL path or function is a NULL graph,
/// and a wrong argument type names the function.
#[tokio::test]
async fn null_arguments_read_as_absent() {
    let dir = indexed_fixture().await;
    let root = dir.path();
    assert_eq!(
        rows(
            root,
            "SELECT file_text('src/util.ts', NULL, 1), file_text('src/util.ts', 2, NULL), \
             file_text(NULL), flow(NULL, 'pick'), flow('src/lib.rs', NULL)"
        ),
        vec![vec![
            json!("export function helper() { return 1; }"),
            json!("export function compute() { return helper() + 2; }"),
            Value::Null,
            Value::Null,
            Value::Null,
        ]]
    );
    let wrong = run(root, "SELECT file_text('src/util.ts', 'one')").unwrap_err();
    assert!(wrong.to_string().starts_with("file_text:"), "{wrong}");
}

/// The graph names its file as the tables do: the project-relative path.
#[tokio::test]
async fn flow_names_its_file_by_the_project_relative_path() {
    let dir = indexed_fixture().await;
    assert_eq!(
        rows(
            dir.path(),
            "SELECT json_extract(flow('src/lib.rs', 'pick'), '$.file')"
        ),
        vec![vec![json!("src/lib.rs")]]
    );
}

/// A timeout past what an `Instant` can hold is no deadline, not a panic.
#[tokio::test]
async fn an_unbounded_timeout_runs_the_statement() {
    let dir = indexed_fixture().await;
    let options = SqlOptions {
        timeout: Duration::MAX,
        ..SqlOptions::default()
    };
    assert_eq!(
        query(dir.path(), "SELECT 1", &options).unwrap().rows,
        vec![vec![json!(1)]]
    );
}

/// Another live process holding the index's file lock (an index or a sync
/// writing it): a statement waits for it rather than read a half written
/// index, reads once it is released, and fails as busy when the write
/// outlasts its deadline.
#[cfg(unix)]
#[tokio::test]
async fn a_statement_waits_for_another_process_writing_the_index() {
    let dir = indexed_fixture().await;
    let root = dir.path().to_path_buf();
    let lock = root.join(".codegraph/codegraph.lock");
    let mut writer = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn a stand-in writer");
    fs::write(&lock, writer.id().to_string()).unwrap();

    let short = SqlOptions {
        timeout: Duration::from_millis(300),
        ..SqlOptions::default()
    };
    let started = Instant::now();
    let busy = query(&root, "SELECT count(*) FROM nodes", &short).unwrap_err();
    assert!(matches!(busy, SqlFailure::Busy(_)), "{busy}");
    assert!(started.elapsed() >= Duration::from_millis(300));

    let release = {
        let lock = lock.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            fs::remove_file(&lock).unwrap();
        })
    };
    let waited = query(
        &root,
        "SELECT count(*) > 0 FROM nodes",
        &SqlOptions::default(),
    )
    .unwrap();
    assert_eq!(waited.rows, vec![vec![json!(1)]]);
    release.join().unwrap();
    writer.kill().unwrap();
    let _ = writer.wait();
}

#[tokio::test]
async fn a_missing_layer_view_says_why() {
    let dir = indexed_fixture().await;
    let error = run(dir.path(), "SELECT * FROM llvm_calls")
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with("no such table: llvm_calls: the LLVM layer has stored nothing"),
        "{error}"
    );
    // A sync holding the layer's lock is still building it.
    let lock = dir.path().join(".codegraph/llvm/sync.lock");
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    let held = std::fs::File::create(&lock).unwrap();
    held.lock().unwrap();
    let error = run(
        dir.path(),
        "SELECT * FROM mir_calls JOIN llvm_bodies USING (path)",
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("the MIR layer has stored nothing"),
        "{error}"
    );
    let error = run(dir.path(), "SELECT * FROM llvm_bodies")
        .unwrap_err()
        .to_string();
    assert!(error.contains("first sync is running"), "{error}");
    // Any other missing table keeps SQLite's message.
    assert_eq!(
        run(dir.path(), "SELECT * FROM nope")
            .unwrap_err()
            .to_string(),
        "no such table: nope"
    );
}
