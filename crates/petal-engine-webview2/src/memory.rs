use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Once, mpsc},
};
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, CoreWebView2EnvironmentOptions,
    DownloadStartingEventHandler,
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_DOWNLOAD_STATE, COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS,
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
        COREWEBVIEW2_PERMISSION_KIND, COREWEBVIEW2_PERMISSION_KIND_CAMERA,
        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, ICoreWebView2, ICoreWebView2_3, ICoreWebView2_4,
        ICoreWebView2_8, ICoreWebView2_19, ICoreWebView2_27, ICoreWebView2DownloadOperation,
        ICoreWebView2EnvironmentOptions, ICoreWebView2EnvironmentOptions6, ICoreWebView2Settings3,
        ICoreWebView2Settings4, ICoreWebView2Settings6,
    },
    PermissionRequestedEventHandler, ScreenCaptureStartingEventHandler, TrySuspendCompletedHandler,
    WebMessageReceivedEventHandler, take_pwstr, wait_with_pump,
};
use windows::core::{BOOL, HSTRING, Interface, PWSTR, Result};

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
    pub(super) fn observe(web: &ICoreWebView2) -> (Self, Option<mpsc::Receiver<Result<()>>>) {
        let activity = Self::default();
        let pending = activity.subscribe(web).ok();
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

    fn subscribe(&self, web: &ICoreWebView2) -> Result<mpsc::Receiver<Result<()>>> {
        let mut token = 0;
        unsafe {
            let downloads = self.downloads.clone();
            web.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        downloads.borrow_mut().push(args.DownloadOperation()?);
                    }
                    Ok(())
                })),
                &raw mut token,
            )?;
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
