//! Section `5B.2`: Lazy session restoration (`1` live renderer + discarded background tabs).

use crate::essentials::EssentialError;
use crate::features::SessionSnapshot;
use crate::{
    CreateTabRequest, EngineAdapter, EngineError, NavigationTarget, ProfileMode, TabId,
    TabLifecycleState,
};

/// Summary of a lazy session restoration pass performed by [`LazySessionRestorer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LazyRestoreReport {
    /// Ordered list of restored [`TabId`] handles matching the snapshot tab order.
    pub restored_tabs: Vec<TabId>,
    /// Active foreground [`TabId`], or `None` when the snapshot was empty.
    pub active_tab: Option<TabId>,
    /// Number of live Blink renderer processes after restoration (`1` for a non-empty web session).
    pub live_renderer_count: u32,
    /// Number of background tabs restored directly into [`TabLifecycleState::Discarded`].
    pub discarded_tab_count: usize,
}

/// Restores a [`SessionSnapshot`] lazily so only the active tab spawns a live renderer.
#[derive(Debug, Clone, Copy, Default)]
pub struct LazySessionRestorer;

impl LazySessionRestorer {
    /// Restores `snapshot` into `engine` with at most `1` live renderer and all other tabs [`TabLifecycleState::Discarded`].
    pub fn restore_lazy<E: EngineAdapter>(
        engine: &mut E,
        snapshot: &SessionSnapshot,
    ) -> Result<LazyRestoreReport, EssentialError> {
        if snapshot.tabs.is_empty() {
            return Ok(LazyRestoreReport {
                restored_tabs: Vec::new(),
                active_tab: None,
                live_renderer_count: engine.active_renderer_count(),
                discarded_tab_count: 0,
            });
        }

        let active_idx = snapshot.tabs.iter().position(|tab| tab.active).unwrap_or(0);
        let mut restored_tabs = Vec::with_capacity(snapshot.tabs.len());
        let mut active_tab = None;
        let mut discarded_tab_count = 0usize;

        for (idx, tab) in snapshot.tabs.iter().enumerate() {
            if idx == active_idx {
                let id = engine.create_tab(CreateTabRequest {
                    profile: ProfileMode::Normal,
                    initial_target: tab.target.clone(),
                    pinned: tab.pinned,
                })?;
                if !tab.history.entries.is_empty() {
                    engine.restore_history(id, tab.history.clone())?;
                }
                active_tab = Some(id);
                restored_tabs.push(id);
            } else {
                let id = engine.create_tab(CreateTabRequest {
                    profile: ProfileMode::Normal,
                    initial_target: NavigationTarget::NativeHome,
                    pinned: tab.pinned,
                })?;
                engine.set_lifecycle_state(id, TabLifecycleState::Discarded)?;
                if !tab.history.entries.is_empty() {
                    engine.restore_history(id, tab.history.clone())?;
                }
                let tab_snap = engine
                    .tab_snapshot(id)
                    .ok_or(EngineError::TabNotFound(id))?;
                if tab_snap.lifecycle != TabLifecycleState::Discarded
                    || tab_snap.renderer_pid.is_some()
                {
                    return Err(EssentialError::BlockedByPolicy(format!(
                        "lazy-restored background tab {} failed to remain Discarded with 0 renderers",
                        id.get()
                    )));
                }
                discarded_tab_count += 1;
                restored_tabs.push(id);
            }
        }

        Ok(LazyRestoreReport {
            restored_tabs,
            active_tab,
            live_renderer_count: engine.active_renderer_count(),
            discarded_tab_count,
        })
    }

    /// Wakes a lazily restored [`TabLifecycleState::Discarded`] tab by transitioning it to [`TabLifecycleState::Active`].
    pub fn activate_lazy_tab<E: EngineAdapter>(
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<(), EssentialError> {
        engine.set_lifecycle_state(tab_id, TabLifecycleState::Active)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::SessionTabRecord;
    use crate::{HistoryEntry, MockEngine, SerializedHistory};

    fn make_web_tab(index: u32, active: bool, pinned: bool) -> SessionTabRecord {
        let url = format!("https://example{index}.com/page");
        let title = format!("Example {index}");
        let target = NavigationTarget::Url(url);
        SessionTabRecord {
            target: target.clone(),
            title: title.clone(),
            pinned,
            group_id: None,
            history: SerializedHistory {
                entries: vec![HistoryEntry {
                    target,
                    title,
                    scroll_y_px: index * 10,
                }],
                current_index: 0,
            },
            active,
        }
    }

    #[test]
    fn restores_30_tabs_with_1_live_renderer_and_29_discarded() {
        let tabs: Vec<SessionTabRecord> = (0..30_u32)
            .map(|idx| make_web_tab(idx, idx == 7, idx < 2))
            .collect();
        let snapshot = SessionSnapshot {
            tabs,
            groups: Vec::new(),
            saved_at_secs: 1_700_000_000,
        };

        let mut engine = MockEngine::new();
        let report =
            LazySessionRestorer::restore_lazy(&mut engine, &snapshot).expect("lazy restore");

        assert_eq!(report.restored_tabs.len(), 30);
        assert_eq!(report.live_renderer_count, 1);
        assert_eq!(report.discarded_tab_count, 29);
        assert_eq!(engine.active_renderer_count(), 1);

        let active_id = report.active_tab.expect("active tab");
        assert_eq!(active_id, report.restored_tabs[7]);

        let active_snap = engine.tab_snapshot(active_id).expect("active snap");
        assert_eq!(active_snap.lifecycle, TabLifecycleState::Active);
        assert!(active_snap.renderer_pid.is_some());
        assert_eq!(
            active_snap.target,
            NavigationTarget::Url("https://example7.com/page".to_owned())
        );

        for (idx, &tab_id) in report.restored_tabs.iter().enumerate() {
            if idx == 7 {
                continue;
            }
            let snap = engine.tab_snapshot(tab_id).expect("bg snap");
            assert_eq!(snap.lifecycle, TabLifecycleState::Discarded);
            assert_eq!(snap.renderer_pid, None);
            assert_eq!(
                snap.target,
                NavigationTarget::Url(format!("https://example{idx}.com/page"))
            );
            let history = engine.serialize_history(tab_id).expect("history preserved");
            assert_eq!(history.entries.len(), 1);
        }
    }

    #[test]
    fn activate_lazy_tab_wakes_discarded_tab_with_renderer() {
        let snapshot = SessionSnapshot {
            tabs: vec![make_web_tab(0, true, false), make_web_tab(1, false, false)],
            groups: Vec::new(),
            saved_at_secs: 1_700_000_001,
        };
        let mut engine = MockEngine::new();
        let report =
            LazySessionRestorer::restore_lazy(&mut engine, &snapshot).expect("lazy restore");
        assert_eq!(report.live_renderer_count, 1);
        assert_eq!(report.discarded_tab_count, 1);

        let lazy_id = report.restored_tabs[1];
        LazySessionRestorer::activate_lazy_tab(&mut engine, lazy_id).expect("activate lazy tab");
        let woken = engine.tab_snapshot(lazy_id).expect("woken snap");
        assert_eq!(woken.lifecycle, TabLifecycleState::Active);
        assert!(woken.renderer_pid.is_some());
        assert_eq!(engine.active_renderer_count(), 2);
    }

    #[test]
    fn empty_snapshot_spawns_zero_tabs_and_zero_renderers() {
        let snapshot = SessionSnapshot {
            tabs: Vec::new(),
            groups: Vec::new(),
            saved_at_secs: 1_700_000_002,
        };
        let mut engine = MockEngine::new();
        let report =
            LazySessionRestorer::restore_lazy(&mut engine, &snapshot).expect("empty restore");
        assert!(report.restored_tabs.is_empty());
        assert_eq!(report.active_tab, None);
        assert_eq!(report.live_renderer_count, 0);
        assert_eq!(report.discarded_tab_count, 0);
    }
}
