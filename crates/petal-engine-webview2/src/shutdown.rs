use std::{
    collections::BTreeMap,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    time::{Duration, Instant},
};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Environment, ICoreWebView2Environment8,
};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_TIMEOUT},
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage},
};
use windows::core::Interface;
#[derive(Default)]
pub(super) struct Processes(BTreeMap<u32, OwnedHandle>);
impl Processes {
    pub(super) fn observe(&mut self, env: &ICoreWebView2Environment) {
        self.prune();
        unsafe {
            let Ok(list) = env
                .cast::<ICoreWebView2Environment8>()
                .and_then(|v| v.GetProcessInfos())
            else {
                return;
            };
            let mut n = 0;
            if list.Count(&raw mut n).is_err() {
                return;
            }
            for i in 0..n {
                let mut pid = 0;
                if list
                    .GetValueAtIndex(i)
                    .and_then(|v| v.ProcessId(&raw mut pid))
                    .is_ok()
                {
                    self.track(pid.unsigned_abs());
                }
            }
        }
    }
    pub(super) fn track(&mut self, pid: u32) {
        if let std::collections::btree_map::Entry::Vacant(entry) = self.0.entry(pid) {
            unsafe {
                if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                    entry.insert(OwnedHandle::from_raw_handle(handle.0));
                }
            }
        }
    }
    fn prune(&mut self) {
        self.0.retain(|_, handle| unsafe {
            WaitForSingleObject(HANDLE(handle.as_raw_handle()), 0) == WAIT_TIMEOUT
        });
    }
    pub(super) fn finish(&mut self) -> std::result::Result<(), petal_core::EngineError> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.prune();
            let Some(handle) = self.0.values().next() else {
                return Ok(());
            };
            if Instant::now() >= deadline {
                return Err(petal_core::EngineError::BackendUnavailable(format!(
                    "WebView2 shutdown timed out for {:?}",
                    self.0.keys()
                )));
            }
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&raw const msg);
                    DispatchMessageW(&raw const msg);
                }
                WaitForSingleObject(HANDLE(handle.as_raw_handle()), 20);
            }
        }
    }
}
