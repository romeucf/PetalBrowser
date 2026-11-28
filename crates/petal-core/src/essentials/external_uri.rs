//! Section `5B.16`: External protocol launch confirmation and recursive flood throttling.

use std::collections::BTreeMap;

use crate::essentials::EssentialError;

/// Per-origin cooldown (`5_000 ms`) enforced between external `URI` launch prompts.
pub const EXTERNAL_URI_COOLDOWN_MS: u64 = 5_000;

/// Maximum concurrent pending external `URI` confirmation prompts allowed per origin.
pub const MAX_PENDING_PROMPTS_PER_ORIGIN: usize = 1;

const DANGEROUS_EXTERNAL_SCHEMES: &[&str] = &[
    "javascript",
    "vbscript",
    "data",
    "file",
    "blob",
    "about",
    "chrome",
    "chrome-extension",
    "ms-msdt",
    "search-ms",
    "shell",
    "cmd",
    "powershell",
    "ms-appinstaller",
];

/// Pending external protocol confirmation prompt presented to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalUriPrompt {
    /// Monotonic prompt identifier.
    pub prompt_id: u64,
    /// Initiating page origin.
    pub origin: String,
    /// Lowercased external `URI` scheme (e.g., `"mailto"`).
    pub scheme: String,
    /// Full target external `URI`.
    pub uri: String,
    /// Timestamp (`ms`) when the prompt was created.
    pub created_at_ms: u64,
}

/// Decision returned by [`ExternalUriGuard::request_launch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalUriDecision {
    /// Safe external scheme eligible for explicit user confirmation.
    PromptUser(ExternalUriPrompt),
    /// Scheme is on the permanent blocklist and must never be launched.
    BlockedDangerousScheme(String),
    /// Origin exceeded pending-prompt or cooldown limits (recursive launch flood).
    ThrottledRecursiveLaunch {
        /// Throttled page origin.
        origin: String,
        /// Remaining milliseconds before the next prompt may be issued.
        retry_after_ms: u64,
    },
}

/// Guards external `URI` protocol launches with scheme filtering and flood throttling.
#[derive(Debug, Default)]
pub struct ExternalUriGuard {
    next_prompt_id: u64,
    pending_prompts: BTreeMap<u64, ExternalUriPrompt>,
    last_activity_ms: BTreeMap<String, u64>,
}

impl ExternalUriGuard {
    /// Creates a new [`ExternalUriGuard`].
    pub fn new() -> Self {
        Self {
            next_prompt_id: 1,
            pending_prompts: BTreeMap::new(),
            last_activity_ms: BTreeMap::new(),
        }
    }

    /// Evaluates an external `URI` launch request from `origin` at `now_ms`.
    pub fn request_launch(
        &mut self,
        origin: &str,
        uri: &str,
        now_ms: u64,
    ) -> Result<ExternalUriDecision, EssentialError> {
        let origin_trimmed = origin.trim();
        if origin_trimmed.is_empty() {
            return Err(EssentialError::InvalidArgument(
                "external URI origin cannot be empty".to_string(),
            ));
        }

        let scheme = parse_uri_scheme(uri)?;
        if DANGEROUS_EXTERNAL_SCHEMES.contains(&scheme.as_str()) {
            return Ok(ExternalUriDecision::BlockedDangerousScheme(scheme));
        }

        if self.pending_prompt_count(origin_trimmed) >= MAX_PENDING_PROMPTS_PER_ORIGIN {
            let retry_after_ms = self.last_activity_ms.get(origin_trimmed).map_or(
                EXTERNAL_URI_COOLDOWN_MS,
                |&last_ms| {
                    EXTERNAL_URI_COOLDOWN_MS
                        .saturating_sub(now_ms.saturating_sub(last_ms))
                        .max(1)
                },
            );
            return Ok(ExternalUriDecision::ThrottledRecursiveLaunch {
                origin: origin_trimmed.to_string(),
                retry_after_ms,
            });
        }

        if let Some(&last_ms) = self.last_activity_ms.get(origin_trimmed) {
            let elapsed = now_ms.saturating_sub(last_ms);
            if elapsed < EXTERNAL_URI_COOLDOWN_MS {
                return Ok(ExternalUriDecision::ThrottledRecursiveLaunch {
                    origin: origin_trimmed.to_string(),
                    retry_after_ms: EXTERNAL_URI_COOLDOWN_MS - elapsed,
                });
            }
        }

        let prompt_id = self.next_prompt_id;
        self.next_prompt_id = self.next_prompt_id.saturating_add(1);

        let prompt = ExternalUriPrompt {
            prompt_id,
            origin: origin_trimmed.to_string(),
            scheme,
            uri: uri.to_string(),
            created_at_ms: now_ms,
        };
        self.pending_prompts.insert(prompt_id, prompt.clone());
        self.last_activity_ms
            .insert(origin_trimmed.to_string(), now_ms);

        Ok(ExternalUriDecision::PromptUser(prompt))
    }

    /// Resolves a pending confirmation `prompt_id` and records cooldown timestamp `now_ms`.
    pub fn resolve_prompt(
        &mut self,
        prompt_id: u64,
        approved: bool,
        now_ms: u64,
    ) -> Result<bool, EssentialError> {
        let prompt = self.pending_prompts.remove(&prompt_id).ok_or_else(|| {
            EssentialError::NotFound(format!("external URI prompt {prompt_id} not found"))
        })?;
        self.last_activity_ms.insert(prompt.origin, now_ms);
        Ok(approved)
    }

    /// Returns the number of currently pending external `URI` prompts for `origin`.
    pub fn pending_prompt_count(&self, origin: &str) -> usize {
        self.pending_prompts
            .values()
            .filter(|prompt| prompt.origin == origin)
            .count()
    }
}

fn parse_uri_scheme(uri: &str) -> Result<String, EssentialError> {
    if uri.trim().is_empty() || uri.chars().any(char::is_control) {
        return Err(EssentialError::InvalidArgument(
            "malformed external URI".to_string(),
        ));
    }
    let Some((scheme, rest)) = uri.split_once(':') else {
        return Err(EssentialError::InvalidArgument(
            "external URI missing scheme separator".to_string(),
        ));
    };
    if rest.is_empty() {
        return Err(EssentialError::InvalidArgument(
            "external URI missing target after scheme".to_string(),
        ));
    }
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return Err(EssentialError::InvalidArgument(
            "external URI scheme is empty".to_string(),
        ));
    };
    if !first.is_ascii_alphabetic()
        || !chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    {
        return Err(EssentialError::InvalidArgument(format!(
            "invalid external URI scheme `{scheme}`"
        )));
    }
    Ok(scheme.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dangerous_schemes_are_blocked_and_malformed_uris_rejected() {
        let mut guard = ExternalUriGuard::new();

        for bad_uri in [
            "javascript:alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html,hi",
            "file:///C:/test.txt",
            "blob:https://example.com/1",
            "about:blank",
            "chrome://flags",
            "chrome-extension://abc/index.html",
            "ms-msdt:/id PCWDiagnostic",
            "search-ms:query=test",
            "shell:startup",
            "cmd:calc",
            "powershell:-enc",
            "ms-appinstaller:?source=https://evil.test",
        ] {
            let decision = guard
                .request_launch("https://example.com", bad_uri, 1_000)
                .expect("dangerous schemes return decision");
            assert!(matches!(
                decision,
                ExternalUriDecision::BlockedDangerousScheme(_)
            ));
        }

        assert!(matches!(
            guard.request_launch("https://example.com", "not-a-uri", 1_000),
            Err(EssentialError::InvalidArgument(_))
        ));
        assert!(matches!(
            guard.request_launch("https://example.com", "mailto:", 1_000),
            Err(EssentialError::InvalidArgument(_))
        ));
        assert!(matches!(
            guard.request_launch("", "mailto:user@example.com", 1_000),
            Err(EssentialError::InvalidArgument(_))
        ));
    }

    #[test]
    fn recursive_launch_is_throttled_by_pending_limit_and_cooldown() {
        let mut guard = ExternalUriGuard::new();
        let origin = "https://app.example";

        let prompt = match guard
            .request_launch(origin, "mailto:team@example.com", 10_000)
            .expect("valid request")
        {
            ExternalUriDecision::PromptUser(prompt) => prompt,
            other => panic!("expected PromptUser, got {other:?}"),
        };
        assert_eq!(prompt.scheme, "mailto");
        assert_eq!(guard.pending_prompt_count(origin), 1);

        let second_while_pending = guard
            .request_launch(origin, "mailto:other@example.com", 10_500)
            .expect("throttled decision");
        assert!(matches!(
            second_while_pending,
            ExternalUriDecision::ThrottledRecursiveLaunch { .. }
        ));

        let approved = guard
            .resolve_prompt(prompt.prompt_id, true, 11_000)
            .expect("prompt exists");
        assert!(approved);
        assert_eq!(guard.pending_prompt_count(origin), 0);

        let within_cooldown = guard
            .request_launch(origin, "mailto:again@example.com", 13_000)
            .expect("cooldown throttle");
        assert_eq!(
            within_cooldown,
            ExternalUriDecision::ThrottledRecursiveLaunch {
                origin: origin.to_string(),
                retry_after_ms: 3_000,
            }
        );

        let after_cooldown = guard
            .request_launch(origin, "mailto:ok@example.com", 16_000)
            .expect("allowed after cooldown");
        assert!(matches!(after_cooldown, ExternalUriDecision::PromptUser(_)));
    }
}
