//! Host matching, scheme-downgrade guards, and `WebView2` JSON serialization for autofill.

use std::fmt::Write as _;

use petal_core::extract_host_from_url;
use petal_ui::SavedPasswordViewItem;

use super::import_page::push_json_string;

/// Normalizes a URL's authority to lowercase host (and optional port) without leading `www.`.
pub(super) fn normalized_credential_host(url: &str) -> String {
    let host = extract_host_from_url(url);
    host.strip_prefix("www.").unwrap_or(&host).to_owned()
}

/// Extracts `scheme://authority` for canonical origin storage and display.
pub(super) fn origin_root_url(url: &str) -> String {
    let trimmed = url.trim();
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if !authority.is_empty() {
            return format!("{}://{}", scheme.to_ascii_lowercase(), authority);
        }
    }
    trimmed.to_owned()
}

/// Returns `true` when `url` is an `http:` or `https:` page eligible for autofill.
pub(super) fn is_http_or_https(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn is_https(url: &str) -> bool {
    url.trim().to_ascii_lowercase().starts_with("https://")
}

fn stored_scheme_compatible(stored_origin: &str, page_url: &str) -> bool {
    if !is_http_or_https(page_url) {
        return false;
    }
    let stored_lower = stored_origin.trim().to_ascii_lowercase();
    if stored_lower.contains("://") && !is_http_or_https(stored_origin) {
        return false;
    }
    if is_https(stored_origin) && !is_https(page_url) {
        return false;
    }
    true
}

/// Returns all saved credentials whose normalized host and scheme allow filling `page_url`.
pub(super) fn matching_credentials<'a>(
    saved: &'a [SavedPasswordViewItem],
    page_url: &str,
) -> Vec<&'a SavedPasswordViewItem> {
    if !is_http_or_https(page_url) {
        return Vec::new();
    }
    let page_host = normalized_credential_host(page_url);
    if page_host.is_empty() {
        return Vec::new();
    }
    saved
        .iter()
        .filter(|item| {
            stored_scheme_compatible(&item.origin_url, page_url)
                && normalized_credential_host(&item.origin_url) == page_host
        })
        .collect()
}

/// Returns `true` if `saved` already contains the exact `username` + `password` for `page_url`.
pub(super) fn has_exact_credential(
    saved: &[SavedPasswordViewItem],
    page_url: &str,
    username: &str,
    password: &str,
) -> bool {
    matching_credentials(saved, page_url)
        .into_iter()
        .any(|item| item.username == username && item.password == password)
}

/// Serializes candidate credential IDs and usernames (never passwords) for `PostWebMessageAsJson`.
pub(super) fn serialize_matches_json(items: &[&SavedPasswordViewItem]) -> String {
    let mut out = String::with_capacity(64 + items.len().saturating_mul(64));
    out.push_str("{\"__petal_pw_reply__\":1,\"matches\":[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"id\":{},\"username\":", item.id);
        push_json_string(&mut out, &item.username);
        out.push('}');
    }
    out.push_str("]}");
    out
}

/// Serializes one chosen `(username, password)` pair for `PostWebMessageAsJson`.
pub(super) fn serialize_fill_json(username: &str, password: &str) -> String {
    let mut out = String::with_capacity(64 + username.len() + password.len());
    out.push_str("{\"__petal_pw_fill__\":1,\"username\":");
    push_json_string(&mut out, username);
    out.push_str(",\"password\":");
    push_json_string(&mut out, password);
    out.push('}');
    out
}

#[cfg(test)]
mod tests {
    use super::{
        has_exact_credential, matching_credentials, normalized_credential_host, origin_root_url,
        serialize_fill_json, serialize_matches_json,
    };
    use petal_ui::SavedPasswordViewItem;

    fn sample_item(
        id: i64,
        origin_url: &str,
        username: &str,
        password: &str,
    ) -> SavedPasswordViewItem {
        SavedPasswordViewItem {
            id,
            origin_url: origin_url.to_owned(),
            username: username.to_owned(),
            password: password.to_owned(),
            source_browser: "Chrome".to_owned(),
        }
    }

    #[test]
    fn host_and_scheme_matching_blocks_https_downgrade() {
        let saved = vec![
            sample_item(1, "https://www.github.com/login", "alice", "secret1"),
            sample_item(2, "http://example.com:8080/auth", "bob", "secret2"),
            sample_item(3, "android://hash@com.github", "carol", "secret3"),
            sample_item(4, "github.com", "dave", "secret4"),
        ];

        let https_gh = matching_credentials(&saved, "https://github.com/session");
        assert_eq!(
            https_gh.iter().map(|i| i.id).collect::<Vec<_>>(),
            vec![1, 4]
        );

        let plaintext_gh = matching_credentials(&saved, "http://github.com/login");
        assert_eq!(
            plaintext_gh.iter().map(|i| i.id).collect::<Vec<_>>(),
            vec![4]
        );

        let local = matching_credentials(&saved, "http://example.com:8080/login");
        assert_eq!(local.iter().map(|i| i.id).collect::<Vec<_>>(), vec![2]);

        assert!(matching_credentials(&saved, "petal://import").is_empty());
    }

    #[test]
    fn exact_credential_and_origin_root_handle_login_paths() {
        let saved = vec![sample_item(7, "https://github.com", "alice", "pw-123")];
        assert!(has_exact_credential(
            &saved,
            "https://www.github.com/login",
            "alice",
            "pw-123"
        ));
        assert!(!has_exact_credential(
            &saved,
            "https://www.github.com/login",
            "alice",
            "new-pw"
        ));
        assert_eq!(
            origin_root_url("HTTPS://www.GitHub.com/login?next=%2F"),
            "https://www.GitHub.com"
        );
        assert_eq!(
            normalized_credential_host("https://www.GitHub.com/login"),
            "github.com"
        );
    }

    #[test]
    fn serializes_matches_without_passwords_and_fill_payloads() {
        let items = [sample_item(42, "https://x.com", "alice\"bob", "s3cr3t")];
        let refs = items.iter().collect::<Vec<_>>();
        let matches_json = serialize_matches_json(&refs);
        assert!(matches_json.contains("\"__petal_pw_reply__\":1"));
        assert!(matches_json.contains("\"id\":42"));
        assert!(matches_json.contains("\"username\":\"alice\\\"bob\""));
        assert!(!matches_json.contains("s3cr3t"));

        let fill_json = serialize_fill_json("alice\"bob", "s3cr3t");
        assert_eq!(
            fill_json,
            "{\"__petal_pw_fill__\":1,\"username\":\"alice\\\"bob\",\"password\":\"s3cr3t\"}"
        );
    }
}
