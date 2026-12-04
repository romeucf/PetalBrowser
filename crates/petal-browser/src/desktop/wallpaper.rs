//! Non-blocking off-UI-thread custom New Tab wallpaper loader (`WIC`).
//!
//! Decodes user-selected local images on a dedicated worker thread (`petal-wallpaper-decode`)
//! so New Tab startup and image picking never stall the Win32 UI thread.

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use petal_ui::WallpaperTexture;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};

const MAX_WALLPAPER_WIDTH_PX: u32 = 1920;
const MAX_WALLPAPER_HEIGHT_PX: u32 = 1080;

/// Result delivered asynchronously by [`WallpaperLoader`].
#[derive(Debug, Clone)]
pub(super) enum WallpaperResult {
    /// Successfully decoded local image scaled to fit within `1920x1080` BGRA.
    Loaded {
        path: String,
        texture: Arc<WallpaperTexture>,
    },
    /// File was deleted, unreadable, oversized, or not a supported raster image.
    MissingOrInvalid(String),
}

/// Dedicated single-worker background image decoder for New Tab custom wallpapers.
pub(super) struct WallpaperLoader {
    tx: Option<Sender<String>>,
    rx: Receiver<WallpaperResult>,
}

impl WallpaperLoader {
    /// Spawns the `petal-wallpaper-decode` worker bound to wake the calling UI thread.
    pub(super) fn spawn() -> Self {
        // SAFETY: `GetCurrentThreadId` reads the calling UI thread ID.
        let ui_thread_id = unsafe { GetCurrentThreadId() };
        let (job_tx, job_rx) = mpsc::channel::<String>();
        let (res_tx, res_rx) = mpsc::channel::<WallpaperResult>();

        let _ = thread::Builder::new()
            .name("petal-wallpaper-decode".to_owned())
            .spawn(move || run_worker(&job_rx, &res_tx, ui_thread_id));

        Self {
            tx: Some(job_tx),
            rx: res_rx,
        }
    }

    /// Requests an asynchronous decode for `path` without blocking the UI thread.
    pub(super) fn request(&self, path: String) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(path);
        }
    }

    /// Non-blocking poll for completed decode results.
    pub(super) fn try_recv(&self) -> Option<WallpaperResult> {
        self.rx.try_recv().ok()
    }
}

impl Drop for WallpaperLoader {
    fn drop(&mut self) {
        self.tx.take();
    }
}

fn run_worker(job_rx: &Receiver<String>, res_tx: &Sender<WallpaperResult>, ui_thread_id: u32) {
    while let Ok(mut path) = job_rx.recv() {
        // Coalesce rapid successive picks to only decode the latest requested path.
        while let Ok(newer) = job_rx.try_recv() {
            path = newer;
        }
        let result = match petal_engine_webview2::decode_image_file_bgra(
            Path::new(&path),
            MAX_WALLPAPER_WIDTH_PX,
            MAX_WALLPAPER_HEIGHT_PX,
        ) {
            Some((width, height, bgra)) => WallpaperResult::Loaded {
                path: path.clone(),
                texture: Arc::new(WallpaperTexture {
                    path,
                    width,
                    height,
                    bgra,
                }),
            },
            None => WallpaperResult::MissingOrInvalid(path),
        };
        if res_tx.send(result).is_ok() && ui_thread_id != 0 {
            // SAFETY: `WM_NULL` wakes `GetMessageW` on `ui_thread_id` without referencing any `HWND`.
            unsafe {
                PostThreadMessageW(ui_thread_id, WM_NULL, 0, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn recv_with_timeout(loader: &WallpaperLoader, timeout: Duration) -> Option<WallpaperResult> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(res) = loader.try_recv() {
                return Some(res);
            }
            thread::sleep(Duration::from_millis(5));
        }
        None
    }

    #[test]
    fn wallpaper_loader_reports_missing_file_gracefully_and_decodes_valid_image_off_thread() {
        let dir = std::env::temp_dir().join(format!(
            "petal_wallpaper_loader_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("removed-wallpaper.png");
        let missing_str = missing.to_string_lossy().into_owned();

        let loader = WallpaperLoader::spawn();
        loader.request(missing_str.clone());
        match recv_with_timeout(&loader, Duration::from_secs(3)) {
            Some(WallpaperResult::MissingOrInvalid(p)) => assert_eq!(p, missing_str),
            other => panic!("expected MissingOrInvalid, got {other:?}"),
        }

        // Write a tiny valid 2x2 BMP and confirm async Loaded result.
        let mut bmp = Vec::new();
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&70_u32.to_le_bytes());
        bmp.extend_from_slice(&0_u32.to_le_bytes());
        bmp.extend_from_slice(&54_u32.to_le_bytes());
        bmp.extend_from_slice(&40_u32.to_le_bytes());
        bmp.extend_from_slice(&2_i32.to_le_bytes());
        bmp.extend_from_slice(&2_i32.to_le_bytes());
        bmp.extend_from_slice(&1_u16.to_le_bytes());
        bmp.extend_from_slice(&24_u16.to_le_bytes());
        bmp.extend_from_slice(&0_u32.to_le_bytes());
        bmp.extend_from_slice(&16_u32.to_le_bytes());
        bmp.extend_from_slice(&0_i32.to_le_bytes());
        bmp.extend_from_slice(&0_i32.to_le_bytes());
        bmp.extend_from_slice(&0_u32.to_le_bytes());
        bmp.extend_from_slice(&0_u32.to_le_bytes());
        for _ in 0..2 {
            bmp.extend_from_slice(&[0x33, 0x22, 0x11, 0x33, 0x22, 0x11, 0, 0]);
        }
        let valid_path = dir.join("bg.bmp");
        std::fs::write(&valid_path, &bmp).unwrap();
        let valid_str = valid_path.to_string_lossy().into_owned();

        loader.request(valid_str.clone());
        match recv_with_timeout(&loader, Duration::from_secs(3)) {
            Some(WallpaperResult::Loaded { path, texture }) => {
                assert_eq!(path, valid_str);
                assert_eq!((texture.width, texture.height), (2, 2));
                assert_eq!(texture.bgra.len(), 16);
            }
            other => panic!("expected Loaded, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
