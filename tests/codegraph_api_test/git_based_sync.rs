mod git_based_sync {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn detects_modified_files_via_git() {
        let dir = TempDir::new().unwrap();
        let cg = setup_git_indexed(dir.path()).await;

        write(
            &dir.path().join("src/index.ts"),
            "export function hello() { return 'modified'; }",
        );

        let result = cg.sync(&IndexOptions::default()).await.unwrap();
        assert_eq!(result.files_modified, 1);
        assert!(
            result
                .changed_file_paths
                .as_deref()
                .unwrap_or(&[])
                .iter().any(|i: &String| i == "src/index.ts")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn detects_new_untracked_files_via_git() {
        let dir = TempDir::new().unwrap();
        let cg = setup_git_indexed(dir.path()).await;

        write(
            &dir.path().join("src/new.ts"),
            "export function newFunc() { return 42; }",
        );

        let result = cg.sync(&IndexOptions::default()).await.unwrap();
        assert_eq!(result.files_added, 1);
        assert!(
            result
                .changed_file_paths
                .as_deref()
                .unwrap_or(&[])
                .iter().any(|i: &String| i == "src/new.ts")
        );

        // Verify the function was indexed
        assert!(search_count(&cg, "newFunc") > 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stops_reporting_untracked_files_once_indexed_issue_206() {
        let dir = TempDir::new().unwrap();
        let cg = setup_git_indexed(dir.path()).await;

        // Untracked files stay `??` in git status even after codegraph indexes
        // them. Change detection must compare them against the DB by hash, not
        // report every untracked file as "added" on every sync/status.
        write(
            &dir.path().join("src/new.ts"),
            "export function newFunc() { return 42; }",
        );

        // First sync indexes the untracked file.
        let first = cg.sync(&IndexOptions::default()).await.unwrap();
        assert_eq!(first.files_added, 1);

        // The file is still untracked in git, but now lives in the DB.
        assert!(search_count(&cg, "newFunc") > 0);

        // status must not keep flagging it as a pending addition...
        let changes = cg.get_changed_files().unwrap();
        assert!(!changes.added.iter().any(|i: &String| i == "src/new.ts"));
        assert!(!changes.modified.iter().any(|i: &String| i == "src/new.ts"));

        // ...and a second sync must be a no-op for it.
        let second = cg.sync(&IndexOptions::default()).await.unwrap();
        assert_eq!(second.files_added, 0);
        assert_eq!(second.files_modified, 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reindexes_an_untracked_file_when_its_contents_change() {
        let dir = TempDir::new().unwrap();
        let cg = setup_git_indexed(dir.path()).await;

        let file_path = dir.path().join("src/new.ts");
        write(&file_path, "export function newFunc() { return 42; }");
        cg.sync(&IndexOptions::default()).await.unwrap();

        // Modify the still-untracked file.
        write(&file_path, "export function renamedFunc() { return 7; }");

        let changes = cg.get_changed_files().unwrap();
        assert!(changes.modified.iter().any(|i: &String| i == "src/new.ts"));

        let result = cg.sync(&IndexOptions::default()).await.unwrap();
        assert_eq!(result.files_modified, 1);
        assert!(search_count(&cg, "renamedFunc") > 0);
        assert_eq!(search_count(&cg, "newFunc"), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn detects_deleted_files_via_git() {
        let dir = TempDir::new().unwrap();
        let cg = setup_git_indexed(dir.path()).await;

        fs::remove_file(dir.path().join("src/index.ts")).unwrap();

        let result = cg.sync(&IndexOptions::default()).await.unwrap();
        assert_eq!(result.files_removed, 1);

        // Verify function is gone
        assert_eq!(search_count(&cg, "hello"), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn indexes_a_tracked_file_that_grows_large_instead_of_dropping_it() {
        let dir = TempDir::new().unwrap();
        let cg = setup_git_indexed(dir.path()).await;

        assert!(search_count(&cg, "hello") > 0);

        // There is no size cap: a file that grows past 1 MiB is re-indexed
        // (not purged), so its new symbol appears and the old one is gone.
        let mut oversized = String::from("export function replacement() { return 1; }\n");
        oversized.push_str(&"x".repeat(2 * 1024 * 1024));
        write(&dir.path().join("src/index.ts"), &oversized);

        let result = cg.sync(&IndexOptions::default()).await.unwrap();
        assert_eq!(result.files_modified, 1);
        assert_eq!(search_count(&cg, "hello"), 0);
        assert!(search_count(&cg, "replacement") > 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn resolves_existing_unresolved_refs_when_a_later_sync_adds_the_target_symbol() {
        let dir = TempDir::new().unwrap();
        let cg = setup_git_indexed(dir.path()).await;

        write(
            &dir.path().join("src/index.ts"),
            "export function caller() { return missingTarget(); }",
        );
        cg.sync(&IndexOptions::default()).await.unwrap();

        write(
            &dir.path().join("src/target.ts"),
            "export function missingTarget() { return 42; }",
        );

        let result = cg.sync(&IndexOptions::default()).await.unwrap();
        assert_eq!(result.files_added, 1);

        let target = cg
            .search_nodes("missingTarget", None)
            .unwrap()
            .into_iter()
            .map(|r| r.node)
            .find(|n| n.kind == NodeKind::Function)
            .expect("target function should be indexed");
        let callers = cg.get_callers(&target.id, None).unwrap();
        assert!(callers.iter().any(|r| r.node.name == "caller"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn skips_files_with_unsupported_extensions() {
        let dir = TempDir::new().unwrap();
        let cg = setup_git_indexed(dir.path()).await;

        // A .txt file has no supported grammar, so sync must not index it.
        write(&dir.path().join("src/notes.txt"), "just some notes");

        let result = cg.sync(&IndexOptions::default()).await.unwrap();
        assert_eq!(result.files_added, 0);
        assert_eq!(result.files_modified, 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reports_no_changes_on_clean_working_tree() {
        let dir = TempDir::new().unwrap();
        let cg = setup_git_indexed(dir.path()).await;

        let result = cg.sync(&IndexOptions::default()).await.unwrap();
        assert_eq!(result.files_added, 0);
        assert_eq!(result.files_modified, 0);
        assert_eq!(result.files_removed, 0);
        // TS: `expect(result.changedFilePaths).toBeUndefined()`
        assert!(result.changed_file_paths.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reports_files_changed_on_disk_even_when_git_status_is_clean() {
        let dir = TempDir::new().unwrap();
        let cg = setup_git_indexed(dir.path()).await;

        write(
            &dir.path().join("src/index.ts"),
            "export function hello() { return 'from second commit'; }",
        );
        git(dir.path(), &["add", "-A"]);
        git(dir.path(), &["commit", "-q", "-m", "second"]);
        cg.sync(&IndexOptions::default()).await.unwrap();

        // Move the working tree to a different committed version. `git status`
        // is clean afterward, but CodeGraph's DB still reflects the first commit.
        git(dir.path(), &["checkout", "-q", "HEAD~1"]);
        let status = git_stdout(dir.path(), &["status", "--porcelain"]);
        assert!(!status.contains("src/index.ts"));

        let changes = cg.get_changed_files().unwrap();
        assert!(changes.modified.iter().any(|i: &String| i == "src/index.ts"));
    }

    // =========================================================================
    // Project in a subdirectory of its git repo (refPR #1636)
    //
    // In the TS upstream, `getGitChangedFiles` ran `git status --porcelain` with
    // cwd = project root but got REPOSITORY-relative paths back covering the
    // WHOLE repo, so a project below the repo root read every edit as unreadable
    // (wrong path) and reported "up to date" no matter what changed. The Rust
    // port never took that path: change detection is filesystem-vs-index and its
    // scan uses `git ls-files`, which is both cwd-relative and cwd-scoped — so a
    // subdirectory project is scoped correctly for free. These tests pin that
    // invariant so it stays deliberate.
    // =========================================================================

    async fn setup_git_repo_with_subdir_project(repo: &Path) -> CodeGraph {
        git(repo, &["init", "-q"]);
        git(repo, &["config", "user.email", "test@test.com"]);
        git(repo, &["config", "user.name", "Test"]);
        git(repo, &["config", "commit.gpgsign", "false"]);
        // The indexed project lives in app/; server/ is a sibling package.
        write(
            &repo.join("app/src/index.ts"),
            "export function appFn() { return 'app'; }",
        );
        write(
            &repo.join("server/s.ts"),
            "export function serverFn() { return 'server'; }",
        );
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-q", "-m", "initial"]);

        let app = repo.join("app");
        let cg = CodeGraph::init_sync(&app).unwrap();
        cg.index_all(&IndexOptions::default()).await.unwrap();
        cg
    }

    #[tokio::test(flavor = "current_thread")]
    async fn detects_changes_when_project_lives_in_a_subdirectory_of_its_repo() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path();
        let cg = setup_git_repo_with_subdir_project(repo).await;

        // Edit a file inside the subdirectory project.
        write(
            &repo.join("app/src/index.ts"),
            "export function appFn() { return 'app v2'; }",
        );

        let changes = cg.get_changed_files().unwrap();
        assert!(
            changes.modified.iter().any(|i: &String| i == "src/index.ts"),
            "subdir project edit must be reported project-relative: {changes:?}"
        );

        let result = cg.sync(&IndexOptions::default()).await.unwrap();
        assert_eq!(result.files_modified, 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn ignores_sibling_package_edits_for_a_subdirectory_project() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path();
        let cg = setup_git_repo_with_subdir_project(repo).await;

        // Edit a SIBLING package outside the indexed project. It must not be
        // counted as this project's change.
        write(
            &repo.join("server/s.ts"),
            "export function serverFn() { return 'server v2'; }",
        );

        let changes = cg.get_changed_files().unwrap();
        assert!(
            changes.added.is_empty() && changes.modified.is_empty() && changes.removed.is_empty(),
            "a sibling package edit must not count as the subdir project's change: {changes:?}"
        );
    }
}

// =============================================================================
// concurrent-locking.test.ts — issue #238 (DB pragmas + WAL concurrency)
// =============================================================================
