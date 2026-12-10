use crate::{
    filter::{Filters, ResourcePolicy},
    memory,
};
use petal_core::engine::DownloadControl;
use petal_core::{
    CreateTabRequest, EngineAdapter, EngineError, EngineEvent, EngineEventCallback,
    FindInPageOptions, FindInPageResult, MAX_ZOOM_FACTOR, MIN_ZOOM_FACTOR, MemoryPressureLevel,
    MemoryPurgeReport, NavigationTarget, PrintToPdfOptions, ProfileMode, ReloadMode,
    RendererProcessInfo, SerializedHistory, TabId, TabLifecycleState, TabSnapshot,
    extract_host_from_url,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, CallDevToolsProtocolMethodCompletedHandler, CoTaskMemPWSTR,
    ContainsFullScreenElementChangedEventHandler, ContextMenuRequestedEventHandler,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    CustomItemSelectedEventHandler, DOMContentLoadedEventHandler, DocumentTitleChangedEventHandler,
    FaviconChangedEventHandler, FindStartCompletedHandler, GetFaviconCompletedHandler,
    HistoryChangedEventHandler, IsDocumentPlayingAudioChangedEventHandler,
    IsMutedChangedEventHandler,
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_COLOR, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
        COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND, COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_IMAGE,
        COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, COREWEBVIEW2_KEY_EVENT_KIND,
        COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN,
        COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC, COREWEBVIEW2_PROCESS_KIND,
        COREWEBVIEW2_PROCESS_KIND_RENDERER, CreateCoreWebView2EnvironmentWithOptions,
        GetAvailableCoreWebView2BrowserVersionString, ICoreWebView2, ICoreWebView2_2,
        ICoreWebView2_8, ICoreWebView2_11, ICoreWebView2_13, ICoreWebView2_15, ICoreWebView2_28,
        ICoreWebView2ContextMenuItem, ICoreWebView2ContextMenuTarget, ICoreWebView2Controller,
        ICoreWebView2Controller2, ICoreWebView2Deferral, ICoreWebView2Environment,
        ICoreWebView2Environment8, ICoreWebView2Environment9, ICoreWebView2Environment10,
        ICoreWebView2Environment15, ICoreWebView2NavigationStartingEventArgs,
        ICoreWebView2NewWindowRequestedEventArgs,
    },
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, SourceChangedEventHandler, WebMessageReceivedEventHandler,
    WindowCloseRequestedEventHandler, take_pwstr, wait_with_pump,
};
use windows::{
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::Imaging::{
            CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPRGBA,
            GUID_WICPixelFormat32bppRGBA, IWICBitmapDecoder, IWICImagingFactory,
            WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
            WICDecodeMetadataCacheOnDemand,
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoCreateInstance,
            CoInitializeEx, CoUninitialize, IStream,
        },
        UI::WindowsAndMessaging::GetClientRect,
    },
    core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w},
};

type Result<T> = std::result::Result<T, EngineError>;
fn error(e: impl std::fmt::Display) -> EngineError {
    EngineError::BackendUnavailable(e.to_string())
}
fn is_navigable_http_url(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, rest)| {
        !rest.is_empty()
            && (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
    })
}
fn is_file_url(url: &str) -> bool {
    url.split_once("://")
        .is_some_and(|(scheme, path)| scheme.eq_ignore_ascii_case("file") && !path.is_empty())
}
fn open_link_in_new_tab_label(open_in_new_window_label: &str) -> &'static str {
    let cleaned: String = open_in_new_window_label
        .chars()
        .filter(|&c| c != '&')
        .collect();
    if cleaned.to_ascii_lowercase().starts_with("open ") {
        "Open link in new tab"
    } else {
        "Abrir link em nova aba"
    }
}
fn decode_icon_from_decoder(
    factory: &IWICImagingFactory,
    decoder: &IWICBitmapDecoder,
) -> windows::core::Result<Box<[u8; 1024]>> {
    unsafe {
        let frame_count = decoder.GetFrameCount().unwrap_or(1).max(1);
        let mut best_frame = decoder.GetFrame(0)?;
        let mut best_width = 0_u32;
        if let Ok((w, h)) = {
            let (mut w, mut h) = (0_u32, 0_u32);
            best_frame.GetSize(&raw mut w, &raw mut h).map(|()| (w, h))
        } {
            best_width = w.min(h);
        }
        if frame_count > 1 {
            for idx in 1..frame_count.min(16) {
                let Ok(frame) = decoder.GetFrame(idx) else {
                    continue;
                };
                let (mut w, mut h) = (0_u32, 0_u32);
                if frame.GetSize(&raw mut w, &raw mut h).is_ok() {
                    let dim = w.min(h);
                    if (best_width < 16 && dim > best_width)
                        || ((16..=64).contains(&dim)
                            && (!(16..=64).contains(&best_width) || dim > best_width))
                    {
                        best_frame = frame;
                        best_width = dim;
                    }
                }
            }
        }
        let pre_converter = factory.CreateFormatConverter()?;
        pre_converter.Initialize(
            &best_frame,
            &GUID_WICPixelFormat32bppPRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(&pre_converter, 16, 16, WICBitmapInterpolationModeFant)?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            &scaler,
            &GUID_WICPixelFormat32bppRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let mut pixels = Box::new([0; 1024]);
        converter.CopyPixels(std::ptr::null(), 64, pixels.as_mut_slice())?;
        Ok(pixels)
    }
}

fn decode_icon(stream: &IStream) -> windows::core::Result<Box<[u8; 1024]>> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = factory.CreateDecoderFromStream(
            stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        decode_icon_from_decoder(&factory, &decoder)
    }
}

/// Decodes raw encoded image bytes (`PNG`, `ICO`, `JPEG`, `BMP`, `GIF`, `WEBP`) into a
/// `16x16` `RGBA8` (`1024`-byte) favicon buffer via Windows Imaging Component (`WIC`).
pub fn decode_favicon_bytes(bytes: &[u8]) -> Option<Box<[u8; 1024]>> {
    if bytes.is_empty() {
        return None;
    }
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let wic_stream = factory.CreateStream().ok()?;
        wic_stream.InitializeFromMemory(bytes).ok()?;
        let stream: IStream = wic_stream.cast().ok()?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        decode_icon_from_decoder(&factory, &decoder).ok()
    }
}

const MAX_WALLPAPER_FILE_BYTES: u64 = 32 * 1024 * 1024;

/// Decodes a local image file (`PNG`, `JPEG`, `BMP`, `WEBP`, `GIF`) off-UI-thread via `WIC`,
/// scaling aspect-preservingly to fit inside `max_width x max_height`, into top-down `32bpp BGRA`.
///
/// Initializes COM cleanly on background worker threads and never holds a file handle lock open
/// after reading. Returns `None` if the file is missing, oversized, or unreadable.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn decode_image_file_bgra(
    path: &std::path::Path,
    max_width: u32,
    max_height: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_WALLPAPER_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let max_w = max_width.max(1);
    let max_h = max_height.max(1);

    unsafe {
        let com_init = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _com_guard = com_init.is_ok().then_some(Apartment);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let wic_stream = factory.CreateStream().ok()?;
        wic_stream.InitializeFromMemory(&bytes).ok()?;
        let stream: IStream = wic_stream.cast().ok()?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut src_w, mut src_h) = (0_u32, 0_u32);
        frame.GetSize(&raw mut src_w, &raw mut src_h).ok()?;
        if src_w == 0 || src_h == 0 {
            return None;
        }
        let scale = ((f64::from(max_w) / f64::from(src_w))
            .min(f64::from(max_h) / f64::from(src_h)))
        .min(1.0);
        let dst_w = ((f64::from(src_w) * scale).round() as u32).clamp(1, max_w);
        let dst_h = ((f64::from(src_h) * scale).round() as u32).clamp(1, max_h);

        let converter = factory.CreateFormatConverter().ok()?;
        if dst_w != src_w || dst_h != src_h {
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&frame, dst_w, dst_h, WICBitmapInterpolationModeFant)
                .ok()?;
            converter
                .Initialize(
                    &scaler,
                    &GUID_WICPixelFormat32bppBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .ok()?;
        } else {
            converter
                .Initialize(
                    &frame,
                    &GUID_WICPixelFormat32bppBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .ok()?;
        }

        let stride = dst_w.checked_mul(4)?;
        let total_bytes = (stride as usize).checked_mul(dst_h as usize)?;
        let mut pixels = vec![0_u8; total_bytes];
        converter
            .CopyPixels(std::ptr::null(), stride, pixels.as_mut_slice())
            .ok()?;
        Some((dst_w, dst_h, pixels))
    }
}
struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

/// Snapshot of a `WebView2` download operation delivered via [`PageEvent::Download`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadNotice {
    /// Originating tab ID.
    pub tab: TabId,
    /// Monotonic session-local download ID.
    pub download_id: u64,
    /// Whether this operation belongs to an off-the-record profile.
    pub private: bool,
    /// Whether the operation supports resuming in its current state.
    pub can_resume: bool,
    /// Source URL.
    pub url: String,
    /// Local destination path on disk.
    pub target_path: String,
    /// Reported MIME type.
    pub mime_type: String,
    /// Bytes received so far.
    pub bytes_received: u64,
    /// Total expected bytes, if known.
    pub total_bytes: Option<u64>,
    /// Recent measured transfer rate in bytes per second, when available.
    pub bytes_per_second: Option<u64>,
    /// Current download lifecycle state.
    pub state: petal_core::features::DownloadState,
}

/// Page notifications delivered on the owner thread after Windows dispatch.
#[derive(Debug)]
pub enum PageEvent {
    /// Displayed URL changed.
    Source(TabId, String),
    /// Page title changed.
    Title(TabId, String),
    /// Source URL and its current site icon in 16 by 16 RGBA pixels.
    Favicon(TabId, String, Option<Box<[u8; 1024]>>),
    /// Navigation began.
    Loading(TabId),
    /// Navigation ended, with its success flag.
    Finished(TabId, bool),
    /// Back/forward availability changed.
    History(TabId),
    /// Web content entered or exited HTML5 full-screen mode.
    Fullscreen(TabId, bool),
    /// Document audio playback state changed (`IsDocumentPlayingAudio`).
    AudioPlaying(TabId, bool),
    /// Tab mute state changed (`IsMuted`).
    AudioMuted(TabId, bool),
    /// A download started, progressed, completed, or was interrupted.
    Download(DownloadNotice),
    /// Trusted JSON message posted by an internal Petal HTML surface.
    WebMessage(TabId, String),
    /// `http:`/`https:` page detected a login form and asks for matching credential labels.
    CredentialQuery {
        /// Originating tab ID.
        tab: TabId,
        /// Authoritative `WebView2` source URL.
        origin_url: String,
    },
    /// Page requested full credentials for one saved credential ID.
    CredentialFillRequest {
        /// Originating tab ID.
        tab: TabId,
        /// Authoritative `WebView2` source URL.
        origin_url: String,
        /// Selected saved credential ID.
        credential_id: i64,
    },
    /// User submitted a web form containing a non-empty password.
    CredentialSubmitted {
        /// Originating tab ID.
        tab: TabId,
        /// Authoritative `WebView2` source URL.
        origin_url: String,
        /// Captured username or email (may be empty).
        username: String,
        /// Captured non-empty password.
        password: String,
    },
    /// User completed a horizontal trackpad swipe gesture requesting history navigation.
    SwipeNavigate {
        /// Originating tab ID.
        tab: TabId,
        /// `false` for previous page (`GoBack`), `true` for following page (`GoForward`).
        forward: bool,
    },
    /// Open a page link or image source in another tab.
    OpenUrlInNewTab {
        /// Originating tab ID.
        tab: TabId,
        /// Target URL.
        url: String,
    },
    /// Open a user-initiated window with its original opener connection.
    OpenPopup {
        /// Originating tab ID.
        tab: TabId,
        /// Deferred window request and its initial tab presentation.
        request: PopupRequest,
    },
    /// A script-opened tab called `window.close()`.
    ClosePopup {
        /// Popup tab ID.
        tab: TabId,
        /// Tab that opened the popup.
        opener: TabId,
    },
    /// User chose "Open image in another window" from the page context menu.
    OpenImageInNewWindow {
        /// Originating tab ID.
        tab: TabId,
        /// Image source URL.
        url: String,
    },
}

/// A pending `WebView2` window request owned by the UI apartment.
#[derive(Debug)]
pub struct PopupRequest {
    /// Initial address before `WebView2` takes over navigation.
    pub url: String,
    /// Whether the site asked for a separate popup rather than a regular tab.
    pub foreground: bool,
    args: ICoreWebView2NewWindowRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

impl Drop for PopupRequest {
    fn drop(&mut self) {
        // The event is already handled, so dropping a request without a view cancels it.
        let _ = unsafe { self.deferral.Complete() };
    }
}

struct View {
    filters: Rc<RefCell<Filters>>,
    activity: memory::Activity,
    scroll: Rc<Cell<u32>>,
    low: Cell<bool>,
    internal_html: Rc<Cell<bool>>,
    pending_internal_navigation: Rc<Cell<bool>>,
    pending_swipe_entrance: Rc<Cell<Option<bool>>>,
    controller: ICoreWebView2Controller,
    web: ICoreWebView2,
}
impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = self.controller.Close();
        }
    }
}
struct Tab {
    policy: Option<Rc<dyn ResourcePolicy>>,
    state: TabSnapshot,
    audio_playing: bool,
    view: Option<View>,
}

type EnvironmentResult = windows::core::Result<ICoreWebView2Environment>;
type ShortcutHandler = Rc<dyn Fn(u16) -> bool>;

/// Browser controllers and profiles owned by one UI apartment.
pub struct WebView2EngineAdapter {
    hwnd: HWND,
    profile: PathBuf,
    environments: [Option<ICoreWebView2Environment>; 2],
    pending_environments: [Option<mpsc::Receiver<EnvironmentResult>>; 2],
    default_policy: Option<Rc<dyn ResourcePolicy>>,
    tabs: BTreeMap<TabId, Tab>,
    tab_hosts: Rc<RefCell<BTreeMap<TabId, HWND>>>,
    host_shortcuts: Rc<RefCell<BTreeMap<isize, ShortcutHandler>>>,
    next: u64,
    events: Rc<RefCell<Vec<PageEvent>>>,
    downloads: memory::DownloadOperations,
    download_directory: Option<PathBuf>,
    callback: Option<EngineEventCallback>,
    shortcut: ShortcutHandler,
    processes: crate::shutdown::Processes,
    stopped: bool,
    _sta: Apartment,
}

impl WebView2EngineAdapter {
    /// Attaches to a child HWND owned by the calling UI thread.
    /// The owner must retain the window until the adapter is dropped.
    pub fn new(
        hwnd: isize,
        profile: PathBuf,
        shortcut: impl Fn(u16) -> bool + 'static,
    ) -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(error)?;
        }
        let sta = Apartment;
        let mut version = PWSTR::null();
        unsafe{GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(),&raw mut version)}
            .map_err(|e|error(format!("Install or repair Microsoft Edge WebView2 Evergreen Runtime from microsoft.com/edge/webview2 and restart Petal. ({e})")))?;
        drop(CoTaskMemPWSTR::from(version));
        Ok(Self::in_apartment(hwnd, profile, Rc::new(shortcut), sta))
    }
    fn in_apartment(
        hwnd: isize,
        profile: PathBuf,
        shortcut: Rc<dyn Fn(u16) -> bool>,
        sta: Apartment,
    ) -> Self {
        let mut host_shortcuts = BTreeMap::new();
        host_shortcuts.insert(hwnd, shortcut.clone());
        Self {
            hwnd: HWND(hwnd as *mut _),
            profile,
            environments: [None, None],
            pending_environments: [None, None],
            default_policy: None,
            tabs: BTreeMap::new(),
            tab_hosts: Rc::default(),
            host_shortcuts: Rc::new(RefCell::new(host_shortcuts)),
            next: 1,
            events: Rc::default(),
            downloads: Rc::default(),
            download_directory: None,
            callback: None,
            shortcut,
            processes: crate::shutdown::Processes::default(),
            stopped: false,
            _sta: sta,
        }
    }
    /// Registers an additional host child HWND and shortcut handler for multi-window mode.
    pub fn register_host(&mut self, hwnd: isize, shortcut: impl Fn(u16) -> bool + 'static) {
        self.host_shortcuts
            .borrow_mut()
            .insert(hwnd, Rc::new(shortcut));
    }
    /// Unregisters a host child HWND after its window closes or merges into another window.
    pub fn unregister_host(&mut self, hwnd: isize) {
        if hwnd != self.hwnd.0 as isize {
            self.host_shortcuts.borrow_mut().remove(&hwnd);
        }
    }
    fn host_hwnd(&self, id: TabId) -> HWND {
        self.tab_hosts
            .borrow()
            .get(&id)
            .copied()
            .unwrap_or(self.hwnd)
    }
    /// Returns whether the tab's document is currently playing audio.
    pub fn is_audio_playing(&self, id: TabId) -> Result<bool> {
        Ok(self.tab(id)?.audio_playing)
    }
    /// Sets cached audio-playing state for tests or external updates.
    #[cfg(test)]
    fn set_audio_playing_for_test(&mut self, id: TabId, playing: bool) -> Result<()> {
        self.tabs
            .get_mut(&id)
            .ok_or(EngineError::TabNotFound(id))?
            .audio_playing = playing;
        Ok(())
    }
    /// Creates a tab bound to a specific host child HWND instead of the primary adapter HWND.
    pub fn create_tab_in_host(&mut self, hwnd: isize, r: CreateTabRequest) -> Result<TabId> {
        self.create_tab_with_host(HWND(hwnd as *mut _), r)
    }
    /// Creates a tab in the opener's profile and lets `WebView2` perform the requested navigation.
    pub fn create_popup_tab(&mut self, opener: TabId, request: PopupRequest) -> Result<TabId> {
        self.view(opener)?;
        let profile = self.tab(opener)?.state.profile;
        let id = self.create_tab_with_host(
            self.host_hwnd(opener),
            CreateTabRequest {
                profile,
                initial_target: NavigationTarget::NativeHome,
                pinned: false,
            },
        )?;
        if let Err(err) = self.attach_popup(id, opener, profile, &request) {
            self.destroy_tab(id)?;
            return Err(err);
        }
        drop(request);
        Ok(id)
    }

    fn attach_popup(
        &mut self,
        id: TabId,
        opener: TabId,
        profile: ProfileMode,
        request: &PopupRequest,
    ) -> Result<()> {
        if let Some(policy) = &self.tab(id)?.policy {
            policy.prepare();
        }
        let view = self.create_view(id, profile == ProfileMode::Incognito)?;
        let inbox = self.events.clone();
        let mut token = 0;
        unsafe {
            view.web
                .add_WindowCloseRequested(
                    &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                        inbox
                            .borrow_mut()
                            .push(PageEvent::ClosePopup { tab: id, opener });
                        Ok(())
                    })),
                    &raw mut token,
                )
                .map_err(error)?;
            // An unnavigated view in the same environment/profile preserves window.opener.
            request.args.SetNewWindow(&view.web).map_err(error)?;
        }
        let tab = self.tabs.get_mut(&id).ok_or(EngineError::TabNotFound(id))?;
        tab.state.target = NavigationTarget::Url(request.url.clone());
        tab.view = Some(view);
        Ok(())
    }
    /// Moves an existing tab (including its live `WebView2` controller, if any) to another host HWND.
    pub fn set_tab_host(&mut self, id: TabId, hwnd: isize) -> Result<()> {
        if !self.tabs.contains_key(&id) {
            return Err(EngineError::TabNotFound(id));
        }
        let target = HWND(hwnd as *mut _);
        self.tab_hosts.borrow_mut().insert(id, target);
        if let Some(view) = self.tabs.get(&id).and_then(|t| t.view.as_ref()) {
            unsafe { view.controller.SetParentWindow(target) }.map_err(error)?;
            self.size_view(id, view)?;
        }
        Ok(())
    }
    /// Starts loading the local environment metadata for an address the user is editing.
    /// A `WebView2` controller and its processes are created only on navigation.
    pub fn prepare_navigation(&mut self, profile: ProfileMode) {
        let private = profile == ProfileMode::Incognito;
        let index = usize::from(private);
        if !self.stopped
            && self.environments[index].is_none()
            && self.pending_environments[index].is_none()
        {
            self.pending_environments[index] = self.start_environment(private).ok();
        }
    }

    fn start_environment(&self, private: bool) -> Result<mpsc::Receiver<EnvironmentResult>> {
        let path = HSTRING::from(
            self.profile
                .join(if private { "Private" } else { "Default" })
                .as_os_str(),
        );
        let (tx, rx) = mpsc::channel();
        let done =
            CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |status, env| {
                let _ = tx.send(status.and_then(|()| env.ok_or_else(windows::core::Error::empty)));
                Ok(())
            }));
        unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                &path,
                &memory::options().map_err(error)?,
                &done,
            )
        }
        .map_err(error)?;
        Ok(rx)
    }

    fn environment(&mut self, private: bool) -> Result<ICoreWebView2Environment> {
        let index = usize::from(private);
        if let Some(env) = &self.environments[index] {
            return Ok(env.clone());
        }
        if let Some(rx) = self.pending_environments[index].take()
            && let Ok(env) = wait_with_pump(rx).map_err(error)?
        {
            self.environments[index] = Some(env.clone());
            return Ok(env);
        }
        let env = wait_with_pump(self.start_environment(private)?)
            .map_err(error)?
            .map_err(error)?;
        self.environments[index] = Some(env.clone());
        Ok(env)
    }
    fn create_view(&mut self, id: TabId, private: bool) -> Result<View> {
        let env = self.environment(private)?;
        let (tx, rx) = mpsc::channel();
        let done = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |status, controller| {
                let _ = tx
                    .send(status.and_then(|()| controller.ok_or_else(windows::core::Error::empty)));
                Ok(())
            },
        ));
        let host_hwnd = self.host_hwnd(id);
        unsafe {
            if private {
                let ext: ICoreWebView2Environment10 = env.cast().map_err(error)?;
                let options = ext.CreateCoreWebView2ControllerOptions().map_err(error)?;
                options.SetIsInPrivateModeEnabled(true).map_err(error)?;
                ext.CreateCoreWebView2ControllerWithOptions(host_hwnd, &options, &done)
            } else {
                env.CreateCoreWebView2Controller(host_hwnd, &done)
            }
        }
        .map_err(error)?;
        let controller = wait_with_pump(rx).map_err(error)?.map_err(error)?;
        if let Ok(c2) = controller.cast::<ICoreWebView2Controller2>() {
            let _ = unsafe {
                c2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                    A: 255,
                    R: 0x0C,
                    G: 0x0C,
                    B: 0x0F,
                })
            };
        }
        let web = unsafe { controller.CoreWebView2() }.map_err(error)?;
        if !private {
            self.download_directory = web
                .cast::<ICoreWebView2_13>()
                .ok()
                .and_then(|web| {
                    // SAFETY: The profile and the output buffer belong to this STA.
                    let mut path = PWSTR::null();
                    unsafe {
                        web.Profile()
                            .ok()?
                            .DefaultDownloadFolderPath(&raw mut path)
                            .ok()?;
                    };
                    let value = take_pwstr(path);
                    (!value.is_empty()).then(|| PathBuf::from(value))
                })
                .or_else(|| self.download_directory.take());
        }
        let (activity, observing) = memory::Activity::observe(
            &web,
            id,
            private,
            self.events.clone(),
            self.downloads.clone(),
        );
        let mut pid = 0;
        unsafe { web.BrowserProcessId(&raw mut pid) }.map_err(error)?;
        self.processes.track(pid);
        memory::configure(&web).map_err(error)?;
        let filters = Rc::new(RefCell::new(Filters::default()));
        filters
            .borrow_mut()
            .set(self.tab(id)?.policy.clone(), &web, &env, "")
            .map_err(error)?;
        let view = View {
            controller,
            web,
            filters,
            activity,
            scroll: Rc::default(),
            low: Cell::new(false),
            internal_html: Rc::new(Cell::new(false)),
            pending_internal_navigation: Rc::new(Cell::new(false)),
            pending_swipe_entrance: Rc::new(Cell::new(None)),
        };
        let active = self.tab(id)?.state.lifecycle == TabLifecycleState::Active;
        unsafe { view.controller.SetIsVisible(active) }.map_err(error)?;
        self.bind_events(id, &view, env).map_err(error)?;
        self.size_view(id, &view)?;
        Filters::install_cosmetic_script(&view.web).map_err(error)?;
        Filters::bind_redirects(&view.filters, &view.web).map_err(error)?;
        Filters::configure_redirects(&view.filters, &view.web).map_err(error)?;
        view.activity.finish_observing(observing);
        Ok(view)
    }
    fn bind_events(
        &self,
        id: TabId,
        v: &View,
        env: ICoreWebView2Environment,
    ) -> windows::core::Result<()> {
        let mut token = 0;
        // Controller.Close releases all registered handlers. Closures retain only the inbox.
        self.bind_document_events(id, v, &mut token)?;
        unsafe {
            // Defer accepted popups until the UI can supply a tab with Petal's filters.
            let popup_inbox = self.events.clone();
            let popup_internal = v.internal_html.clone();
            v.web.add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                    let args = args.ok_or_else(windows::core::Error::empty)?;
                    args.SetHandled(true)?;
                    if popup_internal.get() {
                        return Ok(());
                    }
                    let mut initiated = BOOL::default();
                    args.IsUserInitiated(&raw mut initiated)?;
                    if !initiated.as_bool() {
                        return Ok(());
                    }
                    let mut raw_uri = PWSTR::null();
                    args.Uri(&raw mut raw_uri)?;
                    let mut url = take_pwstr(raw_uri);
                    let blank = url.is_empty() || url == "about:blank";
                    if !blank && !is_navigable_http_url(&url) {
                        return Ok(());
                    }
                    if url.is_empty() {
                        url.push_str("about:blank");
                    }
                    let (mut sized, mut positioned) = (BOOL::default(), BOOL::default());
                    let features = args.WindowFeatures()?;
                    features.HasSize(&raw mut sized)?;
                    features.HasPosition(&raw mut positioned)?;
                    let deferral = args.GetDeferral()?;
                    popup_inbox.borrow_mut().push(PageEvent::OpenPopup {
                        tab: id,
                        request: PopupRequest {
                            url,
                            foreground: blank || sized.as_bool() || positioned.as_bool(),
                            args,
                            deferral,
                        },
                    });
                    Ok(())
                })),
                &raw mut token,
            )?;
            self.bind_context_menu(id, v, &env, &mut token)?;
        }
        self.bind_navigation_events(id, v, env, &mut token)?;
        self.bind_internal_messages(id, v, &mut token)?;
        self.bind_audio(id, v)?;
        self.bind_favicon(id, v)?;
        self.bind_shortcuts(id, v, &mut token)?;
        Ok(())
    }
    fn bind_navigation_events(
        &self,
        id: TabId,
        v: &View,
        env: ICoreWebView2Environment,
        token: &mut i64,
    ) -> windows::core::Result<()> {
        // SAFETY: The live view owns these registrations and COM writes to the supplied token.
        unsafe {
            let inbox = self.events.clone();
            let routes = v.filters.clone();
            let internal = v.internal_html.clone();
            let pending_internal_navigation = v.pending_internal_navigation.clone();
            let navigation = Rc::new(Cell::new(None));
            let started_navigation = navigation.clone();
            v.web.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |sender, args| {
                    let Some(args) = args else { return Ok(()) };
                    let is_internal = internal.get();
                    if is_internal
                        && !Self::guard_internal_navigation(&args, &pending_internal_navigation)?
                    {
                        return Ok(());
                    }
                    let mut navigation_id = 0;
                    args.NavigationId(&raw mut navigation_id)?;
                    if started_navigation.replace(Some(navigation_id)) != Some(navigation_id) {
                        inbox.borrow_mut().push(PageEvent::Loading(id));
                    }
                    if !is_internal
                        && let Some(web) = sender.filter(|_| routes.borrow().has_policy())
                    {
                        let mut uri = PWSTR::null();
                        args.Uri(&raw mut uri)?;
                        routes
                            .borrow_mut()
                            .navigation(&web, &env, &take_pwstr(uri))?;
                    }
                    Ok(())
                })),
                token,
            )?;
            let inbox = self.events.clone();
            let routes = v.filters.clone();
            let internal = v.internal_html.clone();
            if let Ok(web2) = v.web.cast::<ICoreWebView2_2>() {
                let dom_inbox = inbox.clone();
                let _ = web2.add_DOMContentLoaded(
                    &DOMContentLoadedEventHandler::create(Box::new(move |sender, _| {
                        if !internal.get()
                            && let Some(web) = sender
                        {
                            routes.borrow().apply_domain_cosmetic(&web);
                        }
                        dom_inbox.borrow_mut().push(PageEvent::History(id));
                        Ok(())
                    })),
                    token,
                );
            }
            let routes = v.filters.clone();
            let internal = v.internal_html.clone();
            v.web.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut navigation_id = 0;
                    args.NavigationId(&raw mut navigation_id)?;
                    // A superseded navigation can complete after the replacement has started.
                    if navigation.get() != Some(navigation_id) {
                        return Ok(());
                    }
                    navigation.set(None);
                    let mut ok = BOOL::default();
                    args.IsSuccess(&raw mut ok)?;
                    if ok.as_bool()
                        && !internal.get()
                        && let Some(web) = sender
                    {
                        routes.borrow().apply_domain_cosmetic(&web);
                    }
                    inbox
                        .borrow_mut()
                        .push(PageEvent::Finished(id, ok.as_bool()));
                    Ok(())
                })),
                token,
            )?;
        }
        Ok(())
    }
    fn guard_internal_navigation(
        args: &ICoreWebView2NavigationStartingEventArgs,
        pending: &Cell<bool>,
    ) -> windows::core::Result<bool> {
        let mut uri = PWSTR::null();
        // SAFETY: The callback owns args and the out pointer is valid for this call.
        unsafe { args.Uri(&raw mut uri) }?;
        let uri = take_pwstr(uri);
        // NavigateToString starts with a data URI even though script sees about:blank.
        let app_load = pending.replace(false);
        let allowed = uri == "about:blank" || (app_load && uri.starts_with("data:text/html"));
        if !allowed {
            unsafe { args.SetCancel(true) }?;
        }
        Ok(allowed)
    }
    fn bind_context_menu(
        &self,
        id: TabId,
        v: &View,
        env: &ICoreWebView2Environment,
        token: &mut i64,
    ) -> windows::core::Result<()> {
        let Ok(web11) = v.web.cast::<ICoreWebView2_11>() else {
            return Ok(());
        };
        let Ok(env9) = env.cast::<ICoreWebView2Environment9>() else {
            return Ok(());
        };
        let inbox = self.events.clone();
        let internal = v.internal_html.clone();
        unsafe {
            web11.add_ContextMenuRequested(
                &ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
                    if internal.get() {
                        return Ok(());
                    }
                    let Some(args) = args else {
                        return Ok(());
                    };
                    let target = args.ContextMenuTarget()?;
                    let items = args.MenuItems()?;
                    if let Some(source_uri) = Self::context_menu_image_url(&target)? {
                        let tab_inbox = inbox.clone();
                        let tab_uri = source_uri.clone();
                        let open_tab = Self::context_menu_command(
                            &env9,
                            "Open image in another tab",
                            move || {
                                tab_inbox.borrow_mut().push(PageEvent::OpenUrlInNewTab {
                                    tab: id,
                                    url: tab_uri.clone(),
                                });
                            },
                        )?;
                        let window_inbox = inbox.clone();
                        let open_window = Self::context_menu_command(
                            &env9,
                            "Open image in another window",
                            move || {
                                window_inbox
                                    .borrow_mut()
                                    .push(PageEvent::OpenImageInNewWindow {
                                        tab: id,
                                        url: source_uri.clone(),
                                    });
                            },
                        )?;
                        items.InsertValueAtIndex(0, &open_tab)?;
                        items.InsertValueAtIndex(1, &open_window)?;
                    }
                    let mut has_link = BOOL::default();
                    target.HasLinkUri(&raw mut has_link)?;
                    if !has_link.as_bool() {
                        return Ok(());
                    }
                    let mut raw_uri = PWSTR::null();
                    target.LinkUri(&raw mut raw_uri)?;
                    let link_uri = take_pwstr(raw_uri);
                    if !is_navigable_http_url(&link_uri) {
                        return Ok(());
                    }
                    let mut count = 0_u32;
                    items.Count(&raw mut count)?;
                    let mut insert_at = None;
                    for index in 0..count {
                        let Ok(item) = items.GetValueAtIndex(index) else {
                            continue;
                        };
                        let mut raw_name = PWSTR::null();
                        if item.Name(&raw mut raw_name).is_ok()
                            && take_pwstr(raw_name) == "openLinkInNewWindow"
                        {
                            let mut raw_label = PWSTR::null();
                            let existing_label = if item.Label(&raw mut raw_label).is_ok() {
                                take_pwstr(raw_label)
                            } else {
                                String::new()
                            };
                            insert_at = Some((index, existing_label));
                            break;
                        }
                    }
                    let Some((insert_index, existing_label)) = insert_at else {
                        return Ok(());
                    };
                    let label = open_link_in_new_tab_label(&existing_label);
                    let click_inbox = inbox.clone();
                    let menu_item = Self::context_menu_command(&env9, label, move || {
                        click_inbox.borrow_mut().push(PageEvent::OpenUrlInNewTab {
                            tab: id,
                            url: link_uri.clone(),
                        });
                    })?;
                    items.InsertValueAtIndex(insert_index, &menu_item)?;
                    Ok(())
                })),
                token,
            )
        }
    }
    fn context_menu_image_url(
        target: &ICoreWebView2ContextMenuTarget,
    ) -> windows::core::Result<Option<String>> {
        // SAFETY: The target is used on its owning STA and each out pointer is writable.
        unsafe {
            let mut kind = COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND::default();
            target.Kind(&raw mut kind)?;
            if kind != COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_IMAGE {
                return Ok(None);
            }
            let mut has_source = BOOL::default();
            target.HasSourceUri(&raw mut has_source)?;
            if !has_source.as_bool() {
                return Ok(None);
            }
            let mut raw_uri = PWSTR::null();
            target.SourceUri(&raw mut raw_uri)?;
            let uri = take_pwstr(raw_uri);
            if is_navigable_http_url(&uri) {
                return Ok(Some(uri));
            }
            if !is_file_url(&uri) {
                return Ok(None);
            }
            // A web page must not turn an image reference into a local file navigation.
            let mut raw_frame_uri = PWSTR::null();
            target.FrameUri(&raw mut raw_frame_uri)?;
            Ok(is_file_url(&take_pwstr(raw_frame_uri)).then_some(uri))
        }
    }
    fn context_menu_command(
        env: &ICoreWebView2Environment9,
        label: &str,
        on_selected: impl Fn() + 'static,
    ) -> windows::core::Result<ICoreWebView2ContextMenuItem> {
        // SAFETY: The environment is used on its owning STA and the token is writable.
        unsafe {
            let item = env.CreateContextMenuItem(
                &HSTRING::from(label),
                None::<&IStream>,
                COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
            )?;
            let mut token = 0;
            item.add_CustomItemSelected(
                &CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
                    on_selected();
                    Ok(())
                })),
                &raw mut token,
            )?;
            Ok(item)
        }
    }
    fn bind_document_events(
        &self,
        id: TabId,
        v: &View,
        token: &mut i64,
    ) -> windows::core::Result<()> {
        unsafe {
            let inbox = self.events.clone();
            let internal = v.internal_html.clone();
            let routes = v.filters.clone();
            v.web.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |sender, _| {
                    let mut value = PWSTR::null();
                    if let Some(web) = sender {
                        web.Source(&raw mut value)?;
                    }
                    let uri = take_pwstr(value);
                    if internal.get() && uri == "about:blank" {
                        return Ok(());
                    }
                    if !internal.get() {
                        routes.borrow().update_source(&uri);
                    }
                    inbox.borrow_mut().push(PageEvent::Source(id, uri));
                    Ok(())
                })),
                token,
            )?;
            let inbox = self.events.clone();
            let internal = v.internal_html.clone();
            v.web.add_DocumentTitleChanged(
                &DocumentTitleChangedEventHandler::create(Box::new(move |sender, _| {
                    if internal.get() {
                        return Ok(());
                    }
                    let event = {
                        let mut value = PWSTR::null();
                        if let Some(web) = sender {
                            web.DocumentTitle(&raw mut value)?;
                        }
                        PageEvent::Title(id, take_pwstr(value))
                    };
                    inbox.borrow_mut().push(event);
                    Ok(())
                })),
                token,
            )?;
            let inbox = self.events.clone();
            v.web.add_HistoryChanged(
                &HistoryChangedEventHandler::create(Box::new(move |_, _| {
                    let event = PageEvent::History(id);
                    inbox.borrow_mut().push(event);
                    Ok(())
                })),
                token,
            )?;
            let inbox = self.events.clone();
            v.web.add_ContainsFullScreenElementChanged(
                &ContainsFullScreenElementChangedEventHandler::create(Box::new(
                    move |sender, _| {
                        let mut fullscreen = BOOL::default();
                        if let Some(web) = sender {
                            web.ContainsFullScreenElement(&raw mut fullscreen)?;
                        }
                        inbox
                            .borrow_mut()
                            .push(PageEvent::Fullscreen(id, fullscreen.as_bool()));
                        Ok(())
                    },
                )),
                token,
            )?;
        }
        Ok(())
    }
    fn handle_swipe_message(
        id: TabId,
        msg: crate::swipe::SwipeMessage,
        sender: Option<ICoreWebView2>,
        inbox: &RefCell<Vec<PageEvent>>,
        swipe_enter: &Cell<Option<bool>>,
    ) {
        match msg {
            crate::swipe::SwipeMessage::Ready => {
                if let Some(web) = sender {
                    let (mut back, mut forward) = (BOOL::default(), BOOL::default());
                    unsafe {
                        let _ = web.CanGoBack(&raw mut back);
                        let _ = web.CanGoForward(&raw mut forward);
                        let json = crate::swipe::serialize_swipe_state_json(
                            back.as_bool(),
                            forward.as_bool(),
                        );
                        let _ = web.PostWebMessageAsJson(&HSTRING::from(json));
                        if let Some(dir_forward) = swipe_enter.take() {
                            let enter_json = crate::swipe::serialize_swipe_enter_json(dir_forward);
                            let _ = web.PostWebMessageAsJson(&HSTRING::from(enter_json));
                        }
                    }
                }
            }
            crate::swipe::SwipeMessage::Navigate { forward } => {
                inbox
                    .borrow_mut()
                    .push(PageEvent::SwipeNavigate { tab: id, forward });
            }
        }
    }
    fn bind_internal_messages(
        &self,
        id: TabId,
        v: &View,
        token: &mut i64,
    ) -> windows::core::Result<()> {
        let inbox = self.events.clone();
        let internal = v.internal_html.clone();
        let routes = v.filters.clone();
        let swipe_enter = v.pending_swipe_entrance.clone();
        unsafe {
            v.web.add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |sender, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    let mut source_raw = PWSTR::null();
                    if args.Source(&raw mut source_raw).is_err() {
                        return Ok(());
                    }
                    let source = take_pwstr(source_raw);
                    let mut raw_json = PWSTR::null();
                    if args.WebMessageAsJson(&raw mut raw_json).is_err() {
                        return Ok(());
                    }
                    let payload = take_pwstr(raw_json);
                    if payload == "\"petal-media-active\"" {
                        return Ok(());
                    }
                    let trusted_swipe_source = if internal.get() {
                        source == "about:blank"
                    } else {
                        let lower = source.to_ascii_lowercase();
                        lower.starts_with("http://") || lower.starts_with("https://")
                    };
                    if trusted_swipe_source
                        && let Some(msg) = crate::swipe::parse_swipe_message(&payload)
                    {
                        Self::handle_swipe_message(id, msg, sender, &inbox, &swipe_enter);
                        return Ok(());
                    }
                    if internal.get() {
                        if source == "about:blank" {
                            inbox.borrow_mut().push(PageEvent::WebMessage(id, payload));
                        }
                        return Ok(());
                    }
                    let lower = source.to_ascii_lowercase();
                    if !lower.starts_with("http://") && !lower.starts_with("https://") {
                        return Ok(());
                    }
                    if let Some(query) = crate::filter::parse_cosmetic_message(&payload) {
                        if let Some(web) = sender {
                            routes
                                .borrow()
                                .reply_generic_cosmetic(&web, &source, &query);
                        }
                        return Ok(());
                    }
                    if let Some(msg) = crate::autofill::parse_autofill_message(&payload) {
                        let event = match msg {
                            crate::autofill::AutofillMessage::Query => PageEvent::CredentialQuery {
                                tab: id,
                                origin_url: source,
                            },
                            crate::autofill::AutofillMessage::FillRequest { credential_id } => {
                                PageEvent::CredentialFillRequest {
                                    tab: id,
                                    origin_url: source,
                                    credential_id,
                                }
                            }
                            crate::autofill::AutofillMessage::Submit { username, password } => {
                                PageEvent::CredentialSubmitted {
                                    tab: id,
                                    origin_url: source,
                                    username,
                                    password,
                                }
                            }
                        };
                        inbox.borrow_mut().push(event);
                    }
                    Ok(())
                })),
                token,
            )
        }
    }
    fn bind_audio(&self, id: TabId, v: &View) -> windows::core::Result<()> {
        let Ok(audio) = v.web.cast::<ICoreWebView2_8>() else {
            return Ok(());
        };
        let mut token = 0;
        unsafe {
            let inbox = self.events.clone();
            audio.add_IsDocumentPlayingAudioChanged(
                &IsDocumentPlayingAudioChangedEventHandler::create(Box::new(move |sender, _| {
                    let mut playing = BOOL::default();
                    if let Some(web) = sender {
                        web.cast::<ICoreWebView2_8>()?
                            .IsDocumentPlayingAudio(&raw mut playing)?;
                    }
                    inbox
                        .borrow_mut()
                        .push(PageEvent::AudioPlaying(id, playing.as_bool()));
                    Ok(())
                })),
                &raw mut token,
            )?;
            let inbox = self.events.clone();
            audio.add_IsMutedChanged(
                &IsMutedChangedEventHandler::create(Box::new(move |sender, _| {
                    let mut muted = BOOL::default();
                    if let Some(web) = sender {
                        web.cast::<ICoreWebView2_8>()?.IsMuted(&raw mut muted)?;
                    }
                    inbox
                        .borrow_mut()
                        .push(PageEvent::AudioMuted(id, muted.as_bool()));
                    Ok(())
                })),
                &raw mut token,
            )?;
        }
        Ok(())
    }
    fn bind_favicon(&self, id: TabId, v: &View) -> windows::core::Result<()> {
        let mut token = 0;
        unsafe {
            let inbox = self.events.clone();
            if let Ok(ext) = v.web.cast::<ICoreWebView2_15>() {
                let generation = Rc::new(Cell::new(0_u64));
                ext.add_FaviconChanged(
                    &FaviconChangedEventHandler::create(Box::new(move |sender, _| {
                        let sequence = generation.get().wrapping_add(1);
                        generation.set(sequence);
                        let inbox = inbox.clone();
                        let current = generation.clone();
                        if let Some(web) = sender {
                            let mut source = PWSTR::null();
                            web.Source(&raw mut source)?;
                            let source = take_pwstr(source);
                            web.cast::<ICoreWebView2_15>()?.GetFavicon(
                                COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG,
                                &GetFaviconCompletedHandler::create(Box::new(
                                    move |status, stream| {
                                        if current.get() == sequence {
                                            let pixels = stream
                                                .filter(|_| status.is_ok())
                                                .and_then(|s| decode_icon(&s).ok());
                                            inbox.borrow_mut().push(PageEvent::Favicon(
                                                id,
                                                source.clone(),
                                                pixels,
                                            ));
                                        }
                                        Ok(())
                                    },
                                )),
                            )?;
                        }
                        Ok(())
                    })),
                    &raw mut token,
                )?;
            }
        }
        Ok(())
    }
    fn bind_shortcuts(&self, id: TabId, v: &View, token: &mut i64) -> windows::core::Result<()> {
        unsafe {
            let tab_hosts = self.tab_hosts.clone();
            let host_shortcuts = self.host_shortcuts.clone();
            let default_hwnd = self.hwnd;
            let shortcut = self.shortcut.clone();
            v.controller.add_AcceleratorKeyPressed(
                &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                        let mut key = 0;
                        args.KeyEventKind(&raw mut kind)?;
                        args.VirtualKey(&raw mut key)?;
                        let host = tab_hosts
                            .borrow()
                            .get(&id)
                            .copied()
                            .unwrap_or(default_hwnd)
                            .0 as isize;
                        let handler = host_shortcuts
                            .borrow()
                            .get(&host)
                            .cloned()
                            .unwrap_or_else(|| shortcut.clone());
                        if matches!(
                            kind,
                            COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                                | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                        ) && u16::try_from(key).is_ok_and(|key| handler(key))
                        {
                            args.SetHandled(true)?;
                        }
                    }
                    Ok(())
                })),
                token,
            )?;
        }
        Ok(())
    }
    fn size_view(&self, id: TabId, v: &View) -> Result<()> {
        let mut bounds = RECT::default();
        let host_hwnd = self.host_hwnd(id);
        unsafe {
            GetClientRect(host_hwnd, &raw mut bounds).and_then(|()| v.controller.SetBounds(bounds))
        }
        .map_err(error)
    }
    /// Updates controller bounds after the child window has been laid out.
    pub fn resize(&self) -> Result<()> {
        for (&id, tab) in &self.tabs {
            if let Some(view) = tab.view.as_ref() {
                self.size_view(id, view)?;
            }
        }
        Ok(())
    }
    /// Updates controller bounds for tabs hosted inside a specific child HWND.
    pub fn resize_host(&self, hwnd: isize) -> Result<()> {
        let target = HWND(hwnd as *mut _);
        for (&id, tab) in &self.tabs {
            if self.host_hwnd(id) == target
                && let Some(view) = tab.view.as_ref()
            {
                self.size_view(id, view)?;
            }
        }
        Ok(())
    }
    /// Drains queued notifications and commits URL/history state before notifying consumers.
    pub fn drain_events(&mut self) -> Vec<PageEvent> {
        let mut events = std::mem::take(&mut *self.events.borrow_mut());
        events.retain(|event| {
            let id = match event {
                PageEvent::Source(id, _)
                | PageEvent::Favicon(id, _, _)
                | PageEvent::Title(id, _)
                | PageEvent::Loading(id)
                | PageEvent::History(id)
                | PageEvent::Finished(id, _)
                | PageEvent::Fullscreen(id, _)
                | PageEvent::AudioPlaying(id, _)
                | PageEvent::AudioMuted(id, _)
                | PageEvent::WebMessage(id, _)
                | PageEvent::CredentialQuery { tab: id, .. }
                | PageEvent::CredentialFillRequest { tab: id, .. }
                | PageEvent::CredentialSubmitted { tab: id, .. }
                | PageEvent::SwipeNavigate { tab: id, .. }
                | PageEvent::OpenUrlInNewTab { tab: id, .. }
                | PageEvent::OpenPopup { tab: id, .. }
                | PageEvent::ClosePopup { tab: id, .. }
                | PageEvent::OpenImageInNewWindow { tab: id, .. } => id,
                PageEvent::Download(_) => return true,
            };
            self.tabs.get(id).is_some_and(|tab| tab.view.is_some())
        });
        for event in &events {
            match event {
                PageEvent::Source(id, url) => {
                    if let Some(t) = self.tabs.get_mut(id) {
                        t.state.target = NavigationTarget::Url(url.clone());
                        if let Some(cb) = self.callback.as_mut() {
                            cb(EngineEvent::NavigationCommitted {
                                tab: *id,
                                target: t.state.target.clone(),
                            });
                        }
                    }
                }
                PageEvent::History(id) => {
                    if let Some(t) = self.tabs.get_mut(id) {
                        let Some(v) = &t.view else { continue };
                        let (mut back, mut forward) = (BOOL::default(), BOOL::default());
                        unsafe {
                            let _ = v.web.CanGoBack(&raw mut back);
                            let _ = v.web.CanGoForward(&raw mut forward);
                        }
                        t.state.can_go_back = back.as_bool();
                        t.state.can_go_forward = forward.as_bool();
                        let json = crate::swipe::serialize_swipe_state_json(
                            t.state.can_go_back,
                            t.state.can_go_forward,
                        );
                        let _ = unsafe { v.web.PostWebMessageAsJson(&HSTRING::from(json)) };
                    }
                }
                PageEvent::Finished(id, true) => {
                    if let Some(v) = self.tabs.get(id).and_then(|t| t.view.as_ref())
                        && let Some(dir_forward) = v.pending_swipe_entrance.take()
                    {
                        let enter_json = crate::swipe::serialize_swipe_enter_json(dir_forward);
                        let _ = unsafe { v.web.PostWebMessageAsJson(&HSTRING::from(enter_json)) };
                    }
                }
                PageEvent::Fullscreen(id, fullscreen) => {
                    if let Some(cb) = self.callback.as_mut() {
                        cb(EngineEvent::FullscreenChanged {
                            tab: *id,
                            fullscreen: *fullscreen,
                        });
                    }
                }
                PageEvent::AudioPlaying(id, playing) => {
                    if let Some(t) = self.tabs.get_mut(id) {
                        t.audio_playing = *playing;
                    }
                }
                PageEvent::AudioMuted(id, muted) => {
                    if let Some(t) = self.tabs.get_mut(id) {
                        t.state.audio_muted = *muted;
                    }
                }
                _ => {}
            }
        }
        events
    }
    fn tab(&self, id: TabId) -> Result<&Tab> {
        self.tabs.get(&id).ok_or(EngineError::TabNotFound(id))
    }
    fn view(&self, id: TabId) -> Result<&View> {
        self.tab(id)?
            .view
            .as_ref()
            .ok_or_else(|| error("This command requires a web page"))
    }
    /// Last scroll position sampled as a normal tab left the foreground.
    pub fn scroll_offset(&self, id: TabId) -> Result<u32> {
        Ok(self.view(id)?.scroll.get())
    }
    /// Restore an offset after a recreated view completes navigation.
    pub fn restore_scroll(&self, id: TabId, y: u32) -> Result<()> {
        unsafe {
            self.view(id)?.web.ExecuteScript(
                &HSTRING::from(format!("window.scrollTo(0,{y})")),
                &webview2_com::ExecuteScriptCompletedHandler::create(Box::new(|s, _| s)),
            )
        }
        .map_err(error)
    }
    /// Loads a trusted offline HTML document into `id` for an internal Petal surface.
    pub fn load_internal_html(&mut self, id: TabId, html: &str) -> Result<()> {
        let private = self.tab(id)?.state.profile == ProfileMode::Incognito;
        if self.tab(id)?.view.is_none() {
            let v = self.create_view(id, private)?;
            self.tabs
                .get_mut(&id)
                .ok_or(EngineError::TabNotFound(id))?
                .view = Some(v);
        }
        let view = self.view(id)?;
        view.internal_html.set(true);
        view.pending_internal_navigation.set(true);
        if let Err(err) = unsafe { view.web.NavigateToString(&HSTRING::from(html)) } {
            view.pending_internal_navigation.set(false);
            view.internal_html.set(false);
            return Err(error(err));
        }
        self.size_view(id, view)?;
        Ok(())
    }
    /// Posts a JSON state payload to an internal Petal HTML document hosted in `id`.
    pub fn post_web_message_json(&self, id: TabId, json: &str) -> Result<()> {
        let view = self.view(id)?;
        if !view.internal_html.get() {
            return Err(error(
                "Refusing to post internal message to non-internal tab",
            ));
        }
        unsafe { view.web.PostWebMessageAsJson(&HSTRING::from(json)) }.map_err(error)
    }
    /// Posts an autofill JSON payload to an external `http:`/`https:` page hosted in `id`.
    pub fn post_autofill_message(
        &self,
        id: TabId,
        expected_origin_url: &str,
        json: &str,
    ) -> Result<()> {
        let tab = self.tab(id)?;
        let view = tab
            .view
            .as_ref()
            .ok_or_else(|| error("This command requires a web page"))?;
        if view.internal_html.get() {
            return Err(error(
                "Refusing to post autofill message to internal HTML tab",
            ));
        }
        let expected_host = extract_host_from_url(expected_origin_url);
        let matches_current_host = match &tab.state.target {
            NavigationTarget::Url(url) => {
                !expected_host.is_empty() && extract_host_from_url(url) == expected_host
            }
            _ => false,
        };
        if !matches_current_host {
            return Err(error("Autofill target host no longer matches active page"));
        }
        unsafe { view.web.PostWebMessageAsJson(&HSTRING::from(json)) }.map_err(error)
    }
    /// Returns `true` when `id` currently hosts an internal Petal HTML document.
    pub fn is_internal_html_loaded(&self, id: TabId) -> bool {
        self.tabs
            .get(&id)
            .and_then(|t| t.view.as_ref())
            .is_some_and(|v| v.internal_html.get())
    }
    /// Sets the default resource filtering policy inherited automatically by every tab created
    /// in this adapter (before its initial navigation begins).
    pub fn set_default_resource_policy(
        &mut self,
        policy: Option<Rc<dyn ResourcePolicy>>,
    ) -> Result<()> {
        self.default_policy = policy;
        let ids: Vec<TabId> = self.tabs.keys().copied().collect();
        for id in ids {
            let next = self.default_policy.clone();
            self.set_resource_policy(id, next)?;
        }
        Ok(())
    }
    /// Update the resource filter for one tab. Disabled tabs leave resource requests unfiltered.
    pub fn set_resource_policy(
        &mut self,
        id: TabId,
        policy: Option<Rc<dyn ResourcePolicy>>,
    ) -> Result<()> {
        let tab = self.tabs.get_mut(&id).ok_or(EngineError::TabNotFound(id))?;
        if let Some(v) = &tab.view {
            let env = self.environments[usize::from(tab.state.profile == ProfileMode::Incognito)]
                .as_ref()
                .ok_or_else(|| error("Missing profile environment"))?;
            let current_url = match &tab.state.target {
                NavigationTarget::Url(url) => url.as_str(),
                _ => "",
            };
            v.filters
                .borrow_mut()
                .set(policy.clone(), &v.web, env, current_url)
                .map_err(error)?;
            Filters::configure_redirects(&v.filters, &v.web).map_err(error)?;
            if !current_url.is_empty() && !v.internal_html.get() {
                v.filters.borrow().apply_domain_cosmetic(&v.web);
            }
        }
        tab.policy = policy;
        Ok(())
    }
    /// Reports current controller activity before automatic suspension or discard.
    pub fn reclaim_protected(&self, id: TabId) -> bool {
        self.view(id).map_or(true, |v| v.activity.protected(&v.web))
    }
    /// Sends only changed memory targets to the runtime.
    pub fn memory_target(&self, id: TabId, low: bool) -> Result<()> {
        if let Some(v) = self.tab(id)?.view.as_ref().filter(|v| v.low.get() != low) {
            memory::target(&v.web, low).map_err(error)?;
            v.low.set(low);
        }
        Ok(())
    }
    /// Marks the active view on `id` to play an incoming swipe arrival animation on navigation.
    pub fn mark_swipe_entrance(&self, id: TabId, forward: bool) {
        if let Ok(v) = self.view(id) {
            v.pending_swipe_entrance.set(Some(forward));
        }
    }
    /// Clears any pending incoming swipe arrival animation on `id`.
    pub fn clear_swipe_entrance(&self, id: TabId) {
        if let Ok(v) = self.view(id) {
            v.pending_swipe_entrance.set(None);
        }
    }
    /// Cancels the active navigation.
    pub fn stop(&self, id: TabId) -> Result<()> {
        unsafe { self.view(id)?.web.Stop() }.map_err(error)
    }
    /// Exits HTML5 DOM full-screen mode on a live web view, if active.
    pub fn exit_fullscreen(&self, id: TabId) -> Result<()> {
        let Some(view) = &self.tab(id)?.view else {
            return Ok(());
        };
        let mut fs = BOOL::default();
        unsafe { view.web.ContainsFullScreenElement(&raw mut fs) }.map_err(error)?;
        if !fs.as_bool() {
            return Ok(());
        }
        unsafe {
            view.web.ExecuteScript(
                w!("if (document.fullscreenElement) { document.exitFullscreen(); }"),
                &webview2_com::ExecuteScriptCompletedHandler::create(Box::new(|s, _| s)),
            )
        }
        .map_err(error)
    }
}
impl WebView2EngineAdapter {
    fn create_tab_with_host(&mut self, host: HWND, r: CreateTabRequest) -> Result<TabId> {
        if self.stopped {
            return Err(EngineError::EngineShutDown);
        }
        let id = TabId::new(self.next);
        self.next += 1;
        let state = TabSnapshot {
            id,
            profile: r.profile,
            target: NavigationTarget::NativeHome,
            lifecycle: TabLifecycleState::Active,
            pinned: r.pinned,
            audio_muted: false,
            zoom_factor: 1.0,
            devtools_open: false,
            renderer_pid: None,
            can_go_back: false,
            can_go_forward: false,
            simulated_uss_bytes: 0,
            simulated_pss_bytes: 0,
        };
        let default_policy = self.default_policy.clone();
        self.tab_hosts.borrow_mut().insert(id, host);
        self.tabs.insert(
            id,
            Tab {
                state,
                audio_playing: false,
                view: None,
                policy: default_policy,
            },
        );
        if let Err(e) = self.navigate(id, r.initial_target) {
            self.tabs.remove(&id);
            self.tab_hosts.borrow_mut().remove(&id);
            return Err(e);
        }
        if let Some(cb) = &mut self.callback {
            cb(EngineEvent::TabCreated {
                tab: id,
                profile: r.profile,
            });
        }
        Ok(id)
    }
}
impl EngineAdapter for WebView2EngineAdapter {
    fn create_tab(&mut self, r: CreateTabRequest) -> Result<TabId> {
        self.create_tab_with_host(self.hwnd, r)
    }
    fn destroy_tab(&mut self, id: TabId) -> Result<()> {
        let removed = self.tabs.remove(&id).ok_or(EngineError::TabNotFound(id))?;
        self.tab_hosts.borrow_mut().remove(&id);
        let private = removed.state.profile == ProfileMode::Incognito;
        drop(removed);
        if private
            && !self
                .tabs
                .values()
                .any(|t| t.state.profile == ProfileMode::Incognito)
        {
            if let Some(env) = &self.environments[1] {
                self.processes.observe(env);
            }
            self.environments[1] = None;
            self.pending_environments[1] = None;
        }
        if let Some(cb) = &mut self.callback {
            cb(EngineEvent::TabDestroyed { tab: id });
        }
        Ok(())
    }
    fn navigate(&mut self, id: TabId, target: NavigationTarget) -> Result<()> {
        let t = self.tab(id)?;
        if let NavigationTarget::Url(url) = &target {
            if url != "about:blank"
                && !url.split_once("://").is_some_and(|(scheme, _)| {
                    ["https", "http", "file"]
                        .iter()
                        .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
                })
            {
                return Err(EngineError::InvalidTarget(url.clone()));
            }
            if let Some(policy) = &t.policy {
                policy.prepare();
            }
            let private = t.state.profile == ProfileMode::Incognito;
            if t.view.is_none() {
                let v = self.create_view(id, private)?;
                self.tabs
                    .get_mut(&id)
                    .ok_or(EngineError::TabNotFound(id))?
                    .view = Some(v);
            }
            let view = self.view(id)?;
            view.internal_html.set(false);
            view.pending_internal_navigation.set(false);
            unsafe { view.web.Navigate(&HSTRING::from(url)) }.map_err(error)?;
        } else {
            let tab = self.tabs.get_mut(&id).ok_or(EngineError::TabNotFound(id))?;
            tab.view = None;
            tab.audio_playing = false;
        }
        self.tabs
            .get_mut(&id)
            .ok_or(EngineError::TabNotFound(id))?
            .state
            .target = target;
        Ok(())
    }
    fn go_back(&mut self, id: TabId) -> Result<bool> {
        let Some(view) = &self.tab(id)?.view else {
            return Ok(false);
        };
        let mut ok = BOOL::default();
        unsafe {
            view.web.CanGoBack(&raw mut ok).map_err(error)?;
            if ok.as_bool() {
                view.web.GoBack().map_err(error)?;
            }
        }
        Ok(ok.as_bool())
    }
    fn go_forward(&mut self, id: TabId) -> Result<bool> {
        let Some(view) = &self.tab(id)?.view else {
            return Ok(false);
        };
        let mut ok = BOOL::default();
        unsafe {
            view.web.CanGoForward(&raw mut ok).map_err(error)?;
            if ok.as_bool() {
                view.web.GoForward().map_err(error)?;
            }
        }
        Ok(ok.as_bool())
    }
    fn serialize_history(&self, _: TabId) -> Result<SerializedHistory> {
        Err(error("WebView2 history export is unavailable"))
    }
    fn restore_history(&mut self, _: TabId, _: SerializedHistory) -> Result<()> {
        Err(error("WebView2 history import is unavailable"))
    }
    fn set_lifecycle_state(&mut self, id: TabId, state: TabLifecycleState) -> Result<()> {
        let previous = self.tab(id)?.state.lifecycle;
        if previous == state {
            return Ok(());
        }
        if matches!(
            state,
            TabLifecycleState::Frozen | TabLifecycleState::Discarded
        ) && self.reclaim_protected(id)
        {
            return Ok(());
        }
        if state == TabLifecycleState::Active && previous == TabLifecycleState::Discarded {
            let saved = self.tab(id)?.state.clone();
            self.navigate(id, saved.target)?;
            if saved.audio_muted {
                self.set_audio_muted(id, true)?;
            }
            if (saved.zoom_factor - 1.0).abs() > f64::EPSILON {
                self.set_zoom_level(id, saved.zoom_factor)?;
            }
        }
        let tab = self.tabs.get_mut(&id).ok_or(EngineError::TabNotFound(id))?;
        if let Some(v) = &tab.view {
            match state {
                TabLifecycleState::Active => {
                    memory::resume(&v.web).map_err(error)?;
                    memory::target(&v.web, false).map_err(error)?;
                    v.low.set(false);
                    unsafe { v.controller.SetIsVisible(true) }.map_err(error)?;
                }
                TabLifecycleState::BackgroundThrottled => unsafe {
                    if tab.state.profile == ProfileMode::Normal {
                        let pos = v.scroll.clone();
                        v.web
                            .ExecuteScript(
                                w!("Math.max(0, Math.round(window.scrollY))"),
                                &webview2_com::ExecuteScriptCompletedHandler::create(Box::new(
                                    move |status, value| {
                                        if status.is_ok() {
                                            pos.set(value.parse().unwrap_or_default());
                                        }
                                        Ok(())
                                    },
                                )),
                            )
                            .map_err(error)?;
                    }
                    v.controller.SetIsVisible(false).map_err(error)?;
                },
                TabLifecycleState::Frozen => {
                    if !memory::suspend(&v.web) {
                        return Ok(());
                    }
                    // Completion pumps messages. Media or downloads may have started meanwhile.
                    if v.activity.protected(&v.web) {
                        memory::resume(&v.web).map_err(error)?;
                        return Ok(());
                    }
                }
                TabLifecycleState::Discarded => {
                    tab.view = None;
                    tab.audio_playing = false;
                }
            }
        }
        tab.state.lifecycle = state;
        Ok(())
    }
    fn reload(&mut self, id: TabId, mode: ReloadMode) -> Result<()> {
        let web = &self.view(id)?.web;
        unsafe {
            match mode {
                ReloadMode::Normal => web.Reload(),
                ReloadMode::BypassingCache => web.CallDevToolsProtocolMethod(
                    w!("Page.reload"),
                    w!("{\"ignoreCache\":true}"),
                    &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|status, _| {
                        status
                    })),
                ),
                ReloadMode::CleanProcess => return Err(error("Renderer recycling is unavailable")),
            }
        }
        .map_err(error)
    }
    fn set_audio_muted(&mut self, id: TabId, muted: bool) -> Result<()> {
        unsafe {
            self.view(id)?
                .web
                .cast::<ICoreWebView2_8>()
                .map_err(error)?
                .SetIsMuted(muted)
        }
        .map_err(error)?;
        self.tabs
            .get_mut(&id)
            .ok_or(EngineError::TabNotFound(id))?
            .state
            .audio_muted = muted;
        Ok(())
    }
    fn is_audio_muted(&self, id: TabId) -> Result<bool> {
        Ok(self.tab(id)?.state.audio_muted)
    }
    fn set_zoom_level(&mut self, id: TabId, zoom: f64) -> Result<()> {
        if self.tab(id)?.state.target.is_native_surface() {
            return Ok(());
        }
        let zoom = zoom.clamp(MIN_ZOOM_FACTOR, MAX_ZOOM_FACTOR);
        unsafe { self.view(id)?.controller.SetZoomFactor(zoom) }.map_err(error)?;
        self.tabs
            .get_mut(&id)
            .ok_or(EngineError::TabNotFound(id))?
            .state
            .zoom_factor = zoom;
        Ok(())
    }
    fn zoom_level(&self, id: TabId) -> Result<f64> {
        Ok(self.tab(id)?.state.zoom_factor)
    }
    fn focus_web_content(&mut self, id: TabId, _: Option<bool>) -> Result<()> {
        unsafe {
            self.view(id)?
                .controller
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
        }
        .map_err(error)
    }
    fn toggle_devtools(&mut self, id: TabId) -> Result<bool> {
        unsafe { self.view(id)?.web.OpenDevToolsWindow() }.map_err(error)?;
        self.tabs
            .get_mut(&id)
            .ok_or(EngineError::TabNotFound(id))?
            .state
            .devtools_open = true;
        Ok(true)
    }
    fn find_in_page(
        &mut self,
        id: TabId,
        query: &str,
        opts: FindInPageOptions,
    ) -> Result<FindInPageResult> {
        let private = self.tab(id)?.state.profile == ProfileMode::Incognito;
        let env = self
            .environment(private)?
            .cast::<ICoreWebView2Environment15>()
            .map_err(error)?;
        unsafe {
            let find = self
                .view(id)?
                .web
                .cast::<ICoreWebView2_28>()
                .map_err(error)?
                .Find()
                .map_err(error)?;
            if opts.find_next {
                if opts.forward {
                    find.FindNext()
                } else {
                    find.FindPrevious()
                }
                .map_err(error)?;
            } else {
                let options = env.CreateFindOptions().map_err(error)?;
                options.SetSuppressDefaultFindDialog(false).map_err(error)?;
                options.SetFindTerm(&HSTRING::from(query)).map_err(error)?;
                options.SetIsCaseSensitive(opts.match_case).map_err(error)?;
                let (tx, rx) = mpsc::channel();
                find.Start(
                    &options,
                    &FindStartCompletedHandler::create(Box::new(move |status| {
                        let _ = tx.send(status);
                        Ok(())
                    })),
                )
                .map_err(error)?;
                wait_with_pump(rx).map_err(error)?.map_err(error)?;
            }
            let (mut count, mut index) = (0, -1);
            find.MatchCount(&raw mut count).map_err(error)?;
            find.ActiveMatchIndex(&raw mut index).map_err(error)?;
            Ok(FindInPageResult {
                total_matches: u32::try_from(count).unwrap_or_default(),
                active_match_ordinal: u32::try_from(index.saturating_add(1)).unwrap_or_default(),
            })
        }
    }
    fn stop_find_in_page(&mut self, id: TabId) -> Result<()> {
        unsafe {
            self.view(id)?
                .web
                .cast::<ICoreWebView2_28>()
                .map_err(error)?
                .Find()
                .and_then(|f| f.Stop())
        }
        .map_err(error)
    }
    fn print_to_pdf(&mut self, id: TabId, options: PrintToPdfOptions) -> Result<Vec<u8>> {
        let web = self.view(id)?.web.clone();
        let temp_path = std::env::temp_dir().join(format!(
            "petal-export-{}-{}.pdf",
            std::process::id(),
            id.as_u64()
        ));
        let _ = std::fs::remove_file(&temp_path);

        let done: Rc<Cell<Option<std::result::Result<bool, windows::core::Error>>>> =
            Rc::new(Cell::new(None));
        let done_cb = done.clone();
        unsafe {
            let web7 = web.cast::<ICoreWebView2_7>().map_err(error)?;
            let print_settings = self
                .environments
                .iter()
                .flatten()
                .find_map(|env| env.cast::<ICoreWebView2Environment6>().ok())
                .and_then(|env6| env6.CreatePrintSettings().ok());
            if let Some(ref settings) = print_settings {
                let _ = settings.SetShouldPrintBackgrounds(BOOL::from(options.print_backgrounds));
                let _ = settings.SetScaleFactor(options.scale);
            }
            let wide_path: Vec<u16> = temp_path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let handler = PrintToPdfCompletedHandler::create(Box::new(move |res, ok| {
                done_cb.set(Some(res.map(|()| ok)));
                Ok(())
            }));
            web7.PrintToPdf(
                PCWSTR(wide_path.as_ptr()),
                print_settings.as_ref(),
                &handler,
            )
            .map_err(error)?;
        }

        let deadline = Instant::now() + Duration::from_secs(30);
        while done.get().is_none() && Instant::now() < deadline {
            pump_ui_messages();
            std::thread::sleep(Duration::from_millis(10));
        }

        let bytes = match done.get() {
            Some(Ok(true)) => std::fs::read(&temp_path).map_err(error),
            Some(Ok(false)) => Err(error("WebView2 PrintToPdf reported failure")),
            Some(Err(err)) => Err(error(err)),
            None => Err(error("WebView2 PrintToPdf timed out")),
        };
        let _ = std::fs::remove_file(&temp_path);
        bytes
    }
    fn purge_memory(&mut self, _: MemoryPressureLevel) -> Result<MemoryPurgeReport> {
        Err(error("Memory purge unavailable"))
    }
    fn active_renderer_count(&self) -> u32 {
        u32::try_from(self.renderer_processes().len()).unwrap_or(u32::MAX)
    }
    fn renderer_processes(&self) -> Vec<RendererProcessInfo> {
        let mut result = Vec::new();
        for (i, env) in self.environments.iter().enumerate() {
            let Some(env) = env else { continue };
            unsafe {
                let Ok(list) = env
                    .cast::<ICoreWebView2Environment8>()
                    .and_then(|e| e.GetProcessInfos())
                else {
                    continue;
                };
                let mut count = 0;
                if list.Count(&raw mut count).is_err() {
                    continue;
                }
                for index in 0..count {
                    let Ok(info) = list.GetValueAtIndex(index) else {
                        continue;
                    };
                    let mut kind = COREWEBVIEW2_PROCESS_KIND::default();
                    let mut pid = 0;
                    if info.Kind(&raw mut kind).is_ok()
                        && kind == COREWEBVIEW2_PROCESS_KIND_RENDERER
                        && info.ProcessId(&raw mut pid).is_ok()
                    {
                        result.push(RendererProcessInfo {
                            pid: pid.unsigned_abs(),
                            profile: if i == 0 {
                                ProfileMode::Normal
                            } else {
                                ProfileMode::Incognito
                            },
                            attached_tabs: Vec::new(),
                            uss_bytes: 0,
                            pss_bytes: 0,
                        });
                    }
                }
            }
        }
        result
    }
    fn tab_snapshot(&self, id: TabId) -> Option<TabSnapshot> {
        self.tabs.get(&id).map(|t| t.state.clone())
    }
    fn terminate_extension_service_worker(&mut self, _: &str) -> Result<bool> {
        Ok(false)
    }
    fn set_event_callback(&mut self, callback: Option<EngineEventCallback>) {
        self.callback = callback;
    }
    fn shutdown(&mut self) -> Result<()> {
        let events = std::mem::take(&mut *self.events.borrow_mut());
        drop(events);
        for env in self.environments.iter().flatten() {
            self.processes.observe(env);
        }
        self.tabs.clear();
        self.downloads.borrow_mut().clear();
        self.environments = [None, None];
        self.pending_environments = [None, None];
        self.stopped = true;
        self.processes.finish()
    }

    fn control_download(&mut self, id: u64, control: DownloadControl) -> Result<()> {
        let op = self
            .downloads
            .borrow()
            .get(&id)
            .map(|(_, op)| op.clone())
            .ok_or_else(|| error("This download is no longer active"))?;
        // SAFETY: The operation belongs to this STA. The registry borrow is released before COM calls.
        unsafe {
            match control {
                DownloadControl::Pause => op.Pause(),
                DownloadControl::Resume => {
                    let mut can_resume = BOOL::default();
                    op.CanResume(&raw mut can_resume).map_err(error)?;
                    if !can_resume.as_bool() {
                        return Err(error("This download cannot be resumed"));
                    }
                    op.Resume()
                }
                DownloadControl::Cancel => op.Cancel(),
            }
            .map_err(error)
        }
    }

    fn download_directory(&self) -> Option<&std::path::Path> {
        self.download_directory.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires installed Evergreen and an interactive Windows session"]
    fn evergreen_opens_a_local_html_file_and_its_relative_stylesheet() {
        use std::time::{Duration, Instant};
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };

        let folder = tempfile::tempdir().unwrap();
        std::fs::write(
            folder.path().join("local # page.html"),
            r#"<!doctype html><title>Petal local page</title><link rel="stylesheet" href="page.css"><h1>Local document</h1>"#,
        )
        .unwrap();
        std::fs::write(folder.path().join("page.css"), "h1 { color: #123456 }").unwrap();
        let directory = folder
            .path()
            .to_str()
            .unwrap()
            .replace('\\', "/")
            .replace(' ', "%20");
        let url = format!("file:///{directory}/local%20%23%20page.html");
        let parent = test_window();
        let mut engine =
            WebView2EngineAdapter::new(parent.0 as isize, folder.path().join("profile"), |_| false)
                .unwrap();
        let id = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(url)))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut finished = None;
        while finished.is_none() && Instant::now() < deadline {
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&raw const msg);
                    DispatchMessageW(&raw const msg);
                }
            }
            finished = engine.drain_events().iter().find_map(|event| match event {
                PageEvent::Finished(tab, success) if *tab == id => Some(*success),
                _ => None,
            });
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(finished, Some(true));

        let (tx, rx) = mpsc::channel();
        unsafe {
            engine.view(id).unwrap().web.ExecuteScript(
                w!("document.title + ' | ' + getComputedStyle(document.querySelector('h1')).color"),
                &webview2_com::ExecuteScriptCompletedHandler::create(Box::new(
                    move |status, value| {
                        let _ = tx.send(status.map(|()| value));
                        Ok(())
                    },
                )),
            )
        }
        .unwrap();
        let actual = wait_with_pump(rx).unwrap().unwrap();
        engine.shutdown().unwrap();
        unsafe { DestroyWindow(parent) }.unwrap();
        assert_eq!(actual, r#""Petal local page | rgb(18, 52, 86)""#);
    }

    #[test]
    #[ignore = "requires installed Evergreen and an interactive Windows session"]
    fn evergreen_internal_html_loads_and_sends_ready() {
        use std::time::{Duration, Instant};
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };
        let folder = tempfile::tempdir().unwrap();
        let parent = test_window();
        let mut engine =
            WebView2EngineAdapter::new(parent.0 as isize, folder.path().into(), |_| false).unwrap();
        let id = engine
            .create_tab(CreateTabRequest::normal(
                NavigationTarget::NativeImportPasswords,
            ))
            .unwrap();
        engine
            .load_internal_html(id, "<h1>Saved Passwords</h1><script>window.chrome.webview.postMessage({type:'ready'});</script>")
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut events = Vec::new();
        while Instant::now() < deadline {
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&raw const msg);
                    DispatchMessageW(&raw const msg);
                }
            }
            events.extend(engine.drain_events());
            if events.iter().any(|event| matches!(event, PageEvent::WebMessage(tab, json) if *tab == id && json == r#"{"type":"ready"}"#))
                || events.iter().any(|event| matches!(event, PageEvent::Finished(tab, false) if *tab == id))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        engine.shutdown().unwrap();
        unsafe { DestroyWindow(parent) }.unwrap();
        assert!(events.iter().any(|event| matches!(event, PageEvent::WebMessage(tab, json) if *tab == id && json == r#"{"type":"ready"}"#)), "{events:?}");
    }

    fn test_window() -> HWND {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP};
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("Petal lifecycle test"),
                WS_POPUP,
                0,
                0,
                320,
                200,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap()
    }

    #[test]
    #[ignore = "requires installed Evergreen and an interactive Windows session"]
    fn evergreen_popup_can_reply_to_its_opener_and_close() {
        use std::time::{Duration, Instant};
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let folder = tempfile::tempdir().unwrap();
        let page = folder.path().join("opener.html");
        std::fs::write(
            &page,
            "<title>Opener</title><script>
            addEventListener('message', e => { document.title = e.data; });
            window.open('about:blank', 'unsolicited');</script>",
        )
        .unwrap();
        let path = page
            .to_str()
            .unwrap()
            .replace('\\', "/")
            .replace(' ', "%20");
        let url = format!("file:///{path}");
        let parent = test_window();
        let mut engine =
            WebView2EngineAdapter::new(parent.0 as isize, folder.path().join("profile"), |_| false)
                .unwrap();
        let opener = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(url)))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let batch = engine.drain_events();
            assert!(
                !batch
                    .iter()
                    .any(|event| matches!(event, PageEvent::OpenPopup { .. }))
            );
            if batch
                .iter()
                .any(|event| matches!(event, PageEvent::Finished(id, true) if *id == opener))
            {
                break;
            }
            assert!(Instant::now() < deadline, "opener did not load");
            pump_test_messages();
        }

        unsafe {
            engine.view(opener).unwrap().web.CallDevToolsProtocolMethod(
                w!("Runtime.evaluate"),
                w!(r#"{"expression":"window.open('about:blank', 'signin', 'popup,width=480,height=600'); void 0","userGesture":true}"#),
                &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|status, _| status)),
            )
        }
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let popup = loop {
            if let Some(request) = engine
                .drain_events()
                .into_iter()
                .find_map(|event| match event {
                    PageEvent::OpenPopup { tab, request } if tab == opener => Some(request),
                    _ => None,
                })
            {
                assert!(request.foreground);
                break engine.create_popup_tab(opener, request).unwrap();
            }
            assert!(
                Instant::now() < deadline,
                "user-initiated popup did not open"
            );
            pump_test_messages();
        };

        unsafe {
            engine.view(popup).unwrap().web.ExecuteScript(
                w!("window.opener.postMessage('Sign-in callback received', '*'); window.close();"),
                &webview2_com::ExecuteScriptCompletedHandler::create(Box::new(|status, _| status)),
            )
        }
        .unwrap();
        let (mut received, mut closed) = (false, false);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !(received && closed) && Instant::now() < deadline {
            pump_test_messages();
            for event in engine.drain_events() {
                match event {
                    PageEvent::Title(id, title)
                        if id == opener && title == "Sign-in callback received" =>
                    {
                        received = true;
                    }
                    PageEvent::ClosePopup { tab, .. } if tab == popup => {
                        closed = true;
                    }
                    _ => {}
                }
            }
        }
        engine.shutdown().unwrap();
        unsafe { DestroyWindow(parent) }.unwrap();
        assert!(received, "popup could not reply to its opener");
        assert!(closed, "popup could not close itself");
    }

    fn pump_test_messages() {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    #[test]
    #[ignore = "requires installed Evergreen and an interactive Windows session"]
    fn evergreen_controller_lifecycle() {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL as Level,
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW as LOW,
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL as NORMAL, ICoreWebView2_3,
            ICoreWebView2_19, ICoreWebView2Settings4,
        };
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let folder = tempfile::tempdir().unwrap();
        let parent = test_window();
        let mut engine =
            WebView2EngineAdapter::new(parent.0 as isize, folder.path().into(), |_| false).unwrap();
        let id = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
            .unwrap();
        for target in [
            NavigationTarget::NativeHome,
            NavigationTarget::NativeBookmarks,
        ] {
            engine.navigate(id, target).unwrap();
            engine.set_zoom_level(id, 1.1).unwrap();
            assert_eq!(engine.zoom_level(id).unwrap().to_bits(), 1.0_f64.to_bits());
            assert!(engine.tab(id).unwrap().view.is_none());
        }
        engine.prepare_navigation(ProfileMode::Normal);
        assert!(engine.pending_environments[0].is_some());
        assert!(engine.tab(id).unwrap().view.is_none());
        engine.environment(false).unwrap();
        let view = engine.create_view(id, false).unwrap();
        unsafe {
            let settings = view.web.Settings().unwrap();
            let mut flag = BOOL::default();
            settings.IsStatusBarEnabled(&raw mut flag).unwrap();
            assert!(!flag.as_bool());
            settings
                .cast::<ICoreWebView2Settings4>()
                .unwrap()
                .IsGeneralAutofillEnabled(&raw mut flag)
                .unwrap();
            assert!(!flag.as_bool());
        }
        let tab = engine.tabs.get_mut(&id).unwrap();
        tab.view = Some(view);
        // A bound loopback port keeps the restore request local; closing the controller cancels it.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        tab.state.target =
            NavigationTarget::Url(format!("http://{}/", listener.local_addr().unwrap()));
        engine
            .set_lifecycle_state(id, TabLifecycleState::BackgroundThrottled)
            .unwrap();
        engine.memory_target(id, true).unwrap();
        let level = |engine: &WebView2EngineAdapter| {
            let mut level = Level::default();
            unsafe {
                engine
                    .view(id)
                    .unwrap()
                    .web
                    .cast::<ICoreWebView2_19>()
                    .unwrap()
                    .MemoryUsageTargetLevel(&raw mut level)
            }
            .unwrap();
            level
        };
        assert_eq!(level(&engine), LOW);
        engine
            .set_lifecycle_state(id, TabLifecycleState::Frozen)
            .unwrap();
        let suspended = |engine: &WebView2EngineAdapter| {
            let mut flag = BOOL::default();
            unsafe {
                engine
                    .view(id)
                    .unwrap()
                    .web
                    .cast::<ICoreWebView2_3>()
                    .unwrap()
                    .IsSuspended(&raw mut flag)
            }
            .unwrap();
            flag.as_bool()
        };
        assert!(suspended(&engine));
        engine
            .set_lifecycle_state(id, TabLifecycleState::Active)
            .unwrap();
        assert!(!suspended(&engine));
        assert_eq!(level(&engine), NORMAL);
        engine
            .set_lifecycle_state(id, TabLifecycleState::BackgroundThrottled)
            .unwrap();
        engine
            .set_lifecycle_state(id, TabLifecycleState::Discarded)
            .unwrap();
        assert!(engine.tab(id).unwrap().view.is_none());
        engine
            .set_lifecycle_state(id, TabLifecycleState::Active)
            .unwrap();
        assert!(engine.tab(id).unwrap().view.is_some());
        engine.shutdown().unwrap();
        unsafe { DestroyWindow(parent) }.unwrap();
    }
    #[test]
    #[ignore = "requires installed Evergreen and an interactive Windows session"]
    fn evergreen_peer_connection_protects_background_tab() {
        use std::time::{Duration, Instant};
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };
        let folder = tempfile::tempdir().unwrap();
        let parent = test_window();
        let mut engine =
            WebView2EngineAdapter::new(parent.0 as isize, folder.path().into(), |_| false).unwrap();
        let id = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
            .unwrap();
        let view = engine.create_view(id, false).unwrap();
        assert!(!view.activity.protected(&view.web));
        unsafe {
            view.web.NavigateToString(w!("<script>window.peer = new RTCPeerConnection(); window.channel = peer.createDataChannel('petal');</script>")).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !view.activity.protected(&view.web) && Instant::now() < deadline {
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&raw const msg);
                    DispatchMessageW(&raw const msg);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            view.activity.protected(&view.web),
            "unobserved WebRTC activity"
        );
        engine.tabs.get_mut(&id).unwrap().view = Some(view);
        engine
            .set_lifecycle_state(id, TabLifecycleState::BackgroundThrottled)
            .unwrap();
        for state in [TabLifecycleState::Frozen, TabLifecycleState::Discarded] {
            engine.set_lifecycle_state(id, state).unwrap();
            assert_eq!(
                engine.tab_snapshot(id).unwrap().lifecycle,
                TabLifecycleState::BackgroundThrottled
            );
        }
        engine.shutdown().unwrap();
        unsafe { DestroyWindow(parent) }.unwrap();
    }

    #[test]
    fn native_tab_lifecycle_is_offline_and_shutdown_is_terminal() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .expect("STA");
        };
        let mut engine =
            WebView2EngineAdapter::in_apartment(0, PathBuf::new(), Rc::new(|_| false), Apartment);
        let normal = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
            .expect("home");
        let private = engine
            .create_tab(CreateTabRequest::incognito(NavigationTarget::NativeHome))
            .expect("private home");
        engine
            .set_lifecycle_state(normal, TabLifecycleState::BackgroundThrottled)
            .expect("switch");
        assert_eq!(
            engine.tab_snapshot(normal).unwrap().lifecycle,
            TabLifecycleState::BackgroundThrottled
        );
        assert_eq!(
            engine.tab_snapshot(private).unwrap().profile,
            ProfileMode::Incognito
        );
        assert!(engine.environments.iter().all(Option::is_none));
        assert!(matches!(
            engine.navigate(normal, NavigationTarget::Url("data:text/html,test".into())),
            Err(EngineError::InvalidTarget(_))
        ));
        engine.destroy_tab(normal).expect("close");
        assert!(engine.tab_snapshot(normal).is_none());
        engine.shutdown().expect("shutdown");
        assert!(matches!(
            engine.create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome)),
            Err(EngineError::EngineShutDown)
        ));
    }

    #[test]
    fn multi_host_tab_creation_and_migration_updates_host_routing() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .expect("STA");
        };
        let host_a = 101_isize;
        let host_b = 202_isize;
        let mut engine = WebView2EngineAdapter::in_apartment(
            host_a,
            PathBuf::new(),
            Rc::new(|_| false),
            Apartment,
        );
        engine.register_host(host_b, |_| true);
        let tab_in_a = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
            .expect("tab a");
        let tab_in_b = engine
            .create_tab_in_host(
                host_b,
                CreateTabRequest::normal(NavigationTarget::NativeHome),
            )
            .expect("tab b");
        assert_eq!(engine.host_hwnd(tab_in_a).0 as isize, host_a);
        assert_eq!(engine.host_hwnd(tab_in_b).0 as isize, host_b);

        engine.set_tab_host(tab_in_b, host_a).expect("move to a");
        assert_eq!(engine.host_hwnd(tab_in_b).0 as isize, host_a);
        engine.unregister_host(host_b);
        assert!(engine.set_tab_host(TabId::new(9999), host_a).is_err());

        engine.destroy_tab(tab_in_b).expect("destroy moved");
        assert!(!engine.tab_hosts.borrow().contains_key(&tab_in_b));
        engine.shutdown().expect("shutdown");
    }

    #[test]
    fn audio_playing_state_defaults_false_and_resets_on_native_navigation() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .expect("STA");
        };
        let mut engine =
            WebView2EngineAdapter::in_apartment(0, PathBuf::new(), Rc::new(|_| false), Apartment);
        let id = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
            .expect("home");
        assert!(!engine.is_audio_playing(id).unwrap());

        engine.set_audio_playing_for_test(id, true).unwrap();
        assert!(engine.is_audio_playing(id).unwrap());

        engine
            .navigate(id, NavigationTarget::NativeBookmarks)
            .unwrap();
        assert!(!engine.is_audio_playing(id).unwrap());
        engine.shutdown().expect("shutdown");
    }

    #[test]
    fn default_resource_policy_is_inherited_by_all_new_tabs() {
        struct StubPolicy;
        impl ResourcePolicy for StubPolicy {
            fn enabled(&self, document: &str) -> bool {
                !document.is_empty()
            }
            fn blocks(&self, url: &str, _document: &str, _kind: &str, _method: &str) -> bool {
                url.contains("/ad")
            }
        }
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .expect("STA");
        };
        let mut engine =
            WebView2EngineAdapter::in_apartment(0, PathBuf::new(), Rc::new(|_| false), Apartment);
        engine
            .set_default_resource_policy(Some(Rc::new(StubPolicy)))
            .expect("set default policy");
        let id = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
            .expect("create tab");
        assert!(engine.tab(id).unwrap().policy.is_some());
        engine.shutdown().expect("shutdown");
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    #[ignore = "requires installed Evergreen and an interactive Windows session"]
    fn evergreen_shields_block_ads_trackers_and_popups() {
        use std::io::{BufRead as _, BufReader, Read as _, Write as _};
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };

        #[derive(Default)]
        struct LiveTestPolicy {
            prepared: Cell<bool>,
        }
        impl ResourcePolicy for LiveTestPolicy {
            fn prepare(&self) {
                self.prepared.set(true);
            }

            fn enabled(&self, document: &str) -> bool {
                self.prepared.get() && !document.is_empty()
            }
            fn blocks(&self, url: &str, _document: &str, kind: &str, method: &str) -> bool {
                (kind == "script" && url.contains("/blocked-ad.js"))
                    || (kind == "subdocument" && url.contains("/blocked-frame.html"))
                    || (kind == "xmlhttprequest" && url.contains("/blocked-track"))
                    || (kind == "ping" && method == "POST" && url.contains("/blocked-beacon"))
            }
            fn cosmetic_css(&self, _document: &str) -> Option<(String, bool)> {
                Some((
                    "#domain-ad-slot{display:none!important;}\n".to_owned(),
                    false,
                ))
            }
            fn generic_cosmetic_css(
                &self,
                _document: &str,
                _classes: &[String],
                ids: &[String],
            ) -> Option<String> {
                if ids.iter().any(|id| id == "Ad-Container") {
                    Some("#Ad-Container{display:none!important;}\n".to_owned())
                } else if ids.iter().any(|id| id == "late-ad-slot") {
                    Some("#late-ad-slot{display:none!important;}\n".to_owned())
                } else {
                    None
                }
            }
        }

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_paths = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_for_server = Arc::clone(&seen_paths);
        let server_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_for_server = Arc::clone(&server_done);
        listener.set_nonblocking(true).unwrap();

        let server_handle = std::thread::spawn(move || {
            let html = concat!(
                "<!doctype html><html><head><title>Adblock Test</title></head><body>",
                "<div id='domain-ad-slot'>DOMAIN AD</div>",
                "<div id='Ad-Container'>GENERIC AD</div>",
                "<div id='ok-content' style='display:none'>OK</div>",
                "<script src='/ok-app.js'></script>",
                "<script src='/blocked-ad.js'></script>",
                "<iframe src='/blocked-frame.html'></iframe>",
                "<button onclick=\"window.open('/click-popup');fetch('/download-action')\">Download</button>",
                "<a href='/target-popup' target='_blank'>Open another window</a>",
                "<script>fetch('/blocked-track').catch(()=>{});",
                "fetch('/tracker-redirect').finally(()=>fetch('/redirect-finished')).catch(()=>{});",
                "navigator.sendBeacon('/blocked-beacon','test');navigator.sendBeacon('/ok-beacon','test');",
                "setTimeout(()=>window.open('/automatic-popup'), 50);</script>",
                "</body></html>"
            );
            std::thread::scope(|scope| {
                while !done_for_server.load(std::sync::atomic::Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let seen_for_server = &seen_for_server;
                            scope.spawn(move || {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut request = BufReader::new(&mut stream);
                        let mut line = String::new();
                        if let Ok(n) = request.read_line(&mut line)
                            && n != 0
                        {
                            let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                            let mut body_len = 0;
                            loop {
                                line.clear();
                                if !matches!(request.read_line(&mut line), Ok(n) if n > 2) {
                                    break;
                                }
                                if let Some((name, value)) = line.split_once(':')
                                    && name.eq_ignore_ascii_case("content-length")
                                {
                                    body_len = value.trim().parse::<u64>().unwrap_or(0);
                                }
                            }
                            let _ =
                                std::io::copy(&mut request.take(body_len), &mut std::io::sink());
                            seen_for_server.lock().unwrap().push(path.clone());
                            if path == "/tracker-redirect" {
                                let _ = stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /blocked-track-redirect\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                                return;
                            }
                            let (ctype, body) = match path.as_str() {
                                "/" => ("text/html; charset=utf-8", html),
                                "/ok-app.js" => ("text/javascript", "window.__ok_loaded = true;"),
                                _ => ("text/plain", "should-be-blocked"),
                            };
                            let csp = if path == "/" {
                                "Content-Security-Policy: style-src 'self'\r\n"
                            } else {
                                ""
                            };
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\n{csp}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        }
                        });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
        });

        let folder = tempfile::tempdir().unwrap();
        let parent = test_window();
        let mut engine =
            WebView2EngineAdapter::new(parent.0 as isize, folder.path().into(), |_| false).unwrap();
        engine
            .set_default_resource_policy(Some(Rc::new(LiveTestPolicy::default())))
            .unwrap();
        let url = format!("http://{addr}/");
        let id = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(url)))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(20);
        let mut finished = None;
        while Instant::now() < deadline {
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&raw const msg);
                    DispatchMessageW(&raw const msg);
                }
            }
            for ev in engine.drain_events() {
                if let PageEvent::Finished(tab, success) = ev
                    && tab == id
                {
                    finished = Some(success);
                }
            }
            if finished.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            finished,
            Some(true),
            "fixture navigation failed, server requests: {:?}",
            seen_paths.lock().unwrap()
        );

        // Let the first cosmetic round-trip settle before the page inserts another ad slot.
        let settle = Instant::now();
        while settle.elapsed() < Duration::from_secs(10) {
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&raw const msg);
                    DispatchMessageW(&raw const msg);
                }
            }
            if settle.elapsed() >= Duration::from_millis(500) {
                let paths = seen_paths.lock().unwrap();
                if paths.iter().any(|p| p == "/ok-beacon")
                    && paths.iter().any(|p| p == "/redirect-finished")
                {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        // Supply user activation to exercise popups opened directly in a download click handler.
        let (tx, rx) = mpsc::channel();
        unsafe {
            engine.view(id).unwrap().web.CallDevToolsProtocolMethod(
                w!("Runtime.evaluate"),
                w!(r#"{"expression":"document.body.insertAdjacentHTML('beforeend',Array.from({length:600},(_,i)=>'<span id=ordinary-'+i+'></span>').join('')+'<div id=late-ad-slot>Late ad</div>');document.querySelector('button').click();document.querySelector('a').click();","userGesture":true}"#),
                &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, _| {
                    let _ = tx.send(status);
                    Ok(())
                })),
            )
        }
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            pump_test_messages();
            // This host supplies no tabs. Decline the deferred requests so the click
            // handler can finish, then verify no unhosted popup reached the network.
            drop(engine.drain_events());
            if let Ok(status) = rx.try_recv() {
                status.unwrap();
                break;
            }
            assert!(
                Instant::now() < deadline,
                "download click script did not finish"
            );
        }
        let settle = Instant::now();
        while settle.elapsed() < Duration::from_secs(10) {
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&raw const msg);
                    DispatchMessageW(&raw const msg);
                }
            }
            if settle.elapsed() >= Duration::from_millis(500)
                && seen_paths
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|p| p == "/download-action")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let (tx, rx) = mpsc::channel();
        unsafe {
            engine
                .view(id)
                .unwrap()
                .web
                .ExecuteScript(
                    w!("JSON.stringify({ok:!!window.__ok_loaded,domain:getComputedStyle(document.getElementById('domain-ad-slot')).display,generic:getComputedStyle(document.getElementById('Ad-Container')).display,late:getComputedStyle(document.getElementById('late-ad-slot')).display,content:getComputedStyle(document.getElementById('ok-content')).display})"),
                    &webview2_com::ExecuteScriptCompletedHandler::create(Box::new(move |status, val| {
                        let _ = tx.send(status.map(|()| val));
                        Ok(())
                    })),
                )
                .unwrap();
        }
        let result_json = wait_with_pump(rx).unwrap().unwrap();
        assert!(
            result_json.contains(r#"\"ok\":true"#),
            "expected allowed script to execute: {result_json}"
        );
        assert!(
            result_json.contains(r#"\"domain\":\"none\""#),
            "expected domain cosmetic selector to hide #domain-ad-slot: {result_json}"
        );
        assert!(
            result_json.contains(r#"\"generic\":\"none\""#),
            "expected generic cosmetic selector to hide #Ad-Container: {result_json}"
        );
        assert!(
            result_json.contains(r#"\"late\":\"none\""#),
            "expected generic cosmetic selector to hide a late ad: {result_json}"
        );
        assert!(
            result_json.contains(r#"\"content\":\"block\""#),
            "expected the page's CSP to reject its inline style: {result_json}"
        );

        server_done.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = server_handle.join();

        let paths = seen_paths.lock().unwrap().clone();
        assert!(
            paths.iter().any(|p| p == "/ok-app.js"),
            "expected allowed /ok-app.js to reach server; seen: {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p == "/blocked-ad.js"),
            "blocked ad script leaked to network! seen: {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p == "/blocked-frame.html"),
            "blocked ad iframe leaked to network! seen: {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p.starts_with("/blocked-track")),
            "blocked tracker fetch or redirect reached the server: {paths:?}"
        );
        assert!(
            paths.iter().any(|p| p == "/redirect-finished"),
            "redirect did not finish: {paths:?}"
        );
        assert!(
            paths.iter().any(|p| p == "/ok-beacon"),
            "ordinary beacon did not reach the server: {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p == "/blocked-beacon"),
            "blocked tracker beacon reached the server: {paths:?}"
        );
        assert!(
            paths.iter().any(|p| p == "/download-action"),
            "download click did not run: {paths:?}"
        );
        for blocked in ["/automatic-popup", "/click-popup", "/target-popup"] {
            assert!(
                !paths.iter().any(|p| p == blocked),
                "popup reached the server: {paths:?}"
            );
        }

        engine.shutdown().unwrap();
        unsafe { DestroyWindow(parent) }.unwrap();
    }

    #[test]
    fn context_menu_link_url_validation() {
        assert!(is_navigable_http_url("https://example.com/watch?v=1"));
        assert!(is_navigable_http_url("HTTP://example.com"));
        assert!(!is_navigable_http_url(""));
        assert!(!is_navigable_http_url("https://"));
        assert!(!is_navigable_http_url("javascript:void(0)"));
        assert!(!is_navigable_http_url("mailto:user@example.com"));
    }

    #[test]
    fn context_menu_open_in_new_tab_label_matches_locale() {
        assert_eq!(
            open_link_in_new_tab_label("Abrir link em uma nova janela"),
            "Abrir link em nova aba"
        );
        assert_eq!(
            open_link_in_new_tab_label("&Abrir link em uma nova janela"),
            "Abrir link em nova aba"
        );
        assert_eq!(
            open_link_in_new_tab_label("Open link in new &window"),
            "Open link in new tab"
        );
        assert_eq!(open_link_in_new_tab_label(""), "Abrir link em nova aba");
    }

    #[test]
    fn decode_image_file_bgra_decodes_valid_bmp_and_rejects_missing_or_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist.png");
        assert!(decode_image_file_bgra(&missing, 1920, 1080).is_none());

        let corrupt = dir.path().join("corrupt.png");
        std::fs::write(&corrupt, b"not a valid image").unwrap();
        assert!(decode_image_file_bgra(&corrupt, 1920, 1080).is_none());

        // Minimal 2x2 24bpp uncompressed Windows BMP (solid #123456 RGB -> BGR 0x56, 0x34, 0x12).
        let mut bmp = Vec::new();
        // BITMAPFILEHEADER (14 bytes): "BM", size=70, reserved=0, offBits=54
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&70_u32.to_le_bytes());
        bmp.extend_from_slice(&0_u32.to_le_bytes());
        bmp.extend_from_slice(&54_u32.to_le_bytes());
        // BITMAPINFOHEADER (40 bytes): 2x2, 1 plane, 24bpp, BI_RGB
        bmp.extend_from_slice(&40_u32.to_le_bytes());
        bmp.extend_from_slice(&2_i32.to_le_bytes());
        bmp.extend_from_slice(&2_i32.to_le_bytes());
        bmp.extend_from_slice(&1_u16.to_le_bytes());
        bmp.extend_from_slice(&24_u16.to_le_bytes());
        bmp.extend_from_slice(&0_u32.to_le_bytes());
        bmp.extend_from_slice(&16_u32.to_le_bytes());
        bmp.extend_from_slice(&0_i32.to_le_bytes());
        bmp.extend_from_slice(&0_i32.to_le_bytes());
        bmp.extend_from_slice(&0_u32.to_le_bytes());
        bmp.extend_from_slice(&0_u32.to_le_bytes());
        // 2 rows x (2 pixels * 3 bytes + 2 padding bytes) = 16 bytes
        for _ in 0..2 {
            bmp.extend_from_slice(&[0x56, 0x34, 0x12, 0x56, 0x34, 0x12, 0, 0]);
        }
        let valid = dir.path().join("valid.bmp");
        std::fs::write(&valid, &bmp).unwrap();

        let (w, h, bgra) = decode_image_file_bgra(&valid, 1920, 1080).expect("valid BMP decodes");
        assert_eq!((w, h), (2, 2));
        assert_eq!(bgra.len(), 2 * 2 * 4);
        assert_eq!(&bgra[0..3], &[0x56, 0x34, 0x12]);
    }
}
