//! Sync support: detached background runs of the CLI and git worktree
//! awareness (detect when a path borrows another checkout's index, and keep
//! writes out of it). Incremental reindexing itself is in the extraction
//! module.

pub mod background;
pub mod seed;
pub mod worktree;

pub use worktree::{
    WorktreeIndexMismatch,
    detect_worktree_index_mismatch,
    find_writable_codegraph_root,
    worktree_mismatch_notice,
    worktree_write_refusal,
};
