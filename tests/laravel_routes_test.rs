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

/// What Laravel adds around a controller action ends up in the route's
/// decorators: the controller's middleware (constructor `middleware()` with
/// `only`/`except`, `authorizeResource`, `HasMiddleware`), a FormRequest
/// whose `authorize()` checks something, and the parameters it binds to a
/// record loaded from the whole table.
#[tokio::test(flavor = "current_thread")]
async fn routes_get_their_controllers_middleware_requests_and_bindings() {
    let model = |name: &str, body: &str| {
        format!(
            "<?php\nnamespace App\\Models;\n\nuse Illuminate\\Database\\Eloquent\\Model;\n\nclass {name} extends Model\n{{\n{body}}}\n"
        )
    };
    let request = |name: &str, authorize: &str| {
        format!(
            "<?php\nnamespace App\\Http\\Requests;\n\nuse Illuminate\\Foundation\\Http\\FormRequest;\n\nclass {name} extends FormRequest\n{{\n    public function authorize(): bool\n    {{\n        {authorize}\n    }}\n}}\n"
        )
    };
    let dir = tempfile::TempDir::new().unwrap();
    for (path, content) in [
        ("artisan", "<?php\n".to_string()),
        (
            "routes/web.php",
            "<?php\nuse App\\Http\\Controllers\\NoteController;\nuse App\\Http\\Controllers\\PostController;\nuse App\\Http\\Controllers\\TagController;\n\n\
Route::get('/posts/{post}', [PostController::class, 'show']);\n\
Route::get('/posts/{post}/edit', [PostController::class, 'edit']);\n\
Route::put('/posts/{post}', [PostController::class, 'update']);\n\
Route::get('/users/{user}/notes/{note}', [NoteController::class, 'show'])->scopeBindings();\n\
Route::get('/users/{user}/notes/{note:slug}/raw', [NoteController::class, 'raw']);\n\
Route::get('/notes/{note}/pinned', [NoteController::class, 'pinned']);\n\
Route::get('/tags/{tag}', [TagController::class, 'show']);\n\
Route::get('/tags/{tag}/posts/{blog_post}', [TagController::class, 'post']);\n"
                .to_string(),
        ),
        (
            "app/Http/Controllers/PostController.php",
            "<?php\nnamespace App\\Http\\Controllers;\n\nuse App\\Http\\Requests\\EditPostRequest;\nuse App\\Http\\Requests\\UpdatePostRequest;\nuse App\\Models\\Post;\n\nclass PostController extends Controller\n{\n    public function __construct()\n    {\n        $this->middleware('auth');\n        $this->middleware('verified')->except('show');\n        $this->authorizeResource(Post::class);\n    }\n\n    public function show(Post $post) {}\n    public function edit(EditPostRequest $request, Post $post) {}\n    public function update(UpdatePostRequest $request, Post $post) {}\n}\n"
                .to_string(),
        ),
        (
            "app/Http/Controllers/NoteController.php",
            "<?php\nnamespace App\\Http\\Controllers;\n\nuse App\\Models\\Note;\nuse Illuminate\\Routing\\Controllers\\HasMiddleware;\nuse Illuminate\\Routing\\Controllers\\Middleware;\n\nclass NoteController implements HasMiddleware\n{\n    public static function middleware(): array\n    {\n        return ['auth', new Middleware('can:view,note', only: ['pinned']), function ($request, $next) { return $next($request); }];\n    }\n\n    public function show(Note $note) {}\n    public function raw(Note $note) {}\n    public function pinned(Note $note) {}\n}\n"
                .to_string(),
        ),
        (
            "app/Http/Controllers/TagController.php",
            "<?php\nnamespace App\\Http\\Controllers;\n\nuse App\\Models\\Post;\nuse App\\Models\\Tag;\n\nclass TagController\n{\n    public function show(Tag $tag) {}\n    public function post(Tag $tag, Post $blogPost) {}\n}\n"
                .to_string(),
        ),
        ("app/Models/Post.php", model("Post", "")),
        ("app/Models/Note.php", model("Note", "")),
        (
            "app/Models/Tag.php",
            model(
                "Tag",
                "    public function resolveRouteBinding($value, $field = null)\n    {\n        return $this->where('team_id', auth()->user()->team_id)->findOrFail($value);\n    }\n",
            ),
        ),
        ("app/Http/Requests/EditPostRequest.php", request("EditPostRequest", "return (bool) $this->user();")),
        (
            "app/Http/Requests/UpdatePostRequest.php",
            request("UpdatePostRequest", "return $this->user()->is_editor;"),
        ),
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
            "SELECT name || ' ' || coalesce(decorators, '[]') FROM nodes
             WHERE kind = 'route' ORDER BY start_line",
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
            r#"GET /posts/{post} ["auth","can:view,post","bind:$post"]"#,
            r#"GET /posts/{post}/edit ["auth","verified","can:update,post","bind:$post"]"#,
            r#"PUT /posts/{post} ["auth","verified","can:update,post","authorize:UpdatePostRequest","bind:$post"]"#,
            r#"GET /users/{user}/notes/{note} ["auth"]"#,
            r#"GET /users/{user}/notes/{note:slug}/raw ["auth"]"#,
            r#"GET /notes/{note}/pinned ["auth","can:view,note","bind:$note"]"#,
            "GET /tags/{tag} []",
            r#"GET /tags/{tag}/posts/{blog_post} ["bind:$blogPost"]"#,
        ]
    );
}
