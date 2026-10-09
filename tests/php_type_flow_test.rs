//! PHP instance calls end to end: a call runs the method of its receiver's
//! type, followed through declared types, assignments and chains; in a
//! Laravel app, Eloquent calls on a typed query, relation or record are
//! edges to the model that say which method ran over what.

use std::fs;
use std::path::Path;

use codegraph::db::{DatabaseConnection, get_database_path};
use codegraph::{CodeGraph, IndexOptions};

/// Every `calls` edge as `line: source -> target [resolvedBy method/scope
/// (scopes)]`. Calls of one chain share its start, so a chain keeps one
/// edge per target: the outermost call's.
fn call_edges(root: &Path) -> Vec<String> {
    let conn = DatabaseConnection::open(get_database_path(root)).unwrap();
    let db = conn.get_db().unwrap();
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT e.line || ': ' || s.qualified_name || ' -> ' || t.qualified_name || ' ['
                    || coalesce(json_extract(e.metadata, '$.resolvedBy'), '')
                    || coalesce(' ' || json_extract(e.metadata, '$.eloquentMethod')
                        || '/' || json_extract(e.metadata, '$.eloquentScope'), '')
                    || coalesce(' ' || json_extract(e.metadata, '$.eloquentScopes'), '') || ']'
             FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
             WHERE e.kind = 'calls' ORDER BY e.line, 1",
        )
        .unwrap();
    stmt.query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

async fn index_project(files: &[(&str, &str)]) -> Vec<String> {
    let dir = tempfile::TempDir::new().unwrap();
    for (path, content) in files {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let cg = CodeGraph::init_sync(dir.path()).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    cg.close();
    call_edges(dir.path())
}

const CONTACT: &str = r#"<?php
namespace App\Models;

use Illuminate\Database\Eloquent\Model;

class Contact extends Model
{
    public function tasks()
    {
        return $this->hasMany(Task::class)->latest();
    }

    public function scopeActive($query)
    {
        return $query->where('active', true);
    }
}
"#;

const TASK: &str = r#"<?php
namespace App\Models;

use Illuminate\Database\Eloquent\Model;

class Task extends Model
{
    public function complete(): static { return $this; }
}
"#;

#[tokio::test(flavor = "current_thread")]
async fn eloquent_calls_say_what_they_run_over() {
    let edges = index_project(&[
        ("artisan", "<?php\n"),
        ("app/Models/Contact.php", CONTACT),
        ("app/Models/Task.php", TASK),
        (
            "app/Services/BaseService.php",
            "<?php\nnamespace App\\Services;\n\nuse App\\Models\\Contact;\n\nabstract class BaseService\n{\n    public ?Contact $contact = null;\n}\n",
        ),
        (
            "app/Services/ToggleTask.php",
            r#"<?php
namespace App\Services;

use App\Models\Contact;

class ToggleTask extends BaseService
{
    public function execute(int $id)
    {
        $task = $this->contact->tasks()->findOrFail($id);
        $task?->save();
        Contact::query()->findOrFail($id);
        Contact::active()->where('x', 1)->first();
        $query = Contact::query();
        $query->active();
        $query->find($id);
        foreach ($this->contact->tasks as $each) {
            $each->complete();
        }
    }
}
"#,
        ),
    ])
    .await;

    assert_eq!(
        edges,
        [
            "10: ToggleTask::execute -> Contact::tasks [instance-method]",
            "10: ToggleTask::execute -> Task [framework findOrFail/relation]",
            "11: ToggleTask::execute -> Task [framework save/record]",
            "12: ToggleTask::execute -> Contact [framework findOrFail/model]",
            "13: ToggleTask::execute -> Contact [framework first/local-scope [\"active\"]]",
            "13: ToggleTask::execute -> Contact::scopeActive [framework active/local-scope [\"active\"]]",
            "14: ToggleTask::execute -> Contact [framework query/model]",
            "15: Contact::scopeActive -> Contact [framework where/model]",
            "15: ToggleTask::execute -> Contact::scopeActive [framework active/local-scope [\"active\"]]",
            "16: ToggleTask::execute -> Contact [framework find/local-scope [\"active\"]]",
            "18: ToggleTask::execute -> Task::complete [instance-method]",
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_typed_receiver_runs_its_own_class_method_and_nothing_else() {
    let edges = index_project(&[
        (
            "src/Mailer.php",
            "<?php\nnamespace App;\n\nclass Mailer extends \\Vendor\\Transport\n{\n    public function send() { return 1; }\n}\n",
        ),
        (
            "src/Queue.php",
            "<?php\nnamespace App;\n\nclass Queue\n{\n    public function send() { return 2; }\n    public function flush() { return 2; }\n}\n",
        ),
        (
            "src/Notifier.php",
            r#"<?php
namespace App;

class Notifier
{
    public function __construct(private Mailer $mailer) {}

    public function notify($unknown)
    {
        $this->mailer->send();
        $this->mailer->flush();
        /** @var Queue $queue */
        $queue = make();
        $queue->send();
        (new Mailer)->send();
        $unknown->flush();
    }
}
"#,
        ),
    ])
    .await;

    assert_eq!(
        edges,
        [
            "10: Notifier::notify -> Mailer::send [instance-method]",
            "14: Notifier::notify -> Queue::send [instance-method]",
            "15: Notifier::notify -> Mailer::send [instance-method]",
        ]
    );
}
