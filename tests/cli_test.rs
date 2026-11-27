//! CLI integration tests: `init`, `index`, `sync` and `query` run end to end
//! against the built binary, on real files and real SQLite.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use codegraph::{CodeGraph, IndexOptions};

const PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_codegraph")
}

/// Per-user state (MIR drivers) for the spawned CLI, kept out of the
/// developer's home.
const TEST_HOME: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/codegraph-home");

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Run the built binary with `cwd`, stdin closed (no interactive prompts),
/// `CODEGRAPH_NO_DAEMON=1` pinned like the TS suite.
fn run_cli(cwd: &Path, args: &[&str]) -> Output {
    Command::new(bin())
        .args(args)
        .current_dir(cwd)
        .env("CODEGRAPH_HOME", TEST_HOME)
        .stdin(Stdio::null())
        .output()
        .expect("spawn codegraph binary")
}

fn run_cli_with_home(cwd: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(bin())
        .args(args)
        .current_dir(cwd)
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("HOME", home)
        .stdin(Stdio::null())
        .output()
        .expect("spawn codegraph binary")
}

fn stdout_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// Canonicalized tempdir (macOS /var → /private/var symlink parity).
fn temp_project() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new()
        .prefix("codegraph-cli-test-")
        .tempdir()
        .expect("create tempdir");
    let root = dir.path().canonicalize().expect("canonicalize tempdir");
    (dir, root)
}

fn temp_project_without_parent_index() -> (tempfile::TempDir, PathBuf) {
    let mut candidates = vec![PathBuf::from("/var/tmp"), PathBuf::from("/dev/shm")];
    candidates.push(std::env::temp_dir());

    for base in candidates {
        if !base.is_dir() || has_codegraph_ancestor(&base) {
            continue;
        }
        let dir = tempfile::Builder::new()
            .prefix("codegraph-cli-test-")
            .tempdir_in(&base)
            .expect("create isolated tempdir");
        let root = dir.path().canonicalize().expect("canonicalize tempdir");
        return (dir, root);
    }

    temp_project()
}

fn has_codegraph_ancestor(path: &Path) -> bool {
    path.ancestors()
        .any(|ancestor| ancestor.join(".codegraph").join("codegraph.db").exists())
}

// =============================================================================
// ISO-8601 round-trip helpers (`new Date(ms).toISOString()` inverse)
// =============================================================================

#[tokio::test(flavor = "current_thread")]
async fn get_last_indexed_at_is_null_before_indexing_and_a_recent_ms_timestamp_after() {
    let (_dir, root) = temp_project();

    let cg = CodeGraph::init_sync(&root).expect("init_sync");
    assert_eq!(cg.get_last_indexed_at().unwrap(), None);

    fs::write(root.join("a.ts"), "export const x = 1;\n").unwrap();
    let before = now_ms();
    let result = cg
        .index_all(&IndexOptions::default())
        .await
        .expect("index_all");
    assert!(result.success, "indexAll should succeed");
    let after = now_ms();

    let last = cg.get_last_indexed_at().unwrap();
    let last = last.expect("lastIndexedAt set after indexing");
    assert!(last >= before - 1000, "lastIndexedAt too early: {last}");
    assert!(last <= after + 1000, "lastIndexedAt too late: {last}");
    cg.close();
}

fn write_smoke_fixture(root: &Path) {
    fs::create_dir_all(root.join("src/__tests__")).unwrap();
    fs::write(
        root.join("src/util.ts"),
        "export function add(a: number, b: number): number {\n  return a + b;\n}\n\nexport function double(n: number): number {\n  return add(n, n);\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("src/__tests__/util.test.ts"),
        "import { add } from '../util';\nexport const result = add(1, 2);\n",
    )
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn end_to_end_smoke_init_query() {
    let (_dir, root) = temp_project_without_parent_index();
    write_smoke_fixture(&root);

    // --- init (builds the initial index by default) ---
    let out = run_cli(&root, &["init"]);
    assert!(
        out.status.success(),
        "init failed: stdout={} stderr={}",
        stdout_str(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = stdout_str(&out);
    assert!(stdout.contains("Initialized in"), "init stdout: {stdout}");
    assert!(stdout.contains("Indexed"), "init stdout: {stdout}");
    assert!(root.join(".codegraph").join("codegraph.db").exists());

    // --- query --json: SQL over the index ---
    let out = run_cli(
        &root,
        &[
            "query",
            "SELECT name, kind FROM nodes WHERE name = 'add'",
            "--json",
        ],
    );
    assert!(out.status.success(), "query --json failed");
    let results: serde_json::Value =
        serde_json::from_str(stdout_str(&out).trim()).expect("query --json is valid JSON");
    assert_eq!(results["columns"], serde_json::json!(["name", "kind"]));
    assert_eq!(
        results["rows"],
        serde_json::json!([["add", "function"]]),
        "query results: {results:?}"
    );

    // --- query (human output: a header, then tab-separated rows) ---
    let out = run_cli(
        &root,
        &[
            "query",
            "SELECT caller FROM calls WHERE callee = 'add' AND caller_file = 'src/util.ts'",
        ],
    );
    assert!(out.status.success());
    assert_eq!(stdout_str(&out).trim(), "caller\ndouble");

    // --- query syncs first: a new function is there without `sync` ---
    fs::write(
        root.join("src/more.ts"),
        "export function triple(x: number) { return x * 3; }\n",
    )
    .unwrap();
    let out = run_cli(
        &root,
        &["query", "SELECT file_path FROM nodes WHERE name = 'triple'"],
    );
    assert!(out.status.success(), "{}", combined_output(&out));
    assert_eq!(stdout_str(&out).trim(), "file_path\nsrc/more.ts");

    // --- a write is refused, with SQLite's reason ---
    let out = run_cli(&root, &["query", "DELETE FROM nodes"]);
    assert!(!out.status.success());
    assert!(combined_output(&out).contains("read-only"));
}

#[test]
fn init_refuses_the_effective_home_directory_without_force() {
    // Given: an existing directory presented to the CLI as HOME.
    let (_dir, root) = temp_project_without_parent_index();
    fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();

    // When: initialization targets that directory without an override.
    let out = run_cli_with_home(&root, &root, &["init"]);

    // Then: the command refuses before creating an index.
    assert!(!out.status.success());
    assert!(!root.join(".codegraph").join("codegraph.db").exists());
    let output = format!(
        "{}{}",
        stdout_str(&out),
        String::from_utf8_lossy(&out.stderr)
    )
    .to_lowercase();
    assert!(output.contains("home directory"), "{output}");
    assert!(output.contains("--force"), "{output}");
}

#[test]
fn init_force_explicitly_allows_the_effective_home_directory() {
    // Given: an existing directory presented to the CLI as HOME.
    let (_dir, root) = temp_project_without_parent_index();
    fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();

    // When: the caller explicitly accepts the broad indexing scope.
    let out = run_cli_with_home(&root, &root, &["init", "--force"]);

    // Then: initialization succeeds and creates the index.
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        stdout_str(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(root.join(".codegraph").join("codegraph.db").exists());
}

// =============================================================================
// unlock
// =============================================================================

#[tokio::test(flavor = "current_thread")]
async fn help_lists_every_subcommand() {
    let (_dir, root) = temp_project();
    let out = run_cli(&root, &["--help"]);
    assert!(out.status.success(), "--help should exit 0");
    let stdout = stdout_str(&out);
    for sub in ["init", "index", "sync", "query"] {
        assert!(
            stdout.contains(sub),
            "--help missing subcommand {sub}:\n{stdout}"
        );
    }
    assert!(
        !stdout.contains("mir"),
        "the MIR worker stays hidden:\n{stdout}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn init_rejects_removed_index_flag() {
    let (_dir, root) = temp_project();
    let out = run_cli(&root, &["init", "-i"]);

    assert!(!out.status.success(), "init -i must be rejected");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("unexpected argument '-i'") || stderr.contains("unexpected argument"),
        "stderr: {stderr}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn version_prints_the_bare_package_version() {
    let (_dir, root) = temp_project();
    let out = run_cli(&root, &["--version"]);
    assert!(out.status.success());
    // commander's `.version()` prints the bare string — byte parity.
    assert_eq!(stdout_str(&out), format!("{PKG_VERSION}\n"));
}

#[tokio::test(flavor = "current_thread")]
async fn unknown_command_exits_1_like_commander() {
    let (_dir, root) = temp_project();
    let out = run_cli(&root, &["definitely-not-a-command"]);
    assert_eq!(out.status.code(), Some(1));
}

fn write_multi_handle_fixture(root: &Path) {
    // Two `handle` definitions in different directories: each calls a different
    // helper and is called by a different caller. Mirrors the issue's repro.
    for (dir, helper, caller_fn, caller_name) in [
        ("a", "alpha", "aMain", "aMain"),
        ("b", "beta", "bMain", "bMain"),
    ] {
        fs::create_dir_all(root.join(dir)).unwrap();
        fs::write(
            root.join(dir).join(format!("{helper}.js")),
            format!("function {helper}() {{ return 1; }}\nmodule.exports = {{ {helper} }};\n"),
        )
        .unwrap();
        fs::write(
            root.join(dir).join("svc.js"),
            format!(
                "const {{ {helper} }} = require('./{helper}');\nfunction handle() {{ return {helper}(); }}\nmodule.exports = {{ handle }};\n"
            ),
        )
        .unwrap();
        fs::write(
            root.join(dir).join("main.js"),
            format!(
                "const {{ handle }} = require('./svc');\nfunction {caller_fn}() {{ return handle(); }}\nmodule.exports = {{ {caller_name} }};\n"
            ),
        )
        .unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn query_keeps_same_named_definitions_apart() {
    let (_dir, root) = temp_project_without_parent_index();
    write_multi_handle_fixture(&root);

    let out = run_cli(&root, &["init"]);
    assert!(
        out.status.success(),
        "init failed: stdout={} stderr={}",
        stdout_str(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    let rows = |sql: &str| {
        let out = run_cli(&root, &["query", sql, "--json"]);
        assert!(out.status.success(), "{}", combined_output(&out));
        let answer: serde_json::Value = serde_json::from_str(stdout_str(&out).trim()).unwrap();
        answer["rows"].clone()
    };

    // Each `handle` calls its own helper, never both.
    assert_eq!(
        rows("SELECT caller_file, callee FROM calls WHERE caller = 'handle' ORDER BY 1"),
        serde_json::json!([["a/svc.js", "alpha"], ["b/svc.js", "beta"]])
    );
    // Each `handle` is called by its own main.
    assert_eq!(
        rows("SELECT callee_file, caller FROM calls WHERE callee = 'handle' ORDER BY 1"),
        serde_json::json!([["a/svc.js", "aMain"], ["b/svc.js", "bMain"]])
    );
}

#[test]
fn index_explicit_uninitialized_path_refuses_instead_of_indexing_ancestor() {
    // Given: only the parent is initialized; its child is an explicit, un-indexed
    // subdirectory. `index child/` used to walk up, rebuild the PARENT index, and
    // print success — never saying the named child had been ignored (#1524).
    let (_dir, root) = temp_project_without_parent_index();
    let parent = root.join("parent");
    let child = parent.join("child");
    fs::create_dir_all(&child).unwrap();
    fs::write(parent.join("p.py"), "def parent_only():\n    return 1\n").unwrap();
    fs::write(child.join("c.py"), "def child_only():\n    return 2\n").unwrap();

    let init = run_cli(&parent, &["init", "."]);
    assert!(
        init.status.success(),
        "init parent failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    // When: the child is named explicitly for indexing.
    let out = run_cli(&child, &["index", "."]);

    // Then: it refuses (non-zero) and names the child path — no silent success,
    // and the child is never given an index of the ancestor's contents.
    assert!(
        !out.status.success(),
        "index of an uninitialized explicit path should fail, not silently index an ancestor"
    );
    assert!(
        !child.join(".codegraph").join("codegraph.db").exists(),
        "child must not gain an index"
    );
    let combined = format!(
        "{}{}",
        stdout_str(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("not initialized"),
        "message should explain the child is not initialized: {combined}"
    );
    assert!(
        combined.contains("child"),
        "message should reference the named path, not an ancestor: {combined}"
    );
    assert!(
        !combined.contains("Indexed"),
        "must not report a successful index: {combined}"
    );
}

#[test]
fn bare_index_from_subdirectory_still_resolves_initialized_ancestor() {
    // A bare `index` (no path) keeps the query-style convenience of resolving the
    // nearest initialized project, so running it from a subdir of an initialized
    // project still indexes that project. Only an EXPLICIT path is literal (#1524).
    let (_dir, root) = temp_project_without_parent_index();
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(root.join("main.py"), "def top():\n    return 1\n").unwrap();

    let init = run_cli(&root, &["init", "."]);
    assert!(
        init.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let out = run_cli(&sub, &["index"]);
    assert!(
        out.status.success(),
        "bare index from a subdir of an initialized project should succeed: {} {}",
        stdout_str(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout_str(&out).contains("Indexed"),
        "bare index should report indexing the ancestor project: {}",
        stdout_str(&out)
    );
}

// =============================================================================
// A worktree nested inside the main checkout (e.g. `.claude/worktrees/<name>`)
// walks up to the main checkout's `.codegraph/`. Reads may use it, with the
// worktree notice; writes must never touch it.
// =============================================================================

fn run_git(cwd: &Path, args: &[&str]) {
    let out = codegraph::git_env::git()
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .expect("git should be runnable");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Every file in `root`'s `.codegraph/` with its length and mtime: any write
/// to the index (database, WAL, lock, logs) changes this.
fn index_dir_listing(root: &Path) -> Vec<(String, u64, SystemTime)> {
    let mut listing: Vec<_> = fs::read_dir(root.join(".codegraph"))
        .unwrap()
        .flatten()
        .map(|entry| {
            let meta = entry.metadata().unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                meta.len(),
                meta.modified().unwrap(),
            )
        })
        .collect();
    listing.sort();
    listing
}

/// Row counts and indexed paths, read without opening the index for writing.
fn index_contents(root: &Path) -> (i64, i64, Vec<String>) {
    let db = rusqlite::Connection::open_with_flags(
        root.join(".codegraph/codegraph.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let count = |table: &str| -> i64 {
        db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
    };
    let mut statement = db.prepare("SELECT path FROM files ORDER BY path").unwrap();
    let paths = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    (count("nodes"), count("edges"), paths)
}

fn combined_output(out: &Output) -> String {
    format!(
        "{}{}",
        stdout_str(out),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The directory a linked worktree's seeded index lives in: git's admin directory for it.
fn worktree_admin_index(main: &Path, name: &str) -> PathBuf {
    main.join(".git/worktrees").join(name).join("codegraph")
}

#[test]
fn a_nested_worktree_is_seeded_and_never_writes_the_main_checkouts_index() {
    let (_dir, main) = temp_project_without_parent_index();
    write_smoke_fixture(&main);
    run_git(&main, &["init", "-q"]);
    run_git(&main, &["config", "user.email", "test@example.com"]);
    run_git(&main, &["config", "user.name", "Test"]);
    run_git(&main, &["add", "src"]);
    run_git(&main, &["commit", "-q", "-m", "init"]);
    let init = run_cli(&main, &["init"]);
    assert!(init.status.success(), "{}", combined_output(&init));

    // A worktree of another branch, nested inside the main checkout, with a
    // symbol the main checkout doesn't have.
    let worktree = main.join(".claude/worktrees/agent-x");
    run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "agent-x",
            worktree.to_str().unwrap(),
        ],
    );
    fs::write(
        worktree.join("src/worktree_only.ts"),
        "export function worktreeOnly(): number {\n  return 7;\n}\n",
    )
    .unwrap();

    let contents_before = index_contents(&main);
    let listing_before = index_dir_listing(&main);

    // A linked worktree is its own project: the first write command seeds its index
    // (kept in git's admin dir) from the main checkout's and syncs it; the main
    // checkout's index is never written. From the root and from inside it.
    let first = run_cli(&worktree, &["index"]);
    assert!(first.status.success(), "{}", combined_output(&first));
    assert!(
        String::from_utf8_lossy(&first.stderr).contains("seeded this worktree's index from")
            && String::from_utf8_lossy(&first.stderr).contains("(1 files re-read)"),
        "{}",
        combined_output(&first)
    );
    for (cwd, args) in [
        (worktree.join("src"), &["sync"][..]),
        (worktree.clone(), &["sync", "src"][..]),
        (worktree.clone(), &["sync", "--quiet"][..]),
    ] {
        let out = run_cli(&cwd, args);
        let output = combined_output(&out);
        assert!(out.status.success(), "{args:?}: {output}");
        assert!(!output.contains("seeded"), "{args:?}: {output}");
        assert!(
            !output.contains("different git checkout"),
            "{args:?}: {output}"
        );
    }
    let admin = worktree_admin_index(&main, "agent-x");
    assert!(admin.join("codegraph.db").is_file());
    assert!(
        !worktree.join(".codegraph").exists(),
        "a seeded index creates nothing in the working tree"
    );
    assert_eq!(
        index_dir_listing(&main),
        listing_before,
        "the main checkout's index was written"
    );
    assert_eq!(index_contents(&main), contents_before);

    // Reads see the worktree's own symbols and print no borrowed-index notice.
    let query = run_cli(
        &worktree,
        &[
            "query",
            "SELECT name FROM nodes WHERE name = 'worktreeOnly'",
            "--json",
        ],
    );
    assert!(query.status.success(), "{}", combined_output(&query));
    let results: serde_json::Value = serde_json::from_str(stdout_str(&query).trim())
        .expect("notices stay off stdout, so --json still parses");
    assert_eq!(results["rows"].as_array().map(Vec::len), Some(1));
    assert!(
        !String::from_utf8_lossy(&query.stderr).contains("different git checkout"),
        "{}",
        combined_output(&query)
    );

    // A plain subdirectory of the main checkout still walks up and syncs it.
    let sync = run_cli(&main.join("src"), &["sync"]);
    assert!(sync.status.success(), "{}", combined_output(&sync));

    // `codegraph init` in the worktree still makes a full private index in its own
    // `.codegraph/`; it is used from then on.
    let init = run_cli(&worktree, &["init"]);
    assert!(init.status.success(), "{}", combined_output(&init));
    let index = run_cli(&worktree.join("src"), &["index", "--force"]);
    assert!(index.status.success(), "{}", combined_output(&index));
    let (_, _, worktree_paths) = index_contents(&worktree);
    assert!(
        worktree_paths
            .iter()
            .any(|i: &String| i == "src/worktree_only.ts")
    );
    assert_eq!(index_contents(&main), contents_before);
    let query = run_cli(
        &worktree,
        &[
            "query",
            "SELECT count(*) FROM nodes WHERE name = 'worktreeOnly'",
        ],
    );
    assert_eq!(stdout_str(&query).trim(), "count(*)\n1");
    assert!(query.stderr.is_empty(), "{}", combined_output(&query));
}

#[tokio::test(flavor = "current_thread")]
async fn query_rebuilds_an_index_an_older_extractor_built() {
    let (_dir, root) = temp_project_without_parent_index();
    write_smoke_fixture(&root);
    let out = run_cli(&root, &["init"]);
    assert!(out.status.success(), "{}", combined_output(&out));
    let db = root.join(".codegraph").join("codegraph.db");
    let set_version = |version: &str| {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE project_metadata SET value = ?1 WHERE key = 'indexed_with_extraction_version'",
            [version],
        )
        .unwrap();
    };
    set_version("1");

    let out = run_cli(
        &root,
        &[
            "query",
            "SELECT value FROM project_metadata WHERE key = 'indexed_with_extraction_version'",
        ],
    );
    assert!(out.status.success(), "{}", combined_output(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("built by an older extractor"),
        "{}",
        combined_output(&out)
    );
    let version = stdout_str(&out);
    assert_ne!(version.lines().nth(1), Some("1"), "{version}");

    // Once current, a query only syncs.
    let out = run_cli(&root, &["query", "SELECT 1"]);
    assert!(out.stderr.is_empty(), "{}", combined_output(&out));
}
