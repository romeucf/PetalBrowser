//! Zero-dependency CLI argument parsing for `petal-browser`.

use std::fmt::Write as _;
use std::path::Path;

use crate::allocator::{AllocatorKind, JEMALLOC_LINUX_CONF};

/// Parsed command-line action requested by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    /// Print version and architecture summary, then exit 0.
    PrintVersion,
    /// Print usage help, then exit 0.
    PrintHelp,
    /// Open the interactive Windows browser with optional initial URLs/files.
    #[cfg(windows)]
    Browse {
        /// Initial URLs or local file URIs passed via the shell or command line.
        urls: Vec<String>,
        /// Whether `--new-window` requested opening a separate browser window.
        new_window: bool,
    },
    /// Register Petal Browser capabilities under `HKEY_CURRENT_USER` and exit 0.
    #[cfg(windows)]
    RegisterDefaultBrowser,
    /// Register Petal Browser and open Windows Default Apps settings, then exit 0.
    #[cfg(windows)]
    SetDefaultBrowser,
    /// Launch a zero-renderer idle bootstrap session.
    RunBootstrap,
}

/// Normalizes a command-line URL or local file path passed from the OS shell.
pub fn normalize_external_target(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("about:")
        || lower.starts_with("petal://")
    {
        return Some(trimmed.to_owned());
    }
    if let Some(file_uri) = windows_path_to_file_uri(trimmed) {
        return Some(file_uri);
    }
    let candidate = Path::new(trimmed);
    if candidate.is_file()
        && let Ok(abs) = std::fs::canonicalize(candidate)
    {
        let abs_str = abs.to_string_lossy();
        let stripped = abs_str.strip_prefix(r"\\?\").unwrap_or(&abs_str);
        if let Some(uri) = windows_path_to_file_uri(stripped) {
            return Some(uri);
        }
        let encoded = encode_file_path(stripped);
        return Some(format!("file://{encoded}"));
    }
    Some(trimmed.to_owned())
}

fn windows_path_to_file_uri(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        let normalized = raw.replace('\\', "/");
        return Some(format!("file:///{}", encode_file_path(&normalized)));
    }
    if let Some(unc_rest) = raw.strip_prefix(r"\\") {
        let normalized = unc_rest.replace('\\', "/");
        return Some(format!("file://{}", encode_file_path(&normalized)));
    }
    None
}

fn encode_file_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.as_bytes() {
        if matches!(
            byte,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':'
        ) {
            out.push(char::from(*byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Parses command-line arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut urls = Vec::new();
    let mut after_double_dash = false;
    let mut expect_single_arg = false;
    let mut force_bootstrap = false;
    #[cfg_attr(not(windows), allow(unused_mut, unused_variables))]
    let mut new_window = false;

    for raw in args {
        let arg = raw.as_ref();
        if after_double_dash || expect_single_arg {
            expect_single_arg = false;
            if let Some(url) = normalize_external_target(arg) {
                urls.push(url);
            }
            continue;
        }
        match arg {
            "--" => after_double_dash = true,
            "--version" | "-V" => return Ok(CliAction::PrintVersion),
            "--help" | "-h" => return Ok(CliAction::PrintHelp),
            "--mock" | "--headless" | "--bootstrap" => force_bootstrap = true,
            "--new-window" => new_window = true,
            "--single-argument" => expect_single_arg = true,
            #[cfg(windows)]
            "--register-default" => return Ok(CliAction::RegisterDefaultBrowser),
            #[cfg(windows)]
            "--make-default" | "--set-default-browser" => return Ok(CliAction::SetDefaultBrowser),
            other if other.starts_with('-') => {
                return Err(format!("unrecognized argument: {other}"));
            }
            target => {
                if let Some(url) = normalize_external_target(target) {
                    urls.push(url);
                }
            }
        }
    }

    if !force_bootstrap {
        #[cfg(windows)]
        return Ok(CliAction::Browse { urls, new_window });
    }
    Ok(CliAction::RunBootstrap)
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
     USAGE:\n    petal-browser [OPTIONS] [URL_OR_FILE ...]\n\n\
     OPTIONS:\n    -V, --version          Print version and allocator/engine build metadata\n    \
     -h, --help             Print this help message\n    \
     --register-default     Register Petal Browser URL/file handlers on Windows\n    \
     --make-default         Register and open Windows Default Apps settings\n    \
     --mock, --headless, --bootstrap  Run a zero-renderer idle startup verification session\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_urls_and_windows_file_paths() {
        assert_eq!(
            normalize_external_target("https://petal.invalid/test?a=1").as_deref(),
            Some("https://petal.invalid/test?a=1")
        );
        assert_eq!(
            normalize_external_target(r"C:\Users\Test\my page.html").as_deref(),
            Some("file:///C:/Users/Test/my%20page.html")
        );
        assert_eq!(
            normalize_external_target(r"\\server\share\index.html").as_deref(),
            Some("file://server/share/index.html")
        );
    }

    #[cfg(windows)]
    #[test]
    fn parses_external_urls_and_default_browser_flags() {
        assert_eq!(
            parse_args(["--", "https://example.org", r"C:\docs\a.html"]),
            Ok(CliAction::Browse {
                urls: vec![
                    "https://example.org".to_owned(),
                    "file:///C:/docs/a.html".to_owned(),
                ],
                new_window: false,
            })
        );
        assert_eq!(
            parse_args(["--new-window", "https://example.org"]),
            Ok(CliAction::Browse {
                urls: vec!["https://example.org".to_owned()],
                new_window: true,
            })
        );
        assert_eq!(
            parse_args(["--register-default"]),
            Ok(CliAction::RegisterDefaultBrowser)
        );
        assert_eq!(
            parse_args(["--make-default"]),
            Ok(CliAction::SetDefaultBrowser)
        );
    }
}
