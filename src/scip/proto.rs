//! A SCIP index (one protobuf `Index` message) read by hand: documents, and in each the
//! occurrences of callable symbols. Unknown fields are skipped.
//! Schema: <https://github.com/sourcegraph/scip/blob/main/scip.proto>.

/// `SymbolRole.Definition`.
const ROLE_DEFINITION: u64 = 1;

/// One occurrence of a function or method symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence<'a> {
    /// 1-based.
    pub line: u32,
    pub symbol: &'a str,
    pub definition: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document<'a> {
    pub path: &'a str,
    pub occurrences: Vec<Occurrence<'a>>,
}

fn varint(buf: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *buf.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}

/// A field's value: a varint, or the bytes of a length-delimited one.
enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Other,
}

/// The fields of one message, `None` once it is malformed.
fn fields(buf: &[u8]) -> impl Iterator<Item = Option<(u64, Value<'_>)>> {
    let mut at = 0;
    let mut broken = false;
    std::iter::from_fn(move || {
        if broken || at >= buf.len() {
            return None;
        }
        let field = (|| {
            let key = varint(buf, &mut at)?;
            let value = match key & 7 {
                0 => Value::Varint(varint(buf, &mut at)?),
                2 => {
                    let size = usize::try_from(varint(buf, &mut at)?).ok()?;
                    let bytes = buf.get(at..at.checked_add(size)?)?;
                    at += size;
                    Value::Bytes(bytes)
                }
                1 => {
                    at = at.checked_add(8)?;
                    Value::Other
                }
                5 => {
                    at = at.checked_add(4)?;
                    Value::Other
                }
                _ => return None,
            };
            Some((key >> 3, value))
        })();
        broken = field.is_none();
        Some(field)
    })
}

/// The documents of a SCIP index, each with the occurrences of its callable symbols.
pub fn documents(index: &[u8]) -> Result<Vec<Document<'_>>, String> {
    let mut documents = Vec::new();
    for field in fields(index) {
        let (number, value) = field.ok_or("malformed SCIP index")?;
        if let (2, Value::Bytes(bytes)) = (number, value) {
            documents.push(document(bytes).ok_or("malformed SCIP document")?);
        }
    }
    Ok(documents)
}

fn document(buf: &[u8]) -> Option<Document<'_>> {
    let mut path = "";
    let mut occurrences = Vec::new();
    for field in fields(buf) {
        match field? {
            (1, Value::Bytes(bytes)) => path = std::str::from_utf8(bytes).ok()?,
            (2, Value::Bytes(bytes)) => {
                if let Some(occurrence) = occurrence(bytes)? {
                    occurrences.push(occurrence);
                }
            }
            _ => {}
        }
    }
    Some(Document { path, occurrences })
}

/// An occurrence of a callable symbol; `Some(None)` for any other.
fn occurrence(buf: &[u8]) -> Option<Option<Occurrence<'_>>> {
    let mut line = None;
    let mut symbol = "";
    let mut roles = 0;
    for field in fields(buf) {
        match field? {
            (1, Value::Bytes(packed)) => {
                let mut at = 0;
                line = Some(varint(packed, &mut at)?);
            }
            (1, Value::Varint(value)) if line.is_none() => line = Some(value),
            (2, Value::Bytes(bytes)) => symbol = std::str::from_utf8(bytes).ok()?,
            (3, Value::Varint(value)) => roles = value,
            _ => {}
        }
    }
    if callable_name(symbol).is_none() {
        return Some(None);
    }
    Some(Some(Occurrence {
        line: u32::try_from(line?).ok()?.checked_add(1)?,
        symbol,
        definition: roles & ROLE_DEFINITION != 0,
    }))
}

/// The name of a function or method symbol (`rust-analyzer cargo demo 0.1.0 sql/query().` →
/// `query`, `` …/Foo#`new`(). `` → `new`); `None` for a type, a field, a local.
pub fn callable_name(symbol: &str) -> Option<&str> {
    if symbol.starts_with("local ") {
        return None;
    }
    let head = symbol.strip_suffix(").")?;
    let open = head.rfind('(')?;
    let before = &head[..open];
    if let Some(quoted) = before.strip_suffix('`') {
        let start = quoted.rfind('`')?;
        return Some(&quoted[start + 1..]);
    }
    let start = before
        .rfind(['/', '#', '.', ' ', ']'])
        .map_or(0, |separator| separator + 1);
    let name = &before[start..];
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::{callable_name, documents};

    #[test]
    fn callable_names() {
        assert_eq!(
            callable_name("rust-analyzer cargo demo 0.1.0 sql/query()."),
            Some("query")
        );
        assert_eq!(
            callable_name("rust-analyzer cargo demo 0.1.0 a/Thing#ping()."),
            Some("ping")
        );
        assert_eq!(
            callable_name("rust-analyzer cargo demo 0.1.0 a/Thing#`new`()."),
            Some("new")
        );
        assert_eq!(
            callable_name("scip-typescript npm app 1.0 src/`a.ts`/f(+1)."),
            Some("f")
        );
        assert_eq!(
            callable_name("rust-analyzer cargo m 0.0.0 lib/impl#[`TyCtxt<'tcx>`]dcx()."),
            Some("dcx")
        );
        assert_eq!(
            callable_name("rust-analyzer cargo demo 0.1.0 a/Thing#"),
            None
        );
        assert_eq!(callable_name("local 7"), None);
    }

    /// Protobuf bytes for a length-delimited field.
    fn bytes_field(number: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![(number << 3) | 2];
        let mut len = payload.len();
        while len >= 0x80 {
            out.push((len as u8 & 0x7f) | 0x80);
            len >>= 7;
        }
        out.push(len as u8);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn reads_documents_and_callable_occurrences() {
        let symbol = b"rust-analyzer cargo demo 0.1.0 a/run().";
        let mut definition = bytes_field(1, &[4, 7, 10]);
        definition.extend(bytes_field(2, symbol));
        definition.extend([3 << 3, 1]);
        let mut reference = bytes_field(1, &[9, 4, 7]);
        reference.extend(bytes_field(2, symbol));
        let mut not_callable = bytes_field(1, &[2, 0, 3]);
        not_callable.extend(bytes_field(2, b"rust-analyzer cargo demo 0.1.0 a/Thing#"));
        let mut document = bytes_field(1, b"src/a.rs");
        document.extend(bytes_field(2, &definition));
        document.extend(bytes_field(2, &reference));
        document.extend(bytes_field(2, &not_callable));
        let index = bytes_field(2, &document);

        let docs = documents(&index).unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].path, "src/a.rs");
        let lines: Vec<(u32, bool)> = docs[0]
            .occurrences
            .iter()
            .map(|o| (o.line, o.definition))
            .collect();
        assert_eq!(lines, vec![(5, true), (10, false)]);
    }
}
