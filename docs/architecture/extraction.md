# Extraction

What extraction records and where it stops. Binding rules: CLAUDE.md
"Extraction".

## Grammar limits

**Extraction is bounded by the pinned tree-sitter grammar.** A grammar that
can't parse some (usually *nightly/unstable*) syntax misparses that item and
degrades extraction for it alone. Known, test-pinned Rust cases (all on
tree-sitter-rust 0.24): `const trait` (no trait node; required methods hoisted
to bare fns — `rust_const_trait_is_a_known_grammar_limitation`), **trait
aliases** `pub trait X = A + B;` (no node; upstream #229) and **declarative
macros 2.0** `pub macro m {…}` (no node; upstream #45) —
`rust_trait_alias_and_macro2_are_known_grammar_limitations`. (`const impl`,
`~const` bounds, let-else, GATs, const generics, raw idents, `gen` blocks,
safe/unsafe `extern`, auto traits, and doc comments all parse fine — don't add
extractor branches for them.) Other languages: C/C++ macro-confused
`namespace`/`switch` "functions", Kotlin `fun interface`. The fix is a grammar
bump, not an extractor branch. Macro **expansion** is also out of scope —
tree-sitter parses tokens, so symbols *generated* by a `macro_rules!`
invocation are never extracted (only the macro def + the call site are).
`NodeKind` now has **27** variants (`Macro` for `macro_rules!` defs, `Section`
for Markdown headings).

## Rust receiver text

**Rust method calls on a non-identifier receiver carry `receiverDropped`**
(`v.iter().next()` reaches resolution as bare `next`) **and the receiver as
compact text** in `receiver` metadata
(`extraction/languages/rust/receiver_text.rs`, also for macro-token calls:
whitespace/comments gone, a method call's args `()`/`(..)`, a tuple `(..,..)`,
≤200 bytes or not recorded; changing it bumps `EXTRACTION_VERSION`).
Resolution types that chain link by link (`infer_rust_chain_type`) instead of
re-reading the file; a chain it cannot type falls back to the name rules
below.

## Rust functions passed by name, and attributes

**A lowercase path passed as a call argument** (`map_err(db_error)`, `map(crate::util::trim)`)
is a `References` reference marked `fnValue` at the path's own position
(`LanguageExtractor::extract_value_arguments`, `ValueArgument`). Extraction cannot tell a fn
from a local; resolution does: a marked bare name resolves by the bare-call rules
(`rust_call::Syntax::Bare`: locals shadow items, the name must be bound in scope by a module
item, `use`, glob or enclosing-body item, never a same-named fn elsewhere in the crate), the
framework and import strategies are skipped, the target must be a function or method, and a
marked reference that resolves to nothing (a local passed on) leaves `unresolved_refs`
(`resolver/persist.rs::settled_keys`). Local-binding detection is `is_local_at_call`'s: a
closure parameter used inside a multi-line struct literal can still be taken for an item.

**A Rust declaration's outer attributes are its `decorators`**: the `#[..]` items right
before it (doc comments between skipped) as written inside the brackets, whitespace collapsed:
`["test"]`, `["cfg(test)"]`, `["tokio::test(flavor = \"current_thread\")"]`, read from the
per-file sibling index (`siblings.rs::preceding_attributes`).

## Rust item names

**Rust extraction keeps what names a Rust item**: a path type is one reference
to the whole path (`fmt::Result`, `D::Error`, `crate::a::B` — never a bare
`Result`), `Iterator<Item = T>` references `T` only; an impl's associated
`type`/`const` is qualified by its Self type even when that type is borrowed,
generic or in another file (`impl Visitor for Map<K, V>` -> `Map::Value`,
never a bare module-level `Value`), and `impl Tr for a::B`/`&mut B` gets its
implements edge; a `const`/`static` initializer's calls (closures too) are the
item's; `x.m::<T>()` inside macro arguments is a call; route handlers keep
their path (`get(api::list)` -> `api::list`).
