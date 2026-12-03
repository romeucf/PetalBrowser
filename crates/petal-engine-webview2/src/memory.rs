use crate::adapter::{DownloadNotice, PageEvent};
use petal_core::{TabId, features::DownloadState};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Once,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Instant,
};
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, BytesReceivedChangedEventHandler,
    CoreWebView2EnvironmentOptions, DownloadStartingEventHandler,
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON, COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED,
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED, COREWEBVIEW2_DOWNLOAD_STATE,
        COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED,
        COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS, COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED,
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
        COREWEBVIEW2_PERMISSION_KIND, COREWEBVIEW2_PERMISSION_KIND_CAMERA,
        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, ICoreWebView2, ICoreWebView2_3, ICoreWebView2_4,
        ICoreWebView2_8, ICoreWebView2_19, ICoreWebView2_27, ICoreWebView2DownloadOperation,
        ICoreWebView2EnvironmentOptions, ICoreWebView2EnvironmentOptions6, ICoreWebView2Settings3,
        ICoreWebView2Settings4, ICoreWebView2Settings6,
    },
    PermissionRequestedEventHandler, ScreenCaptureStartingEventHandler, StateChangedEventHandler,
    TrySuspendCompletedHandler, WebMessageReceivedEventHandler, take_pwstr, wait_with_pump,
};
use windows::core::{BOOL, HSTRING, Interface, PWSTR, Result};

static NEXT_DOWNLOAD_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct DownloadRate {
    sample: Cell<Option<(Instant, u64)>>,
    rate: Cell<Option<u64>>,
}

impl DownloadRate {
    fn update(&self, now: Instant, received: u64, transferring: bool) -> Option<u64> {
        if !transferring {
            self.sample.set(None);
            self.rate.set(None);
        } else if let Some((last, previous)) = self.sample.get() {
            let elapsed_ms = now.duration_since(last).as_millis();
            if received < previous {
                self.sample.set(Some((now, received)));
                self.rate.set(None);
            } else if elapsed_ms >= 500 {
                let rate = u128::from(received - previous) * 1000 / elapsed_ms;
                self.rate.set(u64::try_from(rate).ok().filter(|&rate| rate > 0));
                self.sample.set(Some((now, received)));
            }
        } else {
            self.sample.set(Some((now, received)));
        }
        self.rate.get()
    }
}

unsafe fn download_notice(
    tab: TabId,
    download_id: u64,
    op: &ICoreWebView2DownloadOperation,
    url: &str,
    target_path: &str,
    mime_type: &str,
    rate: &DownloadRate,
) -> DownloadNotice {
    let mut received = 0_i64;
    let mut total = 0_i64;
    let mut raw_state = COREWEBVIEW2_DOWNLOAD_STATE::default();
    unsafe {
        let _ = op.BytesReceived(&raw mut received);
        let _ = op.TotalBytesToReceive(&raw mut total);
        let _ = op.State(&raw mut raw_state);
    }
    let state = if raw_state == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED {
        DownloadState::Completed
    } else if raw_state == COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED {
        let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
        // SAFETY: The operation is live on the owning STA and reason is writable.
        let _ = unsafe { op.InterruptReason(&raw mut reason) };
        match reason {
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED => DownloadState::Cancelled,
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED => DownloadState::Paused,
            _ => DownloadState::Failed(format!("WebView2 interrupt reason {}", reason.0)),
        }
    } else {
        DownloadState::InProgress
    };
    let bytes_received = u64::try_from(received.max(0)).unwrap_or(0);
    DownloadNotice {
        tab,
        download_id,
        url: url.to_owned(),
        target_path: target_path.to_owned(),
        mime_type: mime_type.to_owned(),
        bytes_received,
        total_bytes: (total > 0).then(|| u64::try_from(total).unwrap_or(0)),
        bytes_per_second: rate.update(Instant::now(), bytes_received, state == DownloadState::InProgress),
        state,
    }
}

pub(super) fn options() -> Result<ICoreWebView2EnvironmentOptions> {
    let opts: ICoreWebView2EnvironmentOptions = CoreWebView2EnvironmentOptions::default().into();
    unsafe {
        opts.cast::<ICoreWebView2EnvironmentOptions6>()?
            .SetAreBrowserExtensionsEnabled(false)?;
    }
    Ok(opts)
}
pub(super) fn configure(web: &ICoreWebView2) -> Result<()> {
    unsafe {
        let settings = web.Settings()?;
        settings.SetIsStatusBarEnabled(false)?;
        if let Ok(v) =
            settings.cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings8>()
        {
            v.SetIsReputationCheckingRequired(true)?;
        }
        if let Ok(v) = settings.cast::<ICoreWebView2Settings3>() {
            v.SetAreBrowserAcceleratorKeysEnabled(false)?;
        }
        if let Ok(v) = settings.cast::<ICoreWebView2Settings4>() {
            v.SetIsGeneralAutofillEnabled(false)?;
            v.SetIsPasswordAutosaveEnabled(false)?;
        }
        if let Ok(v) = settings.cast::<ICoreWebView2Settings6>() {
            v.SetIsSwipeNavigationEnabled(false)?;
        }
    }
    Ok(())
}
pub(super) fn target(web: &ICoreWebView2, low: bool) -> Result<()> {
    if let Ok(v) = web.cast::<ICoreWebView2_19>() {
        unsafe {
            v.SetMemoryUsageTargetLevel(if low {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
            } else {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
            })
        }
    } else {
        static NOTICE: Once = Once::new();
        NOTICE.call_once(|| eprintln!("Petal: this WebView2 runtime lacks memory usage targets."));
        Ok(())
    }
}
pub(super) fn suspend(web: &ICoreWebView2) -> bool {
    let Ok(v) = web.cast::<ICoreWebView2_3>() else {
        return false;
    };
    let (tx, rx) = mpsc::channel();
    let done = TrySuspendCompletedHandler::create(Box::new(move |status, success| {
        let _ = tx.send(status.is_ok() && success);
        Ok(())
    }));
    unsafe { v.TrySuspend(&done) }.is_ok() && wait_with_pump(rx).unwrap_or(false)
}
pub(super) fn resume(web: &ICoreWebView2) -> Result<()> {
    if let Ok(v) = web.cast::<ICoreWebView2_3>() {
        unsafe {
            v.Resume()?;
        }
    }
    Ok(())
}

/// Capture and peer-connection notifications only add protection. A document cannot revoke
/// another frame's protection. Retain it conservatively for the controller lifetime.
#[derive(Default)]
pub(super) struct Activity {
    capture: Rc<Cell<bool>>,
    downloads: Rc<RefCell<Vec<ICoreWebView2DownloadOperation>>>,
}
impl Activity {
    pub(super) fn observe(
        web: &ICoreWebView2,
        tab: TabId,
        events: Rc<RefCell<Vec<PageEvent>>>,
    ) -> (Self, Option<mpsc::Receiver<Result<()>>>) {
        let activity = Self::default();
        let pending = activity.subscribe(web, tab, events).ok();
        if pending.is_none() {
            activity.capture.set(true);
        }
        (activity, pending)
    }

    // Finish before the first navigation so all frames receive the script.
    pub(super) fn finish_observing(&self, pending: Option<mpsc::Receiver<Result<()>>>) {
        if let Some(rx) = pending
            && !matches!(wait_with_pump(rx), Ok(Ok(())))
        {
            self.capture.set(true);
        }
    }

    fn subscribe_downloads(
        &self,
        web: &ICoreWebView2,
        tab: TabId,
        events: Rc<RefCell<Vec<PageEvent>>>,
    ) -> Result<()> {
        let mut token = 0;
        let downloads = self.downloads.clone();
        unsafe {
            web.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        let op = args.DownloadOperation()?;
                        let mut uri = PWSTR::null();
                        let mut path = PWSTR::null();
                        let mut mime = PWSTR::null();
                        let _ = op.Uri(&raw mut uri);
                        let _ = args.ResultFilePath(&raw mut path);
                        let _ = op.MimeType(&raw mut mime);
                        let url = take_pwstr(uri);
                        let target_path = take_pwstr(path);
                        let mime_type = take_pwstr(mime);
                        let download_id = NEXT_DOWNLOAD_ID.fetch_add(1, Ordering::Relaxed);
                        let rate = Rc::new(DownloadRate::default());
                        events
                            .borrow_mut()
                            .push(PageEvent::Download(download_notice(
                                tab,
                                download_id,
                                &op,
                                &url,
                                &target_path,
                                &mime_type,
                                &rate,
                            )));

                        let mut dl_token = 0;
                        let ev_bytes = events.clone();
                        let bytes_rate = rate.clone();
                        let (u_bytes, p_bytes, m_bytes) =
                            (url.clone(), target_path.clone(), mime_type.clone());
                        let _ = op.add_BytesReceivedChanged(
                            &BytesReceivedChangedEventHandler::create(Box::new(
                                move |sender, _| {
                                    if let Some(op) = sender {
                                        ev_bytes.borrow_mut().push(PageEvent::Download(
                                            download_notice(
                                                tab,
                                                download_id,
                                                &op,
                                                &u_bytes,
                                                &p_bytes,
                                                &m_bytes,
                                                &bytes_rate,
                                            ),
                                        ));
                                    }
                                    Ok(())
                                },
                            )),
                            &raw mut dl_token,
                        );

                        let ev_state = events.clone();
                        let _ = op.add_StateChanged(
                            &StateChangedEventHandler::create(Box::new(move |sender, _| {
                                if let Some(op) = sender {
                                    ev_state.borrow_mut().push(PageEvent::Download(
                                        download_notice(
                                            tab,
                                            download_id,
                                            &op,
                                            &url,
                                            &target_path,
                                            &mime_type,
                                        &rate,
                                        ),
                                    ));
                                }
                                Ok(())
                            })),
                            &raw mut dl_token,
                        );

                        downloads.borrow_mut().push(op);
                    }
                    Ok(())
                })),
                &raw mut token,
            )?;
        }
        Ok(())
    }

    fn subscribe(
        &self,
        web: &ICoreWebView2,
        tab: TabId,
        events: Rc<RefCell<Vec<PageEvent>>>,
    ) -> Result<mpsc::Receiver<Result<()>>> {
        let mut token = 0;
        self.subscribe_downloads(web, tab, events)?;
        unsafe {
            let capture = self.capture.clone();
            web.add_PermissionRequested(
                &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                        args.PermissionKind(&raw mut kind)?;
                        if matches!(
                            kind,
                            COREWEBVIEW2_PERMISSION_KIND_CAMERA
                                | COREWEBVIEW2_PERMISSION_KIND_MICROPHONE
                        ) {
                            capture.set(true);
                        }
                    }
                    Ok(())
                })),
                &raw mut token,
            )?;
            let capture = self.capture.clone();
            web.cast::<ICoreWebView2_27>()?.add_ScreenCaptureStarting(
                &ScreenCaptureStartingEventHandler::create(Box::new(move |_, _| {
                    capture.set(true);
                    Ok(())
                })),
                &raw mut token,
            )?;
            let capture = self.capture.clone();
            web.add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        let mut msg = PWSTR::null();
                        if args.TryGetWebMessageAsString(&raw mut msg).is_ok()
                            && take_pwstr(msg) == "petal-media-active"
                        {
                            capture.set(true);
                        }
                    }
                    Ok(())
                })),
                &raw mut token,
            )?;
            // Relay only a protective bit from nested documents. Never accept a release message.
            let script = HSTRING::from(
                r"(()=>{const key='petal-media-active';const mark=()=>top.postMessage(key,'*');if(self===top)addEventListener('message',e=>{if(e.data===key)chrome.webview.postMessage(key)});for(const n of ['RTCPeerConnection','webkitRTCPeerConnection']){const C=globalThis[n];if(C)globalThis[n]=new Proxy(C,{construct(t,a,k){mark();return Reflect.construct(t,a,k)}})};const m=navigator.mediaDevices;if(m)for(const n of ['getUserMedia','getDisplayMedia']){const f=m[n];if(f)m[n]=function(...a){mark();return f.apply(this,a)}}})();",
            );
            let (tx, rx) = mpsc::channel();
            web.AddScriptToExecuteOnDocumentCreated(
                &script,
                &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                    move |status, _| {
                        let _ = tx.send(status);
                        Ok(())
                    },
                )),
            )?;
            let autofill_script = HSTRING::from(crate::autofill::AUTOFILL_AND_CAPTURE_SCRIPT);
            web.AddScriptToExecuteOnDocumentCreated(
                &autofill_script,
                &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                    move |_, _| Ok(()),
                )),
            )?;
            let swipe_script = HSTRING::from(crate::swipe::SWIPE_NAV_SCRIPT);
            web.AddScriptToExecuteOnDocumentCreated(
                &swipe_script,
                &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                    move |_, _| Ok(()),
                )),
            )?;
            Ok(rx)
        }
    }
    pub(super) fn protected(&self, web: &ICoreWebView2) -> bool {
        self.downloads.borrow_mut().retain(|op| {
            let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
            unsafe { op.State(&raw mut state) }.is_err()
                || state == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS
        });
        if self.capture.get() || !self.downloads.borrow().is_empty() {
            return true;
        }
        let Ok(audio) = web.cast::<ICoreWebView2_8>() else {
            return true;
        };
        let (mut playing, mut muted) = (BOOL::default(), BOOL::default());
        unsafe {
            audio
                .IsDocumentPlayingAudio(&raw mut playing)
                .and_then(|()| audio.IsMuted(&raw mut muted))
        }
        .is_err()
            || (playing.as_bool() && !muted.as_bool())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn options_do_not_override_evergreen_browser_flags() {
        let opts = options().unwrap();
        let mut raw = PWSTR::null();
        unsafe { opts.AdditionalBrowserArguments(&raw mut raw) }.unwrap();
        assert!(take_pwstr(raw).is_empty());
    }
}
