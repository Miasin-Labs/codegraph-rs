//! Read-only SQL over a project's index: one query surface for agents.
//!
//! A statement runs on its own read-only connection to `.codegraph/codegraph.db`
//! ([`crate::atlas::ro`]: it creates no file), with the MIR store attached as
//! `mir` when the project has one. Temporary views name what agents ask for
//! most ([`VIEWS`]); SQL functions read what the tables only point at
//! (`file_text`, `flow`, `mir_graph`). A statement must be one read-only
//! statement; it stops at a row or size budget (`truncated`) or at its
//! deadline (`timedOut`, with the rows read so far), and no further database
//! can be attached.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::limits::Limit;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Error as SqlError, InterruptHandle};
use serde_json::Value;

use crate::flow::{FlowOptions, Level, Selector, flow, syntax_flow};
use crate::mir::MirOptions;

/// The views every connection gets, over the tables of the index and the MIR
/// store. `calls` names both ends of each call edge; `mir_bodies` and
/// `mir_calls` say whether the file is unchanged since rustc compiled it.
const VIEWS: &str = "
CREATE TEMP VIEW calls AS
SELECT e.source AS caller_id, s.name AS caller, s.file_path AS caller_file,
       e.target AS callee_id, t.name AS callee, t.qualified_name AS callee_qualified,
       t.kind AS callee_kind, t.file_path AS callee_file, t.start_line AS callee_line,
       e.line, e.col,
       json_extract(e.metadata, '$.confidence') AS confidence,
       json_extract(e.metadata, '$.resolvedBy') AS resolved_by,
       json_extract(e.metadata, '$.synthesizedBy') AS synthesized_by
FROM main.edges e
JOIN main.nodes s ON s.id = e.source
JOIN main.nodes t ON t.id = e.target
WHERE e.kind = 'calls';
";

const MIR_VIEWS: &str = "
CREATE TEMP VIEW mir_bodies AS
SELECT b.rowid AS id, b.path, b.name, b.kind, b.is_async, b.parent,
       b.def_line, b.def_col, b.body_line, b.body_col, b.body_end_line, b.body_end_col,
       (f.hash IS i.content_hash) AS current,
       mir_graph(b.graph) AS graph
FROM mir.bodies b
JOIN mir.files f ON f.path = b.path
LEFT JOIN main.files i ON i.path = b.path;
CREATE TEMP VIEW mir_calls AS
SELECT c.path, c.caller, c.caller_line, c.line, c.target, c.target_path, c.target_line,
       c.dispatch, (f.hash IS i.content_hash) AS current
FROM mir.calls c
JOIN mir.files f ON f.path = c.path
LEFT JOIN main.files i ON i.path = c.path;
";

/// Limits of one statement.
#[derive(Debug, Clone)]
pub struct SqlOptions {
    /// At most this many rows.
    pub max_rows: usize,
    /// At most this many characters of row data (the JSON of the rows).
    pub max_chars: usize,
    /// The statement is interrupted after this long.
    pub timeout: Duration,
    /// `flow()` may compile: recompile a changed Rust file, run clang for
    /// C/C++. Off for the MCP server, which never builds.
    pub compile: bool,
    /// Set by the caller to stop the statement early (a cancelled call).
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for SqlOptions {
    fn default() -> Self {
        SqlOptions {
            max_rows: 500,
            max_chars: 24_000,
            timeout: Duration::from_secs(10),
            compile: false,
            cancel: None,
        }
    }
}

/// What a statement returned.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlRows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// More rows were left unread (row or size budget).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// The deadline (or a cancel) stopped the statement: `rows` are what it
    /// had produced.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub timed_out: bool,
}

impl SqlRows {
    /// Tab-separated rows under a header line, then a line saying why rows
    /// stopped, if they did.
    pub fn text(&self) -> String {
        let cell = |value: &Value| match value {
            Value::Null => "NULL".to_string(),
            Value::String(text) => text.replace('\t', " ").replace('\n', "\\n"),
            other => other.to_string(),
        };
        let mut lines = vec![self.columns.join("\t")];
        if self.columns.len() == 1 {
            // One column (a file's text, a graph): each value as it is.
            lines.extend(self.rows.iter().map(|row| match &row[0] {
                Value::String(text) => text.clone(),
                other => cell(other),
            }));
        } else {
            lines.extend(
                self.rows
                    .iter()
                    .map(|row| row.iter().map(cell).collect::<Vec<_>>().join("\t")),
            );
        }
        if self.timed_out {
            lines.push(format!(
                "(stopped at the deadline after {} rows)",
                self.rows.len()
            ));
        } else if self.truncated {
            lines.push(format!(
                "(first {} rows; more were left unread)",
                self.rows.len()
            ));
        }
        lines.join("\n")
    }
}

/// Why a statement did not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlFailure {
    /// The project has no index.
    NoIndex(PathBuf),
    /// Not exactly one statement, or one that would write.
    NotOneQuery(String),
    /// SQLite's own message (syntax, unknown table or column, a function's error).
    Sql(String),
}

impl std::fmt::Display for SqlFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SqlFailure::NoIndex(root) => write!(
                f,
                "no codegraph index in {} (`codegraph init` builds one)",
                root.display()
            ),
            SqlFailure::NotOneQuery(why) | SqlFailure::Sql(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for SqlFailure {}

/// Run `sql` on the index of `project_root`.
pub fn query(project_root: &Path, sql: &str, options: &SqlOptions) -> Result<SqlRows, SqlFailure> {
    let conn = open(project_root, options.compile)?;
    let stmt_error = |error: SqlError| match error {
        SqlError::MultipleStatement => {
            SqlFailure::NotOneQuery("one statement per query (no `;` between statements)".into())
        }
        other => SqlFailure::Sql(message(&other)),
    };
    let mut stmt = conn.prepare(sql).map_err(stmt_error)?;
    if !stmt.readonly() {
        return Err(SqlFailure::NotOneQuery(
            "the index is read-only: SELECT, WITH ... SELECT, VALUES, EXPLAIN or a read-only PRAGMA".into(),
        ));
    }
    let columns: Vec<String> = stmt.column_names().iter().map(|c| c.to_string()).collect();
    let mut answer = SqlRows {
        columns,
        ..SqlRows::default()
    };

    let interrupt = conn.get_interrupt_handle();
    let deadline = Instant::now() + options.timeout;
    let stopped = AtomicBool::new(false);
    let result = std::thread::scope(|scope| {
        let (done, finished) = mpsc::channel::<()>();
        let cancel = options.cancel.as_deref();
        let stopped = &stopped;
        scope.spawn(move || watch(&finished, deadline, cancel, stopped, &interrupt));
        let result = read_rows(&mut stmt, options, &mut answer);
        drop(done);
        result
    });
    match result {
        Ok(()) => Ok(answer),
        Err(_) if stopped.load(Ordering::Relaxed) => {
            answer.timed_out = true;
            Ok(answer)
        }
        Err(error) => Err(SqlFailure::Sql(message(&error))),
    }
}

/// Interrupt the statement at `deadline` or when `cancel` is set, unless
/// `finished` says it ended first.
fn watch(
    finished: &mpsc::Receiver<()>,
    deadline: Instant,
    cancel: Option<&AtomicBool>,
    stopped: &AtomicBool,
    interrupt: &InterruptHandle,
) {
    while finished.recv_timeout(Duration::from_millis(25)) == Err(mpsc::RecvTimeoutError::Timeout) {
        let cancelled = cancel.is_some_and(|flag| flag.load(Ordering::Relaxed));
        if cancelled || Instant::now() >= deadline {
            stopped.store(true, Ordering::Relaxed);
            interrupt.interrupt();
            return;
        }
    }
}

fn read_rows(
    stmt: &mut rusqlite::Statement<'_>,
    options: &SqlOptions,
    answer: &mut SqlRows,
) -> rusqlite::Result<()> {
    let width = answer.columns.len();
    let mut rows = stmt.query([])?;
    let mut chars = 0usize;
    while let Some(row) = rows.next()? {
        if answer.rows.len() == options.max_rows {
            answer.truncated = true;
            break;
        }
        let mut values = Vec::with_capacity(width);
        for index in 0..width {
            values.push(json_value(row.get_ref(index)?));
        }
        let cost = serde_json::to_string(&values).map_or(0, |text| text.len() + 1);
        if chars + cost > options.max_chars && !answer.rows.is_empty() {
            answer.truncated = true;
            break;
        }
        chars += cost;
        answer.rows.push(values);
    }
    Ok(())
}

fn json_value(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => Value::from(n),
        ValueRef::Real(x) => Value::from(x),
        ValueRef::Text(text) => Value::from(String::from_utf8_lossy(text).into_owned()),
        ValueRef::Blob(bytes) => Value::from(format!("<{} byte blob>", bytes.len())),
    }
}

/// SQLite's message without rusqlite's wrapping.
fn message(error: &SqlError) -> String {
    match error {
        SqlError::SqliteFailure(_, Some(text)) => text.clone(),
        SqlError::UserFunctionError(inner) => inner.to_string(),
        other => other.to_string(),
    }
}

/// A read-only connection to the project's index with the MIR store, the
/// views and the functions; nothing further can be attached.
fn open(project_root: &Path, compile: bool) -> Result<Connection, SqlFailure> {
    let codegraph_dir = crate::directory::get_codegraph_dir(project_root);
    let index = codegraph_dir.join("codegraph.db");
    if !index.is_file() {
        return Err(SqlFailure::NoIndex(project_root.to_path_buf()));
    }
    let busy = Duration::from_secs(2);
    let setup =
        |error: SqlError| SqlFailure::Sql(format!("opening the index: {}", message(&error)));
    let conn = crate::atlas::ro::open_read_only(&index, busy).map_err(setup)?;
    register_functions(&conn, project_root, compile).map_err(setup)?;
    conn.execute_batch(VIEWS).map_err(setup)?;
    let mir = crate::mir::store::db_path(project_root);
    let mut attached = 0;
    if mir.is_file() {
        crate::atlas::ro::attach_read_only(&conn, &mir, "mir").map_err(setup)?;
        conn.execute_batch(MIR_VIEWS).map_err(setup)?;
        attached = 1;
    }
    conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, attached)
        .map_err(setup)?;
    Ok(conn)
}

fn register_functions(
    conn: &Connection,
    project_root: &Path,
    compile: bool,
) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("mir_graph", 1, flags, |ctx| {
        let blob = ctx.get_raw(0).as_blob()?;
        let bytes = miniz_oxide::inflate::decompress_to_vec(blob)
            .map_err(|error| user_error(format!("mir_graph: not a stored graph ({error:?})")))?;
        String::from_utf8(bytes).map_err(|_| user_error("mir_graph: not UTF-8".into()))
    })?;

    let root = project_root.to_path_buf();
    conn.create_scalar_function("file_text", -1, FunctionFlags::SQLITE_UTF8, move |ctx| {
        file_text(&root, ctx)
    })?;

    let root = project_root.to_path_buf();
    conn.create_scalar_function("flow", -1, FunctionFlags::SQLITE_UTF8, move |ctx| {
        flow_json(&root, compile, ctx)
    })?;
    Ok(())
}

fn user_error(message: String) -> SqlError {
    SqlError::UserFunctionError(message.into())
}

/// `file_text(path[, first_line[, last_line]])`: a project file's text, the
/// whole file or 1-based inclusive lines.
fn file_text(root: &Path, ctx: &Context<'_>) -> rusqlite::Result<Option<String>> {
    if !(1..=3).contains(&ctx.len()) {
        return Err(user_error(
            "file_text(path[, first_line[, last_line]])".into(),
        ));
    }
    let Some(relative) = ctx.get::<Option<String>>(0)? else {
        return Ok(None);
    };
    let path = project_file(root, &relative).ok_or_else(|| {
        user_error(format!(
            "file_text: {relative} is not a path inside the project"
        ))
    })?;
    let text = std::fs::read_to_string(&path)
        .map_err(|error| user_error(format!("file_text: {relative}: {error}")))?;
    if ctx.len() == 1 {
        return Ok(Some(text));
    }
    let first = ctx.get::<i64>(1)?.max(1) as usize;
    let last = if ctx.len() == 3 {
        ctx.get::<i64>(2)?.max(0) as usize
    } else {
        usize::MAX
    };
    let lines: Vec<&str> = text
        .lines()
        .skip(first - 1)
        .take(last.saturating_sub(first - 1))
        .collect();
    Ok(Some(lines.join("\n")))
}

/// `relative` under `root`, when it names a path inside it.
fn project_file(root: &Path, relative: &str) -> Option<PathBuf> {
    let relative = Path::new(relative);
    relative
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        .then(|| root.join(relative))
}

/// `flow(path, function_or_line[, level])`: the function's control-flow graph
/// as JSON (`codegraph flow --json`).
fn flow_json(root: &Path, compile: bool, ctx: &Context<'_>) -> rusqlite::Result<String> {
    if !(2..=3).contains(&ctx.len()) {
        return Err(user_error("flow(path, function_or_line[, level])".into()));
    }
    let relative: String = ctx.get(0)?;
    if project_file(root, &relative).is_none() {
        return Err(user_error(format!(
            "flow: {relative} is not a path inside the project"
        )));
    }
    let selector = Selector::parse(&match ctx.get_raw(1) {
        ValueRef::Integer(line) => line.to_string(),
        _ => ctx.get::<String>(1)?,
    });
    let level = if ctx.len() == 3 {
        ctx.get::<String>(2)?
            .parse::<Level>()
            .map_err(|error| user_error(format!("flow: {error}")))?
    } else {
        Level::default()
    };
    let options = FlowOptions {
        level,
        cleanup: false,
        refresh: compile,
        mir: MirOptions::from_env(),
    };
    let is_c = Path::new(&relative)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e, "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh"));
    let graph = if is_c && !compile {
        syntax_flow(
            root,
            &relative,
            &selector,
            "LLVM graphs are built only by the CLI",
        )
    } else {
        flow(root, &relative, &selector, &options)
    }
    .map_err(|error| user_error(format!("flow: {error}")))?;
    serde_json::to_string(&graph).map_err(|error| user_error(format!("flow: {error}")))
}
