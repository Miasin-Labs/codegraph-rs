//! `codegraph query`: read-only SQL over the index ([`codegraph::sql`]).

use std::time::Duration;

use codegraph::sql::{SqlOptions, query};

use super::{error_msg, process, resolve_project_path};

/// codegraph query "<SQL>"
pub(crate) fn cmd_query(
    sql: &str,
    path_arg: Option<&str>,
    limit: usize,
    timeout_secs: u64,
    json: bool,
) {
    let project_path = resolve_project_path(path_arg);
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
