//! Windows browser detection and local password/login decryption (`DPAPI`, `BCrypt` AES-256-GCM,
//! `Firefox` `key4.db` PBES2/3DES, and CSV import).

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr;

use petal_core::PasswordRecord;
use petal_storage::{
    FirefoxPbeParams, count_chromium_login_rows, count_firefox_logins_json, decode_csv_bytes,
    extract_chromium_local_state, parse_firefox_login_blob, parse_firefox_logins_json,
    parse_firefox_pbe_blob, parse_firefox_profiles_ini, parse_passwords_csv,
    read_chromium_login_rows, read_firefox_key4_material,
};
use petal_ui::{BrowserKind, DetectedBrowserItem, ImportFeedback, ImportStatusTone};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_3DES_ALGORITHM, BCRYPT_AES_ALGORITHM, BCRYPT_ALG_HANDLE, BCRYPT_ALG_HANDLE_HMAC_FLAG,
    BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO, BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION,
    BCRYPT_BLOCK_PADDING, BCRYPT_CHAIN_MODE_CBC, BCRYPT_CHAIN_MODE_GCM, BCRYPT_CHAINING_MODE,
    BCRYPT_KEY_HANDLE, BCRYPT_SHA1_ALGORITHM, BCRYPT_SHA256_ALGORITHM,
    BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDecrypt, BCryptDeriveKeyPBKDF2,
    BCryptDestroyHash, BCryptDestroyKey, BCryptFinishHash, BCryptGenerateSymmetricKey,
    BCryptHashData, BCryptOpenAlgorithmProvider, BCryptSetProperty, CRYPT_INTEGER_BLOB,
    CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
};

#[derive(Debug, Clone)]
pub(super) enum BrowserSource {
    Chromium {
        user_data_dir: PathBuf,
        login_data_path: Option<PathBuf>,
    },
    Firefox {
        profile_dir: Option<PathBuf>,
    },
    CsvGuided {
        instructions: &'static str,
    },
}

/// Detected external browser profile ready for selection in the UI.
#[derive(Debug, Clone)]
pub(super) struct DetectedBrowserProfile {
    pub item: DetectedBrowserItem,
    pub source: BrowserSource,
}

/// Result summary from importing passwords from a detected browser or CSV file.
#[derive(Debug, Clone)]
pub(super) struct PasswordImportOutcome {
    pub records: Vec<PasswordRecord>,
    pub feedback: ImportFeedback,
}

struct ChromiumSpec {
    id_prefix: &'static str,
    name: &'static str,
    kind: BrowserKind,
    accent_rgb: u32,
    rel_user_data: &'static str,
    use_roaming: bool,
    single_profile: bool,
    exe_names: &'static [&'static str],
}

const CHROMIUM_SPECS: &[ChromiumSpec] = &[
    ChromiumSpec {
        id_prefix: "chrome",
        name: "Google Chrome",
        kind: BrowserKind::Chrome,
        accent_rgb: 0x42_85_F4,
        rel_user_data: r"Google\Chrome\User Data",
        use_roaming: false,
        single_profile: false,
        exe_names: &["chrome.exe"],
    },
    ChromiumSpec {
        id_prefix: "edge",
        name: "Microsoft Edge",
        kind: BrowserKind::Edge,
        accent_rgb: 0x00_78_D4,
        rel_user_data: r"Microsoft\Edge\User Data",
        use_roaming: false,
        single_profile: false,
        exe_names: &["msedge.exe"],
    },
    ChromiumSpec {
        id_prefix: "brave",
        name: "Brave",
        kind: BrowserKind::Brave,
        accent_rgb: 0xFB_54_2B,
        rel_user_data: r"BraveSoftware\Brave-Browser\User Data",
        use_roaming: false,
        single_profile: false,
        exe_names: &["brave.exe"],
    },
    ChromiumSpec {
        id_prefix: "opera",
        name: "Opera",
        kind: BrowserKind::Opera,
        accent_rgb: 0xFF_1B_2D,
        rel_user_data: r"Opera Software\Opera Stable",
        use_roaming: true,
        single_profile: true,
        exe_names: &["opera.exe"],
    },
    ChromiumSpec {
        id_prefix: "opera_gx",
        name: "Opera GX",
        kind: BrowserKind::OperaGx,
        accent_rgb: 0xFA_1E_4E,
        rel_user_data: r"Opera Software\Opera GX Stable",
        use_roaming: true,
        single_profile: true,
        exe_names: &["opera_gx.exe"],
    },
    ChromiumSpec {
        id_prefix: "vivaldi",
        name: "Vivaldi",
        kind: BrowserKind::Vivaldi,
        accent_rgb: 0xEF_39_39,
        rel_user_data: r"Vivaldi\User Data",
        use_roaming: false,
        single_profile: false,
        exe_names: &["vivaldi.exe"],
    },
    ChromiumSpec {
        id_prefix: "arc",
        name: "Arc",
        kind: BrowserKind::Arc,
        accent_rgb: 0xFF_53_6A,
        rel_user_data: r"Arc\User Data",
        use_roaming: false,
        single_profile: false,
        exe_names: &["Arc.exe"],
    },
    ChromiumSpec {
        id_prefix: "baidu",
        name: "Baidu Browser",
        kind: BrowserKind::Baidu,
        accent_rgb: 0x23_19_DC,
        rel_user_data: r"Baidu\BaiduBrowser\User Data",
        use_roaming: false,
        single_profile: false,
        exe_names: &["baidubrowser.exe", "spark.exe"],
    },
    ChromiumSpec {
        id_prefix: "chromium",
        name: "Chromium",
        kind: BrowserKind::Other,
        accent_rgb: 0x4B_8B_F5,
        rel_user_data: r"Chromium\User Data",
        use_roaming: false,
        single_profile: false,
        exe_names: &["chromium.exe"],
    },
];

struct FirefoxSpec {
    id_prefix: &'static str,
    name: &'static str,
    kind: BrowserKind,
    accent_rgb: u32,
    rel_roaming: &'static str,
    exe_names: &'static [&'static str],
}

const FIREFOX_SPECS: &[FirefoxSpec] = &[
    FirefoxSpec {
        id_prefix: "firefox",
        name: "Mozilla Firefox",
        kind: BrowserKind::Firefox,
        accent_rgb: 0xFF_71_39,
        rel_roaming: r"Mozilla\Firefox",
        exe_names: &["firefox.exe"],
    },
    FirefoxSpec {
        id_prefix: "waterfox",
        name: "Waterfox",
        kind: BrowserKind::Waterfox,
        accent_rgb: 0x00_8A_ED,
        rel_roaming: "Waterfox",
        exe_names: &["waterfox.exe"],
    },
    FirefoxSpec {
        id_prefix: "zen",
        name: "Zen",
        kind: BrowserKind::Zen,
        accent_rgb: 0xF7_6F_53,
        rel_roaming: "zen",
        exe_names: &["zen.exe"],
    },
    FirefoxSpec {
        id_prefix: "tor",
        name: "Tor Browser",
        kind: BrowserKind::Tor,
        accent_rgb: 0x95_1A_D1,
        rel_roaming: r"Tor Browser\Browser\TorBrowser\Data\Browser",
        exe_names: &["torbrowser.exe"],
    },
    FirefoxSpec {
        id_prefix: "librewolf",
        name: "LibreWolf",
        kind: BrowserKind::Firefox,
        accent_rgb: 0x00_AC_FF,
        rel_roaming: "librewolf",
        exe_names: &["librewolf.exe"],
    },
];

struct CsvGuidedSpec {
    id_prefix: &'static str,
    name: &'static str,
    kind: BrowserKind,
    accent_rgb: u32,
    local_rel: Option<&'static str>,
    roaming_rel: Option<&'static str>,
    store_package_prefix: Option<&'static str>,
    exe_names: &'static [&'static str],
    instructions: &'static str,
}

const CSV_GUIDED_SPECS: &[CsvGuidedSpec] = &[
    CsvGuidedSpec {
        id_prefix: "duckduckgo",
        name: "DuckDuckGo",
        kind: BrowserKind::DuckDuckGo,
        accent_rgb: 0xDE_58_33,
        local_rel: Some("DuckDuckGo"),
        roaming_rel: None,
        store_package_prefix: Some("DuckDuckGo.DesktopBrowser_"),
        exe_names: &["DuckDuckGo.exe"],
        instructions: "In DuckDuckGo, open Settings -> Passwords -> Export Passwords (.csv), then click \"Choose CSV file...\" below.",
    },
    CsvGuidedSpec {
        id_prefix: "safari",
        name: "Safari",
        kind: BrowserKind::Safari,
        accent_rgb: 0x21_8C_EE,
        local_rel: Some(r"Apple Computer\Safari"),
        roaming_rel: Some(r"Apple Computer\Safari"),
        store_package_prefix: None,
        exe_names: &["Safari.exe"],
        instructions: "In Safari (or Apple Passwords), choose File -> Export -> Passwords (.csv), then click \"Choose CSV file...\" below.",
    },
];

/// Scans `%LOCALAPPDATA%`, `%APPDATA%`, and Windows Registry `App Paths` for installed browsers.
pub(super) fn detect_installed_browsers() -> Vec<DetectedBrowserProfile> {
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let roaming_app_data = std::env::var_os("APPDATA").map(PathBuf::from);
    detect_installed_browsers_in(local_app_data.as_deref(), roaming_app_data.as_deref(), true)
}

fn resolve_chromium_user_data_dir(
    spec: &ChromiumSpec,
    local_app_data: Option<&Path>,
    roaming_app_data: Option<&Path>,
) -> Option<PathBuf> {
    let base = if spec.use_roaming {
        roaming_app_data
    } else {
        local_app_data
    };
    let primary = base.map(|b| b.join(spec.rel_user_data));
    if primary.as_ref().is_some_and(|p| p.is_dir()) {
        return primary;
    }
    if spec.id_prefix == "arc"
        && let Some(local) = local_app_data
    {
        let packages = local.join("Packages");
        if let Ok(entries) = std::fs::read_dir(&packages) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("TheBrowserCompany.Arc_") {
                    let store_ud = entry.path().join(r"LocalCache\Local\Arc\User Data");
                    if store_ud.is_dir() {
                        return Some(store_ud);
                    }
                }
            }
        }
    }
    if spec.id_prefix == "baidu"
        && let Some(local) = local_app_data
    {
        let spark = local.join(r"Baidu\Spark\User Data");
        if spark.is_dir() {
            return Some(spark);
        }
    }
    primary
}

fn resolve_firefox_root_dir(
    spec: &FirefoxSpec,
    local_app_data: Option<&Path>,
    roaming_app_data: Option<&Path>,
    check_user_desktop: bool,
) -> Option<PathBuf> {
    let primary = roaming_app_data.map(|b| b.join(spec.rel_roaming));
    if primary.as_ref().is_some_and(|p| p.is_dir()) {
        return primary;
    }
    if spec.id_prefix == "tor" {
        if let Some(local) = local_app_data {
            let local_tor = local.join(spec.rel_roaming);
            if local_tor.is_dir() {
                return Some(local_tor);
            }
        }
        if check_user_desktop && let Some(profile_home) = std::env::var_os("USERPROFILE") {
            let desktop_tor = PathBuf::from(profile_home)
                .join("Desktop")
                .join(spec.rel_roaming);
            if desktop_tor.is_dir() {
                return Some(desktop_tor);
            }
        }
    }
    primary
}

fn has_store_package(local_app_data: Option<&Path>, prefix: &str) -> bool {
    let Some(local) = local_app_data else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(local.join("Packages")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.path().is_dir() && entry.file_name().to_string_lossy().starts_with(prefix)
    })
}

#[allow(clippy::too_many_lines)]
pub(super) fn detect_installed_browsers_in(
    local_app_data: Option<&Path>,
    roaming_app_data: Option<&Path>,
    check_registry: bool,
) -> Vec<DetectedBrowserProfile> {
    let mut out = Vec::new();

    for spec in CHROMIUM_SPECS {
        let user_data = resolve_chromium_user_data_dir(spec, local_app_data, roaming_app_data);
        let mut added_profile = false;

        if let Some(ref ud_dir) = user_data
            && ud_dir.is_dir()
        {
            let local_state_info = std::fs::read_to_string(ud_dir.join("Local State"))
                .map(|txt| extract_chromium_local_state(&txt))
                .unwrap_or_default();

            if spec.single_profile {
                let root_db = ud_dir.join("Login Data");
                if root_db.is_file() {
                    let count = count_chromium_login_rows(&root_db);
                    out.push(make_chromium_entry(
                        spec,
                        ud_dir,
                        "Default",
                        "Default",
                        Some(root_db),
                        count,
                    ));
                    added_profile = true;
                }
            }

            let mut candidates = vec!["Default".to_owned()];
            if let Ok(entries) = std::fs::read_dir(ud_dir) {
                let mut extra: Vec<String> = entries
                    .flatten()
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        if name.starts_with("Profile ") && e.path().is_dir() {
                            Some(name)
                        } else {
                            None
                        }
                    })
                    .collect();
                extra.sort();
                candidates.extend(extra);
            }
            for dir_name in local_state_info.profile_names.keys() {
                if dir_name != "Guest Profile"
                    && dir_name != "System Profile"
                    && !candidates.contains(dir_name)
                {
                    candidates.push(dir_name.clone());
                }
            }

            for dir_name in candidates {
                if spec.single_profile && added_profile && dir_name == "Default" {
                    continue;
                }
                let login_db = ud_dir.join(&dir_name).join("Login Data");
                if login_db.is_file() {
                    let count = count_chromium_login_rows(&login_db);
                    let label = local_state_info
                        .profile_names
                        .get(&dir_name)
                        .cloned()
                        .unwrap_or_else(|| dir_name.clone());
                    out.push(make_chromium_entry(
                        spec,
                        ud_dir,
                        &dir_name,
                        &label,
                        Some(login_db),
                        count,
                    ));
                    added_profile = true;
                }
            }

            if !added_profile {
                out.push(make_chromium_entry(
                    spec,
                    ud_dir,
                    "Installed",
                    "",
                    None,
                    None,
                ));
                added_profile = true;
            }
        }

        if !added_profile && check_registry && is_exe_registered(spec.exe_names) {
            let ud_dir = user_data.unwrap_or_default();
            out.push(make_chromium_entry(
                spec,
                &ud_dir,
                "Installed",
                "",
                None,
                None,
            ));
        }
    }

    for spec in FIREFOX_SPECS {
        let root = resolve_firefox_root_dir(spec, local_app_data, roaming_app_data, check_registry);
        let mut added_profile = false;

        if let Some(ref ff_root) = root
            && ff_root.is_dir()
        {
            let profiles = std::fs::read_to_string(ff_root.join("profiles.ini"))
                .map(|ini| parse_firefox_profiles_ini(&ini))
                .unwrap_or_default();
            for prof in profiles {
                let prof_dir = if prof.is_relative {
                    ff_root.join(prof.path.replace('/', r"\"))
                } else {
                    PathBuf::from(&prof.path)
                };
                let logins_json = prof_dir.join("logins.json");
                let key4_db = prof_dir.join("key4.db");
                if logins_json.is_file() && key4_db.is_file() {
                    let count = count_firefox_logins_json(&logins_json);
                    out.push(make_firefox_entry(spec, &prof.name, Some(prof_dir), count));
                    added_profile = true;
                }
            }
            if !added_profile {
                let direct_default = ff_root.join("profile.default");
                let logins_json = direct_default.join("logins.json");
                let key4_db = direct_default.join("key4.db");
                if logins_json.is_file() && key4_db.is_file() {
                    let count = count_firefox_logins_json(&logins_json);
                    out.push(make_firefox_entry(
                        spec,
                        "Default",
                        Some(direct_default),
                        count,
                    ));
                    added_profile = true;
                }
            }
            if !added_profile && let Ok(entries) = std::fs::read_dir(ff_root.join("Profiles")) {
                let mut dirs: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                dirs.sort();
                for prof_dir in dirs {
                    let logins_json = prof_dir.join("logins.json");
                    let key4_db = prof_dir.join("key4.db");
                    if logins_json.is_file() && key4_db.is_file() {
                        let label = prof_dir
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("Default")
                            .to_owned();
                        let count = count_firefox_logins_json(&logins_json);
                        out.push(make_firefox_entry(spec, &label, Some(prof_dir), count));
                        added_profile = true;
                    }
                }
            }
            if !added_profile {
                out.push(make_firefox_entry(spec, "", None, None));
                added_profile = true;
            }
        }

        if !added_profile && check_registry && is_exe_registered(spec.exe_names) {
            out.push(make_firefox_entry(spec, "", None, None));
        }
    }

    for spec in CSV_GUIDED_SPECS {
        let found_local = spec
            .local_rel
            .is_some_and(|rel| local_app_data.is_some_and(|base| base.join(rel).is_dir()));
        let found_roaming = spec
            .roaming_rel
            .is_some_and(|rel| roaming_app_data.is_some_and(|base| base.join(rel).is_dir()));
        let found_store = spec
            .store_package_prefix
            .is_some_and(|prefix| has_store_package(local_app_data, prefix));
        let found_reg = check_registry && is_exe_registered(spec.exe_names);

        if found_local || found_roaming || found_store || found_reg {
            out.push(DetectedBrowserProfile {
                item: DetectedBrowserItem {
                    id: format!("{}:Installed", spec.id_prefix),
                    name: spec.name.to_owned(),
                    profile_label: String::new(),
                    kind: spec.kind,
                    accent_rgb: spec.accent_rgb,
                    detected_logins_hint: None,
                    has_data: false,
                    status_hint: "Installed · Export via CSV".to_owned(),
                },
                source: BrowserSource::CsvGuided {
                    instructions: spec.instructions,
                },
            });
        }
    }

    out
}

fn make_chromium_entry(
    spec: &ChromiumSpec,
    ud_dir: &Path,
    dir_key: &str,
    profile_label: &str,
    login_data_path: Option<PathBuf>,
    count: Option<usize>,
) -> DetectedBrowserProfile {
    let has_data = login_data_path.is_some();
    let status_hint = match count {
        Some(0) => "No saved logins yet".to_owned(),
        Some(1) => "1 login ready".to_owned(),
        Some(n) => format!("{n} logins ready"),
        None if has_data => "Saved logins found".to_owned(),
        None => "Installed · No saved logins".to_owned(),
    };
    DetectedBrowserProfile {
        item: DetectedBrowserItem {
            id: format!("{}:{dir_key}", spec.id_prefix),
            name: spec.name.to_owned(),
            profile_label: profile_label.to_owned(),
            kind: spec.kind,
            accent_rgb: spec.accent_rgb,
            detected_logins_hint: count,
            has_data,
            status_hint,
        },
        source: BrowserSource::Chromium {
            user_data_dir: ud_dir.to_path_buf(),
            login_data_path,
        },
    }
}

fn make_firefox_entry(
    spec: &FirefoxSpec,
    profile_label: &str,
    profile_dir: Option<PathBuf>,
    count: Option<usize>,
) -> DetectedBrowserProfile {
    let has_data = profile_dir.is_some();
    let status_hint = match count {
        Some(0) => "No saved logins yet".to_owned(),
        Some(1) => "1 login ready".to_owned(),
        Some(n) => format!("{n} logins ready"),
        None if has_data => "Saved logins found".to_owned(),
        None => "Installed · No saved logins".to_owned(),
    };
    DetectedBrowserProfile {
        item: DetectedBrowserItem {
            id: format!("{}:{profile_label}", spec.id_prefix),
            name: spec.name.to_owned(),
            profile_label: profile_label.to_owned(),
            kind: spec.kind,
            accent_rgb: spec.accent_rgb,
            detected_logins_hint: count,
            has_data,
            status_hint,
        },
        source: BrowserSource::Firefox { profile_dir },
    }
}

/// Imports and decrypts passwords & logins from the selected [`DetectedBrowserProfile`].
pub(super) fn import_from_detected_browser(
    profile: &DetectedBrowserProfile,
    now_secs: i64,
) -> PasswordImportOutcome {
    match &profile.source {
        BrowserSource::Chromium {
            user_data_dir,
            login_data_path,
        } => {
            let Some(login_db) = login_data_path else {
                return PasswordImportOutcome {
                    records: Vec::new(),
                    feedback: ImportFeedback {
                        tone: ImportStatusTone::Info,
                        title: format!("No saved passwords found in {}", profile.item.name),
                        detail: "You can still export a CSV from that browser and use \"Import from CSV File...\".".to_owned(),
                    },
                };
            };
            import_from_chromium_paths(
                &profile.item.name,
                &user_data_dir.join("Local State"),
                login_db,
                now_secs,
            )
        }
        BrowserSource::Firefox { profile_dir } => {
            let Some(dir) = profile_dir else {
                return PasswordImportOutcome {
                    records: Vec::new(),
                    feedback: ImportFeedback {
                        tone: ImportStatusTone::Info,
                        title: format!("No saved logins found in {}", profile.item.name),
                        detail: format!(
                            "You can export logins as CSV from {} Passwords and click \"Choose CSV file...\" below.",
                            profile.item.name
                        ),
                    },
                };
            };
            import_from_firefox_paths(&profile.item.name, dir, now_secs)
        }
        BrowserSource::CsvGuided { instructions } => PasswordImportOutcome {
            records: Vec::new(),
            feedback: ImportFeedback {
                tone: ImportStatusTone::Warning,
                title: format!(
                    "Export a CSV file from {} to import logins",
                    profile.item.name
                ),
                detail: (*instructions).to_owned(),
            },
        },
    }
}

#[allow(clippy::too_many_lines)]
pub(super) fn import_from_chromium_paths(
    browser_name: &str,
    local_state_path: &Path,
    login_data_path: &Path,
    now_secs: i64,
) -> PasswordImportOutcome {
    let local_state_info = std::fs::read_to_string(local_state_path)
        .map(|txt| extract_chromium_local_state(&txt))
        .unwrap_or_default();

    let aes_key = local_state_info
        .dpapi_encrypted_key
        .as_deref()
        .and_then(|blob| blob.strip_prefix(b"DPAPI"))
        .and_then(|dpapi_blob| dpapi_unprotect(dpapi_blob).ok());

    let raw_rows = match read_chromium_login_rows(login_data_path) {
        Ok(rows) => rows,
        Err(err) => {
            return PasswordImportOutcome {
                records: Vec::new(),
                feedback: ImportFeedback {
                    tone: ImportStatusTone::Error,
                    title: format!("Could not read {browser_name} logins"),
                    detail: format!(
                        "Close {browser_name} if it has the file locked, or use CSV import. ({err})"
                    ),
                },
            };
        }
    };

    if raw_rows.is_empty() {
        return PasswordImportOutcome {
            records: Vec::new(),
            feedback: ImportFeedback {
                tone: ImportStatusTone::Info,
                title: format!("{browser_name} has 0 saved passwords"),
                detail: "Try another browser or import a CSV password export.".to_owned(),
            },
        };
    }

    let mut records = Vec::new();
    let mut app_bound_skipped = 0_usize;
    let mut failed_count = 0_usize;

    for row in raw_rows {
        let origin_url = if row.origin_url.trim().is_empty() {
            row.action_url.trim().to_owned()
        } else {
            row.origin_url.trim().to_owned()
        };
        if origin_url.is_empty() {
            continue;
        }

        let blob = &row.encrypted_password;
        if blob.starts_with(b"v20") {
            app_bound_skipped += 1;
            continue;
        }

        let decrypted = if blob.starts_with(b"v10") || blob.starts_with(b"v11") {
            if let (Some(key), true) = (aes_key.as_deref(), blob.len() > 3 + 12 + 16) {
                let nonce = &blob[3..15];
                let body = &blob[15..];
                let (ciphertext, tag) = body.split_at(body.len() - 16);
                aes_256_gcm_decrypt(key, nonce, ciphertext, tag)
                    .ok()
                    .and_then(|plain| String::from_utf8(plain).ok())
            } else {
                None
            }
        } else {
            dpapi_unprotect(blob)
                .ok()
                .and_then(|plain| String::from_utf8(plain).ok())
        };

        if let Some(password) = decrypted {
            records.push(PasswordRecord {
                id: 0,
                origin_url,
                username: row.username,
                password,
                source_browser: browser_name.to_owned(),
                created_at_secs: if row.created_at_secs > 0 {
                    row.created_at_secs
                } else {
                    now_secs
                },
            });
        } else {
            failed_count += 1;
        }
    }

    let feedback = if !records.is_empty() && app_bound_skipped == 0 {
        ImportFeedback {
            tone: ImportStatusTone::Success,
            title: format!("Imported {} login(s) from {browser_name}!", records.len()),
            detail: "Your passwords are now saved locally in Petal and ready to use.".to_owned(),
        }
    } else if !records.is_empty() {
        ImportFeedback {
            tone: ImportStatusTone::Warning,
            title: format!(
                "Imported {} login(s) from {browser_name} ({app_bound_skipped} App-Bound skipped)",
                records.len()
            ),
            detail: format!(
                "{browser_name} protects newer v20 logins from other apps. Export a CSV in {browser_name} Settings to import the rest."
            ),
        }
    } else if app_bound_skipped > 0 {
        ImportFeedback {
            tone: ImportStatusTone::Warning,
            title: format!(
                "{browser_name} uses Windows App-Bound Encryption for {app_bound_skipped} login(s)"
            ),
            detail: format!(
                "In {browser_name}, open Password Manager -> Export passwords (.csv), then click \"Import from CSV File...\" right below!"
            ),
        }
    } else {
        ImportFeedback {
            tone: ImportStatusTone::Warning,
            title: format!("Could not decrypt {failed_count} password(s) from {browser_name}"),
            detail: "Try closing the browser or exporting a CSV file and clicking \"Import from CSV File...\".".to_owned(),
        }
    };

    PasswordImportOutcome { records, feedback }
}

#[allow(clippy::too_many_lines)]
pub(super) fn import_from_firefox_paths(
    browser_name: &str,
    profile_dir: &Path,
    now_secs: i64,
) -> PasswordImportOutcome {
    let key4_path = profile_dir.join("key4.db");
    let logins_path = profile_dir.join("logins.json");

    let key4 = match read_firefox_key4_material(&key4_path) {
        Ok(mat) => mat,
        Err(err) => {
            return PasswordImportOutcome {
                records: Vec::new(),
                feedback: ImportFeedback {
                    tone: ImportStatusTone::Error,
                    title: format!("Could not read {browser_name} key database"),
                    detail: format!("Try CSV export in {browser_name} instead. ({err})"),
                },
            };
        }
    };

    let Ok(check_pbe) = parse_firefox_pbe_blob(&key4.password_check_blob) else {
        return PasswordImportOutcome {
            records: Vec::new(),
            feedback: ImportFeedback {
                tone: ImportStatusTone::Warning,
                title: format!("Unsupported {browser_name} key format"),
                detail: "Please export your logins as CSV and use \"Import from CSV File...\"."
                    .to_owned(),
            },
        };
    };

    let Ok(check_plain) = decrypt_firefox_pbe(&key4.global_salt, &check_pbe) else {
        return PasswordImportOutcome {
            records: Vec::new(),
            feedback: ImportFeedback {
                tone: ImportStatusTone::Warning,
                title: format!("{browser_name} logins are protected by a Primary Password"),
                detail: format!(
                    "Export your logins to CSV from {browser_name} -> Passwords and click \"Import from CSV File...\"."
                ),
            },
        };
    };
    if check_plain != b"password-check" {
        return PasswordImportOutcome {
            records: Vec::new(),
            feedback: ImportFeedback {
                tone: ImportStatusTone::Warning,
                title: format!("{browser_name} has a Primary Password enabled"),
                detail: format!(
                    "Unlock & export a CSV from {browser_name} -> Passwords and click \"Import from CSV File...\"."
                ),
            },
        };
    }

    let Ok(key_pbe) = parse_firefox_pbe_blob(&key4.encrypted_key_blob) else {
        return PasswordImportOutcome {
            records: Vec::new(),
            feedback: ImportFeedback {
                tone: ImportStatusTone::Error,
                title: format!("Could not parse {browser_name} decryption key"),
                detail: "Please use CSV import below.".to_owned(),
            },
        };
    };
    let Ok(triple_des_key) = decrypt_firefox_pbe(&key4.global_salt, &key_pbe) else {
        return PasswordImportOutcome {
            records: Vec::new(),
            feedback: ImportFeedback {
                tone: ImportStatusTone::Error,
                title: format!("Could not unwrap {browser_name} decryption key"),
                detail: "Please use CSV import below.".to_owned(),
            },
        };
    };
    let Some(tdes_key) = triple_des_key.get(..24) else {
        return PasswordImportOutcome {
            records: Vec::new(),
            feedback: ImportFeedback {
                tone: ImportStatusTone::Error,
                title: format!("Unexpected {browser_name} key length"),
                detail: "Please use CSV import below.".to_owned(),
            },
        };
    };

    let logins_text = match std::fs::read_to_string(&logins_path) {
        Ok(txt) => txt,
        Err(err) => {
            return PasswordImportOutcome {
                records: Vec::new(),
                feedback: ImportFeedback {
                    tone: ImportStatusTone::Error,
                    title: format!("Could not read {browser_name} logins.json"),
                    detail: err.to_string(),
                },
            };
        }
    };
    let raw_logins = match parse_firefox_logins_json(&logins_text) {
        Ok(list) => list,
        Err(err) => {
            return PasswordImportOutcome {
                records: Vec::new(),
                feedback: ImportFeedback {
                    tone: ImportStatusTone::Error,
                    title: format!("Invalid {browser_name} logins.json format"),
                    detail: err.to_string(),
                },
            };
        }
    };

    let mut records = Vec::new();
    for raw in raw_logins {
        if raw.hostname.trim().is_empty() || raw.encrypted_password.is_empty() {
            continue;
        }
        let username = if raw.encrypted_username.is_empty() {
            String::new()
        } else {
            let Ok(user_blob) = parse_firefox_login_blob(&raw.encrypted_username) else {
                continue;
            };
            let Ok(user_bytes) = tdes_cbc_decrypt(tdes_key, &user_blob.iv, &user_blob.ciphertext)
            else {
                continue;
            };
            let Ok(u) = String::from_utf8(user_bytes) else {
                continue;
            };
            u
        };
        let Ok(pass_blob) = parse_firefox_login_blob(&raw.encrypted_password) else {
            continue;
        };
        let Ok(pass_bytes) = tdes_cbc_decrypt(tdes_key, &pass_blob.iv, &pass_blob.ciphertext)
        else {
            continue;
        };
        let Ok(password) = String::from_utf8(pass_bytes) else {
            continue;
        };
        records.push(PasswordRecord {
            id: 0,
            origin_url: raw.hostname,
            username,
            password,
            source_browser: browser_name.to_owned(),
            created_at_secs: if raw.created_at_secs > 0 {
                raw.created_at_secs
            } else {
                now_secs
            },
        });
    }

    let feedback = if records.is_empty() {
        ImportFeedback {
            tone: ImportStatusTone::Info,
            title: format!("No logins found in {browser_name}"),
            detail: "Try another browser or import a CSV export file below.".to_owned(),
        }
    } else {
        ImportFeedback {
            tone: ImportStatusTone::Success,
            title: format!("Imported {} login(s) from {browser_name}!", records.len()),
            detail: "Your passwords are now saved locally in Petal and ready to use.".to_owned(),
        }
    };

    PasswordImportOutcome { records, feedback }
}

/// Imports passwords from a user-selected CSV file.
pub(super) fn import_from_csv_file(path: &Path, now_secs: i64) -> PasswordImportOutcome {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(err) => {
            return PasswordImportOutcome {
                records: Vec::new(),
                feedback: ImportFeedback {
                    tone: ImportStatusTone::Error,
                    title: "Could not open CSV file".to_owned(),
                    detail: err.to_string(),
                },
            };
        }
    };
    let text = decode_csv_bytes(&bytes);
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("CSV File");
    match parse_passwords_csv(&text, "CSV Import", now_secs) {
        Ok(records) if records.is_empty() => PasswordImportOutcome {
            records,
            feedback: ImportFeedback {
                tone: ImportStatusTone::Info,
                title: format!("No passwords found in {filename}"),
                detail: "Check that the file contains url, username, and password columns."
                    .to_owned(),
            },
        },
        Ok(records) => PasswordImportOutcome {
            feedback: ImportFeedback {
                tone: ImportStatusTone::Success,
                title: format!("Imported {} login(s) from {filename}!", records.len()),
                detail: "Your passwords are now saved locally in Petal and ready to use."
                    .to_owned(),
            },
            records,
        },
        Err(err) => PasswordImportOutcome {
            records: Vec::new(),
            feedback: ImportFeedback {
                tone: ImportStatusTone::Error,
                title: format!("Could not parse {filename}"),
                detail: err.to_string(),
            },
        },
    }
}

// --- Windows Registry & Crypto Helpers ---

fn is_exe_registered(exe_names: &[&str]) -> bool {
    for exe in exe_names {
        let subkey = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if let Some(raw) = read_reg_sz(root, &subkey) {
                let exe_path = raw.trim().trim_matches('"');
                if Path::new(exe_path).is_file() {
                    return true;
                }
            }
        }
    }
    false
}

fn read_reg_sz(root: HKEY, subkey: &str) -> Option<String> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
    let mut buf = [0_u16; 512];
    let mut bytes = u32::try_from(buf.len() * std::mem::size_of::<u16>()).ok()?;
    // SAFETY: Queries default `REG_SZ`/`REG_EXPAND_SZ` value under `HKEY_CURRENT_USER`/`HKEY_LOCAL_MACHINE`.
    let rc = unsafe {
        RegGetValueW(
            root,
            subkey_w.as_ptr(),
            ptr::null(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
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
    let val = String::from_utf16_lossy(trimmed);
    (!val.trim().is_empty()).then_some(val)
}

fn dpapi_unprotect(encrypted: &[u8]) -> Result<Vec<u8>, &'static str> {
    if encrypted.is_empty() {
        return Err("empty DPAPI payload");
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(encrypted.len()).map_err(|_| "DPAPI input overflow")?,
        pbData: encrypted.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    // SAFETY: `input` points to valid bytes; `output` is freed via `LocalFree`.
    let ok = unsafe {
        CryptUnprotectData(
            &raw const input,
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err("CryptUnprotectData failed");
    }
    // SAFETY: `output.pbData` holds `output.cbData` bytes allocated by DPAPI until `LocalFree`.
    let plain = unsafe {
        let len = usize::try_from(output.cbData).unwrap_or(0);
        let slice = std::slice::from_raw_parts(output.pbData, len).to_vec();
        LocalFree(output.pbData.cast());
        slice
    };
    Ok(plain)
}

struct AlgHandle(BCRYPT_ALG_HANDLE);
impl Drop for AlgHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { BCryptCloseAlgorithmProvider(self.0, 0) };
        }
    }
}

struct KeyHandle(BCRYPT_KEY_HANDLE);
impl Drop for KeyHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { BCryptDestroyKey(self.0) };
        }
    }
}

fn aes_256_gcm_decrypt(
    key: &[u8],
    nonce: &[u8],
    ciphertext: &[u8],
    tag: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let mut alg_raw: BCRYPT_ALG_HANDLE = ptr::null_mut();
    // SAFETY: Standard Windows CNG AES algorithm handle.
    if unsafe {
        BCryptOpenAlgorithmProvider(&raw mut alg_raw, BCRYPT_AES_ALGORITHM, ptr::null(), 0)
    } != 0
    {
        return Err("BCryptOpenAlgorithmProvider(AES) failed");
    }
    let alg = AlgHandle(alg_raw);

    let mode_w: Vec<u16> = unsafe {
        let mut len = 0_usize;
        while *BCRYPT_CHAIN_MODE_GCM.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(BCRYPT_CHAIN_MODE_GCM, len + 1).to_vec()
    };
    let mode_bytes = u32::try_from(mode_w.len() * std::mem::size_of::<u16>()).unwrap_or(0);
    if unsafe {
        BCryptSetProperty(
            alg.0,
            BCRYPT_CHAINING_MODE,
            mode_w.as_ptr().cast(),
            mode_bytes,
            0,
        )
    } != 0
    {
        return Err("BCryptSetProperty(GCM) failed");
    }

    let mut key_raw: BCRYPT_KEY_HANDLE = ptr::null_mut();
    let key_len = u32::try_from(key.len()).map_err(|_| "AES key too large")?;
    if unsafe {
        BCryptGenerateSymmetricKey(
            alg.0,
            &raw mut key_raw,
            ptr::null_mut(),
            0,
            key.as_ptr(),
            key_len,
            0,
        )
    } != 0
    {
        return Err("BCryptGenerateSymmetricKey(AES) failed");
    }
    let sym_key = KeyHandle(key_raw);

    let mut auth = BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
        cbSize: u32::try_from(size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>()).unwrap_or(0),
        dwInfoVersion: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION,
        pbNonce: nonce.as_ptr().cast_mut(),
        cbNonce: u32::try_from(nonce.len()).map_err(|_| "nonce overflow")?,
        pbAuthData: ptr::null_mut(),
        cbAuthData: 0,
        pbTag: tag.as_ptr().cast_mut(),
        cbTag: u32::try_from(tag.len()).map_err(|_| "tag overflow")?,
        pbMacContext: ptr::null_mut(),
        cbMacContext: 0,
        cbAAD: 0,
        cbData: 0,
        dwFlags: 0,
    };

    let mut plain = vec![0_u8; ciphertext.len()];
    let mut written = 0_u32;
    let status = unsafe {
        BCryptDecrypt(
            sym_key.0,
            ciphertext.as_ptr(),
            u32::try_from(ciphertext.len()).map_err(|_| "ciphertext overflow")?,
            (&raw mut auth).cast::<c_void>(),
            ptr::null_mut(),
            0,
            plain.as_mut_ptr(),
            u32::try_from(plain.len()).unwrap_or(0),
            &raw mut written,
            0,
        )
    };
    if status != 0 {
        return Err("BCryptDecrypt(AES-GCM) failed");
    }
    plain.truncate(usize::try_from(written).unwrap_or(0));
    Ok(plain)
}

fn decrypt_firefox_pbe(
    global_salt: &[u8],
    pbe: &FirefoxPbeParams,
) -> Result<Vec<u8>, &'static str> {
    match pbe {
        FirefoxPbeParams::Pbes2Aes256Cbc {
            entry_salt,
            iterations,
            key_length,
            iv,
            ciphertext,
        } => {
            let k = sha1_bytes(global_salt)?;
            let derived = pbkdf2_hmac_sha256(&k, entry_salt, *iterations, *key_length)?;
            let actual_iv = normalize_firefox_aes_iv(iv);
            aes_256_cbc_decrypt(&derived, &actual_iv, ciphertext)
        }
        FirefoxPbeParams::LegacySha1TripleDes {
            entry_salt,
            ciphertext,
        } => {
            let hp = sha1_bytes(global_salt)?;
            let mut hp_es = Vec::with_capacity(hp.len() + entry_salt.len());
            hp_es.extend_from_slice(&hp);
            hp_es.extend_from_slice(entry_salt);
            let chp = sha1_bytes(&hp_es)?;

            let mut pes = entry_salt.clone();
            while pes.len() < 20 {
                pes.push(0);
            }
            let mut pes_es = Vec::with_capacity(pes.len() + entry_salt.len());
            pes_es.extend_from_slice(&pes);
            pes_es.extend_from_slice(entry_salt);

            let k1 = hmac_sha1(&chp, &pes_es)?;
            let tk = hmac_sha1(&chp, &pes)?;
            let mut tk_es = Vec::with_capacity(tk.len() + entry_salt.len());
            tk_es.extend_from_slice(&tk);
            tk_es.extend_from_slice(entry_salt);
            let k2 = hmac_sha1(&chp, &tk_es)?;
            let mut k = [0_u8; 40];
            k[..20].copy_from_slice(&k1);
            k[20..].copy_from_slice(&k2);
            let key = &k[..24];
            let iv = &k[32..40];
            tdes_cbc_decrypt(key, iv, ciphertext)
        }
    }
}

fn normalize_firefox_aes_iv(iv: &[u8]) -> Vec<u8> {
    if iv.len() == 16 {
        iv.to_vec()
    } else if iv.len() == 14 {
        let mut out = Vec::with_capacity(16);
        out.extend_from_slice(&[0x04, 0x0E]);
        out.extend_from_slice(iv);
        out
    } else {
        iv.to_vec()
    }
}

fn sha1_bytes(data: &[u8]) -> Result<[u8; 20], &'static str> {
    let mut alg_raw: BCRYPT_ALG_HANDLE = ptr::null_mut();
    if unsafe {
        BCryptOpenAlgorithmProvider(&raw mut alg_raw, BCRYPT_SHA1_ALGORITHM, ptr::null(), 0)
    } != 0
    {
        return Err("BCryptOpenAlgorithmProvider(SHA1) failed");
    }
    let alg = AlgHandle(alg_raw);
    let mut hash_raw = ptr::null_mut();
    if unsafe {
        BCryptCreateHash(
            alg.0,
            &raw mut hash_raw,
            ptr::null_mut(),
            0,
            ptr::null(),
            0,
            0,
        )
    } != 0
    {
        return Err("BCryptCreateHash(SHA1) failed");
    }
    let mut out = [0_u8; 20];
    let ok = unsafe {
        let s1 = BCryptHashData(
            hash_raw,
            data.as_ptr(),
            u32::try_from(data.len()).unwrap_or(0),
            0,
        );
        let s2 = BCryptFinishHash(hash_raw, out.as_mut_ptr(), 20, 0);
        BCryptDestroyHash(hash_raw);
        s1 == 0 && s2 == 0
    };
    if ok {
        Ok(out)
    } else {
        Err("SHA1 hashing failed")
    }
}

fn hmac_sha1(key: &[u8], data: &[u8]) -> Result<[u8; 20], &'static str> {
    let mut alg_raw: BCRYPT_ALG_HANDLE = ptr::null_mut();
    if unsafe {
        BCryptOpenAlgorithmProvider(
            &raw mut alg_raw,
            BCRYPT_SHA1_ALGORITHM,
            ptr::null(),
            BCRYPT_ALG_HANDLE_HMAC_FLAG,
        )
    } != 0
    {
        return Err("BCryptOpenAlgorithmProvider(HMAC-SHA1) failed");
    }
    let alg = AlgHandle(alg_raw);
    let mut hash_raw = ptr::null_mut();
    if unsafe {
        BCryptCreateHash(
            alg.0,
            &raw mut hash_raw,
            ptr::null_mut(),
            0,
            key.as_ptr(),
            u32::try_from(key.len()).unwrap_or(0),
            0,
        )
    } != 0
    {
        return Err("BCryptCreateHash(HMAC-SHA1) failed");
    }
    let mut out = [0_u8; 20];
    let ok = unsafe {
        let s1 = BCryptHashData(
            hash_raw,
            data.as_ptr(),
            u32::try_from(data.len()).unwrap_or(0),
            0,
        );
        let s2 = BCryptFinishHash(hash_raw, out.as_mut_ptr(), 20, 0);
        BCryptDestroyHash(hash_raw);
        s1 == 0 && s2 == 0
    };
    if ok { Ok(out) } else { Err("HMAC-SHA1 failed") }
}

fn pbkdf2_hmac_sha256(
    password: &[u8],
    salt: &[u8],
    iterations: u64,
    key_len: usize,
) -> Result<Vec<u8>, &'static str> {
    let mut alg_raw: BCRYPT_ALG_HANDLE = ptr::null_mut();
    if unsafe {
        BCryptOpenAlgorithmProvider(
            &raw mut alg_raw,
            BCRYPT_SHA256_ALGORITHM,
            ptr::null(),
            BCRYPT_ALG_HANDLE_HMAC_FLAG,
        )
    } != 0
    {
        return Err("BCryptOpenAlgorithmProvider(HMAC-SHA256) failed");
    }
    let alg = AlgHandle(alg_raw);
    let mut out = vec![0_u8; key_len];
    let status = unsafe {
        BCryptDeriveKeyPBKDF2(
            alg.0,
            password.as_ptr(),
            u32::try_from(password.len()).unwrap_or(0),
            salt.as_ptr(),
            u32::try_from(salt.len()).unwrap_or(0),
            iterations,
            out.as_mut_ptr(),
            u32::try_from(out.len()).unwrap_or(0),
            0,
        )
    };
    if status != 0 {
        return Err("BCryptDeriveKeyPBKDF2 failed");
    }
    Ok(out)
}

fn aes_256_cbc_decrypt(key: &[u8], iv: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, &'static str> {
    cbc_decrypt_with_alg(BCRYPT_AES_ALGORITHM, key, iv, ciphertext)
}

fn tdes_cbc_decrypt(key: &[u8], iv: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, &'static str> {
    cbc_decrypt_with_alg(BCRYPT_3DES_ALGORITHM, key, iv, ciphertext)
}

fn cbc_decrypt_with_alg(
    alg_id: windows_sys::core::PCWSTR,
    key: &[u8],
    iv: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let mut alg_raw: BCRYPT_ALG_HANDLE = ptr::null_mut();
    if unsafe { BCryptOpenAlgorithmProvider(&raw mut alg_raw, alg_id, ptr::null(), 0) } != 0 {
        return Err("BCryptOpenAlgorithmProvider(CBC) failed");
    }
    let alg = AlgHandle(alg_raw);

    let mode_w: Vec<u16> = unsafe {
        let mut len = 0_usize;
        while *BCRYPT_CHAIN_MODE_CBC.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(BCRYPT_CHAIN_MODE_CBC, len + 1).to_vec()
    };
    let mode_bytes = u32::try_from(mode_w.len() * std::mem::size_of::<u16>()).unwrap_or(0);
    if unsafe {
        BCryptSetProperty(
            alg.0,
            BCRYPT_CHAINING_MODE,
            mode_w.as_ptr().cast(),
            mode_bytes,
            0,
        )
    } != 0
    {
        return Err("BCryptSetProperty(CBC) failed");
    }

    let mut key_raw: BCRYPT_KEY_HANDLE = ptr::null_mut();
    if unsafe {
        BCryptGenerateSymmetricKey(
            alg.0,
            &raw mut key_raw,
            ptr::null_mut(),
            0,
            key.as_ptr(),
            u32::try_from(key.len()).unwrap_or(0),
            0,
        )
    } != 0
    {
        return Err("BCryptGenerateSymmetricKey(CBC) failed");
    }
    let sym_key = KeyHandle(key_raw);

    let mut iv_copy = iv.to_vec();
    let mut plain = vec![0_u8; ciphertext.len().max(16)];
    let mut written = 0_u32;
    let status = unsafe {
        BCryptDecrypt(
            sym_key.0,
            ciphertext.as_ptr(),
            u32::try_from(ciphertext.len()).unwrap_or(0),
            ptr::null(),
            iv_copy.as_mut_ptr(),
            u32::try_from(iv_copy.len()).unwrap_or(0),
            plain.as_mut_ptr(),
            u32::try_from(plain.len()).unwrap_or(0),
            &raw mut written,
            BCRYPT_BLOCK_PADDING,
        )
    };
    if status != 0 {
        return Err("BCryptDecrypt(CBC) failed");
    }
    plain.truncate(usize::try_from(written).unwrap_or(0));
    Ok(plain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::Cryptography::{BCryptEncrypt, CryptProtectData};

    fn dpapi_protect_for_test(plain: &[u8]) -> Vec<u8> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(plain.len()).unwrap(),
            pbData: plain.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &raw const input,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            )
        };
        assert_ne!(ok, 0);
        unsafe {
            let res = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData.cast());
            res
        }
    }

    fn aes_256_gcm_encrypt_for_test(key: &[u8], nonce: &[u8], plain: &[u8]) -> Vec<u8> {
        let mut alg_raw: BCRYPT_ALG_HANDLE = ptr::null_mut();
        assert_eq!(
            unsafe {
                BCryptOpenAlgorithmProvider(&raw mut alg_raw, BCRYPT_AES_ALGORITHM, ptr::null(), 0)
            },
            0
        );
        let alg = AlgHandle(alg_raw);
        let mode_w: Vec<u16> = unsafe {
            let mut len = 0_usize;
            while *BCRYPT_CHAIN_MODE_GCM.add(len) != 0 {
                len += 1;
            }
            std::slice::from_raw_parts(BCRYPT_CHAIN_MODE_GCM, len + 1).to_vec()
        };
        assert_eq!(
            unsafe {
                BCryptSetProperty(
                    alg.0,
                    BCRYPT_CHAINING_MODE,
                    mode_w.as_ptr().cast(),
                    u32::try_from(mode_w.len() * 2).unwrap(),
                    0,
                )
            },
            0
        );
        let mut key_raw: BCRYPT_KEY_HANDLE = ptr::null_mut();
        assert_eq!(
            unsafe {
                BCryptGenerateSymmetricKey(
                    alg.0,
                    &raw mut key_raw,
                    ptr::null_mut(),
                    0,
                    key.as_ptr(),
                    u32::try_from(key.len()).unwrap(),
                    0,
                )
            },
            0
        );
        let sym_key = KeyHandle(key_raw);
        let mut tag = [0_u8; 16];
        let mut auth = BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
            cbSize: u32::try_from(size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>()).unwrap(),
            dwInfoVersion: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION,
            pbNonce: nonce.as_ptr().cast_mut(),
            cbNonce: u32::try_from(nonce.len()).unwrap(),
            pbAuthData: ptr::null_mut(),
            cbAuthData: 0,
            pbTag: tag.as_mut_ptr(),
            cbTag: 16,
            pbMacContext: ptr::null_mut(),
            cbMacContext: 0,
            cbAAD: 0,
            cbData: 0,
            dwFlags: 0,
        };
        let mut out = vec![0_u8; plain.len()];
        let mut written = 0_u32;
        assert_eq!(
            unsafe {
                BCryptEncrypt(
                    sym_key.0,
                    plain.as_ptr(),
                    u32::try_from(plain.len()).unwrap(),
                    (&raw mut auth).cast::<c_void>(),
                    ptr::null_mut(),
                    0,
                    out.as_mut_ptr(),
                    u32::try_from(out.len()).unwrap(),
                    &raw mut written,
                    0,
                )
            },
            0
        );
        let mut blob = Vec::with_capacity(3 + nonce.len() + out.len() + tag.len());
        blob.extend_from_slice(b"v10");
        blob.extend_from_slice(nonce);
        blob.extend_from_slice(&out);
        blob.extend_from_slice(&tag);
        blob
    }

    fn encode_b64_for_test(input: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in input.chunks(3) {
            let b0 = u32::from(chunk[0]);
            let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
            let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
            let triple = (b0 << 16) | (b1 << 8) | b2;
            out.push(char::from(TABLE[((triple >> 18) & 0x3F) as usize]));
            out.push(char::from(TABLE[((triple >> 12) & 0x3F) as usize]));
            out.push(if chunk.len() > 1 {
                char::from(TABLE[((triple >> 6) & 0x3F) as usize])
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                char::from(TABLE[(triple & 0x3F) as usize])
            } else {
                '='
            });
        }
        out
    }

    #[test]
    fn detects_and_decrypts_synthetic_chromium_v10_and_v20_profiles() {
        let root =
            std::env::temp_dir().join(format!("petal_browser_import_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let chrome_ud = root.join(r"Google\Chrome\User Data");
        let default_dir = chrome_ud.join("Default");
        std::fs::create_dir_all(&default_dir).unwrap();

        let master_key = [0x42_u8; 32];
        let mut dpapi_key_blob = b"DPAPI".to_vec();
        dpapi_key_blob.extend_from_slice(&dpapi_protect_for_test(&master_key));
        let local_state = format!(
            "{{\"os_crypt\":{{\"encrypted_key\":\"{}\"}},\"profile\":{{\"info_cache\":{{\"Default\":{{\"name\":\"Personal\"}}}}}}}}",
            encode_b64_for_test(&dpapi_key_blob)
        );
        std::fs::write(chrome_ud.join("Local State"), local_state).unwrap();

        let login_db = default_dir.join("Login Data");
        {
            let conn = rusqlite::Connection::open(&login_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE logins (
                    origin_url TEXT NOT NULL,
                    action_url TEXT NOT NULL,
                    username_value TEXT,
                    password_value BLOB,
                    date_created INTEGER NOT NULL DEFAULT 0,
                    blacklisted_by_user INTEGER NOT NULL DEFAULT 0
                );",
            )
            .unwrap();
            let v10_blob = aes_256_gcm_encrypt_for_test(&master_key, &[0x11_u8; 12], b"hunter2!");
            conn.execute(
                "INSERT INTO logins (origin_url, action_url, username_value, password_value, date_created, blacklisted_by_user)
                 VALUES (?1, '', ?2, ?3, 13350000000000000, 0);",
                rusqlite::params!["https://example.com", "alice@example.com", v10_blob],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO logins (origin_url, action_url, username_value, password_value, date_created, blacklisted_by_user)
                 VALUES (?1, '', ?2, ?3, 13350000000000000, 0);",
                rusqlite::params!["https://bank.example", "bob", b"v20encryptedblob".to_vec()],
            )
            .unwrap();
        }

        let detected = detect_installed_browsers_in(Some(&root), None, false);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].item.name, "Google Chrome");
        assert_eq!(detected[0].item.profile_label, "Personal");
        assert_eq!(detected[0].item.detected_logins_hint, Some(2));

        let outcome = import_from_detected_browser(&detected[0], 1_700_000_000);
        assert_eq!(outcome.records.len(), 1);
        assert_eq!(outcome.records[0].origin_url, "https://example.com");
        assert_eq!(outcome.records[0].username, "alice@example.com");
        assert_eq!(outcome.records[0].password, "hunter2!");
        assert_eq!(outcome.feedback.tone, ImportStatusTone::Warning);
        assert!(outcome.feedback.title.contains("1 App-Bound skipped"));

        // Also verify CSV file import edge cases (valid, missing file).
        let csv_path = root.join("exported.csv");
        std::fs::write(
            &csv_path,
            "name,url,username,password\nGitLab,https://gitlab.com,dev,pass123\n",
        )
        .unwrap();
        let csv_ok = import_from_csv_file(&csv_path, 1_700_000_123);
        assert_eq!(csv_ok.records.len(), 1);
        assert_eq!(csv_ok.records[0].origin_url, "https://gitlab.com");
        assert_eq!(csv_ok.feedback.tone, ImportStatusTone::Success);

        let csv_missing = import_from_csv_file(&root.join("missing.csv"), 1_700_000_123);
        assert!(csv_missing.records.is_empty());
        assert_eq!(csv_missing.feedback.tone, ImportStatusTone::Error);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn detects_and_decrypts_synthetic_firefox_pbes2_profile() {
        use windows_sys::Win32::Security::Cryptography::BCryptEncrypt;

        fn cbc_encrypt_for_test(
            alg_id: windows_sys::core::PCWSTR,
            key: &[u8],
            iv: &[u8],
            plain: &[u8],
        ) -> Vec<u8> {
            let mut alg_raw: BCRYPT_ALG_HANDLE = ptr::null_mut();
            assert_eq!(
                unsafe { BCryptOpenAlgorithmProvider(&raw mut alg_raw, alg_id, ptr::null(), 0) },
                0
            );
            let alg = AlgHandle(alg_raw);
            let mode_w: Vec<u16> = unsafe {
                let mut len = 0_usize;
                while *BCRYPT_CHAIN_MODE_CBC.add(len) != 0 {
                    len += 1;
                }
                std::slice::from_raw_parts(BCRYPT_CHAIN_MODE_CBC, len + 1).to_vec()
            };
            assert_eq!(
                unsafe {
                    BCryptSetProperty(
                        alg.0,
                        BCRYPT_CHAINING_MODE,
                        mode_w.as_ptr().cast(),
                        u32::try_from(mode_w.len() * 2).unwrap(),
                        0,
                    )
                },
                0
            );
            let mut key_raw: BCRYPT_KEY_HANDLE = ptr::null_mut();
            assert_eq!(
                unsafe {
                    BCryptGenerateSymmetricKey(
                        alg.0,
                        &raw mut key_raw,
                        ptr::null_mut(),
                        0,
                        key.as_ptr(),
                        u32::try_from(key.len()).unwrap(),
                        0,
                    )
                },
                0
            );
            let sym_key = KeyHandle(key_raw);
            let mut iv_copy = iv.to_vec();
            let mut out = vec![0_u8; plain.len() + 32];
            let mut written = 0_u32;
            assert_eq!(
                unsafe {
                    BCryptEncrypt(
                        sym_key.0,
                        plain.as_ptr(),
                        u32::try_from(plain.len()).unwrap(),
                        ptr::null(),
                        iv_copy.as_mut_ptr(),
                        u32::try_from(iv_copy.len()).unwrap(),
                        out.as_mut_ptr(),
                        u32::try_from(out.len()).unwrap(),
                        &raw mut written,
                        BCRYPT_BLOCK_PADDING,
                    )
                },
                0
            );
            out.truncate(written as usize);
            out
        }

        fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
            let mut out = vec![tag, u8::try_from(body.len()).unwrap()];
            out.extend_from_slice(body);
            out
        }

        fn make_pbes2_blob(
            global_salt: &[u8],
            entry_salt: &[u8],
            iv: &[u8],
            plain: &[u8],
        ) -> Vec<u8> {
            let k = sha1_bytes(global_salt).unwrap();
            let derived = pbkdf2_hmac_sha256(&k, entry_salt, 1, 32).unwrap();
            let ct = cbc_encrypt_for_test(BCRYPT_AES_ALGORITHM, &derived, iv, plain);
            let kdf_params = [tlv(0x04, entry_salt), tlv(0x02, &[0x01])].concat();
            let kdf_seq = [
                tlv(
                    0x06,
                    &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x05, 0x0C],
                ),
                tlv(0x30, &kdf_params),
            ]
            .concat();
            let enc_seq = [tlv(0x06, &[0x01]), tlv(0x04, iv)].concat();
            let pbes2_params = [tlv(0x30, &kdf_seq), tlv(0x30, &enc_seq)].concat();
            let alg_seq = [
                tlv(
                    0x06,
                    &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x05, 0x0D],
                ),
                tlv(0x30, &pbes2_params),
            ]
            .concat();
            tlv(0x30, &[tlv(0x30, &alg_seq), tlv(0x04, &ct)].concat())
        }

        fn make_login_blob(tdes_key: &[u8], iv: &[u8], plain: &[u8]) -> String {
            let ct = cbc_encrypt_for_test(BCRYPT_3DES_ALGORITHM, tdes_key, iv, plain);
            let alg = [
                tlv(0x06, &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x03, 0x07]),
                tlv(0x04, iv),
            ]
            .concat();
            let der = tlv(
                0x30,
                &[tlv(0x04, &[0xF8; 16]), tlv(0x30, &alg), tlv(0x04, &ct)].concat(),
            );
            encode_b64_for_test(&der)
        }

        let root =
            std::env::temp_dir().join(format!("petal_firefox_import_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ff_root = root.join(r"Mozilla\Firefox");
        let prof_dir = ff_root.join(r"Profiles\test.default-release");
        std::fs::create_dir_all(&prof_dir).unwrap();

        std::fs::write(
            ff_root.join("profiles.ini"),
            "[Profile0]\nName=default-release\nIsRelative=1\nPath=Profiles/test.default-release\nDefault=1\n",
        )
        .unwrap();

        let global_salt = [0x12_u8; 20];
        let entry_salt = [0x34_u8; 32];
        let aes_iv = [0x56_u8; 16];
        let tdes_key = [0x78_u8; 24];
        let item2 = make_pbes2_blob(&global_salt, &entry_salt, &aes_iv, b"password-check");
        let a11 = make_pbes2_blob(&global_salt, &entry_salt, &aes_iv, &tdes_key);

        {
            let conn = rusqlite::Connection::open(prof_dir.join("key4.db")).unwrap();
            conn.execute_batch(
                "CREATE TABLE metadata (id TEXT PRIMARY KEY, item1 BLOB, item2 BLOB);
                 CREATE TABLE nssPrivate (id BLOB, a11 BLOB, a102 BLOB);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO metadata (id, item1, item2) VALUES ('password', ?1, ?2);",
                rusqlite::params![global_salt.as_slice(), item2],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO nssPrivate (id, a11, a102) VALUES (?1, ?2, ?3);",
                rusqlite::params![vec![1_u8], a11, vec![0xF8_u8; 16]],
            )
            .unwrap();
        }

        let enc_user = make_login_blob(&tdes_key, &[0x01_u8; 8], b"ff_user@example.com");
        let enc_pass = make_login_blob(&tdes_key, &[0x02_u8; 8], b"ff_secret_pass");
        let logins_json = format!(
            "{{\"logins\":[{{\"hostname\":\"https://mozilla.org\",\"encryptedUsername\":\"{enc_user}\",\"encryptedPassword\":\"{enc_pass}\",\"timeCreated\":1700000000000}}]}}"
        );
        std::fs::write(prof_dir.join("logins.json"), logins_json).unwrap();

        let detected = detect_installed_browsers_in(None, Some(&root), false);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].item.name, "Mozilla Firefox");
        assert_eq!(detected[0].item.detected_logins_hint, Some(1));

        let outcome = import_from_detected_browser(&detected[0], 1_700_000_000);
        assert_eq!(outcome.records.len(), 1);
        assert_eq!(outcome.records[0].origin_url, "https://mozilla.org");
        assert_eq!(outcome.records[0].username, "ff_user@example.com");
        assert_eq!(outcome.records[0].password, "ff_secret_pass");
        assert_eq!(outcome.feedback.tone, ImportStatusTone::Success);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn detects_store_arc_opera_default_profile_and_legacy_firefox_sha1_3des() {
        use windows_sys::Win32::Security::Cryptography::BCryptEncrypt;

        let root =
            std::env::temp_dir().join(format!("petal_extra_import_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let local = root.join("Local");
        let roaming = root.join("Roaming");

        // Store-packaged Arc + Opera with Default/Login Data.
        let arc_default = local
            .join(r"Packages\TheBrowserCompany.Arc_12345\LocalCache\Local\Arc\User Data\Default");
        std::fs::create_dir_all(&arc_default).unwrap();
        {
            let conn = rusqlite::Connection::open(arc_default.join("Login Data")).unwrap();
            conn.execute_batch(
                "CREATE TABLE logins (
                    origin_url TEXT NOT NULL,
                    action_url TEXT NOT NULL,
                    username_value TEXT,
                    password_value BLOB,
                    date_created INTEGER NOT NULL DEFAULT 0,
                    blacklisted_by_user INTEGER NOT NULL DEFAULT 0
                );",
            )
            .unwrap();
        }
        let opera_default = roaming.join(r"Opera Software\Opera Stable\Default");
        std::fs::create_dir_all(&opera_default).unwrap();
        {
            let conn = rusqlite::Connection::open(opera_default.join("Login Data")).unwrap();
            conn.execute_batch(
                "CREATE TABLE logins (
                    origin_url TEXT NOT NULL,
                    action_url TEXT NOT NULL,
                    username_value TEXT,
                    password_value BLOB,
                    date_created INTEGER NOT NULL DEFAULT 0,
                    blacklisted_by_user INTEGER NOT NULL DEFAULT 0
                );",
            )
            .unwrap();
        }

        let detected = detect_installed_browsers_in(Some(&local), Some(&roaming), false);
        assert!(
            detected
                .iter()
                .any(|b| b.item.name == "Arc" && b.item.has_data)
        );
        assert!(
            detected
                .iter()
                .any(|b| b.item.name == "Opera" && b.item.has_data)
        );

        // Legacy NSS pbeWithSHA1And3-KeyTripleDES-CBC key4.db decryption path.
        let global_salt = [0x21_u8; 20];
        let entry_salt = [0x43_u8; 20];
        let hp = sha1_bytes(&global_salt).unwrap();
        let chp = sha1_bytes(&[hp.as_slice(), &entry_salt].concat()).unwrap();
        let pes_es = [entry_salt.as_slice(), &entry_salt].concat();
        let k1 = hmac_sha1(&chp, &pes_es).unwrap();
        let tk = hmac_sha1(&chp, &entry_salt).unwrap();
        let k2 = hmac_sha1(&chp, &[tk.as_slice(), &entry_salt].concat()).unwrap();
        let k = [k1.as_slice(), k2.as_slice()].concat();
        let tdes_key = &k[..24];
        let tdes_iv = &k[32..40];

        let mut alg_raw: BCRYPT_ALG_HANDLE = ptr::null_mut();
        assert_eq!(
            unsafe {
                BCryptOpenAlgorithmProvider(&raw mut alg_raw, BCRYPT_3DES_ALGORITHM, ptr::null(), 0)
            },
            0
        );
        let alg = AlgHandle(alg_raw);
        let mode_w: Vec<u16> = unsafe {
            let mut len = 0_usize;
            while *BCRYPT_CHAIN_MODE_CBC.add(len) != 0 {
                len += 1;
            }
            std::slice::from_raw_parts(BCRYPT_CHAIN_MODE_CBC, len + 1).to_vec()
        };
        assert_eq!(
            unsafe {
                BCryptSetProperty(
                    alg.0,
                    BCRYPT_CHAINING_MODE,
                    mode_w.as_ptr().cast(),
                    u32::try_from(mode_w.len() * 2).unwrap(),
                    0,
                )
            },
            0
        );
        let mut key_raw: BCRYPT_KEY_HANDLE = ptr::null_mut();
        assert_eq!(
            unsafe {
                BCryptGenerateSymmetricKey(
                    alg.0,
                    &raw mut key_raw,
                    ptr::null_mut(),
                    0,
                    tdes_key.as_ptr(),
                    24,
                    0,
                )
            },
            0
        );
        let sym_key = KeyHandle(key_raw);
        let mut iv_copy = tdes_iv.to_vec();
        let mut ct = vec![0_u8; 32];
        let mut written = 0_u32;
        assert_eq!(
            unsafe {
                BCryptEncrypt(
                    sym_key.0,
                    b"password-check".as_ptr(),
                    14,
                    ptr::null(),
                    iv_copy.as_mut_ptr(),
                    8,
                    ct.as_mut_ptr(),
                    32,
                    &raw mut written,
                    BCRYPT_BLOCK_PADDING,
                )
            },
            0
        );
        ct.truncate(written as usize);

        let pbe = FirefoxPbeParams::LegacySha1TripleDes {
            entry_salt: entry_salt.to_vec(),
            ciphertext: ct,
        };
        let decrypted = decrypt_firefox_pbe(&global_salt, &pbe).unwrap();
        assert_eq!(decrypted, b"password-check");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_extended_browser_catalog_and_kinds() {
        let root =
            std::env::temp_dir().join(format!("petal_ext_browsers_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let local = root.join("local");
        let roaming = root.join("roaming");

        std::fs::create_dir_all(roaming.join(r"Opera Software\Opera GX Stable")).unwrap();
        std::fs::create_dir_all(roaming.join("Waterfox")).unwrap();
        std::fs::create_dir_all(roaming.join("zen")).unwrap();
        std::fs::create_dir_all(local.join(r"Tor Browser\Browser\TorBrowser\Data\Browser"))
            .unwrap();
        std::fs::create_dir_all(local.join(r"Packages\DuckDuckGo.DesktopBrowser_abc123")).unwrap();
        std::fs::create_dir_all(roaming.join(r"Apple Computer\Safari")).unwrap();
        std::fs::create_dir_all(local.join(r"Baidu\Spark\User Data")).unwrap();

        let detected = detect_installed_browsers_in(Some(&local), Some(&roaming), false);
        let has = |kind: BrowserKind| detected.iter().any(|b| b.item.kind == kind);
        assert!(has(BrowserKind::OperaGx));
        assert!(has(BrowserKind::Waterfox));
        assert!(has(BrowserKind::Zen));
        assert!(has(BrowserKind::Tor));
        assert!(has(BrowserKind::DuckDuckGo));
        assert!(has(BrowserKind::Safari));
        assert!(has(BrowserKind::Baidu));

        let ddg = detected
            .iter()
            .find(|b| b.item.kind == BrowserKind::DuckDuckGo)
            .unwrap();
        let outcome = import_from_detected_browser(ddg, 1_700_000_000);
        assert_eq!(outcome.feedback.tone, ImportStatusTone::Warning);
        assert!(outcome.feedback.title.contains("DuckDuckGo"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
