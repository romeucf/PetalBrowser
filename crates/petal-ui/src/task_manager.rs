//! Native CPU-rendered Task Manager (`Shift+Esc`, Section `5B.13`).
//!
//! Provides a thread-affine, zero-GPU, zero-WebView process and tab telemetry model
//! backed by [`petal_metrics::TreeMemorySummary`] and [`petal_core::PSS_TARGETS`].

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::fmt::Write as _;

use petal_core::{PSS_TARGETS, TabId, TabLifecycleState, ThreadAffinityGuard};
use petal_metrics::{ProcessKind, ProcessMemorySnapshot, TreeMemorySummary, bytes_to_mib};

use crate::model::{UiCommand, UiError};

/// Global keyboard shortcut that toggles the native Task Manager window.
pub const TASK_MANAGER_SHORTCUT: &str = "Shift+Esc";

/// Default polling/refresh cadence in milliseconds when the Task Manager is open.
pub const TASK_MANAGER_DEFAULT_REFRESH_MS: u64 = 1_000;

/// Sortable columns displayed in the native Task Manager table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TaskManagerSortColumn {
    /// Proportional Set Size (`pss_bytes`), default descending sort column.
    #[default]
    Memory,
    /// Private Working Set (`private_working_set_bytes`).
    PrivateWorkingSet,
    /// Unified Memory Architecture shared GPU RAM (`gpu_uma_bytes`).
    GpuUma,
    /// CPU utilization in tenths of a percent (`cpu_percent_tenths`).
    Cpu,
    /// OS process identifier (`pid`).
    Pid,
    /// Human-readable process/tab label (`label`).
    Name,
}

impl TaskManagerSortColumn {
    /// Returns the default sort direction when switching to this column.
    pub const fn default_direction(self) -> SortDirection {
        match self {
            Self::Memory | Self::PrivateWorkingSet | Self::GpuUma | Self::Cpu => {
                SortDirection::Descending
            }
            Self::Pid | Self::Name => SortDirection::Ascending,
        }
    }
}

/// Sort direction applied to [`TaskManagerSortColumn`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SortDirection {
    /// Smallest / lexicographically earliest first.
    Ascending,
    /// Largest / lexicographically latest first.
    #[default]
    Descending,
}

impl SortDirection {
    /// Returns the opposite sort direction.
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Ascending => Self::Descending,
            Self::Descending => Self::Ascending,
        }
    }
}

/// Action emitted by the Task Manager control surface for the browser control plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskManagerAction {
    /// Terminate a non-root OS process by PID.
    EndProcess {
        /// Target OS process identifier.
        pid: u32,
    },
    /// Discard the bound tab's renderer while retaining navigation state in Rust.
    DiscardTab {
        /// Target control-plane tab identifier.
        tab_id: TabId,
    },
    /// Request an OS working-set trim on the target process.
    TrimProcessWorkingSet {
        /// Target OS process identifier.
        pid: u32,
    },
    /// Trigger an immediate process-tree memory sample refresh.
    RefreshNow,
    /// Close the Task Manager window.
    Close,
}

/// Formats a byte count as a human-readable MiB string (e.g. `"128.5 MiB"`).
pub fn format_memory_mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes_to_mib(bytes))
}

/// Formats CPU utilization given in tenths of a percent (e.g. `125` -> `"12.5%"`).
pub fn format_cpu_percent(tenths: u32) -> String {
    format!("{}.{}%", tenths / 10, tenths % 10)
}

/// Single process row rendered in the native CPU Task Manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskManagerRow {
    /// OS process identifier.
    pub pid: u32,
    /// Logical browser role of the process.
    pub kind: ProcessKind,
    /// Human-readable label (e.g. `"Browser"` or tab title).
    pub label: String,
    /// Bound tab identifier when this process hosts a web tab renderer.
    pub tab_id: Option<TabId>,
    /// Lifecycle state of the bound tab, if any.
    pub lifecycle_state: Option<TabLifecycleState>,
    /// Private physical working set in bytes.
    pub private_working_set_bytes: u64,
    /// Proportional Set Size in bytes.
    pub pss_bytes: u64,
    /// Shared UMA GPU memory in bytes.
    pub gpu_uma_bytes: u64,
    /// CPU utilization in tenths of a percent (`125` = `12.5%`).
    pub cpu_percent_tenths: u32,
    /// Whether the user is permitted to terminate this process (`false` for `Browser`).
    pub killable: bool,
}

impl TaskManagerRow {
    /// Builds a [`TaskManagerRow`] from a [`ProcessMemorySnapshot`] and optional tab binding.
    pub fn from_snapshot(
        snapshot: &ProcessMemorySnapshot,
        tab_binding: Option<(TabId, TabLifecycleState)>,
    ) -> Self {
        let (tab_id, lifecycle_state) = match tab_binding {
            Some((id, state)) => (Some(id), Some(state)),
            None => (None, None),
        };
        let label = if snapshot.label.is_empty() {
            snapshot.kind.label().to_owned()
        } else {
            snapshot.label.clone()
        };
        Self {
            pid: snapshot.pid,
            kind: snapshot.kind,
            label,
            tab_id,
            lifecycle_state,
            private_working_set_bytes: snapshot.private_working_set_bytes,
            pss_bytes: snapshot.pss_bytes,
            gpu_uma_bytes: snapshot.gpu_uma.gpu_shared_uma_bytes,
            cpu_percent_tenths: snapshot.cpu_percent_tenths,
            killable: snapshot.kind.is_killable(),
        }
    }

    /// Formats a byte count as a human-readable MiB string (e.g. `"128.5 MiB"`).
    pub fn format_memory_mib(bytes: u64) -> String {
        format_memory_mib(bytes)
    }

    /// Formats CPU utilization given in tenths of a percent (e.g. `125` -> `"12.5%"`).
    pub fn format_cpu_percent(tenths: u32) -> String {
        format_cpu_percent(tenths)
    }
}

/// Aggregated footer metrics displayed at the bottom of the Task Manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TaskManagerFooter {
    /// Total number of sampled processes.
    pub process_count: usize,
    /// Number of active [`ProcessKind::Renderer`] processes.
    pub renderer_count: u32,
    /// Total private working set across all processes in bytes.
    pub total_private_working_set_bytes: u64,
    /// Total Proportional Set Size across all processes in bytes.
    pub total_pss_bytes: u64,
    /// Total shared UMA GPU memory across all processes in bytes.
    pub total_gpu_uma_bytes: u64,
    /// `true` when total PSS is within the 30-tab 5% CI ceiling (`458.85 MB`).
    pub within_30_tab_ci_ceiling: bool,
}

/// Thread-affine, CPU-only state machine for the native Task Manager (`Shift+Esc`).
#[derive(Debug)]
pub struct TaskManagerWindow {
    guard: ThreadAffinityGuard,
    is_open: bool,
    rows: Vec<TaskManagerRow>,
    selected_pid: Option<u32>,
    sort_column: TaskManagerSortColumn,
    sort_direction: SortDirection,
    footer: TaskManagerFooter,
    pending_actions: Vec<TaskManagerAction>,
}

impl Default for TaskManagerWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskManagerWindow {
    /// Creates a closed [`TaskManagerWindow`] bound to the current OS thread.
    pub fn new() -> Self {
        Self {
            guard: ThreadAffinityGuard::current(),
            is_open: false,
            rows: Vec::new(),
            selected_pid: None,
            sort_column: TaskManagerSortColumn::Memory,
            sort_direction: SortDirection::Descending,
            footer: TaskManagerFooter::default(),
            pending_actions: Vec::new(),
        }
    }

    /// Toggles the Task Manager window in response to `Shift+Esc` / [`UiCommand::OpenTaskManager`].
    ///
    /// Returns the new `is_open` state.
    pub fn toggle_with_shift_esc(&mut self) -> bool {
        self.guard.assert_same_thread();
        if self.is_open {
            self.close();
        } else {
            self.open();
        }
        self.is_open
    }

    /// Handles a [`UiCommand`] if it targets the Task Manager; returns `true` when consumed.
    pub fn handle_ui_command(&mut self, command: &UiCommand) -> bool {
        self.guard.assert_same_thread();
        if matches!(command, UiCommand::OpenTaskManager) {
            self.toggle_with_shift_esc();
            true
        } else {
            false
        }
    }

    /// Opens the Task Manager window and queues an immediate refresh action.
    pub fn open(&mut self) {
        self.guard.assert_same_thread();
        self.is_open = true;
        self.pending_actions.push(TaskManagerAction::RefreshNow);
    }

    /// Closes the Task Manager window and queues a close action.
    pub fn close(&mut self) {
        self.guard.assert_same_thread();
        self.is_open = false;
        self.pending_actions.push(TaskManagerAction::Close);
    }

    /// Returns `true` when the Task Manager window is currently open.
    pub fn is_open(&self) -> bool {
        self.guard.assert_same_thread();
        self.is_open
    }

    /// Returns the current sorted process rows.
    pub fn rows(&self) -> &[TaskManagerRow] {
        self.guard.assert_same_thread();
        &self.rows
    }

    /// Returns the currently selected OS process ID, if any.
    pub fn selected_pid(&self) -> Option<u32> {
        self.guard.assert_same_thread();
        self.selected_pid
    }

    /// Returns the active sort column.
    pub fn sort_column(&self) -> TaskManagerSortColumn {
        self.guard.assert_same_thread();
        self.sort_column
    }

    /// Returns the active sort direction.
    pub fn sort_direction(&self) -> SortDirection {
        self.guard.assert_same_thread();
        self.sort_direction
    }

    /// Returns the aggregated footer summary.
    pub fn footer(&self) -> &TaskManagerFooter {
        self.guard.assert_same_thread();
        &self.footer
    }

    /// Rebuilds rows from a [`TreeMemorySummary`], preserves selection if present,
    /// applies the active sort order, and updates the footer against the 30-tab CI ceiling.
    pub fn update_from_tree(
        &mut self,
        summary: &TreeMemorySummary,
        tab_bindings: &[(u32, TabId, TabLifecycleState)],
    ) {
        self.guard.assert_same_thread();
        self.rows.clear();
        self.rows.reserve(summary.processes.len());

        for proc_snap in &summary.processes {
            let binding = tab_bindings
                .iter()
                .find(|(pid, _, _)| *pid == proc_snap.pid)
                .map(|(_, tab_id, state)| (*tab_id, *state));
            self.rows
                .push(TaskManagerRow::from_snapshot(proc_snap, binding));
        }

        if let Some(selected) = self.selected_pid
            && !self.rows.iter().any(|row| row.pid == selected)
        {
            self.selected_pid = None;
        }

        self.sort_rows();

        let within_ceiling = summary.total_pss_mb() <= PSS_TARGETS[3].ci_max_pss_mb();
        self.footer = TaskManagerFooter {
            process_count: summary.process_count,
            renderer_count: summary.renderer_count,
            total_private_working_set_bytes: summary.total_private_working_set_bytes,
            total_pss_bytes: summary.total_pss_bytes,
            total_gpu_uma_bytes: summary.total_gpu_uma_bytes,
            within_30_tab_ci_ceiling: within_ceiling,
        };
    }

    /// Changes or toggles the active sort column and re-sorts current rows.
    pub fn set_sort(&mut self, column: TaskManagerSortColumn) {
        self.guard.assert_same_thread();
        if self.sort_column == column {
            self.sort_direction = self.sort_direction.toggled();
        } else {
            self.sort_column = column;
            self.sort_direction = column.default_direction();
        }
        self.sort_rows();
    }

    /// Selects the row matching `pid`, returning `true` if the PID exists in current rows.
    pub fn select_pid(&mut self, pid: u32) -> bool {
        self.guard.assert_same_thread();
        if self.rows.iter().any(|row| row.pid == pid) {
            self.selected_pid = Some(pid);
            true
        } else {
            false
        }
    }

    /// Emits [`TaskManagerAction::EndProcess`] for the selected non-browser process.
    ///
    /// Strictly rejects terminating [`ProcessKind::Browser`].
    pub fn end_selected_process(&mut self) -> Result<TaskManagerAction, UiError> {
        self.guard.assert_same_thread();
        let row = self.selected_row()?;
        if row.kind == ProcessKind::Browser || !row.killable {
            return Err(UiError::InvalidGeometry(format!(
                "cannot terminate root Browser process (pid {})",
                row.pid
            )));
        }
        let action = TaskManagerAction::EndProcess { pid: row.pid };
        self.pending_actions.push(action);
        Ok(action)
    }

    /// Emits [`TaskManagerAction::TrimProcessWorkingSet`] for the selected process.
    pub fn trim_selected_process(&mut self) -> Result<TaskManagerAction, UiError> {
        self.guard.assert_same_thread();
        let row = self.selected_row()?;
        let action = TaskManagerAction::TrimProcessWorkingSet { pid: row.pid };
        self.pending_actions.push(action);
        Ok(action)
    }

    /// Emits [`TaskManagerAction::DiscardTab`] when the selected row is bound to a non-discarded tab.
    pub fn discard_selected_tab(&mut self) -> Result<TaskManagerAction, UiError> {
        self.guard.assert_same_thread();
        let row = self.selected_row()?;
        let tab_id = row.tab_id.ok_or_else(|| {
            UiError::InvalidGeometry(format!(
                "selected process pid {} is not bound to a tab",
                row.pid
            ))
        })?;
        if row.lifecycle_state == Some(TabLifecycleState::Discarded) {
            return Err(UiError::InvalidGeometry(format!(
                "tab {} is already discarded",
                tab_id.get()
            )));
        }
        let action = TaskManagerAction::DiscardTab { tab_id };
        self.pending_actions.push(action);
        Ok(action)
    }

    /// Drains all queued [`TaskManagerAction`] events since the previous call.
    pub fn drain_actions(&mut self) -> Vec<TaskManagerAction> {
        self.guard.assert_same_thread();
        std::mem::take(&mut self.pending_actions)
    }

    /// Always returns `true`: the Task Manager is strictly CPU-rendered with zero GPU/WebView contexts.
    pub fn uses_cpu_rendering_only(&self) -> bool {
        self.guard.assert_same_thread();
        true
    }

    /// Renders a deterministic lightweight CPU text table for accessibility, diagnostics, and tests.
    pub fn render_text_table(&self) -> String {
        self.guard.assert_same_thread();
        let mut out = String::with_capacity(512);
        let _ = writeln!(
            out,
            "Task Manager ({TASK_MANAGER_SHORTCUT}) [open={}, sort={:?}/{:?}]",
            self.is_open, self.sort_column, self.sort_direction
        );
        let _ = writeln!(
            out,
            "SEL | PID    | KIND         | LABEL                | PSS        | PRIV WS    | GPU UMA    | CPU    | TAB"
        );
        for row in &self.rows {
            let marker = if self.selected_pid == Some(row.pid) {
                ">"
            } else {
                " "
            };
            let tab_col = match (row.tab_id, row.lifecycle_state) {
                (Some(id), Some(state)) => format!("#{} ({state:?})", id.get()),
                (Some(id), None) => format!("#{}", id.get()),
                (None, _) => "-".to_owned(),
            };
            let _ = writeln!(
                out,
                " {marker}  | {:<6} | {:<12} | {:<20} | {:>10} | {:>10} | {:>10} | {:>6} | {tab_col}",
                row.pid,
                row.kind.label(),
                row.label,
                format_memory_mib(row.pss_bytes),
                format_memory_mib(row.private_working_set_bytes),
                format_memory_mib(row.gpu_uma_bytes),
                format_cpu_percent(row.cpu_percent_tenths),
            );
        }
        let _ = write!(
            out,
            "Footer: processes={} renderers={} pss={} priv_ws={} gpu_uma={} within_30_tab_ci={}",
            self.footer.process_count,
            self.footer.renderer_count,
            format_memory_mib(self.footer.total_pss_bytes),
            format_memory_mib(self.footer.total_private_working_set_bytes),
            format_memory_mib(self.footer.total_gpu_uma_bytes),
            self.footer.within_30_tab_ci_ceiling,
        );
        out
    }

    fn selected_row(&self) -> Result<&TaskManagerRow, UiError> {
        let pid = self
            .selected_pid
            .ok_or_else(|| UiError::InvalidGeometry("no process selected".to_owned()))?;
        self.rows
            .iter()
            .find(|row| row.pid == pid)
            .ok_or_else(|| UiError::InvalidGeometry(format!("selected pid {pid} not found")))
    }

    fn sort_rows(&mut self) {
        let column = self.sort_column;
        let direction = self.sort_direction;
        self.rows
            .sort_by(|a, b| compare_rows(a, b, column, direction));
    }
}

fn compare_rows(
    a: &TaskManagerRow,
    b: &TaskManagerRow,
    column: TaskManagerSortColumn,
    direction: SortDirection,
) -> Ordering {
    let primary = match column {
        TaskManagerSortColumn::Memory => a.pss_bytes.cmp(&b.pss_bytes),
        TaskManagerSortColumn::PrivateWorkingSet => a
            .private_working_set_bytes
            .cmp(&b.private_working_set_bytes),
        TaskManagerSortColumn::GpuUma => a.gpu_uma_bytes.cmp(&b.gpu_uma_bytes),
        TaskManagerSortColumn::Cpu => a.cpu_percent_tenths.cmp(&b.cpu_percent_tenths),
        TaskManagerSortColumn::Pid => a.pid.cmp(&b.pid),
        TaskManagerSortColumn::Name => a.label.cmp(&b.label),
    };
    let ordered = match direction {
        SortDirection::Ascending => primary,
        SortDirection::Descending => primary.reverse(),
    };
    ordered.then_with(|| a.pid.cmp(&b.pid))
}

#[cfg(test)]
mod tests {
    use petal_metrics::GpuUmaSnapshot;

    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn make_snapshot(
        pid: u32,
        kind: ProcessKind,
        label: &str,
        pss_mib: u64,
        priv_ws_mib: u64,
        gpu_uma_mib: u64,
        cpu_tenths: u32,
    ) -> ProcessMemorySnapshot {
        ProcessMemorySnapshot {
            pid,
            parent_pid: Some(100),
            kind,
            label: label.to_owned(),
            private_working_set_bytes: priv_ws_mib * MIB,
            working_set_bytes: pss_mib * MIB,
            pss_bytes: pss_mib * MIB,
            uss_bytes: priv_ws_mib * MIB,
            private_commit_bytes: priv_ws_mib * MIB,
            shared_bytes: 0,
            gpu_uma: GpuUmaSnapshot {
                pid,
                backend: "win32-uma-dxgi",
                is_unified_memory: true,
                gpu_dedicated_bytes: 0,
                gpu_shared_uma_bytes: gpu_uma_mib * MIB,
                gpu_purgeable_bytes: 0,
            },
            cpu_percent_tenths: cpu_tenths,
            sampled_at_ms: 1_000,
            collector: "win32-ex2",
        }
    }

    fn sample_tree() -> TreeMemorySummary {
        TreeMemorySummary::from_snapshots(
            100,
            vec![
                make_snapshot(100, ProcessKind::Browser, "Petal Browser", 64, 52, 4, 15),
                make_snapshot(200, ProcessKind::Gpu, "GPU Process", 38, 28, 32, 42),
                make_snapshot(301, ProcessKind::Renderer, "Tab: Docs", 120, 110, 6, 85),
                make_snapshot(302, ProcessKind::Renderer, "Tab: News", 80, 72, 2, 12),
                make_snapshot(400, ProcessKind::Network, "Network Service", 24, 20, 0, 5),
            ],
        )
    }

    #[test]
    fn shift_esc_and_ui_command_toggle_window() {
        let mut tm = TaskManagerWindow::new();
        assert!(!tm.is_open());
        assert!(tm.uses_cpu_rendering_only());
        assert_eq!(TASK_MANAGER_SHORTCUT, "Shift+Esc");
        assert_eq!(TASK_MANAGER_DEFAULT_REFRESH_MS, 1_000);

        assert!(tm.toggle_with_shift_esc());
        assert!(tm.is_open());
        assert_eq!(tm.drain_actions(), vec![TaskManagerAction::RefreshNow]);

        assert!(tm.handle_ui_command(&UiCommand::OpenTaskManager));
        assert!(!tm.is_open());
        assert_eq!(tm.drain_actions(), vec![TaskManagerAction::Close]);
        assert!(!tm.handle_ui_command(&UiCommand::NewTab));
    }

    #[test]
    fn sorting_across_all_columns_and_toggling_direction() {
        let mut tm = TaskManagerWindow::new();
        let tree = sample_tree();
        let bindings = [(301, TabId::new(1), TabLifecycleState::Active)];
        tm.update_from_tree(&tree, &bindings);

        // Default sort: Memory Descending (301:120, 302:80, 100:64, 200:38, 400:24)
        let pids: Vec<u32> = tm.rows().iter().map(|r| r.pid).collect();
        assert_eq!(pids, vec![301, 302, 100, 200, 400]);

        // Toggle same column -> Ascending
        tm.set_sort(TaskManagerSortColumn::Memory);
        assert_eq!(tm.sort_direction(), SortDirection::Ascending);
        let pids: Vec<u32> = tm.rows().iter().map(|r| r.pid).collect();
        assert_eq!(pids, vec![400, 200, 100, 302, 301]);

        // GpuUma -> defaults to Descending (GPU 32, Tab:Docs 6, Browser 4, Tab:News 2, Net 0)
        tm.set_sort(TaskManagerSortColumn::GpuUma);
        assert_eq!(tm.sort_direction(), SortDirection::Descending);
        assert_eq!(tm.rows()[0].pid, 200);

        // Cpu -> defaults to Descending (301: 8.5%, 200: 4.2%, 100: 1.5%, 302: 1.2%, 400: 0.5%)
        tm.set_sort(TaskManagerSortColumn::Cpu);
        assert_eq!(tm.rows()[0].pid, 301);

        // PrivateWorkingSet -> defaults to Descending
        tm.set_sort(TaskManagerSortColumn::PrivateWorkingSet);
        assert_eq!(tm.rows()[0].pid, 301);

        // Pid -> defaults to Ascending
        tm.set_sort(TaskManagerSortColumn::Pid);
        assert_eq!(tm.sort_direction(), SortDirection::Ascending);
        let pids: Vec<u32> = tm.rows().iter().map(|r| r.pid).collect();
        assert_eq!(pids, vec![100, 200, 301, 302, 400]);

        // Name -> defaults to Ascending
        tm.set_sort(TaskManagerSortColumn::Name);
        assert_eq!(tm.sort_direction(), SortDirection::Ascending);
        assert_eq!(tm.rows()[0].label, "GPU Process");
    }

    #[test]
    fn browser_root_kill_is_strictly_rejected() {
        let mut tm = TaskManagerWindow::new();
        let tree = sample_tree();
        tm.update_from_tree(&tree, &[]);

        assert!(tm.select_pid(100));
        let err = tm.end_selected_process().unwrap_err();
        assert!(matches!(err, UiError::InvalidGeometry(_)));
        assert!(tm.drain_actions().is_empty());

        // Trimming working set on Browser process is still allowed.
        let trim = tm.trim_selected_process().expect("trim should succeed");
        assert_eq!(trim, TaskManagerAction::TrimProcessWorkingSet { pid: 100 });
        assert_eq!(tm.drain_actions(), vec![trim]);
    }

    #[test]
    fn renderer_kill_and_tab_discard_actions_and_selection_preservation() {
        let mut tm = TaskManagerWindow::new();
        let tree = sample_tree();
        let bindings = [
            (301, TabId::new(11), TabLifecycleState::Active),
            (302, TabId::new(12), TabLifecycleState::Discarded),
        ];
        tm.update_from_tree(&tree, &bindings);

        assert!(tm.select_pid(301));
        assert!(!tm.select_pid(9999));
        assert_eq!(tm.selected_pid(), Some(301));

        let discard = tm.discard_selected_tab().expect("active tab discardable");
        assert_eq!(
            discard,
            TaskManagerAction::DiscardTab {
                tab_id: TabId::new(11)
            }
        );

        let end = tm.end_selected_process().expect("renderer killable");
        assert_eq!(end, TaskManagerAction::EndProcess { pid: 301 });
        assert_eq!(tm.drain_actions(), vec![discard, end]);

        // Already-discarded tab cannot be discarded again.
        assert!(tm.select_pid(302));
        assert!(tm.discard_selected_tab().is_err());

        // Selection preserved across refresh if PID remains, cleared if PID disappears.
        tm.update_from_tree(&tree, &bindings);
        assert_eq!(tm.selected_pid(), Some(302));

        let smaller = TreeMemorySummary::from_snapshots(
            100,
            vec![make_snapshot(
                100,
                ProcessKind::Browser,
                "Petal Browser",
                64,
                52,
                4,
                15,
            )],
        );
        tm.update_from_tree(&smaller, &[]);
        assert_eq!(tm.selected_pid(), None);
    }

    #[test]
    fn uma_gpu_display_and_footer_aggregation() {
        let mut tm = TaskManagerWindow::new();
        let tree = sample_tree();
        tm.update_from_tree(&tree, &[(301, TabId::new(1), TabLifecycleState::Active)]);
        assert!(tm.select_pid(200));

        let footer = tm.footer();
        assert_eq!(footer.process_count, 5);
        assert_eq!(footer.renderer_count, 2);
        assert_eq!(footer.total_pss_bytes, (64 + 38 + 120 + 80 + 24) * MIB);
        assert_eq!(
            footer.total_private_working_set_bytes,
            (52 + 28 + 110 + 72 + 20) * MIB
        );
        assert_eq!(footer.total_gpu_uma_bytes, (4 + 32 + 6 + 2) * MIB);
        assert!(footer.within_30_tab_ci_ceiling);

        assert_eq!(format_memory_mib(32 * MIB), "32.0 MiB");
        assert_eq!(format_cpu_percent(42), "4.2%");

        let rendered = tm.render_text_table();
        assert!(rendered.contains("GPU Process"));
        assert!(rendered.contains("32.0 MiB"));
        assert!(rendered.contains("within_30_tab_ci=true"));

        // Exceeding 30-tab CI ceiling (458.85 MB) flips footer flag to false.
        let over_budget = TreeMemorySummary::from_snapshots(
            100,
            vec![make_snapshot(
                100,
                ProcessKind::Browser,
                "Petal Browser",
                460,
                450,
                0,
                10,
            )],
        );
        tm.update_from_tree(&over_budget, &[]);
        assert!(!tm.footer().within_30_tab_ci_ceiling);
    }
}
