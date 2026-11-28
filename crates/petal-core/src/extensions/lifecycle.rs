use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crate::{LifecycleInstant, TabId};

/// Default idle timeout for MV3 service workers.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(20);

/// A stop request tied to a specific live instance of an extension worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerStop {
    /// Installed extension ID.
    pub extension_id: String,
    /// Embedder-generated worker instance token, unique across restarts.
    pub instance: u64,
}

#[derive(Debug)]
struct Worker {
    instance: u64,
    last_activity: LifecycleInstant,
    busy: bool,
    stop_requested: bool,
}

#[derive(Debug)]
struct Grant {
    document: u64,
    origin: String,
    visible_or_active: bool,
}

#[derive(Debug, Default)]
struct Extension {
    grants: BTreeMap<TabId, Grant>,
    worker: Option<Worker>,
}

/// Per-profile MV3 policy. Runtime state only exists while the profile has enabled extensions.
#[derive(Debug, Default)]
pub struct ExtensionLifecycle {
    enabled: Option<BTreeMap<String, Extension>>,
}

impl ExtensionLifecycle {
    /// Update the policy from the trusted profile inventory. Returns whether the
    /// embedder should retain its extension system, renderer hooks and keyed services.
    pub fn synchronize<'a>(&mut self, enabled_ids: impl IntoIterator<Item = &'a str>) -> bool {
        let ids: BTreeSet<_> = enabled_ids.into_iter().collect();
        if ids.is_empty() {
            self.enabled = None;
            return false;
        }

        let enabled = self.enabled.get_or_insert_with(BTreeMap::new);
        enabled.retain(|id, _| ids.contains(id.as_str()));
        for id in ids {
            if !enabled.contains_key(id) {
                enabled.insert(id.to_owned(), Extension::default());
            }
        }
        true
    }

    /// Whether the profile needs extension runtime services.
    pub const fn runtime_needed(&self) -> bool {
        self.enabled.is_some()
    }

    /// Record a click that the browser authorized against its own URL and
    /// profile restrictions. Origin is the canonical, non-opaque main-frame origin.
    pub fn grant_on_click(&mut self, id: &str, tab: TabId, document: u64, origin: &str) -> bool {
        let Some(extension) = self.extension_mut(id) else {
            return false;
        };
        if !origin.starts_with("https://") && !origin.starts_with("http://") {
            return false;
        }
        extension.grants.insert(
            tab,
            Grant {
                document,
                origin: origin.to_owned(),
                visible_or_active: true,
            },
        );
        true
    }

    /// Update grants on navigation. A same-origin navigation carries the grant
    /// to the new document and invalidates access by the old document.
    pub fn navigation_committed(&mut self, tab: TabId, document: u64, origin: Option<&str>) {
        if let Some(enabled) = &mut self.enabled {
            for extension in enabled.values_mut() {
                if let Some(grant) = extension.grants.get_mut(&tab) {
                    if origin == Some(grant.origin.as_str()) {
                        grant.document = document;
                    } else {
                        extension.grants.remove(&tab);
                    }
                }
            }
        }
    }

    /// Revoke every grant on a closed tab.
    pub fn tab_closed(&mut self, tab: TabId) {
        self.navigation_committed(tab, 0, None);
    }

    /// Update target-tab visibility or selection from trusted browser UI state.
    pub fn set_target_visible(&mut self, tab: TabId, visible_or_active: bool) {
        if let Some(enabled) = &mut self.enabled {
            for extension in enabled.values_mut() {
                if let Some(grant) = extension.grants.get_mut(&tab) {
                    grant.visible_or_active = visible_or_active;
                }
            }
        }
    }

    /// Check a frame against the activeTab grant for its tab and top-level document.
    /// The requesting frame must be same-origin with the granted main frame.
    pub fn can_access_page(&self, id: &str, tab: TabId, document: u64, frame_origin: &str) -> bool {
        self.enabled
            .as_ref()
            .and_then(|enabled| enabled.get(id))
            .and_then(|extension| extension.grants.get(&tab))
            .is_some_and(|grant| grant.document == document && grant.origin == frame_origin)
    }

    /// Whether an extension-only process can suspend. The embedder supplies all
    /// live owners and must confirm that no ordinary page shares this process.
    pub fn can_suspend_process(&self, dedicated: bool, owners: &[&str]) -> bool {
        dedicated
            && !owners.is_empty()
            && self.enabled.as_ref().is_some_and(|enabled| {
                owners.iter().all(|id| {
                    enabled.get(*id).is_some_and(|extension| {
                        !extension
                            .grants
                            .values()
                            .any(|grant| grant.visible_or_active)
                    })
                })
            })
    }

    /// Record a new worker instance using the browser's monotonic clock.
    pub fn worker_started(&mut self, id: &str, instance: u64, now: LifecycleInstant) {
        if let Some(extension) = self.extension_mut(id) {
            extension.worker = Some(Worker {
                instance,
                last_activity: now,
                busy: false,
                stop_requested: false,
            });
        }
    }

    /// Report worker activity and its in-flight status. Stale instance events are ignored.
    pub fn worker_activity(&mut self, id: &str, instance: u64, now: LifecycleInstant, busy: bool) {
        if let Some(worker) = self.worker_mut(id, instance) {
            worker.last_activity = worker.last_activity.max(now);
            worker.busy = busy;
            worker.stop_requested = false;
        }
    }

    /// Find idle workers and queue one stop request per inactive worker.
    pub fn sweep_idle(&mut self, now: LifecycleInstant) -> Vec<WorkerStop> {
        let mut stops = Vec::new();
        if let Some(enabled) = &mut self.enabled {
            for (id, extension) in enabled.iter_mut() {
                if let Some(worker) = &mut extension.worker {
                    let idle = now.saturating_duration_since(worker.last_activity);
                    if !worker.busy && !worker.stop_requested && idle >= DEFAULT_IDLE_TIMEOUT {
                        worker.stop_requested = true;
                        stops.push(WorkerStop {
                            extension_id: id.clone(),
                            instance: worker.instance,
                        });
                    }
                }
            }
        }
        stops
    }

    /// Recheck the command on the browser sequence immediately before dispatch.
    pub fn should_stop(&self, request: &WorkerStop) -> bool {
        self.enabled
            .as_ref()
            .and_then(|enabled| enabled.get(&request.extension_id))
            .and_then(|extension| extension.worker.as_ref())
            .is_some_and(|worker| worker.instance == request.instance && worker.stop_requested)
    }

    /// Report a completed stop for this instance.
    pub fn worker_stopped(&mut self, id: &str, instance: u64) {
        let Some(extension) = self.extension_mut(id) else {
            return;
        };
        if extension
            .worker
            .as_ref()
            .is_some_and(|worker| worker.instance == instance)
        {
            extension.worker = None;
        }
    }

    /// Retry an unfulfilled stop in a later sweep if the same instance is still idle.
    pub fn worker_stop_failed(&mut self, request: &WorkerStop) {
        if let Some(worker) = self.worker_mut(&request.extension_id, request.instance) {
            worker.stop_requested = false;
        }
    }

    fn extension_mut(&mut self, id: &str) -> Option<&mut Extension> {
        self.enabled.as_mut()?.get_mut(id)
    }

    fn worker_mut(&mut self, id: &str, instance: u64) -> Option<&mut Worker> {
        self.extension_mut(id)?
            .worker
            .as_mut()
            .filter(|worker| worker.instance == instance)
    }
}
