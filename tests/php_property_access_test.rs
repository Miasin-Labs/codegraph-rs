//! PHP member reads and writes end to end: `$x->p` reads or writes the
//! property its receiver's type declares; on an Eloquent model also an
//! attribute the model lists, documents or defines, a relation, or a
//! column a migration adds to its table. Mass-assignment calls write the
//! attributes their array literal names, else the model. The authenticated
//! user (`Auth::user()`, `auth()->user()`, `$request->user()`) is an
//! instance of the user model.

use std::fs;
use std::path::Path;

use codegraph::db::{DatabaseConnection, get_database_path};
use codegraph::{CodeGraph, IndexOptions};

/// Every `reads`/`writes` edge as `line kind: source -> target`, `[mass]`
/// on a mass assignment.
fn access_edges(root: &Path) -> Vec<String> {
    let conn = DatabaseConnection::open(get_database_path(root)).unwrap();
    let db = conn.get_db().unwrap();
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT e.line || ' ' || e.kind || ': ' || s.name || ' -> ' || t.qualified_name
                    || CASE WHEN json_extract(e.metadata, '$.massAssignment') THEN ' [mass]' ELSE '' END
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

    public function posts()
    {
        return $this->hasMany(Post::class);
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

const MIGRATION: &str = r#"<?php
use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    public function up()
    {
        Schema::create('users', function (Blueprint $table) {
            $table->string('title')->nullable();
        });
    }
};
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
        echo $user?->full_name, $user->posts, $user->title, $user->unknown;
        User::create($request->all());
        $user->update(['is_admin' => false, 'name' => 'x']);
        User::$count++;
        $request->user()->is_admin;
        new User(['name' => $this->owner->name]);
        Auth::user()->is_admin = $typed->user()->is_admin;
        echo auth()->user()?->name;
    }
}
"#;

#[tokio::test(flavor = "current_thread")]
async fn reads_and_writes_reach_properties_and_eloquent_attributes() {
    let dir = tempfile::TempDir::new().unwrap();
    for (path, content) in [
        (
            "composer.json",
            r#"{"require":{"laravel/framework":"^11.0"}}"#,
        ),
        ("app/Models/User.php", USER),
        ("app/Models/Team.php", TEAM),
        ("database/migrations/2014_create_users.php", MIGRATION),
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
            "16 reads: grant -> User::posts",
            "16 reads: grant -> users::title",
            "17 writes: grant -> User [mass]",
            "18 writes: grant -> User::is_admin",
            "18 writes: grant -> User::name",
            "19 reads: getFullNameAttribute -> User::nickname",
            "19 writes: grant -> User::count",
            "21 reads: grant -> Admin::owner",
            "21 reads: grant -> User::name",
            "21 writes: grant -> User::name",
            "22 reads: grant -> User::is_admin",
            "22 writes: grant -> User::is_admin",
            "23 reads: grant -> User::name",
        ]
    );
}
