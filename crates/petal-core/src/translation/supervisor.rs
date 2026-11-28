use std::collections::VecDeque;
use std::io;
use std::process::{Command, ExitStatus};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::{Clock, LifecycleInstant, MonotonicClock};

use super::process::Process;
use super::protocol::{Frame, Kind};

/// Close the utility's request pipe after this much idle time.
pub const IDLE_EXIT_AFTER: Duration = Duration::from_secs(15);
/// Kill a utility still running at this deadline after its last completed request.
pub const FORCE_EXIT_AFTER: Duration = Duration::from_secs(17);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_OUTSTANDING: usize = 32;
const COMMAND_CAPACITY: usize = MAX_OUTSTANDING * 2;

/// Opaque ID used to associate a result with the original text block.
pub type RequestId = u64;

/// Translation order among queued blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Text inside the current viewport.
    Visible,
    /// Text outside the current viewport.
    Offscreen,
}

/// Queue admission error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitError {
    /// Pending requests or control messages reached their bound.
    Full,
    /// The text exceeds the frame limit.
    TooLarge,
    /// The supervisor is no longer accepting work.
    Closed,
}

/// A queued block's completion status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslationError {
    /// The configured utility could not start.
    Launch,
    /// The utility explicitly rejected this block.
    Rejected,
    /// The utility violated the framing or request ordering contract.
    Protocol,
    /// The utility exited before completing the block.
    Exited,
    /// Utility startup or translation exceeded 17 seconds.
    Timeout,
}

/// One translation completion.
#[derive(Debug, PartialEq, Eq)]
pub struct TranslationResult {
    /// ID returned when the block was submitted.
    pub id: RequestId,
    /// Translated text or a failure.
    pub result: Result<String, TranslationError>,
}

/// A utility exit observed through the OS process handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitReport {
    /// Reaped process ID.
    pub pid: u32,
    /// Exit status reported by the operating system.
    pub status: ExitStatus,
    /// Whether the supervisor had to force termination.
    pub forced: bool,
}

#[derive(Default)]
struct Status {
    pid: Option<u32>,
    last_exit: Option<ExitReport>,
}

fn status_lock(status: &Mutex<Status>) -> MutexGuard<'_, Status> {
    status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Starts translation on demand and owns the child's lifetime independently of UI polling.
pub struct TranslationSupervisor {
    input: Option<SyncSender<Control>>,
    results: Receiver<Completion>,
    actor: Option<JoinHandle<()>>,
    status: Arc<Mutex<Status>>,
    next_id: RequestId,
    outstanding: usize,
}

impl TranslationSupervisor {
    /// Configure a trusted utility or browser-owned sandbox launcher.
    ///
    /// The command must identify the utility by absolute path. The launcher must
    /// own the process it exposes and preserve inherited standard streams.
    pub fn new(command: Command) -> io::Result<Self> {
        Self::with_clock(command, MonotonicClock::new())
    }

    /// Configure an injectable monotonic clock and start the supervisor thread.
    pub fn with_clock(command: Command, clock: impl Clock + Send + 'static) -> io::Result<Self> {
        if !std::path::Path::new(command.get_program()).is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "utility path must be absolute",
            ));
        }
        let (input, controls) = mpsc::sync_channel(COMMAND_CAPACITY);
        let (completions, results) = mpsc::channel();
        let status = Arc::new(Mutex::new(Status::default()));
        let actor_status = Arc::clone(&status);
        let actor = thread::Builder::new()
            .name("petal-translate".into())
            .spawn(move || {
                Actor {
                    command,
                    active: None,
                    queue: VecDeque::new(),
                    completions,
                    status: actor_status,
                }
                .run(&controls, &clock);
            })?;
        Ok(Self {
            input: Some(input),
            results,
            actor: Some(actor),
            status,
            next_id: 1,
            outstanding: 0,
        })
    }

    /// Queue a single UTF-8 text block. Only one frame can be in flight.
    pub fn submit(&mut self, priority: Priority, text: &str) -> Result<RequestId, SubmitError> {
        if self.outstanding >= MAX_OUTSTANDING {
            return Err(SubmitError::Full);
        }
        let id = self.next_id;
        let next = id.checked_add(1).ok_or(SubmitError::Closed)?;
        let frame = Frame::new(Kind::Translate, id, text).map_err(|_| SubmitError::TooLarge)?;
        self.send(Control::Submit(Job { priority, frame }))?;
        self.next_id = next;
        self.outstanding += 1;
        Ok(id)
    }

    /// Update a queued block's priority after a viewport change.
    pub fn set_priority(&self, id: RequestId, priority: Priority) -> Result<(), SubmitError> {
        self.send(Control::Prioritize(id, priority))
    }

    /// Read one finished request without blocking the UI thread.
    pub fn try_result(&mut self) -> Option<TranslationResult> {
        let completion = self.results.try_recv().ok()?;
        self.outstanding -= 1;
        let result = completion.result.and_then(|frame| {
            frame
                .text()
                .map(str::to_owned)
                .map_err(|_| TranslationError::Protocol)
        });
        Some(TranslationResult {
            id: completion.id,
            result,
        })
    }

    /// OS process ID while the child handle is still owned.
    pub fn pid(&self) -> Option<u32> {
        status_lock(&self.status).pid
    }

    /// Most recently verified exit, including whether it required a kill.
    pub fn last_exit(&self) -> Option<ExitReport> {
        status_lock(&self.status).last_exit
    }

    fn send(&self, command: Control) -> Result<(), SubmitError> {
        self.input
            .as_ref()
            .ok_or(SubmitError::Closed)?
            .try_send(command)
            .map_err(|error| match error {
                TrySendError::Full(_) => SubmitError::Full,
                TrySendError::Disconnected(_) => SubmitError::Closed,
            })
    }
}

impl Drop for TranslationSupervisor {
    fn drop(&mut self) {
        self.input = None;
        if let Some(actor) = self.actor.take() {
            let _ = actor.join();
        }
    }
}

struct Job {
    priority: Priority,
    frame: Frame,
}

// Keep the serialized frame inline so ownership of page text stays on its allocating thread.
#[allow(clippy::large_enum_variant)]
enum Control {
    Submit(Job),
    Prioritize(RequestId, Priority),
}

struct Completion {
    id: RequestId,
    result: Result<Frame, TranslationError>,
}

enum Phase {
    Startup(LifecycleInstant),
    Idle(LifecycleInstant),
    Busy(RequestId, LifecycleInstant),
    Closing(LifecycleInstant),
}

struct Active {
    process: Process,
    phase: Phase,
}

struct Actor {
    command: Command,
    active: Option<Active>,
    queue: VecDeque<Job>,
    completions: Sender<Completion>,
    status: Arc<Mutex<Status>>,
}

impl Actor {
    fn run(mut self, controls: &Receiver<Control>, clock: &impl Clock) {
        loop {
            let event = if self.active.is_some() {
                controls.recv_timeout(POLL_INTERVAL)
            } else {
                controls.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match event {
                Ok(control) => self.accept(control),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            for control in controls.try_iter().take(COMMAND_CAPACITY) {
                self.accept(control);
            }
            let now = clock.now();
            if let Some(mut active) = self.active.take() {
                self.receive(&mut active, now);
                match active.process.try_reap() {
                    Ok(Some(status)) => self.record_exit(active, status),
                    Ok(None) => {
                        self.advance(&mut active, now);
                        self.active = Some(active);
                    }
                    Err(_) => {
                        self.fail_active(&mut active, TranslationError::Exited, now);
                        let _ = active.process.kill();
                        self.active = Some(active);
                    }
                }
            }
            if self.active.is_none() && !self.queue.is_empty() {
                self.start(clock);
            }
        }
    }

    fn accept(&mut self, control: Control) {
        match control {
            Control::Submit(job) => self.queue.push_back(job),
            Control::Prioritize(id, priority) => {
                if let Some(job) = self.queue.iter_mut().find(|job| job.frame.id == id) {
                    job.priority = priority;
                }
            }
        }
    }

    fn start(&mut self, clock: &impl Clock) {
        match Process::spawn(&mut self.command) {
            Ok(process) => {
                status_lock(&self.status).pid = Some(process.id());
                self.active = Some(Active {
                    process,
                    phase: Phase::Startup(clock.now().saturating_add(FORCE_EXIT_AFTER)),
                });
            }
            Err(_) => {
                while let Some(job) = self.queue.pop_front() {
                    self.complete(job.frame.id, Err(TranslationError::Launch));
                }
            }
        }
    }

    fn receive(&mut self, active: &mut Active, now: LifecycleInstant) {
        let Some(message) = active.process.receive() else {
            return;
        };
        if matches!(active.phase, Phase::Closing(_)) {
            return;
        }
        match message {
            Ok(Some(frame)) => match (&active.phase, frame.kind) {
                (Phase::Startup(_), Kind::Ready)
                    if frame.id == 0 && matches!(frame.text(), Ok("")) =>
                {
                    active.phase = Phase::Idle(now);
                }
                (Phase::Busy(id, _), Kind::Result | Kind::Error) if *id == frame.id => {
                    let id = *id;
                    let result = if frame.kind == Kind::Result {
                        Ok(frame)
                    } else {
                        Err(TranslationError::Rejected)
                    };
                    active.phase = Phase::Idle(now);
                    self.complete(id, result);
                }
                _ => self.fail_active(active, TranslationError::Protocol, now),
            },
            Ok(None) => self.fail_active(active, TranslationError::Exited, now),
            Err(_) => self.fail_active(active, TranslationError::Protocol, now),
        }
    }

    fn advance(&mut self, active: &mut Active, now: LifecycleInstant) {
        match active.phase {
            Phase::Startup(deadline) | Phase::Busy(_, deadline) if now >= deadline => {
                self.fail_active(active, TranslationError::Timeout, now);
                if !active.process.forced {
                    let _ = active.process.kill();
                }
            }
            Phase::Idle(idle_since) => {
                if let Some(job) = self.take_next() {
                    let id = job.frame.id;
                    active.phase = Phase::Busy(id, now.saturating_add(FORCE_EXIT_AFTER));
                    if !active.process.send(job.frame) {
                        self.fail_active(active, TranslationError::Exited, now);
                    }
                } else if now >= idle_since.saturating_add(IDLE_EXIT_AFTER) {
                    active.process.close_input();
                    let deadline = idle_since.saturating_add(FORCE_EXIT_AFTER);
                    active.phase = Phase::Closing(deadline);
                    if now >= deadline {
                        let _ = active.process.kill();
                    }
                }
            }
            Phase::Closing(deadline) if now >= deadline && !active.process.forced => {
                let _ = active.process.kill();
            }
            _ => {}
        }
    }

    fn take_next(&mut self) -> Option<Job> {
        let index = self
            .queue
            .iter()
            .position(|job| job.priority == Priority::Visible)
            .unwrap_or(0);
        self.queue.remove(index)
    }

    fn fail_active(
        &mut self,
        active: &mut Active,
        error: TranslationError,
        deadline: LifecycleInstant,
    ) {
        match active.phase {
            Phase::Busy(id, _) => self.complete(id, Err(error)),
            Phase::Startup(_) => {
                // Fail the request that triggered this launch; queued requests may retry.
                if let Some(job) = self.queue.pop_front() {
                    self.complete(job.frame.id, Err(error));
                }
            }
            _ => {}
        }
        active.process.close_input();
        active.phase = Phase::Closing(deadline);
    }

    fn record_exit(&mut self, active: Active, exit: ExitStatus) {
        match active.phase {
            Phase::Busy(id, _) => self.complete(id, Err(TranslationError::Exited)),
            Phase::Startup(_) => {
                if let Some(job) = self.queue.pop_front() {
                    self.complete(job.frame.id, Err(TranslationError::Exited));
                }
            }
            _ => {}
        }
        let report = ExitReport {
            pid: active.process.id(),
            status: exit,
            forced: active.process.forced,
        };
        drop(active);
        let mut status = status_lock(&self.status);
        status.pid = None;
        status.last_exit = Some(report);
    }

    fn complete(&self, id: RequestId, result: Result<Frame, TranslationError>) {
        let _ = self.completions.send(Completion { id, result });
    }
}
