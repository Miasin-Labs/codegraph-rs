//! What the compiler layers share: the MIR layer (`crate::mir`, rustc's graphs of Rust) and the
//! LLVM layer (`crate::llvm`, clang's IR of C and C++). Each keeps its own SQLite store under
//! `.codegraph/`, written by one hidden `codegraph <layer> sync` at a time (an OS file lock) that
//! `init`/`index`/`sync` start detached; rows say whether the file they came from still reads as
//! it did ([`hash_file`], the SQL views' `current`).

mod lock;

use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

pub(crate) use lock::StoreLock;
use rusqlite::{Connection, OptionalExtension, params};

use crate::sync::background::BackgroundSync;

/// How a layer's sync ended.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase", tag = "status", content = "detail")]
pub enum SyncStatus {
    /// The compiler ran (some crates or translation units may have failed: the outcome lists
    /// them).
    Ran,
    /// No input changed since the last sync.
    Cached,
    /// Another sync holds the project's lock of the layer.
    Busy,
    /// The budget ran out; what finished was stored.
    TimedOut,
    /// No usable compiler: no toolchain with `rustc-dev`, no clang (why).
    NoToolchain(String),
    /// The sync could not run: cargo, the driver or the build's configure failed (why).
    Failed(String),
    /// Nothing of the project can be compiled (why): no files of the language, none in a cargo
    /// package or a compile database. Not a failure.
    NothingToCompile(String),
}

/// A file's content hash as the index computes it (lossy UTF-8, SHA-256).
pub(crate) fn hash_file(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(crate::utils::sha256_hex(
        String::from_utf8_lossy(&bytes).as_bytes(),
    ))
}

/// Open (creating it) a layer's store at `path` in WAL mode with `schema` and a `meta` table.
/// When the store's `version` is not `version`, the `tables` are dropped and created again: a
/// row whose meaning changed is never read.
pub(crate) fn open_store(
    path: &Path,
    schema: &str,
    version: u32,
    tables: &[&str],
) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(10))?;
    conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )?;
    if meta(&conn, "version")?.as_deref() != Some(version.to_string().as_str()) {
        for table in tables {
            conn.execute_batch(&format!("DROP TABLE IF EXISTS {table};"))?;
        }
        conn.execute("DELETE FROM meta", [])?;
        set_meta(&conn, "version", &version.to_string())?;
    }
    conn.execute_batch(schema)?;
    Ok(conn)
}

/// A store's `meta` value.
pub(crate) fn meta(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
        row.get(0)
    })
    .optional()
}

pub(crate) fn set_meta(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// A graph as stored: its JSON deflated (about 12x smaller).
pub(crate) fn deflate(bytes: &[u8]) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec(bytes, 6)
}

/// A stored graph's JSON.
pub(crate) fn inflate(blob: &[u8]) -> Result<Vec<u8>, String> {
    miniz_oxide::inflate::decompress_to_vec(blob).map_err(|error| format!("{error:?}"))
}

/// Start `codegraph <layer> sync --quiet <root>` detached, unless a sync of that layer holds
/// `lock` already.
pub(crate) fn spawn_sync(layer: &str, lock: &Path, project_root: &Path) -> BackgroundSync {
    if crate::sync::background::background_disabled() {
        return BackgroundSync::Disabled;
    }
    if StoreLock::is_held(lock) {
        return BackgroundSync::AlreadyRunning;
    }
    let args = [
        OsStr::new(layer),
        OsStr::new("sync"),
        OsStr::new("--quiet"),
        project_root.as_os_str(),
    ];
    crate::sync::background::spawn_detached_cli(args)
}

/// An environment switch that turns a layer off: `0`, `false` or `off`.
pub(crate) fn switched_off(variable: &str) -> bool {
    std::env::var(variable).is_ok_and(|value| {
        let value = value.trim();
        value == "0" || value.eq_ignore_ascii_case("false") || value.eq_ignore_ascii_case("off")
    })
}
