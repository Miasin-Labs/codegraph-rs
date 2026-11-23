//! Swift ↔ Objective-C bridging rules.
//!
//! Apple's auto-bridging mechanism exposes Swift declarations to the ObjC
//! runtime under a deterministic selector name. The full rule set:
//! <https://developer.apple.com/documentation/swift/importing-swift-into-objective-c>
//!
//! This module is **pure name math** — given an ObjC selector, produce the
//! candidate Swift base names, and tell whether a Swift declaration is
//! `@objc`-exposed. No graph/DB access here.
//!
//! Used by `frameworks/swift_objc.rs` (the framework resolver that wires
//! the rules into the resolution pipeline) and by its tests.
//!
//! ─── Bridging cheat sheet ───────────────────────────────────────────────
//!
//! ```text
//!   Swift declaration                             ObjC selector
//!   ─────────────────────────────────────────     ─────────────────────────
//!   func play()                                    play
//!   func play(_ song: String)                      play:
//!   func play(song: String)                        playWithSong:
//!   func play(_ song: String, by artist: String)   play:by:
//!   func play(song: String, by artist: String)     playWithSong:by:
//!   init(name: String)                             initWithName:
//!   init(name: String, age: Int)                   initWithName:age:
//!   var name: String  (getter / setter)            name  /  setName:
//!   @objc(custom:) func f(_ x: Int)                custom:        (literal override)
//! ```
//!
//! Resolving an ObjC selector to Swift collapses the bridge: a Swift call
//! site for `play(song:)` reaches us as the bare base name `play` (Swift's
//! tree-sitter call_expression strips parameter labels from the callee
//! name). So `swift_base_names_for_objc_selector("playWithSong:")` returns
//! `["play"]` — the resolver looks up Swift methods named `play`.

use std::sync::OnceLock;

use regex::Regex;

/// Lowercase the first character: `setName:` setter ↔ Swift property `name`.
fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_lowercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn preposition_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^([a-z][a-zA-Z0-9]*?)(?:With|For|By|In|On|At|From|To|Of|As)[A-Z]")
            .expect("valid regex")
    })
}

fn set_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^set[A-Z]").expect("valid regex"))
}

/// Reverse: from an ObjC selector, return the candidate Swift base names
/// the resolver should try when looking for the bridged Swift declaration.
///
/// Examples:
/// ```text
///   `play`                 → ["play"]
///   `play:`                → ["play"]
///   `playWithSong:`        → ["play", "playWithSong"]
///   `play:by:`             → ["play"]
///   `playWithSong:by:`     → ["play", "playWithSong"]
///   `initWithName:`        → ["init"]                      (init is its own base name)
///   `initWithName:age:`    → ["init"]
///   `setName:`             → ["name", "setName"]           (could be a setter OR a regular func)
///   `tableView:didSel…:`   → ["tableView"]
/// ```
///
/// Returns multiple candidates because the bare base name is ambiguous —
/// `playWithSong:` could correspond to either `func play(song:)` or
/// `func playWithSong(_ x:)` (a Swift method literally named that with a
/// `_` first label). The resolver tries each.
pub fn swift_base_names_for_objc_selector(selector: &str) -> Vec<String> {
    if selector.is_empty() {
        return Vec::new();
    }

    // Strip trailing colons and split into keywords.
    let stripped = selector.trim_end_matches(':');
    let keywords: Vec<&str> = stripped.split(':').collect();
    let first_keyword = keywords[0];
    if first_keyword.is_empty() {
        return Vec::new();
    }

    // Insertion-ordered set.
    let mut candidates: Vec<String> = Vec::new();
    let add = |candidates: &mut Vec<String>, s: String| {
        if !candidates.contains(&s) {
            candidates.push(s);
        }
    };

    // Always a candidate: the raw first keyword. Covers
    //   `play:`           → `play`
    //   `play:by:`        → `play`
    //   `playWithSong:`   → `playWithSong` (a literal Swift name)
    //   `tableView:...:`  → `tableView`
    add(&mut candidates, first_keyword.to_string());

    // `initWith<X>:` and `initWith<X>:<more>:` always reduce to `init`.
    if first_keyword.starts_with("initWith") {
        add(&mut candidates, "init".to_string());
    }

    // Preposition-prefix patterns: `<base>(With|For|By|In|On|At|From|To|Of|As)<Cap>:`
    // covers both Swift's @objc EXPORT rule (always "With") and Cocoa's
    // IMPORTED selectors which use other prepositions natively (e.g.
    // `objectForKey:`, `stringWithFormat:`, `compareTo:`,
    // `imageNamed:inBundle:`). Strip to recover the Swift base name a caller
    // would use (e.g. `object`, `string`, `compare`, `image`).
    if let Some(caps) = preposition_re().captures(first_keyword) {
        if let Some(base) = caps.get(1) {
            if !base.as_str().is_empty() {
                add(&mut candidates, base.as_str().to_string());
            }
        }
    }

    // `setX:` could be a property setter — the Swift property is `x` (lowercase).
    // Only fires for the obvious shape: `set` + capital letter + ':' (one param).
    if keywords.len() == 1 && set_prefix_re().is_match(first_keyword) && selector.ends_with(':') {
        let prop_name = lower_first(&first_keyword[3..]);
        if !prop_name.is_empty() {
            add(&mut candidates, prop_name);
        }
    }

    candidates
}

fn nonobjc_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"@nonobjc\b").expect("valid regex"))
}

fn objc_attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"@objc\b").expect("valid regex"))
}

/// Detect whether a Swift declaration is `@objc`-exposed by scanning the
/// source slice that precedes it. Returns true for explicit `@objc`,
/// `@objc(custom:)`, or membership in a `@objcMembers` class (caller's
/// responsibility to pass class-level context if relevant).
///
/// `@nonobjc` returns false even if `@objc` also appears (per Swift's rule
/// that `@nonobjc` opts out of class-level `@objcMembers`).
pub fn is_objc_exposed(source_slice: &str) -> bool {
    if nonobjc_re().is_match(source_slice) {
        return false;
    }
    objc_attr_re().is_match(source_slice)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    // ── ObjC selector → Swift base name candidates (reverse map) ────────────

    #[test]
    fn bare_no_colon_selector_itself() {
        assert_eq!(swift_base_names_for_objc_selector("play"), vec!["play"]);
    }

    #[test]
    fn play_colon_to_play() {
        assert_eq!(swift_base_names_for_objc_selector("play:"), vec!["play"]);
    }

    #[test]
    fn play_with_song_to_play_and_literal() {
        assert_eq!(
            sorted(swift_base_names_for_objc_selector("playWithSong:")),
            sorted(vec!["play".to_string(), "playWithSong".to_string()])
        );
    }

    #[test]
    fn cocoa_style_object_for_key_includes_object() {
        assert!(
            swift_base_names_for_objc_selector("objectForKey:")
                .iter()
                .any(|i| i == "object")
        );
    }

    #[test]
    fn cocoa_style_string_with_format_includes_string() {
        assert!(
            swift_base_names_for_objc_selector("stringWithFormat:")
                .iter()
                .any(|i| i == "string")
        );
    }

    #[test]
    fn image_named_in_bundle_no_preposition_falls_through() {
        // First keyword is `imageNamed` — no With/For/By in it, so candidates is
        // just the raw keyword. (`Named` is not in our preposition list — keep
        // it that way, otherwise we over-match on perfectly normal verbs.)
        assert_eq!(
            swift_base_names_for_objc_selector("imageNamed:inBundle:"),
            vec!["imageNamed"]
        );
    }

    #[test]
    fn play_by_to_play() {
        assert_eq!(swift_base_names_for_objc_selector("play:by:"), vec!["play"]);
    }

    #[test]
    fn play_with_song_by_to_play_and_literal() {
        assert_eq!(
            sorted(swift_base_names_for_objc_selector("playWithSong:by:")),
            sorted(vec!["play".to_string(), "playWithSong".to_string()])
        );
    }

    #[test]
    fn init_with_name_includes_init() {
        assert!(
            swift_base_names_for_objc_selector("initWithName:")
                .iter()
                .any(|i| i == "init")
        );
    }

    #[test]
    fn init_with_name_age_includes_init() {
        assert!(
            swift_base_names_for_objc_selector("initWithName:age:")
                .iter()
                .any(|i| i == "init")
        );
    }

    #[test]
    fn set_name_includes_property_name() {
        assert!(
            swift_base_names_for_objc_selector("setName:")
                .iter()
                .any(|i| i == "name")
        );
    }

    #[test]
    fn table_view_did_select_row_at_index_path() {
        assert_eq!(
            swift_base_names_for_objc_selector("tableView:didSelectRowAtIndexPath:"),
            vec!["tableView"]
        );
    }

    // ── Source-window attribute detection ───────────────────────────────────

    #[test]
    fn is_objc_exposed_true_for_objc() {
        assert!(is_objc_exposed("@objc func foo() {}"));
    }

    #[test]
    fn is_objc_exposed_true_for_objc_custom() {
        assert!(is_objc_exposed("@objc(custom:) func foo() {}"));
    }

    #[test]
    fn is_objc_exposed_false_for_no_annotation() {
        assert!(!is_objc_exposed("public func foo() {}"));
    }

    #[test]
    fn nonobjc_opts_out_even_if_objc_also_present() {
        assert!(!is_objc_exposed("@nonobjc @objc func foo() {}"));
    }
}
