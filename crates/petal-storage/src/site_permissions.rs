//! `SQLite` WAL persistence backend for per-origin site permissions (`Section 5B.4`).

use petal_core::StorageError;
use petal_core::essentials::permissions::{
    PermissionDecision, PermissionKind, SitePermissionRecord, SitePermissionStore,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::MANDATORY_SQLITE_PRAGMAS;
use crate::schema::initialize_schema;

/// `SQLite`-backed [`SitePermissionStore`] persisting per-origin permissions in `site_permissions`.
#[derive(Debug)]
pub struct SqliteSitePermissionStore {
    conn: Connection,
}

impl SqliteSitePermissionStore {
    /// Opens an in-memory `SQLite` store with Petal's mandatory PRAGMAs and unified schema.
    ///
    /// # Errors
    /// Returns [`StorageError`] if opening the connection, applying PRAGMAs, or schema setup fails.
    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()
            .map_err(|err| StorageError::Io(format!("failed opening in-memory SQLite: {err}")))?;
        let mut pragmas_sql = MANDATORY_SQLITE_PRAGMAS.join("\n");
        pragmas_sql.push_str("\nPRAGMA foreign_keys = ON;");
        conn.execute_batch(&pragmas_sql).map_err(|err| {
            StorageError::Io(format!("failed applying mandatory SQLite PRAGMAs: {err}"))
        })?;
        initialize_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Wraps an existing `SQLite` [`Connection`] and ensures `site_permissions` schema exists.
    ///
    /// # Errors
    /// Returns [`StorageError`] if schema initialization fails.
    pub fn from_connection(conn: Connection) -> Result<Self, StorageError> {
        initialize_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Consumes the store and returns the underlying `SQLite` [`Connection`].
    #[must_use]
    pub fn into_inner(self) -> Connection {
        self.conn
    }
}

impl SitePermissionStore for SqliteSitePermissionStore {
    fn get_permission(
        &self,
        origin: &str,
        permission: PermissionKind,
    ) -> Result<Option<SitePermissionRecord>, StorageError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT origin, permission, decision, updated_at_secs
                 FROM site_permissions
                 WHERE origin = ?1 AND permission = ?2",
            )
            .map_err(|err| StorageError::Io(format!("prepare get_permission failed: {err}")))?;

        let row = stmt
            .query_row(params![origin, permission.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .optional()
            .map_err(|err| StorageError::Io(format!("query get_permission failed: {err}")))?;

        row.map(|(rec_origin, perm_str, dec_str, updated_at_secs)| {
            parse_record(rec_origin, &perm_str, &dec_str, updated_at_secs)
        })
        .transpose()
    }

    fn set_permission(&mut self, record: SitePermissionRecord) -> Result<(), StorageError> {
        self.conn
            .execute(
                "INSERT INTO site_permissions (origin, permission, decision, updated_at_secs)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(origin, permission) DO UPDATE SET
                     decision = excluded.decision,
                     updated_at_secs = excluded.updated_at_secs",
                params![
                    record.origin,
                    record.permission.as_str(),
                    record.decision.as_str(),
                    record.updated_at_secs
                ],
            )
            .map_err(|err| StorageError::Io(format!("set_permission failed: {err}")))?;
        Ok(())
    }

    fn clear_origin(&mut self, origin: &str) -> Result<usize, StorageError> {
        self.conn
            .execute(
                "DELETE FROM site_permissions WHERE origin = ?1",
                params![origin],
            )
            .map_err(|err| StorageError::Io(format!("clear_origin failed: {err}")))
    }

    fn list_origin_permissions(
        &self,
        origin: &str,
    ) -> Result<Vec<SitePermissionRecord>, StorageError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT origin, permission, decision, updated_at_secs
                 FROM site_permissions
                 WHERE origin = ?1
                 ORDER BY permission ASC",
            )
            .map_err(|err| {
                StorageError::Io(format!("prepare list_origin_permissions failed: {err}"))
            })?;

        let rows = stmt
            .query_map(params![origin], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(|err| StorageError::Io(format!("list_origin_permissions failed: {err}")))?;

        let mut records = Vec::new();
        for row_res in rows {
            let (rec_origin, perm_str, dec_str, updated_at_secs) = row_res.map_err(|err| {
                StorageError::Io(format!("reading site_permissions row failed: {err}"))
            })?;
            records.push(parse_record(
                rec_origin,
                &perm_str,
                &dec_str,
                updated_at_secs,
            )?);
        }
        Ok(records)
    }
}

fn parse_record(
    origin: String,
    permission_raw: &str,
    decision_raw: &str,
    updated_at_secs: i64,
) -> Result<SitePermissionRecord, StorageError> {
    let permission = PermissionKind::parse_str(permission_raw).ok_or_else(|| {
        StorageError::FormatError(format!("unknown permission kind: {permission_raw}"))
    })?;
    let decision = PermissionDecision::parse_str(decision_raw).ok_or_else(|| {
        StorageError::FormatError(format!("unknown permission decision: {decision_raw}"))
    })?;
    Ok(SitePermissionRecord {
        origin,
        permission,
        decision,
        updated_at_secs,
    })
}

#[cfg(test)]
mod tests {
    use petal_core::essentials::permissions::SitePermissionManager;

    use super::*;

    #[test]
    fn defaults_to_none_so_manager_returns_silent_deny() {
        let store = SqliteSitePermissionStore::open_in_memory().expect("open in-memory");
        assert!(
            store
                .get_permission("https://example.com", PermissionKind::Camera)
                .expect("query")
                .is_none()
        );

        let manager = SitePermissionManager::new(store);
        assert_eq!(
            manager
                .check_permission("https://example.com/app", PermissionKind::Camera)
                .expect("check"),
            PermissionDecision::SilentDeny
        );
    }

    #[test]
    fn upsert_update_list_and_clear_origin() {
        let store = SqliteSitePermissionStore::open_in_memory().expect("open in-memory");
        let mut manager = SitePermissionManager::new(store);

        manager
            .set_permission(
                "https://example.com/meet",
                PermissionKind::Camera,
                PermissionDecision::Allow,
                100,
            )
            .expect("insert camera");
        manager
            .set_permission(
                "https://example.com",
                PermissionKind::Microphone,
                PermissionDecision::Deny,
                110,
            )
            .expect("insert mic");

        // Upsert existing key with updated decision and timestamp.
        manager
            .set_permission(
                "https://example.com",
                PermissionKind::Camera,
                PermissionDecision::Deny,
                120,
            )
            .expect("update camera");

        assert_eq!(
            manager
                .check_permission("https://example.com", PermissionKind::Camera)
                .expect("check updated"),
            PermissionDecision::Deny
        );

        let listed = manager
            .list_for_origin("https://example.com")
            .expect("list");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].permission, PermissionKind::Camera);
        assert_eq!(listed[0].updated_at_secs, 120);
        assert_eq!(listed[1].permission, PermissionKind::Microphone);

        let cleared = manager
            .reset_origin("https://example.com")
            .expect("clear origin");
        assert_eq!(cleared, 2);
        assert!(
            manager
                .list_for_origin("https://example.com")
                .expect("list after clear")
                .is_empty()
        );
    }
}
