//! Laravel routes end to end: a route's node carries its full path (group
//! prefixes and the `/api` prefix `bootstrap/app.php` mounts `api.php` under)
//! and its middleware, and references the method of the controller class
//! its file imports — not a namesake in another namespace.

use std::fs;

use codegraph::db::{DatabaseConnection, get_database_path};
use codegraph::{CodeGraph, IndexOptions};

const VAULT_CONTROLLER: &str = "<?php\nnamespace App\\NS\\Controllers;\n\nclass VaultController\n{\n    public function index() {}\n    public function show() {}\n}\n";

#[tokio::test(flavor = "current_thread")]
async fn routes_get_their_mount_groups_and_imported_controller() {
    let dir = tempfile::TempDir::new().unwrap();
    for (path, content) in [
        ("artisan", "<?php\n".to_string()),
        (
            "bootstrap/app.php",
            "<?php\nreturn Application::configure(basePath: dirname(__DIR__))\n    ->withRouting(\n        web: __DIR__.'/../routes/web.php',\n        api: __DIR__.'/../routes/api.php',\n    )->create();\n"
                .to_string(),
        ),
        (
            "routes/web.php",
            "<?php\nuse App\\Web\\Controllers\\VaultController;\n\nRoute::middleware('auth')->prefix('vaults')->group(function () {\n    Route::get('{vault}', [VaultController::class, 'show'])->name('vault.show');\n});\n"
                .to_string(),
        ),
        (
            "routes/api.php",
            "<?php\nuse App\\Api\\Controllers\\VaultController;\n\nRoute::apiResource('vaults', VaultController::class)->only('index');\n"
                .to_string(),
        ),
        ("app/Web/Controllers/VaultController.php", VAULT_CONTROLLER.replace("NS", "Web")),
        ("app/Api/Controllers/VaultController.php", VAULT_CONTROLLER.replace("NS", "Api")),
    ] {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let cg = CodeGraph::init_sync(dir.path()).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    cg.close();

    let conn = DatabaseConnection::open(get_database_path(dir.path())).unwrap();
    let db = conn.get_db().unwrap();
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT r.name || ' ' || r.decorators || ' -> ' || t.file_path || '::' || t.name
             FROM nodes r JOIN edges e ON e.source = r.id AND e.kind = 'references'
             JOIN nodes t ON t.id = e.target
             WHERE r.kind = 'route' ORDER BY 1",
        )
        .unwrap();
    let routes: Vec<String> = stmt
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        routes,
        [
            r#"GET /api/vaults ["api"] -> app/Api/Controllers/VaultController.php::index"#,
            r#"GET /vaults/{vault} ["web","auth"] -> app/Web/Controllers/VaultController.php::show"#,
        ]
    );
}
