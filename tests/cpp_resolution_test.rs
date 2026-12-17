//! End-to-end C++ resolution: index a small project, read the edges back from SQLite.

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

const HEADER: &str = r#"namespace app {
namespace sandbox {
#if defined(ENABLED)
inline void check() { }
#else
inline void check() {}
#endif
}
enum Mode { Fast, Slow };
struct Node {
    explicit Node(int k) : Kind(k) {}
    virtual ~Node();
    virtual void output(int flags) const = 0;
    int Kind;
};
struct Leaf : public Node {
    Leaf() : Node(1), Count(0) {}
    void output(int flags) const override;
    int Count;
};
struct Guard {
    Guard(int v);
    ~Guard();
};
}
"#;

const SOURCE: &str = r#"#include "app.h"
namespace app {
void Leaf::output(int flags) const {
    Guard g(flags);
    int i = 0;
    if (i < flags) { sandbox::check(); }
    Mode m = Mode(flags);
}
}
"#;

#[tokio::test(flavor = "current_thread")]
async fn cpp_constructions_operators_alternatives_and_overrides_resolve() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    write(&root.join("include/app.h"), HEADER);
    write(&root.join("src/app.cpp"), SOURCE);
    let cg = CodeGraph::init_sync(root).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    cg.close();

    let edges = strings(
        root,
        "SELECT e.kind || ' ' || s.qualified_name || ' -> ' || t.qualified_name
         FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
         WHERE e.kind IN ('calls', 'instantiates') ORDER BY 1",
    );
    for wanted in [
        // A base initializer constructs the base; `Count(0)` is a member and names nothing.
        "instantiates app::Leaf::Leaf -> app::Node",
        // `Guard g(flags);` constructs it, and its end of scope runs `~Guard`.
        "instantiates app::Leaf::output -> app::Guard",
        "calls app::Leaf::output -> app::Guard::~Guard",
        // One function written under `#if`/`#else`, reached through its namespace.
        "calls app::Leaf::output -> app::sandbox::check",
        // The override hangs off the pure virtual declaration.
        "calls app::Node::output -> app::Leaf::output",
    ] {
        assert!(
            edges.iter().any(|e| e == wanted),
            "missing {wanted}: {edges:#?}"
        );
    }
    for unwanted in ["app::Mode", "app::Leaf::Count", "app::Node::Kind"] {
        assert!(
            !edges.iter().any(|e| e.ends_with(&format!("-> {unwanted}"))),
            "unexpected edge to {unwanted}: {edges:#?}"
        );
    }
    // `i < flags` on ints is a built-in operator: no unresolved row stays behind.
    let left = strings(
        root,
        "SELECT reference_name FROM unresolved_refs WHERE reference_name LIKE '%operator%'
            OR reference_name IN ('Count', 'Kind', '~int')",
    );
    assert!(left.is_empty(), "{left:?}");
}

const LEXER_H: &str = r#"#define LLVM_GSL_POINTER
namespace llvm {
struct Base {
    int back() const;
    static int ieee();
};
template <typename T> class LLVM_GSL_POINTER [[nodiscard]] Vec : public Base {
public:
    int size() const;
};
struct Float : public Base {};
}
"#;

const LEXER_CPP: &str = r#"#include "lexer.h"
namespace llvm {
int lex(Vec<int> &Toks) {
#define CASE(N) case N: return Toks.size();
    auto twice = [&](int x) { return Toks.back() + x; };
    switch (Toks.size()) {
    CASE(1)
    }
    return twice(2) + Float::ieee();
}
}
"#;

#[tokio::test(flavor = "current_thread")]
async fn cpp_attributed_classes_inherited_methods_and_body_locals_resolve() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    write(&root.join("include/lexer.h"), LEXER_H);
    write(&root.join("src/lexer.cpp"), LEXER_CPP);
    let cg = CodeGraph::init_sync(root).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    cg.close();

    let edges = strings(
        root,
        "SELECT e.kind || ' ' || s.qualified_name || ' -> ' || t.qualified_name
         FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
         WHERE e.kind = 'calls' ORDER BY 1",
    );
    for wanted in [
        // `class MACRO [[attr]] Vec` is still the class `Vec`.
        "calls llvm::lex -> llvm::Vec::size",
        // A method the receiver's class inherits.
        "calls llvm::lex::twice -> llvm::Base::back",
        // A named lambda is a function its holder calls.
        "calls llvm::lex -> llvm::lex::twice",
        // A static method through a derived class.
        "calls llvm::lex -> llvm::Base::ieee",
        // A `#define` in a body is a macro.
        "calls llvm::lex -> llvm::lex::CASE",
    ] {
        assert!(
            edges.iter().any(|e| e == wanted),
            "missing {wanted}: {edges:#?}"
        );
    }
}
