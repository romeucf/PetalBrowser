//! Embedded offline HTML/CSS assembly and typed `WebMessage` JSON bridge for `petal://import`.

use std::fmt::Write as _;

use petal_ui::{
    BrowserKind, DetectedBrowserItem, ImportFeedback, ImportStatusTone, SavedPasswordViewItem,
};

const IMPORT_HTML_TEMPLATE: &str = include_str!("../../assets/import_passwords/index.html");
const IMPORT_CSS: &str = include_str!("../../assets/import_passwords/styles.css");

const STYLESHEET_LINK: &str = r#"<link rel="stylesheet" href="styles.css">"#;
const PREVIEW_CSP_STYLE: &str = "style-src 'unsafe-inline' 'self';";
const EMBEDDED_CSP_STYLE: &str = "style-src 'unsafe-inline';";

/// Typed user action posted from the `petal://import` `WebView2` surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImportWebAction {
    /// Initial DOM ready handshake requesting the current state snapshot.
    Ready,
    /// Rescan installed external browser profiles.
    RescanBrowsers,
    /// Select a detected browser profile card by index.
    SelectBrowser(usize),
    /// Trigger password import from the selected detected browser index.
    ImportBrowser(usize),
    /// Open native file picker and import passwords from a local CSV file.
    ImportCsv,
    /// Open native save dialog and export all saved passwords to a local CSV file.
    ExportCsv,
    /// Request Windows password verification to unlock viewing passwords in this tab.
    UnlockPasswords {
        /// Optional saved password ID to reveal once unlocked.
        row_id: Option<i64>,
    },
    /// Toggle global password visibility.
    ToggleReveal,
    /// Delete one saved password row by `SQLite` ID.
    DeletePassword(i64),
    /// Clear all saved passwords stored in Petal.
    ClearAll,
}

/// Builds the self-contained offline HTML document for `WebView2::NavigateToString`.
pub(super) fn render_embedded_html() -> String {
    let mut style_block = String::with_capacity(IMPORT_CSS.len() + 24);
    style_block.push_str("<style>\n");
    style_block.push_str(IMPORT_CSS);
    style_block.push_str("\n</style>");

    IMPORT_HTML_TEMPLATE
        .replacen(PREVIEW_CSP_STYLE, EMBEDDED_CSP_STYLE, 1)
        .replacen(STYLESHEET_LINK, &style_block, 1)
}

/// Serializes the current password-import state into a JSON payload for `PostWebMessageAsJson`.
pub(super) fn serialize_import_state_json(
    detected_browsers: &[DetectedBrowserItem],
    selected_browser_index: Option<usize>,
    import_feedback: Option<&ImportFeedback>,
    saved_passwords: &[SavedPasswordViewItem],
    reveal_passwords: bool,
    passwords_unlocked: bool,
    unlocked_row_id: Option<i64>,
) -> String {
    let mut out = String::with_capacity(512 + saved_passwords.len().saturating_mul(128));
    out.push_str("{\"detected_browsers\":[");
    for (idx, browser) in detected_browsers.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        push_json_string(&mut out, &browser.id);
        out.push_str(",\"name\":");
        push_json_string(&mut out, &browser.name);
        out.push_str(",\"profile_label\":");
        push_json_string(&mut out, &browser.profile_label);
        out.push_str(",\"kind\":");
        push_json_string(&mut out, browser_kind_slug(browser.kind));
        out.push_str(",\"accent_hex\":");
        let _ = write!(out, "\"#{:06X}\"", browser.accent_rgb & 0x00FF_FFFF);
        out.push_str(",\"detected_logins_hint\":");
        match browser.detected_logins_hint {
            Some(count) => {
                let _ = write!(out, "{count}");
            }
            None => out.push_str("null"),
        }
        out.push_str(",\"has_data\":");
        out.push_str(if browser.has_data { "true" } else { "false" });
        out.push_str(",\"status_hint\":");
        push_json_string(&mut out, &browser.status_hint);
        out.push('}');
    }
    out.push_str("],\"selected_browser_index\":");
    match selected_browser_index {
        Some(idx) => {
            let _ = write!(out, "{idx}");
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"import_feedback\":");
    match import_feedback {
        Some(fb) => {
            out.push_str("{\"tone\":");
            push_json_string(&mut out, feedback_tone_slug(fb.tone));
            out.push_str(",\"title\":");
            push_json_string(&mut out, &fb.title);
            out.push_str(",\"detail\":");
            push_json_string(&mut out, &fb.detail);
            out.push('}');
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"saved_passwords\":[");
    for (idx, item) in saved_passwords.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"id\":{}", item.id);
        out.push_str(",\"origin_url\":");
        push_json_string(&mut out, &item.origin_url);
        out.push_str(",\"username\":");
        push_json_string(&mut out, &item.username);
        out.push_str(",\"password\":");
        push_json_string(&mut out, &item.password);
        out.push_str(",\"source_browser\":");
        push_json_string(&mut out, &item.source_browser);
        out.push('}');
    }
    out.push_str("],\"reveal_passwords\":");
    out.push_str(if reveal_passwords { "true" } else { "false" });
    out.push_str(",\"passwords_unlocked\":");
    out.push_str(if passwords_unlocked { "true" } else { "false" });
    out.push_str(",\"unlocked_row_id\":");
    match unlocked_row_id {
        Some(row_id) => {
            let _ = write!(out, "{row_id}");
        }
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

/// Parses a JSON object received via `WebMessageReceived` into a typed [`ImportWebAction`].
pub(super) fn parse_web_message(raw_json: &str) -> Option<ImportWebAction> {
    let trimmed = raw_json.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    let kind = extract_json_string_field(trimmed, "type")?;
    match kind.as_str() {
        "ready" => Some(ImportWebAction::Ready),
        "rescan" => Some(ImportWebAction::RescanBrowsers),
        "select_browser" => {
            let idx = extract_json_usize_field(trimmed, "index")?;
            Some(ImportWebAction::SelectBrowser(idx))
        }
        "import_browser" => {
            let idx = extract_json_usize_field(trimmed, "index")?;
            Some(ImportWebAction::ImportBrowser(idx))
        }
        "import_csv" => Some(ImportWebAction::ImportCsv),
        "export_csv" => Some(ImportWebAction::ExportCsv),
        "unlock_passwords" => Some(ImportWebAction::UnlockPasswords {
            row_id: extract_json_i64_field(trimmed, "id"),
        }),
        "toggle_reveal" => Some(ImportWebAction::ToggleReveal),
        "delete_password" => {
            let id = extract_json_i64_field(trimmed, "id")?;
            Some(ImportWebAction::DeletePassword(id))
        }
        "clear_all" => Some(ImportWebAction::ClearAll),
        _ => None,
    }
}

/// Formats saved passwords as standard RFC 4180 CSV (`name,url,username,password`).
pub(super) fn format_passwords_csv(passwords: &[SavedPasswordViewItem]) -> String {
    let mut out = String::with_capacity(32 + passwords.len().saturating_mul(96));
    out.push_str("name,url,username,password\r\n");
    for item in passwords {
        let host = petal_core::extract_host_from_url(&item.origin_url);
        let name = if host.is_empty() {
            item.origin_url.as_str()
        } else {
            host.strip_prefix("www.").unwrap_or(&host)
        };
        push_csv_field(&mut out, name);
        out.push(',');
        push_csv_field(&mut out, &item.origin_url);
        out.push(',');
        push_csv_field(&mut out, &item.username);
        out.push(',');
        push_csv_field(&mut out, &item.password);
        out.push_str("\r\n");
    }
    out
}

fn push_csv_field(out: &mut String, value: &str) {
    if value.contains([',', '"', '\r', '\n']) {
        out.push('"');
        for ch in value.chars() {
            if ch == '"' {
                out.push_str("\"\"");
            } else {
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        out.push_str(value);
    }
}

const fn browser_kind_slug(kind: BrowserKind) -> &'static str {
    match kind {
        BrowserKind::Chrome => "chrome",
        BrowserKind::Edge => "edge",
        BrowserKind::Brave => "brave",
        BrowserKind::Firefox => "firefox",
        BrowserKind::Waterfox => "waterfox",
        BrowserKind::Zen => "zen",
        BrowserKind::Tor => "tor",
        BrowserKind::Opera => "opera",
        BrowserKind::OperaGx => "opera_gx",
        BrowserKind::Vivaldi => "vivaldi",
        BrowserKind::Arc => "arc",
        BrowserKind::Safari => "safari",
        BrowserKind::DuckDuckGo => "duckduckgo",
        BrowserKind::Baidu => "baidu",
        BrowserKind::Other => "other",
    }
}

const fn feedback_tone_slug(tone: ImportStatusTone) -> &'static str {
    match tone {
        ImportStatusTone::Info => "info",
        ImportStatusTone::Success => "success",
        ImportStatusTone::Warning => "warning",
        ImportStatusTone::Error => "error",
    }
}

pub(super) fn push_json_string(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003C"),
            '>' => out.push_str("\\u003E"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn find_json_field_value<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let mut offset = 0;
    while let Some(pos) = json[offset..].find(&needle) {
        let after_key = offset + pos + needle.len();
        let rest = json[after_key..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            return Some(after_colon.trim_start());
        }
        offset = after_key;
    }
    None
}

fn extract_json_string_field(json: &str, key: &str) -> Option<String> {
    let rest = find_json_field_value(json, key)?;
    let mut chars = rest.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    for ch in chars {
        if escaped {
            out.push(match ch {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                other => other,
            });
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn extract_json_usize_field(json: &str, key: &str) -> Option<usize> {
    let rest = find_json_field_value(json, key)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

fn extract_json_i64_field(json: &str, key: &str) -> Option<i64> {
    let rest = find_json_field_value(json, key)?;
    let mut chars = rest.chars().peekable();
    let mut token = String::new();
    if matches!(chars.peek(), Some('-'))
        && let Some(sign) = chars.next()
    {
        token.push(sign);
    }
    while let Some(&ch) = chars.peek() {
        if ch.is_ascii_digit() {
            token.push(ch);
            chars.next();
        } else {
            break;
        }
    }
    if token.is_empty() || token == "-" {
        return None;
    }
    token.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_html_inlines_css_and_locks_offline_csp() {
        let html = render_embedded_html();
        assert!(!html.contains(STYLESHEET_LINK));
        assert!(html.contains("<style>\n"));
        assert!(html.contains("--bg-canvas: #0c0c0f;"));
        assert!(html.contains("default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data:;"));
    }

    #[test]
    fn serializes_state_with_safe_json_escaping() {
        let browsers = vec![DetectedBrowserItem {
            id: "edge:Profile 1".to_owned(),
            name: "Microsoft Edge".to_owned(),
            profile_label: "Perfil 1".to_owned(),
            kind: BrowserKind::Edge,
            accent_rgb: 0x00_78_D4,
            detected_logins_hint: Some(404),
            has_data: true,
            status_hint: "404 logins ready".to_owned(),
        }];
        let feedback = ImportFeedback {
            tone: ImportStatusTone::Warning,
            title: "Edge \"v20\" <alert>".to_owned(),
            detail: "Line 1\nLine 2 & C:\\csv".to_owned(),
        };
        let passwords = vec![SavedPasswordViewItem {
            id: 42,
            origin_url: "https://x.com".to_owned(),
            username: "leafotario".to_owned(),
            password: "p\"\\s<1>".to_owned(),
            source_browser: "CSV Import".to_owned(),
        }];

        let json = serialize_import_state_json(
            &browsers,
            Some(0),
            Some(&feedback),
            &passwords,
            true,
            true,
            Some(42),
        );
        assert!(json.contains("\"accent_hex\":\"#0078D4\""));
        assert!(json.contains("\"kind\":\"edge\""));
        assert!(json.contains("\"detected_logins_hint\":404"));
        assert!(json.contains("\"tone\":\"warning\""));
        assert!(json.contains("Edge \\\"v20\\\" \\u003Calert\\u003E"));
        assert!(json.contains("Line 1\\nLine 2 \\u0026 C:\\\\csv"));
        assert!(json.contains("\"password\":\"p\\\"\\\\s\\u003C1\\u003E\""));
        assert!(json.contains("\"reveal_passwords\":true"));
        assert!(json.contains("\"passwords_unlocked\":true"));
        assert!(json.contains("\"unlocked_row_id\":42"));
    }

    #[test]
    fn parses_all_valid_bridge_messages_and_rejects_malformed() {
        assert_eq!(
            parse_web_message(r#"{"type":"ready"}"#),
            Some(ImportWebAction::Ready)
        );
        assert_eq!(
            parse_web_message(r#"{"type":"rescan"}"#),
            Some(ImportWebAction::RescanBrowsers)
        );
        assert_eq!(
            parse_web_message(r#"{"type":"select_browser","index":2}"#),
            Some(ImportWebAction::SelectBrowser(2))
        );
        assert_eq!(
            parse_web_message(r#"{"type":"import_browser","index":0}"#),
            Some(ImportWebAction::ImportBrowser(0))
        );
        assert_eq!(
            parse_web_message(r#"{"type":"import_csv"}"#),
            Some(ImportWebAction::ImportCsv)
        );
        assert_eq!(
            parse_web_message(r#"{"type":"export_csv"}"#),
            Some(ImportWebAction::ExportCsv)
        );
        assert_eq!(
            parse_web_message(r#"{"type":"unlock_passwords"}"#),
            Some(ImportWebAction::UnlockPasswords { row_id: None })
        );
        assert_eq!(
            parse_web_message(r#"{"type":"unlock_passwords","id":99}"#),
            Some(ImportWebAction::UnlockPasswords { row_id: Some(99) })
        );
        assert_eq!(
            parse_web_message(r#"{"type":"toggle_reveal"}"#),
            Some(ImportWebAction::ToggleReveal)
        );
        assert_eq!(
            parse_web_message(r#"{"type":"delete_password","id":99}"#),
            Some(ImportWebAction::DeletePassword(99))
        );
        assert_eq!(
            parse_web_message(r#"{"type":"clear_all"}"#),
            Some(ImportWebAction::ClearAll)
        );
        assert_eq!(parse_web_message(r#""petal-media-active""#), None);
        assert_eq!(parse_web_message(r#"{"type":"unknown"}"#), None);
        assert_eq!(parse_web_message(r#"{"type":"import_browser"}"#), None);
        assert_eq!(
            parse_web_message(r#"{"type":"delete_password","id":"abc"}"#),
            None
        );
    }

    #[test]
    fn formats_passwords_csv_with_rfc4180_escaping() {
        let items = vec![
            SavedPasswordViewItem {
                id: 1,
                origin_url: "https://www.paypal.com/signin".to_owned(),
                username: "user@example.com".to_owned(),
                password: "p,a\"s\ns".to_owned(),
                source_browser: "CSV Import".to_owned(),
            },
            SavedPasswordViewItem {
                id: 2,
                origin_url: "https://x.com".to_owned(),
                username: "alice".to_owned(),
                password: "simple123".to_owned(),
                source_browser: "Brave".to_owned(),
            },
        ];
        let csv = format_passwords_csv(&items);
        assert_eq!(
            csv,
            "name,url,username,password\r\npaypal.com,https://www.paypal.com/signin,user@example.com,\"p,a\"\"s\ns\"\r\nx.com,https://x.com,alice,simple123\r\n"
        );
        let parsed = petal_storage::parse_passwords_csv(&csv, "Petal Export", 1_700_000_000)
            .expect("exported CSV should round-trip cleanly");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].password, "p,a\"s\ns");
        assert_eq!(parsed[1].username, "alice");
    }
}
