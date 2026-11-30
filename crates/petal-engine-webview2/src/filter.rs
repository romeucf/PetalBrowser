use std::{cell::RefCell, rc::Rc};
use webview2_com::{
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST, ICoreWebView2,
        ICoreWebView2Environment,
    },
    WebResourceRequestedEventHandler, take_pwstr,
};
use windows::core::{PWSTR, Result, w};

/// A tab's local shields policy, supplied by the composition root.
pub trait ResourcePolicy {
    /// Whether to install subresource filters for this top-level URL.
    fn enabled(&self, document: &str) -> bool;
    /// Match an HTTP subresource against the shared, verified rules.
    fn blocks(&self, url: &str, document: &str, kind: &str, method: &str) -> bool;
}
const CONTEXTS: &[(COREWEBVIEW2_WEB_RESOURCE_CONTEXT, &str)] = &[
    (COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT, "script"),
    (COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET, "stylesheet"),
    (COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE, "image"),
    (COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT, "font"),
    (COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA, "media"),
    (
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST,
        "xmlhttprequest",
    ),
    (COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH, "xmlhttprequest"),
];
#[derive(Default)]
pub(super) struct Filters {
    policy: Option<Rc<dyn ResourcePolicy>>,
    document: Rc<RefCell<String>>,
    token: Option<i64>,
    count: usize,
}
impl Filters {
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
            while self.count > 0 {
                let ctx = CONTEXTS[self.count - 1].0;
                web.RemoveWebResourceRequestedFilter(w!("*"), ctx)?;
                self.count -= 1;
            }
            if let Some(token) = self.token {
                web.remove_WebResourceRequested(token)?;
                self.token = None;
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
        let Some(policy) = self.policy.clone() else {
            return Ok(());
        };
        if !policy.enabled(url) {
            return self.clear(web);
        }
        self.document.borrow_mut().clone_from(&url.to_owned());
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
                    let mut ctx = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
                    args.ResourceContext(&raw mut ctx)?;
                    let Some((_, kind)) = CONTEXTS.iter().find(|(c, _)| *c == ctx) else {
                        return Ok(());
                    };
                    let mut uri = PWSTR::null();
                    let req = args.Request()?;
                    req.Uri(&raw mut uri)?;
                    let mut method = PWSTR::null();
                    req.Method(&raw mut method)?;
                    if policy.blocks(&take_pwstr(uri), &doc.borrow(), kind, &take_pwstr(method)) {
                        args.SetResponse(&env.CreateWebResourceResponse(
                            None,
                            403,
                            w!("Blocked by Petal"),
                            w!("Cache-Control: no-store"),
                        )?)?;
                    }
                    Ok(())
                })),
                &raw mut token,
            )?;
            self.token = Some(token);
            for (ctx, _) in CONTEXTS {
                if let Err(e) = web.AddWebResourceRequestedFilter(w!("*"), *ctx) {
                    self.clear(web)?;
                    return Err(e);
                }
                self.count += 1;
            }
        }
        Ok(())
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
