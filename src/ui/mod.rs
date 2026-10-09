//! Terminal UI — glyph selection and the shimmer progress display.

pub mod glyphs;
pub mod shimmer_progress;
pub mod types;

pub use glyphs::{
    _reset_glyphs_cache,
    ASCII_GLYPHS,
    Glyphs,
    UNICODE_GLYPHS,
    get_glyphs,
    supports_unicode,
};
pub use shimmer_progress::{IndexProgress, ShimmerProgress, create_shimmer_progress};
pub use types::{ShimmerMainMessage, ShimmerWorkerMessage};
