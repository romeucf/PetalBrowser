//! Native Windows PC password re-authentication prompt (`CredUI` + `LogonUserW`).

use std::mem::size_of;
use std::ptr;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, ERROR_INSUFFICIENT_BUFFER, ERROR_LOGON_FAILURE, ERROR_SUCCESS,
    GetLastError, HANDLE, HWND,
};
use windows_sys::Win32::Security::Credentials::{
    CRED_PACK_GENERIC_CREDENTIALS, CREDUI_INFOW, CREDUIWIN_GENERIC, CredPackAuthenticationBufferW,
    CredUIPromptForWindowsCredentialsW, CredUnPackAuthenticationBufferW,
};
use windows_sys::Win32::Security::{
    LOGON32_LOGON_INTERACTIVE, LOGON32_LOGON_UNLOCK, LOGON32_PROVIDER_DEFAULT, LogonUserW,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::WindowsProgramming::GetUserNameW;

use super::to_wide_null;

/// Prompts for the active Windows user's PC password and verifies it with `LogonUserW`.
///
/// Returns `true` only when the user enters a valid Windows password for the signed-in account.
pub fn verify_windows_password(owner_hwnd: isize) -> bool {
    let expected_user = current_windows_username();
    let caption = to_wide_null("Petal Browser");
    let message = to_wide_null("Enter your Windows password to view your saved passwords.");
    let mut auth_package: u32 = 0;
    let mut auth_error: u32 = 0;
    let mut prefill = expected_user
        .as_deref()
        .and_then(pack_username_buffer)
        .unwrap_or_default();

    let ui_info = CREDUI_INFOW {
        cbSize: u32::try_from(size_of::<CREDUI_INFOW>()).unwrap_or(0),
        hwndParent: owner_hwnd as HWND,
        pszMessageText: message.as_ptr(),
        pszCaptionText: caption.as_ptr(),
        hbmBanner: ptr::null_mut(),
    };

    loop {
        let mut out_buf: *mut core::ffi::c_void = ptr::null_mut();
        let mut out_size: u32 = 0;
        let in_ptr = if prefill.is_empty() {
            ptr::null()
        } else {
            prefill.as_ptr().cast::<core::ffi::c_void>()
        };
        let in_size = u32::try_from(prefill.len()).unwrap_or(0);

        // SAFETY: `ui_info` and buffers remain valid across the modal Win32 dialog call.
        let status = unsafe {
            CredUIPromptForWindowsCredentialsW(
                &raw const ui_info,
                auth_error,
                &raw mut auth_package,
                in_ptr,
                in_size,
                &raw mut out_buf,
                &raw mut out_size,
                ptr::null_mut(),
                CREDUIWIN_GENERIC,
            )
        };

        if status == ERROR_CANCELLED || status != ERROR_SUCCESS || out_buf.is_null() {
            free_auth_buffer(out_buf, out_size);
            prefill.fill(0);
            return false;
        }

        let unpacked = unpack_credentials(out_buf, out_size);
        free_auth_buffer(out_buf, out_size);

        let Some(mut creds) = unpacked else {
            auth_error = ERROR_LOGON_FAILURE;
            continue;
        };

        let verified = validate_credentials(expected_user.as_deref(), &creds);
        creds.zeroize();
        if verified {
            prefill.fill(0);
            return true;
        }
        auth_error = ERROR_LOGON_FAILURE;
    }
}

struct UnpackedCreds {
    username: String,
    domain: String,
    password_utf16: Vec<u16>,
}

impl UnpackedCreds {
    fn zeroize(&mut self) {
        self.password_utf16.fill(0);
    }
}

fn free_auth_buffer(buf: *mut core::ffi::c_void, len_bytes: u32) {
    if !buf.is_null() {
        // SAFETY: `buf` was allocated by `CredUIPromptForWindowsCredentialsW` (`CoTaskMemAlloc`)
        // with length `len_bytes` and has not yet been freed.
        unsafe {
            ptr::write_bytes(buf.cast::<u8>(), 0, usize::try_from(len_bytes).unwrap_or(0));
            CoTaskMemFree(buf.cast_const());
        }
    }
}

fn current_windows_username() -> Option<String> {
    let mut len = 256_u32;
    let mut buf = vec![0_u16; usize::try_from(len).unwrap_or(256)];
    // SAFETY: `buf` holds `len` UTF-16 code units.
    let ok = unsafe { GetUserNameW(buf.as_mut_ptr(), &raw mut len) };
    if ok == 0 || len == 0 {
        return None;
    }
    let count = usize::try_from(len.saturating_sub(1)).unwrap_or(0);
    let name = String::from_utf16_lossy(&buf[..count.min(buf.len())]);
    (!name.trim().is_empty()).then_some(name)
}

fn pack_username_buffer(username: &str) -> Option<Vec<u8>> {
    let user_w = to_wide_null(username);
    let empty_w = [0_u16];
    let mut needed: u32 = 0;
    // SAFETY: Sizing query with null output buffer.
    let _ = unsafe {
        CredPackAuthenticationBufferW(
            CRED_PACK_GENERIC_CREDENTIALS,
            user_w.as_ptr(),
            empty_w.as_ptr(),
            ptr::null_mut(),
            &raw mut needed,
        )
    };
    if needed == 0 {
        return None;
    }
    let mut packed = vec![0_u8; usize::try_from(needed).ok()?];
    // SAFETY: `packed` is sized to `needed` bytes.
    let ok = unsafe {
        CredPackAuthenticationBufferW(
            CRED_PACK_GENERIC_CREDENTIALS,
            user_w.as_ptr(),
            empty_w.as_ptr(),
            packed.as_mut_ptr(),
            &raw mut needed,
        )
    };
    (ok != 0).then_some(packed)
}

fn unpack_credentials(buf: *const core::ffi::c_void, size: u32) -> Option<UnpackedCreds> {
    let mut user_len = 256_u32;
    let mut domain_len = 256_u32;
    let mut pass_len = 512_u32;

    for _ in 0..2 {
        let mut user_buf = vec![0_u16; usize::try_from(user_len).unwrap_or(256)];
        let mut domain_buf = vec![0_u16; usize::try_from(domain_len).unwrap_or(256)];
        let mut pass_buf = vec![0_u16; usize::try_from(pass_len).unwrap_or(512)];

        // SAFETY: Output buffers match the explicit lengths passed via pointers.
        let ok = unsafe {
            CredUnPackAuthenticationBufferW(
                0,
                buf,
                size,
                user_buf.as_mut_ptr(),
                &raw mut user_len,
                domain_buf.as_mut_ptr(),
                &raw mut domain_len,
                pass_buf.as_mut_ptr(),
                &raw mut pass_len,
            )
        };

        if ok != 0 {
            let username = utf16_z_to_string(&user_buf);
            let domain = utf16_z_to_string(&domain_buf);
            // Keep null-terminated password slice cleanly for `LogonUserW`.
            if !pass_buf.contains(&0) {
                pass_buf.push(0);
            }
            return Some(UnpackedCreds {
                username,
                domain,
                password_utf16: pass_buf,
            });
        }

        pass_buf.fill(0);
        // SAFETY: Reads thread-local Win32 error code immediately after failed unpack.
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
    }
    None
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&ch| ch == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Resolves canonical `(username, optional_domain)` and rejects mismatched Windows accounts.
fn resolve_logon_target(
    expected_user: Option<&str>,
    unpacked_user: &str,
    unpacked_domain: &str,
) -> Option<(String, Option<String>)> {
    let user_trimmed = unpacked_user.trim();
    if user_trimmed.is_empty() {
        return None;
    }
    let (split_dom, base_user) = match user_trimmed.split_once('\\') {
        Some((d, u)) => (d.trim(), u.trim()),
        None => ("", user_trimmed),
    };
    let domain = if !unpacked_domain.trim().is_empty() {
        Some(unpacked_domain.trim().to_owned())
    } else if !split_dom.is_empty() {
        Some(split_dom.to_owned())
    } else if base_user.contains('@') {
        None
    } else {
        Some(".".to_owned())
    };

    if let Some(expected) = expected_user {
        let expected_base = expected
            .trim()
            .rsplit_once('\\')
            .map_or(expected.trim(), |(_, u)| u);
        let matches_base = base_user.eq_ignore_ascii_case(expected_base);
        let matches_prefix = base_user
            .split_once('@')
            .is_some_and(|(local, _)| local.eq_ignore_ascii_case(expected_base));
        if !matches_base && !matches_prefix {
            return None;
        }
    }

    Some((base_user.to_owned(), domain))
}

fn validate_credentials(expected_user: Option<&str>, creds: &UnpackedCreds) -> bool {
    let Some((user, domain)) = resolve_logon_target(expected_user, &creds.username, &creds.domain)
    else {
        return false;
    };
    let user_w = to_wide_null(&user);
    let domain_w = domain.as_deref().map(to_wide_null);
    let domain_ptr = domain_w.as_ref().map_or(ptr::null(), Vec::as_ptr);

    try_logon(user_w.as_ptr(), domain_ptr, creds.password_utf16.as_ptr())
        || (domain_w.is_some()
            && try_logon(user_w.as_ptr(), ptr::null(), creds.password_utf16.as_ptr()))
}

fn try_logon(user_w: *const u16, domain_w: *const u16, pass_w: *const u16) -> bool {
    for logon_type in [LOGON32_LOGON_UNLOCK, LOGON32_LOGON_INTERACTIVE] {
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: Valid null-terminated wide strings and local `HANDLE` out pointer.
        let ok = unsafe {
            LogonUserW(
                user_w,
                domain_w,
                pass_w,
                logon_type,
                LOGON32_PROVIDER_DEFAULT,
                &raw mut token,
            )
        };
        if ok != 0 {
            if !token.is_null() {
                // SAFETY: `token` is a valid logon token handle returned by `LogonUserW`.
                unsafe { CloseHandle(token) };
            }
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::resolve_logon_target;

    #[test]
    fn resolves_local_and_domain_usernames_and_rejects_mismatch() {
        assert_eq!(
            resolve_logon_target(Some("leafo"), "leafo", ""),
            Some(("leafo".to_owned(), Some(".".to_owned())))
        );
        assert_eq!(
            resolve_logon_target(Some("leafo"), r"DESKTOP-1\LEAFO", ""),
            Some(("LEAFO".to_owned(), Some("DESKTOP-1".to_owned())))
        );
        assert_eq!(
            resolve_logon_target(Some("leafo"), "leafo@outlook.com", ""),
            Some(("leafo@outlook.com".to_owned(), None))
        );
        assert_eq!(resolve_logon_target(Some("leafo"), "otheruser", ""), None);
    }
}
