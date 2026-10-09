//! The models' on-disk form: one tab-separated line per model, `#` lines
//! are comments.
//!
//! ```text
//! role  namespace  type  subtypes  name  arity  input  output  kind  flags
//! sink  java.sql   Statement  1  executeQuery  -  arg0  -  sql-injection  -
//! ```
//!
//! `subtypes` is `0`/`1`, `arity`, `input` and `output` are `-` when
//! absent, positions are [`Pos::render`]'s, and `flags` holds `g`
//! (generated), `a` (approximate), `T`/`F` (a guard's accepting value), or
//! `-`. [`Fact`]s share the columns under their own roles, flags `-`.

use super::facts::{Fact, FactRole};
use super::{Model, Pos, Role};

/// The column names, as the header line writes them.
const HEADER: &str = "# role\tnamespace\ttype\tsubtypes\tname\tarity\tinput\toutput\tkind\tflags";

/// Models read from `text`; malformed lines and facts are skipped.
pub fn parse_models(text: &str) -> Vec<Model> {
    rows(text).filter_map(parse_model).collect()
}

/// Facts read from `text`; malformed lines and models are skipped.
pub fn parse_facts(text: &str) -> Vec<Fact> {
    rows(text).filter_map(parse_fact).collect()
}

fn rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect::<Vec<&str>>())
        .filter(|fields| fields.len() == 10)
}

fn position(text: &str) -> Option<Option<Pos>> {
    if text == "-" {
        Some(None)
    } else {
        Pos::parse(text).map(Some)
    }
}

fn arity(text: &str) -> Option<Option<u8>> {
    match text {
        "-" => Some(None),
        n => n.parse().ok().map(Some),
    }
}

fn parse_fact(fields: Vec<&str>) -> Option<Fact> {
    Some(Fact {
        role: FactRole::parse(fields[0])?,
        namespace: fields[1].to_string(),
        type_name: fields[2].to_string(),
        subtypes: fields[3] == "1",
        name: fields[4].to_string(),
        arity: arity(fields[5])?,
        input: position(fields[6])?,
        output: position(fields[7])?,
        kind: fields[8].to_string(),
    })
}

fn parse_model(fields: Vec<&str>) -> Option<Model> {
    let flags = fields[9];
    Some(Model {
        role: Role::parse(fields[0])?,
        namespace: fields[1].to_string(),
        type_name: fields[2].to_string(),
        subtypes: fields[3] == "1",
        name: fields[4].to_string(),
        arity: arity(fields[5])?,
        input: position(fields[6])?,
        output: position(fields[7])?,
        kind: fields[8].to_string(),
        accepting: if flags.contains('T') {
            Some(true)
        } else if flags.contains('F') {
            Some(false)
        } else {
            None
        },
        generated: flags.contains('g'),
        approximate: flags.contains('a'),
    })
}

/// `preamble` (each line a `#` comment) and the header line.
fn header(preamble: &str) -> String {
    let mut out = String::new();
    for line in preamble.lines() {
        out.push_str("# ");
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(HEADER);
    out.push('\n');
    out
}

fn render(pos: &Option<Pos>) -> String {
    pos.as_ref().map_or("-".to_string(), Pos::render)
}

/// `facts` as lines, after `preamble`.
pub fn write_facts(preamble: &str, facts: &[Fact]) -> String {
    let mut out = header(preamble);
    for fact in facts {
        let fields = [
            fact.role.as_str().to_string(),
            fact.namespace.clone(),
            fact.type_name.clone(),
            if fact.subtypes { "1" } else { "0" }.to_string(),
            fact.name.clone(),
            fact.arity.map_or("-".to_string(), |n| n.to_string()),
            render(&fact.input),
            render(&fact.output),
            fact.kind.clone(),
            "-".to_string(),
        ];
        out.push_str(&fields.join("\t"));
        out.push('\n');
    }
    out
}

/// `models` as lines, after `preamble`.
pub fn write_models(preamble: &str, models: &[Model]) -> String {
    let mut out = header(preamble);
    for model in models {
        let mut flags = String::new();
        if model.generated {
            flags.push('g');
        }
        if model.approximate {
            flags.push('a');
        }
        match model.accepting {
            Some(true) => flags.push('T'),
            Some(false) => flags.push('F'),
            None => {}
        }
        if flags.is_empty() {
            flags.push('-');
        }
        let fields = [
            model.role.as_str().to_string(),
            model.namespace.clone(),
            model.type_name.clone(),
            if model.subtypes { "1" } else { "0" }.to_string(),
            model.name.clone(),
            model.arity.map_or("-".to_string(), |n| n.to_string()),
            render(&model.input),
            render(&model.output),
            model.kind.clone(),
            flags,
        ];
        out.push_str(&fields.join("\t"));
        out.push('\n');
    }
    out
}
