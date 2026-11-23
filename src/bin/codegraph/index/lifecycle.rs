use codegraph::SyncResult;
use codegraph::utils::validate_project_path;

use super::{
    CodeGraph,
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
    print_index_result,
    process,
    refuse_foreign_index,
    resolve_absolute,
    resolve_index_path,
    resolve_writable_project_path,
    run_index_all,
};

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
            clack_outro("");
            return Ok(());
        }

        let cg = CodeGraph::init_sync(&project_path).map_err(|e| e.to_string())?;
        clack_log_success(&format!("Initialized in {}", project_path.display()));

        let result = run_index_all(&cg, verbose)
            .await
            .map_err(|e| e.to_string())?;
        let totals = cg.get_stats().ok().map(|s| (s.node_count, s.edge_count));
        print_index_result(&result, Some(&project_path), totals);

        super::super::mir::after_write(&project_path, true, false, true);
        cg.close();
        clack_outro("Done");
        Ok::<(), String>(())
    };

    if let Err(msg) = body.await {
        clack_log_error(&format!("Failed: {msg}"));
        process::exit(1);
    }
}

/// codegraph index [path]
pub(crate) async fn cmd_index(path_arg: Option<&str>, force: bool, quiet: bool, verbose: bool) {
    // An explicit path is indexed where it is, never at an initialized
    // ancestor; a bare `index` resolves the nearest index of this checkout.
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
        // An index built by an older extractor keeps its old nodes and edges
        // for every unchanged file, so rebuild it from scratch.
        let stale = !force && cg.is_index_stale().unwrap_or(false);
        let force = force || stale;

        if quiet {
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
            super::super::mir::after_write(&project_path, true, true, false);
            cg.close();
            return Ok(());
        }

        clack_intro("Indexing project");

        if force {
            cg.clear().map_err(|e| e.to_string())?;
            if stale {
                clack_log_info("Index was built by an older extractor; re-reading every file");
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
            after_sync(&project_path, &result);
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
            })
            .await
        };

        progress.into_inner().stop();
        let result = result.map_err(|e| e.to_string())?;
        report_sync(&result);

        super::super::mir::after_write(&project_path, changed(&result), false, false);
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

fn report_sync(result: &SyncResult) {
    let total_changes = result.files_added + result.files_modified + result.files_removed;
    if total_changes == 0 {
        clack_log_info("Already up to date");
        return;
    }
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

fn changed(result: &SyncResult) -> bool {
    result.files_added + result.files_modified + result.files_removed > 0
}

/// What follows a quiet sync: the MIR layer catches up in the background.
pub(super) fn after_sync(project_path: &std::path::Path, result: &SyncResult) {
    super::super::mir::after_write(project_path, changed(result), true, false);
}
