#[tokio::test(flavor = "current_thread")]
async fn callees_list_the_calls_that_resolved_to_nothing_and_whether_they_are_external() {
    let _env = env_read().await;
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("app/Models/Task.php"),
        "<?php\nnamespace App\\Models;\n\nclass Task\n{\n    public function close() {}\n\n    public function count() {}\n\n    \
         public function scopeOpen($query) { return $query; }\n}\n",
    );
    write(
        &dir.path().join("app/Http/TaskController.php"),
        "<?php\nnamespace App\\Http;\n\nuse Illuminate\\Support\\Facades\\Auth;\n\n\
         class TaskController\n{\n    public function index($item, $query)\n    {\n        \
         Auth::user();\n        session();\n        $item->close();\n        \
         $query->open();\n        session();\n        count($item);\n    }\n}\n",
    );
    let cg = CodeGraph::init_sync(dir.path()).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    let handler = ToolHandler::new(Some(Rc::new(cg)));

    let result = handler.execute(
        "codegraph_callees",
        &json!({ "symbol": "TaskController::index" }),
    );
    let payload = result.structured_content.expect("structured");
    assert!(schema_matches(&tool_output_schema("codegraph_callees"), &payload));
    let unresolved = payload["unresolved"].as_array().expect("unresolved");
    let entry = |name: &str| {
        unresolved
            .iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("{name} in {payload:#}"))
    };
    // A facade the project does not define, and a helper it does not.
    assert_eq!(entry("Auth::user")["status"], "external", "{payload:#}");
    assert_eq!(entry("session")["status"], "external", "{payload:#}");
    assert_eq!(entry("session")["lines"], json!([11, 14]), "{payload:#}");
    // A bare PHP call runs a function, never the project's `count` method.
    assert_eq!(entry("count")["status"], "external", "{payload:#}");
    // The project has a `close`, and `open` may be its local scope.
    assert_eq!(entry("item->close")["status"], "unknown", "{payload:#}");
    assert_eq!(entry("query->open")["status"], "unknown", "{payload:#}");
    assert_eq!(unresolved[0]["status"], "unknown", "unknown first: {payload:#}");
    assert!(result.content[0].text.contains("Unresolved calls (5)"), "{}", result.content[0].text);

    let node = handler.execute("codegraph_node", &json!({ "symbol": "TaskController::index" }));
    let payload = node.structured_content.expect("structured");
    assert!(schema_matches(&tool_output_schema("codegraph_node"), &payload));
    assert_eq!(payload["matches"][0]["unresolved"].as_array().unwrap().len(), 5, "{payload:#}");

    // The unknown `$item->close()` may be a caller of `Task::close`.
    let callers = handler.execute("codegraph_callers", &json!({ "symbol": "Task::close" }));
    let payload = callers.structured_content.expect("structured");
    assert!(schema_matches(&tool_output_schema("codegraph_callers"), &payload));
    assert_eq!(payload["possibleCallers"]["count"], 1, "{payload:#}");
    assert_eq!(payload["possibleCallers"]["sites"][0]["line"], 12, "{payload:#}");
}

#[tokio::test(flavor = "current_thread")]
async fn rows_of_guessed_edges_say_how_sure_they_are() {
    let _env = env_read().await;
    let dir = TempDir::new().unwrap();
    write(&dir.path().join("src/a/util.ts"), "export function fmt() { return 1; }\n");
    write(&dir.path().join("lib/b/util.ts"), "export function fmt() { return 2; }\n");
    write(
        &dir.path().join("src/main.ts"),
        "import { only } from './only';\n\
         export function run() { only(); return fmt(); }\n",
    );
    write(&dir.path().join("src/only.ts"), "export function only() { return 0; }\n");
    let cg = CodeGraph::init_sync(dir.path()).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    let handler = ToolHandler::new(Some(Rc::new(cg)));

    let result = handler.execute("codegraph_callees", &json!({ "symbol": "run" }));
    let payload = result.structured_content.expect("structured");
    assert!(schema_matches(&tool_output_schema("codegraph_callees"), &payload));
    let row = |name: &str| {
        payload["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("{name} in {payload:#}"))
            .clone()
    };
    let guessed = row("fmt");
    assert!(guessed["confidence"].as_f64().unwrap() < 0.9, "{payload:#}");
    assert_eq!(guessed["resolvedBy"], "exact-match", "{payload:#}");
    let sure = row("only");
    assert!(sure.get("confidence").is_none() && sure.get("resolvedBy").is_none(), "{payload:#}");

    let node = handler.execute("codegraph_node", &json!({ "symbol": "run" }));
    let payload = node.structured_content.expect("structured");
    assert!(schema_matches(&tool_output_schema("codegraph_node"), &payload));
    let callees = payload["matches"][0]["callees"].as_array().unwrap();
    let fmt = callees.iter().find(|row| row["name"] == "fmt").unwrap();
    assert_eq!(fmt["resolvedBy"], "exact-match", "{payload:#}");
}
