use std::collections::HashMap;

use super::*;
use crate::analyze::bugs::Detector;

fn finding(rule: &str, id: &str, line: u32) -> Finding {
    Finding {
        detector: Detector::Rule,
        rule: rule.to_string().into(),
        file: "app/Http/C.php".to_string(),
        line,
        col: 0,
        function: Some("C::show".to_string()),
        message: String::new(),
        confidence: 0.6,
        evidence: Vec::new(),
        id: Some(id.to_string()),
        verdict: None,
    }
}

#[test]
fn ids_ignore_whitespace_and_name_rule_file_and_function() {
    let id = finding_id("r", "a.php", Some("C::show"), "User::find( $id )");
    assert_eq!(id.len(), 12);
    assert_eq!(
        id,
        finding_id("r", "a.php", Some("C::show"), "User::find($id)")
    );
    assert_ne!(
        id,
        finding_id("r", "a.php", Some("C::edit"), "User::find($id)")
    );
    assert_ne!(
        id,
        finding_id("q", "a.php", Some("C::show"), "User::find($id)")
    );
    assert_ne!(
        id,
        finding_id("r", "b.php", Some("C::show"), "User::find($id)")
    );
}

#[test]
fn judged_findings_feed_per_rule_precision() {
    let mut store = VerdictStore::open_in_memory();
    let rules = RuleSet::default();
    let seen: Vec<Finding> = [
        "aaaa11112222",
        "aaaa33334444",
        "bbbb00001111",
        "cccc00001111",
    ]
    .iter()
    .zip(1..)
    .map(|(id, line)| finding("idor", id, line))
    .collect();
    store.record_seen("/p1", &seen, &rules).unwrap();
    store.record_seen("/p2", &seen[..1], &rules).unwrap();

    assert!(matches!(
        store.judge("/p1", "aaaa", Verdict::Tp, None, "me"),
        Err(StoreError::Ambiguous(_, 2))
    ));
    assert!(matches!(
        store.judge("/p1", "dddd", Verdict::Tp, None, "me"),
        Err(StoreError::NotFound(_))
    ));
    let row = store
        .judge("/p1", "AAAA1111", Verdict::Fp, Some("shared data"), "me")
        .unwrap();
    assert_eq!((row.id.as_str(), row.line), ("aaaa11112222", 1));
    store
        .judge("/p1", "aaaa1111", Verdict::Tp, None, "me")
        .unwrap();
    store
        .judge("/p1", "aaaa3333", Verdict::Fp, None, "me")
        .unwrap();
    store
        .judge("/p1", "bbbb", Verdict::Wontfix, None, "me")
        .unwrap();
    store
        .judge("/p2", "aaaa", Verdict::Tp, None, "you")
        .unwrap();

    let verdicts = store
        .verdicts_of("/p1", &["aaaa11112222", "bbbb00001111", "cccc00001111"])
        .unwrap();
    assert_eq!(verdicts.get("aaaa11112222"), Some(&Verdict::Tp));
    assert_eq!(verdicts.get("bbbb00001111"), Some(&Verdict::Wontfix));
    assert_eq!(verdicts.get("cccc00001111"), None);
    assert_eq!(store.list(None, Some(Verdict::Tp)).unwrap().len(), 2);

    let current = HashMap::from([("idor", "v2")]);
    let stats = store.stats(&current).unwrap();
    assert_eq!(stats.len(), 1);
    let idor = &stats[0];
    assert_eq!(
        (
            idor.tp,
            idor.fp,
            idor.wontfix,
            idor.unjudged,
            idor.projects,
            idor.older
        ),
        (2, 1, 1, 1, 2, 4)
    );
    assert!((idor.precision.unwrap() - 2.0 / 3.0).abs() < 1e-9);
}

#[test]
fn repeats_of_an_id_get_their_own_in_source_order() {
    let mut findings = vec![
        finding("r", "x", 9),
        finding("r", "x", 3),
        finding("r", "y", 5),
    ];
    number_repeats(&mut findings);
    assert_eq!(findings[1].id.as_deref(), Some("x"));
    assert_ne!(findings[0].id.as_deref(), Some("x"));
    assert_eq!(findings[2].id.as_deref(), Some("y"));
}
