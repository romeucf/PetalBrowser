//! Download disk and network work. Engine-owned operations stay on the STA.

use super::favicon_fetch::DownloadResponse;
use petal_core::{DownloadRecord, TabId, engine::DownloadControl, features::DownloadState};
use petal_engine_webview2::DownloadNotice;
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL},
};

#[derive(Clone)]
pub(super) struct Reporter {
    tx: Sender<Outcome>,
    ui_thread: u32,
}

pub(super) enum Outcome {
    History(Result<Vec<DownloadRecord>, String>),
    Checked(Vec<(u64, String, bool)>),
    Action {
        id: Option<u64>,
        action: FileAction,
        result: io::Result<()>,
    },
    Transfer(DownloadNotice),
    RetrySetupFailed(u64, io::Error),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FileAction {
    Open,
    Reveal,
    Delete,
    Folder,
}

enum Job {
    Check(Vec<(u64, String)>),
    Action(Option<u64>, PathBuf, FileAction),
}

pub(super) struct DownloadJobs {
    pub(super) reporter: Reporter,
    pub(super) results: Receiver<Outcome>,
    worker: Option<Sender<Job>>,
}

impl Reporter {
    pub(super) fn send(&self, outcome: Outcome) {
        if self.tx.send(outcome).is_ok() {
            // SAFETY: The UI thread owns its message queue. No pointer payload is passed.
            unsafe { PostThreadMessageW(self.ui_thread, WM_NULL, 0, 0) };
        }
    }
}

impl DownloadJobs {
    pub(super) fn new() -> Self {
        let (tx, results) = mpsc::channel();
        // SAFETY: Reads the ID of the calling UI thread.
        let ui_thread = unsafe { GetCurrentThreadId() };
        Self {
            reporter: Reporter { tx, ui_thread },
            results,
            worker: None,
        }
    }

    fn send(&mut self, job: Job) -> io::Result<()> {
        if self.worker.is_none() {
            let (tx, rx) = mpsc::channel();
            let report = self.reporter.clone();
            thread::Builder::new()
                .name("petal-download-files".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        match job {
                            Job::Check(paths) => {
                                let checked = paths
                                    .into_iter()
                                    .filter_map(|(id, path)| {
                                        let exists = match std::fs::metadata(&path) {
                                            Ok(metadata) => metadata.is_file(),
                                            Err(error)
                                                if error.kind() == io::ErrorKind::NotFound =>
                                            {
                                                false
                                            }
                                            Err(_) => return None,
                                        };
                                        Some((id, path, exists))
                                    })
                                    .collect();
                                report.send(Outcome::Checked(checked));
                            }
                            Job::Action(id, path, action) => {
                                report.send(Outcome::Action {
                                    id,
                                    action,
                                    result: file_action(&path, action),
                                });
                            }
                        }
                    }
                })?;
            self.worker = Some(tx);
        }
        self.worker
            .as_ref()
            .ok_or_else(|| io::Error::other("Download worker unavailable"))?
            .send(job)
            .map_err(|_| io::Error::other("Download worker stopped"))
    }

    pub(super) fn check(&mut self, paths: Vec<(u64, String)>) -> io::Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        self.send(Job::Check(paths))
    }

    pub(super) fn action(
        &mut self,
        id: Option<u64>,
        path: PathBuf,
        action: FileAction,
    ) -> io::Result<()> {
        self.send(Job::Action(id, path, action))
    }

    pub(super) fn retry(&self, request: Retry) -> io::Result<Sender<DownloadControl>> {
        let (tx, rx) = mpsc::channel();
        let report = self.reporter.clone();
        thread::Builder::new()
            .name("petal-download-http".into())
            .spawn(move || {
                let id = request.id;
                if let Err(error) = run_retry(request, &rx, &report) {
                    report.send(Outcome::RetrySetupFailed(id, error));
                }
            })?;
        Ok(tx)
    }
}

fn file_action(path: &Path, action: FileAction) -> io::Result<()> {
    use petal_ui::platform::win32::{
        default_downloads_directory, open_download_path, reveal_download_path,
    };
    match action {
        FileAction::Folder => {
            let folder = if path.as_os_str().is_empty() {
                default_downloads_directory()?
            } else {
                path.to_path_buf()
            };
            std::fs::create_dir_all(&folder)?;
            open_download_path(&folder)
        }
        FileAction::Open | FileAction::Reveal | FileAction::Delete => {
            if !std::fs::metadata(path)?.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "The downloaded file was moved or deleted",
                ));
            }
            match action {
                FileAction::Open => open_download_path(path),
                FileAction::Reveal => reveal_download_path(path),
                FileAction::Delete => std::fs::remove_file(path),
                FileAction::Folder => unreachable!(),
            }
        }
    }
}

pub(super) struct Retry {
    pub(super) id: u64,
    pub(super) tab: TabId,
    pub(super) private: bool,
    pub(super) filename: String,
    pub(super) url: String,
    pub(super) folder: Option<PathBuf>,
}

fn reserve_file(folder: &Path, name: &str) -> io::Result<(PathBuf, File)> {
    use std::os::windows::fs::OpenOptionsExt;
    let name = petal_core::features::sanitize_filename(name);
    let name = Path::new(&name);
    let stem = name.file_stem().unwrap_or(name.as_os_str());
    for suffix in 0..1000 {
        let mut candidate = OsString::from(stem);
        if suffix > 0 {
            candidate.push(format!(" ({suffix})"));
        }
        if let Some(extension) = name.extension() {
            candidate.push(".");
            candidate.push(extension);
        }
        let path = folder.join(candidate);
        // Read sharing lets other programs inspect progress while preventing writes and unlinking.
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .share_mode(1)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "No available filename in Downloads",
    ))
}

fn run_retry(
    request: Retry,
    control: &Receiver<DownloadControl>,
    report: &Reporter,
) -> io::Result<()> {
    let folder = match request.folder {
        Some(folder) => folder,
        None => petal_ui::platform::win32::default_downloads_directory()?,
    };
    std::fs::create_dir_all(&folder)?;
    let (path, mut file) = reserve_file(&folder, &request.filename)?;
    let mut notice = DownloadNotice {
        tab: request.tab,
        download_id: request.id,
        private: request.private,
        can_resume: false,
        url: request.url,
        target_path: path.to_string_lossy().into_owned(),
        mime_type: String::new(),
        bytes_received: 0,
        total_bytes: None,
        bytes_per_second: None,
        state: DownloadState::InProgress,
    };
    report.send(Outcome::Transfer(notice.clone()));
    // Preserve Windows attachment execution checks before any internet content is written.
    let mut zone = path.as_os_str().to_os_string();
    zone.push(":Zone.Identifier");
    let result = std::fs::write(PathBuf::from(zone), b"[ZoneTransfer]\r\nZoneId=3\r\n")
        .map_err(|error| io::Error::other(format!("Couldn't mark the internet download: {error}")))
        .and_then(|()| stream(&mut file, &mut notice, control, report));
    notice.state = match result {
        Ok(false) => DownloadState::Cancelled,
        Ok(true) => DownloadState::Completed,
        Err(error) => DownloadState::Failed(error.to_string()),
    };
    drop(file);
    if notice.state != DownloadState::Completed
        && let Err(error) = std::fs::remove_file(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        notice.state = DownloadState::Failed(format!("Couldn't remove the partial file: {error}"));
    }
    notice.bytes_per_second = None;
    notice.can_resume = false;
    report.send(Outcome::Transfer(notice));
    Ok(())
}

fn stream(
    file: &mut File,
    notice: &mut DownloadNotice,
    control: &Receiver<DownloadControl>,
    report: &Reporter,
) -> io::Result<bool> {
    let mut response = DownloadResponse::open(&notice.url)?;
    notice.total_bytes = response.length;
    let mut buffer = [0u8; 16 * 1024];
    let mut sample_at = Instant::now();
    let mut previous_bytes = 0;
    loop {
        match control.try_recv() {
            Ok(DownloadControl::Cancel) | Err(TryRecvError::Disconnected) => return Ok(false),
            Ok(DownloadControl::Pause) => {
                notice.state = DownloadState::Paused;
                notice.can_resume = true;
                notice.bytes_per_second = None;
                report.send(Outcome::Transfer(notice.clone()));
                loop {
                    match control.recv() {
                        Ok(DownloadControl::Resume) => break,
                        Ok(DownloadControl::Pause) => {}
                        Ok(DownloadControl::Cancel) | Err(_) => return Ok(false),
                    }
                }
                notice.state = DownloadState::InProgress;
                notice.can_resume = false;
                report.send(Outcome::Transfer(notice.clone()));
                sample_at = Instant::now();
                previous_bytes = notice.bytes_received;
            }
            Ok(DownloadControl::Resume) | Err(TryRecvError::Empty) => {}
        }
        let bytes = response.read(&mut buffer)?;
        if bytes == 0 {
            if notice
                .total_bytes
                .is_some_and(|total| notice.bytes_received != total)
            {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "The server ended the download early",
                ));
            }
            file.flush()?;
            return Ok(true);
        }
        file.write_all(&buffer[..bytes])?;
        notice.bytes_received += bytes as u64;
        let elapsed = sample_at.elapsed();
        if elapsed >= Duration::from_millis(500) {
            let rate =
                u128::from(notice.bytes_received - previous_bytes) * 1000 / elapsed.as_millis();
            let smoothed = notice
                .bytes_per_second
                .map_or(rate, |old| (u128::from(old) * 3 + rate) / 4);
            notice.bytes_per_second = u64::try_from(smoothed).ok();
            report.send(Outcome::Transfer(notice.clone()));
            sample_at = Instant::now();
            previous_bytes = notice.bytes_received;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FileAction, file_action, reserve_file};
    use std::{io, time::SystemTime};

    #[test]
    fn retry_reserves_a_new_filename_and_file_actions_report_missing() -> io::Result<()> {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "petal-download-retry-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&root)?;
        let first = root.join("report.zip");
        std::fs::write(&first, b"existing file")?;
        let (second, handle) = reserve_file(&root, "report.zip")?;
        assert_eq!(
            second.file_name(),
            Some(std::ffi::OsStr::new("report (1).zip"))
        );
        assert_eq!(std::fs::read(&first)?, b"existing file");
        drop(handle);
        file_action(&second, FileAction::Delete)?;
        assert_eq!(
            file_action(&second, FileAction::Open)
                .expect_err("missing")
                .kind(),
            io::ErrorKind::NotFound
        );
        std::fs::remove_file(&first)?;
        std::fs::remove_dir(root)
    }
}
