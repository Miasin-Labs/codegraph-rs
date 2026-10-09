//! Composer packages as dependency graphs: `composer.lock` + `vendor/` are
//! recorded and built into shards, and the project's PHP references that
//! in-project resolution leaves to vendor code resolve into them.

use std::fs;
use std::path::Path;
use std::time::Duration;

use codegraph::db::{DatabaseConnection, get_database_path};
use codegraph::deps::builder::{BuildOptions, build_pending};
use codegraph::deps::locate::SourceRoots;
use codegraph::deps::project::{canonical_root, record_project};
use codegraph::deps::registry::PendingScope;
use codegraph::deps::{DepsHome, Ecosystem, Registry, dependencies_of_in};
use codegraph::resolution::external::{ExternalMode, ExternalOptions, FederationHome};
use codegraph::{CodeGraph, ExternalScope, IndexOptions, OpenOptions};

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

const FRAMEWORK: &[(&str, &str)] = &[
    (
        "composer.json",
        r#"{"name": "acme/framework", "autoload": {"psr-4": {"Acme\\": "src/"}, "files": ["src/helpers.php"]}}"#,
    ),
    (
        "src/helpers.php",
        "<?php\nfunction collect($value = null) { return $value; }\n",
    ),
    (
        "src/Support/Facades/Facade.php",
        "<?php\nnamespace Acme\\Support\\Facades;\n\nabstract class Facade\n{\n    public static function __callStatic($method, $args) {}\n}\n",
    ),
    (
        "src/Support/Facades/Auth.php",
        "<?php\nnamespace Acme\\Support\\Facades;\n\n/**\n * @see \\Acme\\Auth\\AuthManager\n * @see \\Acme\\Auth\\SessionGuard\n */\nclass Auth extends Facade\n{\n}\n",
    ),
    (
        "src/Support/Facades/Mail.php",
        "<?php\nnamespace Acme\\Support\\Facades;\n\n/**\n * @see \\Acme\\Mail\\MailManager\n * @see \\Acme\\Support\\Testing\\Fakes\\MailFake\n */\nclass Mail extends Facade\n{\n}\n",
    ),
    (
        "src/Auth/AuthManager.php",
        "<?php\nnamespace Acme\\Auth;\n\n/**\n * @mixin \\Acme\\Contracts\\StatefulGuard\n */\nclass AuthManager\n{\n    public function guard() {}\n\n    public function __call($method, $args) {}\n}\n",
    ),
    (
        "src/Contracts/StatefulGuard.php",
        "<?php\nnamespace Acme\\Contracts;\n\ninterface StatefulGuard\n{\n    public function login($user);\n}\n",
    ),
    (
        "src/Auth/SessionGuard.php",
        "<?php\nnamespace Acme\\Auth;\n\nuse Acme\\Contracts\\StatefulGuard;\n\nclass SessionGuard implements StatefulGuard\n{\n    public function login($user) {}\n}\n",
    ),
    (
        "src/Mail/MailManager.php",
        "<?php\nnamespace Acme\\Mail;\n\n/**\n * @mixin \\Acme\\Mail\\Mailer\n */\nclass MailManager\n{\n    public function __call($method, $args) {}\n}\n",
    ),
    (
        "src/Mail/Mailer.php",
        "<?php\nnamespace Acme\\Mail;\n\nclass Mailer\n{\n    public function to($users) {}\n}\n",
    ),
    (
        "src/Support/Testing/Fakes/MailFake.php",
        "<?php\nnamespace Acme\\Support\\Testing\\Fakes;\n\nclass MailFake\n{\n    public function to($users) {}\n}\n",
    ),
    (
        "src/Support/Arr.php",
        "<?php\nnamespace Acme\\Support;\n\nclass Arr\n{\n    public static function get($array, $key) {}\n}\n",
    ),
    (
        "src/Database/Concerns/HasRelationships.php",
        "<?php\nnamespace Acme\\Database\\Concerns;\n\ntrait HasRelationships\n{\n    public function belongsTo($related) {}\n}\n",
    ),
    (
        "src/Database/Model.php",
        "<?php\nnamespace Acme\\Database;\n\nuse Acme\\Database\\Concerns\\HasRelationships;\n\nabstract class Model\n{\n    use HasRelationships;\n}\n",
    ),
    (
        "src/Bus/Dispatchable.php",
        "<?php\nnamespace Acme\\Bus;\n\ntrait Dispatchable\n{\n    public static function dispatch(...$args) {}\n}\n",
    ),
    (
        "src/Testing/TestCase.php",
        "<?php\nnamespace Acme\\Testing;\n\nuse Legacy\\Framework\\TestCase as BaseTestCase;\n\nabstract class TestCase extends BaseTestCase\n{\n}\n",
    ),
    ("tests/ArrTest.php", "<?php\nclass ArrTest {}\n"),
];

/// A package autoloaded by `classmap` (no namespace prefix to go by).
const LEGACY: &[(&str, &str)] = &[
    (
        "composer.json",
        r#"{"name": "acme/legacy", "autoload": {"classmap": ["lib/"], "files": ["lib/functions.php"]}}"#,
    ),
    (
        "lib/functions.php",
        "<?php\nnamespace Safe;\n\nfunction preg_match($pattern, $subject) {}\n",
    ),
    (
        "lib/TestCase.php",
        "<?php\nnamespace Legacy\\Framework;\n\nclass TestCase\n{\n    public function assertSame($expected, $actual) {}\n}\n",
    ),
];

/// Transitive packages: one the app imports from (built as direct), one
/// holding an ancestor of an imported class (direct too), one it never
/// reaches.
const FORMS: &[(&str, &str)] = &[
    (
        "composer.json",
        r#"{"name": "acme/forms", "autoload": {"psr-4": {"Acme\\Forms\\": "src/"}}}"#,
    ),
    (
        "src/TextInput.php",
        "<?php\nnamespace Acme\\Forms;\n\nclass TextInput extends Field\n{\n    public static function make($name) {}\n}\n",
    ),
    (
        "src/Field.php",
        "<?php\nnamespace Acme\\Forms;\n\nuse Kit\\Support\\Component;\n\nabstract class Field extends Component\n{\n}\n",
    ),
];

const KIT: &[(&str, &str)] = &[
    (
        "composer.json",
        r#"{"name": "kit/support", "autoload": {"psr-4": {"Kit\\Support\\": "src"}}}"#,
    ),
    (
        "src/Component.php",
        "<?php\nnamespace Kit\\Support;\n\nabstract class Component\n{\n    public static function configure() {}\n}\n",
    ),
];

const UNUSED: &[(&str, &str)] = &[(
    "composer.json",
    r#"{"name": "acme/unused", "autoload": {"psr-4": {"Acme\\Unused\\": "src/"}}}"#,
)];

const APP: &[(&str, &str)] = &[
    (
        "composer.json",
        r#"{"require": {"php": "^8.1", "acme/framework": "^1.0"}, "require-dev": {"acme/legacy": "^2.0"}}"#,
    ),
    (
        "composer.lock",
        r#"{"packages": [
            {"name": "acme/framework", "version": "v1.0.0", "dist": {"type": "zip", "url": "https://a"}},
            {"name": "acme/forms", "version": "1.0.0", "dist": {"type": "zip", "url": "https://c"}},
            {"name": "kit/support", "version": "1.0.0", "dist": {"type": "zip", "url": "https://e"}},
            {"name": "acme/unused", "version": "1.0.0", "dist": {"type": "zip", "url": "https://d"}}
        ], "packages-dev": [
            {"name": "acme/legacy", "version": "2.0.0", "dist": {"type": "zip", "url": "https://b"}}
        ]}"#,
    ),
    (
        "vendor/composer/installed.json",
        r#"{"packages": [
            {"name": "acme/framework", "version": "v1.0.0"},
            {"name": "acme/forms", "version": "1.0.0"},
            {"name": "kit/support", "version": "1.0.0"},
            {"name": "acme/unused", "version": "1.0.0"},
            {"name": "acme/legacy", "version": "2.1.0"}
        ]}"#,
    ),
    (
        "app/Models/User.php",
        "<?php\nnamespace App\\Models;\n\nuse Acme\\Database\\Model;\n\nclass User extends Model\n{\n    public function team()\n    {\n        return $this->belongsTo(Team::class);\n    }\n}\n",
    ),
    (
        "app/Jobs/SendMail.php",
        "<?php\nnamespace App\\Jobs;\n\nuse Acme\\Bus\\Dispatchable;\n\nclass SendMail\n{\n    use Dispatchable;\n}\n",
    ),
    (
        "app/Http/Controller.php",
        "<?php\nnamespace App\\Http;\n\nuse Acme\\Support\\Arr;\nuse Acme\\Support\\Facades\\Auth;\nuse Acme\\Support\\Facades\\Mail;\nuse Acme\\Forms\\TextInput;\nuse App\\Jobs\\SendMail;\n\nclass Controller\n{\n    public function go($user)\n    {\n        Auth::login($user);\n        Mail::to($user);\n        Arr::get([], 'a');\n        Arr::missing();\n        TextInput::make('name');\n        TextInput::configure();\n        SendMail::dispatch();\n        collect([1]);\n        $this->collect();\n    }\n}\n",
    ),
    (
        "tests/ExampleTest.php",
        "<?php\nnamespace Tests;\n\nuse Acme\\Testing\\TestCase;\n\nclass ExampleTest extends TestCase\n{\n    public function test_it()\n    {\n        $this->assertSame(1, 1);\n    }\n}\n",
    ),
    (
        "app/Text.php",
        "<?php\nnamespace App;\n\nuse function Safe\\preg_match;\n\nfunction safe_match($text)\n{\n    return preg_match('/a/', $text);\n}\n",
    ),
    (
        "routes/notify.php",
        "<?php\n\nfunction notify($user)\n{\n    Mailer::to($user);\n}\n",
    ),
    // A project's model layer: a global alias, as Laravel's AliasLoader
    // registers them.
    (
        ".codegraph/models/php-app.tsv",
        "alias\t\tMailer\t0\t\t-\t-\t-\tAcme\\Support\\Facades\\Mail\t-\n",
    ),
    (
        "app/Builtin.php",
        "<?php\nnamespace App\\Other;\n\nfunction builtin_match($text)\n{\n    return preg_match('/a/', $text);\n}\n",
    ),
];

#[tokio::test(flavor = "multi_thread")]
async fn php_references_resolve_into_composer_package_shards() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let app = root.join("app");
    let home = DepsHome::at(root.join("cghome/deps"));
    for (path, text) in APP {
        write(&app.join(path), text);
    }
    for (package, files) in [
        ("acme/framework", FRAMEWORK),
        ("acme/legacy", LEGACY),
        ("acme/forms", FORMS),
        ("kit/support", KIT),
        ("acme/unused", UNUSED),
    ] {
        for (path, text) in files {
            write(&app.join("vendor").join(package).join(path), text);
        }
    }

    let cg = CodeGraph::init_sync(&app).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    cg.close();
    home.ensure().unwrap();
    let mut registry = Registry::open(&home.registry_path()).unwrap();
    record_project(&mut registry, &app, &SourceRoots::new(None, None), false, 1).unwrap();
    let recorded: Vec<(String, Option<bool>)> = dependencies_of_in(&home, &app)
        .unwrap()
        .into_iter()
        .filter(|dep| dep.key.ecosystem == Ecosystem::Composer)
        .map(|dep| (dep.key.to_string(), dep.direct))
        .collect();
    // `vendor/` lags the lock for acme/legacy: the installed code is keyed.
    // acme/forms is transitive but imported, kit/support holds an ancestor
    // of an imported class: both direct, so built below.
    for expected in [
        ("composer:acme/framework@v1.0.0", Some(true)),
        ("composer:acme/legacy@2.1.0", Some(true)),
        ("composer:acme/forms@1.0.0", Some(true)),
        ("composer:kit/support@1.0.0", Some(true)),
        ("composer:acme/unused@1.0.0", Some(false)),
    ] {
        assert!(
            recorded.contains(&(expected.0.to_string(), expected.1)),
            "{expected:?} not in {recorded:?}"
        );
    }
    build_pending(
        &home,
        &registry,
        PendingScope::Project(&canonical_root(&app)),
        &BuildOptions {
            direct_only: true,
            ..BuildOptions::default()
        },
        &mut |_| {},
    )
    .await
    .unwrap();

    let cg = CodeGraph::open(&app, &OpenOptions::default()).unwrap();
    let report = cg
        .resolve_external(
            ExternalScope::AllUnresolved,
            &ExternalOptions {
                mode: ExternalMode::Full,
                budget: Duration::from_secs(60),
                max_open: 4,
                home: FederationHome::at(&root.join("cghome")),
                reach: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
    cg.close();
    assert!(
        report.complete && report.dependency_graphs == 4,
        "{report:#?}"
    );

    let conn = DatabaseConnection::open(get_database_path(&app)).unwrap();
    let db = conn.get_db().unwrap();
    let edges: Vec<String> = db
        .conn()
        .prepare(
            "SELECT s.name, e.reference_name, e.target_qualified_name, e.resolved_by, e.kind
             FROM external_edges e JOIN nodes s ON s.id = e.source ORDER BY 1, 2",
        )
        .unwrap()
        .query_map([], |row| {
            Ok(format!(
                "{} {} -> {} ({}, {})",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for expected in [
        // Facades: `__callStatic` to the `@see` classes, a class's method
        // before an interface's, the real class before a test double.
        "go Auth::login -> SessionGuard::login (forwarded, calls)",
        "go Mail::to -> Mailer::to (forwarded, calls)",
        "notify Mailer::to -> Mailer::to (forwarded, calls)",
        "go Arr::get -> Arr::get (qualified-name, calls)",
        "go TextInput::make -> TextInput::make (qualified-name, calls)",
        "go TextInput::configure -> Component::configure (qualified-name, calls)",
        // A vendor trait of a project class; a vendor ancestor's trait.
        "go SendMail::dispatch -> Dispatchable::dispatch (inherited, calls)",
        "team belongsTo -> HasRelationships::belongsTo (inherited, calls)",
        // Across packages, into a classmap-autoloaded one.
        "test_it assertSame -> TestCase::assertSame (inherited, calls)",
        "go collect -> collect (function, calls)",
        // PHP's function name rules: `use function Safe\preg_match`.
        "safe_match preg_match -> preg_match (function, calls)",
        "User Model -> Model (qualified-name, extends)",
    ] {
        assert!(
            edges.iter().any(|edge| edge == expected),
            "missing {expected}:\n{edges:#?}"
        );
    }
    // `$this->collect()` on a class with no vendor ancestor is not the
    // helper function; an undeclared static stays unresolved.
    assert_eq!(
        edges
            .iter()
            .filter(|edge| edge.contains(" collect "))
            .count(),
        1,
        "{edges:#?}"
    );
    assert!(
        !edges.iter().any(|edge| edge.contains("Arr::missing")),
        "{edges:#?}"
    );
}
