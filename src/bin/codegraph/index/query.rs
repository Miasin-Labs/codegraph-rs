//! `codegraph query`: read-only SQL over the index ([`codegraph::sql`]).

use std::time::Duration;

use codegraph::Rebuild;
use codegraph::sql::{SqlOptions, query};

use super::{
    CodeGraph,
    IndexOptions,
    error_msg,
    is_initialized,
    process,
    resolve_project_path,
    resolve_writable_project_path,
};

/// codegraph query "<SQL>"
pub(crate) async fn cmd_query(
    sql: &str,
    path_arg: Option<&str>,
    limit: usize,
    timeout_secs: u64,
    sync: bool,
    json: bool,
) {
    let project_path = resolve_project_path(path_arg);
    if !is_initialized(&project_path) {
        error_msg(&format!(
            "CodeGraph not initialized in {} (run \"codegraph init\")",
            project_path.display()
        ));
        process::exit(1);
    }
    if sync {
        sync_first(path_arg, Duration::from_secs(timeout_secs)).await;
    }
    let options = SqlOptions {
        max_rows: limit,
        timeout: Duration::from_secs(timeout_secs),
        compile: true,
        cancel: None,
    };
    match query(&project_path, sql, &options) {
        Ok(rows) if json => match serde_json::to_string_pretty(&rows) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                error_msg(&error.to_string());
                process::exit(1);
            }
        },
        Ok(rows) => println!("{}", rows.text()),
        Err(failure) => {
            error_msg(&failure.to_string());
            process::exit(1);
        }
    }
}

/// Bring the index up to date with the files before reading it, when this
/// checkout owns it (an index borrowed from another checkout is only read).
/// A failed sync leaves the index as it was: the query still answers.
async fn sync_first(path_arg: Option<&str>, lock_wait: Duration) {
    let Ok(project_path) = resolve_writable_project_path(path_arg) else {
        return;
    };
    let Ok(cg) = CodeGraph::open(&project_path) else {
        return;
    };
    // Another process's index or sync is waited for (the query then reads
    // what it wrote) up to the statement's own budget.
    let options = IndexOptions {
        dependency_scan: true,
        lock_wait,
        ..IndexOptions::default()
    };
    // A sync re-reads only changed files, so an index an older extractor
    // built keeps its old rows for the rest: rebuild it from scratch. The
    // rebuild decides staleness under the file lock, so concurrent queries
    // rebuild once and never clear each other's work.
    if cg.is_index_stale().unwrap_or(false) {
        eprintln!("codegraph: the index was built by an older extractor; rebuilding it");
        match cg.rebuild_if_stale(&options).await {
            Ok(Rebuild::Rebuilt(result)) if result.success => {
                super::super::layers::after_write(&project_path, true, true, false);
            }
            Ok(Rebuild::Rebuilt(_)) => eprintln!("codegraph: the rebuild failed"),
            Ok(Rebuild::Current) => {}
            Ok(Rebuild::Locked) => {
                eprintln!("codegraph: another process is still writing the index");
            }
            Err(error) => eprintln!("codegraph: the rebuild failed: {error}"),
        }
    } else {
        match cg.sync(&options).await {
            Ok(result) if result.files_checked == 0 => {
                eprintln!("codegraph: another process is still writing the index");
            }
            Ok(result) => super::lifecycle::after_sync(&project_path, &result),
            Err(error) => eprintln!("codegraph: sync failed, reading the index as it is: {error}"),
        }
    }
    cg.close();
}
