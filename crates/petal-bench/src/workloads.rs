//! Deterministic workload actions, synthetic web responses, and randomized trial blocks.

use serde::Serialize;

use crate::types::{BenchmarkRunConfig, RunCase, WorkloadId};

/// Network boundary enforced by a replay adapter for this workload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkPolicy {
    /// All requests are forbidden, including requests to synthetic hosts.
    Disabled,
    /// Serve the declared responses and reject any unlisted request.
    ReplayOnly,
}

/// An exact response supplied by the adapter without upstream networking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplayResponse {
    /// Request URL matched by the adapter.
    pub url: String,
    /// HTTP content type for the successful response.
    pub content_type: &'static str,
    /// UTF-8 response body.
    pub body: String,
}

/// One action executed in order before the adapter acknowledges the trial as ready.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum ReplayAction {
    /// Open the browser's local Home surface without navigating to a web URL.
    OpenNativeHome,
    /// Open a web tab at an exact replay URL.
    OpenTab {
        /// A workload-local handle for subsequent actions.
        tab_id: u32,
        /// Requested replay URL.
        url: String,
        /// Whether this tab takes foreground focus immediately.
        foreground: bool,
    },
    /// Wait for the selected tab to finish loading and for its initial requests to settle.
    AwaitLoad {
        /// The tab to wait for.
        tab_id: u32,
    },
    /// Bring an existing tab to the foreground, backgrounding the previous selection.
    ActivateTab {
        /// The tab to bring to the foreground.
        tab_id: u32,
    },
    /// Scroll the foreground tab to a fixed document position.
    ScrollTab {
        /// The foreground tab.
        tab_id: u32,
        /// Absolute vertical scroll offset in CSS pixels.
        y_px: u32,
    },
}

/// Workload definition shared by both content-blocking conditions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkloadSpec {
    /// Canonical workload identity.
    pub id: WorkloadId,
    /// Human-readable report label.
    pub label: &'static str,
    /// Network policy from launch through the end of sampling.
    pub network: NetworkPolicy,
    /// Host used by the synthetic advertising resource in web workloads.
    pub adblock_probe_host: Option<&'static str>,
    /// Exact successful responses available to the adapter.
    pub responses: Vec<ReplayResponse>,
    /// Ordered actions executed before sampling.
    pub actions: Vec<ReplayAction>,
}

const AD_HOST: &str = "ads.petal-bench.test";
const WEB_ORIGINS: u32 = 8;
const PROFILES: [&str; 4] = ["article", "dashboard", "catalog", "discussion"];
const STYLES: &str = include_str!("../fixtures/workloads/common.css");
const CONTENT_SCRIPT: &str = include_str!("../fixtures/workloads/content.js");
const SPONSORED_SCRIPT: &str = include_str!("../fixtures/workloads/sponsored.js");

/// User-facing label for a workload, without constructing any fixture data.
pub const fn workload_label(id: WorkloadId) -> &'static str {
    match id {
        WorkloadId::IdleStartup => "Idle startup",
        WorkloadId::OneActiveTab => "1 active tab",
        WorkloadId::TenMixedTabs => "10 mixed tabs",
        WorkloadId::ThirtyMixedTabs => "30 mixed tabs",
    }
}

/// Construct an offline replay specification for a constitutional memory scenario.
pub fn workload(id: WorkloadId) -> WorkloadSpec {
    let tab_count = match id {
        WorkloadId::IdleStartup => 0,
        WorkloadId::OneActiveTab => 1,
        WorkloadId::TenMixedTabs => 10,
        WorkloadId::ThirtyMixedTabs => 30,
    };
    let label = workload_label(id);
    if tab_count == 0 {
        return WorkloadSpec {
            id,
            label,
            network: NetworkPolicy::Disabled,
            adblock_probe_host: None,
            responses: Vec::new(),
            actions: vec![ReplayAction::OpenNativeHome],
        };
    }

    let mut responses = vec![ReplayResponse {
        url: format!("https://{AD_HOST}/slot.js"),
        content_type: "text/javascript; charset=utf-8",
        body: SPONSORED_SCRIPT.to_owned(),
    }];
    let mut actions = Vec::new();
    for (profile, tab_id) in PROFILES.iter().cycle().zip(1..=tab_count) {
        let site = (tab_id - 1) % WEB_ORIGINS + 1;
        let origin = format!("https://petal-site-{site}.test");
        if tab_id <= WEB_ORIGINS {
            responses.push(ReplayResponse {
                url: format!("{origin}/common.css"),
                content_type: "text/css; charset=utf-8",
                body: STYLES.to_owned(),
            });
            responses.push(ReplayResponse {
                url: format!("{origin}/content.js"),
                content_type: "text/javascript; charset=utf-8",
                body: CONTENT_SCRIPT.to_owned(),
            });
        }

        let url = format!("{origin}/{profile}/{tab_id}");
        responses.push(ReplayResponse {
            url: url.clone(),
            content_type: "text/html; charset=utf-8",
            body: format!(
                r#"<!doctype html><html lang="en"><meta charset="utf-8">
                <title>Petal {profile} {tab_id}</title>
                <link rel="icon" href="data:,">
                <link rel="stylesheet" href="/common.css">
                <body data-profile="{profile}"><header>Petal benchmark fixture</header>
                <main></main><aside class="sponsored"></aside>
                <script defer src="/content.js"></script>
                <script defer src="https://{AD_HOST}/slot.js"></script></body></html>"#
            ),
        });
        actions.push(ReplayAction::OpenTab {
            tab_id,
            url,
            foreground: tab_id == 1,
        });
        actions.push(ReplayAction::AwaitLoad { tab_id });
    }

    // Revisit two background documents, then leave the same tab in front in both treatments.
    if tab_count > 1 {
        for tab_id in [tab_count / 2, tab_count] {
            actions.push(ReplayAction::ActivateTab { tab_id });
            actions.push(ReplayAction::ScrollTab { tab_id, y_px: 480 });
        }
        actions.push(ReplayAction::ActivateTab { tab_id: 1 });
    }
    actions.push(ReplayAction::ScrollTab {
        tab_id: 1,
        y_px: 640,
    });

    WorkloadSpec {
        id,
        label,
        network: NetworkPolicy::ReplayOnly,
        adblock_probe_host: Some(AD_HOST),
        responses,
        actions,
    }
}

/// Build one independently shuffled complete matrix for each trial repetition.
///
/// Every block contains exactly one trial per configured browser, workload, and mode.
/// Sample timing and eventual observations have no influence on the order.
pub fn plan(config: &BenchmarkRunConfig) -> Vec<RunCase> {
    let mut order = Vec::new();
    let mut random = SplitMix64(config.seed);

    for run in 1..=config.runs {
        let start = order.len();
        for &browser in &config.browsers {
            for &workload in &config.workloads {
                for &matrix in &config.matrix_modes {
                    order.push(RunCase {
                        workload,
                        browser,
                        matrix,
                        run,
                    });
                }
            }
        }

        let block = &mut order[start..];
        for index in (1..block.len()).rev() {
            block.swap(index, random.below(index + 1));
        }
    }

    order
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    fn below(&mut self, exclusive: usize) -> usize {
        let bound = u64::try_from(exclusive).expect("supported targets have at most 64-bit usize");
        // Discard the partial bucket so every index has an equal number of source values.
        let threshold = bound.wrapping_neg() % bound;
        loop {
            let value = self.next();
            if value >= threshold {
                return usize::try_from(value % bound).expect("the index is below a usize bound");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::types::{BenchmarkMode, BrowserTarget, DualMatrixMode};

    fn config(seed: u64) -> BenchmarkRunConfig {
        BenchmarkRunConfig {
            mode: BenchmarkMode::Mock,
            workloads: WorkloadId::ALL.to_vec(),
            browsers: vec![BrowserTarget::Petal, BrowserTarget::Firefox],
            matrix_modes: DualMatrixMode::ALL.to_vec(),
            runs: 5,
            seed,
            warmup_ms: 0,
            samples_per_run: 1,
            sample_interval_ms: 0,
            replay_driver: None,
            replay_args: Vec::new(),
            timeout_secs: 5,
        }
    }

    #[test]
    fn idle_opens_only_local_home_with_all_requests_disabled() {
        let idle = workload(WorkloadId::IdleStartup);
        assert_eq!(idle.network, NetworkPolicy::Disabled);
        assert!(idle.responses.is_empty());
        assert!(idle.adblock_probe_host.is_none());
        assert_eq!(idle.actions, [ReplayAction::OpenNativeHome]);
    }

    #[test]
    fn each_web_fixture_has_exact_responses_and_finishes_with_one_foreground_tab() {
        for (id, tab_count) in [
            (WorkloadId::OneActiveTab, 1),
            (WorkloadId::TenMixedTabs, 10),
            (WorkloadId::ThirtyMixedTabs, 30),
        ] {
            let spec = workload(id);
            let urls: BTreeSet<_> = spec.responses.iter().map(|r| r.url.as_str()).collect();
            assert_eq!(urls.len(), spec.responses.len());
            assert_eq!(spec.network, NetworkPolicy::ReplayOnly);
            assert!(urls.contains("https://ads.petal-bench.test/slot.js"));
            let mut opened = BTreeSet::new();
            let mut foreground_tab = 0;
            let mut loaded = BTreeSet::new();
            for action in spec.actions {
                match action {
                    ReplayAction::OpenTab {
                        tab_id,
                        url,
                        foreground,
                    } => {
                        assert!(urls.contains(url.as_str()));
                        assert!(opened.insert(tab_id));
                        if foreground {
                            foreground_tab = tab_id;
                        }
                    }
                    ReplayAction::AwaitLoad { tab_id } => {
                        assert!(opened.contains(&tab_id));
                        assert!(loaded.insert(tab_id));
                    }
                    ReplayAction::ActivateTab { tab_id } => {
                        assert!(loaded.contains(&tab_id));
                        foreground_tab = tab_id;
                    }
                    ReplayAction::ScrollTab { tab_id, y_px } => {
                        assert_eq!(foreground_tab, tab_id);
                        assert!(y_px > 0);
                    }
                    ReplayAction::OpenNativeHome => panic!("web fixture must open web tabs"),
                }
            }
            assert_eq!(opened, (1..=tab_count).collect());
            assert_eq!(opened, loaded);
            assert_eq!(foreground_tab, 1);
        }
    }

    #[test]
    fn trial_blocks_are_reproducible_complete_and_randomized() {
        let config = config(31);
        let order = plan(&config);
        assert_eq!(order, plan(&config));
        assert_ne!(order, plan(&BenchmarkRunConfig { seed: 32, ..config }));

        let cells: BTreeSet<_> = BrowserTarget::ALL
            .into_iter()
            .filter(|browser| matches!(browser, BrowserTarget::Petal | BrowserTarget::Firefox))
            .flat_map(|browser| {
                WorkloadId::ALL.into_iter().flat_map(move |workload| {
                    DualMatrixMode::ALL
                        .into_iter()
                        .map(move |matrix| (browser, workload, matrix))
                })
            })
            .collect();
        assert_eq!(order.len(), 5 * cells.len());
        for (index, block) in (1..=5).zip(order.chunks_exact(cells.len())) {
            assert!(block.iter().all(|case| case.run == index));
            let actual: BTreeSet<_> = block
                .iter()
                .map(|case| (case.browser, case.workload, case.matrix))
                .collect();
            assert_eq!(actual, cells);
        }
    }
}
