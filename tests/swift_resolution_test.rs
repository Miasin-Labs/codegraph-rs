//! End-to-end Swift resolution: index a small package, read the edges back from SQLite.

use std::fs;
use std::path::Path;

use codegraph::db::{DatabaseConnection, get_database_path};
use codegraph::{CodeGraph, IndexOptions};

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn strings(root: &Path, sql: &str) -> Vec<String> {
    let conn = DatabaseConnection::open(get_database_path(root)).unwrap();
    let db = conn.get_db().unwrap();
    let mut stmt = db.conn().prepare(sql).unwrap();
    stmt.query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

const SOURCE: &str = r#"struct Token {
    static func isKindOf(_ raw: Int) -> Bool { raw > 0 }
}

extension Token {
    init?(_ raw: Int) {
        guard Self.isKindOf(raw) else { return nil }
        self.init(checked: raw)
    }
    init(checked: Int) {}
    func run() {
        defer { finish() }
#if _runtime(_ObjC)
        finish()
#endif
    }
    func finish() {}
}

struct Exit {
    let code: Int
}

struct Clean {
    let base: Int
    static func message() -> Clean {
        self.init(base: 1)
    }
}
"#;

#[tokio::test(flavor = "current_thread")]
async fn swift_self_type_calls_and_initializers_resolve_on_their_own_type() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    write(&root.join("Sources/App/Token.swift"), SOURCE);
    write(
        &root.join("Sources/App/Telemetry.swift"),
        "final class Telemetry {\n    func log(_ event: String) {}\n}\n\
         enum T {\n    static func log(_ event: String) {}\n}\n",
    );
    write(
        &root.join("Sources/App/Ambient.swift"),
        "enum Ambient {\n    static func rest() { T.log(\"rest\") }\n}\n",
    );
    let cg = CodeGraph::init_sync(root).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    cg.close();

    let edges = strings(
        root,
        "SELECT s.qualified_name || ' -> ' || t.qualified_name || ' ' || t.signature
         FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
         WHERE e.kind = 'calls' ORDER BY 1",
    );
    assert!(
        edges.contains(&"Token::init -> Token::isKindOf (_ raw: Int) -> Bool".to_string()),
        "{edges:#?}"
    );
    // `self.init(checked:)` runs the initializer its label names, not the first `init`.
    assert!(
        edges.contains(&"Token::init -> Token::init (checked: Int)".to_string()),
        "{edges:#?}"
    );
    assert!(
        !edges.contains(&"Token::init -> Token::init ?(_ raw: Int)".to_string()),
        "{edges:#?}"
    );
    // `defer { .. }` and `#if _runtime(..)` parse as calls; they name nothing.
    let junk = strings(
        root,
        "SELECT reference_name FROM unresolved_refs WHERE reference_name IN ('defer', 'unsafe')
            OR reference_name LIKE '#%'",
    );
    assert!(junk.is_empty(), "{junk:?}");
    // An enum used as a namespace, in another file, beside another type's `log`.
    assert!(
        edges
            .iter()
            .any(|e| e.starts_with("Ambient::rest -> T::log ")),
        "{edges:#?}"
    );
    // `Clean`'s memberwise initializer is synthesized: no `init` of another type runs.
    assert!(
        !edges.iter().any(|e| e.starts_with("Clean::message ->")),
        "{edges:#?}"
    );
}
