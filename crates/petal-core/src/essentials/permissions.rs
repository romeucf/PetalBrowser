//! Section `5B.4`: Site permissions defaulting silently to `SilentDeny`.

use std::collections::BTreeMap;

use crate::essentials::EssentialError;
use crate::traits::StorageError;

/// Supported per-origin site permission categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PermissionKind {
    /// Camera capture access.
    Camera,
    /// Microphone capture access.
    Microphone,
    /// Geolocation API access.
    Geolocation,
    /// Web notifications API access.
    Notifications,
    /// Async clipboard write access.
    ClipboardWrite,
    /// Unmuted media autoplay permission.
    Autoplay,
}

/// Complete ordered list of all [`PermissionKind`] variants.
pub const ALL_PERMISSION_KINDS: [PermissionKind; 6] = [
    PermissionKind::Camera,
    PermissionKind::Microphone,
    PermissionKind::Geolocation,
    PermissionKind::Notifications,
    PermissionKind::ClipboardWrite,
    PermissionKind::Autoplay,
];

impl PermissionKind {
    /// Returns the canonical storage string identifier for this permission kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::Geolocation => "geolocation",
            Self::Notifications => "notifications",
            Self::ClipboardWrite => "clipboard_write",
            Self::Autoplay => "autoplay",
        }
    }

    /// Parses a [`PermissionKind`] from its canonical string representation.
    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "camera" => Some(Self::Camera),
            "microphone" => Some(Self::Microphone),
            "geolocation" => Some(Self::Geolocation),
            "notifications" => Some(Self::Notifications),
            "clipboard_write" | "clipboard-write" => Some(Self::ClipboardWrite),
            "autoplay" => Some(Self::Autoplay),
            _ => None,
        }
    }
}

/// Decision state for a site permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PermissionDecision {
    /// Default Petal policy: deny silently with zero permission prompt spam.
    SilentDeny,
    /// Explicitly allowed by the user for this origin.
    Allow,
    /// Explicitly denied by the user for this origin.
    Deny,
}

impl PermissionDecision {
    /// Returns the canonical storage string identifier for this decision.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SilentDeny => "silent_deny",
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    /// Parses a [`PermissionDecision`] from its canonical string representation.
    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "silent_deny" | "silent-deny" => Some(Self::SilentDeny),
            "allow" => Some(Self::Allow),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// Persisted permission decision record for a normalized origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitePermissionRecord {
    /// Normalized origin (e.g., `"https://example.com"`).
    pub origin: String,
    /// Target permission category.
    pub permission: PermissionKind,
    /// Stored decision.
    pub decision: PermissionDecision,
    /// Last update timestamp in Unix seconds.
    pub updated_at_secs: i64,
}

/// Persistence abstraction for per-origin site permission decisions.
pub trait SitePermissionStore {
    /// Retrieves the stored permission record for `(origin, permission)`, if any.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the underlying store fails.
    fn get_permission(
        &self,
        origin: &str,
        permission: PermissionKind,
    ) -> Result<Option<SitePermissionRecord>, StorageError>;

    /// Inserts or updates a [`SitePermissionRecord`].
    ///
    /// # Errors
    /// Returns [`StorageError`] if the underlying store fails.
    fn set_permission(&mut self, record: SitePermissionRecord) -> Result<(), StorageError>;

    /// Removes all stored permission records for `origin`, returning the number deleted.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the underlying store fails.
    fn clear_origin(&mut self, origin: &str) -> Result<usize, StorageError>;

    /// Lists all stored permission records for `origin`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the underlying store fails.
    fn list_origin_permissions(
        &self,
        origin: &str,
    ) -> Result<Vec<SitePermissionRecord>, StorageError>;
}

/// In-memory [`SitePermissionStore`] used for unit tests and ephemeral profiles.
#[derive(Debug, Clone, Default)]
pub struct InMemorySitePermissionStore {
    records: BTreeMap<(String, PermissionKind), SitePermissionRecord>,
}

impl InMemorySitePermissionStore {
    /// Creates an empty [`InMemorySitePermissionStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl SitePermissionStore for InMemorySitePermissionStore {
    fn get_permission(
        &self,
        origin: &str,
        permission: PermissionKind,
    ) -> Result<Option<SitePermissionRecord>, StorageError> {
        Ok(self.records.get(&(origin.to_owned(), permission)).cloned())
    }

    fn set_permission(&mut self, record: SitePermissionRecord) -> Result<(), StorageError> {
        let key = (record.origin.clone(), record.permission);
        self.records.insert(key, record);
        Ok(())
    }

    fn clear_origin(&mut self, origin: &str) -> Result<usize, StorageError> {
        let before = self.records.len();
        self.records
            .retain(|(rec_origin, _), _| rec_origin != origin);
        Ok(before - self.records.len())
    }

    fn list_origin_permissions(
        &self,
        origin: &str,
    ) -> Result<Vec<SitePermissionRecord>, StorageError> {
        Ok(self
            .records
            .iter()
            .filter(|((rec_origin, _), _)| rec_origin == origin)
            .map(|(_, record)| record.clone())
            .collect())
    }
}

/// Normalizes an origin or full `URL` into `"scheme://host[:port]"`.
///
/// # Errors
/// Returns [`EssentialError::InvalidArgument`] when the input lacks a valid scheme or host.
pub fn normalize_origin(origin_or_url: &str) -> Result<String, EssentialError> {
    let trimmed = origin_or_url.trim();
    if trimmed.is_empty() {
        return Err(EssentialError::InvalidArgument(
            "origin cannot be empty".to_owned(),
        ));
    }

    let (scheme_raw, rest) = trimmed.split_once("://").ok_or_else(|| {
        EssentialError::InvalidArgument(format!("origin missing '://' scheme: {trimmed}"))
    })?;

    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme.is_empty()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
    {
        return Err(EssentialError::InvalidArgument(format!(
            "invalid origin scheme: {scheme_raw}"
        )));
    }

    let authority_raw = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority_raw
        .rsplit_once('@')
        .map_or(authority_raw, |(_, host)| host)
        .to_ascii_lowercase();

    if authority.is_empty() {
        return Err(EssentialError::InvalidArgument(format!(
            "origin missing host: {trimmed}"
        )));
    }

    Ok(format!("{scheme}://{authority}"))
}

/// Coordinates per-origin permission checks and updates with [`PermissionDecision::SilentDeny`]
/// as the non-intrusive default.
#[derive(Debug, Clone)]
pub struct SitePermissionManager<S: SitePermissionStore = InMemorySitePermissionStore> {
    store: S,
}

impl Default for SitePermissionManager<InMemorySitePermissionStore> {
    fn default() -> Self {
        Self::new(InMemorySitePermissionStore::new())
    }
}

impl<S: SitePermissionStore> SitePermissionManager<S> {
    /// Creates a [`SitePermissionManager`] backed by `store`.
    #[must_use]
    pub const fn new(store: S) -> Self {
        Self { store }
    }

    /// Returns a shared reference to the underlying [`SitePermissionStore`].
    #[must_use]
    pub const fn store(&self) -> &S {
        &self.store
    }

    /// Returns a mutable reference to the underlying [`SitePermissionStore`].
    #[must_use]
    pub const fn store_mut(&mut self) -> &mut S {
        &mut self.store
    }

    /// Checks the effective [`PermissionDecision`] for `(origin, permission)`.
    ///
    /// Returns [`PermissionDecision::SilentDeny`] by default when no explicit override is stored.
    ///
    /// # Errors
    /// Returns [`EssentialError`] if `origin` is invalid or the backing store fails.
    pub fn check_permission(
        &self,
        origin: &str,
        permission: PermissionKind,
    ) -> Result<PermissionDecision, EssentialError> {
        let normalized = normalize_origin(origin)?;
        let record = self.store.get_permission(&normalized, permission)?;
        Ok(record.map_or(PermissionDecision::SilentDeny, |rec| rec.decision))
    }

    /// Persists an explicit [`PermissionDecision`] for `(origin, permission)`.
    ///
    /// # Errors
    /// Returns [`EssentialError`] if `origin` is invalid or the backing store fails.
    pub fn set_permission(
        &mut self,
        origin: &str,
        permission: PermissionKind,
        decision: PermissionDecision,
        updated_at_secs: i64,
    ) -> Result<(), EssentialError> {
        let normalized = normalize_origin(origin)?;
        self.store.set_permission(SitePermissionRecord {
            origin: normalized,
            permission,
            decision,
            updated_at_secs,
        })?;
        Ok(())
    }

    /// Clears all stored permission overrides for `origin`, returning the number removed.
    ///
    /// # Errors
    /// Returns [`EssentialError`] if `origin` is invalid or the backing store fails.
    pub fn reset_origin(&mut self, origin: &str) -> Result<usize, EssentialError> {
        let normalized = normalize_origin(origin)?;
        Ok(self.store.clear_origin(&normalized)?)
    }

    /// Lists all stored permission records for `origin`.
    ///
    /// # Errors
    /// Returns [`EssentialError`] if `origin` is invalid or the backing store fails.
    pub fn list_for_origin(
        &self,
        origin: &str,
    ) -> Result<Vec<SitePermissionRecord>, EssentialError> {
        let normalized = normalize_origin(origin)?;
        Ok(self.store.list_origin_permissions(&normalized)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_silent_deny_without_prompts() {
        let manager = SitePermissionManager::default();
        for kind in ALL_PERMISSION_KINDS {
            let decision = manager
                .check_permission("https://Example.COM/page?x=1", kind)
                .expect("valid origin");
            assert_eq!(decision, PermissionDecision::SilentDeny);
        }
    }

    #[test]
    fn set_list_and_reset_origin_permissions() {
        let mut manager = SitePermissionManager::default();
        manager
            .set_permission(
                "https://meet.example.com/room",
                PermissionKind::Camera,
                PermissionDecision::Allow,
                1_700_000_000,
            )
            .expect("set camera");
        manager
            .set_permission(
                "https://meet.example.com",
                PermissionKind::Geolocation,
                PermissionDecision::Deny,
                1_700_000_005,
            )
            .expect("set geolocation");

        assert_eq!(
            manager
                .check_permission("HTTPS://MEET.EXAMPLE.COM", PermissionKind::Camera)
                .expect("check camera"),
            PermissionDecision::Allow
        );
        assert_eq!(
            manager
                .list_for_origin("https://meet.example.com")
                .expect("list")
                .len(),
            2
        );

        let cleared = manager
            .reset_origin("https://meet.example.com")
            .expect("reset");
        assert_eq!(cleared, 2);
        assert_eq!(
            manager
                .check_permission("https://meet.example.com", PermissionKind::Camera)
                .expect("back to silent deny"),
            PermissionDecision::SilentDeny
        );
    }

    #[test]
    fn round_trips_kind_and_decision_strings() {
        for kind in ALL_PERMISSION_KINDS {
            assert_eq!(PermissionKind::parse_str(kind.as_str()), Some(kind));
        }
        for decision in [
            PermissionDecision::SilentDeny,
            PermissionDecision::Allow,
            PermissionDecision::Deny,
        ] {
            assert_eq!(
                PermissionDecision::parse_str(decision.as_str()),
                Some(decision)
            );
        }
        assert!(normalize_origin("not-a-url").is_err());
    }
}
