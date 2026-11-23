//! Glyph selection for CLI output.
//!
//! On Windows, console output is interpreted via the active output
//! codepage. PowerShell 5.1 and cmd.exe default to OEM codepages
//! (CP437, CP936, ...), so UTF-8 bytes written to the console render
//! as mojibake (see #168). The shimmer worker is hit hardest because
//! it writes raw bytes to stdout (no TTY-aware encoding conversion)
//! to keep animation smooth while the main thread is blocked in
//! SQLite. To stay readable everywhere, we fall back to ASCII glyphs
//! whenever the terminal is not known to handle UTF-8.
//!
//! Detection is intentionally simple:
//!   - `CODEGRAPH_ASCII=1`  -> ASCII (escape hatch for any terminal)
//!   - `CODEGRAPH_UNICODE=1` -> Unicode (opt-in on Windows)
//!   - Windows              -> ASCII by default
//!   - Linux kernel console (`TERM=linux`) -> ASCII
//!   - Everything else      -> Unicode

use std::sync::Mutex;

/// Whether the current terminal is known to handle UTF-8 output.
pub fn supports_unicode() -> bool {
    unicode_from(|key| std::env::var(key).ok())
}

/// [`supports_unicode`] over the environment `var` reads.
fn unicode_from(var: impl Fn(&str) -> Option<String>) -> bool {
    if var("CODEGRAPH_ASCII").as_deref() == Some("1") {
        return false;
    }
    if var("CODEGRAPH_UNICODE").as_deref() == Some("1") {
        return true;
    }
    if cfg!(windows) {
        return false;
    }
    var("TERM").as_deref() != Some("linux")
}

fn glyphs_for(unicode: bool) -> &'static Glyphs {
    if unicode {
        &UNICODE_GLYPHS
    } else {
        &ASCII_GLYPHS
    }
}

/// The glyph table used by CLI/progress output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glyphs {
    pub ok: &'static str,
    pub err: &'static str,
    pub info: &'static str,
    pub warn: &'static str,
    pub spinner: &'static [&'static str],
    pub bar_filled: &'static str,
    pub bar_empty: &'static str,
    pub rail: &'static str,
    pub phase_done: &'static str,
    pub dash: &'static str,
    pub h_line: &'static str,
    pub tree_branch: &'static str,
    pub tree_last: &'static str,
    pub tree_pipe: &'static str,
}

pub static UNICODE_GLYPHS: Glyphs = Glyphs {
    ok: "✓",
    err: "✗",
    info: "ℹ",
    warn: "⚠",
    spinner: &["·", "✢", "✳", "✶", "✻", "✽"],
    bar_filled: "█",
    bar_empty: "░",
    rail: "│",
    phase_done: "◆",
    dash: "—",
    h_line: "─",
    tree_branch: "├── ",
    tree_last: "└── ",
    tree_pipe: "│   ",
};

pub static ASCII_GLYPHS: Glyphs = Glyphs {
    ok: "[OK]",
    err: "[ERR]",
    info: "[i]",
    warn: "[!]",
    spinner: &[".", "*", "+", "x", "o", "O"],
    bar_filled: "#",
    bar_empty: "-",
    rail: "|",
    phase_done: "*",
    dash: "-",
    h_line: "-",
    tree_branch: "|-- ",
    tree_last: "`-- ",
    tree_pipe: "|   ",
};

static CACHED: Mutex<Option<&'static Glyphs>> = Mutex::new(None);

/// Get the glyph set for the current terminal (cached after first call).
pub fn get_glyphs() -> &'static Glyphs {
    let mut cached = CACHED.lock().unwrap_or_else(|e| e.into_inner());
    if cached.is_none() {
        *cached = Some(glyphs_for(supports_unicode()));
    }
    cached.unwrap()
}

#[cfg(test)]
mod tests {
    //! Glyph fallback / Unicode-support detection.
    //!
    //! Pinned because the matrix is small and the consequence of regression
    //! is highly visible: shimmer-worker output on Windows mojibakes when
    //! UTF-8 glyphs are written raw to stdout (see #168). The detection
    //! + ASCII fallback is the contract that prevents this.
    //!
    //! The platform cannot be faked, so platform-specific cases are gated
    //! with #[cfg(windows)] / #[cfg(not(windows))] and only run on their
    //! real platform.

    use super::*;

    /// The environment `vars` describes (anything else unset).
    fn env(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |key| {
            vars.iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        }
    }

    #[cfg(windows)]
    #[test]
    fn unicode_is_off_on_windows_by_default() {
        assert!(!unicode_from(env(&[])));
        assert!(std::ptr::eq(
            glyphs_for(unicode_from(env(&[]))),
            &ASCII_GLYPHS
        ));
    }

    // The implementation has no macOS/Linux split beyond TERM.
    #[cfg(not(windows))]
    #[test]
    fn unicode_is_on_on_unix_by_default() {
        assert!(unicode_from(env(&[])));
        let g = glyphs_for(unicode_from(env(&[])));
        assert!(std::ptr::eq(g, &UNICODE_GLYPHS));
        assert_eq!(g.ok, "✓");
        assert_eq!(g.rail, "│");
        assert_eq!(g.phase_done, "◆");
        assert_eq!(g.dash, "—");
    }

    #[cfg(not(windows))]
    #[test]
    fn unicode_is_off_on_the_linux_kernel_console() {
        assert!(!unicode_from(env(&[("TERM", "linux")])));
    }

    // The env check precedes the platform check, so these hold everywhere.
    #[test]
    fn codegraph_unicode_opts_in() {
        assert!(unicode_from(env(&[("CODEGRAPH_UNICODE", "1")])));
    }

    #[test]
    fn codegraph_ascii_opts_out() {
        assert!(!unicode_from(env(&[("CODEGRAPH_ASCII", "1")])));
        let g = glyphs_for(false);
        assert_eq!(g.ok, "[OK]");
        assert_eq!(g.rail, "|");
        assert_eq!(g.phase_done, "*");
        assert_eq!(g.dash, "-");
    }

    #[test]
    fn codegraph_ascii_takes_precedence_over_codegraph_unicode() {
        assert!(!unicode_from(env(&[
            ("CODEGRAPH_ASCII", "1"),
            ("CODEGRAPH_UNICODE", "1")
        ])));
    }

    #[test]
    fn get_glyphs_caches_the_result() {
        assert!(std::ptr::eq(get_glyphs(), get_glyphs()));
    }

    /// Field-by-field view of a glyph set, for the tests below.
    fn glyph_entries(g: &Glyphs) -> Vec<(&'static str, String)> {
        vec![
            ("ok", g.ok.to_string()),
            ("err", g.err.to_string()),
            ("info", g.info.to_string()),
            ("warn", g.warn.to_string()),
            ("spinner", g.spinner.join("")),
            ("bar_filled", g.bar_filled.to_string()),
            ("bar_empty", g.bar_empty.to_string()),
            ("rail", g.rail.to_string()),
            ("phase_done", g.phase_done.to_string()),
            ("dash", g.dash.to_string()),
            ("h_line", g.h_line.to_string()),
            ("tree_branch", g.tree_branch.to_string()),
            ("tree_last", g.tree_last.to_string()),
            ("tree_pipe", g.tree_pipe.to_string()),
        ]
    }

    #[test]
    fn ascii_and_unicode_sets_fill_every_field() {
        let ascii = glyph_entries(&ASCII_GLYPHS);
        let unicode = glyph_entries(&UNICODE_GLYPHS);
        assert_eq!(ascii.len(), unicode.len());
        for ((ak, av), (uk, uv)) in ascii.iter().zip(unicode.iter()) {
            assert_eq!(ak, uk);
            assert!(!av.is_empty(), "ASCII_GLYPHS.{ak} is empty");
            assert!(!uv.is_empty(), "UNICODE_GLYPHS.{uk} is empty");
        }
    }

    #[test]
    fn ascii_glyphs_are_all_7_bit_ascii() {
        for (key, value) in glyph_entries(&ASCII_GLYPHS) {
            for ch in value.chars() {
                assert!(
                    (ch as u32) < 128,
                    "ASCII_GLYPHS.{key} contains non-ASCII char U+{:04X}",
                    ch as u32
                );
            }
        }
    }

    #[test]
    fn ascii_spinner_has_same_frame_count_as_unicode_spinner() {
        assert_eq!(ASCII_GLYPHS.spinner.len(), UNICODE_GLYPHS.spinner.len());
    }
}
