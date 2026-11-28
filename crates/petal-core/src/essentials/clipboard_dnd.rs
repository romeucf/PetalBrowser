//! Section `5B.10`: OS-native clipboard copy/paste and safe drag-and-drop mediation.

use crate::essentials::EssentialError;

/// Maximum allowed UTF-8 plain text clipboard payload size (`1 MiB`).
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 1024 * 1024;

/// Maximum allowed `PNG` clipboard image payload size (`4 MiB`).
pub const MAX_CLIPBOARD_PNG_BYTES: usize = 4 * 1024 * 1024;

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

const DANGEROUS_DROP_SCHEMES: &[&str] = &[
    "javascript",
    "vbscript",
    "data",
    "chrome",
    "chrome-extension",
];

/// Supported OS clipboard payload formats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPayload {
    /// Plain UTF-8 text.
    PlainText(String),
    /// Raw `PNG` image bytes.
    PngBytes(Vec<u8>),
}

/// Raw drag-and-drop payload submitted to [`ClipboardDndMediator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropPayload {
    /// Dropped hyperlink `URL`.
    Url(String),
    /// Dropped OS local file path.
    LocalFilePath(String),
    /// Dropped text snippet.
    TextSnippet(String),
}

/// Validated, policy-compliant drag-and-drop payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidatedDrop {
    /// Sanitized `URL` safe for navigation or insertion.
    SafeUrl(String),
    /// Sanitized local file path without traversal segments.
    SafeFilePath(String),
    /// Sanitized text snippet.
    SafeText(String),
}

/// Zero-cache mediator for OS clipboard payloads and drag-and-drop validation.
#[derive(Debug, Default, Clone, Copy)]
pub struct ClipboardDndMediator;

impl ClipboardDndMediator {
    /// Creates a new [`ClipboardDndMediator`].
    pub const fn new() -> Self {
        Self
    }

    /// Returns `0`: clipboard images are never cached in memory by the control plane.
    pub const fn cached_image_count(&self) -> usize {
        0
    }

    /// Validates an outgoing clipboard copy payload before handing it to the OS clipboard.
    pub fn prepare_copy(
        &self,
        payload: ClipboardPayload,
    ) -> Result<ClipboardPayload, EssentialError> {
        Self::validate_clipboard_payload(payload)
    }

    /// Validates an incoming OS clipboard paste payload before exposing it to content.
    pub fn validate_paste(
        &self,
        payload: ClipboardPayload,
    ) -> Result<ClipboardPayload, EssentialError> {
        Self::validate_clipboard_payload(payload)
    }

    fn validate_clipboard_payload(
        payload: ClipboardPayload,
    ) -> Result<ClipboardPayload, EssentialError> {
        match payload {
            ClipboardPayload::PlainText(text) => {
                if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
                    return Err(EssentialError::InvalidArgument(format!(
                        "clipboard text exceeds {MAX_CLIPBOARD_TEXT_BYTES} bytes"
                    )));
                }
                if text.contains('\0') {
                    return Err(EssentialError::InvalidArgument(
                        "clipboard text contains NUL byte".to_string(),
                    ));
                }
                Ok(ClipboardPayload::PlainText(text))
            }
            ClipboardPayload::PngBytes(bytes) => {
                if bytes.len() > MAX_CLIPBOARD_PNG_BYTES {
                    return Err(EssentialError::InvalidArgument(format!(
                        "clipboard PNG exceeds {MAX_CLIPBOARD_PNG_BYTES} bytes"
                    )));
                }
                if !bytes.starts_with(&PNG_MAGIC) {
                    return Err(EssentialError::InvalidArgument(
                        "clipboard image is not a valid PNG header".to_string(),
                    ));
                }
                Ok(ClipboardPayload::PngBytes(bytes))
            }
        }
    }

    /// Validates a drag-and-drop `payload` from `source_origin` into `target_origin`.
    pub fn validate_drop(
        &self,
        source_origin: Option<&str>,
        target_origin: &str,
        payload: DropPayload,
    ) -> Result<ValidatedDrop, EssentialError> {
        match payload {
            DropPayload::Url(url) => validate_drop_url(source_origin, url),
            DropPayload::LocalFilePath(path) => validate_drop_file_path(path),
            DropPayload::TextSnippet(text) => {
                validate_drop_text(source_origin, target_origin, text)
            }
        }
    }
}

fn validate_drop_url(
    source_origin: Option<&str>,
    url: String,
) -> Result<ValidatedDrop, EssentialError> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(EssentialError::InvalidArgument(
            "dropped URL is empty or contains NUL".to_string(),
        ));
    }

    let Some((raw_scheme, _)) = trimmed.split_once(':') else {
        return Err(EssentialError::InvalidArgument(
            "dropped URL is missing a scheme".to_string(),
        ));
    };
    let scheme = raw_scheme.to_ascii_lowercase();
    if DANGEROUS_DROP_SCHEMES.contains(&scheme.as_str()) {
        return Err(EssentialError::BlockedByPolicy(format!(
            "dangerous URL scheme `{scheme}:` blocked in drag-and-drop"
        )));
    }
    if scheme == "file" && source_origin.is_some() {
        return Err(EssentialError::BlockedByPolicy(
            "cross-context `file:` URL drop from web origin is blocked".to_string(),
        ));
    }

    Ok(ValidatedDrop::SafeUrl(url))
}

fn validate_drop_file_path(path: String) -> Result<ValidatedDrop, EssentialError> {
    if path.trim().is_empty() || path.contains('\0') {
        return Err(EssentialError::InvalidArgument(
            "dropped file path is empty or contains NUL".to_string(),
        ));
    }
    if path.split(['/', '\\']).any(|segment| segment == "..") {
        return Err(EssentialError::BlockedByPolicy(
            "path traversal `..` is forbidden in dropped file paths".to_string(),
        ));
    }
    Ok(ValidatedDrop::SafeFilePath(path))
}

fn validate_drop_text(
    source_origin: Option<&str>,
    target_origin: &str,
    text: String,
) -> Result<ValidatedDrop, EssentialError> {
    if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
        return Err(EssentialError::InvalidArgument(format!(
            "dropped text exceeds {MAX_CLIPBOARD_TEXT_BYTES} bytes"
        )));
    }
    if text.contains('\0') {
        return Err(EssentialError::InvalidArgument(
            "dropped text contains NUL byte".to_string(),
        ));
    }

    let is_cross_origin = source_origin.is_some_and(|src| !src.eq_ignore_ascii_case(target_origin));
    if is_cross_origin {
        let lower = text.to_ascii_lowercase();
        if lower.contains("<script") || lower.contains("onerror=") || lower.contains("onload=") {
            return Err(EssentialError::BlockedByPolicy(
                "cross-origin text drop containing active script or inline handler blocked"
                    .to_string(),
            ));
        }
    }

    Ok(ValidatedDrop::SafeText(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_validates_text_and_png_without_caching() {
        let mediator = ClipboardDndMediator::new();
        assert_eq!(mediator.cached_image_count(), 0);

        let text = ClipboardPayload::PlainText("hello petal".to_string());
        assert_eq!(mediator.prepare_copy(text.clone()), Ok(text.clone()));
        assert_eq!(
            mediator.validate_paste(text),
            Ok(ClipboardPayload::PlainText("hello petal".to_string()))
        );

        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&[0, 0, 0, 13]);
        assert!(
            mediator
                .validate_paste(ClipboardPayload::PngBytes(png))
                .is_ok()
        );

        assert!(
            mediator
                .validate_paste(ClipboardPayload::PlainText("bad\0text".to_string()))
                .is_err()
        );
        assert!(
            mediator
                .validate_paste(ClipboardPayload::PlainText(
                    "a".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1)
                ))
                .is_err()
        );
        assert!(
            mediator
                .validate_paste(ClipboardPayload::PngBytes(vec![1, 2, 3, 4]))
                .is_err()
        );
        assert_eq!(mediator.cached_image_count(), 0);
    }

    #[test]
    fn drop_blocks_dangerous_url_schemes_and_web_file_drops() {
        let mediator = ClipboardDndMediator::new();

        for bad in [
            "javascript:alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html,<script>1</script>",
            "chrome://settings",
            "chrome-extension://id/page.html",
        ] {
            let res = mediator.validate_drop(
                Some("https://example.com"),
                "https://target.com",
                DropPayload::Url(bad.to_string()),
            );
            assert!(matches!(res, Err(EssentialError::BlockedByPolicy(_))));
        }

        let web_file = mediator.validate_drop(
            Some("https://example.com"),
            "https://target.com",
            DropPayload::Url("file:///C:/Windows/win.ini".to_string()),
        );
        assert!(matches!(web_file, Err(EssentialError::BlockedByPolicy(_))));

        let safe = mediator.validate_drop(
            Some("https://example.com"),
            "https://target.com",
            DropPayload::Url("https://petalbrowser.dev/docs".to_string()),
        );
        assert_eq!(
            safe,
            Ok(ValidatedDrop::SafeUrl(
                "https://petalbrowser.dev/docs".to_string()
            ))
        );
    }

    #[test]
    fn drop_blocks_path_traversal_and_cross_origin_xss_snippets() {
        let mediator = ClipboardDndMediator::new();

        assert!(matches!(
            mediator.validate_drop(
                None,
                "https://target.com",
                DropPayload::LocalFilePath("..\\..\\secret.txt".to_string()),
            ),
            Err(EssentialError::BlockedByPolicy(_))
        ));
        assert!(matches!(
            mediator.validate_drop(
                None,
                "https://target.com",
                DropPayload::LocalFilePath("C:\\Users\\demo\\photo.png".to_string()),
            ),
            Ok(ValidatedDrop::SafeFilePath(_))
        ));

        assert!(matches!(
            mediator.validate_drop(
                Some("https://evil.com"),
                "https://target.com",
                DropPayload::TextSnippet("<img src=x onerror=alert(1)>".to_string()),
            ),
            Err(EssentialError::BlockedByPolicy(_))
        ));
        assert!(matches!(
            mediator.validate_drop(
                Some("https://evil.com"),
                "https://target.com",
                DropPayload::TextSnippet("<script>steal()</script>".to_string()),
            ),
            Err(EssentialError::BlockedByPolicy(_))
        ));
        assert!(
            mediator
                .validate_drop(
                    Some("https://target.com"),
                    "https://target.com",
                    DropPayload::TextSnippet("<script>sameOrigin()</script>".to_string()),
                )
                .is_ok()
        );
    }
}
