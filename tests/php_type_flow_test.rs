//! PHP instance calls end to end: a call runs the method of its receiver's
//! type, followed through declared types, assignments, `foreach` over a
//! list type, and chains.

use std::fs;
use std::path::Path;

use codegraph::db::{DatabaseConnection, get_database_path};
use codegraph::{CodeGraph, IndexOptions};

/// Every `calls` edge as `line: source -> target [resolvedBy]`.
/// Calls of one chain share its start, so a chain keeps one edge per
/// target: the outermost call's.
fn call_edges(root: &Path) -> Vec<String> {
    let conn = DatabaseConnection::open(get_database_path(root)).unwrap();
    let db = conn.get_db().unwrap();
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT e.line || ': ' || s.qualified_name || ' -> ' || t.qualified_name || ' ['
                    || coalesce(json_extract(e.metadata, '$.resolvedBy'), '') || ']'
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

    /** @param Queue[] $queues */
    public function drain(array $queues)
    {
        foreach ($queues as $queue) {
            $queue->flush();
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
            "10: Notifier::notify -> Mailer::send [instance-method]",
            "14: Notifier::notify -> Queue::send [instance-method]",
            "15: Notifier::notify -> Mailer::send [instance-method]",
            "23: Notifier::drain -> Queue::flush [instance-method]",
        ]
    );
}
