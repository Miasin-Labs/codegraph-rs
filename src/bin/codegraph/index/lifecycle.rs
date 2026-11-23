use codegraph::utils::validate_project_path;
use codegraph::{ExternalScope, IndexResult, SyncResult};

use super::{
    BufRead,
    CodeGraph,
    DEFAULT_SYNC_HOOKS,
    DIM,
    IndexOptions,
    IndexProgress,
    OpenOptions,
    RESET,
    RefCell,
    UiIndexProgress,
    Write,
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
    offer_watch_fallback,
    print_index_result,
    process,
    refuse_foreign_index,
    remove_git_sync_hook,
    resolve_absolute,
    resolve_index_path,
    resolve_writable_project_path,
    run_index_all,
    success,
    warn,
    yellow,
};

// =============================================================================
// Commands
// =============================================================================

/// codegraph init [path]
pub(crate) async fn cmd_init(path_arg: Option<&str>, force: bool, verbose: bool) {
    let project_path = resolve_absolute(path_arg);

    clack_intro("Initializing CodeGraph");

    let body = async {
        if !force && let Some(reason) = validate_project_path(&project_path) {
            return Err(format!("{reason}. Pass --force to override."));
        }
        if is_initialized(&project_path) {
            clack_log_warn(&format!(
                "Already initialized in {}",
                project_path.display()
            ));
            clack_log_info("Use \"codegraph index\" to re-index or \"codegraph sync\" to update");
            // try { offerWatchFallback } catch { /* non-fatal */ }
            offer_watch_fallback(&project_path, false);
            clack_outro("");
            super::super::projects::register_after_write(&project_path, false);
            return Ok(());
        }

        let cg = CodeGraph::init_sync(&project_path).map_err(|e| e.to_string())?;
        clack_log_success(&format!("Initialized in {}", project_path.display()));

        let result = run_index_all(&cg, verbose)
            .await
            .map_err(|e| e.to_string())?;
        let totals = cg.get_stats().ok().map(|s| (s.node_count, s.edge_count));
        print_index_result(&result, Some(&project_path), totals);

        // try { offerWatchFallback } catch { /* non-fatal */ }
        offer_watch_fallback(&project_path, false);

        super::super::projects::register_after_write(&project_path, false);
        let _ = codegraph::deps::trigger::after_project_indexed(&project_path);
        super::super::mir::after_write(&project_path, true, false, true);
        super::external::resolve_external_after_write(
            &cg,
            ExternalScope::AllUnresolved,
            false,
            verbose,
        )
        .await;
        cg.close();
        clack_outro("Done");
        Ok::<(), String>(())
    };

    if let Err(msg) = body.await {
        clack_log_error(&format!("Failed: {msg}"));
        process::exit(1);
    }
}

/// codegraph uninit [path]
pub(crate) fn cmd_uninit(path_arg: Option<&str>, force: bool) {
    // Deleting another checkout's index from a worktree nested in it would be
    // the worst version of the borrowed-index mistake.
    let project_path =
        resolve_writable_project_path(path_arg).unwrap_or_else(|m| refuse_foreign_index(&m, false));

    let body = || -> Result<(), String> {
        if !is_initialized(&project_path) {
            warn(&format!(
                "CodeGraph is not initialized in {}",
                project_path.display()
            ));
            return Ok(());
        }

        if !force {
            // Confirm with user
            print!(
                "{}",
                yellow(&format!(
                    "{} This will permanently delete all CodeGraph data. Continue? (y/N) ",
                    get_glyphs().warn
                ))
            );
            let _ = io::stdout().flush();
            let mut answer = String::new();
            let _ = io::stdin().lock().read_line(&mut answer);
            if answer.trim().to_lowercase() != "y" {
                info("Cancelled");
                return Ok(());
            }
        }

        let cg = CodeGraph::open_sync(&project_path).map_err(|e| e.to_string())?;
        cg.uninitialize().map_err(|e| e.to_string())?;

        // Clean up any git sync hooks we installed (no-op if none / not a repo).
        let removed = remove_git_sync_hook(&project_path, &DEFAULT_SYNC_HOOKS);
        if !removed.installed.is_empty() {
            let names: Vec<&str> = removed.installed.iter().map(|h| h.as_str()).collect();
            info(&format!(
                "Removed git {} sync hook{}",
                names.join(", "),
                if names.len() > 1 { "s" } else { "" }
            ));
        }

        success(&format!(
            "Removed CodeGraph from {}",
            project_path.display()
        ));
        Ok(())
    };

    if let Err(msg) = body() {
        error_msg(&format!("Failed to uninitialize: {msg}"));
        process::exit(1);
    }
}

/// codegraph index [path]
pub(crate) async fn cmd_index(
    path_arg: Option<&str>,
    force: bool,
    quiet: bool,
    verbose: bool,
    compiler: bool,
) {
    // `index` builds an index at the location the caller named — when a path is
    // given explicitly it must NOT walk up to an initialized ancestor the way
    // query commands do. That fallback silently rebuilt some ancestor's index
    // (potentially a huge, unrelated one many directories up) and reported
    // success, never saying it had ignored the requested path. Resolve an
    // explicit path literally and, when it is not initialized, refuse and point
    // at `init` for that exact path. A bare `index` (no path) keeps the
    // subdirectory convenience of resolving the nearest initialized project
    // (upstream #1524) — within this git checkout only: from a worktree nested
    // in the main checkout it refuses rather than rebuild the main's index.
    let project_path =
        resolve_index_path(path_arg).unwrap_or_else(|m| refuse_foreign_index(&m, false));

    let body = async {
        if !force && let Some(reason) = validate_project_path(&project_path) {
            return Err(format!("{reason}. Pass --force to override."));
        }
        if !is_initialized(&project_path) {
            error_msg(&format!(
                "CodeGraph not initialized in {}",
                project_path.display()
            ));
            info(&format!(
                "Run \"codegraph init {}\" first",
                project_path.display()
            ));
            process::exit(1);
        }

        let cg =
            CodeGraph::open(&project_path, &OpenOptions::default()).map_err(|e| e.to_string())?;
        // An index built by an older extractor keeps its old nodes/edges for
        // every unchanged file (the content hash matches), so extractor fixes
        // never reach them. Rebuild from scratch, as `--force` would.
        let stale = !force && cg.is_index_stale().unwrap_or(false);
        let force = force || stale;

        if quiet {
            // Quiet mode: no UI, just run
            if force {
                cg.clear().map_err(|e| e.to_string())?;
            }
            let result = cg
                .index_all(&IndexOptions {
                    dependency_scan: true,
                    ..IndexOptions::default()
                })
                .await
                .map_err(|e| e.to_string())?;
            if !result.success {
                process::exit(1);
            }
            super::super::projects::register_after_write(&project_path, true);
            let _ = codegraph::deps::trigger::after_project_indexed(&project_path);
            super::external::resolve_external_after_write(&cg, index_scope(&result), true, false)
                .await;
            super::super::compiler::after_write(
                &cg,
                &project_path,
                index_write(compiler, &result),
                true,
                false,
            )
            .await;
            super::super::mir::after_write(&project_path, true, true, false);
            cg.close();
            return Ok(());
        }

        clack_intro("Indexing project");

        if force {
            cg.clear().map_err(|e| e.to_string())?;
            if stale {
                clack_log_info("Index was built by an older extractor — re-extracting every file");
            } else {
                clack_log_info("Cleared existing index");
            }
        }

        let result = run_index_all(&cg, verbose)
            .await
            .map_err(|e| e.to_string())?;

        let totals = cg.get_stats().ok().map(|s| (s.node_count, s.edge_count));
        print_index_result(&result, Some(&project_path), totals);

        if !result.success {
            process::exit(1);
        }

        super::super::projects::register_after_write(&project_path, false);
        let _ = codegraph::deps::trigger::after_project_indexed(&project_path);
        super::external::resolve_external_after_write(&cg, index_scope(&result), false, verbose)
            .await;
        super::super::compiler::after_write(
            &cg,
            &project_path,
            index_write(compiler, &result),
            false,
            verbose,
        )
        .await;
        super::super::mir::after_write(&project_path, true, false, verbose);
        cg.close();
        clack_outro("Done");
        Ok::<(), String>(())
    };

    if let Err(msg) = body.await {
        error_msg(&format!("Failed to index: {msg}"));
        process::exit(1);
    }
}

/// codegraph sync [path]
pub(crate) async fn cmd_sync(path_arg: Option<&str>, quiet: bool) {
    // Git sync hooks live in the repository's common dir, so a commit in a
    // nested worktree runs `codegraph sync` there too: it must not walk up
    // into (and rewrite) the main checkout's index.
    let project_path =
        resolve_writable_project_path(path_arg).unwrap_or_else(|m| refuse_foreign_index(&m, quiet));

    let body = async {
        if !is_initialized(&project_path) {
            if !quiet {
                error_msg(&format!(
                    "CodeGraph not initialized in {}",
                    project_path.display()
                ));
            }
            process::exit(1);
        }

        let cg =
            CodeGraph::open(&project_path, &OpenOptions::default()).map_err(|e| e.to_string())?;

        if quiet {
            let result = cg
                .sync(&IndexOptions {
                    dependency_scan: true,
                    ..IndexOptions::default()
                })
                .await
                .map_err(|e| e.to_string())?;
            super::super::projects::register_after_write(&project_path, true);
            let _ = codegraph::deps::trigger::after_project_indexed(&project_path);
            super::external::resolve_external_after_write(&cg, sync_scope(&result), true, false)
                .await;
            super::super::compiler::after_write(
                &cg,
                &project_path,
                sync_write(&result),
                true,
                false,
            )
            .await;
            super::super::mir::after_write(&project_path, sync_changed(&result), true, false);
            cg.close();
            return Ok(());
        }

        clack_intro("Syncing CodeGraph");

        println!("{DIM}{}{RESET}", get_glyphs().rail);
        let _ = io::stdout().flush();
        let progress = RefCell::new(create_shimmer_progress());

        let result = {
            let cb = |p: &IndexProgress| {
                progress.borrow_mut().on_progress(&UiIndexProgress {
                    phase: p.phase.as_str().to_string(),
                    current: p.current as u64,
                    total: p.total as u64,
                });
            };
            let cb_ref: &dyn Fn(&IndexProgress) = &cb;
            cg.sync(&IndexOptions {
                on_progress: Some(cb_ref),
                signal: None,
                verbose: false,
                dependency_scan: true,
                external: None,
            })
            .await
        };

        progress.into_inner().stop();
        let result = result.map_err(|e| e.to_string())?;

        let total_changes = result.files_added + result.files_modified + result.files_removed;

        if total_changes == 0 {
            clack_log_info("Already up to date");
        } else {
            clack_log_success(&format!(
                "Synced {} changed files",
                format_number(total_changes as u64)
            ));
            let mut details: Vec<String> = Vec::new();
            if result.files_added > 0 {
                details.push(format!("Added: {}", result.files_added));
            }
            if result.files_modified > 0 {
                details.push(format!("Modified: {}", result.files_modified));
            }
            if result.files_removed > 0 {
                details.push(format!("Removed: {}", result.files_removed));
            }
            clack_log_info(&format!(
                "{} {} {} nodes in {}",
                details.join(", "),
                get_glyphs().dash,
                format_number(result.nodes_updated as u64),
                format_duration(result.duration_ms)
            ));
        }

        super::super::projects::register_after_write(&project_path, false);
        let _ = codegraph::deps::trigger::after_project_indexed(&project_path);
        super::external::resolve_external_after_write(&cg, sync_scope(&result), false, false).await;
        super::super::compiler::after_write(&cg, &project_path, sync_write(&result), false, false)
            .await;
        super::super::mir::after_write(&project_path, sync_changed(&result), false, false);
        cg.close();
        clack_outro("Done");
        Ok::<(), String>(())
    };

    if let Err(msg) = body.await {
        if !quiet {
            error_msg(&format!("Failed to sync: {msg}"));
        }
        process::exit(1);
    }
}

/// The compiler layer's part after `index` (`--compiler` runs it).
fn index_write(compiler: bool, result: &IndexResult) -> super::super::compiler::AfterWrite {
    use super::super::compiler::AfterWrite;
    if compiler {
        AfterWrite::Explicit
    } else {
        AfterWrite::Index {
            reindexed: result.files_indexed > 0,
        }
    }
}

/// The compiler layer's part after `sync`.
fn sync_write(result: &SyncResult) -> super::super::compiler::AfterWrite {
    super::super::compiler::AfterWrite::Sync {
        changed: sync_changed(result),
    }
}

fn sync_changed(result: &SyncResult) -> bool {
    result.files_added + result.files_modified + result.files_removed > 0
}

/// What an external pass after `index` examines: everything when files
/// were (re)indexed, else only what changed reachable graphs call for.
fn index_scope(result: &IndexResult) -> ExternalScope {
    if result.files_indexed > 0 {
        ExternalScope::AllUnresolved
    } else {
        ExternalScope::GraphChangesOnly
    }
}

/// What an external pass after `sync` examines: the changed files'
/// references (all of them when the sync had no list of changed files).
fn sync_scope(result: &SyncResult) -> ExternalScope {
    let changed = result.files_added + result.files_modified + result.files_removed;
    match &result.changed_file_paths {
        Some(paths) => ExternalScope::Files(paths.clone()),
        None if changed > 0 => ExternalScope::AllUnresolved,
        None => ExternalScope::GraphChangesOnly,
    }
}
