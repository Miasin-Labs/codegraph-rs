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
    assert!(matches!(run(dir.path(), &sql), Err(SqlFailure::Sql(_))));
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
}
