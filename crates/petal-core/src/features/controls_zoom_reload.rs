//! Sections 5A.9 & 5A.10: Per-host `HostZoomMap`, tab controls, reload strategies, and navigation.
//!
//! - **5A.9**: [`HostZoomController`] (`HostZoomMap` zoom ladder), [`FindInPageController`],
//!   and [`TabControlsController`] (audio mute, `DevTools` toggle, headless Print-to-PDF, and
//!   Section 5C `WebUI` Print Preview guard).
//! - **5A.10**: [`ReloadController`] (`Normal`, `BypassingCache`, `CleanProcess`),
//!   [`resolve_omnibox_input`], and [`NavigationController`] (omnibox navigation, back/forward,
//!   and history-preserving tab duplication).

use std::collections::HashMap;

use crate::features::FeatureError;
use crate::{
    BloatFeature, CreateTabRequest, DEFAULT_ZOOM_FACTOR, EngineAdapter, FindInPageOptions,
    FindInPageResult, MAX_ZOOM_FACTOR, MIN_ZOOM_FACTOR, NavigationTarget, PrintToPdfOptions,
    ReloadMode, TabId, ensure_feature_allowed, extract_host_from_url,
};

/// Discrete `HostZoomMap` zoom ladder steps from `25%` to `500%`.
pub const ZOOM_STEPS: &[f64] = &[
    0.25, 0.33, 0.50, 0.67, 0.75, 0.80, 0.90, 1.00, 1.10, 1.25, 1.50, 1.75, 2.00, 2.50, 3.00, 4.00,
    5.00,
];

const ZOOM_STEP_EPSILON: f64 = 1e-6;

/// Tracks and applies per-host `HostZoomMap` zoom preferences across tabs (Section 5A.9).
#[derive(Debug, Clone, Default)]
pub struct HostZoomController {
    host_zoom_map: HashMap<String, f64>,
}

impl HostZoomController {
    /// Creates an empty [`HostZoomController`] with no custom host zoom overrides.
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates `zoom_factor` within `[MIN_ZOOM_FACTOR, MAX_ZOOM_FACTOR]`, applies it to
    /// `tab_id` via [`EngineAdapter::set_zoom_level`], and records the tab's `host_key`.
    pub fn set_zoom<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        tab_id: TabId,
        zoom_factor: f64,
    ) -> Result<f64, FeatureError> {
        if !zoom_factor.is_finite() || !(MIN_ZOOM_FACTOR..=MAX_ZOOM_FACTOR).contains(&zoom_factor) {
            return Err(FeatureError::InvalidArgument(format!(
                "zoom factor {zoom_factor} must be finite and within {MIN_ZOOM_FACTOR}..={MAX_ZOOM_FACTOR}"
            )));
        }

        engine.set_zoom_level(tab_id, zoom_factor)?;
        let snapshot = engine
            .tab_snapshot(tab_id)
            .ok_or_else(|| FeatureError::NotFound(format!("tab {} not found", tab_id.get())))?;
        let host_key = snapshot.target.host_key();
        self.host_zoom_map.insert(host_key, zoom_factor);
        Ok(zoom_factor)
    }

    /// Steps `tab_id` to the next higher value in [`ZOOM_STEPS`], clamped at [`MAX_ZOOM_FACTOR`].
    pub fn zoom_in<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<f64, FeatureError> {
        let current = engine.zoom_level(tab_id)?;
        let next = ZOOM_STEPS
            .iter()
            .copied()
            .find(|&step| step > current + ZOOM_STEP_EPSILON)
            .unwrap_or(MAX_ZOOM_FACTOR);
        self.set_zoom(engine, tab_id, next)
    }

    /// Steps `tab_id` to the next lower value in [`ZOOM_STEPS`], clamped at [`MIN_ZOOM_FACTOR`].
    pub fn zoom_out<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<f64, FeatureError> {
        let current = engine.zoom_level(tab_id)?;
        let prev = ZOOM_STEPS
            .iter()
            .copied()
            .rfind(|&step| step < current - ZOOM_STEP_EPSILON)
            .unwrap_or(MIN_ZOOM_FACTOR);
        self.set_zoom(engine, tab_id, prev)
    }

    /// Resets `tab_id` to [`DEFAULT_ZOOM_FACTOR`] (`1.0`).
    pub fn reset_zoom<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<f64, FeatureError> {
        self.set_zoom(engine, tab_id, DEFAULT_ZOOM_FACTOR)
    }

    /// Returns the recorded zoom factor for `host` (normalized via [`extract_host_from_url`]),
    /// defaulting to [`DEFAULT_ZOOM_FACTOR`] when no override exists.
    pub fn zoom_for_host(&self, host: &str) -> f64 {
        let normalized = extract_host_from_url(host);
        self.host_zoom_map
            .get(&normalized)
            .copied()
            .unwrap_or(DEFAULT_ZOOM_FACTOR)
    }

    /// Removes any recorded zoom override for `host`, returning `true` if an entry existed.
    pub fn clear_host_zoom(&mut self, host: &str) -> bool {
        let normalized = extract_host_from_url(host);
        self.host_zoom_map.remove(&normalized).is_some()
    }

    /// Returns a read-only view of the recorded `HostZoomMap` overrides.
    pub fn host_zoom_map(&self) -> &HashMap<String, f64> {
        &self.host_zoom_map
    }
}

/// Active find-in-page session state tracked for a single tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindInPageState {
    /// Tab identifier owning this search session.
    pub tab_id: TabId,
    /// Active non-empty search query.
    pub query: String,
    /// Options used for the most recent search step.
    pub options: FindInPageOptions,
    /// Match counters returned by [`EngineAdapter::find_in_page`].
    pub last_result: FindInPageResult,
}

/// Manages per-tab find-in-page search sessions (Section 5A.9).
#[derive(Debug, Clone, Default)]
pub struct FindInPageController {
    active_searches: HashMap<TabId, FindInPageState>,
}

impl FindInPageController {
    /// Creates a new [`FindInPageController`] with no active searches.
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a fresh find-in-page search on `tab_id`.
    ///
    /// Rejects an empty `query` with [`FeatureError::InvalidArgument`].
    pub fn start_search<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        tab_id: TabId,
        query: &str,
        match_case: bool,
    ) -> Result<FindInPageResult, FeatureError> {
        if query.is_empty() {
            return Err(FeatureError::InvalidArgument(
                "find-in-page query cannot be empty".to_owned(),
            ));
        }

        let options = FindInPageOptions {
            match_case,
            forward: true,
            find_next: false,
        };
        let result = engine.find_in_page(tab_id, query, options)?;
        self.active_searches.insert(
            tab_id,
            FindInPageState {
                tab_id,
                query: query.to_owned(),
                options,
                last_result: result,
            },
        );
        Ok(result)
    }

    /// Advances to the next match for an active search on `tab_id`.
    pub fn find_next<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<FindInPageResult, FeatureError> {
        self.step_search(engine, tab_id, true)
    }

    /// Moves to the previous match for an active search on `tab_id`.
    pub fn find_previous<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<FindInPageResult, FeatureError> {
        self.step_search(engine, tab_id, false)
    }

    fn step_search<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        tab_id: TabId,
        forward: bool,
    ) -> Result<FindInPageResult, FeatureError> {
        let state = self.active_searches.get_mut(&tab_id).ok_or_else(|| {
            FeatureError::InvalidState(format!(
                "no active find-in-page search for tab {}",
                tab_id.get()
            ))
        })?;
        let options = FindInPageOptions {
            match_case: state.options.match_case,
            forward,
            find_next: true,
        };
        let result = engine.find_in_page(tab_id, &state.query, options)?;
        state.options = options;
        state.last_result = result;
        Ok(result)
    }

    /// Stops find-in-page highlights on `tab_id` and clears its tracked state.
    pub fn stop_search<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<(), FeatureError> {
        engine.stop_find_in_page(tab_id)?;
        self.active_searches.remove(&tab_id);
        Ok(())
    }

    /// Returns the active [`FindInPageState`] for `tab_id`, if any.
    pub fn active_state(&self, tab_id: TabId) -> Option<&FindInPageState> {
        self.active_searches.get(&tab_id)
    }
}

/// Stateless per-tab controls for audio mute, `DevTools`, and headless PDF export (Section 5A.9).
#[derive(Debug, Clone, Copy, Default)]
pub struct TabControlsController;

impl TabControlsController {
    /// Toggles audio mute on `tab_id` and returns the new muted state.
    pub fn toggle_audio_mute<E: EngineAdapter>(
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<bool, FeatureError> {
        let muted = engine.is_audio_muted(tab_id)?;
        let next = !muted;
        engine.set_audio_muted(tab_id, next)?;
        Ok(next)
    }

    /// Explicitly sets `muted` on `tab_id`.
    pub fn set_audio_muted<E: EngineAdapter>(
        engine: &mut E,
        tab_id: TabId,
        muted: bool,
    ) -> Result<(), FeatureError> {
        engine.set_audio_muted(tab_id, muted)?;
        Ok(())
    }

    /// Applies `muted` across every tab in `tab_ids`.
    pub fn mute_tabs<E: EngineAdapter>(
        engine: &mut E,
        tab_ids: &[TabId],
        muted: bool,
    ) -> Result<(), FeatureError> {
        for &tab_id in tab_ids {
            engine.set_audio_muted(tab_id, muted)?;
        }
        Ok(())
    }

    /// Toggles the `DevTools` inspector for `tab_id`, returning `true` if now open.
    pub fn toggle_devtools<E: EngineAdapter>(
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<bool, FeatureError> {
        Ok(engine.toggle_devtools(tab_id)?)
    }

    /// Exports `tab_id` directly to PDF bytes using headless printing (no `WebUI` Print Preview).
    pub fn print_to_pdf_headless<E: EngineAdapter>(
        engine: &mut E,
        tab_id: TabId,
        options: PrintToPdfOptions,
    ) -> Result<Vec<u8>, FeatureError> {
        Ok(engine.print_to_pdf(tab_id, options)?)
    }

    /// Enforces the Section 5C ban on heavy `WebUI` Print Preview.
    ///
    /// Always returns `Err(FeatureError::Policy(_))`.
    pub fn request_webui_print_preview() -> Result<(), FeatureError> {
        ensure_feature_allowed(BloatFeature::HeavyWebUiSettingsOrPrintPreview)?;
        Ok(())
    }
}

/// Stateless controller for tab reload strategies using [`ReloadMode`] (Section 5A.10).
#[derive(Debug, Clone, Copy, Default)]
pub struct ReloadController;

impl ReloadController {
    /// Performs a standard [`ReloadMode::Normal`] reload honoring HTTP cache revalidation.
    pub fn reload_normal<E: EngineAdapter>(
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<(), FeatureError> {
        engine.reload(tab_id, ReloadMode::Normal)?;
        Ok(())
    }

    /// Performs a hard [`ReloadMode::BypassingCache`] reload bypassing HTTP caches.
    pub fn reload_bypassing_cache<E: EngineAdapter>(
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<(), FeatureError> {
        engine.reload(tab_id, ReloadMode::BypassingCache)?;
        Ok(())
    }

    /// Performs a [`ReloadMode::CleanProcess`] reload that recycles the renderer process.
    pub fn reload_clean_process<E: EngineAdapter>(
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<(), FeatureError> {
        engine.reload(tab_id, ReloadMode::CleanProcess)?;
        Ok(())
    }

    /// Reloads every tab in `tab_ids` using `mode`.
    pub fn reload_tabs<E: EngineAdapter>(
        engine: &mut E,
        tab_ids: &[TabId],
        mode: ReloadMode,
    ) -> Result<(), FeatureError> {
        for &tab_id in tab_ids {
            engine.reload(tab_id, mode)?;
        }
        Ok(())
    }
}

/// Resolves raw `Omnibox` text into a validated [`NavigationTarget`] (Section 5A.10).
///
/// Exact resolution rules:
/// 1. Trims leading/trailing whitespace; empty input returns [`FeatureError::InvalidArgument`].
/// 2. `"petal://home"` (case-insensitive) resolves to [`NavigationTarget::NativeHome`].
/// 3. `"petal://bookmarks"` (case-insensitive) resolves to [`NavigationTarget::NativeBookmarks`].
/// 4. `"chrome://..."` and `"chrome-extension://..."` (case-insensitive) are rejected.
/// 5. Explicit `about:` (case-insensitive, whitespace permitted) resolves to [`NavigationTarget::Url`].
/// 6. Any other input containing whitespace is rejected with [`FeatureError::InvalidArgument`].
/// 7. Explicit `http://`, `https://`, and `file://` (case-insensitive, with non-empty remainder)
///    resolve to [`NavigationTarget::Url`].
/// 8. Any other `scheme://` prefix is rejected as an unsupported scheme.
/// 9. Bare hosts/paths without `://` (e.g., `"example.com/path"`) resolve to
///    `NavigationTarget::Url(format!("https://{trimmed}"))`.
pub fn resolve_omnibox_input(raw: &str) -> Result<NavigationTarget, FeatureError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FeatureError::InvalidArgument(
            "omnibox input cannot be empty".to_owned(),
        ));
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower == "petal://home" {
        return Ok(NavigationTarget::NativeHome);
    }
    if lower == "petal://bookmarks" {
        return Ok(NavigationTarget::NativeBookmarks);
    }
    if lower == "petal://downloads" {
        return Ok(NavigationTarget::NativeDownloads);
    }
    if lower == "petal://history" {
        return Ok(NavigationTarget::NativeHistory);
    }
    if lower == "petal://import" || lower == "petal://passwords" {
        return Ok(NavigationTarget::NativeImportPasswords);
    }
    if lower.starts_with("chrome://") || lower.starts_with("chrome-extension://") {
        return Err(FeatureError::InvalidArgument(format!(
            "forbidden chrome scheme in omnibox input: {trimmed}"
        )));
    }
    if lower.starts_with("about:") {
        if trimmed.len() == "about:".len() {
            return Err(FeatureError::InvalidArgument(
                "incomplete about: URL".to_owned(),
            ));
        }
        return Ok(NavigationTarget::Url(trimmed.to_owned()));
    }

    if trimmed.chars().any(char::is_whitespace) {
        return Err(FeatureError::InvalidArgument(format!(
            "omnibox input contains unsupported whitespace: {trimmed}"
        )));
    }

    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let scheme_lower = scheme.to_ascii_lowercase();
        if matches!(scheme_lower.as_str(), "http" | "https" | "file") {
            if rest.is_empty() {
                return Err(FeatureError::InvalidArgument(format!(
                    "URL missing host/path after {scheme}://"
                )));
            }
            return Ok(NavigationTarget::Url(trimmed.to_owned()));
        }
        return Err(FeatureError::InvalidArgument(format!(
            "unsupported URL scheme in omnibox input: {scheme}://"
        )));
    }

    Ok(NavigationTarget::Url(format!("https://{trimmed}")))
}

/// Stateless controller for `Omnibox` navigation, back/forward traversal, and tab duplication
/// (Section 5A.10).
#[derive(Debug, Clone, Copy, Default)]
pub struct NavigationController;

impl NavigationController {
    /// Resolves `raw_input` via [`resolve_omnibox_input`] and navigates `tab_id` to the target.
    pub fn navigate_omnibox<E: EngineAdapter>(
        engine: &mut E,
        tab_id: TabId,
        raw_input: &str,
    ) -> Result<NavigationTarget, FeatureError> {
        let target = resolve_omnibox_input(raw_input)?;
        engine.navigate(tab_id, target.clone())?;
        Ok(target)
    }

    /// Navigates backward in `tab_id`'s session history, returning `true` if navigation occurred.
    pub fn go_back<E: EngineAdapter>(engine: &mut E, tab_id: TabId) -> Result<bool, FeatureError> {
        Ok(engine.go_back(tab_id)?)
    }

    /// Navigates forward in `tab_id`'s session history, returning `true` if navigation occurred.
    pub fn go_forward<E: EngineAdapter>(
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<bool, FeatureError> {
        Ok(engine.go_forward(tab_id)?)
    }

    /// Duplicates `source_tab` into a new tab preserving `profile`, `pinned` state, and full
    /// back/forward navigation history.
    pub fn duplicate_tab_with_history<E: EngineAdapter>(
        engine: &mut E,
        source_tab: TabId,
    ) -> Result<TabId, FeatureError> {
        let snapshot = engine
            .tab_snapshot(source_tab)
            .ok_or_else(|| FeatureError::NotFound(format!("tab {} not found", source_tab.get())))?;
        let history = engine.serialize_history(source_tab)?;
        let new_tab = engine.create_tab(CreateTabRequest {
            profile: snapshot.profile,
            initial_target: snapshot.target,
            pinned: snapshot.pinned,
        })?;
        engine.restore_history(new_tab, history)?;
        Ok(new_tab)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EngineEvent, MockEngine, ProfileMode};

    #[test]
    fn host_zoom_ladder_steps_and_persists_per_host() {
        let mut engine = MockEngine::new();
        let tab = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
                "https://Example.COM/page".to_owned(),
            )))
            .expect("create tab");

        let mut zoom = HostZoomController::new();
        assert!(
            (zoom.zoom_for_host("https://example.com/other") - DEFAULT_ZOOM_FACTOR).abs() < 1e-9
        );

        let z1 = zoom.zoom_in(&mut engine, tab).expect("zoom in");
        assert!((z1 - 1.10).abs() < 1e-9);
        assert!((zoom.zoom_for_host("example.com") - 1.10).abs() < 1e-9);
        assert_eq!(zoom.host_zoom_map().get("example.com"), Some(&1.10));

        let z2 = zoom.zoom_in(&mut engine, tab).expect("zoom in again");
        assert!((z2 - 1.25).abs() < 1e-9);

        let z3 = zoom.zoom_out(&mut engine, tab).expect("zoom out");
        assert!((z3 - 1.10).abs() < 1e-9);

        let reset = zoom.reset_zoom(&mut engine, tab).expect("reset zoom");
        assert!((reset - DEFAULT_ZOOM_FACTOR).abs() < 1e-9);
        assert!((engine.zoom_level(tab).expect("zoom_level") - 1.0).abs() < 1e-9);

        assert!(zoom.clear_host_zoom("https://example.com/path"));
        assert!(!zoom.clear_host_zoom("example.com"));
        assert!((zoom.zoom_for_host("example.com") - DEFAULT_ZOOM_FACTOR).abs() < 1e-9);
    }

    #[test]
    fn host_zoom_clamps_bounds_and_rejects_invalid_values() {
        let mut engine = MockEngine::new();
        let tab = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
                "https://petal.dev".to_owned(),
            )))
            .expect("create tab");
        let mut zoom = HostZoomController::new();

        assert!(matches!(
            zoom.set_zoom(&mut engine, tab, f64::NAN),
            Err(FeatureError::InvalidArgument(_))
        ));
        assert!(matches!(
            zoom.set_zoom(&mut engine, tab, 0.10),
            Err(FeatureError::InvalidArgument(_))
        ));
        assert!(matches!(
            zoom.set_zoom(&mut engine, tab, 6.00),
            Err(FeatureError::InvalidArgument(_))
        ));

        zoom.set_zoom(&mut engine, tab, MAX_ZOOM_FACTOR)
            .expect("set max");
        assert!(
            (zoom.zoom_in(&mut engine, tab).expect("clamp max") - MAX_ZOOM_FACTOR).abs() < 1e-9
        );

        zoom.set_zoom(&mut engine, tab, MIN_ZOOM_FACTOR)
            .expect("set min");
        assert!(
            (zoom.zoom_out(&mut engine, tab).expect("clamp min") - MIN_ZOOM_FACTOR).abs() < 1e-9
        );
    }

    #[test]
    fn find_in_page_lifecycle_next_previous_and_stop() {
        let mut engine = MockEngine::new();
        let tab = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
                "https://docs.petal.dev".to_owned(),
            )))
            .expect("create tab");
        engine
            .set_mock_document_text(
                tab,
                "Petal fast browser, Petal low memory, petal zero bloat",
            )
            .expect("set text");

        let mut finder = FindInPageController::new();
        assert!(matches!(
            finder.start_search(&mut engine, tab, "", false),
            Err(FeatureError::InvalidArgument(_))
        ));
        assert!(matches!(
            finder.find_next(&mut engine, tab),
            Err(FeatureError::InvalidState(_))
        ));

        let res1 = finder
            .start_search(&mut engine, tab, "petal", false)
            .expect("start search");
        assert_eq!(res1.total_matches, 3);
        assert_eq!(res1.active_match_ordinal, 1);
        assert_eq!(
            finder.active_state(tab).map(|s| s.query.as_str()),
            Some("petal")
        );

        let res2 = finder.find_next(&mut engine, tab).expect("find next");
        assert_eq!(res2.active_match_ordinal, 2);

        let res3 = finder
            .find_previous(&mut engine, tab)
            .expect("find previous");
        assert_eq!(res3.active_match_ordinal, 1);

        finder.stop_search(&mut engine, tab).expect("stop search");
        assert!(finder.active_state(tab).is_none());
    }

    #[test]
    fn tab_controls_mute_devtools_pdf_and_section_5c_print_preview_guard() {
        let mut engine = MockEngine::new();
        let tab1 = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
                "https://media.example.com".to_owned(),
            )))
            .expect("create tab1");
        let tab2 = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
                "https://audio.example.com".to_owned(),
            )))
            .expect("create tab2");

        assert!(TabControlsController::toggle_audio_mute(&mut engine, tab1).expect("mute"));
        assert!(!TabControlsController::toggle_audio_mute(&mut engine, tab1).expect("unmute"));

        TabControlsController::mute_tabs(&mut engine, &[tab1, tab2], true).expect("mute batch");
        assert!(engine.is_audio_muted(tab1).expect("muted1"));
        assert!(engine.is_audio_muted(tab2).expect("muted2"));

        TabControlsController::set_audio_muted(&mut engine, tab2, false).expect("unmute tab2");
        assert!(!engine.is_audio_muted(tab2).expect("unmuted2"));

        assert!(TabControlsController::toggle_devtools(&mut engine, tab1).expect("open devtools"));
        assert!(
            !TabControlsController::toggle_devtools(&mut engine, tab1).expect("close devtools")
        );

        let pdf = TabControlsController::print_to_pdf_headless(
            &mut engine,
            tab1,
            PrintToPdfOptions::default(),
        )
        .expect("headless pdf");
        assert!(pdf.starts_with(b"%PDF-"));

        let policy_err = TabControlsController::request_webui_print_preview()
            .expect_err("WebUI Print Preview must be blocked");
        assert!(matches!(policy_err, FeatureError::Policy(_)));
    }

    #[test]
    fn reload_strategies_emit_expected_modes_and_clean_process_pid() {
        let mut engine = MockEngine::new();
        let tab1 = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
                "https://one.example.com".to_owned(),
            )))
            .expect("create tab1");
        let tab2 = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
                "https://two.example.com".to_owned(),
            )))
            .expect("create tab2");

        let pid_before = engine
            .tab_snapshot(tab1)
            .expect("snap")
            .renderer_pid
            .expect("pid");

        ReloadController::reload_normal(&mut engine, tab1).expect("normal");
        ReloadController::reload_bypassing_cache(&mut engine, tab1).expect("bypass");
        ReloadController::reload_clean_process(&mut engine, tab1).expect("clean");

        let pid_after = engine
            .tab_snapshot(tab1)
            .expect("snap after")
            .renderer_pid
            .expect("pid after");
        assert_ne!(pid_before, pid_after);

        engine.clear_recorded_events();
        ReloadController::reload_tabs(&mut engine, &[tab1, tab2], ReloadMode::BypassingCache)
            .expect("batch reload");
        assert_eq!(
            engine.recorded_events(),
            &[
                EngineEvent::TabReloaded {
                    tab: tab1,
                    mode: ReloadMode::BypassingCache,
                    renderer_pid: Some(pid_after),
                },
                EngineEvent::TabReloaded {
                    tab: tab2,
                    mode: ReloadMode::BypassingCache,
                    renderer_pid: engine.tab_snapshot(tab2).expect("snap2").renderer_pid,
                },
            ]
        );
    }

    #[test]
    fn omnibox_resolution_covers_native_explicit_bare_and_rejected_inputs() {
        assert_eq!(
            resolve_omnibox_input("  PETAL://HOME ").expect("home"),
            NavigationTarget::NativeHome
        );
        assert_eq!(
            resolve_omnibox_input("petal://Bookmarks").expect("bookmarks"),
            NavigationTarget::NativeBookmarks
        );
        assert_eq!(
            resolve_omnibox_input("https://example.com/a?b=1").expect("https"),
            NavigationTarget::Url("https://example.com/a?b=1".to_owned())
        );
        assert_eq!(
            resolve_omnibox_input("about:blank").expect("about"),
            NavigationTarget::Url("about:blank".to_owned())
        );
        assert_eq!(
            resolve_omnibox_input("example.com/docs").expect("bare"),
            NavigationTarget::Url("https://example.com/docs".to_owned())
        );

        assert!(resolve_omnibox_input("   ").is_err());
        assert!(resolve_omnibox_input("chrome://settings").is_err());
        assert!(resolve_omnibox_input("chrome-extension://abc/index.html").is_err());
        assert!(resolve_omnibox_input("ftp://example.com/file").is_err());
        assert!(resolve_omnibox_input("multi word query").is_err());
        assert!(resolve_omnibox_input("https://").is_err());
    }

    #[test]
    fn navigation_omnibox_back_forward_and_duplicate_tab_with_history() {
        let mut engine = MockEngine::new();
        let mut req = CreateTabRequest::incognito(NavigationTarget::NativeHome);
        req.pinned = true;
        let tab = engine.create_tab(req).expect("create tab");

        let t1 =
            NavigationController::navigate_omnibox(&mut engine, tab, "example.com").expect("nav 1");
        assert_eq!(t1, NavigationTarget::Url("https://example.com".to_owned()));

        let t2 = NavigationController::navigate_omnibox(&mut engine, tab, "petal://bookmarks")
            .expect("nav 2");
        assert_eq!(t2, NavigationTarget::NativeBookmarks);

        assert!(NavigationController::go_back(&mut engine, tab).expect("back"));
        assert_eq!(
            engine.tab_snapshot(tab).expect("snap").target,
            NavigationTarget::Url("https://example.com".to_owned())
        );

        let dup = NavigationController::duplicate_tab_with_history(&mut engine, tab)
            .expect("duplicate tab");
        assert_ne!(dup, tab);

        let dup_snap = engine.tab_snapshot(dup).expect("dup snap");
        assert_eq!(dup_snap.profile, ProfileMode::Incognito);
        assert!(dup_snap.pinned);
        assert_eq!(
            dup_snap.target,
            NavigationTarget::Url("https://example.com".to_owned())
        );
        assert!(dup_snap.can_go_back);
        assert!(dup_snap.can_go_forward);

        assert!(NavigationController::go_forward(&mut engine, dup).expect("dup forward"));
        assert_eq!(
            engine.tab_snapshot(dup).expect("dup snap fwd").target,
            NavigationTarget::NativeBookmarks
        );
    }
}
