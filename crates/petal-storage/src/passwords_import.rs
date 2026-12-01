//! Pure-Rust (`#![forbid(unsafe_code)]`) browser login database & CSV readers.
//!
//! Reads copied snapshots of external browser `SQLite` databases (`Login Data`, `key4.db`),
//! parses `Local State` / `logins.json` / `profiles.ini` / RFC 4180 password CSV files, and
//! decodes ASN.1 DER blobs without introducing any unsafe code or external parsing crates.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use petal_core::{PasswordRecord, StorageError};
use rusqlite::{Connection, OpenFlags};

static SNAPSHOT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Raw encrypted login row read from a Chromium-based `Login Data` `SQLite` database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawChromiumLogin {
    /// Primary origin URL.
    pub origin_url: String,
    /// Fallback form action URL when `origin_url` is empty.
    pub action_url: String,
    /// Plaintext username/email.
    pub username: String,
    /// Encrypted password blob (`v10`/`v11`/`v20`/DPAPI).
    pub encrypted_password: Vec<u8>,
    /// Unix epoch seconds when the credential was created.
    pub created_at_secs: i64,
}

/// Encrypted master-key material extracted from a Chromium `Local State` JSON file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChromiumLocalStateInfo {
    /// Decoded `os_crypt.encrypted_key` bytes (typically prefixed with `b"DPAPI"`).
    pub dpapi_encrypted_key: Option<Vec<u8>>,
    /// Decoded `os_crypt.app_bound_encrypted_key` bytes (Chrome 127+ `b"APPB"`).
    pub app_bound_encrypted_key: Option<Vec<u8>>,
    /// Profile directory -> display name mapping from `profile.info_cache`.
    pub profile_names: BTreeMap<String, String>,
}

/// Single profile entry parsed from Mozilla Firefox `profiles.ini`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirefoxProfileEntry {
    /// Display profile name.
    pub name: String,
    /// Relative or absolute profile directory path.
    pub path: String,
    /// Whether `path` is relative to the Firefox root folder.
    pub is_relative: bool,
    /// Whether this profile is marked `Default=1`.
    pub is_default: bool,
}

/// Raw encrypted login entry parsed from Mozilla Firefox `logins.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFirefoxLogin {
    /// Site hostname / origin URL.
    pub hostname: String,
    /// Base64-encoded ASN.1 DER encrypted username blob.
    pub encrypted_username: Vec<u8>,
    /// Base64-encoded ASN.1 DER encrypted password blob.
    pub encrypted_password: Vec<u8>,
    /// Creation timestamp in Unix seconds.
    pub created_at_secs: i64,
}

/// Master key material read from Firefox `key4.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirefoxKey4Material {
    /// Global salt (`metadata.item1`).
    pub global_salt: Vec<u8>,
    /// Encrypted `"password-check"` ASN.1 DER blob (`metadata.item2`).
    pub password_check_blob: Vec<u8>,
    /// Encrypted 3DES key ASN.1 DER blob (`nssPrivate.a11`).
    pub encrypted_key_blob: Vec<u8>,
}

/// Parsed ASN.1 PBE / PBES2 parameters for Firefox `key4.db` decryption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirefoxPbeParams {
    /// PBES2 with PBKDF2-HMAC-SHA256 + AES-256-CBC.
    Pbes2Aes256Cbc {
        /// PBKDF2 entry salt.
        entry_salt: Vec<u8>,
        /// PBKDF2 iteration count.
        iterations: u64,
        /// Derived key length in bytes (typically 32).
        key_length: usize,
        /// 16-byte AES-CBC initialization vector.
        iv: Vec<u8>,
        /// Encrypted payload bytes.
        ciphertext: Vec<u8>,
    },
    /// Legacy NSS `pbeWithSHA1And3-KeyTripleDES-CBC`.
    LegacySha1TripleDes {
        /// Entry salt bytes.
        entry_salt: Vec<u8>,
        /// Encrypted payload bytes.
        ciphertext: Vec<u8>,
    },
}

/// Parsed ASN.1 `3DES-CBC` login blob from Firefox `logins.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirefoxLoginCiphertext {
    /// 8-byte 3DES-CBC initialization vector.
    pub iv: Vec<u8>,
    /// Encrypted UTF-8 string bytes.
    pub ciphertext: Vec<u8>,
}

struct TempSqliteSnapshot {
    path: PathBuf,
    wal_path: PathBuf,
    shm_path: PathBuf,
    has_wal: bool,
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

impl TempSqliteSnapshot {
    fn copy_from(src: &Path) -> Result<Self, StorageError> {
        let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp_path = std::env::temp_dir().join(format!(
            "petal_import_snap_{}_{}.sqlite3",
            std::process::id(),
            seq
        ));
        copy_with_shared_read(src, &temp_path).map_err(|err| {
            StorageError::Io(format!(
                "could not read browser database snapshot '{}': {err}",
                src.display()
            ))
        })?;
        let wal_path = append_suffix(&temp_path, "-wal");
        let shm_path = append_suffix(&temp_path, "-shm");
        let src_wal = append_suffix(src, "-wal");
        let has_wal = src_wal.is_file() && copy_with_shared_read(&src_wal, &wal_path).is_ok();
        if has_wal {
            let src_shm = append_suffix(src, "-shm");
            if src_shm.is_file() {
                let _ = copy_with_shared_read(&src_shm, &shm_path);
            }
        }
        Ok(Self {
            path: temp_path,
            wal_path,
            shm_path,
            has_wal,
        })
    }

    fn open_connection(&self) -> Result<Connection, rusqlite::Error> {
        if self.has_wal {
            Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE).or_else(
                |_| Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY),
            )
        } else {
            Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        }
    }
}

#[cfg(windows)]
fn copy_with_shared_read(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_ALL: u32 = 0x1 | 0x2 | 0x4; // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
    let mut reader = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_ALL)
        .open(src)?;
    let mut writer = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(dst)?;
    std::io::copy(&mut reader, &mut writer)?;
    Ok(())
}

#[cfg(not(windows))]
fn copy_with_shared_read(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::copy(src, dst).map(|_| ())
}

impl Drop for TempSqliteSnapshot {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(&self.wal_path);
        let _ = std::fs::remove_file(&self.shm_path);
    }
}

/// Counts non-blacklisted login rows in a Chromium `Login Data` database without decrypting.
pub fn count_chromium_login_rows(db_path: &Path) -> Option<usize> {
    let snap = TempSqliteSnapshot::copy_from(db_path).ok()?;
    let conn = snap.open_connection().ok()?;
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM logins WHERE blacklisted_by_user = 0 AND length(password_value) > 0;",
            [],
            |row| row.get(0),
        )
        .or_else(|_| {
            conn.query_row(
                "SELECT COUNT(*) FROM logins WHERE length(password_value) > 0;",
                [],
                |row| row.get(0),
            )
        })
        .ok()?;
    usize::try_from(count.max(0)).ok()
}

/// Reads raw login rows from a Chromium-based `Login Data` `SQLite` file via a temporary snapshot.
pub fn read_chromium_login_rows(db_path: &Path) -> Result<Vec<RawChromiumLogin>, StorageError> {
    let snap = TempSqliteSnapshot::copy_from(db_path)?;
    let conn = snap
        .open_connection()
        .map_err(|err| StorageError::Io(format!("failed opening Login Data snapshot: {err}")))?;

    let primary_sql = "SELECT origin_url, action_url, username_value, password_value, date_created
                       FROM logins
                       WHERE blacklisted_by_user = 0 AND length(password_value) > 0;";
    let fallback_sql = "SELECT origin_url, '', username_value, password_value, 0
                        FROM logins
                        WHERE length(password_value) > 0;";

    let mut stmt = conn
        .prepare(primary_sql)
        .or_else(|_| conn.prepare(fallback_sql))
        .map_err(|err| StorageError::Io(format!("failed querying Login Data table: {err}")))?;

    let rows = stmt
        .query_map([], |row| {
            let origin_url: String = row.get::<_, Option<String>>(0)?.unwrap_or_default();
            let action_url: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
            let username: String = row.get::<_, Option<String>>(2)?.unwrap_or_default();
            let encrypted_password: Vec<u8> = row.get(3)?;
            let chromium_micros: i64 = row.get::<_, Option<i64>>(4)?.unwrap_or(0);
            Ok(RawChromiumLogin {
                origin_url,
                action_url,
                username,
                encrypted_password,
                created_at_secs: chromium_timestamp_to_unix_secs(chromium_micros),
            })
        })
        .map_err(|err| StorageError::Io(format!("failed iterating Login Data rows: {err}")))?;

    let mut out = Vec::new();
    for item in rows {
        out.push(
            item.map_err(|err| StorageError::Io(format!("failed decoding Login Data row: {err}")))?,
        );
    }
    Ok(out)
}

const fn chromium_timestamp_to_unix_secs(chromium_micros: i64) -> i64 {
    const EPOCH_OFFSET_SECS: i64 = 11_644_473_600;
    if chromium_micros <= 0 {
        return 0;
    }
    let secs = chromium_micros / 1_000_000;
    if secs > EPOCH_OFFSET_SECS {
        secs - EPOCH_OFFSET_SECS
    } else {
        0
    }
}

/// Extracts `os_crypt` encrypted key blobs and profile names from Chromium's `Local State` JSON.
pub fn extract_chromium_local_state(local_state_json: &str) -> ChromiumLocalStateInfo {
    let mut info = ChromiumLocalStateInfo::default();
    let Ok(JsonValue::Object(root)) = parse_tolerant_json(local_state_json) else {
        return info;
    };

    if let Some(JsonValue::Object(os_crypt)) = root.get("os_crypt") {
        if let Some(JsonValue::String(b64)) = os_crypt.get("encrypted_key") {
            info.dpapi_encrypted_key = decode_base64(b64).ok();
        }
        if let Some(JsonValue::String(b64)) = os_crypt.get("app_bound_encrypted_key") {
            info.app_bound_encrypted_key = decode_base64(b64).ok();
        }
    }

    if let Some(JsonValue::Object(profile)) = root.get("profile")
        && let Some(JsonValue::Object(cache)) = profile.get("info_cache")
    {
        for (dir_name, entry) in cache {
            if let JsonValue::Object(map) = entry
                && let Some(JsonValue::String(display)) = map.get("name")
                && !display.trim().is_empty()
            {
                info.profile_names
                    .insert(dir_name.clone(), display.trim().to_owned());
            }
        }
    }

    info
}

/// Parses Mozilla Firefox `profiles.ini` into ordered profile descriptors.
pub fn parse_firefox_profiles_ini(ini_text: &str) -> Vec<FirefoxProfileEntry> {
    let mut profiles = Vec::new();
    let mut in_profile = false;
    let mut name = String::new();
    let mut path = String::new();
    let mut is_relative = true;
    let mut is_default = false;

    let flush = |in_p: bool,
                 n: &mut String,
                 p: &mut String,
                 rel: &mut bool,
                 def: &mut bool,
                 out: &mut Vec<FirefoxProfileEntry>| {
        if in_p && !p.is_empty() {
            out.push(FirefoxProfileEntry {
                name: if n.is_empty() {
                    p.clone()
                } else {
                    std::mem::take(n)
                },
                path: std::mem::take(p),
                is_relative: *rel,
                is_default: *def,
            });
        }
        n.clear();
        p.clear();
        *rel = true;
        *def = false;
    };

    for raw_line in ini_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            flush(
                in_profile,
                &mut name,
                &mut path,
                &mut is_relative,
                &mut is_default,
                &mut profiles,
            );
            let section = &line[1..line.len() - 1];
            in_profile = section.starts_with("Profile");
            continue;
        }
        if !in_profile {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("Name") {
                val.clone_into(&mut name);
            } else if key.eq_ignore_ascii_case("Path") {
                val.clone_into(&mut path);
            } else if key.eq_ignore_ascii_case("IsRelative") {
                is_relative = val != "0";
            } else if key.eq_ignore_ascii_case("Default") {
                is_default = val == "1";
            }
        }
    }
    flush(
        in_profile,
        &mut name,
        &mut path,
        &mut is_relative,
        &mut is_default,
        &mut profiles,
    );

    profiles.sort_by_key(|p| !p.is_default);
    profiles
}

/// Parses Mozilla Firefox `logins.json` into raw encrypted login rows.
pub fn parse_firefox_logins_json(json_text: &str) -> Result<Vec<RawFirefoxLogin>, StorageError> {
    let JsonValue::Object(root) = parse_tolerant_json(json_text)? else {
        return Err(StorageError::FormatError(
            "Firefox logins.json root must be an object".to_owned(),
        ));
    };
    let Some(JsonValue::Array(entries)) = root.get("logins") else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let JsonValue::Object(obj) = entry else {
            continue;
        };
        let hostname = match obj.get("hostname") {
            Some(JsonValue::String(s)) => s.clone(),
            _ => continue,
        };
        let enc_user = match obj.get("encryptedUsername") {
            Some(JsonValue::String(s)) => decode_base64(s)?,
            _ => continue,
        };
        let enc_pass = match obj.get("encryptedPassword") {
            Some(JsonValue::String(s)) => decode_base64(s)?,
            _ => continue,
        };
        let time_created_ms = match obj.get("timeCreated") {
            Some(JsonValue::Number(n)) => n.parse::<i64>().unwrap_or(0),
            _ => 0,
        };
        out.push(RawFirefoxLogin {
            hostname,
            encrypted_username: enc_user,
            encrypted_password: enc_pass,
            created_at_secs: time_created_ms / 1000,
        });
    }
    Ok(out)
}

/// Counts entries in a Firefox `logins.json` file quickly without decrypting.
pub fn count_firefox_logins_json(path: &Path) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    parse_firefox_logins_json(&text).ok().map(|v| v.len())
}

/// Reads `metadata` and `nssPrivate` key material from a Firefox `key4.db` snapshot.
pub fn read_firefox_key4_material(key4_path: &Path) -> Result<FirefoxKey4Material, StorageError> {
    let snap = TempSqliteSnapshot::copy_from(key4_path)?;
    let conn = snap
        .open_connection()
        .map_err(|err| StorageError::Io(format!("failed opening Firefox key4.db: {err}")))?;

    let (global_salt, password_check_blob): (Vec<u8>, Vec<u8>) = conn
        .query_row(
            "SELECT item1, item2 FROM metadata WHERE id = 'password' LIMIT 1;",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|err| StorageError::Io(format!("failed reading key4.db metadata: {err}")))?;

    let encrypted_key_blob: Vec<u8> = conn
        .query_row(
            "SELECT a11 FROM nssPrivate WHERE a11 IS NOT NULL LIMIT 1;",
            [],
            |row| row.get(0),
        )
        .map_err(|err| StorageError::Io(format!("failed reading key4.db nssPrivate: {err}")))?;

    Ok(FirefoxKey4Material {
        global_salt,
        password_check_blob,
        encrypted_key_blob,
    })
}

/// Parses a Firefox `key4.db` ASN.1 DER `item2` or `a11` blob.
pub fn parse_firefox_pbe_blob(der: &[u8]) -> Result<FirefoxPbeParams, StorageError> {
    // OID bytes:
    // PBES2 = 1.2.840.113549.1.5.13
    const OID_PBES2: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x05, 0x0D];
    // PBKDF2 = 1.2.840.113549.1.5.12
    const OID_PBKDF2: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x05, 0x0C];
    // pbeWithSHA1And3-KeyTripleDES-CBC = 1.2.840.113549.1.12.5.1.3
    const OID_NSS_PBE_SHA1_3DES: &[u8] = &[
        0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x0C, 0x05, 0x01, 0x03,
    ];

    let outer = parse_der_element(der, 0)?.0;
    let outer_children = expect_der_sequence(outer)?;
    if outer_children.len() != 2 {
        return Err(StorageError::FormatError(
            "unexpected ASN.1 structure in key4.db blob".to_owned(),
        ));
    }

    let alg_seq = expect_der_sequence(outer_children[0])?;
    let ciphertext = expect_der_octet_string(outer_children[1])?.to_vec();
    if alg_seq.len() < 2 {
        return Err(StorageError::FormatError(
            "missing algorithm parameters in key4.db blob".to_owned(),
        ));
    }
    let alg_oid = expect_der_oid(alg_seq[0])?;

    if alg_oid == OID_NSS_PBE_SHA1_3DES {
        let params = expect_der_sequence(alg_seq[1])?;
        if params.is_empty() {
            return Err(StorageError::FormatError(
                "missing legacy NSS PBE salt".to_owned(),
            ));
        }
        let entry_salt = expect_der_octet_string(params[0])?.to_vec();
        return Ok(FirefoxPbeParams::LegacySha1TripleDes {
            entry_salt,
            ciphertext,
        });
    }

    if alg_oid != OID_PBES2 {
        return Err(StorageError::FormatError(
            "unsupported key4.db encryption algorithm OID".to_owned(),
        ));
    }

    let pbes2_params = expect_der_sequence(alg_seq[1])?;
    if pbes2_params.len() != 2 {
        return Err(StorageError::FormatError(
            "invalid PBES2 parameters in key4.db blob".to_owned(),
        ));
    }

    let kdf_seq = expect_der_sequence(pbes2_params[0])?;
    if kdf_seq.len() < 2 || expect_der_oid(kdf_seq[0])? != OID_PBKDF2 {
        return Err(StorageError::FormatError(
            "unsupported PBES2 KDF (expected PBKDF2)".to_owned(),
        ));
    }
    let kdf_params = expect_der_sequence(kdf_seq[1])?;
    if kdf_params.len() < 2 {
        return Err(StorageError::FormatError(
            "invalid PBKDF2 params in key4.db blob".to_owned(),
        ));
    }
    let entry_salt = expect_der_octet_string(kdf_params[0])?.to_vec();
    let iterations = expect_der_uint(kdf_params[1])?;
    let key_length = kdf_params
        .get(2)
        .and_then(|elem| expect_der_uint(*elem).ok())
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(32);

    let enc_seq = expect_der_sequence(pbes2_params[1])?;
    if enc_seq.len() < 2 {
        return Err(StorageError::FormatError(
            "invalid PBES2 cipher parameters".to_owned(),
        ));
    }
    let iv = expect_der_octet_string(enc_seq[1])?.to_vec();

    Ok(FirefoxPbeParams::Pbes2Aes256Cbc {
        entry_salt,
        iterations,
        key_length,
        iv,
        ciphertext,
    })
}

/// Parses a Firefox `logins.json` ASN.1 DER `encryptedUsername` or `encryptedPassword` blob.
pub fn parse_firefox_login_blob(der: &[u8]) -> Result<FirefoxLoginCiphertext, StorageError> {
    let outer = parse_der_element(der, 0)?.0;
    let items = expect_der_sequence(outer)?;
    if items.len() != 3 {
        return Err(StorageError::FormatError(
            "unexpected ASN.1 login blob element count".to_owned(),
        ));
    }
    let _key_id = expect_der_octet_string(items[0])?;
    let alg_seq = expect_der_sequence(items[1])?;
    if alg_seq.len() < 2 {
        return Err(StorageError::FormatError(
            "missing IV in Firefox login blob".to_owned(),
        ));
    }
    let iv = expect_der_octet_string(alg_seq[1])?.to_vec();
    let ciphertext = expect_der_octet_string(items[2])?.to_vec();
    Ok(FirefoxLoginCiphertext { iv, ciphertext })
}

/// Decodes CSV file bytes supporting UTF-8 (with or without BOM), UTF-16 LE/BE BOM, and lossy UTF-8 fallback.
pub fn decode_csv_bytes(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let utf8_bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(utf8_bytes).into_owned()
}

/// Parses a standard browser password export CSV (`Chrome`, `Edge`, `Brave`, `Firefox`, `Bitwarden`, `1Password`).
pub fn parse_passwords_csv(
    csv_text: &str,
    source_label: &str,
    created_at_secs: i64,
) -> Result<Vec<PasswordRecord>, StorageError> {
    let trimmed = csv_text.strip_prefix('\u{FEFF}').unwrap_or(csv_text);
    let rows = parse_rfc4180_csv(trimmed)?;
    let Some((header, body)) = rows.split_first() else {
        return Ok(Vec::new());
    };

    let mut url_col: Option<usize> = None;
    let mut name_col: Option<usize> = None;
    let mut user_col: Option<usize> = None;
    let mut pass_col: Option<usize> = None;

    for (idx, col) in header.iter().enumerate() {
        let key = col.trim().to_ascii_lowercase();
        match key.as_str() {
            "url" | "origin_url" | "login_uri" | "website" | "hostname" | "formsubmiturl"
                if url_col.is_none() =>
            {
                url_col = Some(idx);
            }
            "name" | "title" if name_col.is_none() => {
                name_col = Some(idx);
            }
            "username" | "login_username" | "user" | "email" | "username_value"
                if user_col.is_none() =>
            {
                user_col = Some(idx);
            }
            "password" | "login_password" | "pass" | "password_value" if pass_col.is_none() => {
                pass_col = Some(idx);
            }
            _ => {}
        }
    }

    let Some(pass_idx) = pass_col else {
        return Err(StorageError::FormatError(
            "CSV file is missing a 'password' column".to_owned(),
        ));
    };

    let mut out = Vec::new();
    for row in body {
        let password = row.get(pass_idx).map(String::as_str).unwrap_or_default();
        if password.is_empty() {
            continue;
        }
        let username = user_col
            .and_then(|i| row.get(i))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        let raw_url = url_col
            .and_then(|i| row.get(i))
            .map(|s| s.trim())
            .unwrap_or_default();
        let fallback_name = name_col
            .and_then(|i| row.get(i))
            .map(|s| s.trim())
            .unwrap_or_default();
        let origin_url = if !raw_url.is_empty() {
            raw_url.to_owned()
        } else if !fallback_name.is_empty() {
            fallback_name.to_owned()
        } else {
            continue;
        };

        out.push(PasswordRecord {
            id: 0,
            origin_url,
            username,
            password: password.to_owned(),
            source_browser: source_label.to_owned(),
            created_at_secs,
        });
    }
    Ok(out)
}

fn parse_rfc4180_csv(input: &str) -> Result<Vec<Vec<String>>, StorageError> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut at_field_start = true;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }

        if at_field_start && ch == '"' {
            in_quotes = true;
            at_field_start = false;
            continue;
        }

        match ch {
            ',' => {
                row.push(std::mem::take(&mut field));
                at_field_start = true;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row.push(std::mem::take(&mut field));
                if row.len() == 1 && row[0].is_empty() {
                    row.clear();
                } else {
                    rows.push(std::mem::take(&mut row));
                }
                at_field_start = true;
            }
            '\n' => {
                row.push(std::mem::take(&mut field));
                if row.len() == 1 && row[0].is_empty() {
                    row.clear();
                } else {
                    rows.push(std::mem::take(&mut row));
                }
                at_field_start = true;
            }
            other => {
                field.push(other);
                at_field_start = false;
            }
        }
    }

    if in_quotes {
        return Err(StorageError::FormatError(
            "unterminated quoted field in CSV".to_owned(),
        ));
    }

    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        if !(row.len() == 1 && row[0].is_empty()) {
            rows.push(row);
        }
    }

    Ok(rows)
}

/// Decodes a standard or URL-safe Base64 string (with or without `=` padding).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, StorageError> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;

    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => {
                return Err(StorageError::FormatError(
                    "invalid character in base64 payload".to_owned(),
                ));
            }
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            let byte = u8::try_from((buf >> bits) & 0xFF).unwrap_or(0);
            out.push(byte);
        }
    }
    Ok(out)
}

// --- Minimal ASN.1 DER reader ---

#[derive(Clone, Copy)]
struct DerElement<'a> {
    tag: u8,
    content: &'a [u8],
}

fn parse_der_element(bytes: &[u8], offset: usize) -> Result<(DerElement<'_>, usize), StorageError> {
    let tag = *bytes
        .get(offset)
        .ok_or_else(|| StorageError::FormatError("unexpected EOF reading DER tag".to_owned()))?;
    let len_byte = *bytes
        .get(offset + 1)
        .ok_or_else(|| StorageError::FormatError("unexpected EOF reading DER length".to_owned()))?;

    let (len, content_start) = if len_byte & 0x80 == 0 {
        (usize::from(len_byte), offset + 2)
    } else {
        let num_bytes = usize::from(len_byte & 0x7F);
        if num_bytes == 0 || num_bytes > 4 {
            return Err(StorageError::FormatError(
                "invalid DER length encoding".to_owned(),
            ));
        }
        let len_slice = bytes
            .get(offset + 2..offset + 2 + num_bytes)
            .ok_or_else(|| StorageError::FormatError("truncated DER length".to_owned()))?;
        let mut len = 0_usize;
        for &b in len_slice {
            len = (len << 8) | usize::from(b);
        }
        (len, offset + 2 + num_bytes)
    };

    let content_end = content_start
        .checked_add(len)
        .ok_or_else(|| StorageError::FormatError("DER length overflow".to_owned()))?;
    let content = bytes
        .get(content_start..content_end)
        .ok_or_else(|| StorageError::FormatError("truncated DER content".to_owned()))?;

    Ok((DerElement { tag, content }, content_end))
}

fn expect_der_sequence(elem: DerElement<'_>) -> Result<Vec<DerElement<'_>>, StorageError> {
    if elem.tag != 0x30 {
        return Err(StorageError::FormatError(format!(
            "expected DER SEQUENCE (0x30), got 0x{:02X}",
            elem.tag
        )));
    }
    let mut children = Vec::new();
    let mut pos = 0_usize;
    while pos < elem.content.len() {
        let (child, next) = parse_der_element(elem.content, pos)?;
        children.push(child);
        pos = next;
    }
    Ok(children)
}

fn expect_der_octet_string(elem: DerElement<'_>) -> Result<&[u8], StorageError> {
    if elem.tag != 0x04 {
        return Err(StorageError::FormatError(format!(
            "expected DER OCTET STRING (0x04), got 0x{:02X}",
            elem.tag
        )));
    }
    Ok(elem.content)
}

fn expect_der_oid(elem: DerElement<'_>) -> Result<&[u8], StorageError> {
    if elem.tag != 0x06 {
        return Err(StorageError::FormatError(format!(
            "expected DER OID (0x06), got 0x{:02X}",
            elem.tag
        )));
    }
    Ok(elem.content)
}

fn expect_der_uint(elem: DerElement<'_>) -> Result<u64, StorageError> {
    if elem.tag != 0x02 || elem.content.is_empty() {
        return Err(StorageError::FormatError("expected DER INTEGER".to_owned()));
    }
    let mut val = 0_u64;
    for &b in elem.content {
        val = (val << 8) | u64::from(b);
    }
    Ok(val)
}

// --- Tolerant JSON parser for Chromium Local State / Firefox logins.json ---

enum JsonValue {
    Object(BTreeMap<String, JsonValue>),
    Array(Vec<JsonValue>),
    String(String),
    Number(String),
    Other,
}

fn parse_tolerant_json(input: &str) -> Result<JsonValue, StorageError> {
    let mut parser = TolerantJsonParser { rest: input };
    parser.value(0)
}

struct TolerantJsonParser<'a> {
    rest: &'a str,
}

impl TolerantJsonParser<'_> {
    fn skip_ws(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\r', '\n']);
    }

    fn consume(&mut self, token: &str) -> bool {
        self.skip_ws();
        if let Some(after) = self.rest.strip_prefix(token) {
            self.rest = after;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, token: &str) -> Result<(), StorageError> {
        if self.consume(token) {
            Ok(())
        } else {
            Err(StorageError::FormatError(format!(
                "expected '{token}' in JSON"
            )))
        }
    }

    fn value(&mut self, depth: u8) -> Result<JsonValue, StorageError> {
        if depth >= 128 {
            return Err(StorageError::FormatError(
                "JSON nesting depth exceeded".to_owned(),
            ));
        }
        self.skip_ws();
        match self.rest.as_bytes().first() {
            Some(b'{') => self.object(depth + 1).map(JsonValue::Object),
            Some(b'[') => self.array(depth + 1).map(JsonValue::Array),
            Some(b'"') => self.string().map(JsonValue::String),
            Some(b'-' | b'0'..=b'9') => Ok(JsonValue::Number(self.number())),
            _ if self.consume("true") || self.consume("false") || self.consume("null") => {
                Ok(JsonValue::Other)
            }
            _ => Err(StorageError::FormatError(
                "unexpected token in JSON".to_owned(),
            )),
        }
    }

    fn object(&mut self, depth: u8) -> Result<BTreeMap<String, JsonValue>, StorageError> {
        self.expect("{")?;
        let mut map = BTreeMap::new();
        if self.consume("}") {
            return Ok(map);
        }
        loop {
            let key = self.string()?;
            self.expect(":")?;
            let val = self.value(depth)?;
            map.insert(key, val);
            if self.consume("}") {
                return Ok(map);
            }
            self.expect(",")?;
        }
    }

    fn array(&mut self, depth: u8) -> Result<Vec<JsonValue>, StorageError> {
        self.expect("[")?;
        let mut items = Vec::new();
        if self.consume("]") {
            return Ok(items);
        }
        loop {
            items.push(self.value(depth)?);
            if self.consume("]") {
                return Ok(items);
            }
            self.expect(",")?;
        }
    }

    fn string(&mut self) -> Result<String, StorageError> {
        self.expect("\"")?;
        let mut out = String::new();
        while let Some(c) = self.rest.chars().next() {
            self.rest = &self.rest[c.len_utf8()..];
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let Some(esc) = self.rest.chars().next() else {
                        return Err(StorageError::FormatError(
                            "unterminated JSON escape".to_owned(),
                        ));
                    };
                    self.rest = &self.rest[esc.len_utf8()..];
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000C}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let hex = self.rest.get(..4).ok_or_else(|| {
                                StorageError::FormatError("truncated \\u escape".to_owned())
                            })?;
                            self.rest = &self.rest[4..];
                            let code = u32::from_str_radix(hex, 16).map_err(|_| {
                                StorageError::FormatError("invalid \\u escape".to_owned())
                            })?;
                            if (0xD800..=0xDBFF).contains(&code)
                                && let Some(after_u) = self.rest.strip_prefix("\\u")
                                && let Some(low_hex) = after_u.get(..4)
                                && let Ok(low) = u32::from_str_radix(low_hex, 16)
                                && (0xDC00..=0xDFFF).contains(&low)
                            {
                                self.rest = &after_u[4..];
                                let combined = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                                if let Some(ch) = char::from_u32(combined) {
                                    out.push(ch);
                                }
                            } else if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                            }
                        }
                        other => out.push(other),
                    }
                }
                other => out.push(other),
            }
        }
        Err(StorageError::FormatError(
            "unterminated JSON string".to_owned(),
        ))
    }

    fn number(&mut self) -> String {
        let end = self
            .rest
            .find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E'))
            .unwrap_or(self.rest.len());
        let (num, rest) = self.rest.split_at(end);
        self.rest = rest;
        num.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chrome_and_firefox_password_csv_exports() {
        let chrome_csv = "\u{FEFF}name,url,username,password,note\r\n\
                          GitHub,https://github.com/login,alice@example.com,\"s3cr3t\"\"pass\",dev\r\n\
                          Empty,,bob,\r\n";
        let records = parse_passwords_csv(chrome_csv, "CSV Import", 1_700_000_000).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].origin_url, "https://github.com/login");
        assert_eq!(records[0].username, "alice@example.com");
        assert_eq!(records[0].password, "s3cr3t\"pass");
        assert_eq!(records[0].source_browser, "CSV Import");

        let ff_csv = "\"url\",\"username\",\"password\",\"httpRealm\",\"formActionOrigin\"\n\
                      \"https://news.ycombinator.com\",\"pg\",\"hunter2\",\"\",\"\"\n";
        let ff_records = parse_passwords_csv(ff_csv, "Firefox CSV", 1_700_000_001).unwrap();
        assert_eq!(ff_records.len(), 1);
        assert_eq!(ff_records[0].origin_url, "https://news.ycombinator.com");
        assert_eq!(ff_records[0].username, "pg");
        assert_eq!(ff_records[0].password, "hunter2");
    }

    #[test]
    fn extracts_chromium_local_state_and_firefox_profiles_ini() {
        let local_state = r#"{
            "os_crypt": {
                "encrypted_key": "RFBBUElURVNU"
            },
            "profile": {
                "info_cache": {
                    "Default": { "name": "Personal" },
                    "Profile 1": { "name": "Work" }
                }
            }
        }"#;
        let info = extract_chromium_local_state(local_state);
        assert_eq!(
            info.dpapi_encrypted_key.as_deref(),
            Some(b"DPAPITEST".as_slice())
        );
        assert_eq!(
            info.profile_names.get("Profile 1").map(String::as_str),
            Some("Work")
        );

        let ini = "[General]\nStartWithLastProfile=1\n\n\
                   [Profile0]\nName=default\nIsRelative=1\nPath=Profiles/abc.default\n\n\
                   [Profile1]\nName=default-release\nIsRelative=1\nPath=Profiles/xyz.default-release\nDefault=1\n";
        let profiles = parse_firefox_profiles_ini(ini);
        assert_eq!(profiles.len(), 2);
        assert!(profiles[0].is_default);
        assert_eq!(profiles[0].name, "default-release");
    }

    #[test]
    fn parses_firefox_pbes2_and_login_der_blobs() {
        fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
            let mut out = vec![tag, u8::try_from(body.len()).unwrap()];
            out.extend_from_slice(body);
            out
        }

        let kdf_params = [tlv(0x04, &[0xAA, 0xBB]), tlv(0x02, &[0x01])].concat();
        let kdf_seq = [
            tlv(
                0x06,
                &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x05, 0x0C],
            ),
            tlv(0x30, &kdf_params),
        ]
        .concat();
        let enc_seq = [tlv(0x06, &[0x01]), tlv(0x04, &[0xCC])].concat();
        let pbes2_params = [tlv(0x30, &kdf_seq), tlv(0x30, &enc_seq)].concat();
        let alg_seq = [
            tlv(
                0x06,
                &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x05, 0x0D],
            ),
            tlv(0x30, &pbes2_params),
        ]
        .concat();
        let outer_body = [tlv(0x30, &alg_seq), tlv(0x04, &[0xDE, 0xAD, 0xBE, 0xEF])].concat();
        let der = tlv(0x30, &outer_body);

        let parsed = parse_firefox_pbe_blob(&der).unwrap();
        assert_eq!(
            parsed,
            FirefoxPbeParams::Pbes2Aes256Cbc {
                entry_salt: vec![0xAA, 0xBB],
                iterations: 1,
                key_length: 32,
                iv: vec![0xCC],
                ciphertext: vec![0xDE, 0xAD, 0xBE, 0xEF],
            }
        );

        let login_alg = [tlv(0x06, &[0x01]), tlv(0x04, &[0x77])].concat();
        let login_body = [
            tlv(0x04, &[0x01, 0x02]),
            tlv(0x30, &login_alg),
            tlv(0x04, &[0x55, 0x66]),
        ]
        .concat();
        let login_der = tlv(0x30, &login_body);
        let login = parse_firefox_login_blob(&login_der).unwrap();
        assert_eq!(login.iv, vec![0x77]);
        assert_eq!(login.ciphertext, vec![0x55, 0x66]);
    }

    #[test]
    fn decodes_utf16_csv_surrogate_pair_json_and_uncheckpointed_wal_sqlite_snapshot() {
        // UTF-16 LE BOM CSV.
        let text = "url,username,password\nhttps://example.org,alice,p@ss\n";
        let mut utf16_bytes = vec![0xFF_u8, 0xFE];
        for unit in text.encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let decoded = decode_csv_bytes(&utf16_bytes);
        let parsed = parse_passwords_csv(&decoded, "CSV Import", 1_700_000_000).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].origin_url, "https://example.org");

        // Surrogate pair & deep nesting (>32 levels) in Local State JSON.
        let deep = format!(
            "{{\"os_crypt\":{{\"encrypted_key\":\"RFBBUEk=\"}},\"profile\":{{\"info_cache\":{{\"Default\":{{\"name\":\"Work \\uD83D\\uDE80\"}}}}}},\"deep\":{}{{\"ok\":true}}{}}}",
            "{ \"x\": ".repeat(40),
            "}".repeat(40)
        );
        let info = extract_chromium_local_state(&deep);
        assert_eq!(
            info.dpapi_encrypted_key.as_deref(),
            Some(b"DPAPI".as_slice())
        );
        assert_eq!(
            info.profile_names.get("Default").map(String::as_str),
            Some("Work \u{1F680}")
        );

        // Live WAL-mode SQLite database with uncheckpointed writes still in -wal.
        let dir = std::env::temp_dir().join(format!("petal_wal_snap_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("Login Data");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE logins (
                origin_url TEXT NOT NULL,
                action_url TEXT NOT NULL,
                username_value TEXT,
                password_value BLOB,
                date_created INTEGER NOT NULL DEFAULT 0,
                blacklisted_by_user INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO logins VALUES ('https://wal.test', '', 'bob', X'010203', 0, 0);",
        )
        .unwrap();
        // Keep `conn` open so the row sits in `-wal`!
        let count = count_chromium_login_rows(&db_path);
        assert_eq!(count, Some(1));
        let rows = read_chromium_login_rows(&db_path).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].origin_url, "https://wal.test");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
