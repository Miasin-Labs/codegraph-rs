//! A linked git worktree gets its own index with no init step: seeded from the main checkout's
//! (SQLite online backup), kept in git's per-worktree admin directory, brought up to date by the
//! ordinary sync. Real git, real files, the built binary.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

const TEST_HOME: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/codegraph-worktree-home");

/// Where the worktree is made relative to the main checkout.
#[derive(Clone, Copy, Debug)]
enum Placement {
    /// `<repo>/.claude/worktrees/<name>`
    Nested,
    /// A sibling directory of the repository.
    Outside,
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = codegraph::git_env::git()
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        cwd.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn cg_command(cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
    command
        .args(args)
        .current_dir(cwd)
        .env("CODEGRAPH_HOME", TEST_HOME)
        .env("CODEGRAPH_MIR", "0")
        .env("CODEGRAPH_LLVM", "0")
        .env("CODEGRAPH_NO_BACKGROUND_SYNC", "1")
        .stdin(Stdio::null());
    command
}

fn cg(cwd: &Path, args: &[&str]) -> Output {
    cg_command(cwd, args).output().expect("codegraph runs")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn combined(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), stderr(out))
}

/// The rows of a query (JSON, every cell as written), failing the test if it fails.
fn rows(cwd: &Path, sql: &str, extra: &[&str]) -> (Vec<Vec<Value>>, String) {
    let mut args = vec!["query", sql, "--json"];
    args.extend_from_slice(extra);
    let out = cg(cwd, &args);
    assert!(out.status.success(), "{sql}: {}", combined(&out));
    let parsed: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|error| panic!("{sql}: {error}: {}", combined(&out)));
    let rows = parsed["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row.as_array().expect("row").clone())
        .collect();
    (rows, stderr(&out))
}

fn cell(cwd: &Path, sql: &str, extra: &[&str]) -> Value {
    let (rows, _) = rows(cwd, sql, extra);
    rows.first()
        .and_then(|row| row.first())
        .cloned()
        .unwrap_or(Value::Null)
}

struct Fixture {
    /// Keeps the directories alive.
    _scratch: tempfile::TempDir,
    main: PathBuf,
    base: PathBuf,
    placement: Placement,
}

const A_RS: &str = "pub fn alpha() {}\n\npub fn beta() {\n    alpha();\n}\n";

impl Fixture {
    /// A committed repository (no ignore rules at all) with `init` run in it, or without.
    fn new(placement: Placement, indexed: bool) -> Fixture {
        let scratch = tempfile::Builder::new()
            .prefix("codegraph-wt-")
            .tempdir_in("/var/tmp")
            .or_else(|_| tempfile::Builder::new().prefix("codegraph-wt-").tempdir())
            .expect("tempdir");
        let base = scratch.path().canonicalize().expect("canonical");
        let main = base.join("repo");
        fs::create_dir_all(main.join("src")).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        fs::write(main.join("src/a.rs"), A_RS).unwrap();
        fs::write(main.join("src/shift.rs"), "pub fn shifted() {}\n").unwrap();
        fs::write(main.join("src/gone.rs"), "pub fn gone() {}\n").unwrap();
        fs::write(main.join("src/same.rs"), "pub fn same() {}\n").unwrap();
        git(&main, &["add", "src"]);
        git(&main, &["commit", "-q", "-m", "init"]);
        if indexed {
            let out = cg(&main, &["init"]);
            assert!(out.status.success(), "{}", combined(&out));
        }
        Fixture {
            _scratch: scratch,
            main,
            base,
            placement,
        }
    }

    fn worktree_path(&self, name: &str) -> PathBuf {
        match self.placement {
            Placement::Nested => self.main.join(".claude/worktrees").join(name),
            Placement::Outside => self.base.join(name),
        }
    }

    fn add_worktree(&self, name: &str) -> PathBuf {
        let path = self.worktree_path(name);
        git(
            &self.main,
            &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
        );
        path.canonicalize().unwrap()
    }

    fn admin_index(&self, name: &str) -> PathBuf {
        self.main
            .join(".git/worktrees")
            .join(name)
            .join("codegraph")
    }

    /// The main checkout's index directory as a listing and the database's bytes: any write to
    /// it changes one of them.
    fn main_index_state(&self) -> (Vec<String>, Vec<u8>) {
        let dir = self.main.join(".codegraph");
        let mut names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        (names, fs::read(dir.join("codegraph.db")).unwrap())
    }
}

/// What the worktree's branch changes: a function added, a file shifted by 30 lines, one deleted.
fn change_and_commit(worktree: &Path) {
    let a = worktree.join("src/a.rs");
    let mut text = fs::read_to_string(&a).unwrap();
    text.push_str("\npub fn added() {}\n");
    fs::write(&a, text).unwrap();
    fs::write(
        worktree.join("src/shift.rs"),
        format!("{}pub fn shifted() {{}}\n", "\n".repeat(30)),
    )
    .unwrap();
    fs::remove_file(worktree.join("src/gone.rs")).unwrap();
    git(worktree, &["add", "-A", "src"]);
    git(worktree, &["commit", "-q", "-m", "worktree changes"]);
}

fn line_of(worktree: &Path, name: &str) -> i64 {
    cell(
        worktree,
        &format!("SELECT start_line FROM nodes WHERE name = '{name}'"),
        &[],
    )
    .as_i64()
    .unwrap_or_else(|| panic!("no node {name}"))
}

fn worktree_scenario(placement: Placement) {
    let fixture = Fixture::new(placement, true);
    let worktree = fixture.add_worktree("a");
    change_and_commit(&worktree);
    let main_before = fixture.main_index_state();

    // The first query, no init: seeds, syncs, answers about the worktree's own files.
    let (found, notice) = rows(
        &worktree,
        "SELECT name, start_line FROM nodes WHERE name IN ('added', 'shifted') ORDER BY name",
        &[],
    );
    // (j) only the three files the branch changed were re-read.
    assert!(
        notice.contains("seeded this worktree's index from")
            && notice.contains("(3 files re-read)"),
        "{notice}"
    );
    // (f)
    assert!(!notice.contains("different git checkout"), "{notice}");
    // (a) the new function at its real line, (b) the shifted one at its new line.
    assert_eq!(found.len(), 2);
    assert_eq!(found[0][1], 7);
    assert_eq!(found[1][1], 31);
    assert_eq!(line_of(&worktree, "added"), 7);
    // (c) no nodes, no file row for the deleted file; the main checkout's still have it.
    assert_eq!(
        cell(
            &worktree,
            "SELECT count(*) FROM nodes WHERE file_path = 'src/gone.rs'",
            &[]
        ),
        0
    );
    assert_eq!(
        cell(
            &worktree,
            "SELECT count(*) FROM files WHERE path = 'src/gone.rs'",
            &[]
        ),
        0
    );
    assert_eq!(
        cell(
            &fixture.main,
            "SELECT count(*) FROM nodes WHERE name = 'gone'",
            &["--no-sync"]
        ),
        1
    );
    // (d) the worktree's text, not the main checkout's.
    assert_eq!(
        cell(&worktree, "SELECT file_text('src/shift.rs')", &[])
            .as_str()
            .unwrap(),
        fs::read_to_string(worktree.join("src/shift.rs")).unwrap()
    );
    assert_eq!(
        cell(&worktree, "SELECT file_lines('src/shift.rs', 31, 31)", &[]),
        "31\tpub fn shifted() {}"
    );
    assert_eq!(
        cell(&worktree, "SELECT file_text('src/a.rs', 7, 7)", &[]),
        "pub fn added() {}"
    );
    // (e) nothing is stale after the sync; a file edited afterwards is listed with --no-sync.
    assert_eq!(
        cell(
            &worktree,
            "SELECT count(*) FROM stale_files",
            &["--no-sync"]
        ),
        0
    );
    // (h) nothing was created in the working tree.
    assert_eq!(git(&worktree, &["status", "--porcelain"]), "");
    assert!(!worktree.join(".codegraph").exists());
    assert!(fixture.admin_index("a").join("codegraph.db").is_file());
    // The seeded index holds no absolute path.
    let seeded = fs::read(fixture.admin_index("a").join("codegraph.db")).unwrap();
    let needle = fixture.base.to_string_lossy().into_owned();
    assert!(
        !seeded
            .windows(needle.len())
            .any(|window| window == needle.as_bytes()),
        "the seeded index records an absolute path"
    );
    // The second query seeds nothing and re-reads nothing.
    let (_, second) = rows(&worktree, "SELECT 1", &[]);
    assert!(!second.contains("seeded"), "{second}");

    fs::write(
        worktree.join("src/same.rs"),
        "pub fn same() {}\npub fn more() {}\n",
    )
    .unwrap();
    let (stale, _) = rows(
        &worktree,
        "SELECT path, reason FROM stale_files",
        &["--no-sync"],
    );
    assert_eq!(
        stale,
        vec![vec![Value::from("src/same.rs"), Value::from("changed")]]
    );
    // A plain query syncs it: one file re-read, and the new function is there.
    let (_, third) = rows(&worktree, "SELECT 1", &[]);
    assert!(!third.contains("seeded"), "{third}");
    assert_eq!(line_of(&worktree, "more"), 2);
    git(&worktree, &["checkout", "-q", "--", "src/same.rs"]);

    // (g) the main checkout's index is byte-identical and nothing was created beside it.
    assert_eq!(
        fixture.main_index_state(),
        main_before,
        "the main checkout's index was written"
    );

    // The main checkout does not see the worktree's changes.
    assert_eq!(
        cell(
            &fixture.main,
            "SELECT count(*) FROM nodes WHERE name = 'added'",
            &["--no-sync"]
        ),
        0
    );

    // (h) git removes the worktree without --force, and the index goes with it.
    git(
        &fixture.main,
        &["worktree", "remove", worktree.to_str().unwrap()],
    );
    assert!(!worktree.exists());
    assert!(!fixture.admin_index("a").exists());
}

#[test]
fn a_nested_worktree_is_seeded_from_the_main_checkout_and_synced() {
    worktree_scenario(Placement::Nested);
}

#[test]
fn a_worktree_outside_the_checkout_is_seeded_from_the_main_checkout_and_synced() {
    worktree_scenario(Placement::Outside);
}

fn concurrent_first_queries(placement: Placement) {
    let fixture = Fixture::new(placement, true);
    let worktree = fixture.add_worktree("b");
    change_and_commit(&worktree);
    let sql = "SELECT start_line FROM nodes WHERE name = 'added'";
    let children: Vec<_> = (0..2)
        .map(|_| {
            cg_command(&worktree, &["query", sql, "--json"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn")
        })
        .collect();
    let outputs: Vec<Output> = children
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .collect();
    for out in &outputs {
        assert!(out.status.success(), "{}", combined(out));
        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(parsed["rows"][0][0], 7, "{}", combined(out));
    }
    let seeders = outputs
        .iter()
        .filter(|out| stderr(out).contains("seeded this worktree's index"))
        .count();
    assert_eq!(seeders, 1, "exactly one process seeds");
}

#[test]
fn two_concurrent_first_queries_in_a_nested_worktree_both_succeed() {
    concurrent_first_queries(Placement::Nested);
}

#[test]
fn two_concurrent_first_queries_in_an_outside_worktree_both_succeed() {
    concurrent_first_queries(Placement::Outside);
}

#[test]
fn a_worktree_of_a_checkout_with_no_index_names_the_main_checkout() {
    let fixture = Fixture::new(Placement::Nested, false);
    let worktree = fixture.add_worktree("c");
    for args in [&["query", "SELECT 1"][..], &["sync"][..], &["index"][..]] {
        let out = cg(&worktree, args);
        let text = combined(&out);
        assert!(!out.status.success(), "{args:?}: {text}");
        assert!(
            text.contains(fixture.main.to_str().unwrap()),
            "{args:?}: {text}"
        );
        assert!(text.contains("codegraph init"), "{args:?}: {text}");
        assert!(!worktree.join(".codegraph").exists());
        assert!(!fixture.admin_index("c").join("codegraph.db").exists());
    }
}

#[test]
fn an_explicit_init_in_a_worktree_makes_a_full_private_index_that_is_then_used() {
    let fixture = Fixture::new(Placement::Nested, true);
    let worktree = fixture.add_worktree("d");
    change_and_commit(&worktree);
    let out = cg(&worktree, &["init"]);
    assert!(out.status.success(), "{}", combined(&out));
    assert!(worktree.join(".codegraph/codegraph.db").is_file());
    assert!(!fixture.admin_index("d").join("codegraph.db").exists());
    let (_, notice) = rows(&worktree, "SELECT 1", &[]);
    assert!(!notice.contains("seeded"), "{notice}");
    assert_eq!(line_of(&worktree, "added"), 7);
    // Seeded or not, init again says it is already initialized.
    let again = cg(&worktree, &["init"]);
    assert!(
        combined(&again).contains("Already initialized"),
        "{}",
        combined(&again)
    );

    // The template ignores the directory entirely, so git removes the worktree without --force.
    assert_eq!(git(&worktree, &["status", "--porcelain"]), "");
    git(
        &fixture.main,
        &["worktree", "remove", worktree.to_str().unwrap()],
    );
    assert!(!worktree.exists());
}

#[test]
fn init_below_an_indexed_checkout_root_is_refused_naming_the_index() {
    let fixture = Fixture::new(Placement::Nested, true);
    let package = fixture.main.join("packages/app");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("lib.rs"), "pub fn app() {}\n").unwrap();
    let out = cg(&package, &["init"]);
    let text = combined(&out);
    assert!(!out.status.success(), "{text}");
    assert!(text.contains(fixture.main.to_str().unwrap()), "{text}");
    assert!(!package.join(".codegraph").exists());

    // A checkout's top level (a clone nested in the project) may always have its own index.
    let clone = fixture.main.join("vendor/clone");
    fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q"]);
    fs::write(clone.join("lib.rs"), "pub fn vendored() {}\n").unwrap();
    let out = cg(&clone, &["init"]);
    assert!(out.status.success(), "{}", combined(&out));
    assert!(clone.join(".codegraph/codegraph.db").is_file());
}

#[test]
fn an_old_gitignore_template_is_rewritten_by_the_next_write() {
    let fixture = Fixture::new(Placement::Nested, true);
    let gitignore = fixture.main.join(".codegraph/.gitignore");
    fs::write(
        &gitignore,
        "# CodeGraph data files — local to each machine, not for committing.\n\
         # Ignore everything in .codegraph/ except this file itself, so transient\n\
         # files (the database, locks, logs) never show up in git.\n\
         *\n\
         !.gitignore\n",
    )
    .unwrap();
    assert!(
        git(&fixture.main, &["status", "--porcelain", "-uall"]).contains(".codegraph/.gitignore")
    );
    fs::write(
        fixture.main.join("src/same.rs"),
        "pub fn same() {}\npub fn two() {}\n",
    )
    .unwrap();
    let out = cg(&fixture.main, &["sync"]);
    assert!(out.status.success(), "{}", combined(&out));
    let text = fs::read_to_string(&gitignore).unwrap();
    assert!(!text.contains("!.gitignore"), "{text}");
    assert!(!git(&fixture.main, &["status", "--porcelain", "-uall"]).contains(".codegraph"));
}

/// The CLI with the MIR layer on, drivers built once in the home the MIR layer tests share.
fn cg_mir(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_codegraph"))
        .args(args)
        .current_dir(cwd)
        .env(
            "CODEGRAPH_HOME",
            concat!(env!("CARGO_TARGET_TMPDIR"), "/mir-home"),
        )
        .env("CODEGRAPH_LLVM", "0")
        .env("CODEGRAPH_NO_BACKGROUND_SYNC", "1")
        .env_remove("CODEGRAPH_MIR")
        .stdin(Stdio::null())
        .output()
        .expect("codegraph runs")
}

fn mir_cell(cwd: &Path, sql: &str) -> Value {
    let out = cg_mir(cwd, &["query", sql, "--json", "--timeout", "120"]);
    assert!(out.status.success(), "{sql}: {}", combined(&out));
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    parsed["rows"][0][0].clone()
}

/// A worktree never compiles: it reads the main checkout's MIR store, answers a file it did not
/// change from it, and a file it changed from the syntax graph, saying why.
#[test]
fn flow_in_a_worktree_answers_from_the_main_store_or_the_syntax_graph_never_by_compiling() {
    if let Err(why) = codegraph::mir::driver::toolchain(None) {
        eprintln!("skipping: {why}");
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let base = scratch.path().canonicalize().unwrap();
    let main = base.join("repo");
    fs::create_dir_all(main.join("src")).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    fs::write(
        main.join("Cargo.toml"),
        "[package]\nname = \"wtfix\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .unwrap();
    fs::write(
        main.join("src/lib.rs"),
        "mod other;\npub fn alpha(x: i32) -> i32 {\n    if x > 1 { x } else { 0 }\n}\n",
    )
    .unwrap();
    fs::write(
        main.join("src/other.rs"),
        "pub fn other(x: i32) -> i32 {\n    match x { 1 => 2, _ => 3 }\n}\n",
    )
    .unwrap();
    git(&main, &["add", "Cargo.toml", "src"]);
    git(&main, &["commit", "-q", "-m", "init"]);
    let init = cg_mir(&main, &["init"]);
    assert!(init.status.success(), "{}", combined(&init));
    let sync = cg_mir(&main, &["mir", "sync"]);
    assert!(sync.status.success(), "{}", combined(&sync));
    assert!(
        mir_cell(&main, "SELECT count(*) FROM mir_bodies WHERE current").as_i64() > Some(0),
        "the main checkout compiled nothing"
    );
    let store = main.join(".codegraph/mir/mir.db");
    let store_before = fs::read(&store).unwrap();

    let worktree = base.join("wt");
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt",
            worktree.to_str().unwrap(),
        ],
    );
    fs::write(
        worktree.join("src/other.rs"),
        "pub fn other(x: i32) -> i32 {\n    match x { 1 => 2, 2 => 9, _ => 3 }\n}\n",
    )
    .unwrap();

    // The main store is attached; rows say which files are current in this worktree.
    assert_eq!(
        mir_cell(
            &worktree,
            "SELECT count(*) FROM mir_bodies WHERE path = 'src/lib.rs' AND current"
        ),
        1
    );
    assert_eq!(
        mir_cell(
            &worktree,
            "SELECT count(*) FROM mir_bodies WHERE path = 'src/other.rs' AND current"
        ),
        0
    );
    // Unchanged file: the compiler's graph from the main store.
    assert_eq!(
        mir_cell(
            &worktree,
            "SELECT json_extract(flow('src/lib.rs', 'alpha'), '$.source')"
        ),
        "rustc MIR (codegraph)"
    );
    // Changed file: the syntax graph, with the reason, not the main checkout's stale graph.
    for function in ["flow", "complexity"] {
        let source = mir_cell(
            &worktree,
            &format!("SELECT json_extract({function}('src/other.rs', 'other'), '$.source')"),
        );
        let source = source.as_str().unwrap().to_string();
        assert!(
            source.contains("syntax only")
                && source.contains("changed in this worktree since the main checkout compiled it"),
            "{function}: {source}"
        );
    }
    assert_eq!(
        mir_cell(
            &worktree,
            "SELECT json_extract(flow('src/other.rs', 'other'), '$.line')"
        ),
        1
    );

    // No compile, no store, no build directory of its own, and the main store is untouched.
    let explicit = cg_mir(&worktree, &["mir", "sync"]);
    assert!(
        combined(&explicit).contains("never compiles"),
        "{}",
        combined(&explicit)
    );
    assert!(!worktree.join(".codegraph").exists());
    let admin = main.join(".git/worktrees/wt/codegraph");
    assert!(admin.join("codegraph.db").is_file());
    assert!(
        !admin.join("mir").exists(),
        "a seeded worktree builds no MIR store"
    );
    assert_eq!(fs::read(&store).unwrap(), store_before);
}
