mod autofill_match;
mod browser_import;
mod download_jobs;
mod downloads;
mod favicon_fetch;
mod import_page;
mod reclaim;
mod wallpaper;
use petal_adblock::{AdblockEngine, parse_verifying_key_bytes};
use petal_engine_webview2::ResourcePolicy;
use std::cell::OnceCell;
use std::rc::Rc;

struct Shields {
    profile: PathBuf,
    engine: OnceCell<AdblockEngine>,
}

impl Shields {
    const fn new(profile: PathBuf) -> Self {
        Self {
            profile,
            engine: OnceCell::new(),
        }
    }

    fn load_profile_bundle(
        dat_path: &std::path::Path,
        sig_path: &std::path::Path,
        pub_path: &std::path::Path,
    ) -> Result<AdblockEngine> {
        let key = parse_verifying_key_bytes(&std::fs::read(pub_path)?)?;
        let sig = std::fs::read(sig_path)?;
        let engine = petal_engine_webview2::with_mapped_filter_bundle(dat_path, |data| {
            AdblockEngine::from_verified_dat_bytes(data, &sig, &key)
        })??;
        Ok(engine)
    }

    fn load_builtin_engine() -> AdblockEngine {
        AdblockEngine::from_builtin_bundle().unwrap_or_else(|err| {
            eprintln!("petal-browser: built-in filter bundle failed to load: {err}");
            AdblockEngine::empty()
        })
    }

    fn load_engine(profile: &std::path::Path) -> AdblockEngine {
        let custom_dat = profile.join("filters.dat");
        let custom_sig = profile.join("filters.dat.sig");
        let custom_pub = profile.join("filters.pub");
        let engine = if custom_dat.is_file() && custom_sig.is_file() && custom_pub.is_file() {
            Self::load_profile_bundle(&custom_dat, &custom_sig, &custom_pub).unwrap_or_else(|err| {
                eprintln!(
                    "petal-browser: custom filter bundle failed ({err}); falling back to built-in filters"
                );
                Self::load_builtin_engine()
            })
        } else {
            Self::load_builtin_engine()
        };
        match std::fs::read_to_string(profile.join("shields-allowlist.txt")) {
            Ok(list) => {
                for domain in list.lines().map(str::trim).filter(|d| !d.is_empty()) {
                    engine.allowlist_domain(domain);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("petal-browser: failed reading shields-allowlist.txt: {e}"),
        }
        engine
    }

    fn engine(&self) -> &AdblockEngine {
        self.engine.get_or_init(|| Self::load_engine(&self.profile))
    }
}

fn is_google_shopping_document(url: &str) -> bool {
    // WebView2 supplies a canonical URL. Match the authority before inspecting Shopping routes.
    let Some(("http" | "https", rest)) = url.split_once("://") else {
        return false;
    };
    let (host, route) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    match host {
        "shopping.google.com" => return true,
        "google.com" | "www.google.com" | "google.com.br" | "www.google.com.br" => {}
        _ => return false,
    }
    let (route, _) = route.split_once('#').unwrap_or((route, ""));
    let (path, query) = route.split_once('?').unwrap_or((route, ""));
    path == "/shopping"
        || path.starts_with("/shopping/")
        || (path == "/search"
            && query
                .split('&')
                .any(|param| matches!(param, "udm=28" | "tbm=shop")))
}

impl ResourcePolicy for Shields {
    fn prepare(&self) {
        // Verify and deserialize once before WebView2 starts delivering resource requests.
        self.engine();
    }

    fn enabled(&self, document: &str) -> bool {
        !document.is_empty()
            && !is_google_shopping_document(document)
            && !self.engine().is_domain_allowlisted(document)
    }

    fn blocks(&self, url: &str, document: &str, kind: &str, method: &str) -> bool {
        self.engine()
            .check_canonical_subresource(url, document, kind, method)
            .action
            == petal_core::FilterAction::Block
    }

    fn cosmetic_css(&self, document: &str) -> Option<(String, bool)> {
        let sheet = self.engine().cosmetic_stylesheet_for_url(document);
        Some((sheet.css, sheet.generichide))
    }

    fn generic_cosmetic_css(
        &self,
        document: &str,
        classes: &[String],
        ids: &[String],
    ) -> Option<String> {
        self.engine().hidden_class_id_css(document, classes, ids)
    }
}
use petal_core::{
    BookmarkRecord, CreateTabRequest, EngineAdapter, FindInPageOptions, HistoryEntry,
    HistoryRecord, NavigationTarget, PasswordRecord, ProfileMode, TabId, TabLifecycleState,
    essentials::omnibox::{InMemoryOmniboxFtsIndex, OmniboxEngine, OmniboxSuggestionKind},
    extract_host_from_url,
    features::TabManager,
};
use petal_engine_webview2::{PageEvent, PopupRequest, WebView2EngineAdapter};
use petal_storage::{HistoryRow, StorageHandle, StorageWriteOp};
use petal_ui::{
    AudioState, BookmarkTile, ChromeViewModel, ClosedTabViewItem, HistoryViewItem, ImportFeedback,
    ImportStatusTone, MostVisitedSite, NativeHomeModel, NativeSurfaceHandle, NativeWindowChrome,
    NewTabBackground, NewTabPrefs, NewTabState, OmniboxPopupItem, OmniboxPopupKind,
    PasswordPromptModel, SavedPasswordViewItem, TabStripItem, UiCommand, WallpaperTexture,
    history_state::MAX_HISTORY_SNAPSHOT,
    ntp_state::{
        HistoryVisitInput, META_KEY_NTP_DISMISSED_SITES, META_KEY_NTP_PREFS,
        META_KEY_NTP_SHORTCUTS, compute_most_visited,
    },
    platform::win32::{
        DesktopChrome, copy_text_to_clipboard, dispatch_windows, pick_password_csv_file,
        pick_password_csv_save_file, pick_wallpaper_image_file, verify_windows_password,
    },
};
use std::time::Instant;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const fn is_gdi_native_surface(target: &NavigationTarget) -> bool {
    matches!(
        target,
        NavigationTarget::NativeHome
            | NavigationTarget::NativeBookmarks
            | NavigationTarget::NativeDownloads
            | NavigationTarget::NativeHistory
    )
}
fn clean_site_host(url: &str) -> String {
    let host = extract_host_from_url(url);
    host.strip_prefix("www.").unwrap_or(&host).to_owned()
}

fn inline_url_candidate(typed: &str, url: &str) -> Option<String> {
    let typed_lower = typed.to_ascii_lowercase();
    if typed_lower.is_empty() {
        return None;
    }
    let host = clean_site_host(url);
    if !typed_lower.contains('/')
        && host.starts_with(&typed_lower)
        && host.len() > typed_lower.len()
    {
        return Some(host);
    }
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let bare = without_scheme
        .strip_prefix("www.")
        .unwrap_or(without_scheme);
    let bare_trimmed = bare.trim_end_matches('/');
    if bare_trimmed.to_ascii_lowercase().starts_with(&typed_lower)
        && bare_trimmed.len() > typed_lower.len()
    {
        return Some(bare_trimmed.to_owned());
    }
    None
}
fn timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or_default()
}

#[allow(clippy::struct_excessive_bools)]
struct BrowserWindow {
    chrome: DesktopChrome,
    last_downloads_tab: Option<TabId>,
    content_hwnd: isize,
    tabs: TabManager,
    hidden: BTreeMap<TabId, Instant>,
    keep: BTreeSet<TabId>,
    scroll: BTreeMap<TabId, u32>,
    restore_scroll: BTreeMap<TabId, u32>,
    minimized: bool,
    loading: BTreeSet<TabId>,
    icons: BTreeMap<TabId, Box<[u8; 1024]>>,
    focus_history_search_next: bool,
    show_bookmarks_bar: bool,
    user_fullscreen: bool,
    content_fullscreen_tab: Option<TabId>,
    password_prompt: Option<(TabId, PasswordPromptModel)>,
}

impl BrowserWindow {
    fn new(chrome: DesktopChrome, content_hwnd: isize) -> Self {
        Self {
            chrome,
            content_hwnd,
            tabs: TabManager::new(),
            last_downloads_tab: None,
            hidden: BTreeMap::new(),
            keep: BTreeSet::new(),
            scroll: BTreeMap::new(),
            restore_scroll: BTreeMap::new(),
            minimized: false,
            loading: BTreeSet::new(),
            icons: BTreeMap::new(),
            focus_history_search_next: false,
            show_bookmarks_bar: true,
            user_fullscreen: false,
            content_fullscreen_tab: None,
            password_prompt: None,
        }
    }

    fn is_fullscreen(&self) -> bool {
        self.user_fullscreen || self.content_fullscreen_tab.is_some()
    }

    fn summary(&self) -> String {
        let base = self.tabs.active_tab().map_or_else(
            || "New tab".to_owned(),
            |t| {
                let raw = if t.title.trim().is_empty() {
                    "New tab"
                } else {
                    t.title.trim()
                };
                if t.profile == ProfileMode::Incognito {
                    format!("Private · {raw}")
                } else {
                    raw.to_owned()
                }
            },
        );
        let count = self.tabs.tabs().len();
        if count > 1 {
            format!("{base} ({count} tabs)")
        } else {
            base
        }
    }
}

enum WindowStep {
    Continue(usize),
    CloseCurrent,
    ExitApp,
}

type FaviconMap = BTreeMap<String, Box<[u8; 1024]>>;

#[allow(clippy::struct_excessive_bools)]
struct Browser {
    // Release controllers and apartment before destroying any parent window.
    engine: WebView2EngineAdapter,
    windows: Vec<BrowserWindow>,
    storage: StorageHandle,
    profile: PathBuf,
    shields: Option<Rc<Shields>>,
    started: Instant,
    trimmed: bool,
    pressured: bool,
    site_favicons: FaviconMap,
    host_favicons: FaviconMap,
    favicon_fetcher: Option<favicon_fetch::FaviconFetcher>,
    favicon_fetch_attempted: BTreeSet<String>,
    omnibox: OmniboxEngine,
    bookmarks: Vec<BookmarkRecord>,
    downloads: downloads::Downloads,
    history: std::sync::Arc<Vec<HistoryViewItem>>,
    history_revision: u64,
    history_query: String,
    detected_browsers: Vec<browser_import::DetectedBrowserProfile>,
    browsers_scanned: bool,
    selected_browser_index: Option<usize>,
    import_feedback: Option<ImportFeedback>,
    saved_passwords: Vec<SavedPasswordViewItem>,
    unlocked_password_tabs: BTreeSet<TabId>,
    revealed_password_tabs: BTreeSet<TabId>,
    ntp: NewTabState,
    most_visited_cache: Vec<MostVisitedSite>,
    most_visited_dirty: bool,
    wallpaper_loader: Option<wallpaper::WallpaperLoader>,
    cached_wallpaper: Option<std::sync::Arc<WallpaperTexture>>,
    wallpaper_missing: bool,
    wallpaper_requested_path: Option<String>,
}

fn load_ntp_state(storage: &StorageHandle, bookmarks: &[BookmarkRecord]) -> NewTabState {
    let shortcuts_json = storage.get_metadata(META_KEY_NTP_SHORTCUTS).ok().flatten();
    let prefs_json = storage.get_metadata(META_KEY_NTP_PREFS).ok().flatten();
    let dismissed_json = storage
        .get_metadata(META_KEY_NTP_DISMISSED_SITES)
        .ok()
        .flatten();
    NewTabState::load_or_seed(
        shortcuts_json.as_deref(),
        prefs_json.as_deref(),
        dismissed_json.as_deref(),
        bookmarks,
    )
}

fn persist_ntp_shortcuts(storage: &StorageHandle, ntp: &NewTabState) {
    let _ = storage.enqueue_write(StorageWriteOp::SetMetadata {
        key: META_KEY_NTP_SHORTCUTS.to_owned(),
        value: ntp.shortcuts_json(),
    });
}

fn persist_ntp_prefs(storage: &StorageHandle, ntp: &NewTabState) {
    let _ = storage.enqueue_write(StorageWriteOp::SetMetadata {
        key: META_KEY_NTP_PREFS.to_owned(),
        value: ntp.prefs_json(),
    });
}

fn persist_ntp_dismissed(storage: &StorageHandle, ntp: &NewTabState) {
    let _ = storage.enqueue_write(StorageWriteOp::SetMetadata {
        key: META_KEY_NTP_DISMISSED_SITES.to_owned(),
        value: ntp.dismissed_hosts_json(),
    });
}

fn load_cached_favicons(storage: &StorageHandle) -> (FaviconMap, FaviconMap) {
    let mut site_favicons = BTreeMap::new();
    let mut host_favicons = BTreeMap::new();
    for rec in storage.list_favicons(512).unwrap_or_default() {
        site_favicons
            .entry(rec.url)
            .or_insert_with(|| rec.rgba_16x16.clone());
        if !rec.host.is_empty() {
            host_favicons.entry(rec.host).or_insert(rec.rgba_16x16);
        }
    }
    (site_favicons, host_favicons)
}

pub(super) fn run(initial_urls: &[String]) -> Result<()> {
    let profile =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is unavailable")?)
            .join("Petal");
    std::fs::create_dir_all(&profile)?;
    let storage = StorageHandle::open_file(profile.join("petal.sqlite3"))?;
    let _ = petal_ui::platform::win32::register_default_browser();
    let chrome = DesktopChrome::open()?;
    let NativeSurfaceHandle::Win32Hwnd(hwnd) = chrome.window.surface_handle() else {
        return Err("Missing Win32 content HWND".into());
    };
    let mut engine =
        WebView2EngineAdapter::new(hwnd, profile.join("WebView2"), chrome.shortcut_sink())?;
    let shields = if std::env::var_os("PETAL_DISABLE_SHIELDS")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        None
    } else {
        Some(Rc::new(Shields::new(profile.clone())))
    };
    if let Some(policy) = &shields {
        engine.set_default_resource_policy(Some(Rc::clone(policy) as Rc<dyn ResourcePolicy>))?;
    }
    let bookmarks = storage.list_bookmarks().unwrap_or_default();
    let ntp = load_ntp_state(&storage, &bookmarks);
    let (site_favicons, host_favicons) = load_cached_favicons(&storage);
    let history = std::sync::Arc::new(
        storage
            .history_snapshot(MAX_HISTORY_SNAPSHOT)
            .unwrap_or_default()
            .into_iter()
            .map(|h| {
                let favicon_rgba_16x16 = site_favicons
                    .get(&h.url)
                    .or_else(|| host_favicons.get(&extract_host_from_url(&h.url)))
                    .map(|b| std::sync::Arc::new(**b));
                HistoryViewItem {
                    title: h.title,
                    url: h.url,
                    visited_at_secs: h.visited_at_secs,
                    visit_count: h.visit_count,
                    favicon_rgba_16x16,
                }
            })
            .collect(),
    );
    let downloads = downloads::Downloads::new(&storage);
    let initial_wallpaper_path = match &ntp.prefs.background {
        NewTabBackground::CustomImage { path } if !path.trim().is_empty() => Some(path.clone()),
        _ => None,
    };
    let mut browser = Browser {
        engine,
        windows: vec![BrowserWindow::new(chrome, hwnd)],
        storage,
        profile,
        shields,
        started: Instant::now(),
        trimmed: false,
        pressured: false,
        site_favicons,
        host_favicons,
        favicon_fetcher: None,
        favicon_fetch_attempted: BTreeSet::new(),
        omnibox: OmniboxEngine::new(InMemoryOmniboxFtsIndex::new()),
        bookmarks,
        downloads,
        history,
        history_revision: 1,
        history_query: String::new(),
        detected_browsers: Vec::new(),
        browsers_scanned: false,
        selected_browser_index: None,
        import_feedback: None,
        saved_passwords: Vec::new(),
        unlocked_password_tabs: BTreeSet::new(),
        revealed_password_tabs: BTreeSet::new(),
        ntp,
        most_visited_cache: Vec::new(),
        most_visited_dirty: true,
        wallpaper_loader: None,
        cached_wallpaper: None,
        wallpaper_missing: false,
        wallpaper_requested_path: None,
    };
    if let Some(path) = initial_wallpaper_path {
        browser.request_wallpaper_load(path);
    }
    let _ = browser.refresh_saved_passwords();
    browser.seed_initial_tabs(0, initial_urls)?;
    browser.schedule_missing_favicons();
    browser.windows[0].chrome.resize()?;
    browser.render_all()?;
    let session_result = browser.run_messages();
    let engine_result = browser.engine.shutdown();
    let storage_result = browser.storage.shutdown();
    session_result?;
    engine_result?;
    storage_result?;
    Ok(())
}
impl Browser {
    fn seed_initial_tabs(&mut self, w_idx: usize, initial_urls: &[String]) -> Result<()> {
        if initial_urls.is_empty() {
            self.new_tab_in(w_idx, ProfileMode::Normal)?;
            return Ok(());
        }
        for url in initial_urls {
            if let Err(err) = self.open_external_url_in(w_idx, url) {
                eprintln!("petal-browser failed opening '{url}': {err}");
            }
        }
        if self.windows[w_idx].tabs.tabs().is_empty() {
            self.new_tab_in(w_idx, ProfileMode::Normal)?;
        }
        Ok(())
    }

    fn window_index_for_tab(&self, id: TabId) -> Option<usize> {
        self.windows
            .iter()
            .position(|w| w.tabs.get_tab(id).is_some())
    }

    fn mergeable_windows_for(&self, window_idx: usize) -> Vec<String> {
        self.windows
            .iter()
            .enumerate()
            .filter(|(idx, _)| *idx != window_idx)
            .map(|(_, w)| w.summary())
            .collect()
    }

    fn other_window_index(&self, target_idx: usize, pick_idx: usize) -> Option<usize> {
        self.windows
            .iter()
            .enumerate()
            .filter(|(idx, _)| *idx != target_idx)
            .nth(pick_idx)
            .map(|(idx, _)| idx)
    }

    fn open_new_window(&mut self, seed: impl FnOnce(&mut Self, usize) -> Result<()>) -> Result<()> {
        let chrome = DesktopChrome::open()?;
        let NativeSurfaceHandle::Win32Hwnd(content_hwnd) = chrome.window.surface_handle() else {
            return Err("Missing Win32 content HWND".into());
        };
        self.engine
            .register_host(content_hwnd, chrome.shortcut_sink());
        self.windows.push(BrowserWindow::new(chrome, content_hwnd));
        let idx = self.windows.len() - 1;
        if let Err(err) = seed(self, idx).and_then(|()| Ok(self.windows[idx].chrome.resize()?)) {
            self.close_window(idx);
            return Err(err);
        }
        self.windows[idx].chrome.focus_window();
        Ok(())
    }

    fn close_window(&mut self, w_idx: usize) {
        if w_idx >= self.windows.len() {
            return;
        }
        let closing = self.windows.remove(w_idx);
        self.engine.unregister_host(closing.content_hwnd);
        let tab_ids: Vec<TabId> = closing.tabs.tabs().iter().map(|t| t.id).collect();
        for id in tab_ids {
            let _ = self.engine.destroy_tab(id);
        }
        drop(closing);
    }

    fn merge_window_into(&mut self, target_idx: usize, source_idx: usize) -> Result<usize> {
        if target_idx == source_idx
            || target_idx >= self.windows.len()
            || source_idx >= self.windows.len()
        {
            return Ok(target_idx);
        }
        let target_hwnd = self.windows[target_idx].content_hwnd;
        let new_target = if source_idx < target_idx {
            target_idx - 1
        } else {
            target_idx
        };
        let mut source = self.windows.remove(source_idx);
        self.engine.unregister_host(source.content_hwnd);
        let moved_tabs = source.tabs.take_all_tabs();
        let target_active = self.windows[new_target].tabs.active_tab_id();
        for tab in moved_tabs {
            let id = tab.id;
            self.engine.set_tab_host(id, target_hwnd)?;
            let target = &mut self.windows[new_target];
            if source.loading.remove(&id) {
                target.loading.insert(id);
            }
            if source.keep.remove(&id) {
                target.keep.insert(id);
            }
            if let Some(y) = source.scroll.remove(&id) {
                target.scroll.insert(id, y);
            }
            if let Some(y) = source.restore_scroll.remove(&id) {
                target.restore_scroll.insert(id, y);
            }
            if let Some(icon) = source.icons.remove(&id) {
                target.icons.insert(id, icon);
            }
            if let Some(when) = source.hidden.remove(&id) {
                target.hidden.insert(id, when);
            } else if target_active.is_some() {
                target.hidden.insert(id, Instant::now());
            }
            target.tabs.adopt_tab(tab)?;
        }
        drop(source);
        self.sync_visibility(new_target)?;
        self.windows[new_target].chrome.focus_window();
        Ok(new_target)
    }

    fn merge_all_windows_into(&mut self, mut target_idx: usize) -> Result<usize> {
        while self.windows.len() > 1 {
            let source_idx = usize::from(target_idx == 0);
            target_idx = self.merge_window_into(target_idx, source_idx)?;
        }
        Ok(target_idx)
    }

    fn run_messages(&mut self) -> Result<()> {
        loop {
            let more = {
                let chromes: Vec<&DesktopChrome> = self.windows.iter().map(|w| &w.chrome).collect();
                dispatch_windows(&chromes)?
            };
            if !more {
                break;
            }
            for win in &self.windows {
                if win.chrome.take_address_edit()
                    && let Some(tab) = win
                        .tabs
                        .active_tab()
                        .filter(|tab| tab.target.is_native_surface())
                {
                    self.engine.prepare_navigation(tab.profile);
                }
            }

            loop {
                let mut did_work = false;
                let events = self.engine.drain_events();
                if !events.is_empty() {
                    did_work = true;
                    for event in events {
                        self.page_event(event)?;
                    }
                }
                if self.drain_fetched_favicons() {
                    did_work = true;
                }
                if self.drain_loaded_wallpaper() {
                    did_work = true;
                }
                let showing_downloads = self
                    .windows
                    .iter()
                    .any(|win| win.last_downloads_tab.is_some());
                did_work |= self.downloads.drain(&self.storage, showing_downloads);
                let mut w_idx = 0;
                while w_idx < self.windows.len() {
                    let commands = self.windows[w_idx].chrome.window.drain_commands();
                    if commands.is_empty() {
                        w_idx += 1;
                        continue;
                    }
                    did_work = true;
                    let mut closed_or_shifted = false;
                    for command in commands {
                        match self.command_in(w_idx, command) {
                            Ok(WindowStep::ExitApp) => return Ok(()),
                            Ok(WindowStep::CloseCurrent) => {
                                self.close_window(w_idx);
                                if self.windows.is_empty() {
                                    return Ok(());
                                }
                                closed_or_shifted = true;
                                break;
                            }
                            Ok(WindowStep::Continue(next_idx)) => {
                                w_idx = next_idx;
                            }
                            Err(error) => eprintln!("petal-browser command error: {error}"),
                        }
                    }
                    if !closed_or_shifted {
                        w_idx += 1;
                    }
                }
                if !did_work {
                    break;
                }
                self.render_all()?;
            }
        }
        Ok(())
    }
    fn open_external_url_in(&mut self, w_idx: usize, raw_url: &str) -> Result<()> {
        self.windows[w_idx].chrome.hide_omnibox_popup();
        let target = self.omnibox.query(raw_url, 0)?.primary_target;
        let title = match &target {
            NavigationTarget::NativeBookmarks => "Bookmarks",
            NavigationTarget::NativeDownloads => "Downloads",
            NavigationTarget::NativeHistory => {
                let _ = self.refresh_history();
                self.windows[w_idx].focus_history_search_next = true;
                "History"
            }
            NavigationTarget::NativeImportPasswords => {
                self.ensure_import_state_loaded();
                "Import Passwords"
            }
            NavigationTarget::NativeHome => "New tab",
            NavigationTarget::Url(u) => u.as_str(),
        }
        .to_owned();
        let host_hwnd = self.windows[w_idx].content_hwnd;
        let id = self.engine.create_tab_in_host(
            host_hwnd,
            CreateTabRequest {
                profile: ProfileMode::Normal,
                initial_target: target.clone(),
                pinned: false,
            },
        )?;
        if !target.is_native_surface() {
            self.windows[w_idx].loading.insert(id);
        }
        let is_import_page = target == NavigationTarget::NativeImportPasswords;
        self.windows[w_idx]
            .tabs
            .open_tab(id, ProfileMode::Normal, target, title, false)?;
        self.sync_visibility(w_idx)?;
        if is_import_page {
            self.mount_import_page_if_needed(id)?;
        }
        Ok(())
    }
    fn new_tab_in(&mut self, w_idx: usize, profile: ProfileMode) -> Result<()> {
        let target = NavigationTarget::NativeHome;
        let host_hwnd = self.windows[w_idx].content_hwnd;
        let id = self.engine.create_tab_in_host(
            host_hwnd,
            CreateTabRequest {
                profile,
                initial_target: target.clone(),
                pinned: false,
            },
        )?;
        self.windows[w_idx]
            .tabs
            .open_tab(id, profile, target, "New tab", false)?;
        self.sync_visibility(w_idx)?;
        self.windows[w_idx].chrome.focus_address();
        Ok(())
    }
    fn open_url_in_new_tab(&mut self, source_tab: TabId, raw_url: &str) -> Result<()> {
        let Some(w_idx) = self.window_index_for_tab(source_tab) else {
            return Ok(());
        };
        let Some(source_idx) = self.windows[w_idx]
            .tabs
            .tabs()
            .iter()
            .position(|t| t.id == source_tab)
        else {
            return Ok(());
        };
        let profile = self.windows[w_idx].tabs.tabs()[source_idx].profile;
        let prev_active = self.windows[w_idx].tabs.active_tab_id();
        let id = self.create_url_tab_in(w_idx, profile, raw_url)?;
        let insert_idx = (source_idx + 1).min(self.windows[w_idx].tabs.tabs().len() - 1);
        let _ = self.windows[w_idx].tabs.reorder_tab(id, insert_idx);
        if let Some(active_id) = prev_active {
            let _ = self.windows[w_idx].tabs.activate_tab(active_id);
        }
        self.sync_visibility(w_idx)?;
        Ok(())
    }
    fn open_image_in_new_window(&mut self, source_tab: TabId, url: &str) -> Result<()> {
        let Some(profile) = self
            .window_index_for_tab(source_tab)
            .and_then(|w_idx| self.windows[w_idx].tabs.get_tab(source_tab))
            .map(|tab| tab.profile)
        else {
            return Ok(());
        };
        self.open_new_window(|browser, w_idx| {
            browser.create_url_tab_in(w_idx, profile, url)?;
            browser.sync_visibility(w_idx)
        })
    }
    fn open_popup_tab(&mut self, opener: TabId, request: PopupRequest) -> Result<()> {
        let Some(w_idx) = self.window_index_for_tab(opener) else {
            return Ok(());
        };
        let win = &self.windows[w_idx];
        let Some((opener_index, opener_tab)) = win
            .tabs
            .tabs()
            .iter()
            .enumerate()
            .find(|(_, tab)| tab.id == opener)
        else {
            return Ok(());
        };
        let profile = opener_tab.profile;
        let previous = win.tabs.active_tab_id();
        let background = !request.foreground || previous != Some(opener);
        let url = request.url.clone();
        let id = self.engine.create_popup_tab(opener, request)?;
        let tabs = &mut self.windows[w_idx].tabs;
        if let Err(err) =
            tabs.open_tab(id, profile, NavigationTarget::Url(url.clone()), &url, false)
        {
            self.engine.destroy_tab(id)?;
            return Err(err.into());
        }
        let _ = tabs.reorder_tab(id, opener_index + 1);
        if background && let Some(id) = previous {
            tabs.activate_tab(id)?;
        }
        self.sync_visibility(w_idx)
    }

    fn close_popup_tab(&mut self, id: TabId, opener: TabId) -> Result<()> {
        let Some(w_idx) = self.window_index_for_tab(id) else {
            return Ok(());
        };
        if let [tab] = self.windows[w_idx].tabs.tabs() {
            self.new_tab_in(w_idx, tab.profile)?;
        } else {
            let tabs = &mut self.windows[w_idx].tabs;
            if tabs.active_tab_id() == Some(id) && tabs.get_tab(opener).is_some() {
                tabs.activate_tab(opener)?;
            }
        }
        self.close_tab_in(w_idx, id)?;
        Ok(())
    }

    fn create_url_tab_in(
        &mut self,
        w_idx: usize,
        profile: ProfileMode,
        raw_url: &str,
    ) -> Result<TabId> {
        let target = NavigationTarget::Url(raw_url.to_owned());
        let host_hwnd = self.windows[w_idx].content_hwnd;
        let id = self.engine.create_tab_in_host(
            host_hwnd,
            CreateTabRequest {
                profile,
                initial_target: target.clone(),
                pinned: false,
            },
        )?;
        self.windows[w_idx].loading.insert(id);
        self.windows[w_idx]
            .tabs
            .open_tab(id, profile, target, raw_url, false)?;
        Ok(id)
    }
    fn sync_fullscreen(&mut self, w_idx: usize) -> Result<()> {
        let target = self.windows[w_idx].is_fullscreen();
        if target != self.windows[w_idx].chrome.is_fullscreen() {
            self.windows[w_idx].chrome.set_fullscreen(target)?;
            self.engine.resize_host(self.windows[w_idx].content_hwnd)?;
        }
        Ok(())
    }
    fn sync_visibility(&mut self, w_idx: usize) -> Result<()> {
        let active = self.windows[w_idx].tabs.active_tab_id();
        if let Some(fs_tab) = self.windows[w_idx].content_fullscreen_tab
            && Some(fs_tab) != active
        {
            self.windows[w_idx].content_fullscreen_tab = None;
            let _ = self.engine.exit_fullscreen(fs_tab);
            self.sync_fullscreen(w_idx)?;
        }
        let ids: Vec<TabId> = self.windows[w_idx]
            .tabs
            .tabs()
            .iter()
            .map(|t| t.id)
            .collect();
        for id in ids {
            let Some(s) = self.engine.tab_snapshot(id) else {
                continue;
            };
            if Some(id) == active {
                if let Some(y) = self.windows[w_idx]
                    .scroll
                    .remove(&id)
                    .filter(|_| s.lifecycle == TabLifecycleState::Discarded)
                {
                    self.windows[w_idx].restore_scroll.insert(id, y);
                }
                self.engine
                    .set_lifecycle_state(id, TabLifecycleState::Active)?;
                self.windows[w_idx].hidden.remove(&id);
            } else if s.lifecycle == TabLifecycleState::Active {
                self.engine
                    .set_lifecycle_state(id, TabLifecycleState::BackgroundThrottled)?;
                self.windows[w_idx].hidden.insert(id, Instant::now());
                self.trimmed = false;
            }
        }
        Ok(())
    }
    fn toggle_shields_in(&mut self, _w_idx: usize, active: TabId) -> Result<()> {
        let policy = self
            .shields
            .get_or_insert_with(|| Rc::new(Shields::new(self.profile.clone())))
            .clone();
        self.engine
            .set_default_resource_policy(Some(Rc::clone(&policy) as Rc<dyn ResourcePolicy>))?;
        self.engine
            .set_resource_policy(active, Some(policy as Rc<dyn ResourcePolicy>))?;
        Ok(())
    }
    fn resize_in(&mut self, w_idx: usize) -> Result<()> {
        let minimized = self.windows[w_idx].chrome.minimized();
        if minimized != self.windows[w_idx].minimized {
            self.windows[w_idx].minimized = minimized;
            let ids: Vec<(TabId, bool)> = self.windows[w_idx]
                .tabs
                .tabs()
                .iter()
                .map(|t| {
                    (
                        t.id,
                        minimized || self.windows[w_idx].hidden.contains_key(&t.id),
                    )
                })
                .collect();
            for (id, low_target) in ids {
                self.engine.memory_target(id, low_target)?;
            }
            if minimized {
                self.trim_idle(w_idx)?;
            }
        }
        self.windows[w_idx].chrome.resize()?;
        self.engine.resize_host(self.windows[w_idx].content_hwnd)?;
        Ok(())
    }
    fn open_native_surface_in(
        &mut self,
        w_idx: usize,
        active: TabId,
        target: NavigationTarget,
        title: &str,
    ) -> Result<()> {
        self.engine.navigate(active, target.clone())?;
        if self.windows[w_idx].content_fullscreen_tab == Some(active) {
            self.windows[w_idx].content_fullscreen_tab = None;
            self.sync_fullscreen(w_idx)?;
        }
        self.update_in(w_idx, active, Some(target), Some(title.into()))
    }
    fn refresh_history(&mut self) -> Result<()> {
        let _ = self.storage.flush(false);
        self.history = std::sync::Arc::new(
            self.storage
                .history_snapshot(MAX_HISTORY_SNAPSHOT)?
                .into_iter()
                .map(|h| {
                    let favicon_rgba_16x16 = self.lookup_cached_favicon_arc(&h.url);
                    HistoryViewItem {
                        title: h.title,
                        url: h.url,
                        visited_at_secs: h.visited_at_secs,
                        visit_count: h.visit_count,
                        favicon_rgba_16x16,
                    }
                })
                .collect(),
        );
        self.history_revision = self.history_revision.wrapping_add(1);
        self.most_visited_dirty = true;
        Ok(())
    }
    fn mutate_history(&mut self, f: impl FnOnce(&mut Vec<HistoryViewItem>)) {
        let mut next = (*self.history).clone();
        f(&mut next);
        self.history = std::sync::Arc::new(next);
        self.history_revision = self.history_revision.wrapping_add(1);
        self.most_visited_dirty = true;
    }
    fn open_url_tab_in(
        &mut self,
        w_idx: usize,
        active: TabId,
        raw_url: &str,
        profile: ProfileMode,
        background: bool,
    ) -> Result<()> {
        let target = self.omnibox.query(raw_url, 0)?.primary_target;
        let title = match &target {
            NavigationTarget::Url(u) => u.clone(),
            _ => raw_url.to_owned(),
        };
        let host_hwnd = self.windows[w_idx].content_hwnd;
        let id = self.engine.create_tab_in_host(
            host_hwnd,
            CreateTabRequest {
                profile,
                initial_target: target.clone(),
                pinned: false,
            },
        )?;
        if !target.is_native_surface() {
            self.windows[w_idx].loading.insert(id);
        }
        let open_import_page = !background && target == NavigationTarget::NativeImportPasswords;
        self.windows[w_idx]
            .tabs
            .open_tab(id, profile, target, title, false)?;
        if background {
            let _ = self.windows[w_idx].tabs.activate_tab(active);
        }
        self.sync_visibility(w_idx)?;
        if open_import_page {
            self.ensure_import_state_loaded();
            self.mount_import_page_if_needed(id)?;
        }
        Ok(())
    }
    fn reopen_closed_tab_at_in(&mut self, w_idx: usize, stack_index: usize) -> Result<()> {
        if let Some(record) = self.windows[w_idx]
            .tabs
            .recently_closed()
            .get(stack_index)
            .cloned()
        {
            let target = record.target.clone();
            let host_hwnd = self.windows[w_idx].content_hwnd;
            let id = self.engine.create_tab_in_host(
                host_hwnd,
                CreateTabRequest {
                    profile: ProfileMode::Normal,
                    initial_target: record.target,
                    pinned: record.pinned,
                },
            )?;
            self.windows[w_idx]
                .tabs
                .reopen_closed_tab_at(stack_index, id)?;
            self.sync_visibility(w_idx)?;
            if target == NavigationTarget::NativeHistory {
                let _ = self.refresh_history();
            } else if target == NavigationTarget::NativeImportPasswords {
                self.ensure_import_state_loaded();
                self.mount_import_page_if_needed(id)?;
            }
        }
        Ok(())
    }
    fn bookmark_url(&mut self, title: String, url: String) -> Result<()> {
        if url.trim().is_empty() || self.bookmarks.iter().any(|b| b.url == url) {
            return Ok(());
        }
        let record = BookmarkRecord {
            id: 0,
            title: if title.trim().is_empty() {
                url.clone()
            } else {
                title
            },
            url,
            folder: String::new(),
            created_at_secs: timestamp(),
        };
        self.storage.enqueue_write(StorageWriteOp::UpsertBookmark {
            record: record.clone(),
            tags: String::new(),
        })?;
        self.bookmarks.push(record);
        self.schedule_missing_favicons();
        Ok(())
    }
    fn open_history_tab_in(&mut self, w_idx: usize, active: TabId) -> Result<()> {
        self.refresh_history()?;
        if let Some(existing_id) = self.windows[w_idx]
            .tabs
            .tabs()
            .iter()
            .find(|t| t.target == NavigationTarget::NativeHistory)
            .map(|t| t.id)
        {
            self.windows[w_idx].tabs.activate_tab(existing_id)?;
            self.sync_visibility(w_idx)?;
        } else {
            self.open_new_surface_tab_in(
                w_idx,
                active,
                NavigationTarget::NativeHistory,
                "History",
            )?;
        }
        self.windows[w_idx].focus_history_search_next = true;
        Ok(())
    }
    /// Opens a native surface in a new tab (or focuses an existing one) without replacing the current tab.
    fn open_new_surface_tab_in(
        &mut self,
        w_idx: usize,
        active: TabId,
        target: NavigationTarget,
        title: &str,
    ) -> Result<()> {
        if let Some(existing_id) = self.windows[w_idx]
            .tabs
            .tabs()
            .iter()
            .find(|t| t.target == target)
            .map(|t| t.id)
        {
            self.windows[w_idx].tabs.activate_tab(existing_id)?;
            return self.sync_visibility(w_idx);
        }
        let profile = self.windows[w_idx]
            .tabs
            .get_tab(active)
            .map_or(ProfileMode::Normal, |t| t.profile);
        let host_hwnd = self.windows[w_idx].content_hwnd;
        let id = self.engine.create_tab_in_host(
            host_hwnd,
            CreateTabRequest {
                profile,
                initial_target: target.clone(),
                pinned: false,
            },
        )?;
        self.windows[w_idx]
            .tabs
            .open_tab(id, profile, target, title, false)?;
        self.sync_visibility(w_idx)
    }
    fn refresh_detected_browsers(&mut self) {
        self.detected_browsers = browser_import::detect_installed_browsers();
        self.browsers_scanned = true;
        self.selected_browser_index = self
            .detected_browsers
            .iter()
            .position(|b| b.item.detected_logins_hint.is_some_and(|n| n > 0))
            .or_else(|| self.detected_browsers.iter().position(|b| b.item.has_data))
            .or_else(|| (!self.detected_browsers.is_empty()).then_some(0));
    }
    fn refresh_saved_passwords(&mut self) -> Result<()> {
        let _ = self.storage.flush(false);
        self.saved_passwords = self
            .storage
            .list_passwords()?
            .into_iter()
            .map(|p| SavedPasswordViewItem {
                id: p.id,
                origin_url: p.origin_url,
                username: p.username,
                password: p.password,
                source_browser: p.source_browser,
            })
            .collect();
        Ok(())
    }
    fn ensure_import_state_loaded(&mut self) {
        if !self.browsers_scanned {
            self.refresh_detected_browsers();
        }
        let _ = self.refresh_saved_passwords();
    }
    fn import_state_json_for_tab(&self, tab_id: TabId, unlocked_row_id: Option<i64>) -> String {
        let browsers: Vec<_> = self
            .detected_browsers
            .iter()
            .map(|b| b.item.clone())
            .collect();
        let unlocked = self.unlocked_password_tabs.contains(&tab_id);
        let reveal = unlocked && self.revealed_password_tabs.contains(&tab_id);
        import_page::serialize_import_state_json(
            &browsers,
            self.selected_browser_index,
            self.import_feedback.as_ref(),
            &self.saved_passwords,
            reveal,
            unlocked,
            unlocked.then_some(unlocked_row_id).flatten(),
        )
    }
    fn mount_import_page_if_needed(&mut self, id: TabId) -> Result<()> {
        if !self.engine.is_internal_html_loaded(id) {
            let html = import_page::render_embedded_html();
            self.engine.load_internal_html(id, &html)?;
        }
        Ok(())
    }
    fn push_import_state_to_tab(&self, id: TabId) -> Result<()> {
        self.push_import_state_to_tab_with_reveal(id, None)
    }
    fn push_import_state_to_tab_with_reveal(
        &self,
        id: TabId,
        unlocked_row_id: Option<i64>,
    ) -> Result<()> {
        if self.engine.is_internal_html_loaded(id) {
            let json = self.import_state_json_for_tab(id, unlocked_row_id);
            self.engine.post_web_message_json(id, &json)?;
        }
        Ok(())
    }
    fn push_import_state_to_open_tabs(&self) {
        for win in &self.windows {
            for tab in win.tabs.tabs() {
                if tab.target == NavigationTarget::NativeImportPasswords
                    && self.engine.is_internal_html_loaded(tab.id)
                {
                    let json = self.import_state_json_for_tab(tab.id, None);
                    let _ = self.engine.post_web_message_json(tab.id, &json);
                }
            }
        }
    }
    fn ensure_tab_passwords_unlocked(&mut self, w_idx: usize, id: TabId) -> bool {
        if self.unlocked_password_tabs.contains(&id) {
            return true;
        }
        let owner_hwnd = self.windows[w_idx].chrome.window.parent_hwnd();
        if verify_windows_password(owner_hwnd) {
            self.unlocked_password_tabs.insert(id);
            true
        } else {
            false
        }
    }
    fn reload_active_tab_in(
        &mut self,
        w_idx: usize,
        active: TabId,
        mode: petal_core::ReloadMode,
    ) -> Result<()> {
        if self.windows[w_idx]
            .tabs
            .get_tab(active)
            .is_some_and(|t| t.target == NavigationTarget::NativeImportPasswords)
        {
            self.refresh_detected_browsers();
            self.refresh_saved_passwords()?;
            let was_loaded = self.engine.is_internal_html_loaded(active);
            self.mount_import_page_if_needed(active)?;
            if was_loaded {
                self.push_import_state_to_open_tabs();
            }
        } else {
            self.engine.reload(active, mode)?;
        }
        Ok(())
    }
    fn handle_import_web_message(&mut self, w_idx: usize, id: TabId, raw_json: &str) -> Result<()> {
        let Some(action) = import_page::parse_web_message(raw_json) else {
            return Ok(());
        };
        match action {
            import_page::ImportWebAction::Ready => {
                self.ensure_import_state_loaded();
                self.push_import_state_to_tab(id)?;
            }
            import_page::ImportWebAction::RescanBrowsers => {
                self.refresh_detected_browsers();
                self.import_feedback = None;
                self.push_import_state_to_open_tabs();
            }
            import_page::ImportWebAction::SelectBrowser(idx) => {
                if idx < self.detected_browsers.len() {
                    self.selected_browser_index = Some(idx);
                }
                self.push_import_state_to_open_tabs();
            }
            import_page::ImportWebAction::ImportBrowser(idx) => {
                self.run_import_from_browser(idx)?;
                self.push_import_state_to_open_tabs();
            }
            import_page::ImportWebAction::ImportCsv => {
                self.run_import_from_csv(w_idx)?;
                self.push_import_state_to_open_tabs();
            }
            import_page::ImportWebAction::ExportCsv => {
                self.run_export_to_csv(w_idx)?;
                self.push_import_state_to_open_tabs();
            }
            import_page::ImportWebAction::UnlockPasswords { row_id } => {
                if self.ensure_tab_passwords_unlocked(w_idx, id) {
                    self.push_import_state_to_tab_with_reveal(id, row_id)?;
                } else {
                    self.push_import_state_to_tab(id)?;
                }
            }
            import_page::ImportWebAction::ToggleReveal => {
                if self.revealed_password_tabs.contains(&id) {
                    self.revealed_password_tabs.remove(&id);
                } else if self.ensure_tab_passwords_unlocked(w_idx, id) {
                    self.revealed_password_tabs.insert(id);
                }
                self.push_import_state_to_tab(id)?;
            }
            import_page::ImportWebAction::DeletePassword(pw_id) => {
                self.storage
                    .enqueue_write(StorageWriteOp::DeletePassword { id: pw_id })?;
                self.refresh_saved_passwords()?;
                self.push_import_state_to_open_tabs();
            }
            import_page::ImportWebAction::ClearAll => {
                self.storage.enqueue_write(StorageWriteOp::ClearPasswords)?;
                self.refresh_saved_passwords()?;
                self.import_feedback = Some(ImportFeedback {
                    tone: ImportStatusTone::Info,
                    title: "Saved logins cleared".to_owned(),
                    detail: "All imported passwords stored in Petal have been removed.".to_owned(),
                });
                self.push_import_state_to_open_tabs();
            }
        }
        Ok(())
    }
    fn open_import_passwords_tab_in(&mut self, w_idx: usize, active: TabId) -> Result<()> {
        self.refresh_detected_browsers();
        self.refresh_saved_passwords()?;
        let target_id = if let Some(existing_id) = self.windows[w_idx]
            .tabs
            .tabs()
            .iter()
            .find(|t| t.target == NavigationTarget::NativeImportPasswords)
            .map(|t| t.id)
        {
            self.windows[w_idx].tabs.activate_tab(existing_id)?;
            self.sync_visibility(w_idx)?;
            existing_id
        } else if self.windows[w_idx]
            .tabs
            .get_tab(active)
            .is_some_and(|t| t.target == NavigationTarget::NativeHome)
        {
            self.open_native_surface_in(
                w_idx,
                active,
                NavigationTarget::NativeImportPasswords,
                "Import Passwords",
            )?;
            active
        } else {
            let profile = self.windows[w_idx]
                .tabs
                .get_tab(active)
                .map_or(ProfileMode::Normal, |t| t.profile);
            let host_hwnd = self.windows[w_idx].content_hwnd;
            let id = self.engine.create_tab_in_host(
                host_hwnd,
                CreateTabRequest {
                    profile,
                    initial_target: NavigationTarget::NativeImportPasswords,
                    pinned: false,
                },
            )?;
            self.windows[w_idx].tabs.open_tab(
                id,
                profile,
                NavigationTarget::NativeImportPasswords,
                "Import Passwords",
                false,
            )?;
            self.sync_visibility(w_idx)?;
            id
        };
        let was_loaded = self.engine.is_internal_html_loaded(target_id);
        self.mount_import_page_if_needed(target_id)?;
        if was_loaded {
            self.push_import_state_to_tab(target_id)?;
        }
        Ok(())
    }
    fn run_import_from_browser(&mut self, idx: usize) -> Result<()> {
        let Some(profile) = self.detected_browsers.get(idx).cloned() else {
            return Ok(());
        };
        self.selected_browser_index = Some(idx);
        let outcome = browser_import::import_from_detected_browser(&profile, timestamp());
        if !outcome.records.is_empty() {
            let _ = self.storage.import_passwords(outcome.records)?;
            self.refresh_saved_passwords()?;
        }
        self.import_feedback = Some(outcome.feedback);
        Ok(())
    }
    fn run_import_from_csv(&mut self, w_idx: usize) -> Result<()> {
        let owner_hwnd = self.windows[w_idx].chrome.window.parent_hwnd();
        let Some(path) = pick_password_csv_file(owner_hwnd) else {
            return Ok(());
        };
        let outcome = browser_import::import_from_csv_file(&path, timestamp());
        if !outcome.records.is_empty() {
            let _ = self.storage.import_passwords(outcome.records)?;
            self.refresh_saved_passwords()?;
        }
        self.import_feedback = Some(outcome.feedback);
        Ok(())
    }
    fn run_export_to_csv(&mut self, w_idx: usize) -> Result<()> {
        self.refresh_saved_passwords()?;
        if self.saved_passwords.is_empty() {
            self.import_feedback = Some(ImportFeedback {
                tone: ImportStatusTone::Info,
                title: "No saved passwords to export".to_owned(),
                detail: "Import a CSV file first so you have logins in Petal to export.".to_owned(),
            });
            return Ok(());
        }
        let owner_hwnd = self.windows[w_idx].chrome.window.parent_hwnd();
        let Some(path) = pick_password_csv_save_file(owner_hwnd) else {
            return Ok(());
        };
        let csv = import_page::format_passwords_csv(&self.saved_passwords);
        match std::fs::write(&path, csv.as_bytes()) {
            Ok(()) => {
                let count = self.saved_passwords.len();
                let filename = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("petal-passwords.csv");
                self.import_feedback = Some(ImportFeedback {
                    tone: ImportStatusTone::Success,
                    title: format!("Exported {count} login(s) to {filename}"),
                    detail: "Keep this CSV file in a safe place and delete it once you no longer need it.".to_owned(),
                });
            }
            Err(err) => {
                self.import_feedback = Some(ImportFeedback {
                    tone: ImportStatusTone::Error,
                    title: "Could not export passwords to CSV".to_owned(),
                    detail: err.to_string(),
                });
            }
        }
        Ok(())
    }
    fn toggle_fullscreen_in(&mut self, w_idx: usize) -> Result<()> {
        if self.windows[w_idx].is_fullscreen() {
            self.windows[w_idx].user_fullscreen = false;
            if let Some(fs_tab) = self.windows[w_idx].content_fullscreen_tab.take() {
                let _ = self.engine.exit_fullscreen(fs_tab);
            }
        } else {
            self.windows[w_idx].user_fullscreen = true;
        }
        self.sync_fullscreen(w_idx)
    }
    #[allow(clippy::too_many_lines)]
    fn command_in(&mut self, w_idx: usize, cmd: UiCommand) -> Result<WindowStep> {
        let active = self.windows[w_idx]
            .tabs
            .active_tab()
            .ok_or("No active tab")?
            .id;
        let mut next_idx = w_idx;
        match cmd {
            UiCommand::ToggleShields => self.toggle_shields_in(w_idx, active)?,
            UiCommand::ReclaimIdle => self.reclaim(w_idx)?,
            UiCommand::ToggleKeepActive(id) => {
                if !self.windows[w_idx].keep.remove(&id) {
                    self.windows[w_idx].keep.insert(id);
                }
            }
            UiCommand::CloseWindow => {
                return Ok(if self.windows.len() <= 1 {
                    WindowStep::ExitApp
                } else {
                    WindowStep::CloseCurrent
                });
            }
            UiCommand::MergeWindows => {
                next_idx = self.merge_all_windows_into(w_idx)?;
            }
            UiCommand::MergeWindow(pick_idx) => {
                if let Some(source_idx) = self.other_window_index(w_idx, pick_idx) {
                    next_idx = self.merge_window_into(w_idx, source_idx)?;
                }
            }
            UiCommand::Resize => self.resize_in(w_idx)?,
            UiCommand::NewTab => self.new_tab_in(w_idx, ProfileMode::Normal)?,
            UiCommand::NewPrivateTab => self.new_tab_in(w_idx, ProfileMode::Incognito)?,
            UiCommand::SelectTab(id) => self.select_tab_in(w_idx, id)?,
            UiCommand::ReorderTab { tab, index } => {
                self.windows[w_idx].tabs.reorder_tab(tab, index)?;
            }
            UiCommand::NextTab => {
                if let Some(id) = self.windows[w_idx].tabs.next_tab() {
                    self.select_tab_in(w_idx, id)?;
                }
            }
            UiCommand::CloseTab(id) => {
                if self.close_tab_in(w_idx, id)? {
                    return Ok(if self.windows.len() <= 1 {
                        WindowStep::ExitApp
                    } else {
                        WindowStep::CloseCurrent
                    });
                }
            }
            UiCommand::ReopenClosedTab => self.reopen_closed_tab_in(w_idx)?,
            UiCommand::FocusAddressBar => self.windows[w_idx].chrome.focus_address(),
            UiCommand::Navigate(input) => self.submit_address_in(w_idx, active, &input)?,
            UiCommand::GoBack => {
                self.engine.go_back(active)?;
            }
            UiCommand::GoForward => {
                self.engine.go_forward(active)?;
            }
            UiCommand::TogglePin(id) => {
                let pinned = self.windows[w_idx]
                    .tabs
                    .get_tab(id)
                    .is_some_and(|t| t.pinned);
                self.windows[w_idx].tabs.set_pinned(id, !pinned)?;
                if !pinned {
                    self.schedule_missing_favicons();
                }
            }
            UiCommand::ToggleMute(id) => self
                .engine
                .set_audio_muted(id, !self.engine.is_audio_muted(id)?)?,
            UiCommand::Reload(mode) => {
                let current = self.windows[w_idx].tabs.active_tab();
                if let Some(tab) =
                    current.filter(|tab| tab.target == NavigationTarget::NativeDownloads)
                {
                    if let Err(error) = self.downloads.refresh() {
                        self.downloads
                            .toast(tab.profile == ProfileMode::Incognito, error.to_string());
                    }
                } else {
                    self.reload_active_tab_in(w_idx, active, mode)?;
                }
            }
            UiCommand::Stop => {
                self.engine.stop(active)?;
                self.windows[w_idx].loading.remove(&active);
            }
            UiCommand::ZoomDelta(delta) => self
                .engine
                .set_zoom_level(active, self.engine.zoom_level(active)? + delta)?,
            UiCommand::ZoomReset => self.engine.set_zoom_level(active, 1.0)?,
            UiCommand::OpenFindInPage => {
                let win = &self.windows[w_idx];
                if win
                    .tabs
                    .active_tab()
                    .is_some_and(|tab| tab.target == NavigationTarget::NativeDownloads)
                {
                    win.chrome.focus_downloads_search();
                } else {
                    self.engine
                        .find_in_page(active, "", FindInPageOptions::default())?;
                }
            }
            UiCommand::Print => {
                let is_web = self.windows[w_idx]
                    .tabs
                    .active_tab()
                    .is_some_and(|tab| matches!(tab.target, NavigationTarget::Url(_)));
                if is_web {
                    let _ = self.engine.print_to_pdf(active, PrintToPdfOptions::default())?;
                }
            }
            UiCommand::ExportPdf => {
                let title = self.windows[w_idx]
                    .tabs
                    .active_tab()
                    .map(|tab| tab.title.clone())
                    .unwrap_or_else(|| "page".to_owned());
                let sanitized: String = title
                    .chars()
                    .map(|ch| match ch {
                        '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
                        c if c.is_control() => '_',
                        c => c,
                    })
                    .collect();
                let stem = sanitized.trim().trim_matches('.');
                let filename = if stem.is_empty() {
                    "page.pdf".to_owned()
                } else {
                    format!("{stem}.pdf")
                };
                let pdf_bytes = self
                    .engine
                    .print_to_pdf(active, PrintToPdfOptions::default())?;
                let dest = self.downloads_dir().join(filename);
                std::fs::write(&dest, &pdf_bytes)?;
            }
            UiCommand::ToggleDevTools => {
                self.engine.toggle_devtools(active)?;
            }
            UiCommand::FocusWebContent { tab, reverse } => {
                self.engine.focus_web_content(tab, reverse)?;
            }
            UiCommand::ToggleBookmarksBar => {
                let show = !self.windows[w_idx].show_bookmarks_bar;
                self.windows[w_idx].show_bookmarks_bar = show;
                self.render_window(w_idx)?;
                self.engine.resize_host(self.windows[w_idx].content_hwnd)?;
            }
            UiCommand::ToggleFullscreen => self.toggle_fullscreen_in(w_idx)?,
            UiCommand::ToggleBookmark => self.toggle_bookmark_in(w_idx, active)?,
            other => self.handle_surface_command_in(w_idx, active, other)?,
        }
        Ok(WindowStep::Continue(next_idx))
    }
    fn select_tab_in(&mut self, w_idx: usize, id: TabId) -> Result<()> {
        self.windows[w_idx].tabs.activate_tab(id)?;
        self.sync_visibility(w_idx)?;
        if self.windows[w_idx]
            .tabs
            .get_tab(id)
            .is_some_and(|t| t.target == NavigationTarget::NativeHistory)
        {
            let _ = self.refresh_history();
        } else if self.windows[w_idx]
            .tabs
            .get_tab(id)
            .is_some_and(|t| t.target == NavigationTarget::NativeImportPasswords)
        {
            self.ensure_import_state_loaded();
            let was_loaded = self.engine.is_internal_html_loaded(id);
            self.mount_import_page_if_needed(id)?;
            if was_loaded {
                self.push_import_state_to_tab(id)?;
            }
        }
        Ok(())
    }
    fn reopen_closed_tab_in(&mut self, w_idx: usize) -> Result<()> {
        if let Some(record) = self.windows[w_idx].tabs.recently_closed().last().cloned() {
            let target = record.target.clone();
            let host_hwnd = self.windows[w_idx].content_hwnd;
            let id = self.engine.create_tab_in_host(
                host_hwnd,
                CreateTabRequest {
                    profile: ProfileMode::Normal,
                    initial_target: record.target,
                    pinned: record.pinned,
                },
            )?;
            self.windows[w_idx].tabs.reopen_last_closed_tab(id)?;
            self.sync_visibility(w_idx)?;
            if target == NavigationTarget::NativeHistory {
                let _ = self.refresh_history();
            } else if target == NavigationTarget::NativeImportPasswords {
                self.ensure_import_state_loaded();
                self.mount_import_page_if_needed(id)?;
            }
        }
        Ok(())
    }
    #[allow(clippy::too_many_lines)]
    fn handle_surface_command_in(
        &mut self,
        w_idx: usize,
        active: TabId,
        cmd: UiCommand,
    ) -> Result<()> {
        match cmd {
            UiCommand::OpenBookmarks => {
                self.open_native_surface_in(
                    w_idx,
                    active,
                    NavigationTarget::NativeBookmarks,
                    "Bookmarks",
                )?;
            }
            UiCommand::OpenDownloads => {
                self.open_new_surface_tab_in(
                    w_idx,
                    active,
                    NavigationTarget::NativeDownloads,
                    "Downloads",
                )?;
            }
            UiCommand::OpenHistory => self.open_history_tab_in(w_idx, active)?,
            UiCommand::OpenImportPasswords => self.open_import_passwords_tab_in(w_idx, active)?,
            UiCommand::RefreshDetectedBrowsers => {
                self.refresh_detected_browsers();
                self.import_feedback = Some(ImportFeedback {
                    tone: ImportStatusTone::Info,
                    title: format!(
                        "Scan complete: {} browser profile(s) found",
                        self.detected_browsers.len()
                    ),
                    detail: "Pick any browser card below to import your saved logins.".to_owned(),
                });
            }
            UiCommand::SelectImportBrowser(idx) => {
                if idx < self.detected_browsers.len() {
                    self.selected_browser_index = Some(idx);
                }
            }
            UiCommand::ImportPasswordsFromBrowser(idx) => {
                self.run_import_from_browser(idx)?;
            }
            UiCommand::ImportPasswordsFromCsv => {
                self.run_import_from_csv(w_idx)?;
            }
            UiCommand::DeleteSavedPassword(id) => {
                self.storage
                    .enqueue_write(StorageWriteOp::DeletePassword { id })?;
                self.refresh_saved_passwords()?;
            }
            UiCommand::ClearSavedPasswords => {
                self.storage.enqueue_write(StorageWriteOp::ClearPasswords)?;
                self.refresh_saved_passwords()?;
                self.import_feedback = Some(ImportFeedback {
                    tone: ImportStatusTone::Info,
                    title: "Saved logins cleared".to_owned(),
                    detail: "All imported passwords stored in Petal have been removed.".to_owned(),
                });
            }
            UiCommand::ToggleShowPasswords => {
                if self.revealed_password_tabs.contains(&active) {
                    self.revealed_password_tabs.remove(&active);
                } else if self.ensure_tab_passwords_unlocked(w_idx, active) {
                    self.revealed_password_tabs.insert(active);
                }
                if self.engine.is_internal_html_loaded(active) {
                    self.push_import_state_to_tab(active)?;
                }
            }
            UiCommand::SaveCapturedPassword {
                origin_url,
                username,
                password,
            } => {
                self.save_captured_password_in(w_idx, origin_url, username, password)?;
            }
            UiCommand::DismissPasswordPrompt => {
                self.windows[w_idx].password_prompt = None;
            }
            UiCommand::SearchHistory(query) => {
                // Filtering runs instantaneously in memory on the cached snapshot; zero blocking disk I/O.
                self.history_query = query;
            }
            UiCommand::DeleteHistoryEntry(url) => {
                self.mutate_history(|list| list.retain(|item| item.url != url));
                self.storage
                    .enqueue_write(StorageWriteOp::DeleteHistoryUrl { url })?;
            }
            UiCommand::DeleteHistoryUrls(urls) => {
                let doomed: BTreeSet<&str> = urls.iter().map(String::as_str).collect();
                self.mutate_history(|list| list.retain(|item| !doomed.contains(item.url.as_str())));
                self.storage
                    .enqueue_write(StorageWriteOp::DeleteHistoryUrls { urls })?;
            }
            UiCommand::DeleteHistorySince(start_secs) => {
                self.mutate_history(|list| list.retain(|item| item.visited_at_secs < start_secs));
                self.storage
                    .enqueue_write(StorageWriteOp::DeleteHistoryRange {
                        start_secs,
                        end_secs: i64::MAX,
                    })?;
            }
            UiCommand::ForgetHistorySite(host) => {
                self.mutate_history(|list| {
                    list.retain(|item| petal_core::site_key_from_url(&item.url) != host);
                });
                self.storage
                    .enqueue_write(StorageWriteOp::DeleteHistoryHost { host })?;
            }
            UiCommand::RestoreHistoryEntries(entries) => {
                let rows: Vec<HistoryRow> = entries
                    .iter()
                    .map(|e| HistoryRow {
                        url: e.url.clone(),
                        title: e.title.clone(),
                        visit_count: e.visit_count,
                        visited_at_secs: e.visited_at_secs,
                    })
                    .collect();
                let restored: Vec<HistoryViewItem> = entries
                    .into_iter()
                    .map(|e| {
                        let favicon_rgba_16x16 = self.lookup_cached_favicon_arc(&e.url);
                        HistoryViewItem {
                            title: e.title,
                            url: e.url,
                            visited_at_secs: e.visited_at_secs,
                            visit_count: e.visit_count,
                            favicon_rgba_16x16,
                        }
                    })
                    .collect();
                self.mutate_history(|list| {
                    let incoming: BTreeSet<&str> =
                        restored.iter().map(|r| r.url.as_str()).collect();
                    list.retain(|item| !incoming.contains(item.url.as_str()));
                    list.extend(restored);
                    list.sort_by_key(|b| std::cmp::Reverse(b.visited_at_secs));
                });
                self.storage
                    .enqueue_write(StorageWriteOp::RestoreHistory(rows))?;
            }
            UiCommand::ClearHistory => {
                self.mutate_history(Vec::clear);
                self.storage.enqueue_write(StorageWriteOp::ClearHistory)?;
            }
            UiCommand::OpenUrlInNewTab { url, background } => {
                self.open_url_tab_in(w_idx, active, &url, ProfileMode::Normal, background)?;
            }
            UiCommand::OpenUrlInIncognito(url) | UiCommand::OpenUrlInPrivateTab(url) => {
                self.open_url_tab_in(w_idx, active, &url, ProfileMode::Incognito, false)?;
            }
            UiCommand::HomeSearchInputChanged { query } => {
                self.update_home_search_predictions_in(w_idx, &query);
            }
            UiCommand::AddSpeedDialTile { title, url } => {
                if let Ok(idx) = self.ntp.add_shortcut(&title, &url) {
                    let added_url = self.ntp.shortcuts[idx].url.clone();
                    persist_ntp_shortcuts(&self.storage, &self.ntp);
                    self.most_visited_dirty = true;
                    self.enqueue_favicon_if_missing(&added_url);
                }
            }
            UiCommand::EditSpeedDialTile { index, title, url } => {
                if self.ntp.edit_shortcut(index, &title, &url).is_ok() {
                    let edited_url = self.ntp.shortcuts[index].url.clone();
                    persist_ntp_shortcuts(&self.storage, &self.ntp);
                    self.most_visited_dirty = true;
                    self.enqueue_favicon_if_missing(&edited_url);
                }
            }
            UiCommand::MoveSpeedDialTile { from, to } => {
                if self.ntp.move_shortcut(from, to) {
                    persist_ntp_shortcuts(&self.storage, &self.ntp);
                }
            }
            UiCommand::RemoveSpeedDialTile(index) => {
                if self.ntp.remove_shortcut(index).is_some() {
                    persist_ntp_shortcuts(&self.storage, &self.ntp);
                    self.most_visited_dirty = true;
                }
            }
            UiCommand::UndoRemoveSpeedDialTile => {
                if self.ntp.undo_last_removal().is_some() {
                    persist_ntp_shortcuts(&self.storage, &self.ntp);
                    self.most_visited_dirty = true;
                }
            }
            UiCommand::DismissUndoToast => {
                self.ntp.last_removed = None;
            }
            UiCommand::PinMostVisitedSite { title, url } => {
                if let Ok(idx) = self.ntp.pin_suggested(&title, &url) {
                    let added_url = self.ntp.shortcuts[idx].url.clone();
                    persist_ntp_shortcuts(&self.storage, &self.ntp);
                    self.most_visited_dirty = true;
                    self.enqueue_favicon_if_missing(&added_url);
                }
            }
            UiCommand::DismissMostVisitedSite(host) => {
                if self.ntp.dismiss_suggested(&host) {
                    persist_ntp_dismissed(&self.storage, &self.ntp);
                    self.most_visited_dirty = true;
                }
            }
            UiCommand::UpdateNewTabPrefs(prefs) => {
                self.apply_ntp_prefs(prefs);
            }
            UiCommand::PickNewTabWallpaper => {
                let owner_hwnd = self.windows[w_idx].chrome.window.parent_hwnd();
                if let Some(path_buf) = pick_wallpaper_image_file(owner_hwnd) {
                    let mut prefs = self.ntp.prefs.clone();
                    prefs.background = NewTabBackground::CustomImage {
                        path: path_buf.to_string_lossy().into_owned(),
                    };
                    self.apply_ntp_prefs(prefs);
                }
            }
            UiCommand::CopyToClipboard(text) => {
                let _ = copy_text_to_clipboard(&text);
            }
            UiCommand::BookmarkUrl { title, url } => {
                self.bookmark_url(title, url)?;
            }
            UiCommand::RemoveBookmark(url) => self.remove_bookmark(&url)?,
            UiCommand::ReopenClosedTabAt(stack_index) => {
                self.reopen_closed_tab_at_in(w_idx, stack_index)?;
            }
            command @ (UiCommand::OpenDownload(_)
            | UiCommand::DownloadAction(..)
            | UiCommand::OpenDownloadsFolder
            | UiCommand::ClearDownloads(_)
            | UiCommand::UndoDownloads
            | UiCommand::RefreshDownloads) => {
                let win = &self.windows[w_idx];
                let private = win
                    .tabs
                    .active_tab()
                    .is_some_and(|tab| tab.profile == ProfileMode::Incognito);
                self.downloads.command(
                    &self.storage,
                    &mut self.engine,
                    &win.chrome,
                    active,
                    private,
                    command,
                );
            }
            UiCommand::OmniboxInputChanged {
                query,
                allow_inline,
            } => self.update_omnibox_predictions_in(w_idx, &query, allow_inline),
            UiCommand::SelectOmniboxSuggestion(item) => {
                self.windows[w_idx].chrome.hide_omnibox_popup();
                if let Some(query) = item.search_query
                    && self.windows[w_idx]
                        .tabs
                        .get_tab(active)
                        .is_none_or(|t| t.profile == ProfileMode::Normal)
                {
                    let _ = self
                        .storage
                        .enqueue_write(StorageWriteOp::RecordSearchQuery {
                            query,
                            searched_at_secs: timestamp(),
                        });
                }
                let target = self.omnibox.query(&item.target_url, 0)?.primary_target;
                self.navigate_to_target_in(w_idx, active, target)?;
            }
            UiCommand::OpenExternalUrl(url) => self.open_external_url_in(w_idx, &url)?,
            UiCommand::NewWindow => {
                self.open_new_window(|browser, w_idx| browser.seed_initial_tabs(w_idx, &[]))?;
            }
            UiCommand::NewWindowWithUrls(urls) => {
                self.open_new_window(|browser, w_idx| browser.seed_initial_tabs(w_idx, &urls))?;
            }
            UiCommand::SetDefaultBrowser => {
                petal_ui::platform::win32::open_default_browser_settings()?;
            }
            _ => {}
        }
        Ok(())
    }
    fn submit_address_in(&mut self, w_idx: usize, active: TabId, input: &str) -> Result<()> {
        self.windows[w_idx].chrome.hide_omnibox_popup();
        let resolution = self.omnibox.query(input, 1)?;
        if resolution
            .suggestions
            .first()
            .is_some_and(|s| s.kind == OmniboxSuggestionKind::DefaultSearch)
            && self.windows[w_idx]
                .tabs
                .get_tab(active)
                .is_none_or(|t| t.profile == ProfileMode::Normal)
        {
            let _ = self
                .storage
                .enqueue_write(StorageWriteOp::RecordSearchQuery {
                    query: input.trim().to_owned(),
                    searched_at_secs: timestamp(),
                });
        }
        self.navigate_to_target_in(w_idx, active, resolution.primary_target)
    }
    fn navigate_to_target_in(
        &mut self,
        w_idx: usize,
        active: TabId,
        target: NavigationTarget,
    ) -> Result<()> {
        if target.is_native_surface() {
            self.engine.navigate(active, target.clone())?;
            self.windows[w_idx].loading.remove(&active);
            if self.windows[w_idx].content_fullscreen_tab == Some(active) {
                self.windows[w_idx].content_fullscreen_tab = None;
                self.sync_fullscreen(w_idx)?;
            }
            let is_import_page = target == NavigationTarget::NativeImportPasswords;
            let title = match target {
                NavigationTarget::NativeBookmarks => "Bookmarks",
                NavigationTarget::NativeDownloads => "Downloads",
                NavigationTarget::NativeHistory => {
                    let _ = self.refresh_history();
                    self.windows[w_idx].focus_history_search_next = true;
                    "History"
                }
                NavigationTarget::NativeImportPasswords => {
                    self.ensure_import_state_loaded();
                    "Import Passwords"
                }
                _ => "New tab",
            };
            self.update_in(w_idx, active, Some(target), Some(title.into()))?;
            if is_import_page {
                self.mount_import_page_if_needed(active)?;
            }
            return Ok(());
        }
        if !self.windows[w_idx]
            .tabs
            .get_tab(active)
            .is_some_and(|tab| tab.target.is_native_surface())
        {
            self.engine.navigate(active, target)?;
            return Ok(());
        }

        self.windows[w_idx].loading.insert(active);
        let result = self
            .render_window(w_idx)
            .and_then(|()| Ok(self.engine.navigate(active, target)?));
        if result.is_err() {
            self.windows[w_idx].loading.remove(&active);
        }
        result
    }
    fn update_omnibox_predictions_in(&mut self, w_idx: usize, raw_query: &str, allow_inline: bool) {
        let trimmed = raw_query.trim();
        if trimmed.is_empty() {
            self.windows[w_idx].chrome.hide_omnibox_popup();
            return;
        }
        let _ = self.storage.flush(false);
        let (items, inline_candidate, select_first) = self.build_omnibox_predictions(trimmed);
        let inline = allow_inline.then_some(inline_candidate).flatten();
        self.windows[w_idx].chrome.set_omnibox_predictions(
            raw_query,
            inline.as_deref(),
            items,
            select_first,
        );
    }
    fn build_omnibox_predictions(
        &self,
        trimmed: &str,
    ) -> (Vec<OmniboxPopupItem>, Option<String>, bool) {
        let lower = trimmed.to_ascii_lowercase();
        let (mut items, inline_site) = self.collect_site_predictions(trimmed, &lower);
        if let Some(row) = self.search_engine_prediction(trimmed) {
            items.push(row);
        }
        let inline_search = self.append_past_searches(trimmed, &lower, &mut items);
        let select_first = inline_site.is_some();
        (items, inline_site.or(inline_search), select_first)
    }
    fn collect_site_predictions(
        &self,
        trimmed: &str,
        lower: &str,
    ) -> (Vec<OmniboxPopupItem>, Option<String>) {
        let mut items = Vec::new();
        let mut inline_site: Option<String> = None;
        if let Ok(sites) = self.storage.suggest_sites(trimmed, 4) {
            for site in sites {
                if items.len() >= 3 {
                    break;
                }
                let host = clean_site_host(&site.url);
                if inline_site.is_none() {
                    inline_site = inline_url_candidate(trimmed, &site.url);
                }
                let primary = if site.title.trim().is_empty() {
                    host.clone()
                } else {
                    site.title.clone()
                };
                items.push(OmniboxPopupItem {
                    kind: OmniboxPopupKind::Site,
                    primary_text: primary,
                    secondary_text: host.clone(),
                    edit_text: host,
                    target_url: site.url,
                    search_query: None,
                });
            }
        }
        for bm in &self.bookmarks {
            if items.len() >= 3 {
                break;
            }
            if items.iter().any(|i| i.target_url == bm.url) {
                continue;
            }
            let host = clean_site_host(&bm.url);
            if host.contains(lower) || bm.title.to_ascii_lowercase().contains(lower) {
                if inline_site.is_none() {
                    inline_site = inline_url_candidate(trimmed, &bm.url);
                }
                items.push(OmniboxPopupItem {
                    kind: OmniboxPopupKind::Site,
                    primary_text: if bm.title.trim().is_empty() {
                        host.clone()
                    } else {
                        bm.title.clone()
                    },
                    secondary_text: host.clone(),
                    edit_text: host,
                    target_url: bm.url.clone(),
                    search_query: None,
                });
            }
        }
        (items, inline_site)
    }
    fn search_engine_prediction(&self, trimmed: &str) -> Option<OmniboxPopupItem> {
        let res = self.omnibox.query(trimmed, 1).ok()?;
        let suggestion = res.suggestions.into_iter().next()?;
        let is_default_search = matches!(suggestion.kind, OmniboxSuggestionKind::DefaultSearch);
        Some(OmniboxPopupItem {
            kind: OmniboxPopupKind::SearchEngine,
            primary_text: trimmed.to_owned(),
            secondary_text: match suggestion.kind {
                OmniboxSuggestionKind::DirectUrl => "Open URL".to_owned(),
                OmniboxSuggestionKind::BangSearch { name, .. } => name,
                _ => "Google Search".to_owned(),
            },
            edit_text: trimmed.to_owned(),
            target_url: suggestion.target_url,
            search_query: is_default_search.then(|| trimmed.to_owned()),
        })
    }
    fn append_past_searches(
        &self,
        trimmed: &str,
        lower: &str,
        items: &mut Vec<OmniboxPopupItem>,
    ) -> Option<String> {
        let mut inline_search = None;
        let Ok(searches) = self.storage.suggest_searches(trimmed, 6) else {
            return None;
        };
        for rec in searches {
            if items.len() >= 7 {
                break;
            }
            if rec.query.eq_ignore_ascii_case(trimmed) {
                continue;
            }
            if inline_search.is_none() && rec.query.to_ascii_lowercase().starts_with(lower) {
                inline_search = Some(rec.query.clone());
            }
            let resolved_url = self
                .omnibox
                .query(&rec.query, 0)
                .ok()
                .and_then(|r| match r.primary_target {
                    NavigationTarget::Url(u) => Some(u),
                    _ => None,
                })
                .unwrap_or_else(|| rec.query.clone());
            items.push(OmniboxPopupItem {
                kind: OmniboxPopupKind::PastSearch,
                primary_text: rec.query.clone(),
                secondary_text: String::new(),
                edit_text: rec.query.clone(),
                target_url: resolved_url,
                search_query: Some(rec.query),
            });
        }
        inline_search
    }

    fn close_tab_in(&mut self, w_idx: usize, id: TabId) -> Result<bool> {
        self.engine.destroy_tab(id)?;
        self.unlocked_password_tabs.remove(&id);
        self.revealed_password_tabs.remove(&id);
        let empty = {
            let win = &mut self.windows[w_idx];
            win.tabs.close_tab(id, timestamp())?;
            win.loading.remove(&id);
            win.icons.remove(&id);
            win.hidden.remove(&id);
            win.keep.remove(&id);
            win.scroll.remove(&id);
            win.restore_scroll.remove(&id);
            if win.content_fullscreen_tab == Some(id) {
                win.content_fullscreen_tab = None;
            }
            if win
                .password_prompt
                .as_ref()
                .is_some_and(|(tab_id, _)| *tab_id == id)
            {
                win.password_prompt = None;
            }
            win.tabs.tabs().is_empty()
        };
        if empty {
            return Ok(true);
        }
        self.sync_visibility(w_idx)?;
        self.sync_fullscreen(w_idx)?;
        Ok(false)
    }
    fn toggle_bookmark_in(&mut self, w_idx: usize, active: TabId) -> Result<()> {
        if let Some(tab) = self.windows[w_idx].tabs.get_tab(active)
            && let NavigationTarget::Url(url) = &tab.target
        {
            if self.bookmarks.iter().any(|b| b.url == *url) {
                let url = url.clone();
                return self.remove_bookmark(&url);
            }
            self.storage.enqueue_write(StorageWriteOp::UpsertBookmark {
                record: BookmarkRecord {
                    id: 0,
                    title: if tab.title.is_empty() {
                        url.clone()
                    } else {
                        tab.title.clone()
                    },
                    url: url.clone(),
                    folder: String::new(),
                    created_at_secs: timestamp(),
                },
                tags: String::new(),
            })?;
            let _ = self.storage.flush(false);
            self.bookmarks = self.storage.list_bookmarks().unwrap_or_default();
            self.schedule_missing_favicons();
        }
        Ok(())
    }
    fn remove_bookmark(&mut self, url: &str) -> Result<()> {
        self.storage.enqueue_write(StorageWriteOp::DeleteBookmark {
            url: url.to_owned(),
        })?;
        self.bookmarks.retain(|bookmark| bookmark.url != url);
        Ok(())
    }
    fn update_in(
        &mut self,
        w_idx: usize,
        id: TabId,
        target: Option<NavigationTarget>,
        title: Option<String>,
    ) -> Result<()> {
        let Some(tab) = self.windows[w_idx].tabs.get_tab(id) else {
            return Ok(());
        };
        let target = target.unwrap_or_else(|| tab.target.clone());
        let title = title.unwrap_or_else(|| tab.title.clone());
        let target_changed = target != tab.target;
        let mut history = tab.history.clone();
        if target_changed {
            history.entries.truncate(history.current_index + 1);
            history.entries.push(HistoryEntry {
                target: target.clone(),
                title: title.clone(),
                scroll_y_px: 0,
            });
            history.current_index = history.entries.len() - 1;
        } else if let Some(entry) = history.entries.get_mut(history.current_index) {
            entry.title.clone_from(&title);
        }
        if target_changed {
            self.windows[w_idx].icons.remove(&id);
        }
        self.windows[w_idx]
            .tabs
            .update_tab_navigation(id, target, title, history)?;
        Ok(())
    }
    fn save_captured_password_in(
        &mut self,
        w_idx: usize,
        origin_url: String,
        username: String,
        password: String,
    ) -> Result<()> {
        let prompt_tab = self.windows[w_idx].password_prompt.take().map(|(id, _)| id);
        let is_normal = prompt_tab
            .and_then(|id| self.windows[w_idx].tabs.get_tab(id))
            .is_some_and(|t| t.profile == ProfileMode::Normal);
        if !is_normal || password.is_empty() || !autofill_match::is_http_or_https(&origin_url) {
            return Ok(());
        }
        self.storage
            .enqueue_write(StorageWriteOp::UpsertPassword(PasswordRecord {
                id: 0,
                origin_url,
                username,
                password,
                source_browser: "Petal".to_owned(),
                created_at_secs: timestamp(),
            }))?;
        self.refresh_saved_passwords()?;
        self.push_import_state_to_open_tabs();
        Ok(())
    }
    fn handle_credential_query(&self, id: TabId, origin_url: &str) {
        let matches = autofill_match::matching_credentials(&self.saved_passwords, origin_url);
        let json = autofill_match::serialize_matches_json(&matches);
        let _ = self.engine.post_autofill_message(id, origin_url, &json);
    }
    fn handle_credential_fill_request(&self, id: TabId, origin_url: &str, credential_id: i64) {
        let matches = autofill_match::matching_credentials(&self.saved_passwords, origin_url);
        if let Some(item) = matches.into_iter().find(|item| item.id == credential_id) {
            let json = autofill_match::serialize_fill_json(&item.username, &item.password);
            let _ = self.engine.post_autofill_message(id, origin_url, &json);
        }
    }
    fn handle_credential_submitted(
        &mut self,
        id: TabId,
        origin_url: &str,
        username: String,
        password: String,
    ) {
        let Some(w_idx) = self.window_index_for_tab(id) else {
            return;
        };
        if self.windows[w_idx]
            .tabs
            .get_tab(id)
            .is_none_or(|t| t.profile != ProfileMode::Normal)
            || password.is_empty()
            || !autofill_match::is_http_or_https(origin_url)
        {
            return;
        }
        if autofill_match::has_exact_credential(
            &self.saved_passwords,
            origin_url,
            &username,
            &password,
        ) {
            if self.windows[w_idx]
                .password_prompt
                .as_ref()
                .is_some_and(|(tab_id, _)| *tab_id == id)
            {
                self.windows[w_idx].password_prompt = None;
            }
            return;
        }
        let existing_origin =
            autofill_match::matching_credentials(&self.saved_passwords, origin_url)
                .into_iter()
                .find(|item| item.username == username)
                .map(|item| item.origin_url.clone());
        let is_update = existing_origin.is_some();
        let canonical_origin =
            existing_origin.unwrap_or_else(|| autofill_match::origin_root_url(origin_url));
        let host_label = autofill_match::normalized_credential_host(&canonical_origin);
        self.windows[w_idx].password_prompt = Some((
            id,
            PasswordPromptModel {
                origin_url: canonical_origin,
                host_label,
                username,
                password,
                is_update,
            },
        ));
    }
    fn handle_web_message_event(&mut self, id: TabId, raw_json: &str) -> Result<()> {
        if let Some(w_idx) = self.window_index_for_tab(id)
            && self.windows[w_idx]
                .tabs
                .get_tab(id)
                .is_some_and(|t| t.target == NavigationTarget::NativeImportPasswords)
        {
            self.handle_import_web_message(w_idx, id, raw_json)?;
        }
        Ok(())
    }
    fn handle_finished_event(&mut self, id: TabId, success: bool) -> Result<()> {
        let Some(w_idx) = self.window_index_for_tab(id) else {
            return Ok(());
        };
        self.windows[w_idx].loading.remove(&id);
        if let Some(y) = self.windows[w_idx]
            .restore_scroll
            .remove(&id)
            .filter(|_| success)
        {
            self.engine.restore_scroll(id, y)?;
        }
        if let Some(tab) = self.windows[w_idx]
            .tabs
            .get_tab(id)
            .filter(|t| success && t.profile == ProfileMode::Normal)
        {
            let NavigationTarget::Url(url) = &tab.target else {
                return Ok(());
            };
            self.storage
                .enqueue_write(StorageWriteOp::RecordVisit(HistoryRecord {
                    url: url.clone(),
                    title: tab.title.clone(),
                    visited_at_secs: timestamp(),
                }))?;
            self.most_visited_dirty = true;
        }
        Ok(())
    }
    fn page_event(&mut self, event: PageEvent) -> Result<()> {
        match event {
            PageEvent::Source(id, url) => {
                if let Some(w_idx) = self.window_index_for_tab(id) {
                    self.update_in(w_idx, id, Some(NavigationTarget::Url(url)), None)?;
                }
            }
            PageEvent::Title(id, title) => {
                if let Some(w_idx) = self.window_index_for_tab(id) {
                    self.update_in(w_idx, id, None, Some(title))?;
                }
            }
            PageEvent::Loading(id) => {
                if let Some(w_idx) = self.window_index_for_tab(id) {
                    self.windows[w_idx].loading.insert(id);
                }
            }
            PageEvent::Finished(id, success) => self.handle_finished_event(id, success)?,
            PageEvent::History(_) | PageEvent::AudioPlaying(_, _) | PageEvent::AudioMuted(_, _) => {
            }
            PageEvent::Fullscreen(id, fullscreen) => {
                if let Some(w_idx) = self.window_index_for_tab(id) {
                    if fullscreen {
                        if self.windows[w_idx].tabs.active_tab_id() == Some(id) {
                            self.windows[w_idx].content_fullscreen_tab = Some(id);
                        }
                    } else if self.windows[w_idx].content_fullscreen_tab == Some(id) {
                        self.windows[w_idx].content_fullscreen_tab = None;
                    }
                    self.sync_fullscreen(w_idx)?;
                }
            }
            PageEvent::Download(notice) => {
                self.downloads.notice(&self.storage, notice);
            }
            PageEvent::WebMessage(id, raw_json) => self.handle_web_message_event(id, &raw_json)?,
            PageEvent::CredentialQuery { tab, origin_url } => {
                self.handle_credential_query(tab, &origin_url);
            }
            PageEvent::CredentialFillRequest {
                tab,
                origin_url,
                credential_id,
            } => {
                self.handle_credential_fill_request(tab, &origin_url, credential_id);
            }
            PageEvent::CredentialSubmitted {
                tab,
                origin_url,
                username,
                password,
            } => {
                self.handle_credential_submitted(tab, &origin_url, username, password);
            }
            PageEvent::SwipeNavigate { tab, forward } => {
                self.engine.mark_swipe_entrance(tab, forward);
                let navigated = if forward {
                    self.engine.go_forward(tab)?
                } else {
                    self.engine.go_back(tab)?
                };
                if !navigated {
                    self.engine.clear_swipe_entrance(tab);
                } else if let Some(w_idx) = self.window_index_for_tab(tab) {
                    self.windows[w_idx].chrome.window.trigger_nav_pulse(forward);
                }
            }
            PageEvent::OpenUrlInNewTab { tab, url } => {
                self.open_url_in_new_tab(tab, &url)?;
            }
            PageEvent::OpenPopup { tab, request } => {
                if let Err(err) = self.open_popup_tab(tab, request) {
                    eprintln!("petal-browser: could not open site popup: {err}");
                }
            }
            PageEvent::ClosePopup { tab, opener } => self.close_popup_tab(tab, opener)?,
            PageEvent::OpenImageInNewWindow { tab, url } => {
                self.open_image_in_new_window(tab, &url)?;
            }
            PageEvent::Favicon(id, source, icon) => self.handle_page_favicon(id, &source, icon),
        }
        Ok(())
    }
    fn handle_page_favicon(&mut self, id: TabId, source: &str, icon: Option<Box<[u8; 1024]>>) {
        let Some(w_idx) = self.window_index_for_tab(id) else {
            return;
        };
        let win = &mut self.windows[w_idx];
        let Some(tab) = win.tabs.get_tab(id) else {
            return;
        };
        let NavigationTarget::Url(url) = &tab.target else {
            return;
        };
        // An asynchronous favicon can arrive after a new document has taken over the tab.
        if url.split('#').next() != source.split('#').next() {
            return;
        }
        if let Some(pixels) = icon {
            if tab.profile == ProfileMode::Normal {
                let url = url.clone();
                win.icons.insert(id, pixels.clone());
                self.record_favicon_for_url(&url, &pixels);
            } else {
                win.icons.insert(id, pixels);
            }
        } else {
            win.icons.remove(&id);
        }
    }
    fn render_all(&mut self) -> Result<()> {
        for w_idx in 0..self.windows.len() {
            self.render_window(w_idx)?;
        }
        Ok(())
    }
    #[allow(clippy::too_many_lines)]
    fn render_window(&mut self, w_idx: usize) -> Result<()> {
        let win = &mut self.windows[w_idx];
        let downloads_tab = win
            .tabs
            .active_tab()
            .and_then(|tab| (tab.target == NavigationTarget::NativeDownloads).then_some(tab.id));
        if downloads_tab.is_some()
            && win.last_downloads_tab != downloads_tab
            && let Err(error) = self.downloads.refresh()
        {
            let private = win
                .tabs
                .active_tab()
                .is_some_and(|tab| tab.profile == ProfileMode::Incognito);
            self.downloads.toast(private, error.to_string());
        }
        win.last_downloads_tab = downloads_tab;
        if self.ntp.prefs.show_most_visited
            && self.most_visited_dirty
            && self.windows[w_idx]
                .tabs
                .active_tab()
                .is_some_and(|tab| tab.target == NavigationTarget::NativeHome)
        {
            self.recompute_most_visited();
        }
        let mergeable_windows = self.mergeable_windows_for(w_idx);
        let win = &self.windows[w_idx];
        let active = win.tabs.active_tab().ok_or("No active tab")?;
        let state = self
            .engine
            .tab_snapshot(active.id)
            .ok_or("Missing active tab")?;
        let address = match &active.target {
            NavigationTarget::NativeHome => "",
            NavigationTarget::NativeBookmarks => "petal://bookmarks",
            NavigationTarget::NativeDownloads => "petal://downloads",
            NavigationTarget::NativeHistory => "petal://history",
            NavigationTarget::NativeImportPasswords => "petal://import",
            NavigationTarget::Url(url) => url,
        };
        let tabs = win
            .tabs
            .tabs()
            .iter()
            .map(|t| TabStripItem {
                id: t.id,
                title: if t.profile == ProfileMode::Incognito {
                    format!("Private · {}", t.title)
                } else {
                    t.title.clone()
                },
                favicon_rgba_16x16: win.icons.get(&t.id).cloned().or_else(|| {
                    if t.profile == ProfileMode::Normal
                        && let NavigationTarget::Url(url) = &t.target
                    {
                        self.lookup_cached_favicon(url)
                    } else {
                        None
                    }
                }),
                group_id: None,
                is_pinned: t.pinned,
                is_active: t.id == active.id,
                is_loading: win.loading.contains(&t.id),
                lifecycle_state: self
                    .engine
                    .tab_snapshot(t.id)
                    .map_or(TabLifecycleState::Discarded, |s| s.lifecycle),
                audio_state: if self.engine.is_audio_muted(t.id).unwrap_or(false) {
                    AudioState::Muted
                } else if self.engine.is_audio_playing(t.id).unwrap_or(false) {
                    AudioState::Playing
                } else {
                    AudioState::Silent
                },
                is_keep_active: win.keep.contains(&t.id),
            })
            .collect();
        let monitor = win.hidden.keys().any(|id| {
            self.engine.tab_snapshot(*id).is_some_and(|s| {
                !s.target.is_native_surface() && s.lifecycle != TabLifecycleState::Discarded
            })
        });
        let current_url_bookmarked =
            !address.is_empty() && self.bookmarks.iter().any(|b| b.url == address);
        let bookmarks_bar_tiles =
            (win.show_bookmarks_bar && active.target == NavigationTarget::NativeHome).then(|| {
                let mut tiles = BookmarkTile::from_bookmarks(&self.bookmarks);
                for tile in &mut tiles {
                    tile.favicon_rgba_16x16 = self.lookup_cached_favicon(&tile.url);
                }
                tiles
            });
        let mut native_home = if matches!(active.target, NavigationTarget::NativeHome) {
            let pinned_tiles = self
                .ntp
                .shortcuts
                .iter()
                .map(|s| {
                    const ACCENTS: [u32; 6] = [
                        0x6E_7B_F2, 0x38_BD_F8, 0x34_D3_99, 0xF5_9E_0B, 0xA7_8B_FA, 0xF4_72_B6,
                    ];
                    let hash = s.url.bytes().fold(0_usize, |acc, b| {
                        acc.wrapping_mul(31).wrapping_add(usize::from(b))
                    });
                    BookmarkTile {
                        id: i64::try_from(s.id).unwrap_or(i64::MAX),
                        title: s.title.clone(),
                        url: s.url.clone(),
                        accent_rgb: ACCENTS[hash % ACCENTS.len()],
                        favicon_rgba_16x16: self.lookup_cached_favicon(&s.url),
                    }
                })
                .collect();
            let most_visited = if self.ntp.prefs.show_most_visited {
                self.most_visited_cache
                    .iter()
                    .cloned()
                    .map(|mut site| {
                        site.favicon_rgba_16x16 = self.lookup_cached_favicon(&site.url);
                        site
                    })
                    .collect()
            } else {
                Vec::new()
            };
            NativeHomeModel {
                pinned_tiles,
                ntp_prefs: self.ntp.prefs.clone(),
                most_visited,
                wallpaper: self.cached_wallpaper.clone(),
                wallpaper_missing: self.wallpaper_missing,
                undo_removed_shortcut_title: self
                    .ntp
                    .last_removed
                    .as_ref()
                    .map(|u| u.shortcut.title.clone()),
                ..Default::default()
            }
        } else {
            let mut home = NativeHomeModel::from_bookmarks(&self.bookmarks);
            for tile in &mut home.pinned_tiles {
                tile.favicon_rgba_16x16 = self.lookup_cached_favicon(&tile.url);
            }
            home
        };
        native_home.show_bookmarks_view =
            matches!(active.target, NavigationTarget::NativeBookmarks);
        native_home.show_downloads_view =
            matches!(active.target, NavigationTarget::NativeDownloads);
        native_home.show_history_view = matches!(active.target, NavigationTarget::NativeHistory);
        native_home.show_import_passwords_view = false;
        if native_home.show_history_view {
            native_home.search_query.clone_from(&self.history_query);
            native_home.history = std::sync::Arc::clone(&self.history);
            native_home.history_revision = self.history_revision;
            native_home.recently_closed = win
                .tabs
                .recently_closed()
                .iter()
                .enumerate()
                .rev()
                .map(|(stack_index, rec)| {
                    let url = match &rec.target {
                        NavigationTarget::Url(u) => u.clone(),
                        NavigationTarget::NativeHome => "petal://home".to_owned(),
                        NavigationTarget::NativeBookmarks => "petal://bookmarks".to_owned(),
                        NavigationTarget::NativeDownloads => "petal://downloads".to_owned(),
                        NavigationTarget::NativeHistory => "petal://history".to_owned(),
                        NavigationTarget::NativeImportPasswords => "petal://import".to_owned(),
                    };
                    let favicon_rgba_16x16 = self.lookup_cached_favicon_arc(&url);
                    ClosedTabViewItem {
                        title: rec.title.clone(),
                        url,
                        closed_at_secs: rec.closed_at_secs,
                        stack_index,
                        favicon_rgba_16x16,
                    }
                })
                .collect();
        }
        let private = active.profile == ProfileMode::Incognito;
        let downloads = self
            .downloads
            .entries
            .iter()
            .filter(|row| row.private == private);
        native_home.downloads = if native_home.show_downloads_view {
            downloads.cloned().collect()
        } else {
            downloads.take(10).cloned().collect()
        };
        native_home.downloads_feedback = self.downloads.feedback(private);
        let showing_native_home = is_gdi_native_surface(&active.target);
        let password_prompt = if !win.is_fullscreen()
            && !showing_native_home
            && active.target != NavigationTarget::NativeImportPasswords
        {
            win.password_prompt
                .as_ref()
                .filter(|(tab_id, _)| *tab_id == active.id)
                .map(|(_, prompt)| prompt.clone())
        } else {
            None
        };
        let model = ChromeViewModel {
            tabs,
            address_bar_text: address.into(),
            can_go_back: state.can_go_back,
            can_go_forward: state.can_go_forward,
            is_loading: win.loading.contains(&active.id),
            shields_active: self.shields.is_some(),
            current_url_bookmarked,
            show_bookmarks_bar: win.show_bookmarks_bar,
            bookmarks_bar_tiles,
            showing_native_home,
            fullscreen: win.is_fullscreen(),
            mergeable_windows,
            native_home,
            password_prompt,
            ..Default::default()
        };
        let chrome_height_px = model.chrome_height_px();
        let win = &mut self.windows[w_idx];
        win.chrome.monitor_background(monitor);
        win.chrome.set_address(&model.address_bar_text);
        let focus_history_search = std::mem::take(&mut win.focus_history_search_next)
            && model.native_home.show_history_view;
        win.chrome.window.render(&model)?;
        win.chrome
            .sync_password_prompt(model.password_prompt.as_ref(), chrome_height_px);
        if focus_history_search {
            win.chrome.focus_history_search();
        }
        self.engine.resize_host(win.content_hwnd)?;
        Ok(())
    }

    fn lookup_cached_favicon(&self, url: &str) -> Option<Box<[u8; 1024]>> {
        self.site_favicons.get(url).cloned().or_else(|| {
            let host = extract_host_from_url(url);
            if host.is_empty() {
                None
            } else {
                self.host_favicons.get(&host).cloned()
            }
        })
    }

    fn lookup_cached_favicon_arc(&self, url: &str) -> Option<std::sync::Arc<[u8; 1024]>> {
        self.lookup_cached_favicon(url)
            .map(|b| std::sync::Arc::new(*b))
    }

    fn record_favicon_for_url(&mut self, url: &str, pixels: &[u8; 1024]) {
        if !autofill_match::is_http_or_https(url) {
            return;
        }
        let boxed = Box::new(*pixels);
        self.site_favicons.insert(url.to_owned(), boxed.clone());
        let host = extract_host_from_url(url);
        if !host.is_empty() {
            self.host_favicons.insert(host.clone(), boxed.clone());
        }
        let _ = self.storage.enqueue_write(StorageWriteOp::UpsertFavicon {
            url: url.to_owned(),
            host,
            rgba_16x16: boxed,
            updated_at_secs: timestamp(),
        });
    }

    fn schedule_missing_favicons(&mut self) {
        let mut pending_urls = Vec::new();
        for bm in self.bookmarks.iter().take(12) {
            if autofill_match::is_http_or_https(&bm.url)
                && self.lookup_cached_favicon(&bm.url).is_none()
                && self.favicon_fetch_attempted.insert(bm.url.clone())
            {
                pending_urls.push(bm.url.clone());
            }
        }
        for win in &self.windows {
            for tab in win.tabs.tabs() {
                if tab.pinned
                    && tab.profile == ProfileMode::Normal
                    && let NavigationTarget::Url(url) = &tab.target
                    && autofill_match::is_http_or_https(url)
                    && self.lookup_cached_favicon(url).is_none()
                    && self.favicon_fetch_attempted.insert(url.clone())
                {
                    pending_urls.push(url.clone());
                }
            }
        }
        if pending_urls.is_empty() {
            return;
        }
        let fetcher = self
            .favicon_fetcher
            .get_or_insert_with(favicon_fetch::FaviconFetcher::spawn);
        for url in pending_urls {
            fetcher.enqueue(url);
        }
    }

    fn drain_fetched_favicons(&mut self) -> bool {
        let mut fetched_batch = Vec::new();
        if let Some(fetcher) = &self.favicon_fetcher {
            while let Some(item) = fetcher.try_recv() {
                fetched_batch.push(item);
            }
        }
        let mut updated = false;
        for item in fetched_batch {
            let Some(pixels) = petal_engine_webview2::decode_favicon_bytes(&item.image_bytes)
            else {
                continue;
            };
            self.record_favicon_for_url(&item.page_url, &pixels);
            if item.final_url != item.page_url && autofill_match::is_http_or_https(&item.final_url)
            {
                self.site_favicons.insert(item.final_url, pixels.clone());
            }
            let page_host = extract_host_from_url(&item.page_url);
            for win in &mut self.windows {
                let matching_ids: Vec<TabId> = win
                    .tabs
                    .tabs()
                    .iter()
                    .filter(|t| {
                        t.profile == ProfileMode::Normal
                            && !win.icons.contains_key(&t.id)
                            && matches!(
                                &t.target,
                                NavigationTarget::Url(u)
                                    if u == &item.page_url
                                        || (!page_host.is_empty()
                                            && extract_host_from_url(u) == page_host)
                            )
                    })
                    .map(|t| t.id)
                    .collect();
                for id in matching_ids {
                    win.icons.insert(id, pixels.clone());
                }
            }
            updated = true;
        }
        updated
    }

    fn update_home_search_predictions_in(&mut self, w_idx: usize, raw_query: &str) {
        let trimmed = raw_query.trim();
        if trimmed.is_empty() {
            self.windows[w_idx].chrome.hide_omnibox_popup();
            return;
        }
        let _ = self.storage.flush(false);
        let (mut items, _, _) = self.build_omnibox_predictions(trimmed);
        items.truncate(6);
        self.windows[w_idx]
            .chrome
            .set_home_search_predictions(raw_query, items);
    }

    fn enqueue_favicon_if_missing(&mut self, url: &str) {
        if !autofill_match::is_http_or_https(url) || self.lookup_cached_favicon(url).is_some() {
            return;
        }
        if self.favicon_fetch_attempted.insert(url.to_owned()) {
            let fetcher = self
                .favicon_fetcher
                .get_or_insert_with(favicon_fetch::FaviconFetcher::spawn);
            fetcher.enqueue(url.to_owned());
        }
    }

    fn apply_ntp_prefs(&mut self, mut prefs: NewTabPrefs) {
        prefs.scrim_opacity_pct = prefs.scrim_opacity_pct.clamp(
            petal_ui::ntp_state::MIN_WALLPAPER_SCRIM_PCT,
            petal_ui::ntp_state::MAX_WALLPAPER_SCRIM_PCT,
        );
        let prev_mv = self.ntp.prefs.show_most_visited;
        self.ntp.prefs = prefs.clone();
        persist_ntp_prefs(&self.storage, &self.ntp);
        if prefs.show_most_visited && !prev_mv {
            self.most_visited_dirty = true;
        }
        match prefs.background {
            NewTabBackground::CustomImage { path } if !path.trim().is_empty() => {
                let already_loaded = self
                    .cached_wallpaper
                    .as_ref()
                    .is_some_and(|w| w.path == path);
                let already_requested = self.wallpaper_requested_path.as_deref() == Some(&path);
                if !already_loaded && !already_requested {
                    self.request_wallpaper_load(path);
                }
            }
            _ => {
                self.cached_wallpaper = None;
                self.wallpaper_missing = false;
                self.wallpaper_requested_path = None;
            }
        }
    }

    fn request_wallpaper_load(&mut self, path: String) {
        self.wallpaper_requested_path = Some(path.clone());
        self.wallpaper_missing = false;
        let loader = self
            .wallpaper_loader
            .get_or_insert_with(wallpaper::WallpaperLoader::spawn);
        loader.request(path);
    }

    fn drain_loaded_wallpaper(&mut self) -> bool {
        let mut results = Vec::new();
        if let Some(loader) = &self.wallpaper_loader {
            while let Some(res) = loader.try_recv() {
                results.push(res);
            }
        }
        if results.is_empty() {
            return false;
        }
        let mut updated = false;
        let expected_path = match &self.ntp.prefs.background {
            NewTabBackground::CustomImage { path } => Some(path.as_str()),
            _ => None,
        };
        for res in results {
            match res {
                wallpaper::WallpaperResult::Loaded { path, texture } => {
                    if expected_path == Some(path.as_str()) {
                        self.cached_wallpaper = Some(texture);
                        self.wallpaper_missing = false;
                        updated = true;
                    }
                }
                wallpaper::WallpaperResult::MissingOrInvalid(path) => {
                    if expected_path == Some(path.as_str()) {
                        self.cached_wallpaper = None;
                        self.wallpaper_missing = true;
                        updated = true;
                    }
                }
            }
        }
        updated
    }

    fn recompute_most_visited(&mut self) {
        let _ = self.storage.flush(false);
        let rows = self.storage.history_snapshot(200).unwrap_or_default();
        let visits: Vec<HistoryVisitInput> = rows
            .into_iter()
            .map(|r| HistoryVisitInput {
                title: r.title,
                url: r.url,
                visit_count: r.visit_count,
                visited_at_secs: r.visited_at_secs,
            })
            .collect();
        self.most_visited_cache = compute_most_visited(
            &visits,
            &self.ntp.shortcuts,
            &self.ntp.dismissed_hosts,
            petal_ui::ntp_state::MAX_MOST_VISITED_TILES,
        );
        self.most_visited_dirty = false;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Shields, clean_site_host, inline_url_candidate, load_ntp_state, persist_ntp_dismissed,
        persist_ntp_prefs, persist_ntp_shortcuts,
    };
    use petal_core::{BookmarkRecord, HistoryRecord};
    use petal_engine_webview2::ResourcePolicy;
    use petal_storage::{StorageHandle, StorageWriteOp};
    use petal_ui::ntp_state::{
        AmbientPreset, HistoryVisitInput, MAX_MOST_VISITED_TILES, NewTabBackground,
        compute_most_visited,
    };
    use std::path::PathBuf;

    #[test]
    fn inline_url_prediction_strips_scheme_and_www() {
        assert_eq!(
            clean_site_host("https://www.youtube.com/watch?v=abc"),
            "youtube.com"
        );
        assert_eq!(
            inline_url_candidate("y", "https://www.youtube.com/").as_deref(),
            Some("youtube.com")
        );
        assert_eq!(
            inline_url_candidate("youtube.com/wa", "https://www.youtube.com/watch?v=abc")
                .as_deref(),
            Some("youtube.com/watch?v=abc")
        );
        assert_eq!(
            inline_url_candidate("youtube.com", "https://www.youtube.com/"),
            None
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn ntp_shortcuts_prefs_dismissed_and_empty_state_persist_across_sqlite_reopen() {
        let dir = std::env::temp_dir().join(format!(
            "petal_browser_ntp_persist_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let db_path = dir.join("petal-ntp-test.sqlite3");
        let seed_bookmarks = vec![BookmarkRecord {
            id: 1,
            title: "Rust".to_owned(),
            url: "https://www.rust-lang.org".to_owned(),
            folder: String::new(),
            created_at_secs: 100,
        }];

        // Session 1: seed from bookmarks, mutate shortcuts/prefs/dismissed, persist via async WAL batcher.
        {
            let storage = StorageHandle::open_file(&db_path).expect("open session 1");
            let mut ntp = load_ntp_state(&storage, &seed_bookmarks);
            assert_eq!(ntp.shortcuts.len(), 1);
            ntp.add_shortcut("GitHub", "github.com")
                .expect("add normalized shortcut");
            assert!(ntp.move_shortcut(1, 0));
            ntp.prefs.show_clock_greeting = true;
            ntp.prefs.show_most_visited = true;
            ntp.prefs.background = NewTabBackground::Ambient(AmbientPreset::BotanicalEmerald);
            ntp.prefs.scrim_opacity_pct = 62;
            ntp.dismiss_suggested("news.ycombinator.com");

            persist_ntp_shortcuts(&storage, &ntp);
            persist_ntp_prefs(&storage, &ntp);
            persist_ntp_dismissed(&storage, &ntp);
            storage.flush(true).expect("flush session 1");
            storage.shutdown().expect("shutdown session 1");
        }

        // Session 2: reopen SQLite DB and confirm exact state survives restart.
        {
            let storage = StorageHandle::open_file(&db_path).expect("open session 2");
            let mut ntp = load_ntp_state(&storage, &seed_bookmarks);
            assert_eq!(ntp.shortcuts.len(), 2);
            assert_eq!(ntp.shortcuts[0].title, "GitHub");
            assert_eq!(ntp.shortcuts[0].url, "https://github.com");
            assert_eq!(ntp.shortcuts[1].title, "Rust");
            assert!(ntp.prefs.show_clock_greeting);
            assert!(ntp.prefs.show_most_visited);
            assert_eq!(
                ntp.prefs.background,
                NewTabBackground::Ambient(AmbientPreset::BotanicalEmerald)
            );
            assert_eq!(ntp.prefs.scrim_opacity_pct, 62);
            assert!(ntp.dismissed_hosts.contains("news.ycombinator.com"));

            // Also verify Most Visited computation from SQLite history excludes pinned & dismissed hosts.
            storage
                .enqueue_write(StorageWriteOp::RecordVisit(HistoryRecord {
                    url: "https://github.com/rust-lang/rust".to_owned(),
                    title: "GitHub Rust".to_owned(),
                    visited_at_secs: 500,
                }))
                .unwrap();
            storage
                .enqueue_write(StorageWriteOp::RecordVisit(HistoryRecord {
                    url: "https://news.ycombinator.com/".to_owned(),
                    title: "Hacker News".to_owned(),
                    visited_at_secs: 501,
                }))
                .unwrap();
            storage
                .enqueue_write(StorageWriteOp::RecordVisit(HistoryRecord {
                    url: "https://en.wikipedia.org/wiki/Rust".to_owned(),
                    title: "Wikipedia".to_owned(),
                    visited_at_secs: 502,
                }))
                .unwrap();
            storage.flush(true).unwrap();

            let rows = storage.history_snapshot(50).unwrap();
            let visits: Vec<HistoryVisitInput> = rows
                .into_iter()
                .map(|r| HistoryVisitInput {
                    title: r.title,
                    url: r.url,
                    visit_count: r.visit_count,
                    visited_at_secs: r.visited_at_secs,
                })
                .collect();
            let mv = compute_most_visited(
                &visits,
                &ntp.shortcuts,
                &ntp.dismissed_hosts,
                MAX_MOST_VISITED_TILES,
            );
            assert_eq!(mv.len(), 1);
            assert_eq!(mv[0].host, "en.wikipedia.org");

            // Remove all shortcuts -> persists explicit empty array so Session 3 does not re-seed defaults.
            ntp.remove_shortcut(0);
            ntp.remove_shortcut(0);
            assert!(ntp.shortcuts.is_empty());
            persist_ntp_shortcuts(&storage, &ntp);
            storage.flush(true).unwrap();
            storage.shutdown().unwrap();
        }

        // Session 3: empty Speed Dial remains empty across restart.
        {
            let storage = StorageHandle::open_file(&db_path).expect("open session 3");
            let ntp = load_ntp_state(&storage, &seed_bookmarks);
            assert!(
                ntp.shortcuts.is_empty(),
                "explicitly emptied Speed Dial must stay empty across restarts"
            );
            storage.shutdown().unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shields_exempts_only_google_shopping_documents() {
        let shields = Shields {
            profile: PathBuf::new(),
            engine: std::cell::OnceCell::from(petal_adblock::AdblockEngine::empty()),
        };
        for url in [
            "https://shopping.google.com/",
            "https://www.google.com/shopping",
            "https://www.google.com/shopping/product/42?hl=pt-BR",
            "https://www.google.com/search?q=fone&udm=28",
            "https://www.google.com.br/search?tbm=shop&q=fone#results",
        ] {
            assert!(!shields.enabled(url), "shields should allow {url}");
        }
        for url in [
            "https://www.google.com/search?q=fone",
            "https://www.google.com/search?q=udm=28",
            "https://www.google.com/search?q=fone&udm=2#udm=28",
            "https://www.google.com/search?tbm=shopping",
            "https://www.google.com/shopping-list",
            "https://www.google.com/maps?udm=28",
            "https://www.google.com.evil.example/search?udm=28",
            "https://www.google.com@evil.example/shopping",
            "https://evil.example/shopping",
        ] {
            assert!(shields.enabled(url), "shields should filter {url}");
        }
    }

    #[test]
    fn shields_lazy_loads_builtin_bundle_and_falls_back_on_corrupt_profile_files() {
        let dir =
            std::env::temp_dir().join(format!("petal_browser_shields_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp profile dir");

        // 1. Fresh profile with no filters.dat uses built-in signed bundle lazily.
        let shields = Shields::new(dir.clone());
        assert!(
            shields.engine.get().is_none(),
            "must stay lazy at idle startup"
        );
        assert!(shields.enabled("https://www.example.com/article"));
        assert!(shields.blocks(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
            "https://www.example.com/article",
            "script",
            "GET",
        ));
        assert!(!shields.blocks(
            "https://en.wikipedia.org/static/images/icons/wikipedia.png",
            "https://en.wikipedia.org/wiki/Rust",
            "image",
            "GET",
        ));
        let (yt_css, _) = shields
            .cosmetic_css("https://www.youtube.com/watch?v=123")
            .expect("cosmetic css");
        assert!(!yt_css.is_empty());

        // 2. Corrupt custom filters.dat in profile falls back cleanly to built-in bundle.
        std::fs::write(dir.join("filters.dat"), b"corrupted").expect("write corrupt dat");
        std::fs::write(dir.join("filters.dat.sig"), b"corrupted").expect("write corrupt sig");
        std::fs::write(dir.join("filters.pub"), b"corrupted").expect("write corrupt pub");
        let fallback_shields = Shields::new(PathBuf::from(&dir));
        assert!(fallback_shields.blocks(
            "https://googleads.g.doubleclick.net/pagead/ads",
            "https://www.example.com/",
            "subdocument",
            "GET",
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
