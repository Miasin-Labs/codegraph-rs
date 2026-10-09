//! Python `super().m()` end to end: the call runs `m` of a base class in
//! the project (through the bases' own bases), never the caller's own `m`;
//! a base outside the project leaves it unresolved.

use std::fs;

use codegraph::db::{DatabaseConnection, get_database_path};
use codegraph::{CodeGraph, IndexOptions};

const BASE: &str = "class Root:\n    def close(self):\n        pass\n\n\nclass Base(Root):\n    def __init__(self, x):\n        self.x = x\n";

const CHILD: &str = "from pkg.base import Base as Parent\n\n\nclass Child(Parent):\n    def __init__(self, x):\n        super().__init__(x)\n\n    def close(self):\n        super().close()\n\n\nclass Plain(dict):\n    def __init__(self):\n        super().__init__()\n";

#[tokio::test(flavor = "current_thread")]
async fn super_calls_run_a_base_method() {
    let dir = tempfile::TempDir::new().unwrap();
    for (path, content) in [
        ("pkg/__init__.py", ""),
        ("pkg/base.py", BASE),
        ("pkg/child.py", CHILD),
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
    let edges: Vec<String> = db
        .conn()
        .prepare(
            "SELECT s.qualified_name || ' -> ' || t.qualified_name
             FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
             WHERE e.kind = 'calls' ORDER BY 1",
        )
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        edges,
        [
            "Child::__init__ -> Base::__init__",
            "Child::close -> Root::close"
        ]
    );
}
