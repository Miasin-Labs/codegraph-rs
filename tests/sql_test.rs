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
async fn file_lines_numbers_the_lines_of_project_files() {
    let dir = indexed_fixture().await;
    let root = dir.path();
    let util = "1\texport function helper() { return 1; }\n2\texport function compute() { return helper() + 2; }";
    assert_eq!(
        rows(root, "SELECT file_lines('src/util.ts')"),
        vec![vec![json!(util)]]
    );
    assert_eq!(
        rows(root, "SELECT file_lines('src/util.ts', 2, 2)"),
        vec![vec![json!(
            "2\texport function compute() { return helper() + 2; }"
        )]]
    );
    assert_eq!(
        rows(root, "SELECT file_lines('src/util.ts', NULL, 1)"),
        vec![vec![json!("1\texport function helper() { return 1; }")]]
    );
    assert_eq!(
        rows(root, "SELECT file_lines('src/util.ts', 2, NULL)"),
        vec![vec![json!(
            "2\texport function compute() { return helper() + 2; }"
        )]]
    );
    // A range past the last line is empty, not an error.
    assert_eq!(
        rows(root, "SELECT file_lines('src/util.ts', 9, 12)"),
        vec![vec![json!("")]]
    );
    let refused = run(root, "SELECT file_lines('../outside.txt')")
        .unwrap_err()
        .to_string();
    assert!(refused.starts_with("file_lines:"), "{refused}");
    let refused = run(root, "SELECT file_lines('/etc/hostname')")
        .unwrap_err()
        .to_string();
    assert!(refused.starts_with("file_lines:"), "{refused}");
}

#[tokio::test]
async fn stale_files_lists_indexed_files_the_disk_no_longer_matches() {
    let dir = indexed_fixture().await;
    let root = dir.path();
    // Unchanged files hash to the value the index stored: no rows.
    assert_eq!(
        rows(root, "SELECT path, reason FROM stale_files"),
        Vec::<Vec<Value>>::new()
    );
    let original = "export function helper() { return 1; }\nexport function compute() { return helper() + 2; }\n";
    write(
        &root.join("src/util.ts"),
        "export function helper() { return 2; }\n",
    );
    fs::remove_file(root.join("src/main.ts")).unwrap();
    assert_eq!(
        rows(root, "SELECT path, reason FROM stale_files ORDER BY path"),
        vec![
            vec![json!("src/main.ts"), json!("missing")],
            vec![json!("src/util.ts"), json!("changed")],
        ]
    );
    assert_eq!(
        rows(
            root,
            "SELECT reason FROM stale_files WHERE path = 'src/util.ts'"
        ),
        vec![vec![json!("changed")]]
    );
    assert_eq!(
        rows(root, "SELECT * FROM stale_files WHERE path = 'src/lib.rs'"),
        Vec::<Vec<Value>>::new()
    );
    // Restoring the indexed bytes clears the row again.
    write(&root.join("src/util.ts"), original);
    assert_eq!(
        rows(root, "SELECT path, reason FROM stale_files"),
        vec![vec![json!("src/main.ts"), json!("missing")]]
    );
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
        "SELECT file_lines('src/secret.txt')",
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

/// The fixture plus two functions that call each other.
async fn indexed_fixture_with_a_cycle() -> TempDir {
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
        &root.join("src/loop.ts"),
        "export function ping(n: number): number { return n ? pong(n - 1) : 0; }\nexport function pong(n: number): number { return ping(n); }\n",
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

fn names(root: &Path, sql: &str) -> Vec<String> {
    rows(root, sql)
        .into_iter()
        .map(|row| row[0].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test]
async fn call_cycles_lists_the_functions_that_call_each_other() {
    let dir = indexed_fixture_with_a_cycle().await;
    let found = rows(
        dir.path(),
        "SELECT json_extract(value, '$.name'), json_extract(value, '$.cycle'), \
         json_extract(value, '$.size'), json_extract(value, '$.file') \
         FROM json_each(call_cycles()) ORDER BY 1",
    );
    assert_eq!(
        found,
        vec![
            vec![json!("ping"), json!(1), json!(2), json!("src/loop.ts")],
            vec![json!("pong"), json!(1), json!(2), json!("src/loop.ts")],
        ]
    );
}

#[tokio::test]
async fn call_rank_puts_the_most_called_into_function_first() {
    let dir = indexed_fixture().await;
    let ranked = rows(
        dir.path(),
        "SELECT json_extract(value, '$.name'), json_extract(value, '$.callers'), \
         json_extract(value, '$.rank') FROM json_each(call_rank())",
    );
    assert_eq!(ranked[0][0], json!("helper"));
    assert_eq!(ranked[0][1], json!(1));
    let total: f64 = ranked.iter().map(|row| row[2].as_f64().unwrap()).sum();
    assert!((total - 1.0).abs() < 1e-6, "{total}");
    let one = rows(dir.path(), "SELECT json_array_length(call_rank(1))");
    assert_eq!(one, vec![vec![json!(1)]]);
}

#[tokio::test]
async fn call_paths_and_call_dominators_walk_the_call_chain() {
    let dir = indexed_fixture().await;
    let id =
        |name: &str| format!("(SELECT id FROM nodes WHERE name = '{name}' AND kind = 'function')");
    let path = names(
        dir.path(),
        &format!(
            "SELECT json_extract(value, '$.name') FROM json_each(call_paths({}, {})) \
             ORDER BY json_extract(value, '$.path'), json_extract(value, '$.step')",
            id("main"),
            id("helper")
        ),
    );
    assert_eq!(path, ["main", "compute", "helper"]);
    let back = rows(
        dir.path(),
        &format!("SELECT call_paths({}, {})", id("helper"), id("main")),
    );
    assert_eq!(back, vec![vec![json!("[]")]]);
    let chain = names(
        dir.path(),
        &format!(
            "SELECT json_extract(value, '$.name') FROM json_each(call_dominators({}, {})) \
             ORDER BY json_extract(value, '$.step')",
            id("main"),
            id("helper")
        ),
    );
    assert_eq!(chain, ["main", "compute", "helper"]);
    let tree = rows(
        dir.path(),
        &format!(
            "SELECT json_extract(value, '$.name'), json_extract(value, '$.dominatorName') \
             FROM json_each(call_dominators({})) ORDER BY 1",
            id("main")
        ),
    );
    assert_eq!(
        tree,
        vec![
            vec![json!("compute"), json!("main")],
            vec![json!("helper"), json!("compute")],
            vec![json!("main"), Value::Null],
        ]
    );
    let unknown = rows(
        dir.path(),
        "SELECT call_dominators('function:none'), call_paths(NULL, 'x')",
    );
    assert_eq!(unknown, vec![vec![json!("[]"), Value::Null]]);
}

#[tokio::test]
async fn complexity_counts_the_branches_of_a_function() {
    let dir = indexed_fixture().await;
    let measured = rows(
        dir.path(),
        "SELECT json_extract(c, '$.cyclomatic'), json_extract(c, '$.file'), \
         json_extract(c, '$.line') FROM (SELECT complexity('src/lib.rs', 'pick') AS c)",
    );
    assert_eq!(
        measured,
        vec![vec![json!(2), json!("src/lib.rs"), json!(1)]]
    );
    let outside = run(dir.path(), "SELECT complexity('../x.rs', 'pick')").unwrap_err();
    assert!(outside.to_string().starts_with("complexity:"), "{outside}");
}

/// A Python function with two ways out, indexed: its syntax graph needs no compiler.
async fn greeter_fixture() -> TempDir {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("app/greeter.py"),
        "class Greeter:\n    def greet(self, name):\n        if not name:\n            raise ValueError(name)\n        return f'hi {name}'\n",
    );
    let cg = CodeGraph::init_sync(dir.path()).expect("init");
    cg.index_all(&IndexOptions::default())
        .await
        .expect("index_all");
    cg.close();
    dir
}

#[tokio::test]
async fn flow_text_dominators_and_paths_read_one_function_graph() {
    let dir = greeter_fixture().await;
    let root = dir.path();
    let text = rows(root, "SELECT flow_text('app/greeter.py', 'greet')");
    let text = text[0][0].as_str().unwrap();
    assert!(text.starts_with("Greeter.greet  app/greeter.py:"), "{text}");
    assert!(
        text.contains("if not name") && text.contains("├─ true → B"),
        "{text}"
    );

    // Every block is dominated by the `if`, the entry.
    let entry = rows(
        root,
        "SELECT json_extract(flow('app/greeter.py', 'greet'), '$.entry')",
    )[0][0]
        .as_i64()
        .unwrap();
    let dominated = rows(
        root,
        "SELECT json_extract(value, '$.block'), json_extract(value, '$.idom') \
         FROM json_each(flow_dominators('app/greeter.py', 'greet'))",
    );
    assert_eq!(dominated.len(), 4, "{dominated:?}");
    for row in &dominated {
        if row[0] != json!(entry) {
            assert_eq!(row[1], json!(entry), "{dominated:?}");
        }
    }

    // From the entry to the exit: through the `raise` and through the `return`.
    let sql = format!(
        "SELECT json_extract(value, '$.path'), group_concat(json_extract(value, '$.kind'), ' ') \
         FROM json_each(flow_paths('app/greeter.py', 'greet', {entry}, 'exit')) \
         GROUP BY json_extract(value, '$.path')"
    );
    let paths = rows(root, &sql);
    let mut shapes: Vec<String> = paths
        .iter()
        .map(|row| row[1].as_str().unwrap().to_string())
        .collect();
    shapes.sort();
    assert_eq!(shapes, ["switch raise exit", "switch return exit"]);
    let unknown = run(
        root,
        "SELECT flow_paths('app/greeter.py', 'greet', 'B99', 'exit')",
    )
    .unwrap_err();
    assert!(unknown.to_string().contains("B99"), "{unknown}");
}

#[tokio::test]
async fn flow_takes_a_cleanup_flag_and_flow_defs_needs_compiler_facts() {
    let dir = greeter_fixture().await;
    let root = dir.path();
    let kept = rows(
        root,
        "SELECT json_extract(flow('app/greeter.py', 'greet', 'source', 1), '$.function')",
    );
    assert_eq!(kept, vec![vec![json!("Greeter.greet")]]);
    let bad = run(
        root,
        "SELECT flow('app/greeter.py', 'greet', 'source', 'yes')",
    )
    .unwrap_err();
    assert!(bad.to_string().contains("cleanup is 0 or 1"), "{bad}");
    let no_facts = run(root, "SELECT flow_defs('app/greeter.py', 'greet', 'name')").unwrap_err();
    assert!(
        no_facts.to_string().contains("no def/use facts"),
        "{no_facts}"
    );
}

#[tokio::test]
async fn unguarded_cycles_are_the_recursion_no_guard_bounds() {
    let dir = indexed_fixture().await;
    let root = dir.path();
    let missing = run(root, "SELECT unguarded_cycles('ensure_sufficient_stack')").unwrap_err();
    assert!(missing.to_string().contains("no MIR store"), "{missing}");

    let call = |target: &str, to: u32, at: u32| {
        json!({"kind": "call", "label": format!("call {}(..)", target.rsplit("::").next().unwrap()),
               "succ": [{"to": to, "label": "ok"}], "target": {"name": target, "file": "src/lib.rs", "line": 1},
               "at": at, "lines": [at, at]})
    };
    let ret = json!({"kind": "return", "succ": [], "label": "return", "lines": [9, 9]});
    let body = |name: &str, kind: &str, parent: &str, blocks: Vec<Value>| {
        let record = json!({
            "name": name, "kind": kind, "async": false, "parent": parent,
            "file": root.join("src/lib.rs").to_string_lossy(),
            "def": [1, 1, 1, 28], "body": [1, 1, 3, 2], "entry": 0, "blocks": blocks
        });
        Body::parse(serde_json::value::to_raw_value(&record).unwrap()).unwrap()
    };
    // `walk` recurses with no guard; `safe` recurses inside the closure it hands the guard.
    let bodies = vec![
        body(
            "lib::walk",
            "fn",
            "lib",
            vec![call("lib::walk", 1, 2), ret.clone()],
        ),
        body(
            "lib::safe",
            "fn",
            "lib",
            vec![call("lib::ensure_sufficient_stack", 1, 5), ret.clone()],
        ),
        body(
            "lib::safe::{closure#0}",
            "closure",
            "lib::safe",
            vec![call("lib::safe", 1, 6), ret],
        ),
    ];
    let mut store = Store::open(root, true).unwrap().unwrap();
    let mut files = BTreeMap::new();
    files.insert(
        "src/lib.rs".to_string(),
        FileBodies {
            hash: "stale".into(),
            bodies,
        },
    );
    store.replace_files(&files).unwrap();
    drop(store);

    let found = rows(
        root,
        "SELECT json_extract(value, '$.function'), json_extract(value, '$.calls[0].lines'), \
         json_extract(value, '$.current') FROM json_each(unguarded_cycles('ensure_sufficient_stack'))",
    );
    assert_eq!(
        found,
        vec![vec![json!("lib::walk"), json!("[2]"), json!(0)]]
    );
    let unguarded = rows(
        root,
        "SELECT count(*) FROM json_each(unguarded_cycles('some_other_guard'))",
    );
    assert_eq!(
        unguarded,
        vec![vec![json!(3)]],
        "without its guard `safe` recurses too"
    );
    let none = run(root, "SELECT unguarded_cycles()").unwrap_err();
    assert!(
        none.to_string().contains("name the stack-depth guard"),
        "{none}"
    );
}

#[tokio::test]
async fn co_change_reads_the_files_that_change_together() {
    let dir = indexed_fixture().await;
    let root = dir.path();
    let git = |args: &[&str]| {
        let output = codegraph::git_env::git()
            .current_dir(root)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let no_repository = run(root, "SELECT co_change()").unwrap_err();
    assert!(
        no_repository.to_string().starts_with("co_change:"),
        "{no_repository}"
    );
    git(&["init", "-q"]);
    for round in 0..3 {
        write(
            &root.join("src/util.ts"),
            &format!("export const a = {round};\n"),
        );
        write(
            &root.join("src/main.ts"),
            &format!("export const b = {round};\n"),
        );
        git(&["add", "src/util.ts", "src/main.ts"]);
        git(&["commit", "-q", "-m", "both"]);
    }
    write(&root.join("src/lib.rs"), "pub fn other() {}\n");
    git(&["add", "src/lib.rs"]);
    git(&["commit", "-q", "-m", "one"]);
    let pairs = rows(
        root,
        "SELECT json_extract(value, '$.a'), json_extract(value, '$.b'), \
         json_extract(value, '$.together'), json_extract(value, '$.confidence') \
         FROM json_each(co_change())",
    );
    assert_eq!(
        pairs,
        vec![vec![
            json!("src/main.ts"),
            json!("src/util.ts"),
            json!(3),
            json!(1.0)
        ]]
    );
    assert_eq!(
        rows(root, "SELECT json_array_length(co_change(4))"),
        vec![vec![json!(0)]]
    );
}

/// `dependency_api` answers an empty array with no `Cargo.lock` (no locked
/// version, no artifact) and NULL for a NULL crate; a bad arity is an error.
#[tokio::test]
async fn dependency_api_is_empty_without_a_lockfile() {
    let dir = indexed_fixture().await;
    let root = dir.path();
    assert_eq!(
        rows(root, "SELECT dependency_api('serde')"),
        vec![vec![json!("[]")]]
    );
    assert_eq!(
        rows(root, "SELECT dependency_api(NULL)"),
        vec![vec![Value::Null]]
    );
    assert_eq!(
        rows(
            root,
            "SELECT json_array_length(dependency_api('serde', 'as%'))"
        ),
        vec![vec![json!(0)]]
    );
    let arity = run(root, "SELECT dependency_api('a', 'b', 'c')").unwrap_err();
    assert!(
        arity.to_string().contains("dependency_api takes"),
        "{arity}"
    );
}
