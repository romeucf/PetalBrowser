//! Windows Default Browser registration (`HKCU`), Settings launch, and single-instance `WM_COPYDATA` link forwarding.

use super::{CLASS_NAME_UTF16, SharedWindowState, to_wide_null};
use crate::{UiCommand, UiError};
use std::cell::RefCell;
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::{BOOL, ERROR_SUCCESS, HANDLE, HWND, LPARAM};
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegGetValueW, RegSetValueExW,
};
use windows_sys::Win32::UI::Shell::{
    SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EnumWindows, GetClassNameW, GetPropW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, RemovePropW, SW_RESTORE, SW_SHOWNORMAL, SendMessageW,
    SetForegroundWindow, SetPropW, ShowWindow, WM_COPYDATA,
};

const APP_NAME: &str = "Petal Browser";
const APP_DESCRIPTION: &str = "Lightweight, low-memory web browser";
const PROG_ID: &str = "PetalHTML";
const PROG_FRIENDLY_NAME: &str = "Petal Browser Document";
const CAPABILITIES_KEY: &str = r"Software\Clients\StartMenuInternet\PetalBrowser\Capabilities";
const DEFAULT_SETTINGS_URI: &str = "ms-settings:defaultapps?registeredAppUser=Petal%20Browser";
const FALLBACK_SETTINGS_URI: &str = "ms-settings:defaultapps";
const PETAL_OPEN_URLS_MAGIC: usize = 0x5045_544C;
const PETAL_NEW_WINDOW_MAGIC: usize = 0x5045_544E;

const INTERACTIVE_PROP: &[u16] = &[
    b'P' as u16,
    b'e' as u16,
    b't' as u16,
    b'a' as u16,
    b'l' as u16,
    b'I' as u16,
    b'n' as u16,
    b't' as u16,
    b'e' as u16,
    b'r' as u16,
    b'a' as u16,
    b'c' as u16,
    b't' as u16,
    b'i' as u16,
    b'v' as u16,
    b'e' as u16,
    0,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegistryEntry {
    pub(crate) subkey: String,
    pub(crate) value_name: Option<String>,
    pub(crate) data: String,
}

pub(crate) fn build_registry_entries(exe_path: &Path) -> Vec<RegistryEntry> {
    let exe_str = exe_path.to_string_lossy();
    let icon = format!("{exe_str},0");
    let open_cmd = format!("\"{exe_str}\" -- \"%1\"");
    let exe_name = exe_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("petal-browser.exe");

    let mut entries = vec![
        entry(r"Software\Classes\PetalHTML", None, "Petal HTML Document"),
        entry(
            r"Software\Classes\PetalHTML",
            Some("FriendlyTypeName"),
            PROG_FRIENDLY_NAME,
        ),
        entry(r"Software\Classes\PetalHTML\DefaultIcon", None, &icon),
        entry(
            r"Software\Classes\PetalHTML\Application",
            Some("ApplicationName"),
            APP_NAME,
        ),
        entry(
            r"Software\Classes\PetalHTML\Application",
            Some("ApplicationDescription"),
            APP_DESCRIPTION,
        ),
        entry(
            r"Software\Classes\PetalHTML\Application",
            Some("ApplicationIcon"),
            &icon,
        ),
        entry(
            r"Software\Classes\PetalHTML\shell\open\command",
            None,
            &open_cmd,
        ),
        entry(
            r"Software\Clients\StartMenuInternet\PetalBrowser",
            None,
            APP_NAME,
        ),
        entry(
            r"Software\Clients\StartMenuInternet\PetalBrowser\DefaultIcon",
            None,
            &icon,
        ),
        entry(
            r"Software\Clients\StartMenuInternet\PetalBrowser\shell\open\command",
            None,
            &open_cmd,
        ),
        entry(CAPABILITIES_KEY, Some("ApplicationName"), APP_NAME),
        entry(
            CAPABILITIES_KEY,
            Some("ApplicationDescription"),
            APP_DESCRIPTION,
        ),
        entry(CAPABILITIES_KEY, Some("ApplicationIcon"), &icon),
        entry(
            &format!(r"{CAPABILITIES_KEY}\Startmenu"),
            Some("StartMenuInternet"),
            "PetalBrowser",
        ),
        entry(
            r"Software\RegisteredApplications",
            Some(APP_NAME),
            CAPABILITIES_KEY,
        ),
        entry(
            &format!(r"Software\Classes\Applications\{exe_name}"),
            Some("FriendlyAppName"),
            APP_NAME,
        ),
        entry(
            &format!(r"Software\Classes\Applications\{exe_name}\shell\open\command"),
            None,
            &open_cmd,
        ),
    ];

    for ext in [".htm", ".html", ".xhtml", ".svg", ".pdf"] {
        entries.push(entry(
            &format!(r"{CAPABILITIES_KEY}\FileAssociations"),
            Some(ext),
            PROG_ID,
        ));
        entries.push(entry(
            &format!(r"Software\Classes\Applications\{exe_name}\SupportedTypes"),
            Some(ext),
            "",
        ));
    }
    for scheme in ["http", "https"] {
        entries.push(entry(
            &format!(r"{CAPABILITIES_KEY}\URLAssociations"),
            Some(scheme),
            PROG_ID,
        ));
    }
    entries
}

fn entry(subkey: &str, value_name: Option<&str>, data: &str) -> RegistryEntry {
    RegistryEntry {
        subkey: subkey.to_owned(),
        value_name: value_name.map(ToOwned::to_owned),
        data: data.to_owned(),
    }
}

/// Registers Petal Browser under `HKEY_CURRENT_USER` so Windows Default Apps and "Open with" recognize it.
pub fn register_default_browser() -> Result<(), UiError> {
    let exe_path = std::env::current_exe().map_err(|err| {
        UiError::BackendUnavailable(format!("failed locating petal-browser executable: {err}"))
    })?;
    for reg_entry in build_registry_entries(&exe_path) {
        write_hkcu_string(
            &reg_entry.subkey,
            reg_entry.value_name.as_deref(),
            &reg_entry.data,
        )?;
    }
    // SAFETY: Notifies Windows Shell that file/URL associations under HKCU changed.
    unsafe {
        SHChangeNotify(
            i32::try_from(SHCNE_ASSOCCHANGED).unwrap_or(0x0800_0000),
            SHCNF_IDLIST,
            ptr::null(),
            ptr::null(),
        );
    }
    Ok(())
}

/// Registers Petal Browser and opens Windows Default Apps settings directly on Petal's page.
pub fn open_default_browser_settings() -> Result<(), UiError> {
    register_default_browser()?;
    if !launch_settings_uri(DEFAULT_SETTINGS_URI) && !launch_settings_uri(FALLBACK_SETTINGS_URI) {
        return Err(UiError::BackendUnavailable(
            "failed opening Windows Default Apps settings".to_owned(),
        ));
    }
    Ok(())
}

/// Returns `true` when both `http` and `https` `UserChoice` entries point to `PetalHTML`.
pub fn is_default_browser() -> bool {
    let https = read_hkcu_string(
        r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
        "ProgId",
    );
    let http = read_hkcu_string(
        r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\http\UserChoice",
        "ProgId",
    );
    matches!(
        (https.as_deref(), http.as_deref()),
        (Some(a), Some(b)) if a.eq_ignore_ascii_case(PROG_ID) && b.eq_ignore_ascii_case(PROG_ID)
    )
}

/// Attempts to forward external URLs (or focus request when empty) to an existing Petal window.
pub fn try_forward_urls_to_running_instance(urls: &[String]) -> bool {
    forward_to_running_instance(PETAL_OPEN_URLS_MAGIC, urls)
}

/// Attempts to forward a `--new-window` launch request (with optional URLs) to an existing Petal window.
pub fn try_forward_new_window_to_running_instance(urls: &[String]) -> bool {
    forward_to_running_instance(PETAL_NEW_WINDOW_MAGIC, urls)
}

fn forward_to_running_instance(magic: usize, urls: &[String]) -> bool {
    let Some(target) = find_interactive_petal_window() else {
        return false;
    };
    let payload = urls.join("\n");
    let bytes = payload.as_bytes();
    let cds = COPYDATASTRUCT {
        dwData: magic,
        cbData: u32::try_from(bytes.len()).unwrap_or(0),
        lpData: if bytes.is_empty() {
            ptr::null_mut()
        } else {
            bytes.as_ptr().cast_mut().cast()
        },
    };
    // SAFETY: `target` is a live `PetalChromeWnd` window; `SendMessageW` completes synchronously.
    unsafe {
        let mut pid = 0_u32;
        GetWindowThreadProcessId(target, &raw mut pid);
        if pid != 0 {
            AllowSetForegroundWindow(pid);
        }
        let handled = SendMessageW(target, WM_COPYDATA, 0, (&raw const cds) as LPARAM);
        if handled == 0 {
            return false;
        }
        if IsIconic(target) != 0 {
            ShowWindow(target, SW_RESTORE);
        }
        SetForegroundWindow(target);
    }
    true
}

pub(super) fn mark_interactive_window(hwnd: HWND) {
    // SAFETY: `hwnd` is a valid top-level window owned by this thread.
    unsafe { SetPropW(hwnd, INTERACTIVE_PROP.as_ptr(), 1 as HANDLE) };
}

pub(super) fn unmark_interactive_window(hwnd: HWND) {
    // SAFETY: `hwnd` is a valid top-level window being torn down on this thread.
    unsafe { RemovePropW(hwnd, INTERACTIVE_PROP.as_ptr()) };
}

pub(super) unsafe fn handle_wm_copydata(
    state_cell: &RefCell<SharedWindowState>,
    lparam: LPARAM,
) -> Option<isize> {
    if lparam == 0 {
        return None;
    }
    // SAFETY: Win32 guarantees `lparam` points to a readable `COPYDATASTRUCT` for this call.
    let cds = unsafe { &*(lparam as *const COPYDATASTRUCT) };
    if cds.dwData != PETAL_OPEN_URLS_MAGIC && cds.dwData != PETAL_NEW_WINDOW_MAGIC {
        return None;
    }
    let payload = if cds.cbData == 0 || cds.lpData.is_null() {
        ""
    } else {
        let len = usize::try_from(cds.cbData).unwrap_or(0);
        // SAFETY: `cbData` bytes are valid for the duration of `WM_COPYDATA`.
        let raw = unsafe { std::slice::from_raw_parts(cds.lpData.cast::<u8>(), len) };
        std::str::from_utf8(raw).ok()?
    };

    let mut state = state_cell.borrow_mut();
    let urls: Vec<String> = payload
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if cds.dwData == PETAL_NEW_WINDOW_MAGIC {
        if urls.is_empty() {
            state.commands.push_back(UiCommand::NewWindow);
        } else {
            state.commands.push_back(UiCommand::NewWindowWithUrls(urls));
        }
    } else if urls.is_empty() {
        state.commands.push_back(UiCommand::NewTab);
    } else {
        for url in urls {
            state.commands.push_back(UiCommand::OpenExternalUrl(url));
        }
    }
    Some(1)
}

unsafe extern "system" fn enum_interactive_petal_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return 1;
    }
    let mut class_buf = [0_u16; 64];
    let len = unsafe {
        GetClassNameW(
            hwnd,
            class_buf.as_mut_ptr(),
            i32::try_from(class_buf.len()).unwrap_or(64),
        )
    };
    let Ok(len_usize) = usize::try_from(len) else {
        return 1;
    };
    let expected = &CLASS_NAME_UTF16[..CLASS_NAME_UTF16.len().saturating_sub(1)];
    if class_buf.get(..len_usize) == Some(expected)
        && !unsafe { GetPropW(hwnd, INTERACTIVE_PROP.as_ptr()) }.is_null()
    {
        // SAFETY: `lparam` points to stack `HWND` owned by `find_interactive_petal_window`.
        unsafe { *(lparam as *mut HWND) = hwnd };
        return 0;
    }
    1
}

fn find_interactive_petal_window() -> Option<HWND> {
    let mut found: HWND = ptr::null_mut();
    // SAFETY: Synchronous top-level window enumeration using valid stack pointer.
    unsafe {
        EnumWindows(
            Some(enum_interactive_petal_window),
            (&raw mut found) as LPARAM,
        )
    };
    (!found.is_null()).then_some(found)
}

fn write_hkcu_string(subkey: &str, value_name: Option<&str>, data: &str) -> Result<(), UiError> {
    let subkey_w = to_wide_null(subkey);
    let mut key: HKEY = ptr::null_mut();
    // SAFETY: Creating/opening `HKEY_CURRENT_USER` subkey with `KEY_SET_VALUE`.
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            0,
            ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            ptr::null(),
            &raw mut key,
            ptr::null_mut(),
        )
    };
    if rc != ERROR_SUCCESS || key.is_null() {
        return Err(UiError::BackendUnavailable(format!(
            "RegCreateKeyExW failed for '{subkey}' (code {rc})"
        )));
    }
    let name_w = value_name.map(to_wide_null);
    let data_w = to_wide_null(data);
    let byte_len = u32::try_from(data_w.len() * std::mem::size_of::<u16>()).unwrap_or(u32::MAX);
    // SAFETY: `key` is open; `data_w` is null-terminated UTF-16 `REG_SZ`.
    let set_rc = unsafe {
        let rc = RegSetValueExW(
            key,
            name_w.as_ref().map_or(ptr::null(), Vec::as_ptr),
            0,
            REG_SZ,
            data_w.as_ptr().cast(),
            byte_len,
        );
        RegCloseKey(key);
        rc
    };
    if set_rc != ERROR_SUCCESS {
        return Err(UiError::BackendUnavailable(format!(
            "RegSetValueExW failed for '{subkey}' (code {set_rc})"
        )));
    }
    Ok(())
}

fn read_hkcu_string(subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w = to_wide_null(subkey);
    let name_w = to_wide_null(value_name);
    let mut buf = [0_u16; 256];
    let mut bytes = u32::try_from(buf.len() * std::mem::size_of::<u16>()).ok()?;
    // SAFETY: Queries UTF-16 `REG_SZ` string from `HKEY_CURRENT_USER`.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            name_w.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &raw mut bytes,
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }
    let u16_len = usize::try_from(bytes).ok()? / std::mem::size_of::<u16>();
    let slice = buf.get(..u16_len)?;
    let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
    Some(String::from_utf16_lossy(trimmed))
}

fn launch_settings_uri(uri: &str) -> bool {
    let verb = to_wide_null("open");
    let target = to_wide_null(uri);
    // SAFETY: Opens documented `ms-settings:` URI via Windows Shell.
    let res = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    (res as isize) > 32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_spec_registers_http_https_and_html_associations() {
        let exe = Path::new(r"C:\Program Files\Petal\petal-browser.exe");
        let entries = build_registry_entries(exe);
        assert!(entries.iter().any(|e| {
            e.subkey
                == r"Software\Clients\StartMenuInternet\PetalBrowser\Capabilities\URLAssociations"
                && e.value_name.as_deref() == Some("https")
                && e.data == "PetalHTML"
        }));
        assert!(entries.iter().any(|e| {
            e.subkey
                == r"Software\Clients\StartMenuInternet\PetalBrowser\Capabilities\FileAssociations"
                && e.value_name.as_deref() == Some(".html")
                && e.data == "PetalHTML"
        }));
        assert!(entries.iter().any(|e| {
            e.subkey == r"Software\RegisteredApplications"
                && e.value_name.as_deref() == Some("Petal Browser")
                && e.data == CAPABILITIES_KEY
        }));
        assert!(entries.iter().any(|e| {
            e.subkey == r"Software\Classes\PetalHTML\shell\open\command"
                && e.data == "\"C:\\Program Files\\Petal\\petal-browser.exe\" -- \"%1\""
        }));
    }

    #[test]
    fn wm_copydata_enqueues_external_urls_or_new_tab() {
        let state = RefCell::new(SharedWindowState::new(800, 600, 96));
        let urls = b"https://example.org\nfile:///C:/a.html";
        let cds = COPYDATASTRUCT {
            dwData: PETAL_OPEN_URLS_MAGIC,
            cbData: u32::try_from(urls.len()).unwrap(),
            lpData: urls.as_ptr().cast_mut().cast(),
        };
        assert_eq!(
            unsafe { handle_wm_copydata(&state, (&raw const cds) as LPARAM) },
            Some(1)
        );
        let empty = COPYDATASTRUCT {
            dwData: PETAL_OPEN_URLS_MAGIC,
            cbData: 0,
            lpData: ptr::null_mut(),
        };
        assert_eq!(
            unsafe { handle_wm_copydata(&state, (&raw const empty) as LPARAM) },
            Some(1)
        );
        let commands: Vec<UiCommand> = state.borrow_mut().commands.drain(..).collect();
        assert_eq!(
            commands,
            vec![
                UiCommand::OpenExternalUrl("https://example.org".to_owned()),
                UiCommand::OpenExternalUrl("file:///C:/a.html".to_owned()),
                UiCommand::NewTab,
            ]
        );
    }
}
