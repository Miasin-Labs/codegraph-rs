mod cpp;
mod go;
mod jvm;
mod local;
mod own;
mod php;
mod rust;
mod typed;

pub(super) use cpp::infer_cpp_receiver_type;
#[cfg(test)]
pub(super) use cpp::normalize_cpp_type_name;
pub(super) use go::match_go_field_chain_call;
pub(super) use jvm::infer_java_field_receiver_type;
pub(super) use local::infer_local_receiver_type;
pub(crate) use local::infer_receiver_type_from_declaration;
pub(super) use own::{
    BareCall,
    bare_call_reaches,
    match_own_instance_call,
    match_swift_self_type_call,
};
pub(crate) use php::match_access as match_php_access;
pub(super) use php::match_instance_call as match_php_instance_call;
pub(super) use rust::{
    Dispatch,
    MAX_AUTODEREF,
    RustType,
    external_path,
    file_is_module,
    fn_local_uses,
    generic_param,
    in_workspace_crate,
    infer_rust_chain_type,
    infer_rust_receiver_type,
    is_deref_wrapper,
    is_local_at_call,
    project_crate_dir,
    resolve_type,
    self_field_receiver_type,
};
pub(crate) use typed::resolve_method_on_type;
