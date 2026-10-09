//! PHP static calls end to end: index a small project, then read the call
//! edges back. `Class::m()` runs `m` of the project class the file's
//! imports or namespace name, of a trait it uses, or of an ancestor; a class
//! the project does not define (a Laravel facade) runs no project method.
//! In a Laravel app, a model's static call the model does not declare is
//! Eloquent's: a local scope, or a query-builder call on the model class
//! (`dispatch: eloquent`).

use std::fs;
use std::path::Path;

use codegraph::db::{DatabaseConnection, get_database_path};
use codegraph::{CodeGraph, IndexOptions};

/// Every `calls` edge as `source -> target [resolvedBy/dispatch]`.
fn call_edges(root: &Path) -> Vec<String> {
    let conn = DatabaseConnection::open(get_database_path(root)).unwrap();
    let db = conn.get_db().unwrap();
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT s.qualified_name || ' -> ' || t.qualified_name || ' ['
                    || coalesce(json_extract(e.metadata, '$.resolvedBy'), '')
                    || coalesce('/' || json_extract(e.metadata, '$.dispatch'), '') || ']'
             FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
             WHERE e.kind = 'calls' ORDER BY 1",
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
async fn static_calls_run_the_named_class_or_what_it_inherits() {
    let (_dir, edges) = index_project(&[
        (
            "app/Services/Report.php",
            "<?php\nnamespace App\\Services;\n\nclass Report extends BaseReport\n{\n    use Exports;\n\n    public static function build() { return 1; }\n    public function boot() { parent::boot(); self::build(); }\n}\n",
        ),
        (
            "app/Services/BaseReport.php",
            "<?php\nnamespace App\\Services;\n\nabstract class BaseReport\n{\n    public static function make() { return 1; }\n    public function boot() { }\n}\n",
        ),
        (
            "app/Services/Exports.php",
            "<?php\nnamespace App\\Services;\n\ntrait Exports\n{\n    public static function toCsv() { return 1; }\n}\n",
        ),
        (
            "app/Legacy/Report.php",
            "<?php\nnamespace App\\Legacy;\n\nclass Report\n{\n    public static function build() { return 2; }\n    public static function toCsv() { return 2; }\n    public static function make() { return 2; }\n}\n",
        ),
        (
            "app/Http/ReportController.php",
            "<?php\nnamespace App\\Http;\n\nuse App\\Services\\Report as Reports;\n\nclass ReportController\n{\n    public function show()\n    {\n        Reports::build();\n        Reports::toCsv();\n        Reports::make();\n        \\App\\Legacy\\Report::build();\n    }\n}\n",
        ),
    ])
    .await;

    assert_eq!(
        edges,
        [
            "Report::boot -> BaseReport::boot [qualified-name]",
            "Report::boot -> Report::build [qualified-name]",
            "ReportController::show -> BaseReport::make [qualified-name]",
            "ReportController::show -> Exports::toCsv [qualified-name]",
            "ReportController::show -> Report::build [qualified-name]",
            "ReportController::show -> Report::build [qualified-name]",
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn calls_on_classes_outside_the_project_run_no_project_method() {
    let (_dir, edges) = index_project(&[
        (
            "app/Providers/AuthServiceProvider.php",
            "<?php\nnamespace App\\Providers;\n\nclass AuthServiceProvider\n{\n    public function id() { return 1; }\n}\n",
        ),
        (
            "app/Models/Order.php",
            "<?php\nnamespace App\\Models;\n\nclass Order\n{\n    public function get() { return 1; }\n}\n",
        ),
        (
            "app/Http/HomeController.php",
            "<?php\nnamespace App\\Http;\n\nuse Illuminate\\Support\\Facades\\Auth;\nuse Illuminate\\Support\\Facades\\Route;\n\nclass HomeController\n{\n    public function index()\n    {\n        Auth::id();\n        Route::get('/', 'x');\n    }\n}\n",
        ),
    ])
    .await;

    assert_eq!(edges, Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn eloquent_model_calls_reach_the_model_or_its_scope() {
    let (_dir, edges) = index_project(&[
        ("artisan", "<?php\n"),
        (
            "app/Models/Contact.php",
            "<?php\nnamespace App\\Models;\n\nuse Illuminate\\Database\\Eloquent\\Model;\n\nclass Contact extends Model\n{\n    public function scopeActive($query) { return $query; }\n}\n",
        ),
        (
            "app/Http/ContactController.php",
            "<?php\nnamespace App\\Http;\n\nuse App\\Models\\Contact;\n\nclass ContactController\n{\n    public function show($id)\n    {\n        Contact::findOrFail($id);\n        Contact::active();\n        Contact::whereEmail('a');\n        Contact::notABuilderMethod();\n    }\n}\n",
        ),
    ])
    .await;

    assert_eq!(
        edges,
        [
            "ContactController::show -> Contact [framework/eloquent]",
            "ContactController::show -> Contact [framework/eloquent]",
            "ContactController::show -> Contact::scopeActive [framework/eloquent]",
        ]
    );
}
