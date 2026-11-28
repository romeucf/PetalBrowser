use std::io;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};

use super::protocol::Frame;

pub(super) struct Process {
    child: Child,
    input: Option<SyncSender<Frame>>,
    output: Option<Receiver<io::Result<Option<Frame>>>>,
    pumps: Vec<JoinHandle<()>>,
    reaped: bool,
    pub forced: bool,
}

impl Process {
    pub(super) fn spawn(command: &mut Command) -> io::Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut process = Self {
            child: command.spawn()?,
            input: None,
            output: None,
            pumps: Vec::new(),
            reaped: false,
            forced: false,
        };
        let mut stdin = process.child.stdin.take().ok_or_else(missing_pipe)?;
        let mut stdout = process.child.stdout.take().ok_or_else(missing_pipe)?;
        let (input, requests) = mpsc::sync_channel::<Frame>(1);
        let (responses, output) = mpsc::sync_channel(2);
        process.input = Some(input);
        process.output = Some(output);
        process.pumps.push(
            thread::Builder::new()
                .name("petal-translate-write".into())
                .spawn(move || {
                    for request in requests {
                        if request.write(&mut stdin).is_err() {
                            break;
                        }
                    }
                })?,
        );
        process.pumps.push(
            thread::Builder::new()
                .name("petal-translate-read".into())
                .spawn(move || {
                    loop {
                        let response = Frame::read(&mut stdout);
                        let end = !matches!(response, Ok(Some(_)));
                        if responses.send(response).is_err() || end {
                            break;
                        }
                    }
                })?,
        );
        Ok(process)
    }

    pub(super) fn id(&self) -> u32 {
        self.child.id()
    }

    pub(super) fn send(&self, frame: Frame) -> bool {
        self.input
            .as_ref()
            .is_some_and(|writer| writer.try_send(frame).is_ok())
    }

    pub(super) fn receive(&self) -> Option<io::Result<Option<Frame>>> {
        self.output.as_ref()?.try_recv().ok()
    }

    pub(super) fn close_input(&mut self) {
        self.input = None;
    }

    pub(super) fn try_reap(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.reaped = true;
        }
        Ok(status)
    }

    pub(super) fn kill(&mut self) -> io::Result<()> {
        self.close_input();
        self.child.kill()?;
        self.forced = true;
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.close_input();
        self.output = None;
        if !self.reaped {
            if self.child.kill().is_err() {
                // The child can exit between the last poll and the kill.
                let _ = self.child.try_wait();
            }
            let _ = self.child.wait();
        }
        for pump in self.pumps.drain(..) {
            let _ = pump.join();
        }
    }
}

fn missing_pipe() -> io::Error {
    io::Error::other("translation utility pipe was not created")
}
