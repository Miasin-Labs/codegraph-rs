//! A sync stopped by its abort signal during the read-only scan writes
//! nothing: the index stays as it was, and the next sync still sees the change.

use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use codegraph::sql::{SqlOptions, query};
use codegraph::{CodeGraph, IndexOptions};
use tempfile::TempDir;

fn function_names(root: &Path) -> Vec<String> {
    let rows = query(
        root,
        "SELECT name FROM nodes WHERE kind = 'function' ORDER BY name",
        &SqlOptions::default(),
    )
    .expect("query the index");
    rows.rows
        .iter()
        .map(|row| row[0].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn a_sync_stopped_during_its_scan_leaves_the_index_as_it_was() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("lib.rs"), "fn before() {}\n").unwrap();
    let cg = CodeGraph::init_sync(dir.path()).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    assert_eq!(function_names(dir.path()), vec!["before"]);

    fs::write(dir.path().join("lib.rs"), "fn renamed_function() {}\n").unwrap();
    let stop = AtomicBool::new(true);
    let stopped = cg
        .sync(&IndexOptions {
            signal: Some(&stop),
            ..IndexOptions::default()
        })
        .await
        .unwrap();
    assert!(stopped.aborted);
    assert_eq!(stopped.files_modified, 0);
    assert_eq!(function_names(dir.path()), vec!["before"]);

    let resumed = cg.sync(&IndexOptions::default()).await.unwrap();
    assert!(!resumed.aborted);
    assert_eq!(resumed.files_modified, 1);
    assert_eq!(function_names(dir.path()), vec!["renamed_function"]);
}
