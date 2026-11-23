mod foundation_facade {
    use super::*;

    /// The `index_state` a full index leaves in `project_metadata`, read
    /// through the SQL surface.
    fn index_state(root: &Path) -> Option<String> {
        let rows = codegraph::sql::query(
            root,
            "SELECT value FROM project_metadata WHERE key = 'index_state'",
            &codegraph::sql::SqlOptions::default(),
        )
        .unwrap();
        rows.rows
            .first()
            .and_then(|row| row[0].as_str().map(str::to_string))
    }

    #[tokio::test(flavor = "current_thread")]
    async fn open_errors_on_uninitialized_project() {
        let dir = TempDir::new().unwrap();
        let err = CodeGraph::open(dir.path()).unwrap_err().to_string();
        assert!(
            err.to_lowercase().contains("not initialized"),
            "error should match /not initialized/i, got: {err}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn init_sync_errors_when_already_initialized() {
        let dir = TempDir::new().unwrap();
        let cg = CodeGraph::init_sync(dir.path()).unwrap();
        cg.close();
        let err = CodeGraph::init_sync(dir.path()).unwrap_err().to_string();
        assert!(
            err.to_lowercase().contains("already initialized"),
            "error should match /already initialized/i, got: {err}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn open_returns_a_working_instance() {
        let dir = TempDir::new().unwrap();
        let cg = setup_indexed(dir.path()).await;
        cg.close();

        assert!(codegraph::is_initialized(dir.path()));
        let reopened = CodeGraph::open(dir.path()).unwrap();
        assert!(search_count(&reopened, "hello") > 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn get_stats_and_clear() {
        let dir = TempDir::new().unwrap();
        let cg = setup_indexed(dir.path()).await;

        let stats = cg.get_stats().unwrap();
        assert!(stats.node_count > 0);
        assert!(stats.edge_count > 0);
        assert_eq!(stats.file_count, 1);
        assert!(stats.db_size_bytes > 0);

        cg.clear().unwrap();
        let cleared = cg.get_stats().unwrap();
        assert_eq!(cleared.node_count, 0);
        assert_eq!(cleared.edge_count, 0);
        assert_eq!(cleared.file_count, 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_index_records_when_it_ran() {
        let dir = TempDir::new().unwrap();
        let cg = setup_indexed(dir.path()).await;
        assert!(cg.get_last_indexed_at().unwrap().is_some());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn full_index_records_completeness_and_extraction_versions() {
        let dir = TempDir::new().unwrap();
        let cg = CodeGraph::init_sync(dir.path()).unwrap();
        assert_eq!(index_state(dir.path()), None);
        assert_eq!(cg.get_index_build_info().unwrap().version, None);
        assert!(!cg.is_index_stale().unwrap());

        write(
            &dir.path().join("src/index.ts"),
            "export function hello() { return 'world'; }",
        );
        let result = cg.index_all(&IndexOptions::default()).await.unwrap();
        assert!(result.success);
        assert_eq!(index_state(dir.path()).as_deref(), Some("complete"));
        let build = cg.get_index_build_info().unwrap();
        assert_eq!(build.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
        assert_eq!(
            build.extraction_version,
            Some(codegraph::EXTRACTION_VERSION)
        );
        assert!(!cg.is_index_stale().unwrap());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn aborted_full_index_leaves_failed_state() {
        use std::sync::atomic::AtomicBool;

        let dir = TempDir::new().unwrap();
        write(
            &dir.path().join("src/index.ts"),
            "export function hello() { return 'world'; }",
        );
        let cg = CodeGraph::init_sync(dir.path()).unwrap();
        let aborted = AtomicBool::new(true);
        let result = cg
            .index_all(&IndexOptions {
                signal: Some(&aborted),
                ..Default::default()
            }).await
            .unwrap();
        assert!(!result.success);
        assert_eq!(index_state(dir.path()).as_deref(), Some("failed"));
    }
}
