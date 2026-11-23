//! PHP member reads and writes end to end: `$x->p` and `X::$p` read or
//! write the property the receiver's type declares, Eloquent attributes
//! (`$fillable`, `$casts`, `@property`, accessors) included. The
//! authenticated user (`Auth::user()`, `auth()->user()`,
//! `$request->user()`) is an instance of the user model.

use std::fs;
use std::path::Path;

use codegraph::db::{DatabaseConnection, get_database_path};
use codegraph::{CodeGraph, IndexOptions};

/// Every `reads`/`writes` edge as `line kind: source -> target`.
fn access_edges(root: &Path) -> Vec<String> {
    let conn = DatabaseConnection::open(get_database_path(root)).unwrap();
    let db = conn.get_db().unwrap();
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT e.line || ' ' || e.kind || ': ' || s.name || ' -> ' || t.qualified_name
             FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
             WHERE e.kind IN ('reads', 'writes') ORDER BY e.line, 1",
        )
        .unwrap();
    stmt.query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

const USER: &str = r#"<?php
namespace App\Models;

use Illuminate\Database\Eloquent\Casts\Attribute;
use Illuminate\Foundation\Auth\User as Authenticatable;

/**
 * @property string $nickname
 */
class User extends Authenticatable
{
    protected $fillable = ['name', 'is_admin'];
    protected $casts = ['is_admin' => 'boolean'];
    public static $count = 0;
    public ?Team $team = null;

    public function getFullNameAttribute()
    {
        return $this->nickname;
    }
}
"#;

const TEAM: &str = r#"<?php
namespace App\Models;

class Team
{
    public string $label = '';
}
"#;

const ADMIN: &str = r#"<?php
namespace App\Services;

use App\Models\User;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\Auth;

class Admin
{
    public function __construct(private User $owner) {}

    public function grant(User $user, $request, Request $typed): void
    {
        $user->is_admin = true;
        $user->team->label .= '!';
        echo $user?->full_name, $user->unknown;
        User::$count++;
        $request->user()->is_admin;
        echo $this->owner->name;
        Auth::user()->is_admin = $typed->user()->is_admin;
        echo auth()->user()?->name;
    }
}
"#;

#[tokio::test(flavor = "current_thread")]
async fn reads_and_writes_reach_declared_properties_and_attributes() {
    let dir = tempfile::TempDir::new().unwrap();
    for (path, content) in [
        (
            "composer.json",
            r#"{"require":{"laravel/framework":"^11.0"}}"#,
        ),
        ("app/Models/User.php", USER),
        ("app/Models/Team.php", TEAM),
        ("app/Services/Admin.php", ADMIN),
    ] {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let cg = CodeGraph::init_sync(dir.path()).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    cg.close();
    assert_eq!(
        access_edges(dir.path()),
        [
            "14 writes: grant -> User::is_admin",
            "15 reads: grant -> User::team",
            "15 writes: grant -> Team::label",
            "16 reads: grant -> User::full_name",
            "17 writes: grant -> User::count",
            "19 reads: getFullNameAttribute -> User::nickname",
            "19 reads: grant -> Admin::owner",
            "19 reads: grant -> User::name",
            "20 reads: grant -> User::is_admin",
            "20 writes: grant -> User::is_admin",
            "21 reads: grant -> User::name",
        ]
    );
}
