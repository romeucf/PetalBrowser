//! Lightweight background favicon fetcher using Windows `WinHTTP` (zero Blink renderers).
//!
//! Fetches missing favicons for pinned bookmark chips and pinned tabs when they are not yet
//! cached in `SQLite`, then notifies the UI thread to decode (`WIC`) and persist them.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use petal_core::extract_host_from_url;
use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_URL,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
    WinHttpQueryOption, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};

const MAX_HTML_BYTES: usize = 128 * 1024;
const MAX_ICON_BYTES: usize = 512 * 1024;
const MAX_CANDIDATES: usize = 8;

/// Raw encoded raster favicon returned by the background `WinHTTP` worker.
#[derive(Debug, Clone)]
pub(super) struct FetchedFavicon {
    pub(super) page_url: String,
    pub(super) final_url: String,
    pub(super) image_bytes: Vec<u8>,
}

/// Non-blocking single-worker background favicon queue for missing pinned favicons.
pub(super) struct FaviconFetcher {
    tx: Option<Sender<String>>,
    rx: Receiver<FetchedFavicon>,
}

impl FaviconFetcher {
    /// Spawns the background `WinHTTP` favicon worker bound to wake `ui_thread_id` on completion.
    pub(super) fn spawn() -> Self {
        // SAFETY: `GetCurrentThreadId` reads the calling UI thread ID.
        let ui_thread_id = unsafe { GetCurrentThreadId() };
        let (job_tx, job_rx) = mpsc::channel::<String>();
        let (res_tx, res_rx) = mpsc::channel::<FetchedFavicon>();

        let _ = thread::Builder::new()
            .name("petal-favicon-fetch".to_owned())
            .spawn(move || run_worker(&job_rx, &res_tx, ui_thread_id));

        Self {
            tx: Some(job_tx),
            rx: res_rx,
        }
    }

    pub(super) fn enqueue(&self, url: String) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(url);
        }
    }

    pub(super) fn try_recv(&self) -> Option<FetchedFavicon> {
        self.rx.try_recv().ok()
    }
}

impl Drop for FaviconFetcher {
    fn drop(&mut self) {
        // Close channel without blocking UI shutdown if an HTTP timeout is in flight.
        self.tx.take();
    }
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Handle was returned by `WinHttpOpen`/`WinHttpConnect`/`WinHttpOpenRequest`.
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn run_worker(job_rx: &Receiver<String>, res_tx: &Sender<FetchedFavicon>, ui_thread_id: u32) {
    let ua = to_wide_null("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36");
    // SAFETY: `ua` is null-terminated; `WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY` uses system proxy.
    let session = unsafe {
        WinHttpHandle(WinHttpOpen(
            ua.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            ptr::null(),
            ptr::null(),
            0,
        ))
    };
    if session.0.is_null() {
        return;
    }
    // SAFETY: `session` is valid; keep timeouts short (5s connect/resolve, 8s receive).
    unsafe {
        WinHttpSetTimeouts(session.0, 5_000, 5_000, 5_000, 8_000);
    }

    while let Ok(url) = job_rx.recv() {
        if let Some(fetched) = fetch_favicon_for_url(session.0, &url)
            && res_tx.send(fetched).is_ok()
            && ui_thread_id != 0
        {
            // SAFETY: `WM_NULL` wakes `GetMessageW` on `ui_thread_id` with no dangling `HWND`.
            unsafe {
                PostThreadMessageW(ui_thread_id, WM_NULL, 0, 0);
            }
        }
    }
}

fn fetch_favicon_for_url(session: *mut c_void, page_url: &str) -> Option<FetchedFavicon> {
    let orig_origin = origin_root(page_url)?;
    let orig_host = extract_host_from_url(page_url);

    let (final_url, body) = match winhttp_get(session, page_url, MAX_HTML_BYTES) {
        Some(page) => {
            if is_supported_raster_image(&page.body) {
                return Some(FetchedFavicon {
                    page_url: page_url.to_owned(),
                    final_url: page.final_url,
                    image_bytes: page.body,
                });
            }
            (page.final_url, page.body)
        }
        None => (page_url.to_owned(), Vec::new()),
    };

    let final_host = extract_host_from_url(&final_url);
    let final_origin = origin_root(&final_url);
    let same_site = same_site_host(&orig_host, &final_host);

    let mut candidates: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut push_candidate = |candidate: String| {
        if !candidate.is_empty()
            && seen.insert(candidate.clone())
            && candidates.len() < MAX_CANDIDATES
        {
            candidates.push(candidate);
        }
    };

    if !same_site {
        // Redirected cross-host (e.g. login wall): prefer the bookmarked origin's `/favicon.ico`
        // before falling back to anything from the redirected host.
        push_candidate(format!("{orig_origin}/favicon.ico"));
    }

    if !body.is_empty() {
        let html = String::from_utf8_lossy(&body);
        for href in extract_icon_candidates(&html, &final_url) {
            push_candidate(href);
        }
    }

    push_candidate(format!("{orig_origin}/favicon.ico"));
    if let Some(ref f_origin) = final_origin
        && *f_origin != orig_origin
    {
        push_candidate(format!("{f_origin}/favicon.ico"));
    }

    for candidate in candidates {
        if let Some(bytes) = decode_data_image_uri(&candidate)
            && is_supported_raster_image(&bytes)
        {
            return Some(FetchedFavicon {
                page_url: page_url.to_owned(),
                final_url,
                image_bytes: bytes,
            });
        }
        if let Some(resp) = winhttp_get(session, &candidate, MAX_ICON_BYTES)
            && is_supported_raster_image(&resp.body)
        {
            return Some(FetchedFavicon {
                page_url: page_url.to_owned(),
                final_url,
                image_bytes: resp.body,
            });
        }
    }
    None
}

struct HttpResponse {
    final_url: String,
    body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedHttpUrl {
    is_https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_http_url(raw: &str) -> Option<ParsedHttpUrl> {
    let trimmed = raw.trim();
    let (is_https, rest) = if let Some(r) = trimmed
        .get(..8)
        .filter(|s| s.eq_ignore_ascii_case("https://"))
        .and_then(|_| trimmed.get(8..))
    {
        (true, r)
    } else if let Some(r) = trimmed
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("http://"))
        .and_then(|_| trimmed.get(7..))
    {
        (false, r)
    } else {
        return None;
    };

    let without_frag = rest.split('#').next().unwrap_or(rest);
    let (authority_raw, path_and_query) = match without_frag.find(['/', '?']) {
        Some(idx) => {
            let (auth, tail) = without_frag.split_at(idx);
            let pq = if tail.starts_with('?') {
                format!("/{tail}")
            } else {
                tail.to_owned()
            };
            (auth, pq)
        }
        None => (without_frag, "/".to_owned()),
    };
    let authority = authority_raw
        .rsplit_once('@')
        .map_or(authority_raw, |(_, host_part)| host_part);
    if authority.is_empty() {
        return None;
    }

    let default_port = if is_https { 443 } else { 80 };
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open.find(']')?;
        let host = after_open[..close].to_owned();
        let port = after_open[close + 1..]
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(default_port);
        (host, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().ok().unwrap_or(default_port);
        (h.to_owned(), port)
    } else {
        (authority.to_owned(), default_port)
    };
    if host.is_empty() {
        return None;
    }

    Some(ParsedHttpUrl {
        is_https,
        host,
        port,
        path_and_query,
    })
}

fn origin_root(raw: &str) -> Option<String> {
    let parsed = parse_http_url(raw)?;
    let scheme = if parsed.is_https { "https" } else { "http" };
    let default_port = if parsed.is_https { 443 } else { 80 };
    let host_disp = if parsed.host.contains(':') {
        format!("[{}]", parsed.host)
    } else {
        parsed.host
    };
    if parsed.port == default_port {
        Some(format!("{scheme}://{host_disp}"))
    } else {
        Some(format!("{scheme}://{host_disp}:{}", parsed.port))
    }
}

fn same_site_host(a: &str, b: &str) -> bool {
    let a_clean = a.strip_prefix("www.").unwrap_or(a);
    let b_clean = b.strip_prefix("www.").unwrap_or(b);
    !a_clean.is_empty() && a_clean.eq_ignore_ascii_case(b_clean)
}

fn open_response(session: *mut c_void, url: &str) -> Option<(WinHttpHandle, WinHttpHandle, u32)> {
    let parsed = parse_http_url(url)?;
    let host_wide = to_wide_null(&parsed.host);
    let path_wide = to_wide_null(&parsed.path_and_query);
    let verb = to_wide_null("GET");

    // SAFETY: `session` is a valid `WinHttpOpen` handle and `host_wide` is null-terminated.
    let connect =
        unsafe { WinHttpHandle(WinHttpConnect(session, host_wide.as_ptr(), parsed.port, 0)) };
    if connect.0.is_null() {
        return None;
    }

    let flags = if parsed.is_https {
        WINHTTP_FLAG_SECURE
    } else {
        0
    };
    // SAFETY: `connect` is valid and `verb`/`path_wide` are null-terminated.
    let request = unsafe {
        WinHttpHandle(WinHttpOpenRequest(
            connect.0,
            verb.as_ptr(),
            path_wide.as_ptr(),
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            flags,
        ))
    };
    if request.0.is_null() {
        return None;
    }

    // SAFETY: `request` is a valid `WinHttpOpenRequest` handle.
    let sent = unsafe { WinHttpSendRequest(request.0, ptr::null(), 0, ptr::null(), 0, 0, 0) != 0 };
    if !sent {
        return None;
    }

    // SAFETY: `request` was sent successfully.
    if unsafe { WinHttpReceiveResponse(request.0, ptr::null_mut()) } == 0 {
        return None;
    }

    let mut status_code: u32 = 0;
    let mut status_size = u32::try_from(size_of::<u32>()).unwrap_or(4);
    // SAFETY: `status_code` is a properly aligned `u32` matching `status_size`.
    let has_status = unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            ptr::null(),
            (&raw mut status_code).cast(),
            &raw mut status_size,
            ptr::null_mut(),
        ) != 0
    };
    if !has_status {
        return None;
    }
    Some((request, connect, status_code))
}

pub(super) struct DownloadResponse {
    request: WinHttpHandle,
    _connection: WinHttpHandle,
    _session: WinHttpHandle,
    pub(super) length: Option<u64>,
}

impl DownloadResponse {
    pub(super) fn open(url: &str) -> std::io::Result<Self> {
        let agent = to_wide_null("Petal");
        // SAFETY: These WinHTTP handles and buffers are owned by the download worker.
        let session = unsafe {
            WinHttpHandle(WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                ptr::null(),
                ptr::null(),
                0,
            ))
        };
        if session.0.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        unsafe { WinHttpSetTimeouts(session.0, 5000, 5000, 5000, 8000) };
        let (request, connection, status) =
            open_response(session.0, url).ok_or_else(std::io::Error::last_os_error)?;
        if !(200..300).contains(&status) || status == 206 {
            return Err(std::io::Error::other(format!(
                "The download server returned HTTP {status}"
            )));
        }
        let mut length = [0u16; 32];
        let mut bytes = u32::try_from(size_of_val(&length)).unwrap_or(64);
        let length = if unsafe {
            WinHttpQueryHeaders(
                request.0,
                windows_sys::Win32::Networking::WinHttp::WINHTTP_QUERY_CONTENT_LENGTH,
                ptr::null(),
                length.as_mut_ptr().cast(),
                &raw mut bytes,
                ptr::null_mut(),
            )
        } != 0
        {
            let end = length.iter().position(|&c| c == 0).unwrap_or(length.len());
            String::from_utf16_lossy(&length[..end]).parse::<u64>().ok()
        } else {
            None
        };
        Ok(Self {
            request,
            _connection: connection,
            _session: session,
            length,
        })
    }
}

impl std::io::Read for DownloadResponse {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let mut read = 0;
        // SAFETY: WinHTTP writes at most len bytes into the supplied slice.
        if unsafe { WinHttpReadData(self.request.0, buf.as_mut_ptr().cast(), len, &raw mut read) }
            == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(read as usize)
    }
}

fn winhttp_get(session: *mut c_void, url: &str, max_bytes: usize) -> Option<HttpResponse> {
    let (request, _connect, status) = open_response(session, url)?;
    if !(200..300).contains(&status) {
        return None;
    }

    let final_url = query_final_url(request.0).unwrap_or_else(|| url.to_owned());
    let mut body = Vec::new();
    loop {
        if body.len() >= max_bytes {
            break;
        }
        let mut available: u32 = 0;
        // SAFETY: `request` response is ready.
        if unsafe { WinHttpQueryDataAvailable(request.0, &raw mut available) } == 0 {
            break;
        }
        if available == 0 {
            break;
        }
        let remaining = max_bytes - body.len();
        let to_read = usize::try_from(available)
            .unwrap_or(8192)
            .min(remaining)
            .min(16 * 1024);
        let to_read_u32 = u32::try_from(to_read).unwrap_or(16 * 1024);
        let old_len = body.len();
        body.resize(old_len + to_read, 0);
        let mut read_len: u32 = 0;
        // SAFETY: Buffer slice `[old_len..old_len + to_read]` is valid for `to_read_u32` bytes.
        let ok = unsafe {
            WinHttpReadData(
                request.0,
                body[old_len..].as_mut_ptr().cast(),
                to_read_u32,
                &raw mut read_len,
            ) != 0
        };
        if !ok || read_len == 0 {
            body.truncate(old_len);
            break;
        }
        body.truncate(old_len + usize::try_from(read_len).unwrap_or(0));
    }

    Some(HttpResponse { final_url, body })
}

fn query_final_url(request: *mut c_void) -> Option<String> {
    let mut bytes_len: u32 = 0;
    // SAFETY: Query required buffer size first (`NULL` buffer).
    unsafe {
        WinHttpQueryOption(
            request,
            WINHTTP_OPTION_URL,
            ptr::null_mut(),
            &raw mut bytes_len,
        );
    }
    if !(2..=16 * 1024).contains(&bytes_len) {
        return None;
    }
    let u16_len = usize::try_from(bytes_len).ok()?.div_ceil(2);
    let mut buf = vec![0_u16; u16_len];
    // SAFETY: `buf` has at least `bytes_len` bytes.
    let ok = unsafe {
        WinHttpQueryOption(
            request,
            WINHTTP_OPTION_URL,
            buf.as_mut_ptr().cast(),
            &raw mut bytes_len,
        ) != 0
    };
    if !ok {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16(&buf[..end]).ok()
}

pub(super) fn is_supported_raster_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || (bytes.len() >= 6
            && bytes[0] == 0
            && bytes[1] == 0
            && matches!(bytes[2], 1 | 2)
            && bytes[3] == 0)
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || bytes.starts_with(b"BM")
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

fn decode_data_image_uri(uri: &str) -> Option<Vec<u8>> {
    let rest = uri.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let meta_lower = meta.to_ascii_lowercase();
    if !meta_lower.starts_with("image/") || !meta_lower.contains(";base64") {
        return None;
    }
    petal_storage::decode_base64(payload.trim()).ok()
}

fn extract_icon_candidates(html: &str, base_url: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let limit = lower.find("</head>").unwrap_or(lower.len());
    let head = &html[..limit];
    let head_lower = &lower[..limit];

    let mut ranked: Vec<(u8, String)> = Vec::new();
    let mut cursor = 0;
    while let Some(rel_start) = head_lower[cursor..].find("<link") {
        let tag_start = cursor + rel_start;
        let Some(after_tag) = head_lower[tag_start + 5..].chars().next() else {
            break;
        };
        if !after_tag.is_ascii_whitespace() {
            cursor = tag_start + 5;
            continue;
        }
        let Some(tag_end_rel) = head[tag_start..].find('>') else {
            break;
        };
        let tag = &head[tag_start..=(tag_start + tag_end_rel)];
        cursor = tag_start + tag_end_rel + 1;

        let Some(rel_val) = extract_html_attr(tag, "rel") else {
            continue;
        };
        let Some(href_raw) = extract_html_attr(tag, "href") else {
            continue;
        };
        let rel_lower = rel_val.to_ascii_lowercase();
        let tokens: Vec<&str> = rel_lower.split_whitespace().collect();
        let is_apple_icon = tokens
            .iter()
            .any(|t| *t == "apple-touch-icon" || *t == "apple-touch-icon-precomposed");
        let is_std_icon = tokens.contains(&"icon") && !tokens.contains(&"mask-icon");
        if !is_std_icon && !is_apple_icon {
            continue;
        }

        let href_decoded = href_raw.replace("&amp;", "&");
        let href_lower = href_decoded.to_ascii_lowercase();
        let type_lower = extract_html_attr(tag, "type")
            .map(|t| t.to_ascii_lowercase())
            .unwrap_or_default();
        let is_svg = type_lower.contains("svg")
            || href_lower.split(['?', '#']).next().is_some_and(|path| {
                std::path::Path::new(path)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
            });
        if is_svg {
            continue;
        }

        let Some(resolved) = resolve_url(base_url, &href_decoded) else {
            continue;
        };
        let priority = u8::from(!is_std_icon);
        ranked.push((priority, resolved));
    }

    ranked.sort_by_key(|(prio, _)| *prio);
    ranked.into_iter().map(|(_, url)| url).collect()
}

fn extract_html_attr(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let mut i = 5; // skip `<link`
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' {
            break;
        }
        let attr_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
        {
            i += 1;
        }
        let attr_name = &tag[attr_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let slice = &tag[val_start..i];
            if i < bytes.len() {
                i += 1;
            }
            slice
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            &tag[val_start..i]
        };
        if attr_name.eq_ignore_ascii_case(name) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn resolve_url(base_url: &str, raw_href: &str) -> Option<String> {
    let href = raw_href.trim();
    if href.is_empty() {
        return None;
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("data:image/")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
    {
        return Some(href.to_owned());
    }
    let base = parse_http_url(base_url)?;
    let scheme = if base.is_https { "https" } else { "http" };
    if href.starts_with("//") {
        return Some(format!("{scheme}:{href}"));
    }
    let origin = origin_root(base_url)?;
    if href.starts_with('/') {
        return Some(format!("{origin}{href}"));
    }
    let path_only = base.path_and_query.split('?').next().unwrap_or("/");
    let dir = match path_only.rfind('/') {
        Some(idx) => &path_only[..=idx],
        None => "/",
    };
    Some(format!("{origin}{dir}{href}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urls_and_resolves_icon_hrefs() {
        assert_eq!(
            origin_root("https://gemini.google.com/app?hl=en").as_deref(),
            Some("https://gemini.google.com")
        );
        assert_eq!(
            resolve_url(
                "https://gemini.google.com/app",
                "//www.gstatic.com/icon.png"
            )
            .as_deref(),
            Some("https://www.gstatic.com/icon.png")
        );
        assert_eq!(
            resolve_url("https://gemini.google.com/app/chat", "/static/icon.png").as_deref(),
            Some("https://gemini.google.com/static/icon.png")
        );
        assert_eq!(
            resolve_url("https://gemini.google.com/app/chat", "favicon.png").as_deref(),
            Some("https://gemini.google.com/app/favicon.png")
        );
    }

    #[test]
    fn extracts_non_svg_icons_prioritizing_standard_icon() {
        let html = r#"
            <html><head>
              <link rel="icon" type="image/svg+xml" href="/logo.svg">
              <link rel="apple-touch-icon" href="/apple.png">
              <link href="https://www.gstatic.com/lamda/images/gemini_favicon.png?v=1&amp;s=32" rel="shortcut icon">
            </head></html>
        "#;
        let icons = extract_icon_candidates(html, "https://gemini.google.com/app");
        assert_eq!(
            icons,
            vec![
                "https://www.gstatic.com/lamda/images/gemini_favicon.png?v=1&s=32".to_owned(),
                "https://gemini.google.com/apple.png".to_owned(),
            ]
        );
    }

    #[test]
    fn detects_supported_raster_magic_headers() {
        assert!(is_supported_raster_image(b"\x89PNG\r\n\x1a\nrest"));
        assert!(is_supported_raster_image(&[0, 0, 1, 0, 1, 0]));
        assert!(!is_supported_raster_image(b"<html>not an icon</html>"));
        assert!(!is_supported_raster_image(
            b"<svg xmlns='http://www.w3.org/2000/svg'/>"
        ));
    }
}
