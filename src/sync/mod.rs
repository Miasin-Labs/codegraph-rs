//! Sync support: detached background runs of the CLI and git worktree
//! awareness (detect when a path borrows another checkout's index, and keep
//! writes out of it). Incremental reindexing itself is in the extraction
//! module.

pub mod background;
pub mod worktree;

pub use worktree::{
    WorktreeIndexMismatch,
    detect_worktree_index_mismatch,
    find_writable_codegraph_root,
    git_worktree_root,
    worktree_auto_sync_reason,
    worktree_mismatch_notice,
    worktree_mismatch_warning,
    worktree_write_refusal,
};
