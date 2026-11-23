//! The LLVM layer end to end on real C++ projects compiled by clang: a sync stores every
//! function a translation unit defines once, its calls land on the unit that defines the callee,
//! an edit recompiles exactly the units that read the file, a unit that does not compile is
//! reported while the others are stored, the SQL views and `flow()` answer from the store, and a
//! CMake project gets a database. Each test skips when clang or llvm-cxxfilt is missing.

use std::path::{Path, PathBuf};
use std::process::Command;

use codegraph::llvm::sync::{LlvmOptions, sync};
use codegraph::llvm::{LlvmOutcome, SyncStatus, store};
use codegraph::sql::{SqlOptions, query};
use codegraph::{CodeGraph, IndexOptions};
use serde_json::{Value, json};

const SHAPE_H: &str = r#"#pragma once
struct Shape {
  virtual ~Shape() {}
  virtual int area() const = 0;
};
struct Square : Shape {
  int side;
  explicit Square(int s) : side(s) {}
  int area() const override { return side * side; }
};
inline int twice(int x) { return 2 * x; }
int total(const Shape &s);
int helper(int x);
"#;

const A_CPP: &str = r#"#include "shape.h"
int total(const Shape &s) {
  return s.area() + twice(1);
}
"#;

const B_CPP: &str = r#"static int local(int x) { return x + 1; }
int helper(int x) {
  return local(x) * 2;
}
"#;

const MAIN_CPP: &str = r#"#include <cstdio>
#include "shape.h"
static int local(int x) { return x - 1; }
int main() {
  Square sq(3);
  printf("%d\n", total(sq) + helper(2) + twice(4) + local(1));
  return 0;
}
"#;

fn have(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn tools() -> bool {
    let ok = have("clang") && have("llvm-cxxfilt");
    if !ok {
        eprintln!("skipped: no clang or llvm-cxxfilt");
    }
    ok
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// `compile_commands.json` at the root compiling `units`.
fn database(root: &Path, units: &[&str]) {
    let entries: Vec<Value> = units
        .iter()
        .map(|unit| {
            json!({
                "directory": root,
                "file": unit,
                "arguments": ["c++", "-std=c++17", "-O2", "-c", unit, "-o", format!("{unit}.o")],
            })
        })
        .collect();
    write(
        root,
        "compile_commands.json",
        &serde_json::to_string(&entries).unwrap(),
    );
}

/// The three-unit project, indexed.
async fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "shape.h", SHAPE_H);
    write(root, "a.cpp", A_CPP);
    write(root, "b.cpp", B_CPP);
    write(root, "main.cpp", MAIN_CPP);
    database(root, &["a.cpp", "b.cpp", "main.cpp"]);
    index(root).await;
    dir
}

async fn index(root: &Path) {
    let cg = if codegraph::directory::is_initialized(root) {
        CodeGraph::open(root).expect("open")
    } else {
        CodeGraph::init_sync(root).expect("init")
    };
    cg.index_all(&IndexOptions::default())
        .await
        .expect("index_all");
    cg.close();
}

/// The index's C/C++ files, as the CLI hands them to a sync.
fn files(root: &Path) -> Vec<String> {
    let cg = CodeGraph::open(root).unwrap();
    let files = cg.c_family_files().unwrap();
    cg.close();
    files
}

fn run_sync(root: &Path) -> LlvmOutcome {
    let mut options = LlvmOptions::from_env();
    options.jobs = 2;
    sync(root, &files(root), &options)
}

fn rows(root: &Path, sql: &str) -> Vec<Vec<Value>> {
    query(root, sql, &SqlOptions::default())
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows
}

#[tokio::test]
async fn every_body_is_stored_once_and_calls_land_on_their_definitions() {
    if !tools() {
        return;
    }
    let dir = project().await;
    let root = dir.path();
    let outcome = run_sync(root);
    assert_eq!(outcome.status, SyncStatus::Ran, "{outcome:#?}");
    assert_eq!(outcome.units, 3);
    assert_eq!(outcome.compiled, ["a.cpp", "b.cpp", "main.cpp"]);
    assert!(outcome.failed.is_empty(), "{outcome:#?}");

    // `twice` is defined (linkonce_odr) in a.cpp and main.cpp: one body, in the header.
    assert_eq!(
        rows(
            root,
            "SELECT path, def_line, current FROM llvm_bodies WHERE name = 'twice(int)'"
        ),
        [[json!("shape.h"), json!(11), json!(1)]]
    );
    // Two `static int local`: two functions, each in its own file.
    assert_eq!(
        rows(
            root,
            "SELECT path, def_line FROM llvm_bodies WHERE name = 'local(int)' ORDER BY path"
        ),
        [[json!("b.cpp"), json!(1)], [json!("main.cpp"), json!(3)]]
    );
    let calls = |caller: &str| {
        rows(
            root,
            &format!(
                "SELECT line, target, target_path, target_line, dispatch FROM llvm_calls \
                 WHERE caller = '{caller}' ORDER BY line, col"
            ),
        )
    };
    let main = calls("main");
    // Across units: `total` is a.cpp's, `helper` b.cpp's; `local` is main.cpp's own.
    for expected in [
        [
            json!(6),
            json!("total(Shape const&)"),
            json!("a.cpp"),
            json!(2),
            Value::Null,
        ],
        [
            json!(6),
            json!("helper(int)"),
            json!("b.cpp"),
            json!(2),
            Value::Null,
        ],
        [
            json!(6),
            json!("twice(int)"),
            json!("shape.h"),
            json!(11),
            Value::Null,
        ],
        [
            json!(6),
            json!("local(int)"),
            json!("main.cpp"),
            json!(3),
            Value::Null,
        ],
        // libc is outside the project: no target.
        [
            json!(6),
            json!("printf"),
            Value::Null,
            Value::Null,
            Value::Null,
        ],
    ] {
        assert!(
            main.contains(&expected.to_vec()),
            "{expected:?} in {main:#?}"
        );
    }
    assert_eq!(
        calls("helper(int)"),
        [[
            json!(3),
            json!("local(int)"),
            json!("b.cpp"),
            json!(1),
            Value::Null
        ]]
    );
    // The virtual call goes through the vtable: indirect, no target.
    assert_eq!(
        calls("total(Shape const&)"),
        [
            [
                json!(3),
                Value::Null,
                Value::Null,
                Value::Null,
                json!("indirect")
            ],
            [
                json!(3),
                json!("twice(int)"),
                json!("shape.h"),
                json!(11),
                Value::Null
            ],
        ]
    );
    // Calls on an unwind path are not counted: `~Square` runs once on the normal path.
    let destructors = main
        .iter()
        .filter(|row| row[1] == json!("Square::~Square()"))
        .count();
    assert_eq!(destructors, 1, "{main:#?}");

    let again = run_sync(root);
    assert_eq!(again.status, SyncStatus::Cached, "{again:#?}");
    assert!(again.compiled.is_empty());
    assert_eq!(again.bodies_total, outcome.bodies_total);
}

#[tokio::test]
async fn an_edit_recompiles_exactly_the_units_that_read_the_file() {
    if !tools() {
        return;
    }
    let dir = project().await;
    let root = dir.path();
    assert_eq!(run_sync(root).status, SyncStatus::Ran);

    write(root, "shape.h", &SHAPE_H.replace("2 * x", "x + x"));
    let header = run_sync(root);
    assert_eq!(header.status, SyncStatus::Ran, "{header:#?}");
    assert_eq!(header.compiled, ["a.cpp", "main.cpp"]);

    // Edited and not synced yet: its rows say they are not current.
    write(root, "b.cpp", &B_CPP.replace("* 2", "* 3"));
    assert_eq!(
        rows(
            root,
            "SELECT DISTINCT current FROM llvm_calls WHERE path = 'b.cpp'"
        ),
        [[json!(0)]]
    );
    let one = run_sync(root);
    assert_eq!(one.compiled, ["b.cpp"], "{one:#?}");
    assert_eq!(
        rows(
            root,
            "SELECT DISTINCT current FROM llvm_calls WHERE path = 'b.cpp'"
        ),
        [[json!(1)]]
    );

    // A unit gone from the database takes the bodies only it defined with it.
    database(root, &["b.cpp", "main.cpp"]);
    let gone = run_sync(root);
    assert_eq!(gone.status, SyncStatus::Ran, "{gone:#?}");
    assert!(rows(root, "SELECT 1 FROM llvm_bodies WHERE path = 'a.cpp'").is_empty());
    assert_eq!(
        rows(
            root,
            "SELECT target_path FROM llvm_calls WHERE target = 'total(Shape const&)'"
        ),
        [[Value::Null]]
    );
}

#[tokio::test]
async fn a_unit_that_does_not_compile_is_reported_and_the_others_are_stored() {
    if !tools() {
        return;
    }
    let dir = project().await;
    let root = dir.path();
    write(root, "bad.cpp", "int broken() { return undeclared; }\n");
    database(root, &["a.cpp", "b.cpp", "bad.cpp", "main.cpp"]);
    index(root).await;
    let outcome = run_sync(root);
    assert_eq!(outcome.status, SyncStatus::Ran, "{outcome:#?}");
    assert_eq!(outcome.failed.len(), 1, "{outcome:#?}");
    assert_eq!(outcome.failed[0].path, "bad.cpp");
    assert!(
        outcome.failed[0].error.contains("undeclared"),
        "{outcome:#?}"
    );
    assert_eq!(
        rows(root, "SELECT path, ok FROM llvm_units ORDER BY path"),
        [
            [json!("a.cpp"), json!(1)],
            [json!("b.cpp"), json!(1)],
            [json!("bad.cpp"), json!(0)],
            [json!("main.cpp"), json!(1)],
        ]
    );
    assert_eq!(
        rows(
            root,
            "SELECT COUNT(*) FROM llvm_bodies WHERE path = 'main.cpp'"
        ),
        [[json!(2)]]
    );
    // Unchanged, it is not compiled again, and still reported.
    let again = run_sync(root);
    assert_eq!(again.status, SyncStatus::Cached, "{again:#?}");
    assert_eq!(again.failed.len(), 1);
}

#[tokio::test]
async fn flow_answers_from_the_store_without_compiling() {
    if !tools() {
        return;
    }
    let dir = project().await;
    let root = dir.path();
    run_sync(root);
    // `SqlOptions::default()` never compiles (the Python binding's options): an LLVM graph can
    // only come from the store.
    let flow = |sql: &str| -> Value {
        let found = rows(root, sql);
        serde_json::from_str(found[0][0].as_str().unwrap()).unwrap()
    };
    let main = flow("SELECT flow('main.cpp', 'main')");
    assert_eq!(main["source"], "LLVM IR -O0 (codegraph)", "{main:#}");
    assert_eq!(main["file"], "main.cpp");
    let callees: Vec<&str> = main["calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|call| call["name"].as_str().unwrap())
        .collect();
    assert!(callees.contains(&"helper(int)"), "{callees:?}");
    // By line, in a header; a constructor's variants are one function.
    let area = flow("SELECT flow('shape.h', 9)");
    assert_eq!(area["function"], "Square::area");
    let constructor = flow("SELECT flow('shape.h', 'Square::Square')");
    assert_eq!(constructor["source"], "LLVM IR -O0 (codegraph)");

    // Edited since: not current, so no LLVM graph without a compile.
    write(
        root,
        "main.cpp",
        &MAIN_CPP.replace("return 0;", "return 1;"),
    );
    let stale = flow("SELECT flow('main.cpp', 'main')");
    assert!(
        stale["source"].as_str().unwrap().starts_with("tree-sitter"),
        "{stale:#}"
    );
}

#[tokio::test]
async fn a_cmake_project_without_a_database_is_configured_into_codegraph() {
    if !tools() || !have("cmake") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.10)\nproject(demo CXX)\nadd_executable(demo main.cpp b.cpp)\n",
    );
    write(
        root,
        "main.cpp",
        "int helper(int x);\nint main() { return helper(1); }\n",
    );
    write(root, "b.cpp", B_CPP);
    index(root).await;
    let outcome = run_sync(root);
    assert_eq!(outcome.status, SyncStatus::Ran, "{outcome:#?}");
    let generated: PathBuf = root.join(".codegraph/llvm/cmake/compile_commands.json");
    assert_eq!(outcome.databases, std::slice::from_ref(&generated));
    assert!(generated.is_file());
    assert_eq!(
        rows(
            root,
            "SELECT target_path FROM llvm_calls WHERE caller = 'main'"
        ),
        [[json!("b.cpp")]]
    );
    // Nothing outside `.codegraph/` was written.
    let mut entries: Vec<String> = std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(
        entries,
        [".codegraph", "CMakeLists.txt", "b.cpp", "main.cpp"]
    );

    // A configure that fails is reported with CMake's error and leaves no build directory.
    let broken = tempfile::tempdir().unwrap();
    let root = broken.path();
    write(
        root,
        "CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.10)\nproject(demo CXX)\nmessage(FATAL_ERROR \"no such dependency\")\n",
    );
    write(root, "main.cpp", "int main() { return 0; }\n");
    index(root).await;
    let outcome = run_sync(root);
    match &outcome.status {
        SyncStatus::Failed(why) => assert!(why.contains("cmake"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(!root.join(".codegraph/llvm/cmake").exists());
    assert!(!store::db_path(root).exists());
    // The same CMakeLists.txt is not configured again: the next sync says why at once.
    match run_sync(root).status {
        SyncStatus::Failed(why) => assert!(why.contains("--force"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_project_without_c_or_cpp_or_a_database_has_nothing_to_compile() {
    // No C or C++ at all: no `.codegraph/llvm/` either.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "lib.rs", "pub fn f() {}\n");
    index(root).await;
    let outcome = run_sync(root);
    assert!(
        matches!(outcome.status, SyncStatus::NothingToCompile(_)),
        "{outcome:#?}"
    );
    assert!(!root.join(".codegraph/llvm").exists());

    // C++ with no database and no build system to configure.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "main.cpp", "int main() { return 0; }\n");
    index(root).await;
    match run_sync(root).status {
        SyncStatus::NothingToCompile(why) => {
            assert!(why.contains("compile_commands.json"), "{why}")
        }
        other => panic!("{other:?}"),
    }
    assert!(!root.join(".codegraph/llvm").exists());

    // The hidden command says so and exits 0.
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("llvm-home");
    let output = Command::new(env!("CARGO_BIN_EXE_codegraph"))
        .args(["llvm", "sync", "--json"])
        .arg(root)
        .env("CODEGRAPH_HOME", &home)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let outcome: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        outcome["status"]["status"], "nothingToCompile",
        "{outcome:#}"
    );
}
