use std::fmt;

use url::{Host, Position, Url};

use super::request_path::RequestPath;

/// Runtime assignment selected by the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// Run automatically on eligible documents.
    Automatic,
    /// Only run when the browser has granted activeTab for the target document.
    ClickToRun,
}

/// Browser-supplied activation state for the target document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    /// Normal navigation without a grant.
    Navigation,
    /// An activeTab grant verified by the browser for this target document.
    ActiveTabGranted,
}

/// A userscript scope could not be compiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternError {
    /// The match pattern has invalid syntax or an unsupported scheme.
    InvalidPattern,
    /// The special all-URLs pattern requires click-to-run mode.
    AllUrlsRequiresClickToRun,
}

impl fmt::Display for PatternError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidPattern => "invalid Chrome match pattern",
            Self::AllUrlsRequiresClickToRun => "<all_urls> requires explicit click-to-run mode",
        })
    }
}

impl std::error::Error for PatternError {}

/// A compiled Chrome-style pattern for public web and file URLs.
#[derive(Debug)]
pub struct MatchPattern {
    scheme: Scheme,
    host: HostRule,
    port: Option<u16>,
    path: RequestPath,
}

#[derive(Debug)]
enum Scheme {
    All,
    Web,
    Exact(String),
}

#[derive(Debug)]
enum HostRule {
    Any,
    Exact(String),
    Subdomains(String),
}

impl MatchPattern {
    /// Parse a single pattern using the user-selected activation mode.
    pub fn parse(pattern: &str, mode: RunMode) -> Result<Self, PatternError> {
        if pattern == "<all_urls>" {
            if mode != RunMode::ClickToRun {
                return Err(PatternError::AllUrlsRequiresClickToRun);
            }
            return Ok(Self {
                scheme: Scheme::All,
                host: HostRule::Any,
                port: None,
                path: RequestPath::new(""),
            });
        }

        let (scheme, rest) = pattern
            .split_once("://")
            .ok_or(PatternError::InvalidPattern)?;
        if !matches!(scheme, "*" | "http" | "https" | "file" | "ftp") {
            return Err(PatternError::InvalidPattern);
        }
        let (host, port, path) = if scheme == "file" {
            if rest.is_empty() {
                return Err(PatternError::InvalidPattern);
            }
            let path = rest
                .find('/')
                .map_or_else(|| &pattern["file:/".len()..], |start| &rest[start..]);
            (HostRule::Any, None, path)
        } else {
            let path_start = rest.find('/').ok_or(PatternError::InvalidPattern)?;
            let (authority, path) = rest.split_at(path_start);
            let (host, port) = parse_authority(scheme, authority)?;
            (host, port, path)
        };

        Ok(Self {
            scheme: if scheme == "*" {
                Scheme::Web
            } else {
                Scheme::Exact(scheme.to_owned())
            },
            host,
            port,
            path: RequestPath::new(path),
        })
    }

    /// Evaluate URL scope. Use [`UserscriptRules::allows`] to enforce activation.
    pub fn matches(&self, url: &Url) -> bool {
        let scheme_matches = match &self.scheme {
            Scheme::All => return matches!(url.scheme(), "http" | "https" | "file" | "ftp"),
            Scheme::Web => matches!(url.scheme(), "http" | "https"),
            Scheme::Exact(scheme) => scheme == url.scheme(),
        };
        scheme_matches
            && self
                .port
                .is_none_or(|port| url.port_or_known_default() == Some(port))
            && self.host.matches(url)
            && self
                .path
                .matches(&url[Position::BeforePath..Position::AfterQuery])
    }
}

fn parse_authority(scheme: &str, authority: &str) -> Result<(HostRule, Option<u16>), PatternError> {
    let (host, port) = if authority.starts_with('[') {
        let end = authority.find(']').ok_or(PatternError::InvalidPattern)? + 1;
        let (host, remainder) = authority.split_at(end);
        let port = if remainder.is_empty() {
            "*"
        } else {
            remainder
                .strip_prefix(':')
                .ok_or(PatternError::InvalidPattern)?
        };
        (host, port)
    } else {
        authority.split_once(':').unwrap_or((authority, "*"))
    };
    let port = match port {
        "*" => None,
        digits
            if scheme != "*"
                && !digits.is_empty()
                && digits.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            Some(digits.parse().map_err(|_| PatternError::InvalidPattern)?)
        }
        _ => return Err(PatternError::InvalidPattern),
    };
    if host == "*" {
        return Ok((HostRule::Any, port));
    }
    let domain = host.strip_prefix("*.");
    let host = domain.unwrap_or(host);
    if host.is_empty() || host.contains(['*', '@', '?', '#', '\\']) {
        return Err(PatternError::InvalidPattern);
    }
    let host = Host::parse(host)
        .map_err(|_| PatternError::InvalidPattern)?
        .to_string();
    let host = host.trim_end_matches('.');
    if host.is_empty() || host.contains('*') {
        return Err(PatternError::InvalidPattern);
    }
    let rule = if domain.is_some() {
        HostRule::Subdomains(host.to_owned())
    } else {
        HostRule::Exact(host.to_owned())
    };
    Ok((rule, port))
}

impl HostRule {
    fn matches(&self, url: &Url) -> bool {
        let host = url.host_str().unwrap_or_default().trim_end_matches('.');
        match self {
            Self::Any => true,
            Self::Exact(expected) => host == expected,
            Self::Subdomains(domain) => {
                host == domain
                    || matches!(url.host(), Some(Host::Domain(_)))
                        && host
                            .strip_suffix(domain)
                            .is_some_and(|prefix| prefix.len() > 1 && prefix.ends_with('.'))
            }
        }
    }
}

/// Compiled userscript inclusion and exclusion rules.
#[derive(Debug)]
pub struct UserscriptRules {
    mode: RunMode,
    includes: Vec<MatchPattern>,
    excludes: Vec<MatchPattern>,
}

impl UserscriptRules {
    /// Compile a rule set atomically. Exclusions take precedence over inclusions.
    pub fn compile<'a>(
        mode: RunMode,
        matches: impl IntoIterator<Item = &'a str>,
        excludes: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, PatternError> {
        let compile = |pattern| MatchPattern::parse(pattern, mode);
        Ok(Self {
            mode,
            includes: matches.into_iter().map(compile).collect::<Result<_, _>>()?,
            excludes: excludes
                .into_iter()
                .map(compile)
                .collect::<Result<_, _>>()?,
        })
    }

    /// Evaluate activation and scope for a parsed URL supplied by the browser.
    pub fn allows(&self, url: &Url, activation: Activation) -> bool {
        (self.mode == RunMode::Automatic || activation == Activation::ActiveTabGranted)
            && self.includes.iter().any(|pattern| pattern.matches(url))
            && !self.excludes.iter().any(|pattern| pattern.matches(url))
    }
}
