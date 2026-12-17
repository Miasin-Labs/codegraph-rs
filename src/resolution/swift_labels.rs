//! Swift overloads told apart by argument labels: `init(_ raw: Int)` and `init(checked: Int)`
//! share a name, and the call's labels (`ARGUMENT_LABELS`, recorded at extraction) say which
//! one runs. Read from the candidates' signatures as written.

use std::borrow::Borrow;

use crate::resolution::types::UnresolvedRef;
use crate::types::{Language, Node, argument_labels, receiver_was_dropped};

/// One parameter as the call sees it.
struct Parameter {
    /// The external label, `_` when there is none.
    label: String,
    defaulted: bool,
    /// A function type: a trailing closure may fill it, whatever its label.
    function: bool,
    variadic: bool,
}

/// Keep the candidates a Swift call's labels can run: the ones they fit when some do, else the
/// ones whose signature this does not read (none, when every signature is read and none fits:
/// `self.init(.sRGB, red: ..)` in `init(hex:)` runs SwiftUI's initializer, not `init(hex:)`).
/// Of several overloads that fit, the calling one gives way to the others: a call inside one
/// overload with the same labels delegates far more often than it recurses.
pub(crate) fn keep_fitting<N: Borrow<Node>>(reference: &UnresolvedRef, candidates: &mut Vec<N>) {
    let Some(labels) = call_labels(reference) else {
        return;
    };
    // Some(fit) for a signature this reads, None for one it does not.
    let fits: Vec<Option<bool>> = candidates
        .iter()
        .map(|node| {
            let signature = node.borrow().signature.as_deref()?;
            parameters(signature).map(|parameters| fit_from(&parameters, &labels))
        })
        .collect();
    let keep = if fits.contains(&Some(true)) {
        Some(true)
    } else {
        None
    };
    let mut fit = fits.into_iter();
    candidates.retain(|_| fit.next().flatten() == keep);
    // Not for an unknown receiver (`.customLong(..)`): dropping the caller would turn several
    // namesakes, which name matching must not choose between, into one.
    if candidates.len() > 1 && !receiver_was_dropped(reference.metadata.as_ref()) {
        candidates.retain(|node| node.borrow().id != reference.from_node_id);
    }
}

fn call_labels(reference: &UnresolvedRef) -> Option<Vec<&str>> {
    (reference.language == Language::Swift)
        .then(|| argument_labels(reference.metadata.as_ref()))
        .flatten()
}

/// Whether a call with `labels` can run a function declared with `signature`.
#[cfg(test)]
fn fits(labels: &[&str], signature: &str) -> bool {
    parameters(signature).is_some_and(|parameters| fit_from(&parameters, labels))
}

fn fit_from(parameters: &[Parameter], labels: &[&str]) -> bool {
    let Some((parameter, rest)) = parameters.split_first() else {
        return labels.is_empty();
    };
    let skip = parameter.defaulted && fit_from(rest, labels);
    skip || labels.split_first().is_some_and(|(&label, more)| {
        let fills = if label == "{}" {
            parameter.function
        } else {
            parameter.label == label
        };
        fills
            && (fit_from(rest, more)
                || (parameter.variadic && more.first() == Some(&"_") && fit_from(parameters, more)))
    })
}

/// The parameters of `(..)` in a signature as written (`<T>(_ a: T, b c: Int = 1) -> R`).
fn parameters(signature: &str) -> Option<Vec<Parameter>> {
    let list = parenthesized(signature)?;
    split_top_level(list, ',')
        .into_iter()
        .filter(|parameter| !parameter.trim().is_empty())
        .map(|parameter| {
            let (names, rest) = split_once_top_level(parameter, ':')?;
            let label = names.split_whitespace().next()?.to_string();
            let (ty, default) = match split_once_top_level(rest, '=') {
                Some((ty, _)) => (ty, true),
                None => (rest, false),
            };
            let ty = ty.trim();
            Some(Parameter {
                label,
                defaulted: default,
                function: ty.contains("->"),
                variadic: ty.ends_with("..."),
            })
        })
        .collect()
}

/// The text inside the first top-level parentheses, after any generic parameters.
fn parenthesized(signature: &str) -> Option<&str> {
    let mut angle = 0usize;
    let mut open = None;
    let mut depth = 0usize;
    let mut previous = ' ';
    for (at, c) in signature.char_indices() {
        match c {
            '<' if open.is_none() => angle += 1,
            '>' if open.is_none() && previous != '-' => angle = angle.saturating_sub(1),
            '(' if open.is_none() && angle == 0 => {
                open = Some(at + 1);
                depth = 1;
            }
            '(' if open.is_some() => depth += 1,
            ')' if open.is_some() => {
                depth -= 1;
                if depth == 0 {
                    return signature.get(open?..at);
                }
            }
            _ => {}
        }
        previous = c;
    }
    None
}

/// `text` split on `separator` outside brackets and string literals.
fn split_top_level(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    let mut quoted = false;
    let mut previous = ' ';
    for (at, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            _ if quoted => {}
            '(' | '[' | '{' | '<' => depth += 1,
            '>' if previous == '-' => {}
            ')' | ']' | '}' | '>' => depth = depth.saturating_sub(1),
            _ if c == separator && depth == 0 => {
                parts.push(&text[start..at]);
                start = at + c.len_utf8();
            }
            _ => {}
        }
        previous = c;
    }
    parts.push(&text[start..]);
    parts
}

fn split_once_top_level(text: &str, separator: char) -> Option<(&str, &str)> {
    let first = split_top_level(text, separator).into_iter().next()?;
    (first.len() < text.len()).then(|| (first, &text[first.len() + separator.len_utf8()..]))
}

#[cfg(test)]
mod tests {
    use super::fits;

    #[test]
    fn labels_pick_the_overload_they_name() {
        assert!(fits(&["checked"], "(checked: Int)"));
        assert!(!fits(&["checked"], "?(_ raw: Int)"));
        assert!(fits(&["_"], "?(_ raw: Int)"));
        assert!(fits(&[], "(_ message: String = \"\", code: Int = 1)"));
        assert!(fits(
            &["_", "{}"],
            "<T>(_ a: T, body: (T) throws -> Void) rethrows"
        ));
        assert!(fits(
            &["_", "_", "_"],
            "(_ items: Int..., separator: String = \" \")"
        ));
        assert!(fits(
            &["for", "_"],
            "(for key: Key, _ handler: @escaping (Int, Int) -> Bool = { _, _ in true })"
        ));
        assert!(!fits(&["by"], "(_ x: Int)"));
    }
}
