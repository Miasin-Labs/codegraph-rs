//! Detached `codegraph history ingest --incremental` for callers that must
//! not block: the prompt hook and MCP `codegraph_recall`. Same rules as
//! [`crate::sync::background`]: only the `codegraph` CLI binary is ever
//! launched, in its own process group, and `CODEGRAPH_NO_BACKGROUND_SYNC=1`
//! disables it (those callers then simply answer from what's stored — they
//! never ingest inline).

use std::ffi::OsStr;
use std::path::Path;

use super::ingest::writer_lock;
use crate::sync::background::{BackgroundSync, background_disabled, spawn_detached_cli};

/// An ingest finished less than this long ago is fresh enough.
pub const REFRESH_AFTER_MS: i64 = 120_000;

/// Whether a store last ingested at `last_run_ms` should be refreshed.
pub fn is_stale(last_run_ms: Option<i64>, now_ms: i64) -> bool {
    last_run_ms.is_none_or(|t| now_ms - t >= REFRESH_AFTER_MS)
}

/// Start a detached incremental ingest into the store at `db_path`.
pub fn spawn_background_ingest(db_path: &Path) -> BackgroundSync {
    if background_disabled() {
        return BackgroundSync::Disabled;
    }
    if writer_lock(db_path).live_holder().is_some() {
        return BackgroundSync::AlreadyRunning;
    }
    let mut args: Vec<&OsStr> = ["history", "ingest", "--incremental", "--quiet", "--db"]
        .map(OsStr::new)
        .to_vec();
    args.push(db_path.as_os_str());
    spawn_detached_cli(args)
}

/// History is on unless `CODEGRAPH_HISTORY=0` (or `false`/`off`).
pub fn history_enabled() -> bool {
    !std::env::var("CODEGRAPH_HISTORY").is_ok_and(|v| {
        let v = v.trim();
        v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")
    })
}
