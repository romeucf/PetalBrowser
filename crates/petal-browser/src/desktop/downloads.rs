//! Browser-side download state and command routing.

use super::{
    download_jobs::{DownloadJobs, FileAction, Outcome, Retry},
    timestamp,
};
use petal_core::{
    DownloadRecord, EngineAdapter, TabId, engine::DownloadControl, features::DownloadState,
};
use petal_engine_webview2::DownloadNotice;
use petal_storage::{StorageHandle, StorageWriteOp};
use petal_ui::{
    DownloadAction, DownloadClearScope, DownloadViewItem, DownloadViewStatus, DownloadsFeedback,
    UiCommand,
    platform::win32::{DesktopChrome, copy_text_to_clipboard},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, mpsc::Sender},
    time::{Duration, Instant},
};

type Result<T> = super::Result<T>;

struct Undo {
    entries: Vec<Arc<DownloadViewItem>>,
    deadline: Instant,
}

pub(super) struct Downloads {
    pub(super) entries: Vec<Arc<DownloadViewItem>>,
    jobs: DownloadJobs,
    next_id: u64,
    retry_controls: BTreeMap<u64, (u64, Sender<DownloadControl>)>,
    checking: bool,
    pending_delete: BTreeSet<u64>,
    retired_operations: BTreeSet<u64>,
    loading: bool,
    changed_during_load: BTreeSet<String>,
    feedback: [Option<DownloadsFeedback>; 2],
    undo: [Option<Undo>; 2],
}

impl Downloads {
    pub(super) fn new(storage: &StorageHandle) -> Self {
        let jobs = DownloadJobs::new();
        let report = jobs.reporter.clone();
        let load = storage.request_downloads(usize::MAX, move |result| {
            report.send(Outcome::History(result.map_err(|error| error.to_string())));
        });
        let mut state = Self {
            entries: Vec::new(),
            jobs,
            next_id: 1,
            retry_controls: BTreeMap::new(),
            checking: false,
            pending_delete: BTreeSet::new(),
            retired_operations: BTreeSet::new(),
            loading: load.is_ok(),
            changed_during_load: BTreeSet::new(),
            feedback: [None, None],
            undo: [None, None],
        };
        if let Err(error) = load {
            state.toast(false, format!("Couldn't load downloads: {error}"));
        }
        state
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub(super) fn feedback(&self, private: bool) -> Option<DownloadsFeedback> {
        self.feedback[usize::from(private)].clone()
    }

    pub(super) fn toast(&mut self, private: bool, message: String) {
        self.feedback[usize::from(private)] = Some(DownloadsFeedback {
            message,
            expires_at: Instant::now() + Duration::from_secs(5),
            undo: false,
        });
    }

    pub(super) fn refresh(&mut self) -> Result<()> {
        if !self.checking {
            let paths: Vec<_> = self
                .entries
                .iter()
                .filter(|row| row.can_open() || row.status == DownloadViewStatus::Missing)
                .map(|row| (row.id, row.target_path.clone()))
                .collect();
            self.checking = !paths.is_empty();
            if let Err(error) = self.jobs.check(paths) {
                self.checking = false;
                return Err(error.into());
            }
        }
        Ok(())
    }

    pub(super) fn notice(&mut self, storage: &StorageHandle, notice: DownloadNotice) {
        if self.retired_operations.contains(&notice.download_id) {
            return;
        }
        let private = notice.private;
        let status = match &notice.state {
            DownloadState::Completed => DownloadViewStatus::Completed,
            DownloadState::Queued | DownloadState::InProgress => DownloadViewStatus::InProgress,
            DownloadState::Paused => DownloadViewStatus::Paused,
            DownloadState::Cancelled => DownloadViewStatus::Canceled,
            DownloadState::Failed(_) => DownloadViewStatus::Failed,
        };
        if !notice.target_path.is_empty() {
            self.entries.retain(|row| {
                let replaced = row.private == private
                    && row.target_path == notice.target_path
                    && row.operation_id != Some(notice.download_id)
                    && !row.status.is_active()
                    && !self.pending_delete.contains(&row.id);
                if replaced && let Some(id) = row.operation_id {
                    self.retired_operations.insert(id);
                }
                !replaced
            });
        }
        let position = self
            .entries
            .iter()
            .position(|row| row.operation_id == Some(notice.download_id));
        let now = timestamp();
        let old = position.map(|pos| self.entries[pos].clone());
        let path_changed = old
            .as_ref()
            .is_some_and(|row| row.target_path != notice.target_path);
        let changed = old.as_ref().is_none_or(|row| row.status != status) || path_changed;
        let started = old.as_ref().map_or(now, |row| row.started_at_secs);
        let date = if status == DownloadViewStatus::Completed {
            old.as_ref()
                .filter(|row| row.status == status)
                .map_or(now, |row| row.timestamp_secs)
        } else {
            started
        };
        let filename = Path::new(&notice.target_path)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("download")
            .to_owned();
        let entry = Arc::new(DownloadViewItem {
            id: old.as_ref().map_or_else(|| self.next_id(), |row| row.id),
            operation_id: Some(notice.download_id),
            can_resume: notice.can_resume,
            private,
            filename,
            url: notice.url,
            target_path: notice.target_path,
            mime_type: notice.mime_type,
            started_at_secs: started,
            timestamp_secs: date,
            bytes_received: notice.bytes_received,
            total_bytes: notice.total_bytes,
            bytes_per_second: notice.bytes_per_second,
            status,
        });
        if let Some(pos) = position {
            self.entries[pos] = entry.clone();
        } else {
            self.entries.insert(0, entry.clone());
        }
        if changed && !private && !entry.target_path.is_empty() {
            if self.loading {
                self.changed_during_load.insert(entry.target_path.clone());
            }
            let mut writes = Vec::with_capacity(2);
            if let Some(previous) = old.filter(|_| path_changed) {
                writes.push(StorageWriteOp::DeleteDownloads(vec![
                    previous.target_path.clone(),
                ]));
            }
            writes.push(StorageWriteOp::UpsertDownload(record(&entry)));
            if let Err(error) = storage.try_enqueue_write_batch(writes) {
                self.toast(private, format!("Couldn't save download history: {error}"));
            }
        }
        if !status.is_active() {
            self.retry_controls.remove(&notice.download_id);
        }
        if changed && let DownloadState::Failed(reason) = notice.state {
            self.toast(private, format!("Download interrupted: {reason}"));
        }
    }

    pub(super) fn command(
        &mut self,
        storage: &StorageHandle,
        engine: &mut dyn EngineAdapter,
        chrome: &DesktopChrome,
        tab: TabId,
        private: bool,
        command: UiCommand,
    ) {
        if let Err(error) = self.try_command(storage, engine, chrome, tab, private, command) {
            self.toast(private, error.to_string());
        }
    }

    fn try_command(
        &mut self,
        storage: &StorageHandle,
        engine: &mut dyn EngineAdapter,
        chrome: &DesktopChrome,
        tab: TabId,
        private: bool,
        command: UiCommand,
    ) -> Result<()> {
        match command {
            UiCommand::OpenDownload(path) => {
                let id = self
                    .entries
                    .iter()
                    .find(|row| row.private == private && row.target_path == path)
                    .map(|row| row.id)
                    .ok_or("The download is no longer in the list")?;
                self.row_action(
                    storage,
                    engine,
                    chrome,
                    tab,
                    private,
                    id,
                    DownloadAction::Open,
                )
            }
            UiCommand::DownloadAction(id, action) => {
                self.row_action(storage, engine, chrome, tab, private, id, action)
            }
            UiCommand::ClearDownloads(scope) => {
                if self.loading {
                    return Err("Download history is still loading. Try again in a moment.".into());
                }
                let ids = self
                    .entries
                    .iter()
                    .filter(|row| row.private == private && in_scope(row.status, scope))
                    .map(|row| row.id)
                    .collect();
                self.remove(storage, private, &ids, true)
            }
            UiCommand::UndoDownloads => self.undo(storage, private),
            UiCommand::RefreshDownloads => self.refresh(),
            UiCommand::OpenDownloadsFolder => {
                self.jobs.action(
                    None,
                    engine
                        .download_directory()
                        .unwrap_or(Path::new(""))
                        .to_path_buf(),
                    FileAction::Folder,
                )?;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn row_action(
        &mut self,
        storage: &StorageHandle,
        engine: &mut dyn EngineAdapter,
        chrome: &DesktopChrome,
        tab: TabId,
        private: bool,
        id: u64,
        action: DownloadAction,
    ) -> Result<()> {
        use DownloadAction as Action;
        let row = self
            .entries
            .iter()
            .find(|row| row.id == id && row.private == private)
            .cloned()
            .ok_or("The download is no longer in the list")?;
        match action {
            Action::Pause | Action::Resume | Action::Cancel => {
                let control = match action {
                    Action::Pause if row.status == DownloadViewStatus::InProgress => {
                        DownloadControl::Pause
                    }
                    Action::Resume
                        if row.status == DownloadViewStatus::Paused && row.can_resume =>
                    {
                        DownloadControl::Resume
                    }
                    Action::Cancel if row.status.is_active() => DownloadControl::Cancel,
                    _ => return Err("This action is no longer available for the transfer".into()),
                };
                let operation = row
                    .operation_id
                    .ok_or("This download is no longer active")?;
                if let Some((_, tx)) = self.retry_controls.get(&operation) {
                    tx.send(control)
                        .map_err(|_| "This transfer has already ended")?;
                } else {
                    engine.control_download(operation, control)?;
                }
            }
            Action::Retry if row.can_retry() => {
                if self
                    .retry_controls
                    .values()
                    .any(|(source, _)| *source == row.id)
                {
                    return Err("A retry for this download is already running".into());
                }
                if self.retry_controls.len() >= 4 {
                    return Err(
                        "Four retries are already running. Try again when one finishes.".into(),
                    );
                }
                let id = self.next_id() | (1 << 63);
                let tx = self.jobs.retry(Retry {
                    id,
                    tab,
                    private,
                    filename: row.filename.clone(),
                    url: row.url.clone(),
                    folder: engine.download_directory().map(Path::to_path_buf),
                })?;
                self.retry_controls.insert(id, (row.id, tx));
                self.toast(private, "Starting download".into());
            }
            Action::CopyLink | Action::CopyPath => {
                let (value, message) = if action == Action::CopyLink {
                    (&row.url, "Download link copied")
                } else {
                    (&row.target_path, "File path copied")
                };
                if value.is_empty() || !copy_text_to_clipboard(value) {
                    return Err("Couldn't copy to the Windows clipboard".into());
                }
                self.toast(private, message.into());
            }
            Action::Remove if !row.status.is_active() => {
                return self.remove(storage, private, &BTreeSet::from([id]), true);
            }
            Action::Open | Action::Reveal | Action::DeleteFile if row.can_open() => {
                let operation = match action {
                    Action::Open => FileAction::Open,
                    Action::Reveal => FileAction::Reveal,
                    _ => {
                        if self.entries.iter().any(|other| {
                            other.target_path == row.target_path && other.status.is_active()
                        }) {
                            return Err("A transfer is still writing to this path".into());
                        }
                        if self.pending_delete.contains(&id)
                            || !chrome.confirm_download_deletion(&row)
                        {
                            return Ok(());
                        }
                        FileAction::Delete
                    }
                };
                self.jobs
                    .action(Some(id), PathBuf::from(&row.target_path), operation)?;
                if operation == FileAction::Delete {
                    self.pending_delete.insert(id);
                }
            }
            _ => return Err("This action is unavailable for the current download".into()),
        }
        Ok(())
    }

    fn remove(
        &mut self,
        storage: &StorageHandle,
        private: bool,
        ids: &BTreeSet<u64>,
        with_undo: bool,
    ) -> Result<()> {
        let removed: Vec<_> = self
            .entries
            .iter()
            .filter(|row| {
                ids.contains(&row.id)
                    && row.private == private
                    && !row.status.is_active()
                    && !self.pending_delete.contains(&row.id)
            })
            .cloned()
            .collect();
        if removed.is_empty() {
            return Ok(());
        }
        if !private {
            let paths = removed
                .iter()
                .filter(|row| {
                    !self.entries.iter().any(|other| {
                        !other.private
                            && other.target_path == row.target_path
                            && !ids.contains(&other.id)
                    })
                })
                .map(|row| row.target_path.clone())
                .collect();
            storage.try_enqueue_write_batch(vec![StorageWriteOp::DeleteDownloads(paths)])?;
            if self.loading {
                self.changed_during_load
                    .extend(removed.iter().map(|row| row.target_path.clone()));
            }
        }
        let removed_ids: BTreeSet<_> = removed.iter().map(|row| row.id).collect();
        self.retired_operations
            .extend(removed.iter().filter_map(|row| row.operation_id));
        self.entries.retain(|row| !removed_ids.contains(&row.id));
        if with_undo {
            let deadline = Instant::now() + Duration::from_secs(7);
            self.undo[usize::from(private)] = Some(Undo {
                entries: removed,
                deadline,
            });
            self.feedback[usize::from(private)] = Some(DownloadsFeedback {
                message: "Removed from downloads".into(),
                expires_at: deadline,
                undo: true,
            });
        } else {
            self.toast(private, "File deleted".into());
        }
        Ok(())
    }

    fn undo(&mut self, storage: &StorageHandle, private: bool) -> Result<()> {
        let idx = usize::from(private);
        let Some(undo) = self.undo[idx]
            .as_ref()
            .filter(|undo| Instant::now() < undo.deadline)
        else {
            return Ok(());
        };
        let current: BTreeSet<_> = self
            .entries
            .iter()
            .filter(|row| row.private == private)
            .map(|row| row.target_path.as_str())
            .collect();
        let restore: Vec<_> = undo
            .entries
            .iter()
            .filter(|row| !current.contains(row.target_path.as_str()))
            .cloned()
            .collect();
        if !private {
            storage.try_enqueue_write_batch(
                restore
                    .iter()
                    .map(|row| StorageWriteOp::UpsertDownload(record(row)))
                    .collect(),
            )?;
        }
        self.entries.extend(restore);
        self.entries
            .sort_by_key(|row| std::cmp::Reverse((row.started_at_secs, row.id)));
        self.undo[idx] = None;
        self.toast(private, "Downloads restored".into());
        Ok(())
    }

    pub(super) fn drain(&mut self, storage: &StorageHandle, showing_downloads: bool) -> bool {
        for undo in &mut self.undo {
            if undo
                .as_ref()
                .is_some_and(|value| Instant::now() >= value.deadline)
            {
                *undo = None;
            }
        }
        let mut changed = false;
        while let Ok(outcome) = self.jobs.results.try_recv() {
            changed = true;
            match outcome {
                Outcome::History(result) => {
                    self.loading = false;
                    match result {
                        Ok(entries) => {
                            let excluded = std::mem::take(&mut self.changed_during_load);
                            for saved in entries
                                .into_iter()
                                .filter(|row| !excluded.contains(&row.target_path))
                            {
                                let id = self.next_id();
                                self.entries.push(Arc::new(from_record(id, saved)));
                            }
                            if showing_downloads && let Err(error) = self.refresh() {
                                self.toast(false, error.to_string());
                            }
                        }
                        Err(error) => {
                            self.toast(false, format!("Couldn't load download history: {error}"));
                        }
                    }
                }
                Outcome::Checked(results) => {
                    self.checking = false;
                    let by_id: BTreeMap<_, _> = results
                        .into_iter()
                        .map(|(id, path, exists)| (id, (path, exists)))
                        .collect();
                    for row in &mut self.entries {
                        if let Some((path, exists)) = by_id.get(&row.id)
                            && row.target_path == *path
                            && matches!(
                                row.status,
                                DownloadViewStatus::Completed | DownloadViewStatus::Missing
                            )
                        {
                            let status = if *exists {
                                DownloadViewStatus::Completed
                            } else {
                                DownloadViewStatus::Missing
                            };
                            if row.status != status {
                                Arc::make_mut(row).status = status;
                            }
                        }
                    }
                }
                Outcome::Transfer(notice) => self.notice(storage, notice),
                Outcome::RetrySetupFailed(id, error) => {
                    let private = self
                        .retry_controls
                        .remove(&id)
                        .and_then(|(source, _)| self.entries.iter().find(|row| row.id == source))
                        .is_some_and(|row| row.private);
                    self.toast(private, format!("Couldn't start download: {error}"));
                }
                Outcome::Action { id, action, result } => {
                    self.finish_file_action(storage, id, action, result);
                }
            }
        }
        changed
    }

    fn finish_file_action(
        &mut self,
        storage: &StorageHandle,
        id: Option<u64>,
        action: FileAction,
        result: std::io::Result<()>,
    ) {
        let row = id.and_then(|id| self.entries.iter_mut().find(|row| row.id == id));
        let private = row.as_ref().is_some_and(|row| row.private);
        if let Some(id) = id
            && action == FileAction::Delete
        {
            self.pending_delete.remove(&id);
        }
        match result {
            Ok(()) if action == FileAction::Delete => {
                if let Some(id) = id
                    && let Err(error) = self.remove(storage, private, &BTreeSet::from([id]), false)
                {
                    if let Some(row) = self.entries.iter_mut().find(|row| row.id == id) {
                        Arc::make_mut(row).status = DownloadViewStatus::Missing;
                    }
                    self.toast(
                        private,
                        format!("File deleted. Couldn't update download history: {error}"),
                    );
                }
            }
            Ok(()) => {}
            Err(error) => {
                if error.kind() == std::io::ErrorKind::NotFound
                    && let Some(row) = row
                {
                    Arc::make_mut(row).status = DownloadViewStatus::Missing;
                }
                self.toast(
                    private,
                    format!("Couldn't complete the file action: {error}"),
                );
            }
        }
    }
}

fn in_scope(status: DownloadViewStatus, scope: DownloadClearScope) -> bool {
    use DownloadViewStatus as Status;
    !status.is_active()
        && match scope {
            DownloadClearScope::All => true,
            DownloadClearScope::Completed => matches!(status, Status::Completed | Status::Missing),
            DownloadClearScope::Failed => matches!(status, Status::Failed | Status::Canceled),
        }
}

fn from_record(id: u64, value: DownloadRecord) -> DownloadViewItem {
    DownloadViewItem {
        id,
        operation_id: None,
        can_resume: false,
        private: false,
        mime_type: value.mime_type,
        started_at_secs: value.started_at_secs,
        timestamp_secs: value.completed_at_secs.unwrap_or(value.started_at_secs),
        filename: value.filename,
        url: value.url,
        target_path: value.target_path,
        bytes_received: value.bytes_received,
        total_bytes: value.total_bytes,
        bytes_per_second: None,
        status: match value.state.as_str() {
            "completed" => DownloadViewStatus::Completed,
            "cancelled" | "canceled" => DownloadViewStatus::Canceled,
            _ => DownloadViewStatus::Failed,
        },
    }
}

fn record(row: &DownloadViewItem) -> DownloadRecord {
    let state = match row.status {
        DownloadViewStatus::InProgress => "in_progress",
        DownloadViewStatus::Paused => "paused",
        DownloadViewStatus::Completed | DownloadViewStatus::Missing => "completed",
        DownloadViewStatus::Failed => "failed",
        DownloadViewStatus::Canceled => "cancelled",
    };
    DownloadRecord {
        id: 0,
        url: row.url.clone(),
        filename: row.filename.clone(),
        target_path: row.target_path.clone(),
        mime_type: row.mime_type.clone(),
        bytes_received: row.bytes_received,
        total_bytes: row.total_bytes,
        state: state.into(),
        started_at_secs: row.started_at_secs,
        completed_at_secs: (state == "completed").then_some(row.timestamp_secs),
    }
}

#[cfg(test)]
mod tests {
    use super::{DownloadClearScope, DownloadViewStatus, Downloads, in_scope};
    use petal_core::{TabId, features::DownloadState};
    use petal_engine_webview2::DownloadNotice;
    use petal_storage::StorageHandle;
    use std::collections::BTreeSet;

    fn notice(id: u64, state: DownloadState) -> DownloadNotice {
        DownloadNotice {
            tab: TabId::new(1),
            download_id: id,
            private: false,
            can_resume: state == DownloadState::Paused,
            url: "https://downloads.example/file.zip?signature=abc".into(),
            target_path: format!("C:\\Downloads\\fixture-{id}.zip"),
            mime_type: "application/zip".into(),
            bytes_received: 8,
            total_bytes: Some(10),
            bytes_per_second: None,
            state,
        }
    }

    #[test]
    fn clear_and_undo_persist_inactive_rows_and_keep_transfers() {
        use DownloadState::{Cancelled, Completed, InProgress, Paused};
        let storage = StorageHandle::open_in_memory().expect("storage actor");
        let mut downloads = Downloads::new(&storage);
        for (index, status) in [Completed, InProgress, Paused, Cancelled]
            .into_iter()
            .enumerate()
        {
            downloads.notice(&storage, notice(index as u64 + 1, status));
        }
        let cancelled_id = downloads
            .entries
            .iter()
            .find(|row| row.status == DownloadViewStatus::Canceled)
            .expect("canceled row")
            .id;
        let ids: BTreeSet<_> = downloads
            .entries
            .iter()
            .filter(|row| in_scope(row.status, DownloadClearScope::All))
            .map(|row| row.id)
            .collect();
        downloads
            .remove(&storage, false, &ids, true)
            .expect("clear list");
        downloads.notice(&storage, notice(4, Cancelled));
        assert_eq!(downloads.entries.len(), 2);
        assert!(downloads.entries.iter().all(|row| row.status.is_active()));
        assert_eq!(
            storage.list_downloads(10).expect("persisted active").len(),
            2
        );
        downloads.undo(&storage, false).expect("undo");
        assert!(downloads.entries.iter().any(|row| row.id == cancelled_id));
        assert_eq!(
            storage.list_downloads(10).expect("restored history").len(),
            4
        );
        storage.shutdown().expect("flush writes");
    }

    #[test]
    fn stale_paused_entries_are_retryable_after_restart() {
        let storage = StorageHandle::open_in_memory().expect("storage actor");
        let mut downloads = Downloads::new(&storage);
        downloads.notice(&storage, notice(11, DownloadState::Paused));
        let record = storage
            .list_downloads(10)
            .expect("paused is saved")
            .remove(0);
        let restored = super::from_record(1, record);
        assert_eq!(restored.status, DownloadViewStatus::Failed);
        assert!(restored.can_retry());
        assert_eq!(restored.operation_id, None);
        storage.shutdown().expect("flush writes");
    }
}
