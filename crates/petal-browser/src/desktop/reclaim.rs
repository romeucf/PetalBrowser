use super::{Browser, Result, timestamp};
use petal_core::{
    EngineAdapter, MemoryPressureLevel, NavigationTarget, ProfileMode, TabId, TabLifecycleState,
    lifecycle::{
        DiscardCandidate, DiscardedTabSnapshot, LifecycleInstant, TabActivitySignals,
        classify_discard_tier, discarded_tab_slot_key, rank_discard_candidates,
    },
};
use petal_storage::StorageWriteOp;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

fn next_state(age: Duration, live: usize, pressure: bool) -> TabLifecycleState {
    if pressure || live > 6 || age.as_secs() >= 360 {
        TabLifecycleState::Discarded
    } else if live > 4 || age >= Duration::from_secs(150) {
        TabLifecycleState::Frozen
    } else {
        TabLifecycleState::BackgroundThrottled
    }
}
impl Browser {
    pub(super) fn reclaim(&mut self, w_idx: usize) -> Result<()> {
        let pressure = self.windows[w_idx].chrome.low_memory();
        let mut candidates = Vec::new();
        let mut live = 0;
        let now = Instant::now();
        {
            let win = &self.windows[w_idx];
            for t in win.tabs.tabs() {
                let Some(s) = self.engine.tab_snapshot(t.id) else {
                    continue;
                };
                if s.target.is_native_surface() || s.lifecycle == TabLifecycleState::Discarded {
                    continue;
                }
                live += 1;
                let Some(hidden) = win.hidden.get(&t.id) else {
                    continue;
                };
                if win.keep.contains(&t.id) || self.engine.reclaim_protected(t.id) {
                    continue;
                }
                if now.duration_since(*hidden) >= Duration::from_secs(15) {
                    self.engine.memory_target(t.id, true)?;
                }
                let tier = classify_discard_tier(&TabActivitySignals {
                    pinned: t.pinned,
                    devtools_open: s.devtools_open,
                    is_duplicate_url: win
                        .tabs
                        .tabs()
                        .iter()
                        .any(|other| other.id != t.id && other.target == t.target),
                    ..Default::default()
                });
                candidates.push(DiscardCandidate {
                    tab_id: t.id,
                    tier,
                    last_active_at: LifecycleInstant::from_duration(
                        hidden.duration_since(self.started),
                    ),
                    estimated_pss_bytes: 0,
                });
            }
        }
        // Keep pinned tabs in the freeze pool; the core ranking excludes them from normal discards.
        for c in &candidates {
            let age = now.duration_since(self.windows[w_idx].hidden[&c.tab_id]);
            if c.tier != petal_core::lifecycle::DiscardTier::Tier1Protected
                && !c
                    .tier
                    .allows_auto_discard(pressure.then_some(MemoryPressureLevel::Critical))
                && next_state(age, live, pressure) != TabLifecycleState::BackgroundThrottled
            {
                self.freeze(w_idx, c.tab_id)?;
            }
        }
        for c in rank_discard_candidates(
            candidates,
            pressure.then_some(MemoryPressureLevel::Critical),
        ) {
            let id = c.tab_id;
            match next_state(
                now.duration_since(self.windows[w_idx].hidden[&id]),
                live,
                pressure,
            ) {
                TabLifecycleState::Discarded => {
                    self.freeze(w_idx, id)?;
                    if self.engine.reclaim_protected(id) {
                        continue;
                    }
                    self.save_discard(w_idx, id)?;
                    self.engine
                        .set_lifecycle_state(id, TabLifecycleState::Discarded)?;
                    if self
                        .engine
                        .tab_snapshot(id)
                        .is_some_and(|s| s.lifecycle == TabLifecycleState::Discarded)
                    {
                        self.windows[w_idx].loading.remove(&id);
                        live -= 1;
                    }
                }
                TabLifecycleState::Frozen => self.freeze(w_idx, id)?,
                _ => {}
            }
        }
        if !self.trimmed || pressure && !self.pressured {
            self.trim_idle(w_idx)?;
            self.trimmed = true;
        }
        self.pressured = pressure;
        Ok(())
    }
    fn freeze(&mut self, w_idx: usize, id: TabId) -> Result<()> {
        if self
            .engine
            .tab_snapshot(id)
            .is_some_and(|s| s.lifecycle == TabLifecycleState::Frozen)
        {
            return Ok(());
        }
        if self.windows[w_idx]
            .tabs
            .get_tab(id)
            .is_some_and(|t| t.profile == ProfileMode::Normal)
        {
            self.windows[w_idx]
                .scroll
                .insert(id, self.engine.scroll_offset(id).unwrap_or_default());
        }
        self.engine
            .set_lifecycle_state(id, TabLifecycleState::Frozen)?;
        Ok(())
    }
    fn save_discard(&mut self, w_idx: usize, id: TabId) -> Result<()> {
        let win = &mut self.windows[w_idx];
        let t = win.tabs.get_tab(id).ok_or("unknown discard candidate")?;
        if t.profile == ProfileMode::Incognito {
            let target = t.target.clone();
            let title = t.title.clone();
            let mut history = t.history.clone();
            history.entries.clear();
            history.current_index = 0;
            win.tabs.update_tab_navigation(id, target, title, history)?;
            win.icons.remove(&id);
            return Ok(());
        }
        let NavigationTarget::Url(url) = &t.target else {
            return Ok(());
        };
        let snapshot = DiscardedTabSnapshot {
            tab_id: id,
            url: url.clone(),
            title: t.title.clone(),
            history: t.history.clone(),
            scroll_y_px: win.scroll.get(&id).copied().unwrap_or_default(),
            form_data: Vec::new(),
            discarded_at_ms: u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        let mut json = snapshot.to_session_json();
        if let Some(icon) = win.icons.get(&id) {
            json.pop();
            json.push_str(",\"favicon_rgba\":\"");
            for byte in icon.iter() {
                write!(json, "{byte:02x}")?;
            }
            json.push_str("\"}");
        }
        self.storage.enqueue_write(StorageWriteOp::SaveSession {
            slot_key: discarded_tab_slot_key(id),
            payload_json: json,
            updated_at_secs: timestamp(),
        })?;
        self.storage.flush(false)?;
        Ok(())
    }
    pub(super) fn trim_idle(&self, w_idx: usize) -> Result<()> {
        self.storage.trim_idle()?;
        petal_browser::allocator::collect_idle();
        if let Some(win) = self.windows.get(w_idx) {
            win.chrome.trim_working_set();
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn age_count_and_pressure_thresholds() {
        let secs = Duration::from_secs;
        assert_eq!(
            next_state(secs(149), 4, false),
            TabLifecycleState::BackgroundThrottled
        );
        for (age, n) in [(150, 2), (1, 5)] {
            assert_eq!(next_state(secs(age), n, false), TabLifecycleState::Frozen);
        }
        for (age, n, p) in [(360, 2, false), (1, 7, false), (0, 2, true)] {
            assert_eq!(next_state(secs(age), n, p), TabLifecycleState::Discarded);
        }
    }
}
