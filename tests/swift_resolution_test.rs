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

/// Receivers seen in a SwiftUI app (HayLearn, 2026-12-17), where a same-named project method won
/// whatever the receiver: singletons, framework types, a property's declared type, `super`.
const RECEIVERS: &str = r#"import AVFoundation
import SwiftUI

final class Speaker {
    static let shared = Speaker()
    private var player: AVAudioPlayer?
    func play(_ clip: String) { start(clip) }
    func start(_ clip: String) { if player?.play() == true {} }
    func stop() {}
    func url(_ clip: String) -> URL? { Bundle.module.url(forResource: clip, withExtension: "m4a") }
}

final class Juice {
    static let shared = Juice()
    func play(_ name: String) { _ = Speaker.shared.url(name) }
    func correct(combo: Int) {}
}

enum Sound {
    static func correct(combo: Int = 1) { Juice.shared.correct(combo: combo) }
}

struct StoryView {
    func play(_ i: Int) { Speaker.shared.play("x") }
    func stop() { Speaker.shared.stop() }
    func quiet() { Speaker.shared.play(volume: 1) }
}

final class Recorder {
    private var recorder: AVAudioRecorder?
    func stop() { recorder?.stop(); recorder = nil }
}

final class Settings {
    func set(_ value: String) { UserDefaults.standard.set(value, forKey: "k") }
}

final class Alarms {
    func schedule(_ id: UUID) async throws { _ = try await AlarmManager.shared.schedule(id: id) }
}

final class LangBundle: Bundle {
    override func localizedString(forKey key: String, value: String?, table tableName: String?) -> String {
        super.localizedString(forKey: key, value: value, table: tableName)
    }
}

struct CheckIn {
    func encode(_ p: Int) -> Data { (try? JSONEncoder().encode(p)) ?? Data() }
}

extension Color {
    init(hex: String) { self.init(.sRGB, red: 1, green: 1, blue: 1, opacity: 1) }
}

enum CourseLatin {
    static func text(_ lines: [String], capitalize: Bool) -> String { lines.map { text($0, capitalize: capitalize) }.joined() }
    static func text(_ line: String, capitalize: Bool) -> String { line }
}

enum Name {
    case long(String)
    static func short(_ c: Character) -> Name { .long(String(c)) }
}

enum Cases {
    static func short(_ c: Character) -> Int { 1 }
}

func pick() -> Name { .short("z") }

enum Spec {
    static func custom(_ n: String) -> [Item] { [.custom(n)] }
    enum Item {
        static func custom(_ n: String) -> Item { fatalError() }
    }
}

final class QuestStore {
    func openQuestChest() -> Int { 1 }
    var currentLabel: String { label(1) }
    func label(_ n: Int) -> String { "" }
}

struct LeaguesView: View {
    var store: QuestStore
    var body: some View { Button("Open") { _ = store.openQuestChest() } }
    private var questsCard: some View { Text(store.currentLabel) }
}

enum Safe {
    static func safe(_ v: Any) -> Any { if let x = v as? Float { return safe(Double(x)) }; return v }
}
"#;

#[tokio::test(flavor = "current_thread")]
async fn swift_receivers_decide_the_target_never_a_namesake() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    write(&root.join("Sources/App/Receivers.swift"), RECEIVERS);
    let cg = CodeGraph::init_sync(root).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    cg.close();

    let edges = strings(
        root,
        "SELECT s.qualified_name || ' ' || coalesce(s.signature, '') || ' -> ' || t.qualified_name || ' '
                || coalesce(t.signature, '')
         FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
         WHERE e.kind = 'calls' ORDER BY 1",
    );
    let has = |from: &str, to: &str| {
        edges
            .iter()
            .any(|e| e.starts_with(&format!("{from} ")) && e.contains(&format!(" -> {to} ")))
    };
    let calls_from = |from: &str| -> Vec<&String> {
        edges
            .iter()
            .filter(|e| e.starts_with(&format!("{from} ")))
            .collect()
    };

    // `Type.shared.m()`: the singleton's own type.
    assert!(has("StoryView::play", "Speaker::play"), "{edges:#?}");
    assert!(has("StoryView::stop", "Speaker::stop"), "{edges:#?}");
    assert!(has("Juice::play", "Speaker::url"), "{edges:#?}");
    assert!(has("Sound::correct", "Juice::correct"), "{edges:#?}");
    // Framework receivers (`UserDefaults.standard`, `Bundle.module`, `AlarmManager.shared`,
    // `JSONEncoder()`), a property typed by a framework (`AVAudioPlayer?`, `AVAudioRecorder?`)
    // and `super` of a framework class run no project method.
    for caller in [
        "Settings::set",
        "Speaker::url",
        "Alarms::schedule",
        "CheckIn::encode",
        "Speaker::start",
        "Recorder::stop",
        "LangBundle::localizedString",
    ] {
        assert!(calls_from(caller).is_empty(), "{caller}: {edges:#?}");
    }
    // Labels that fit none of the receiver type's overloads: no edge (and no panic).
    assert!(calls_from("StoryView::quiet").is_empty(), "{edges:#?}");
    // A delegating `self.init(..)` whose labels fit no project initializer runs none.
    assert!(calls_from("Color::init").is_empty(), "{edges:#?}");
    // Overloads with the same labels: the call in one overload runs the other.
    assert!(
        edges
            .iter()
            .any(|e| e.starts_with("CourseLatin::text (_ lines: [String]")
                && e.contains("-> CourseLatin::text (_ line: String")),
        "{edges:#?}"
    );
    // An implicit member's type is the context's: `.short(..)` picks neither namesake.
    assert!(calls_from("pick").is_empty(), "{edges:#?}");
    // ..even inside a method of that name: leaving out the caller doesn't make the other sure.
    assert!(
        !edges
            .iter()
            .any(|e| e.starts_with("Spec::custom ") && e.contains(" -> ") && e.contains("custom")),
        "{edges:#?}"
    );
    // Computed properties run code too: a SwiftUI `body` and a store's computed property.
    assert!(
        has("LeaguesView::body", "QuestStore::openQuestChest"),
        "{edges:#?}"
    );
    assert!(
        has("QuestStore::currentLabel", "QuestStore::label"),
        "{edges:#?}"
    );
    // Real recursion stays.
    assert!(has("Safe::safe", "Safe::safe"), "{edges:#?}");
}
