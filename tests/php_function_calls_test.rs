//! PHP bare function calls end to end: `f()` in namespace `N` runs the
//! project function `N\f`, else the global `f`; `use function` imports and
//! qualified names pick the function PHP would run. A bare call never runs a
//! method, and a function the project does not define (a built-in, a vendor
//! helper) stays unresolved.

use std::fs;
use std::path::Path;

use codegraph::db::{DatabaseConnection, get_database_path};
use codegraph::{CodeGraph, IndexOptions};

/// Every `calls` edge as `source:line -> target (target file)`.
fn call_edges(root: &Path) -> Vec<String> {
    let conn = DatabaseConnection::open(get_database_path(root)).unwrap();
    let db = conn.get_db().unwrap();
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT s.qualified_name || ':' || e.line || ' -> ' || t.qualified_name
                    || ' (' || t.file_path || ')'
             FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
             WHERE e.kind = 'calls' ORDER BY e.line",
        )
        .unwrap();
    stmt.query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

async fn index_project(files: &[(&str, &str)]) -> (tempfile::TempDir, Vec<String>) {
    let dir = tempfile::TempDir::new().unwrap();
    for (path, content) in files {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let cg = CodeGraph::init_sync(dir.path()).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    cg.close();
    let edges = call_edges(dir.path());
    (dir, edges)
}

#[tokio::test(flavor = "current_thread")]
async fn bare_calls_follow_php_function_name_rules() {
    let (_dir, edges) = index_project(&[
        (
            "app/helpers.php",
            "<?php\nif (! function_exists('lang')) {\n    function lang() { return 'en'; }\n}\n",
        ),
        (
            "app/Util/functions.php",
            "<?php\nnamespace App\\Util;\n\nfunction format($x) { return $x; }\nfunction lang() { return 'util'; }\n",
        ),
        (
            "app/Other/functions.php",
            "<?php\nnamespace App\\Other;\n\nfunction format($x) { return $x; }\n",
        ),
        (
            "app/Util/Report.php",
            "<?php\nnamespace App\\Util;\n\nclass Report\n{\n    public function title() { return lang(); }\n}\n",
        ),
        (
            "app/Http/Page.php",
            "<?php\nnamespace App\\Http;\n\nuse App\\Util;\nuse function App\\Other\\format as fmt;\n\nclass Page\n{\n    public function show()\n    {\n        lang();\n        fmt(1);\n        \\App\\Util\\format(2);\n        Util\\format(3);\n        LANG();\n    }\n}\n",
        ),
    ])
    .await;

    assert_eq!(
        edges,
        [
            "Report::title:6 -> lang (app/Util/functions.php)",
            "Page::show:11 -> lang (app/helpers.php)",
            "Page::show:12 -> format (app/Other/functions.php)",
            "Page::show:13 -> format (app/Util/functions.php)",
            "Page::show:14 -> format (app/Util/functions.php)",
            "Page::show:15 -> lang (app/helpers.php)",
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn bare_calls_never_run_methods_or_undefined_functions() {
    let (_dir, edges) = index_project(&[
        (
            "app/Data/Rows.php",
            "<?php\nnamespace App\\Data;\n\nclass Rows\n{\n    public static function empty() { return new self(); }\n    public function count() { return 0; }\n    public function now() { return 1; }\n}\n",
        ),
        (
            "database/migrations/create_rows.php",
            "<?php\nreturn new class {\n    public function up() { }\n};\n",
        ),
        (
            "app/Http/RowsController.php",
            "<?php\nnamespace App\\Http;\n\nclass RowsController\n{\n    public function index($rows)\n    {\n        if (empty($rows) || count($rows) > 1) {\n            return now();\n        }\n        up();\n        return config('app.name');\n    }\n}\n",
        ),
    ])
    .await;

    assert_eq!(edges, Vec::<String>::new());
}
