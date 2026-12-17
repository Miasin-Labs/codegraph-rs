//! Database layer — SQLite-backed storage for the knowledge graph.
//!
//! - `connection`: DatabaseConnection, pragmas, bootstrap.
//! - `queries`: QueryBuilder, the full prepared-statement surface.
//! - `migrations`: schema versioning.

pub mod connection;
pub mod migrations;
pub mod queries;
pub(crate) mod ro;

pub use connection::{
    DATABASE_FILENAME,
    DatabaseConnection,
    Db,
    SCHEMA_SQL,
    WalHealResult,
    get_database_path,
    resolve_wal_heal_bytes,
    wal_heal_threshold_bytes,
};
pub use migrations::{CURRENT_SCHEMA_VERSION, Migration, get_current_version, run_migrations};
pub use queries::{
    CallSource,
    CompilerCall,
    CompilerCallsApplied,
    NodeEdgeCount,
    QueryBuilder,
    ResolvedRefKey,
    UnresolvedBatch,
};
