//! Method names a language's standard library defines.
//!
//! A member call whose receiver has no known type (`items.map(f)` on an
//! untyped `items`, `[a, b].map(f)`, `self.buf.append(x)`) more likely runs
//! the standard library's method of that name than the one project method
//! sharing it (`RGBA::map`, `cache::append`): such a call is not guessed at.
//! The lists are generated from the language's own declarations (see
//! `tests/library_method_names.rs`, and `tests/std_method_names.rs` for Rust).

use super::python_library_methods::PYTHON_LIBRARY_METHODS;
use super::std_methods::is_std_method_name;
use super::typescript_library_methods::TYPESCRIPT_LIBRARY_METHODS;
use crate::types::Language;

/// `language`'s standard library defines a method `name`.
pub(super) fn is_library_method_name(language: Language, name: &str) -> bool {
    match language {
        Language::Typescript | Language::Tsx | Language::Javascript | Language::Jsx => {
            TYPESCRIPT_LIBRARY_METHODS.binary_search(&name).is_ok()
        }
        Language::Python => PYTHON_LIBRARY_METHODS.binary_search(&name).is_ok(),
        Language::Rust => is_std_method_name(name),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{PYTHON_LIBRARY_METHODS, TYPESCRIPT_LIBRARY_METHODS};

    /// `binary_search` needs both lists sorted and free of duplicates.
    #[test]
    fn library_method_lists_are_sorted_and_unique() {
        for list in [TYPESCRIPT_LIBRARY_METHODS, PYTHON_LIBRARY_METHODS] {
            assert!(list.windows(2).all(|pair| pair[0] < pair[1]));
        }
    }
}
