//! Standalone deterministic child process for the stdio integration tests.

#[path = "../../src/translation/protocol.rs"]
mod protocol;

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use protocol::{Frame, Kind};

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next().unwrap_or_default();
    let marker = args.next().map(PathBuf::from);
    if mode == "priority" {
        let gate = marker
            .as_deref()
            .ok_or_else(|| io::Error::other("missing gate"))?;
        let deadline = Instant::now() + Duration::from_secs(8);
        while !gate.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        if !gate.exists() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "gate not opened"));
        }
    }
    let mut output = io::stdout().lock();
    Frame::new(Kind::Ready, 0, "")?.write(&mut output)?;
    if mode == "priority" {
        return serial_requests(&mut output);
    }

    let mut input = io::stdin().lock();
    while let Some(frame) = Frame::read(&mut input)? {
        assert_eq!(frame.kind, Kind::Translate);
        match mode.to_str() {
            Some("hang-request") => {
                std::fs::write(
                    marker.as_deref().unwrap_or_else(|| Path::new("unused")),
                    b"received",
                )?;
                stall();
            }
            Some("malformed") => {
                let mut header = [0; 16];
                header[..4].copy_from_slice(b"PT\x01\x03");
                header[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
                output.write_all(&header)?;
                output.flush()?;
                stall();
            }
            _ => reply(&frame, &mut output)?,
        }
    }
    if mode == "hang-on-eof" {
        stall();
    }
    Ok(())
}

fn serial_requests(output: &mut impl io::Write) -> io::Result<()> {
    let (send, receive) = mpsc::sync_channel(2);
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        while let Ok(Some(frame)) = Frame::read(&mut input) {
            if send.send(frame).is_err() {
                return;
            }
        }
    });
    while let Ok(frame) = receive.recv() {
        assert_eq!(frame.kind, Kind::Translate);
        assert!(
            matches!(
                receive.recv_timeout(Duration::from_millis(40)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ),
            "supervisor sent more than one request before receiving a result"
        );
        reply(&frame, output)?;
    }
    Ok(())
}

fn reply(frame: &Frame, output: &mut impl io::Write) -> io::Result<()> {
    Frame::new(Kind::Result, frame.id, &format!("[mock] {}", frame.text()?))?.write(output)
}

fn stall() {
    thread::sleep(Duration::from_secs(60));
}
