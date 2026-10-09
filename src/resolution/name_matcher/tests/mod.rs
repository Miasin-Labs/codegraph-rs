mod apex;
mod call_target;
mod exact;
mod file;
mod fixture;
mod fuzzy;
mod guesses;
mod qualified;
mod receiver;
mod rust_call;
mod rust_chain;
mod rust_module_path;
mod rust_newtype;
mod rust_path;
mod rust_receiver;
mod rust_type_inference;
mod rust_use_tree;
mod std_methods;

use fixture::{Fixture, make_ref, node};

use super::receiver::normalize_cpp_type_name;
use super::support::split_camel_case;
use super::{match_by_exact_name, match_by_qualified_name, match_method_call, match_reference};
