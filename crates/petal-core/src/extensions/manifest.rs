use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::json::{self, Object, Value};

const MAX_MANIFEST_BYTES: usize = 1024 * 1024;

/// Manifest inspection failure that prevents an install-review decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestError {
    /// The unpacked manifest exceeds the inspection budget.
    TooLarge,
    /// The manifest is malformed, has duplicate keys, or exceeds the nesting limit.
    InvalidJson,
    /// A required field is absent or a recognized field has the wrong type.
    InvalidField(&'static str),
    /// Only Manifest V3 extensions are eligible.
    UnsupportedManifestVersion,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("manifest.json exceeds the 1 MiB inspection limit"),
            Self::InvalidJson => {
                f.write_str("manifest.json is malformed, duplicated, or too deeply nested")
            }
            Self::InvalidField(field) => {
                write!(f, "manifest.json field {field} is missing or invalid")
            }
            Self::UnsupportedManifestVersion => {
                f.write_str("Petal installs Manifest V3 extensions only")
            }
        }
    }
}

impl std::error::Error for ManifestError {}

/// One declared capability that the selected compatibility registry cannot supply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityWarning {
    /// API permission or manifest capability.
    pub capability: String,
    /// Whether the request is optional.
    pub optional: bool,
}

/// Result of inspecting declarative capabilities. Chromium still validates the package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatibilityReport {
    /// Extension version declared by the package.
    pub version: String,
    /// Whether the manifest asks to execute content scripts on page load.
    pub declares_content_scripts: bool,
    /// Whether it requests host patterns.
    pub requests_host_access: bool,
    /// Capabilities missing from the selected registry, sorted by name.
    pub unsupported: Vec<CapabilityWarning>,
}

impl CompatibilityReport {
    /// Lines for an install confirmation dialog, with user-controlled names escaped.
    pub fn warning_lines(&self) -> Vec<String> {
        self.unsupported.iter().map(|entry| {
            let requirement = if entry.optional { "optional" } else { "required" };
            format!("{:?} ({requirement}) is unavailable. Features using it may fail. Check for an updated extension.", entry.capability)
        }).collect()
    }
}

/// The API and manifest capabilities advertised by an embedder.
#[derive(Debug)]
pub struct SupportedMv3ApiRegistry<'a> {
    permissions: &'a [&'a str],
    fields: &'a [&'a str],
}

impl<'a> SupportedMv3ApiRegistry<'a> {
    /// Create a registry from the API permissions and privileged manifest keys the embedder supplies.
    pub const fn new(permissions: &'a [&'a str], fields: &'a [&'a str]) -> Self {
        Self {
            permissions,
            fields,
        }
    }

    /// The proposed Phase 4.2 API surface for offline compatibility audits.
    ///
    /// Live installs must use a registry supplied by the running embedder.
    pub const fn phase4_target() -> SupportedMv3ApiRegistry<'static> {
        SupportedMv3ApiRegistry::new(
            &[
                "activeTab",
                "alarms",
                "contextMenus",
                "cookies",
                "declarativeNetRequest",
                "declarativeNetRequestWithHostAccess",
                "idle",
                "scripting",
                "storage",
                "tabs",
                "unlimitedStorage",
                "webRequest",
            ],
            &["declarative_net_request"],
        )
    }

    /// Inspect permissions and privileged fields in an unpacked UTF-8 manifest.
    pub fn inspect(&self, json_text: &str) -> Result<CompatibilityReport, ManifestError> {
        if json_text.len() > MAX_MANIFEST_BYTES {
            return Err(ManifestError::TooLarge);
        }
        let manifest = json::parse(json_text.strip_prefix('\u{feff}').unwrap_or(json_text))?;
        match manifest.get("manifest_version") {
            Some(Value::Number(version)) if version == "3" => {}
            Some(Value::Number(_)) => return Err(ManifestError::UnsupportedManifestVersion),
            _ => return Err(ManifestError::InvalidField("manifest_version")),
        }
        let version = required_string(&manifest, "version")?.to_owned();
        required_string(&manifest, "name")?;

        let required = string_array(&manifest, "permissions")?;
        let optional = string_array(&manifest, "optional_permissions")?;
        let mut unsupported = BTreeMap::new();
        for (permissions, optional) in [(&optional, true), (&required, false)] {
            for &permission in permissions {
                if !self.permissions.contains(&permission) {
                    unsupported.insert(permission, optional);
                }
            }
        }
        for field in [
            "chrome_settings_overrides",
            "chrome_url_overrides",
            "devtools_page",
            "oauth2",
            "sandbox",
            "side_panel",
            "declarative_net_request",
            "externally_connectable",
            "nacl_modules",
            "theme",
            "file_browser_handlers",
            "replacement_web_app",
        ] {
            if manifest.contains_key(field) && !self.fields.contains(&field) {
                unsupported.insert(field, false);
            }
        }
        let host_permissions = string_array(&manifest, "host_permissions")?;
        let optional_hosts = string_array(&manifest, "optional_host_permissions")?;
        let declares_content_scripts = content_scripts(&manifest)?;
        Ok(CompatibilityReport {
            version,
            declares_content_scripts,
            requests_host_access: declares_content_scripts
                || !host_permissions.is_empty()
                || !optional_hosts.is_empty(),
            unsupported: unsupported
                .into_iter()
                .map(|(capability, optional)| CapabilityWarning {
                    capability: capability.to_owned(),
                    optional,
                })
                .collect(),
        })
    }
}

fn required_string<'a>(manifest: &'a Object, key: &'static str) -> Result<&'a str, ManifestError> {
    match manifest.get(key) {
        Some(Value::String(value)) if !value.is_empty() => Ok(value),
        _ => Err(ManifestError::InvalidField(key)),
    }
}

fn string_array<'a>(
    manifest: &'a Object,
    key: &'static str,
) -> Result<BTreeSet<&'a str>, ManifestError> {
    match manifest.get(key) {
        None => Ok(BTreeSet::new()),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| match value {
                Value::String(value) if !value.is_empty() => Ok(value.as_str()),
                _ => Err(ManifestError::InvalidField(key)),
            })
            .collect(),
        _ => Err(ManifestError::InvalidField(key)),
    }
}

fn content_scripts(manifest: &Object) -> Result<bool, ManifestError> {
    match manifest.get("content_scripts") {
        None => Ok(false),
        Some(Value::Array(scripts)) => {
            for script in scripts {
                let Value::Object(script) = script else {
                    return Err(ManifestError::InvalidField("content_scripts"));
                };
                if string_array(script, "matches")?.is_empty() {
                    return Err(ManifestError::InvalidField("content_scripts"));
                }
            }
            Ok(!scripts.is_empty())
        }
        _ => Err(ManifestError::InvalidField("content_scripts")),
    }
}
