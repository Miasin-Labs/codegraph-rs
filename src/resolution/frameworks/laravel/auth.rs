//! Laravel's authenticated user. `Auth::user()`, `auth()->user()`,
//! `request()->user()`, `$request->user()` and a form request's
//! `$this->user()` return the model `config/auth.php` names for its user
//! provider (`App\Models\User` when that file names none).

use std::sync::{Arc, LazyLock};

use regex::Regex;

use crate::resolution::php_classes::{Lineage, class_named};
use crate::resolution::types::ResolutionContext;
use crate::types::Node;

const AUTH_CONFIG: &str = "config/auth.php";
const DEFAULT_USER_MODEL: &str = "App\\Models\\User";
/// The facade a static `Auth::user()` goes through, written or imported.
const AUTH_FACADES: &[&str] = &["Auth", "Illuminate\\Support\\Facades\\Auth"];
/// Classes whose `user()` is the authenticated user.
const REQUEST_CLASSES: &[&str] = &[
    "Illuminate\\Foundation\\Http\\FormRequest",
    "Illuminate\\Http\\Request",
];

static PROVIDER_MODEL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"'model'\s*=>\s*(?:env\([^,]*,\s*)?\\?([A-Za-z_][\w\\]*)::class")
        .expect("valid provider model regex")
});

/// Whether the qualified class name is the `Auth` facade.
pub(crate) fn is_auth_facade(qualified: &str) -> bool {
    AUTH_FACADES.contains(&qualified.trim_start_matches('\\'))
}

/// Whether the qualified class name is Laravel's request.
pub(crate) fn is_request_class(qualified: &str) -> bool {
    REQUEST_CLASSES.contains(&qualified.trim_start_matches('\\'))
}

/// Whether instances of `lineage`'s class are requests.
pub(crate) fn is_request(lineage: &Lineage) -> bool {
    lineage
        .external_parent
        .as_deref()
        .is_some_and(is_request_class)
}

/// The project model the user provider names.
pub(crate) fn user_model(context: &dyn ResolutionContext) -> Option<Node> {
    let name = context.get_file_derived(AUTH_CONFIG, "laravel-user-model", &mut || {
        let configured = context.read_file_arc(AUTH_CONFIG).and_then(|source| {
            PROVIDER_MODEL_RE
                .captures(&source)
                .map(|captures| captures[1].to_string())
        });
        Arc::new(configured.unwrap_or_else(|| DEFAULT_USER_MODEL.to_string()))
    });
    let name = name.downcast_ref::<String>()?;
    class_named(&format!("\\{name}"), AUTH_CONFIG, 1, context)
}
