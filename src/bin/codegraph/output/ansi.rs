// =============================================================================
// ANSI Color Helpers
// =============================================================================

pub(crate) const RESET: &str = "\x1b[0m";
pub(crate) const DIM: &str = "\x1b[2m";
pub(crate) const RED: &str = "\x1b[31m";
pub(crate) const GREEN: &str = "\x1b[32m";
pub(crate) const YELLOW: &str = "\x1b[33m";
pub(crate) const BLUE: &str = "\x1b[34m";

pub(crate) fn red(s: &str) -> String {
    format!("{RED}{s}{RESET}")
}
pub(crate) fn green(s: &str) -> String {
    format!("{GREEN}{s}{RESET}")
}
pub(crate) fn yellow(s: &str) -> String {
    format!("{YELLOW}{s}{RESET}")
}
pub(crate) fn blue(s: &str) -> String {
    format!("{BLUE}{s}{RESET}")
}
