//! `codegraph query`: read-only SQL over the index ([`codegraph::sql`]).

use std::time::Duration;

use codegraph::sql::{SqlOptions, query};

use super::{
    CodeGraph,
    IndexOptions,
    OpenOptions,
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
        sync_first(path_arg).await;
    }
    let options = SqlOptions {
        max_rows: limit,
        max_chars: usize::MAX,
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
async fn sync_first(path_arg: Option<&str>) {
    let Ok(project_path) = resolve_writable_project_path(path_arg) else {
        return;
    };
    let Ok(cg) = CodeGraph::open(&project_path, &OpenOptions::default()) else {
        return;
    };
    let options = IndexOptions {
        dependency_scan: true,
        ..IndexOptions::default()
    };
    match cg.sync(&options).await {
        Ok(result) => super::lifecycle::after_sync(&project_path, &result),
        Err(error) => eprintln!("codegraph: sync failed, reading the index as it is: {error}"),
    }
    cg.close();
}
