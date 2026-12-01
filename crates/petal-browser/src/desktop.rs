mod reclaim;
use petal_adblock::{AdblockEngine, parse_verifying_key_bytes};
use petal_engine_webview2::ResourcePolicy;
use std::rc::Rc;

struct Shields(AdblockEngine);
impl ResourcePolicy for Shields {
    fn enabled(&self, document: &str) -> bool {
        !document.is_empty() && !self.0.is_domain_allowlisted(document)
    }
    fn blocks(&self, url: &str, document: &str, kind: &str, method: &str) -> bool {
        self.0
            .check_canonical_subresource(url, document, kind, method)
            .action
            == petal_core::FilterAction::Block
    }
}
impl Shields {
    fn load(profile: &std::path::Path) -> Result<Self> {
        let key = parse_verifying_key_bytes(&std::fs::read(profile.join("filters.pub"))?)?;
        let sig = std::fs::read(profile.join("filters.dat.sig"))?;
        let engine = petal_engine_webview2::with_mapped_filter_bundle(
            &profile.join("filters.dat"),
            |data| AdblockEngine::from_verified_dat_bytes(data, &sig, &key),
        )??;
        match std::fs::read_to_string(profile.join("shields-allowlist.txt")) {
            Ok(list) => {
                for domain in list.lines().map(str::trim).filter(|d| !d.is_empty()) {
                    engine.allowlist_domain(domain);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(Self(engine))
    }
}
use petal_core::{
    BookmarkRecord, CreateTabRequest, DownloadRecord, EngineAdapter, FindInPageOptions,
    HistoryEntry, HistoryRecord, NavigationTarget, ProfileMode, TabId, TabLifecycleState,
    essentials::omnibox::{InMemoryOmniboxFtsIndex, OmniboxEngine},
    features::{DownloadState, TabManager},
};
use petal_engine_webview2::{DownloadNotice, PageEvent, WebView2EngineAdapter};
use petal_storage::{StorageHandle, StorageWriteOp};
use petal_ui::{
    AudioState, ChromeViewModel, DownloadViewItem, NativeHomeModel, NativeSurfaceHandle,
    NativeWindowChrome, TabStripItem, UiCommand, platform::win32::DesktopChrome,
};
use std::time::Instant;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or_default()
}

#[allow(clippy::struct_excessive_bools)]
struct Browser {
    // Release controllers and apartment before destroying their parent window.
    engine: WebView2EngineAdapter,
    chrome: DesktopChrome,
    storage: StorageHandle,
    tabs: TabManager,
    profile: PathBuf,
    shields: Option<Rc<Shields>>,
    filtered: BTreeSet<TabId>,
    started: Instant,
    hidden: BTreeMap<TabId, Instant>,
    keep: BTreeSet<TabId>,
    scroll: BTreeMap<TabId, u32>,
    restore_scroll: BTreeMap<TabId, u32>,
    minimized: bool,
    trimmed: bool,
    pressured: bool,
    loading: BTreeSet<TabId>,
    icons: BTreeMap<TabId, Box<[u8; 1024]>>,
    site_favicons: BTreeMap<String, Box<[u8; 1024]>>,
    host_favicons: BTreeMap<String, Box<[u8; 1024]>>,
    omnibox: OmniboxEngine,
    bookmarks: Vec<BookmarkRecord>,
    downloads: Vec<DownloadViewItem>,
    show_bookmarks_bar: bool,
    user_fullscreen: bool,
    content_fullscreen_tab: Option<TabId>,
}
pub(super) fn run() -> Result<()> {
    let profile =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is unavailable")?)
            .join("Petal");
    std::fs::create_dir_all(&profile)?;
    let chrome = DesktopChrome::open()?;
    let NativeSurfaceHandle::Win32Hwnd(hwnd) = chrome.window.surface_handle() else {
        return Err("Missing Win32 content HWND".into());
    };
    let engine =
        WebView2EngineAdapter::new(hwnd, profile.join("WebView2"), chrome.shortcut_sink())?;
    let storage = StorageHandle::open_file(profile.join("petal.sqlite3"))?;
    let bookmarks = storage.list_bookmarks().unwrap_or_default();
    let downloads = storage
        .list_downloads(200)
        .unwrap_or_default()
        .into_iter()
        .map(|d| DownloadViewItem {
            filename: d.filename,
            url: d.url,
            target_path: d.target_path,
            bytes_received: d.bytes_received,
            total_bytes: d.total_bytes,
            is_completed: d.state == "completed",
            status_label: match d.state.as_str() {
                "completed" => "Completed".to_owned(),
                "cancelled" => "Cancelled".to_owned(),
                "paused" => "Paused".to_owned(),
                "failed" => "Failed".to_owned(),
                _ => "In progress".to_owned(),
            },
        })
        .collect();
    let mut browser = Browser {
        engine,
        chrome,
        storage,
        tabs: TabManager::new(),
        profile,
        shields: None,
        filtered: BTreeSet::new(),
        started: Instant::now(),
        hidden: BTreeMap::new(),
        keep: BTreeSet::new(),
        scroll: BTreeMap::new(),
        restore_scroll: BTreeMap::new(),
        minimized: false,
        trimmed: false,
        pressured: false,
        loading: BTreeSet::new(),
        icons: BTreeMap::new(),
        site_favicons: BTreeMap::new(),
        host_favicons: BTreeMap::new(),
        omnibox: OmniboxEngine::new(InMemoryOmniboxFtsIndex::new()),
        bookmarks,
        downloads,
        show_bookmarks_bar: true,
        user_fullscreen: false,
        content_fullscreen_tab: None,
    };
    browser.new_tab(ProfileMode::Normal)?;
    browser.chrome.resize()?;
    browser.render()?;
    let session_result = browser.run_messages();
    let engine_result = browser.engine.shutdown();
    let storage_result = browser.storage.shutdown();
    session_result?;
    engine_result?;
    storage_result?;
    Ok(())
}
impl Browser {
    fn run_messages(&mut self) -> Result<()> {
        while self.chrome.dispatch()? {
            if self.chrome.take_address_edit()
                && let Some(tab) = self
                    .tabs
                    .active_tab()
                    .filter(|tab| tab.target.is_native_surface())
            {
                self.engine.prepare_navigation(tab.profile);
            }

            loop {
                let events = self.engine.drain_events();
                let commands = self.chrome.window.drain_commands();
                if events.is_empty() && commands.is_empty() {
                    break;
                }
                for event in events {
                    self.page_event(event)?;
                }
                for command in commands {
                    match self.command(command) {
                        Ok(true) => return Ok(()),
                        Ok(false) => {}
                        Err(error) => eprintln!("petal-browser command error: {error}"),
                    }
                }
                self.render()?;
            }
        }
        Ok(())
    }
    fn new_tab(&mut self, profile: ProfileMode) -> Result<()> {
        let target = NavigationTarget::NativeHome;
        let id = self.engine.create_tab(CreateTabRequest {
            profile,
            initial_target: target.clone(),
            pinned: false,
        })?;
        self.tabs.open_tab(id, profile, target, "New tab", false)?;
        self.sync_visibility()?;
        self.chrome.focus_address();
        Ok(())
    }
    fn is_fullscreen(&self) -> bool {
        self.user_fullscreen || self.content_fullscreen_tab.is_some()
    }
    fn sync_fullscreen(&mut self) -> Result<()> {
        let target = self.is_fullscreen();
        if target != self.chrome.is_fullscreen() {
            self.chrome.set_fullscreen(target)?;
            self.engine.resize()?;
        }
        Ok(())
    }
    fn sync_visibility(&mut self) -> Result<()> {
        let active = self.tabs.active_tab_id();
        if let Some(fs_tab) = self.content_fullscreen_tab
            && Some(fs_tab) != active
        {
            self.content_fullscreen_tab = None;
            let _ = self.engine.exit_fullscreen(fs_tab);
            self.sync_fullscreen()?;
        }
        for tab in self.tabs.tabs() {
            let Some(s) = self.engine.tab_snapshot(tab.id) else {
                continue;
            };
            if Some(tab.id) == active {
                if let Some(y) = self
                    .scroll
                    .remove(&tab.id)
                    .filter(|_| s.lifecycle == TabLifecycleState::Discarded)
                {
                    self.restore_scroll.insert(tab.id, y);
                }
                self.engine
                    .set_lifecycle_state(tab.id, TabLifecycleState::Active)?;
                self.hidden.remove(&tab.id);
            } else if s.lifecycle == TabLifecycleState::Active {
                self.engine
                    .set_lifecycle_state(tab.id, TabLifecycleState::BackgroundThrottled)?;
                self.hidden.insert(tab.id, Instant::now());
                self.trimmed = false;
            }
        }
        Ok(())
    }
    fn toggle_shields(&mut self, active: TabId) -> Result<()> {
        if self.filtered.contains(&active) {
            self.engine.set_resource_policy(active, None)?;
            self.filtered.remove(&active);
        } else {
            if self.shields.is_none() {
                self.shields = Some(Rc::new(Shields::load(&self.profile)?));
            }
            self.engine.set_resource_policy(
                active,
                self.shields.clone().map(|s| s as Rc<dyn ResourcePolicy>),
            )?;
            self.filtered.insert(active);
        }
        if self.filtered.is_empty() {
            self.shields = None;
        }
        Ok(())
    }
    fn resize(&mut self) -> Result<()> {
        let minimized = self.chrome.minimized();
        if minimized != self.minimized {
            self.minimized = minimized;
            for t in self.tabs.tabs() {
                self.engine
                    .memory_target(t.id, minimized || self.hidden.contains_key(&t.id))?;
            }
            if minimized {
                self.trim_idle()?;
            }
        }
        self.chrome.resize()?;
        self.engine.resize()?;
        Ok(())
    }
    fn open_native_surface(
        &mut self,
        active: TabId,
        target: NavigationTarget,
        title: &str,
    ) -> Result<()> {
        self.engine.navigate(active, target.clone())?;
        if self.content_fullscreen_tab == Some(active) {
            self.content_fullscreen_tab = None;
            self.sync_fullscreen()?;
        }
        self.update(active, Some(target), Some(title.into()))
    }
    fn toggle_fullscreen(&mut self) -> Result<()> {
        if self.is_fullscreen() {
            self.user_fullscreen = false;
            if let Some(fs_tab) = self.content_fullscreen_tab.take() {
                let _ = self.engine.exit_fullscreen(fs_tab);
            }
        } else {
            self.user_fullscreen = true;
        }
        self.sync_fullscreen()
    }
    fn command(&mut self, cmd: UiCommand) -> Result<bool> {
        let active = self.tabs.active_tab().ok_or("No active tab")?.id;
        match cmd {
            UiCommand::ToggleShields => self.toggle_shields(active)?,
            UiCommand::ReclaimIdle => self.reclaim()?,
            UiCommand::ToggleKeepActive(id) => {
                if !self.keep.remove(&id) {
                    self.keep.insert(id);
                }
            }
            UiCommand::CloseWindow => return Ok(true),
            UiCommand::Resize => self.resize()?,
            UiCommand::NewTab => self.new_tab(ProfileMode::Normal)?,
            UiCommand::NewPrivateTab => self.new_tab(ProfileMode::Incognito)?,
            UiCommand::SelectTab(id) => {
                self.tabs.activate_tab(id)?;
                self.sync_visibility()?;
            }
            UiCommand::ReorderTab { tab, index } => self.tabs.reorder_tab(tab, index)?,
            UiCommand::NextTab => {
                if let Some(id) = self.tabs.next_tab() {
                    self.tabs.activate_tab(id)?;
                    self.sync_visibility()?;
                }
            }
            UiCommand::CloseTab(id) => {
                if self.close_tab(id)? {
                    return Ok(true);
                }
            }
            UiCommand::ReopenClosedTab => {
                if let Some(record) = self.tabs.recently_closed().last() {
                    let id = self.engine.create_tab(CreateTabRequest {
                        profile: ProfileMode::Normal,
                        initial_target: record.target.clone(),
                        pinned: record.pinned,
                    })?;
                    self.tabs.reopen_last_closed_tab(id)?;
                    self.sync_visibility()?;
                }
            }
            UiCommand::FocusAddressBar => self.chrome.focus_address(),
            UiCommand::Navigate(input) => self.submit_address(active, &input)?,
            UiCommand::GoBack => {
                self.engine.go_back(active)?;
            }
            UiCommand::GoForward => {
                self.engine.go_forward(active)?;
            }
            UiCommand::TogglePin(id) => {
                let pinned = self.tabs.get_tab(id).is_some_and(|t| t.pinned);
                self.tabs.set_pinned(id, !pinned)?;
            }
            UiCommand::ToggleMute(id) => self
                .engine
                .set_audio_muted(id, !self.engine.is_audio_muted(id)?)?,
            UiCommand::Reload(mode) => self.engine.reload(active, mode)?,
            UiCommand::Stop => self.engine.stop(active)?,
            UiCommand::ZoomDelta(delta) => self
                .engine
                .set_zoom_level(active, self.engine.zoom_level(active)? + delta)?,
            UiCommand::ZoomReset => self.engine.set_zoom_level(active, 1.0)?,
            UiCommand::OpenFindInPage => {
                self.engine
                    .find_in_page(active, "", FindInPageOptions::default())?;
            }
            UiCommand::ToggleDevTools => {
                self.engine.toggle_devtools(active)?;
            }
            UiCommand::FocusWebContent { tab, reverse } => {
                self.engine.focus_web_content(tab, reverse)?;
            }
            UiCommand::ToggleBookmarksBar => {
                self.show_bookmarks_bar = !self.show_bookmarks_bar;
                self.render()?;
                self.engine.resize()?;
            }
            UiCommand::ToggleFullscreen => self.toggle_fullscreen()?,
            UiCommand::OpenBookmarks => {
                self.open_native_surface(active, NavigationTarget::NativeBookmarks, "Bookmarks")?;
            }
            UiCommand::OpenDownloads => {
                self.open_native_surface(active, NavigationTarget::NativeDownloads, "Downloads")?;
            }
            UiCommand::OpenDownload(path) => {
                if !path.is_empty() {
                    let _ = std::process::Command::new("explorer.exe")
                        .arg(&path)
                        .spawn();
                }
            }
            UiCommand::ToggleBookmark => self.toggle_bookmark(active)?,
            _ => {}
        }
        Ok(false)
    }
    fn submit_address(&mut self, active: TabId, input: &str) -> Result<()> {
        let target = self.omnibox.query(input, 0)?.primary_target;
        if target.is_native_surface() {
            self.engine.navigate(active, target.clone())?;
            self.loading.remove(&active);
            if self.content_fullscreen_tab == Some(active) {
                self.content_fullscreen_tab = None;
                self.sync_fullscreen()?;
            }
            let title = match target {
                NavigationTarget::NativeBookmarks => "Bookmarks",
                NavigationTarget::NativeDownloads => "Downloads",
                _ => "New tab",
            };
            return self.update(active, Some(target), Some(title.into()));
        }
        if !self
            .tabs
            .get_tab(active)
            .is_some_and(|tab| tab.target.is_native_surface())
        {
            self.engine.navigate(active, target)?;
            return Ok(());
        }

        self.loading.insert(active);
        let result = self
            .render()
            .and_then(|()| Ok(self.engine.navigate(active, target)?));
        if result.is_err() {
            self.loading.remove(&active);
        }
        result
    }

    fn close_tab(&mut self, id: TabId) -> Result<bool> {
        self.engine.destroy_tab(id)?;
        self.tabs.close_tab(id, timestamp())?;
        self.loading.remove(&id);
        self.filtered.remove(&id);
        if self.filtered.is_empty() {
            self.shields = None;
        }
        self.icons.remove(&id);
        self.hidden.remove(&id);
        self.keep.remove(&id);
        self.scroll.remove(&id);
        self.restore_scroll.remove(&id);
        if self.content_fullscreen_tab == Some(id) {
            self.content_fullscreen_tab = None;
        }
        if self.tabs.tabs().is_empty() {
            return Ok(true);
        }
        self.sync_visibility()?;
        self.sync_fullscreen()?;
        Ok(false)
    }
    fn record_download(&mut self, notice: DownloadNotice) -> Result<()> {
        let filename = std::path::Path::new(&notice.target_path)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("download")
            .to_owned();
        let (state_key, status_label, is_completed) = match notice.state {
            DownloadState::Completed => ("completed", "Completed", true),
            DownloadState::Cancelled => ("cancelled", "Cancelled", false),
            DownloadState::Paused => ("paused", "Paused", false),
            DownloadState::Failed(_) => ("failed", "Failed", false),
            DownloadState::Queued | DownloadState::InProgress => {
                ("in_progress", "In progress", false)
            }
        };
        let view_item = DownloadViewItem {
            filename: filename.clone(),
            url: notice.url.clone(),
            target_path: notice.target_path.clone(),
            bytes_received: notice.bytes_received,
            total_bytes: notice.total_bytes,
            status_label: status_label.to_owned(),
            is_completed,
        };
        if let Some(pos) = self
            .downloads
            .iter()
            .position(|d| d.target_path == notice.target_path)
        {
            self.downloads[pos] = view_item;
        } else {
            self.downloads.insert(0, view_item);
            self.downloads.truncate(200);
        }
        let is_normal_profile = self
            .tabs
            .get_tab(notice.tab)
            .is_none_or(|t| t.profile == ProfileMode::Normal);
        if is_normal_profile && !notice.target_path.is_empty() {
            let now = timestamp();
            self.storage
                .enqueue_write(StorageWriteOp::UpsertDownload(DownloadRecord {
                    id: 0,
                    url: notice.url,
                    filename,
                    target_path: notice.target_path,
                    mime_type: notice.mime_type,
                    bytes_received: notice.bytes_received,
                    total_bytes: notice.total_bytes,
                    state: state_key.to_owned(),
                    started_at_secs: now,
                    completed_at_secs: is_completed.then_some(now),
                }))?;
        }
        Ok(())
    }
    fn toggle_bookmark(&mut self, active: TabId) -> Result<()> {
        if let Some(tab) = self.tabs.get_tab(active)
            && let NavigationTarget::Url(url) = &tab.target
        {
            if self.bookmarks.iter().any(|b| b.url == *url) {
                self.storage
                    .enqueue_write(StorageWriteOp::DeleteBookmark { url: url.clone() })?;
            } else {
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
            }
            let _ = self.storage.flush(false);
            self.bookmarks = self.storage.list_bookmarks().unwrap_or_default();
        }
        Ok(())
    }
    fn update(
        &mut self,
        id: TabId,
        target: Option<NavigationTarget>,
        title: Option<String>,
    ) -> Result<()> {
        let Some(tab) = self.tabs.get_tab(id) else {
            return Ok(());
        };
        let target = target.unwrap_or_else(|| tab.target.clone());
        let title = title.unwrap_or_else(|| tab.title.clone());
        let mut history = tab.history.clone();
        if target != tab.target {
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
        self.tabs
            .update_tab_navigation(id, target, title, history)?;
        Ok(())
    }
    fn page_event(&mut self, event: PageEvent) -> Result<()> {
        match event {
            PageEvent::Source(id, url) => {
                self.update(id, Some(NavigationTarget::Url(url)), None)?;
            }
            PageEvent::Title(id, title) => self.update(id, None, Some(title))?,
            PageEvent::Loading(id) => {
                self.loading.insert(id);
            }
            PageEvent::Finished(id, success) => {
                if let Some(y) = self.restore_scroll.remove(&id).filter(|_| success) {
                    self.engine.restore_scroll(id, y)?;
                }
                self.loading.remove(&id);
                if let Some(tab) = self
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
                }
            }
            PageEvent::History(_) => {}
            PageEvent::Fullscreen(id, fullscreen) => {
                if fullscreen {
                    if self.tabs.active_tab_id() == Some(id) {
                        self.content_fullscreen_tab = Some(id);
                    }
                } else if self.content_fullscreen_tab == Some(id) {
                    self.content_fullscreen_tab = None;
                }
                self.sync_fullscreen()?;
            }
            PageEvent::Download(notice) => {
                self.record_download(notice)?;
            }
            PageEvent::Favicon(id, icon) => {
                self.filtered.remove(&id);
                if self.filtered.is_empty() {
                    self.shields = None;
                }
                self.icons.remove(&id);
                self.hidden.remove(&id);
                self.keep.remove(&id);
                self.scroll.remove(&id);
                self.restore_scroll.remove(&id);
                if let Some(pixels) = icon.filter(|_| self.tabs.get_tab(id).is_some()) {
                    if let Some(tab) = self.tabs.get_tab(id)
                        && let NavigationTarget::Url(url) = &tab.target
                    {
                        self.site_favicons.insert(url.clone(), pixels.clone());
                        let host = petal_core::extract_host_from_url(url);
                        if !host.is_empty() {
                            self.host_favicons.insert(host, pixels.clone());
                        }
                    }
                    self.icons.insert(id, pixels);
                }
            }
        }
        Ok(())
    }
    fn render(&mut self) -> Result<()> {
        let active = self.tabs.active_tab().ok_or("No active tab")?;
        let state = self
            .engine
            .tab_snapshot(active.id)
            .ok_or("Missing active tab")?;
        let address = match &active.target {
            NavigationTarget::NativeHome => "",
            NavigationTarget::NativeBookmarks => "petal://bookmarks",
            NavigationTarget::NativeDownloads => "petal://downloads",
            NavigationTarget::Url(url) => url,
        };
        let tabs = self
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
                favicon_rgba_16x16: self.icons.get(&t.id).cloned(),
                group_id: None,
                is_pinned: t.pinned,
                is_active: t.id == active.id,
                lifecycle_state: self
                    .engine
                    .tab_snapshot(t.id)
                    .map_or(TabLifecycleState::Discarded, |s| s.lifecycle),
                audio_state: if self.engine.is_audio_muted(t.id).unwrap_or(false) {
                    AudioState::Muted
                } else {
                    AudioState::Silent
                },
                is_keep_active: self.keep.contains(&t.id),
            })
            .collect();
        self.chrome.monitor_background(self.hidden.keys().any(|id| {
            self.engine.tab_snapshot(*id).is_some_and(|s| {
                !s.target.is_native_surface() && s.lifecycle != TabLifecycleState::Discarded
            })
        }));
        self.chrome.set_address(address);
        let current_url_bookmarked =
            !address.is_empty() && self.bookmarks.iter().any(|b| b.url == address);
        let mut native_home = NativeHomeModel::from_bookmarks(&self.bookmarks);
        for tile in &mut native_home.pinned_tiles {
            tile.favicon_rgba_16x16 = self.site_favicons.get(&tile.url).cloned().or_else(|| {
                self.host_favicons
                    .get(&petal_core::extract_host_from_url(&tile.url))
                    .cloned()
            });
        }
        native_home.show_bookmarks_view =
            matches!(active.target, NavigationTarget::NativeBookmarks);
        native_home.show_downloads_view =
            matches!(active.target, NavigationTarget::NativeDownloads);
        native_home.downloads.clone_from(&self.downloads);
        self.chrome.window.render(&ChromeViewModel {
            tabs,
            address_bar_text: address.into(),
            can_go_back: state.can_go_back,
            can_go_forward: state.can_go_forward,
            is_loading: self.loading.contains(&active.id),
            shields_active: self.filtered.contains(&active.id),
            current_url_bookmarked,
            show_bookmarks_bar: self.show_bookmarks_bar,
            showing_native_home: active.target.is_native_surface(),
            fullscreen: self.is_fullscreen(),
            native_home,
            ..Default::default()
        })?;
        self.engine.resize()?;
        Ok(())
    }
}
