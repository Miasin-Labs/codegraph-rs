//! `init`, `index`, `sync` and `query`.

use super::{
    CodeGraph,
    DIM,
    IndexOptions,
    IndexProgress,
    RESET,
    RefCell,
    UiIndexProgress,
    Write,
    announce_seed,
    clack_intro,
    clack_log_error,
    clack_log_info,
    clack_log_success,
    clack_log_warn,
    clack_outro,
    create_shimmer_progress,
    error_msg,
    format_duration,
    format_number,
    get_glyphs,
    info,
    io,
    is_initialized,
    print_index_result,
    process,
    refuse_foreign_index,
    resolve_absolute,
    resolve_index_path,
    resolve_project_path,
    resolve_writable_project_path,
    run_index_all,
    seed_if_linked_worktree,
};

mod lifecycle;
mod query;

pub(crate) use lifecycle::{cmd_index, cmd_init, cmd_sync};
pub(crate) use query::cmd_query;
