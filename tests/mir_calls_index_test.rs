//! rustc's resolved calls (the MIR store's `calls`) written over the name rules' edges.
//! The store is written by hand here: what rustc would record for these files.

use std::fs;
use std::path::Path;

use codegraph::db::{DatabaseConnection, get_database_path};
use codegraph::extraction::hash_content;
use codegraph::mir::store::{Store, db_path};
use codegraph::{CodeGraph, IndexOptions};

const LIB: &str = "pub mod a;\npub mod b;\n\n\
pub fn go() {\n    let t = external::make();\n    t.ping();\n    helper();\n}\n\n\
fn helper() {}\n";
const A: &str = "pub struct Thing;\nimpl Thing {\n    pub fn ping(&self) {}\n}\n";
const B: &str = "pub fn helper() {}\n";

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn strings(root: &Path, sql: &str) -> Vec<String> {
    let conn = DatabaseConnection::open(get_database_path(root)).unwrap();
    let db = conn.get_db().unwrap();
    let mut stmt = db.conn().prepare(sql).unwrap();
    stmt.query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn store_calls(root: &Path, files: &[(&str, &str)], calls: &[(&str, u32, &str, &str, u32)]) {
    drop(Store::open(root, true).unwrap());
    let conn = rusqlite::Connection::open(db_path(root)).unwrap();
    for (path, content) in files {
        conn.execute(
            "INSERT INTO files (path, hash, updated_at) VALUES (?1, ?2, 0)",
            rusqlite::params![path, hash_content(content)],
        )
        .unwrap();
    }
    for (path, line, target, target_path, target_line) in calls {
        conn.execute(
            "INSERT INTO calls (path, caller, caller_line, line, target, target_path, target_line)
             VALUES (?1, 'demo::go', 4, ?2, ?3, ?4, ?5)",
            rusqlite::params![path, line, target, target_path, target_line],
        )
        .unwrap();
    }
}

const CALLS: &str = "SELECT t.qualified_name || ' ' || t.file_path || ' ' ||
        json_extract(e.metadata, '$.resolvedBy')
     FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
     WHERE e.kind = 'calls' AND s.name = 'go' ORDER BY 1";

#[tokio::test(flavor = "current_thread")]
async fn rustc_calls_replace_the_name_rules_on_their_lines() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    write(
        &root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(&root.join("src/lib.rs"), LIB);
    write(&root.join("src/a.rs"), A);
    write(&root.join("src/b.rs"), B);
    let cg = CodeGraph::init_sync(root).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();

    // The name rules: `helper()` is the crate root's, `t.ping()` the only `ping`.
    let before = strings(root, CALLS);
    assert!(
        before.iter().any(|e| e.starts_with("helper src/lib.rs")),
        "{before:#?}"
    );

    // rustc says `t.ping()` is `Thing::ping` and (for the test) `helper()` is `b::helper`.
    store_calls(
        root,
        &[("src/lib.rs", LIB), ("src/a.rs", A), ("src/b.rs", B)],
        &[
            ("src/lib.rs", 6, "demo::a::Thing::ping", "src/a.rs", 3),
            ("src/lib.rs", 7, "demo::b::helper", "src/b.rs", 1),
        ],
    );
    let applied = cg.apply_mir_calls().unwrap();
    assert_eq!((applied.lines, applied.edges_added), (2, 1), "{applied:?}");
    assert_eq!(applied.edges_removed, 1, "{applied:?}");

    let after = strings(root, CALLS);
    assert_eq!(
        after,
        vec![
            "Thing::ping src/a.rs rustc".to_string(),
            "helper src/b.rs rustc".to_string(),
        ],
        "{after:#?}"
    );
    let left = strings(
        root,
        "SELECT reference_name FROM unresolved_refs WHERE reference_name LIKE '%ping'",
    );
    assert!(left.is_empty(), "{left:?}");

    // A file edited since rustc compiled it keeps the name rules' answer.
    write(&root.join("src/lib.rs"), &format!("{LIB}\n"));
    cg.sync(&IndexOptions::default()).await.unwrap();
    let applied = cg.apply_mir_calls().unwrap();
    assert_eq!(applied.lines, 0, "{applied:?}");
    cg.close();
}

const SCIP_LIB: &str =
    "pub mod b;\n\npub fn go() {\n    helper();\n    let f = b::helper;\n}\n\nfn helper() {}\n";
const SCIP_B: &str = "pub fn helper() {}\n";

/// A SCIP indexer's reference settles a call the index recorded by that name; a reference that
/// is no call (`let f = b::helper;`) adds no call.
#[tokio::test(flavor = "current_thread")]
async fn scip_references_settle_calls_by_name() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    write(
        &root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(&root.join("src/lib.rs"), SCIP_LIB);
    write(&root.join("src/b.rs"), SCIP_B);
    let cg = CodeGraph::init_sync(root).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    assert!(
        strings(root, CALLS)
            .iter()
            .any(|e| e.starts_with("helper src/lib.rs")),
        "{:#?}",
        strings(root, CALLS)
    );

    let conn = codegraph::scip::store::open(root).unwrap();
    for (path, content) in [("src/lib.rs", SCIP_LIB), ("src/b.rs", SCIP_B)] {
        conn.execute(
            "INSERT INTO files (path, hash, language) VALUES (?1, ?2, 'rust')",
            rusqlite::params![path, hash_content(content)],
        )
        .unwrap();
    }
    let symbol = "rust-analyzer cargo demo 0.1.0 b/helper().";
    conn.execute(
        "INSERT INTO defs (symbol, path, line) VALUES (?1, 'src/b.rs', 1)",
        [symbol],
    )
    .unwrap();
    for line in [4, 5] {
        conn.execute(
            "INSERT INTO refs (path, line, symbol) VALUES ('src/lib.rs', ?1, ?2)",
            rusqlite::params![line, symbol],
        )
        .unwrap();
    }
    drop(conn);

    let applied = cg.apply_scip_calls().unwrap();
    assert_eq!(applied.lines, 1, "{applied:?}");
    assert_eq!(
        strings(root, CALLS),
        vec!["helper src/b.rs scip".to_string()]
    );
    cg.close();
}
