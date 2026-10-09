//! PHPDoc type expressions as the Laravel importer reads them: unions,
//! generics, conditional return types, template parameters.

use std::collections::HashMap;

/// `text` split at `sep` outside brackets.
pub(super) fn split_top(text: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut previous = ' ';
    for (at, ch) in text.char_indices() {
        let arrow = previous == '-' || previous == '=';
        previous = ch;
        match ch {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' if arrow => {}
            '>' | ')' | '}' | ']' => depth -= 1,
            _ if ch == sep && depth == 0 => {
                out.push(&text[start..at]);
                start = at + ch.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

/// `text` without parentheses around all of it.
fn strip_parens(mut text: &str) -> &str {
    loop {
        text = text.trim();
        let Some(inner) = text.strip_prefix('(').and_then(|t| t.strip_suffix(')')) else {
            return text;
        };
        let mut depth = 0i32;
        let balanced = inner.chars().all(|ch| {
            match ch {
                '<' | '(' | '{' | '[' => depth += 1,
                '>' | ')' | '}' | ']' => depth -= 1,
                _ => {}
            }
            depth >= 0
        });
        if !balanced {
            return text;
        }
        text = inner;
    }
}

/// `$param is T ? A : B` → (`param`, `T`, `A`, `B`).
fn conditional(text: &str) -> Option<(&str, &str, &str, &str)> {
    let mut depth = 0i32;
    let mut question = None;
    let bytes = text.as_bytes();
    for (at, ch) in text.char_indices() {
        match ch {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth -= 1,
            '?' if depth == 0 && question.is_none() && text[..at].contains(" is ") => {
                question = Some(at);
            }
            ':' if depth == 0
                && question.is_some()
                && bytes.get(at + 1) != Some(&b':')
                && at > 0
                && bytes[at - 1] != b':' =>
            {
                let question = question?;
                let (param, ty) = text[..question].trim().split_once(" is ")?;
                return Some((
                    param.trim().trim_start_matches('$'),
                    strip_parens(ty),
                    &text[question + 1..at],
                    &text[at + 1..],
                ));
            }
            _ => {}
        }
    }
    None
}

/// `text` with the template parameters `binding` names replaced.
pub(super) fn substitute(text: &str, binding: &HashMap<String, String>) -> String {
    let mut out = String::new();
    let mut word = String::new();
    let mut before = ' ';
    let mut previous = ' ';
    for ch in text.chars().chain(std::iter::once(' ')) {
        if ch.is_alphanumeric() || ch == '_' {
            if word.is_empty() {
                before = previous;
            }
            word.push(ch);
        } else {
            let bound = (!matches!(before, '\\' | '$'))
                .then(|| binding.get(&word))
                .flatten();
            out.push_str(bound.unwrap_or(&word));
            word.clear();
            out.push(ch);
        }
        previous = ch;
    }
    out.pop();
    out
}

/// What a method's return type is, relative to the receiver: the model it
/// is about (`model`), a collection of them, a query over them, or
/// something else (`-`).
pub(super) struct Receiver<'a> {
    /// What `$this`/`static` is: `model`, `builder`, `collection`, or `-`.
    pub this: &'static str,
    /// The template parameter (or `static`) naming the model.
    pub item: &'a str,
    pub collection: &'a str,
    pub builder: &'a str,
    /// A union of the model and a collection of it is the model (a
    /// factory builds one, or several after `count`).
    pub one_or_many_is_model: bool,
}

impl Receiver<'_> {
    /// The kind `ty` (bound to the receiver's parameters) has, reading a
    /// conditional type by the parameter's default (`$count = 1`), else
    /// by its last branch (a scalar `$id`).
    pub fn kind(&self, ty: &str, defaults: &HashMap<String, Option<String>>) -> &'static str {
        let ty = strip_parens(ty);
        if let Some((param, test, then, otherwise)) = conditional(ty) {
            let default = defaults.get(param).cloned().flatten();
            let branch = if default.as_deref() == Some(test) {
                then
            } else {
                otherwise
            };
            return self.kind(branch, defaults);
        }
        let mut kinds: Vec<&'static str> = Vec::new();
        for member in split_top(ty, '|') {
            if let Some(kind) = self.member(strip_parens(member)) {
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
        }
        match kinds.as_slice() {
            [kind] if *kind != "-" => kind,
            [_, _]
                if self.one_or_many_is_model
                    && kinds.contains(&"model")
                    && kinds.contains(&"collection") =>
            {
                "model"
            }
            _ => "-",
        }
    }

    /// Whether `ty` is the model: `TModel`, `TModel&object{pivot: ..}`,
    /// or with another template parameter (`TValue|TConcatValue`).
    fn is_item(&self, ty: &str) -> bool {
        let parts: Vec<&str> = split_top(ty, '|')
            .into_iter()
            .flat_map(|part| split_top(part, '&'))
            .map(str::trim)
            .collect();
        parts.contains(&self.item)
            && parts
                .iter()
                .all(|part| *part == self.item || is_template(part) || part.starts_with("object{"))
    }

    /// One union member's kind; `None` for what says nothing (`null`,
    /// another template parameter: a callback's default).
    fn member(&self, member: &str) -> Option<&'static str> {
        let member = member.trim().trim_start_matches('?');
        let (base, args) = match member.split_once('<') {
            Some((base, rest)) => (
                base.trim_start_matches('\\'),
                split_top(rest.strip_suffix('>').unwrap_or(rest), ',')
                    .into_iter()
                    .map(str::trim)
                    .collect::<Vec<_>>(),
            ),
            None => (member.trim_start_matches('\\'), Vec::new()),
        };
        if self.is_item(member) {
            return Some("model");
        }
        if matches!(member, "$this" | "static" | "self") {
            return Some(self.this);
        }
        if base == "static" {
            return Some(if args.last().is_some_and(|arg| self.is_item(arg)) {
                self.this
            } else {
                "-"
            });
        }
        if base.eq_ignore_ascii_case(self.collection)
            && args.last().is_some_and(|arg| self.is_item(arg))
        {
            return Some("collection");
        }
        if base.eq_ignore_ascii_case(self.builder)
            && args.first().is_some_and(|arg| self.is_item(arg))
        {
            return Some("builder");
        }
        if matches!(member, "null" | "void" | "never") {
            return None;
        }
        if is_template(member) {
            return None;
        }
        Some("-")
    }
}

/// `TValue`, `TFindDefault`: a template parameter by Laravel's naming.
fn is_template(name: &str) -> bool {
    name.starts_with('T')
        && name.chars().nth(1).is_some_and(char::is_uppercase)
        && name.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
}
