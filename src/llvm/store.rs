//! `.codegraph/llvm/llvm.db`: every function a translation unit defines in the project, with its
//! graph and the calls it makes, and what each unit was compiled from.
//!
//! A body is one function by its linker identity: its symbol, so an inline function or a
//! template defined in a header (`linkonce_odr` in every unit that uses it) is one body; a
//! function of internal linkage (`static`, an anonymous namespace) is told apart by where it is
//! defined. `unit_bodies` lists every unit that defines each body: a body goes once no unit
//! does. A call row belongs to its calling body and names the symbol it calls; the body that
//! symbol is (its target) is a join, so a call into another unit lands as soon as that unit is
//! stored. `files` holds the content hash each file's rows were compiled from. The store is the
//! layer's own database, rebuilt whenever [`STORE_VERSION`] changes.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::{CodeGraphError, Result};
use crate::flow::{Call, FlowGraph};

/// Bump when what a row means changes: the store is then rebuilt.
pub const STORE_VERSION: u32 = 1;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS units (
    path TEXT PRIMARY KEY,
    fingerprint TEXT NOT NULL,
    ok INTEGER NOT NULL,
    error TEXT,
    deps BLOB,
    compiled_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS files (
    path TEXT PRIMARY KEY,
    hash TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS bodies (
    key TEXT PRIMARY KEY,
    symbol TEXT NOT NULL,
    name TEXT NOT NULL,
    path TEXT NOT NULL,
    line INTEGER NOT NULL,
    end_line INTEGER NOT NULL,
    unit TEXT NOT NULL,
    graph BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bodies_path ON bodies(path, line);
CREATE INDEX IF NOT EXISTS idx_bodies_symbol ON bodies(symbol);
CREATE TABLE IF NOT EXISTS unit_bodies (
    unit TEXT NOT NULL,
    key TEXT NOT NULL,
    PRIMARY KEY (unit, key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_unit_bodies_key ON unit_bodies(key);
CREATE TABLE IF NOT EXISTS calls (
    caller TEXT NOT NULL,
    line INTEGER NOT NULL,
    col INTEGER NOT NULL,
    callee TEXT,
    callee_key TEXT,
    callee_name TEXT
);
CREATE INDEX IF NOT EXISTS idx_calls_caller ON calls(caller);
CREATE INDEX IF NOT EXISTS idx_calls_callee ON calls(callee_key);
";

const TABLES: [&str; 5] = ["units", "files", "bodies", "unit_bodies", "calls"];

/// `.codegraph/llvm/llvm.db`.
pub fn db_path(project_root: &Path) -> PathBuf {
    super::llvm_dir(project_root).join("llvm.db")
}

/// The store a read uses: the project's own, else (a seeded linked worktree) the main
/// checkout's, which is only ever read.
pub fn read_db_path(project_root: &Path) -> PathBuf {
    let own = db_path(project_root);
    if own.is_file() {
        return own;
    }
    crate::directory::borrowed_layer_root(project_root).map_or(own, |main| db_path(&main))
}

fn db_error(error: rusqlite::Error) -> CodeGraphError {
    CodeGraphError::other(format!("llvm store: {error}"))
}

/// A body to store.
#[derive(Debug, Clone)]
pub struct NewBody {
    /// Its identity: the symbol, or `symbol path:line` for internal linkage.
    pub key: String,
    pub symbol: String,
    /// The demangled name (the symbol for C).
    pub name: String,
    /// Project-relative file of its definition.
    pub path: String,
    pub line: u32,
    pub end_line: u32,
    /// The raw graph's JSON, deflated.
    pub graph: Vec<u8>,
    pub calls: Vec<NewCall>,
}

/// A call to store with its body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCall {
    pub line: u32,
    pub col: u32,
    /// The symbol called; `None` through a register.
    pub callee: Option<String>,
    /// The key of the body it runs when the project defines it (internal linkage resolved
    /// within the unit); `None` for an indirect call.
    pub callee_key: Option<String>,
    pub callee_name: Option<String>,
}

/// A translation unit that compiled: what its rows replace.
#[derive(Debug, Clone)]
pub struct Compiled {
    pub path: String,
    pub fingerprint: String,
    /// The files the compile read, deflated (absolute paths, one per line).
    pub deps: Vec<u8>,
    /// The key of every project function the unit defines.
    pub defined: Vec<String>,
    /// The bodies this unit's compile writes (those no other unit of the sync wrote first).
    pub bodies: Vec<NewBody>,
    /// The content hash of the unit and of every file of its bodies, as compiled.
    pub hashes: BTreeMap<String, String>,
}

/// What an earlier compile of a unit was.
#[derive(Debug, Clone, Default)]
pub struct UnitState {
    pub fingerprint: String,
    pub ok: bool,
    /// The files it read (absolute), when it compiled.
    pub deps: Vec<PathBuf>,
}

/// A stored body without its graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyRow {
    pub key: String,
    pub symbol: String,
    pub name: String,
    pub path: String,
    pub line: u32,
    pub end_line: u32,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open the project's store for a sync, creating it.
    pub fn open(project_root: &Path) -> Result<Store> {
        crate::directory::ensure_data_dir(project_root)?;
        std::fs::create_dir_all(super::llvm_dir(project_root))?;
        let conn = crate::layer::open_store(&db_path(project_root), SCHEMA, STORE_VERSION, &TABLES)
            .map_err(db_error)?;
        Ok(Store { conn })
    }

    /// Open the project's store for reading, creating nothing; `None` when it does not exist.
    pub fn open_read_only(project_root: &Path) -> Option<Store> {
        let path = read_db_path(project_root);
        if !path.is_file() {
            return None;
        }
        let conn = crate::db::ro::open_read_only(&path, Duration::from_secs(2)).ok()?;
        let version = crate::layer::meta(&conn, "version").ok().flatten();
        (version == Some(STORE_VERSION.to_string())).then_some(Store { conn })
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        crate::layer::meta(&self.conn, key).map_err(db_error)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        crate::layer::set_meta(&self.conn, key, value).map_err(db_error)
    }

    /// Every unit an earlier sync compiled, by project-relative path.
    pub fn units(&self) -> Result<HashMap<String, UnitState>> {
        let mut statement = self
            .conn
            .prepare("SELECT path, fingerprint, ok, deps FROM units")
            .map_err(db_error)?;
        let rows = statement
            .query_map([], |row| {
                let deps: Option<Vec<u8>> = row.get(3)?;
                Ok((
                    row.get::<_, String>(0)?,
                    UnitState {
                        fingerprint: row.get(1)?,
                        ok: row.get(2)?,
                        deps: deps.map(|blob| decode_deps(&blob)).unwrap_or_default(),
                    },
                ))
            })
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    /// Store a unit that compiled, in one transaction: it now defines exactly `defined`, and
    /// its new bodies replace those of the same keys with their calls.
    pub fn record_compiled(&mut self, unit: &Compiled) -> Result<()> {
        let now = crate::utils::now_ms();
        let tx = self.conn.transaction().map_err(db_error)?;
        tx.execute(
            "INSERT INTO units (path, fingerprint, ok, error, deps, compiled_at)
             VALUES (?1, ?2, 1, NULL, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET fingerprint = excluded.fingerprint, ok = 1,
             error = NULL, deps = excluded.deps, compiled_at = excluded.compiled_at",
            params![unit.path, unit.fingerprint, unit.deps, now],
        )
        .map_err(db_error)?;
        tx.execute("DELETE FROM unit_bodies WHERE unit = ?1", [&unit.path])
            .map_err(db_error)?;
        {
            let mut defines = tx
                .prepare("INSERT OR IGNORE INTO unit_bodies (unit, key) VALUES (?1, ?2)")
                .map_err(db_error)?;
            for key in &unit.defined {
                defines.execute([&unit.path, key]).map_err(db_error)?;
            }
            let mut body = tx
                .prepare(
                    "INSERT OR REPLACE INTO bodies (key, symbol, name, path, line, end_line,
                     unit, graph) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )
                .map_err(db_error)?;
            let mut forget_calls = tx
                .prepare("DELETE FROM calls WHERE caller = ?1")
                .map_err(db_error)?;
            let mut call = tx
                .prepare(
                    "INSERT INTO calls (caller, line, col, callee, callee_key, callee_name)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .map_err(db_error)?;
            for new in &unit.bodies {
                body.execute(params![
                    new.key,
                    new.symbol,
                    new.name,
                    new.path,
                    new.line,
                    new.end_line,
                    unit.path,
                    new.graph
                ])
                .map_err(db_error)?;
                forget_calls.execute([&new.key]).map_err(db_error)?;
                for row in &new.calls {
                    call.execute(params![
                        new.key,
                        row.line,
                        row.col,
                        row.callee,
                        row.callee_key,
                        row.callee_name
                    ])
                    .map_err(db_error)?;
                }
            }
            let mut file = tx
                .prepare(
                    "INSERT INTO files (path, hash) VALUES (?1, ?2)
                     ON CONFLICT(path) DO UPDATE SET hash = excluded.hash",
                )
                .map_err(db_error)?;
            for (path, hash) in &unit.hashes {
                file.execute([path, hash]).map_err(db_error)?;
            }
        }
        tx.commit().map_err(db_error)
    }

    /// Note a unit that did not compile: its first error, and the fingerprint of the inputs that
    /// failed (unchanged, they are not compiled again). Its earlier rows stay.
    pub fn record_failed(&self, path: &str, fingerprint: &str, error: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO units (path, fingerprint, ok, error, deps, compiled_at)
                 VALUES (?1, ?2, 0, ?3, NULL, ?4)
                 ON CONFLICT(path) DO UPDATE SET fingerprint = excluded.fingerprint, ok = 0,
                 error = excluded.error, compiled_at = excluded.compiled_at",
                params![path, fingerprint, error, crate::utils::now_ms()],
            )
            .map_err(db_error)?;
        Ok(())
    }

    /// Forget the units `keep` rejects (gone from the database or the project), then every
    /// body no unit defines, the calls of forgotten bodies and the files nothing comes from.
    /// Returns how many units were forgotten.
    pub fn retain_units(&mut self, keep: impl Fn(&str) -> bool) -> Result<usize> {
        let gone: Vec<String> = self
            .units()?
            .into_keys()
            .filter(|path| !keep(path))
            .collect();
        let tx = self.conn.transaction().map_err(db_error)?;
        for path in &gone {
            tx.execute("DELETE FROM units WHERE path = ?1", [path])
                .map_err(db_error)?;
            tx.execute("DELETE FROM unit_bodies WHERE unit = ?1", [path])
                .map_err(db_error)?;
        }
        tx.execute_batch(
            "DELETE FROM bodies WHERE key NOT IN (SELECT key FROM unit_bodies);
             DELETE FROM calls WHERE caller NOT IN (SELECT key FROM bodies);
             DELETE FROM files WHERE path NOT IN (SELECT path FROM bodies)
                 AND path NOT IN (SELECT path FROM units);",
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        Ok(gone.len())
    }

    /// Units that did not compile, with their first error.
    pub fn failed_units(&self) -> Result<Vec<(String, String)>> {
        let mut statement = self
            .conn
            .prepare("SELECT path, COALESCE(error, '') FROM units WHERE ok = 0 ORDER BY path")
            .map_err(db_error)?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    fn count(&self, table: &str) -> Result<usize> {
        self.conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|count| count as usize)
            .map_err(db_error)
    }

    pub fn body_count(&self) -> Result<usize> {
        self.count("bodies")
    }

    pub fn call_count(&self) -> Result<usize> {
        self.count("calls")
    }

    /// The hash `path`'s rows were compiled from.
    pub fn file_hash(&self, path: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT hash FROM files WHERE path = ?1", [path], |row| {
                row.get(0)
            })
            .optional()
            .map_err(db_error)
    }

    /// The bodies defined in `path`, in line order.
    pub fn bodies_in(&self, path: &str) -> Result<Vec<BodyRow>> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT key, symbol, name, path, line, end_line FROM bodies WHERE path = ?1
                 ORDER BY line, key",
            )
            .map_err(db_error)?;
        let rows = statement
            .query_map([path], |row| {
                Ok(BodyRow {
                    key: row.get(0)?,
                    symbol: row.get(1)?,
                    name: row.get(2)?,
                    path: row.get(3)?,
                    line: row.get(4)?,
                    end_line: row.get(5)?,
                })
            })
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    /// The project functions a body calls, in first-call order, each with the lines calling it.
    pub fn callees(&self, key: &str, project_root: &Path) -> Result<Vec<Call>> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT c.line, t.name, t.path, t.line FROM calls c
                 JOIN bodies t ON t.key = c.callee_key
                 WHERE c.caller = ?1 ORDER BY c.rowid",
            )
            .map_err(db_error)?;
        let rows = statement
            .query_map([key], |row| {
                Ok((
                    row.get::<_, u32>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, u32>(3)?,
                ))
            })
            .map_err(db_error)?;
        let mut calls: Vec<Call> = Vec::new();
        for row in rows {
            let (at, name, path, line) = row.map_err(db_error)?;
            let file = project_root.join(&path).display().to_string();
            let index = match calls
                .iter()
                .position(|call| call.file == file && call.line == line)
            {
                Some(index) => index,
                None => {
                    calls.push(Call {
                        name,
                        file,
                        line,
                        call_lines: Vec::new(),
                        dispatch: None,
                        impls: Vec::new(),
                    });
                    calls.len() - 1
                }
            };
            calls[index].call_lines.push(at);
        }
        Ok(calls)
    }

    /// A body's raw graph.
    pub fn graph(&self, key: &str) -> Result<FlowGraph> {
        let blob: Vec<u8> = self
            .conn
            .query_row("SELECT graph FROM bodies WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .map_err(db_error)?;
        let bytes = crate::layer::inflate(&blob).map_err(|error| {
            CodeGraphError::other(format!("llvm store: corrupt graph: {error}"))
        })?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

/// A unit's dependency list as stored.
pub(super) fn encode_deps(deps: &[PathBuf]) -> Vec<u8> {
    let text: Vec<String> = deps
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    crate::layer::deflate(text.join("\n").as_bytes())
}

fn decode_deps(blob: &[u8]) -> Vec<PathBuf> {
    let Ok(bytes) = crate::layer::inflate(blob) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&bytes)
        .lines()
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}
