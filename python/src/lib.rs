//! Python bindings: read-only SQL over a project's code graph
//! ([`codegraph::sql`]), in process.

use std::path::Path;
use std::time::Duration;

use codegraph::find_nearest_codegraph_root;
use codegraph::sql::{SqlOptions, query};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;

/// Run one read-only statement on the index of the project holding `path`
/// (the nearest `.codegraph/` at or above it); the rows as JSON
/// (`{columns, rows, truncated?, timedOut?}`).
#[pyfunction]
#[pyo3(signature = (path, sql, limit=1000, timeout=60.0))]
fn query_json(
    py: Python<'_>,
    path: &str,
    sql: &str,
    limit: usize,
    timeout: f64,
) -> PyResult<String> {
    let root = find_nearest_codegraph_root(Path::new(path)).ok_or_else(|| {
        PyValueError::new_err(format!(
            "no codegraph index at or above {path:?} (run `codegraph init` there first)"
        ))
    })?;
    if !timeout.is_finite() || timeout < 0.0 {
        return Err(PyValueError::new_err(format!(
            "timeout must be a finite number of seconds, at least 0 (got {timeout})"
        )));
    }
    // A timeout past what a Duration holds means no deadline.
    let timeout = Duration::try_from_secs_f64(timeout).unwrap_or(Duration::MAX);
    let options = SqlOptions {
        max_rows: limit,
        timeout,
        compile: false,
        cancel: None,
    };
    let rows = py
        .detach(|| query(&root, sql, &options))
        .map_err(|failure| PyValueError::new_err(failure.to_string()))?;
    serde_json::to_string(&rows).map_err(|error| PyRuntimeError::new_err(error.to_string()))
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(query_json, m)?)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
