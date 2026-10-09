//! Stable sentinel strings the context builder emits into its markdown, so
//! consumers of a context response can recognise them. Keep this file
//! import-free.

/// Heading that leads the low-confidence handoff appended to a context
/// response when the query resolved only to weak/isolated matches. Changing the
/// text breaks consumers that detect it.
pub const LOW_CONFIDENCE_MARKER: &str = "### ⚠️ Low-confidence match";
