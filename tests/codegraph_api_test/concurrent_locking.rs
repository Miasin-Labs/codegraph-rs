mod concurrent_locking {
    use codegraph::DatabaseConnection;

    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn uses_a_bounded_busy_timeout_not_the_old_2_minute_hang() {
        let dir = TempDir::new().unwrap();
        let conn = DatabaseConnection::initialize(dir.path().join("codegraph.db")).unwrap();
        let db = conn.get_db().unwrap();
        let ms: i64 = db
            .conn()
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert!(ms > 0);
        assert!(ms <= 30_000); // far below the old 120000
    }

    #[tokio::test(flavor = "current_thread")]
    async fn runs_in_wal_mode_and_get_journal_mode_surfaces_it() {
        let dir = TempDir::new().unwrap();
        let conn = DatabaseConnection::initialize(dir.path().join("codegraph.db")).unwrap();
        assert_eq!(conn.get_journal_mode().unwrap(), "wal");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_read_on_a_2nd_connection_succeeds_while_a_writer_holds_the_lock() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("codegraph.db");
        let writer = DatabaseConnection::initialize(&db_path).unwrap();
        // The property only holds under WAL; skip if the filesystem couldn't
        // enable it (TS skips the same way).
        if writer.get_journal_mode().unwrap() != "wal" {
            return;
        }
        let reader = DatabaseConnection::open(&db_path).unwrap();
        let writer_db = writer.get_db().unwrap();
        writer_db.conn().execute_batch("BEGIN EXCLUSIVE").unwrap(); // hard write lock, held open

        let t0 = Instant::now();
        let count: i64 = reader
            .get_db()
            .unwrap()
            .conn()
            .query_row("SELECT COUNT(*) AS c FROM nodes", [], |r| r.get(0))
            .unwrap();
        let waited = t0.elapsed();

        writer_db.conn().execute_batch("COMMIT").unwrap();

        assert_eq!(count, 0);
        assert!(waited < Duration::from_millis(1000)); // proceeds immediately, no busy wait
    }

    /// Facade-level FileLock contention: a lock file held by a LIVE process
    /// (our own PID stands in for "another process") makes indexAll return the
    /// exact TS lock-failure result and sync return the zero-shape (#449) —
    /// without erroring, and recoverable once the lock clears.
    #[tokio::test(flavor = "current_thread")]
    async fn index_all_and_sync_surface_lock_contention_without_erroring() {
        let dir = TempDir::new().unwrap();
        let cg = setup_indexed(dir.path()).await;

        let lock_path = dir.path().join(".codegraph").join("codegraph.lock");
        fs::write(&lock_path, format!("{}", std::process::id())).unwrap();

        // indexAll → the TS lock-failure shape
        let result = cg.index_all(&IndexOptions::default()).await.unwrap();
        assert!(!result.success);
        assert_eq!(result.files_indexed, 0);
        assert_eq!(result.duration_ms, 0);
        assert_eq!(
            result.errors[0].message,
            "Could not acquire file lock - another process may be indexing"
        );
        assert_eq!(result.errors[0].severity, Severity::Error);

        // sync → the exact zero-shape the watcher detects (#449)
        let sync_result = cg.sync(&IndexOptions::default()).await.unwrap();
        assert_eq!(sync_result.files_checked, 0);
        assert_eq!(sync_result.duration_ms, 0);

        // The foreign lock must not be deleted by our failed attempts.
        assert!(lock_path.exists());

        // Once the other "process" releases, operations succeed again.
        fs::remove_file(&lock_path).unwrap();
        let result = cg.index_all(&IndexOptions::default()).await.unwrap();
        assert!(result.success);
        let sync_result = cg.sync(&IndexOptions::default()).await.unwrap();
        assert!(sync_result.files_checked > 0);
    }

    /// A stale lock from a dead process is taken over (FileLock semantics
    /// surfaced through the facade).
    #[tokio::test(flavor = "current_thread")]
    async fn index_all_takes_over_a_stale_lock_from_a_dead_process() {
        let dir = TempDir::new().unwrap();
        let cg = setup_indexed(dir.path()).await;

        let lock_path = dir.path().join(".codegraph").join("codegraph.lock");
        fs::write(&lock_path, "99999999").unwrap(); // dead PID

        let result = cg.index_all(&IndexOptions::default()).await.unwrap();
        assert!(result.success);
        // Our run released the lock afterwards.
        assert!(!lock_path.exists());
    }

    /// Set the extraction stamp so the index reads as built by an older
    /// extractor (or as current again).
    fn stamp(root: &Path, version: &str) {
        let db = rusqlite::Connection::open(root.join(".codegraph").join("codegraph.db")).unwrap();
        db.execute(
            "UPDATE project_metadata SET value = ?1 WHERE key = 'indexed_with_extraction_version'",
            [version],
        )
        .unwrap();
    }

    fn node_count(cg: &CodeGraph) -> usize {
        cg.get_nodes_by_name("hello").unwrap().len()
    }

    /// The rebuild decides staleness under the file lock: a current index is
    /// left alone, a stale one is rebuilt, and a lock another process keeps
    /// past `lock_wait` leaves the index untouched (nothing is cleared).
    #[tokio::test(flavor = "current_thread")]
    async fn rebuild_if_stale_clears_only_a_stale_index_it_holds_the_lock_for() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let cg = setup_indexed(root).await;
        assert_eq!(node_count(&cg), 1);

        let outcome = cg.rebuild_if_stale(&IndexOptions::default()).await.unwrap();
        assert!(matches!(outcome, codegraph::Rebuild::Current), "{outcome:?}");
        assert_eq!(node_count(&cg), 1);

        stamp(root, "1");
        let lock_path = root.join(".codegraph").join("codegraph.lock");
        fs::write(&lock_path, format!("{}", std::process::id())).unwrap();
        let held = IndexOptions {
            lock_wait: Duration::from_millis(200),
            ..IndexOptions::default()
        };
        let outcome = cg.rebuild_if_stale(&held).await.unwrap();
        assert!(matches!(outcome, codegraph::Rebuild::Locked), "{outcome:?}");
        assert_eq!(node_count(&cg), 1, "a locked rebuild clears nothing");
        assert!(lock_path.exists(), "the foreign lock stays");
        fs::remove_file(&lock_path).unwrap();

        let outcome = cg.rebuild_if_stale(&IndexOptions::default()).await.unwrap();
        assert!(
            matches!(&outcome, codegraph::Rebuild::Rebuilt(result) if result.success),
            "{outcome:?}"
        );
        assert_eq!(node_count(&cg), 1);
        assert!(!cg.is_index_stale().unwrap());
    }

    /// Two processes find the index stale; the second waits for the first's
    /// rebuild and, the index being current by then, clears nothing.
    #[tokio::test(flavor = "current_thread")]
    async fn a_rebuild_that_waited_for_another_finds_the_index_current() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        let cg = setup_indexed(&root).await;
        stamp(&root, "1");
        let lock_path = root.join(".codegraph").join("codegraph.lock");
        fs::write(&lock_path, format!("{}", std::process::id())).unwrap();
        // The first rebuild finishes: the stamp is current, the lock released.
        let first = {
            let root = root.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                stamp(&root, &u32::MAX.to_string());
                fs::remove_file(root.join(".codegraph").join("codegraph.lock")).unwrap();
            })
        };
        let waiting = IndexOptions {
            lock_wait: Duration::from_secs(10),
            ..IndexOptions::default()
        };
        let outcome = cg.rebuild_if_stale(&waiting).await.unwrap();
        first.join().unwrap();
        assert!(matches!(outcome, codegraph::Rebuild::Current), "{outcome:?}");
        assert_eq!(node_count(&cg), 1);
    }

    /// `clear` takes the file lock: it never deletes rows beside another
    /// process's write.
    #[tokio::test(flavor = "current_thread")]
    async fn clear_refuses_while_another_process_writes() {
        let dir = TempDir::new().unwrap();
        let cg = setup_indexed(dir.path()).await;
        let lock_path = dir.path().join(".codegraph").join("codegraph.lock");
        fs::write(&lock_path, format!("{}", std::process::id())).unwrap();
        assert!(cg.clear().is_err());
        assert_eq!(node_count(&cg), 1);
        fs::remove_file(&lock_path).unwrap();
        cg.clear().unwrap();
        assert_eq!(node_count(&cg), 0);
    }
}
