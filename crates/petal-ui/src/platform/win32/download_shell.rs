//! Native shell integration for download file actions.

use std::{
    ffi::OsString,
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::Win32::{
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    UI::{
        Shell::{
            FOLDERID_Downloads, ILCreateFromPathW, ILFree, SHGetKnownFolderPath,
            SHOpenFolderAndSelectItems, ShellExecuteW,
        },
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Resolves the Windows Downloads known folder without initializing a browser profile.
pub fn default_downloads_directory() -> io::Result<PathBuf> {
    let mut path = ptr::null_mut();
    // SAFETY: The Shell allocates a nul-terminated path and transfers ownership to the caller.
    unsafe {
        let status = SHGetKnownFolderPath(&FOLDERID_Downloads, 0, ptr::null_mut(), &raw mut path);
        if status < 0 || path.is_null() {
            return Err(io::Error::other(format!(
                "Windows couldn't find Downloads ({status:#x})"
            )));
        }
        let Some(length) = (0..32_768).find(|&index| *path.add(index) == 0) else {
            CoTaskMemFree(path.cast());
            return Err(io::Error::other(
                "Windows returned an invalid Downloads path",
            ));
        };
        let result = PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(
            path, length,
        )));
        CoTaskMemFree(path.cast());
        Ok(result)
    }
}

/// Opens a file or folder using its Windows Shell association.
pub fn open_download_path(path: &Path) -> io::Result<()> {
    let wide = wide_path(path);
    // SAFETY: The path is nul-terminated and all optional ShellExecute parameters are null.
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            ptr::null(),
            wide.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if result <= 32 {
        return Err(io::Error::other(format!(
            "Windows couldn't open this item ({result})"
        )));
    }
    Ok(())
}

/// Shows a local file selected in Windows Explorer.
pub fn reveal_download_path(path: &Path) -> io::Result<()> {
    let wide = wide_path(path);
    // SAFETY: The worker initializes COM, frees the PIDL, and balances COM initialization.
    unsafe {
        let com = CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED.unsigned_abs());
        if com < 0 {
            return Err(io::Error::other(format!(
                "Windows Shell unavailable ({com:#x})"
            )));
        }
        let item = ILCreateFromPathW(wide.as_ptr());
        let result = if item.is_null() {
            Err(io::Error::other("Windows couldn't resolve this file"))
        } else {
            let status = SHOpenFolderAndSelectItems(item, 0, ptr::null(), 0);
            ILFree(item);
            if status < 0 {
                Err(io::Error::other(format!(
                    "Explorer couldn't select this file ({status:#x})"
                )))
            } else {
                Ok(())
            }
        };
        CoUninitialize();
        result
    }
}
