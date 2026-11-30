//! Zero-dependency CLI argument parsing for `petal-browser`.

use crate::allocator::{AllocatorKind, JEMALLOC_LINUX_CONF};

/// Parsed command-line action requested by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    /// Print version and architecture summary, then exit 0.
    PrintVersion,
    /// Print usage help, then exit 0.
    PrintHelp,
    /// Open the interactive Windows browser.
    #[cfg(windows)]
    Browse,
    /// Launch a zero-renderer idle bootstrap session.
    RunBootstrap,
}

/// Parses command-line arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    #[cfg(windows)]
    let mut action = CliAction::Browse;
    #[cfg(not(windows))]
    let mut action = CliAction::RunBootstrap;
    for raw in args {
        match raw.as_ref() {
            "--version" | "-V" => return Ok(CliAction::PrintVersion),
            "--help" | "-h" => return Ok(CliAction::PrintHelp),
            "--mock" | "--headless" | "--bootstrap" => action = CliAction::RunBootstrap,
            other => return Err(format!("unrecognized argument: {other}")),
        }
    }
    Ok(action)
}

/// Formats the canonical `--version` banner for `petal-browser`.
pub fn format_version_banner() -> String {
    format!(
        "petal-browser {} (engine={}, allocator={}, linux-jemalloc={})",
        env!("CARGO_PKG_VERSION"),
        if cfg!(windows) {
            "webview2"
        } else {
            "headless"
        },
        AllocatorKind::active().as_str(),
        JEMALLOC_LINUX_CONF,
    )
}

/// Formats the concise `--help` usage text.
pub fn format_help_text() -> &'static str {
    "Petal Browser — native desktop browser with Rust control plane\n\n\
     USAGE:\n    petal-browser [OPTIONS]\n\n\
     OPTIONS:\n    -V, --version    Print version and allocator/engine build metadata\n    \
     -h, --help       Print this help message\n    \
     --mock, --headless, --bootstrap  Run a zero-renderer idle startup verification session\n"
}
