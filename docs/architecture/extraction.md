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
for Markdown headings); `map_node_kind` (analysis bridge) maps both to `None`
— neither is callable analysis code.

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
