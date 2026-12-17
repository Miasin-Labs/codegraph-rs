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
`namespace`/`switch` "functions", Kotlin `fun interface`; Swift (tree-sitter-swift 0.7.4)
`defer { .. }` (a call of `defer` with a trailing closure), `unsafe (a, b) = ..`, `#if
_runtime(..)` conditions: calls whose callee can name no function, so none is recorded
(`calls.rs::is_swift_callee`; the calls inside them are); 0.7.3 lost every function with a
`#_name` default (`#_sourceLocation`). The fix is a grammar
bump, not an extractor branch. Macro **expansion** is also out of scope —
tree-sitter parses tokens, so symbols *generated* by a `macro_rules!`
invocation are never extracted (only the macro def + the call site are).
`NodeKind` now has **27** variants (`Macro` for `macro_rules!` defs, `Section`
for Markdown headings).

## Swift declarations and calls

- **Initializers** (`languages/swift.rs`): an `init` is a method named `init`; a `deinit` is not
  a node (nothing calls it).
- **Signatures**: what is written between the name and the body (`(_ x: T) throws -> Int`;
  `?(..)` for a failable `init?`); parameters are not a grammar field.
- **Calls** (`calls.rs`): `items[i]` parses as a call whose arguments open with `[`, a
  subscript, and records nothing; `!self.isNil(k)` parses as `(!self.isNil)(k)` and records
  `isNil` on `self`.

## C/C++ names, macros and calls

- **A declarator's name** (`tree_sitter_wrapper/context.rs::declared_name`): through
  `pointer_declarator`, `reference_declarator`, `function_declarator`, `array_declarator` and
  `parenthesized_declarator` to the identifier: `const T &f()` is `f`, `void (*cb)(int)` is
  `cb`, `char buf[N]` is `buf`; a conversion operator is `operator T` (out of line too,
  `c_cpp.rs::extract_cpp_qualified_method_name`).
- **`static`** (`has_static_specifier`) fills `is_static`: internal linkage for a free function,
  a class-level member inside a class.
- **Macros** (`visit_macro_definition`): a function-like `#define F(x) …` or a valued `#define N
  42` is a `macro` node; a bare `#define GUARD_H` is not; a name defined again within the last
  32 nodes (the `#else` of `#ifndef NDEBUG`) keeps its first node, so calls are not ambiguous.
- **Calls** (`calls.rs::cpp_callee`): template arguments are dropped (`make<T>(..)` → `make`,
  `a.template build<T>(..)` → `a.build`; an operator's `<` is its name); `static_cast`,
  `reinterpret_cast`, `const_cast`, `dynamic_cast` record no call.
- **`.inc`** (`grammars.rs`): PHP when it contains `<?php` (Drupal), else C++ or C by the `.h`
  heuristic (LLVM's `Unix/Path.inc`, generated tables).
- **Namespaces** (`traversal.rs::visit_cpp_namespace`, `TreeSitterExtractor::cpp_namespaces`):
  `namespace a { namespace b::c {` qualifies what it holds `a::b::c::…`, an out-of-line `Foo::f`
  written inside one too (`in_namespaces`); an anonymous namespace adds nothing. A definition
  written under `using namespace` at file scope keeps the qualifier it is written with. A
  namespace block split across `#if` branches does not parse as one and qualifies nothing.
- **Members**: a member function declared in a class body (a `field_declaration`, or a
  `declaration` for a constructor, destructor or conversion) is a `method` with its `signature`
  and `decorators` `virtual`, `pure` (`= 0`), `override`, `final` (`cpp_virtual_specifiers`); a
  pointer to a function (`void (*cb)(int)`) stays a field. `cpp-override` links a virtual base
  method to the same-named method of each class or struct deriving from it.
- **Constructions** (`calls.rs`): a constructor's initializers are calls marked
  `baseInitializer`; in a block, `T x(..)`/`T x{..}` (and `T x(k)`, which parses as a function
  declaration) instantiates `T`, and every by-value local runs `~T` at the block's closing brace
  (marked `scopeExit`); `a op= b` is an operator call like `a op b` (marked `operatorCall`).
  Resolution drops each of these markers' references that resolve nowhere.
- **In a function body** (`body_traversal.rs`): a `#define` is a macro node as at file scope;
  `auto f = [&](..) { .. };` is a `function` named `f` nested in its holder, owning its body's
  calls (`extract_cpp_named_lambda`). A lambda passed or called in place stays part of its holder.
- **Attributed classes** (`preprocess/cpp.rs::blank_cpp_export_macros`): an all-caps macro after
  `class`/`struct` is blanked, `[[attributes]]` after it too (`class LLVM_GSL_POINTER [[nodiscard]]
  ArrayRef`), so the class parses under its own name.
- **Inherited methods** (resolution, `receiver/typed.rs`, `call_target::cpp_lineage`): `recv.m()`
  on a type without its own `m`, and `Derived::m()` with no `Derived::m`, land on the nearest base
  that declares `m`, bases read from the class headers.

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
