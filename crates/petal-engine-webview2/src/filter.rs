use serde::Deserialize;
use std::{cell::RefCell, fmt::Write as _, rc::Rc, sync::mpsc};
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    CallDevToolsProtocolMethodCompletedHandler, DevToolsProtocolEventReceivedEventHandler,
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_CSP_VIOLATION_REPORT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST,
        COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL, ICoreWebView2, ICoreWebView2_22,
        ICoreWebView2Environment, ICoreWebView2WebResourceRequest,
    },
    WebResourceRequestedEventHandler, take_pwstr, wait_with_pump,
};
use windows::core::{HSTRING, Interface, PWSTR, Result, w};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PausedFetch {
    request_id: String,
    redirected_request_id: Option<serde::de::IgnoredAny>,
    request: FetchRequest,
}

#[derive(Deserialize)]
struct FetchRequest {
    url: String,
    method: String,
}

/// A tab's local shields policy, supplied by the composition root.
pub trait ResourcePolicy {
    /// Prepares local rules before a browser-initiated web navigation can request resources.
    fn prepare(&self) {}

    /// Whether to enforce subresource and cosmetic filters for this top-level URL.
    fn enabled(&self, document: &str) -> bool;

    /// Match an HTTP/WS subresource against the shared, verified rules.
    fn blocks(&self, url: &str, document: &str, kind: &str, method: &str) -> bool;

    /// Optional domain-specific cosmetic stylesheet `(css, generichide)` for `document`.
    fn cosmetic_css(&self, _document: &str) -> Option<(String, bool)> {
        None
    }

    /// Optional generic class/ID cosmetic stylesheet for DOM classes and IDs observed on `document`.
    fn generic_cosmetic_css(
        &self,
        _document: &str,
        _classes: &[String],
        _ids: &[String],
    ) -> Option<String> {
        None
    }
}

/// Incoming cosmetic class/ID batch posted by [`COSMETIC_OBSERVER_SCRIPT`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CosmeticQuery {
    pub classes: Vec<String>,
    pub ids: Vec<String>,
}

/// Document-start script injected into `WebView2` tabs for real-time cosmetic ad hiding.
///
/// Strictly guards on `window === window.top` and `http:`/`https:` so internal `about:blank`
/// surfaces (`petal://import`) and cross-origin iframes are untouched.
pub(crate) const COSMETIC_OBSERVER_SCRIPT: &str = r"(() => {
  if (window !== window.top) return;
  if (location.protocol !== 'http:' && location.protocol !== 'https:') return;
  const wv = window.chrome && window.chrome.webview;
  if (!wv || typeof wv.postMessage !== 'function') return;

  const seenClasses = new Set();
  const seenIds = new Set();
  const pendingRoots = new Set();
  const batchSize = 512;
  let domainSheet = null;
  let generichide = false;
  let observer = null;
  let flushTimer = null;

  function applyCss(kind, css) {
    // The browser's stylesheet does not depend on the page permitting inline <style>.
    const sheet = (kind === 'domain' && domainSheet) || new CSSStyleSheet();
    sheet.replaceSync(css);
    if (!document.adoptedStyleSheets.includes(sheet)) document.adoptedStyleSheets.push(sheet);
    if (kind === 'domain') domainSheet = sheet;
  }

  function scanRoots() {
    const classes = [];
    const ids = [];
    function sendBatch() {
      wv.postMessage({ __petal_cosmetic__: 1, classes, ids });
      classes.length = 0;
      ids.length = 0;
    }
    function collect(value, seen, tokens) {
      if (!value || seen.has(value)) return;
      seen.add(value);
      tokens.push(value);
      if (classes.length + ids.length === batchSize) sendBatch();
    }
    for (const root of pendingRoots) {
      if (!root.isConnected) continue;
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
      for (let node = root; node; node = walker.nextNode()) {
        collect(node.id, seenIds, ids);
        for (const name of node.classList) collect(name, seenClasses, classes);
      }
    }
    pendingRoots.clear();
    if (classes.length + ids.length > 0) sendBatch();
  }

  function queueRoot(node) {
    if (node?.nodeType === Node.ELEMENT_NODE) pendingRoots.add(node);
  }

  function scheduleScan(records) {
    for (const record of records) {
      if (pendingRoots.has(document.documentElement)) break;
      if (record.type === 'attributes') queueRoot(record.target);
      for (const node of record.addedNodes) {
        queueRoot(node);
        if (pendingRoots.size >= batchSize) break;
      }
      if (pendingRoots.size >= batchSize) {
        pendingRoots.clear();
        queueRoot(document.documentElement);
        break;
      }
    }
    if (!flushTimer && pendingRoots.size > 0) {
      flushTimer = setTimeout(() => {
        flushTimer = null;
        scanRoots();
      }, 120);
    }
  }

  wv.addEventListener('message', (evt) => {
    const msg = evt && evt.data;
    if (!msg || typeof msg !== 'object' || msg.__petal_cosmetic_css__ !== 1) return;
    if (msg.generichide === true) {
      generichide = true;
      if (observer) {
        observer.disconnect();
        observer = null;
      }
      clearTimeout(flushTimer);
      pendingRoots.clear();
    }
    if (typeof msg.css === 'string' && msg.css.length > 0) {
      applyCss(msg.kind === 'domain' ? 'domain' : 'generic', msg.css);
    }
  });

  function startScanning() {
    if (generichide) return;
    if (document.documentElement) {
      queueRoot(document.documentElement);
      scanRoots();
    }
    observer = new MutationObserver(scheduleScan);
    observer.observe(document, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['class', 'id'],
    });
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', startScanning, { once: true });
  } else {
    startScanning();
  }
})();";

fn is_filterable_scheme(uri: &str) -> bool {
    let Some((scheme, _)) = uri.split_once("://") else {
        return false;
    };
    scheme.eq_ignore_ascii_case("http")
        || scheme.eq_ignore_ascii_case("https")
        || scheme.eq_ignore_ascii_case("ws")
        || scheme.eq_ignore_ascii_case("wss")
}

fn strip_fragment(url: &str) -> &str {
    url.split_once('#').map_or(url, |(base, _)| base)
}

fn read_sec_fetch_dest(req: &ICoreWebView2WebResourceRequest) -> Option<String> {
    unsafe {
        let headers = req.Headers().ok()?;
        let mut raw = PWSTR::null();
        headers.GetHeader(w!("Sec-Fetch-Dest"), &raw mut raw).ok()?;
        let value = take_pwstr(raw);
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_ascii_lowercase())
    }
}

fn classify_document_context(
    uri: &str,
    document: &str,
    sec_fetch_dest: Option<&str>,
) -> Option<&'static str> {
    match sec_fetch_dest {
        Some("iframe" | "frame" | "fencedframe") => Some("subdocument"),
        Some("object" | "embed") => Some("object"),
        Some("document") => None,
        _ => {
            if !document.is_empty() && strip_fragment(uri) == strip_fragment(document) {
                None
            } else {
                Some("subdocument")
            }
        }
    }
}

fn classify_resource_kind(
    ctx: COREWEBVIEW2_WEB_RESOURCE_CONTEXT,
    uri: &str,
    document: &str,
    req: &ICoreWebView2WebResourceRequest,
) -> Option<&'static str> {
    if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
        let dest = read_sec_fetch_dest(req);
        return classify_document_context(uri, document, dest.as_deref());
    }
    let kind = if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT {
        "script"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET {
        "stylesheet"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE {
        "image"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT {
        "font"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA {
        "media"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
        || ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
    {
        "xmlhttprequest"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING {
        "ping"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET {
        "websocket"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_CSP_VIOLATION_REPORT {
        "csp_report"
    } else {
        "other"
    };
    Some(kind)
}

#[derive(Default)]
pub(super) struct Filters {
    policy: Option<Rc<dyn ResourcePolicy>>,
    document: Rc<RefCell<String>>,
    token: Option<i64>,
    registered_with_source_kinds: bool,
    filter_registered: bool,
    intercepts_redirects: bool,
}

impl Filters {
    pub(super) fn bind_redirects(filters: &Rc<RefCell<Self>>, web: &ICoreWebView2) -> Result<()> {
        let filters = Rc::downgrade(filters);
        let mut token = 0;
        unsafe {
            web.GetDevToolsProtocolEventReceiver(w!("Fetch.requestPaused"))?
                .add_DevToolsProtocolEventReceived(
                    &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |web, args| {
                        let (Some(web), Some(args)) = (web, args) else {
                            return Ok(());
                        };
                        let mut json = PWSTR::null();
                        let event = args
                            .ParameterObjectAsJson(&raw mut json)
                            .ok()
                            .and_then(|()| serde_json::from_str::<PausedFetch>(&take_pwstr(json)).ok());
                        let Some(event) = event else {
                            // Release paused requests if the runtime returns an unknown event shape.
                            return web.CallDevToolsProtocolMethod(
                                w!("Fetch.disable"),
                                w!("{}"),
                                &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|s, _| s)),
                            );
                        };
                        let blocked = event.redirected_request_id.is_some()
                            && filters.upgrade().is_some_and(|filters| {
                                filters.borrow().blocks_fetch_redirect(&event.request)
                            });
                        let (command, params) = if blocked {
                            (w!("Fetch.failRequest"), serde_json::json!({
                                "requestId": event.request_id, "errorReason": "BlockedByClient"
                            }))
                        } else {
                            (w!("Fetch.continueRequest"), serde_json::json!({"requestId": event.request_id}))
                        };
                        web.CallDevToolsProtocolMethod(
                            command,
                            &HSTRING::from(params.to_string()),
                            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|s, _| s)),
                        )
                    })),
                    &raw mut token,
                )
        }
    }

    fn blocks_fetch_redirect(&self, request: &FetchRequest) -> bool {
        let doc = self.document.borrow();
        is_filterable_scheme(&request.url)
            && self.policy.as_ref().is_some_and(|policy| {
                policy.enabled(&doc)
                    && policy.blocks(&request.url, &doc, "xmlhttprequest", &request.method)
            })
    }

    pub(super) fn configure_redirects(
        filters: &RefCell<Self>,
        web: &ICoreWebView2,
    ) -> webview2_com::Result<()> {
        let enabled = filters.borrow().has_policy();
        if filters.borrow().intercepts_redirects == enabled {
            return Ok(());
        }
        // WebResourceRequested can miss the follow-up of a fetch/XHR redirect.
        // Pause these requests at the next URL and leave other contexts on the native hook.
        let (command, params) = if enabled {
            (
                w!("Fetch.enable"),
                w!(r#"{"patterns":[{"resourceType":"XHR"},{"resourceType":"Fetch"}]}"#),
            )
        } else {
            (w!("Fetch.disable"), w!("{}"))
        };
        let (tx, rx) = mpsc::channel();
        unsafe {
            web.CallDevToolsProtocolMethod(
                command,
                params,
                &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, _| {
                    let _ = tx.send(status);
                    Ok(())
                })),
            )?;
        }
        wait_with_pump(rx)??;
        filters.borrow_mut().intercepts_redirects = enabled;
        Ok(())
    }

    pub(super) fn install_cosmetic_script(web: &ICoreWebView2) -> webview2_com::Result<()> {
        let (tx, rx) = mpsc::channel();
        unsafe {
            web.AddScriptToExecuteOnDocumentCreated(
                &HSTRING::from(COSMETIC_OBSERVER_SCRIPT),
                &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                    move |status, _| {
                        let _ = tx.send(status);
                        Ok(())
                    },
                )),
            )?;
        }
        wait_with_pump(rx)??;
        Ok(())
    }

    pub(super) fn has_policy(&self) -> bool {
        self.policy.is_some()
    }

    pub(super) fn set(
        &mut self,
        policy: Option<Rc<dyn ResourcePolicy>>,
        web: &ICoreWebView2,
        env: &ICoreWebView2Environment,
        url: &str,
    ) -> Result<()> {
        self.clear(web)?;
        self.policy = policy;
        self.navigation(web, env, url)
    }

    fn clear(&mut self, web: &ICoreWebView2) -> Result<()> {
        unsafe {
            if self.filter_registered {
                if self.registered_with_source_kinds
                    && let Ok(web22) = web.cast::<ICoreWebView2_22>()
                {
                    let _ = web22.RemoveWebResourceRequestedFilterWithRequestSourceKinds(
                        w!("*"),
                        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                        COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                    );
                } else {
                    let _ = web.RemoveWebResourceRequestedFilter(
                        w!("*"),
                        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                    );
                }
                self.filter_registered = false;
                self.registered_with_source_kinds = false;
            }
            if let Some(token) = self.token.take() {
                web.remove_WebResourceRequested(token)?;
            }
        }
        Ok(())
    }

    pub(super) fn navigation(
        &mut self,
        web: &ICoreWebView2,
        env: &ICoreWebView2Environment,
        url: &str,
    ) -> Result<()> {
        if !url.is_empty() {
            self.document.borrow_mut().clone_from(&url.to_owned());
        }
        let Some(policy) = self.policy.clone() else {
            return Ok(());
        };
        if self.token.is_some() {
            return Ok(());
        }
        let doc = self.document.clone();
        let env = env.clone();
        let mut token = 0;
        unsafe {
            web.add_WebResourceRequested(
                &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let current_doc = doc.borrow().clone();
                    if !policy.enabled(&current_doc) {
                        return Ok(());
                    }
                    let req = args.Request()?;
                    let mut uri_raw = PWSTR::null();
                    req.Uri(&raw mut uri_raw)?;
                    let uri = take_pwstr(uri_raw);
                    if !is_filterable_scheme(&uri) {
                        return Ok(());
                    }
                    let mut ctx = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
                    args.ResourceContext(&raw mut ctx)?;
                    let Some(kind) = classify_resource_kind(ctx, &uri, &current_doc, &req) else {
                        return Ok(());
                    };
                    let mut method_raw = PWSTR::null();
                    req.Method(&raw mut method_raw)?;
                    let method = take_pwstr(method_raw);
                    if policy.blocks(&uri, &current_doc, kind, &method) {
                        let headers = if kind == "subdocument" {
                            w!("Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store")
                        } else {
                            w!("Cache-Control: no-store")
                        };
                        args.SetResponse(&env.CreateWebResourceResponse(
                            None,
                            403,
                            w!("Blocked by Petal"),
                            headers,
                        )?)?;
                    }
                    Ok(())
                })),
                &raw mut token,
            )?;
            self.token = Some(token);
            let installed_v22 = web.cast::<ICoreWebView2_22>().ok().is_some_and(|web22| {
                web22
                    .AddWebResourceRequestedFilterWithRequestSourceKinds(
                        w!("*"),
                        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                        COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                    )
                    .is_ok()
            });
            if installed_v22 {
                self.registered_with_source_kinds = true;
                self.filter_registered = true;
            } else {
                if let Err(e) = web
                    .AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)
                {
                    self.clear(web)?;
                    return Err(e);
                }
                self.registered_with_source_kinds = false;
                self.filter_registered = true;
            }
        }
        Ok(())
    }

    pub(super) fn update_source(&self, url: &str) {
        if !url.is_empty() && is_filterable_scheme(url) {
            self.document.borrow_mut().clone_from(&url.to_owned());
        }
    }

    pub(super) fn apply_domain_cosmetic(&self, web: &ICoreWebView2) {
        let Some(policy) = &self.policy else {
            return;
        };
        let doc = self.document.borrow().clone();
        if !is_filterable_scheme(&doc) || !policy.enabled(&doc) {
            return;
        }
        let Some((css, generichide)) = policy.cosmetic_css(&doc) else {
            return;
        };
        if css.is_empty() && !generichide {
            return;
        }
        let payload = serialize_cosmetic_reply("domain", &css, generichide);
        unsafe {
            let _ = web.PostWebMessageAsJson(&HSTRING::from(payload));
        }
    }

    pub(super) fn reply_generic_cosmetic(
        &self,
        web: &ICoreWebView2,
        source_url: &str,
        query: &CosmeticQuery,
    ) {
        let Some(policy) = &self.policy else {
            return;
        };
        if !policy.enabled(source_url) {
            return;
        }
        if let Some(css) = policy.generic_cosmetic_css(source_url, &query.classes, &query.ids)
            && !css.is_empty()
        {
            let payload = serialize_cosmetic_reply("generic", &css, false);
            unsafe {
                let _ = web.PostWebMessageAsJson(&HSTRING::from(payload));
            }
        }
    }
}

fn json_quote(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn serialize_cosmetic_reply(kind: &str, css: &str, generichide: bool) -> String {
    format!(
        r#"{{"__petal_cosmetic_css__":1,"kind":{},"css":{},"generichide":{}}}"#,
        json_quote(kind),
        json_quote(css),
        if generichide { "true" } else { "false" }
    )
}

/// Parses a JSON message posted by [`COSMETIC_OBSERVER_SCRIPT`].
pub(crate) fn parse_cosmetic_message(raw_json: &str) -> Option<CosmeticQuery> {
    let trimmed = raw_json.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    if !has_cosmetic_marker(trimmed) {
        return None;
    }
    let classes = extract_json_string_array(trimmed, "classes").unwrap_or_default();
    let ids = extract_json_string_array(trimmed, "ids").unwrap_or_default();
    if classes.is_empty() && ids.is_empty() {
        return None;
    }
    Some(CosmeticQuery { classes, ids })
}

fn has_cosmetic_marker(json: &str) -> bool {
    let Some(pos) = json.find("\"__petal_cosmetic__\"") else {
        return false;
    };
    let rest = json[pos + "\"__petal_cosmetic__\"".len()..].trim_start();
    let Some(after_colon) = rest.strip_prefix(':') else {
        return false;
    };
    let val = after_colon.trim_start();
    val.starts_with('1') && val.as_bytes().get(1).is_none_or(|b| !b.is_ascii_digit())
}

fn extract_json_string_array(json: &str, key: &str) -> Option<Vec<String>> {
    let needle = format!("\"{key}\"");
    let pos = json.find(&needle)?;
    let rest = json[pos + needle.len()..].trim_start();
    let after_colon = rest.strip_prefix(':')?.trim_start();
    let mut chars = after_colon.chars();
    if chars.next()? != '[' {
        return None;
    }
    let mut out = Vec::new();
    loop {
        let mut next = None;
        for ch in chars.by_ref() {
            if !ch.is_ascii_whitespace() {
                next = Some(ch);
                break;
            }
        }
        match next? {
            ']' => return Some(out),
            ',' => {}
            '"' => {
                let mut s = String::new();
                while let Some(ch) = chars.next() {
                    if ch == '\\' {
                        let esc = chars.next()?;
                        match esc {
                            '"' => s.push('"'),
                            '\\' => s.push('\\'),
                            '/' => s.push('/'),
                            'n' => s.push('\n'),
                            'r' => s.push('\r'),
                            't' => s.push('\t'),
                            other => s.push(other),
                        }
                    } else if ch == '"' {
                        if !s.is_empty() && out.len() < 512 {
                            out.push(s);
                        }
                        break;
                    } else {
                        s.push(ch);
                    }
                }
            }
            _ => return None,
        }
    }
}

/// Map a local filter bundle for signature verification and engine initialization.
pub fn with_mapped_filter_bundle<T>(
    path: &std::path::Path,
    load: impl FnOnce(&[u8]) -> T,
) -> std::io::Result<T> {
    use std::os::windows::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(path)?;
    // SAFETY: FILE_SHARE_READ denies concurrent writers and truncation. Keep the handle open
    // throughout verification and parsing, and release the view before closing it.
    let mapping = unsafe { memmap2::Mmap::map(&file) }?;
    Ok(load(&mapping))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_main_frame_versus_iframe_document_requests() {
        assert_eq!(
            classify_document_context(
                "https://example.com/",
                "https://example.com/",
                Some("document")
            ),
            None
        );
        assert_eq!(
            classify_document_context(
                "https://googleads.g.doubleclick.net/frame",
                "https://example.com/",
                Some("iframe")
            ),
            Some("subdocument")
        );
        assert_eq!(
            classify_document_context(
                "http://ads.example.test/slot.html",
                "http://news.example.test/page",
                None
            ),
            Some("subdocument")
        );
        assert_eq!(
            classify_document_context(
                "http://news.example.test/page#section",
                "http://news.example.test/page",
                None
            ),
            None
        );
    }

    #[test]
    fn parses_cosmetic_query_messages_and_ignores_other_payloads() {
        let parsed = parse_cosmetic_message(
            r#"{"__petal_cosmetic__":1,"classes":["ad-banner","hero"],"ids":["Ad-Container"]}"#,
        )
        .expect("must parse cosmetic batch");
        assert_eq!(parsed.classes, vec!["ad-banner", "hero"]);
        assert_eq!(parsed.ids, vec!["Ad-Container"]);
        assert_eq!(
            parse_cosmetic_message(r#"{"__petal_pw__":1,"kind":"query"}"#),
            None
        );
        assert_eq!(
            parse_cosmetic_message(r#"{"__petal_cosmetic__":1,"classes":[],"ids":[]}"#),
            None
        );
    }

    #[test]
    fn serializes_cosmetic_reply_with_escaped_css() {
        let json = serialize_cosmetic_reply(
            "domain",
            ".ad[title=\"x\"]{display:none!important;}\n",
            true,
        );
        assert!(json.contains("\"__petal_cosmetic_css__\":1"));
        assert!(json.contains("\"kind\":\"domain\""));
        assert!(json.contains("\"generichide\":true"));
        assert!(json.contains("\\\"x\\\""));
    }
}
