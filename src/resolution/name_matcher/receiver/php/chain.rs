//! PHP receiver expressions as text: the receiver a call reference carries
//! (`this->contact->tasks()`, `User::query()`, `(new X)`, `auth()`) and the right-hand
//! sides of assignments, read as a head and a chain of member accesses.
//! Anything else (operators, array access, `$class::m()`) is no chain.

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Head<'a> {
    /// `$this`.
    This,
    /// `$name` (the `$` may be missing: extraction strips it).
    Var(&'a str),
    /// `Class::m(..)`, `self::m(..)`, `\A\B::m(..)`.
    Static { class: &'a str, method: &'a str },
    /// `new X(..)`.
    New(&'a str),
    /// `f(..)`: a call of an unqualified function.
    Function(&'a str),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Link<'a> {
    /// `->name` / `?->name`.
    Property(&'a str),
    /// `->name(..)` / `?->name(..)`.
    Call(&'a str),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Chain<'a> {
    pub(super) head: Head<'a>,
    pub(super) links: Vec<Link<'a>>,
}

struct Cursor<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Cursor<'a> {
    fn bytes(&self) -> &'a [u8] {
        self.text.as_bytes()
    }

    fn skip_space(&mut self) {
        while self
            .bytes()
            .get(self.at)
            .is_some_and(u8::is_ascii_whitespace)
        {
            self.at += 1;
        }
    }

    fn eat(&mut self, token: &str) -> bool {
        self.skip_space();
        if self.text[self.at..].starts_with(token) {
            self.at += token.len();
            true
        } else {
            false
        }
    }

    fn peek(&mut self, token: &str) -> bool {
        self.skip_space();
        self.text[self.at..].starts_with(token)
    }

    /// An identifier, or with `qualified` a class path (`\A\B`).
    fn name(&mut self, qualified: bool) -> Option<&'a str> {
        self.skip_space();
        let start = self.at;
        let bytes = self.bytes();
        while let Some(&byte) = bytes.get(self.at) {
            let part = byte == b'_'
                || byte.is_ascii_alphanumeric()
                || (qualified && byte == b'\\')
                || byte >= 0x80;
            if !part {
                break;
            }
            self.at += 1;
        }
        let name = &self.text[start..self.at];
        let first = name.trim_start_matches('\\').bytes().next()?;
        (!first.is_ascii_digit()).then_some(name)
    }

    /// Past the parenthesized list opening at the cursor: string literals
    /// and nested brackets are skipped whole.
    fn skip_group(&mut self) -> Option<()> {
        self.skip_space();
        let bytes = self.bytes();
        if bytes.get(self.at) != Some(&b'(') {
            return None;
        }
        let mut depth = 0usize;
        while let Some(&byte) = bytes.get(self.at) {
            match byte {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        self.at += 1;
                        return Some(());
                    }
                }
                b'\'' | b'"' => {
                    self.at += 1;
                    while let Some(&inner) = bytes.get(self.at) {
                        if inner == b'\\' {
                            self.at += 1;
                        } else if inner == byte {
                            break;
                        }
                        self.at += 1;
                    }
                }
                _ => {}
            }
            self.at += 1;
        }
        None
    }
}

/// `text` read as a chain, or `None`.
pub(super) fn parse(text: &str) -> Option<Chain<'_>> {
    let mut cursor = Cursor { text, at: 0 };
    let chain = parse_at(&mut cursor)?;
    cursor.skip_space();
    (cursor.at == text.len()).then_some(chain)
}

fn parse_at<'a>(cursor: &mut Cursor<'a>) -> Option<Chain<'a>> {
    let mut chain = if cursor.peek("(") {
        cursor.eat("(");
        let inner = crate::ensure_sufficient_stack(|| parse_at(cursor))?;
        cursor.eat(")").then_some(inner)?
    } else {
        Chain {
            head: head(cursor)?,
            links: Vec::new(),
        }
    };
    loop {
        if !(cursor.eat("->") || cursor.eat("?->")) {
            return Some(chain);
        }
        let name = cursor.name(false)?;
        if cursor.peek("(") {
            cursor.skip_group()?;
            chain.links.push(Link::Call(name));
        } else {
            chain.links.push(Link::Property(name));
        }
    }
}

fn head<'a>(cursor: &mut Cursor<'a>) -> Option<Head<'a>> {
    if cursor.eat("$") {
        let name = cursor.name(false)?;
        return (!cursor.peek("::")).then_some(if name == "this" {
            Head::This
        } else {
            Head::Var(name)
        });
    }
    let name = cursor.name(true)?;
    if name.eq_ignore_ascii_case("new") && !cursor.peek("::") && !cursor.peek("(") {
        let class = cursor.name(true)?;
        if cursor.peek("(") {
            cursor.skip_group()?;
        }
        return Some(Head::New(class));
    }
    if cursor.eat("::") {
        let method = cursor.name(false)?;
        cursor.skip_group()?;
        return Some(Head::Static {
            class: name,
            method,
        });
    }
    if name.contains('\\') {
        return None;
    }
    if cursor.peek("(") {
        cursor.skip_group()?;
        return Some(Head::Function(name));
    }
    Some(if name == "this" {
        Head::This
    } else {
        Head::Var(name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_receivers_and_assigned_values() {
        assert_eq!(
            parse("this->contact->tasks()"),
            Some(Chain {
                head: Head::This,
                links: vec![Link::Property("contact"), Link::Call("tasks")],
            })
        );
        assert_eq!(
            parse("User::query()\n    ->where('a->b', fn ($q) => $q->x(')'))"),
            Some(Chain {
                head: Head::Static {
                    class: "User",
                    method: "query",
                },
                links: vec![Link::Call("where")],
            })
        );
        assert_eq!(
            parse("(new \\App\\Mailer($a))?->transport"),
            Some(Chain {
                head: Head::New("\\App\\Mailer"),
                links: vec![Link::Property("transport")],
            })
        );
        assert_eq!(
            parse("$task"),
            Some(Chain {
                head: Head::Var("task"),
                links: Vec::new(),
            })
        );
        assert_eq!(
            parse("auth()->user()"),
            Some(Chain {
                head: Head::Function("auth"),
                links: vec![Link::Call("user")],
            })
        );
        for other in [
            "\\auth()->user()",
            "$a ?? $b",
            "$class::make()",
            "$rows[0]->id",
            "A::B",
        ] {
            assert_eq!(parse(other), None, "{other}");
        }
    }
}
