//! Database layer — SQLite-backed storage for the knowledge graph.
//!
//! - `connection`: DatabaseConnection, pragmas, bootstrap, backend reporting.
//! - `queries`: QueryBuilder, the full prepared-statement surface.
//! - `migrations`: schema versioning.

pub mod connection;
pub mod migrations;
pub mod queries;

pub use connection::{
    DATABASE_FILENAME,
    DatabaseConnection,
    Db,
    SCHEMA_SQL,
    SqliteBackend,
    WalHealResult,
    get_database_path,
    resolve_wal_heal_bytes,
    wal_heal_threshold_bytes,
};
pub use migrations::{
    CURRENT_SCHEMA_VERSION,
    MIN_READABLE_SCHEMA_VERSION,
    Migration,
    MigrationRecord,
    database_schema_is_current,
    get_current_version,
    get_migration_history,
    get_pending_migrations,
    needs_migration,
    run_migrations,
};
pub use queries::{
    CompilerChanges,
    CrossFileLink,
    DominantFile,
    EdgeRow,
    EdgeUpdate,
    ExternalEdge,
    ExternalEdgeCount,
    ExternalEdgeRow,
    ExternalGraphKind,
    ExternalTarget,
    NodeEdgeCount,
    QueryBuilder,
    ResolvedRefKey,
    RoutingManifest,
    RoutingManifestEntry,
    TopRouteFile,
    UnresolvedBatch,
    UnresolvedRow,
};
