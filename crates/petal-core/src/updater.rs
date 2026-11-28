//! Signed binary delta patch verifier and atomic replacement updater.
//!
//! Enforces strict verification order before touching disk state:
//! 1. `RFC 8032` `Ed25519` manifest signature check (`ed25519_verify_strict`).
//! 2. Base binary `SHA-256` verification.
//! 3. Delta patch `SHA-256` verification and bounded `Copy`/`Insert` delta application.
//! 4. Post-patch size and `SHA-256` verification prior to staged atomic swap.

use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::security::ed25519::{ed25519_sign, ed25519_verify_strict};
use crate::security::sha256::sha256;

/// Four-byte magic prefix for Petal binary delta patches (`"PTDP"`).
pub const DELTA_PATCH_MAGIC: [u8; 4] = *b"PTDP";

/// Binary delta patch format version.
pub const DELTA_PATCH_VERSION: u16 = 1;

const MANIFEST_SIGNING_DOMAIN: &[u8] = b"petal-updater-manifest-v1\0";
const OP_COPY: u8 = 0x01;
const OP_INSERT: u8 = 0x02;

/// Errors returned by [`SignedDeltaUpdater`] and delta patch codecs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdaterError {
    /// `Ed25519` signature check failed over the canonical manifest payload.
    InvalidManifestSignature,
    /// On-disk or in-memory base binary `SHA-256` did not match `manifest.base_sha256`.
    BaseSha256Mismatch {
        /// Expected `SHA-256` from the signed manifest.
        expected: [u8; 32],
        /// Actual computed `SHA-256` of the base binary.
        actual: [u8; 32],
    },
    /// Delta patch `SHA-256` did not match `manifest.patch_sha256`.
    PatchSha256Mismatch {
        /// Expected patch `SHA-256`.
        expected: [u8; 32],
        /// Actual computed patch `SHA-256`.
        actual: [u8; 32],
    },
    /// Patched output `SHA-256` did not match `manifest.target_sha256`.
    PostPatchSha256Mismatch {
        /// Expected post-patch `SHA-256`.
        expected: [u8; 32],
        /// Actual computed post-patch `SHA-256`.
        actual: [u8; 32],
    },
    /// Patched output byte length did not match `manifest.target_size_bytes`.
    PostPatchSizeMismatch {
        /// Expected output size in bytes.
        expected: u64,
        /// Actual output size in bytes.
        actual: u64,
    },
    /// Delta patch stream was truncated, malformed, or contained out-of-bounds copy ranges.
    CorruptDeltaPatch(String),
    /// Filesystem staging or atomic rename failure.
    Io(String),
}

impl fmt::Display for UpdaterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidManifestSignature => {
                write!(f, "Ed25519 manifest signature verification failed")
            }
            Self::BaseSha256Mismatch { .. } => write!(f, "base binary SHA-256 mismatch"),
            Self::PatchSha256Mismatch { .. } => write!(f, "delta patch SHA-256 mismatch"),
            Self::PostPatchSha256Mismatch { .. } => write!(f, "post-patch SHA-256 mismatch"),
            Self::PostPatchSizeMismatch { expected, actual } => {
                write!(
                    f,
                    "post-patch size mismatch: expected {expected}, got {actual}"
                )
            }
            Self::CorruptDeltaPatch(msg) => write!(f, "corrupt delta patch: {msg}"),
            Self::Io(msg) => write!(f, "updater I/O error: {msg}"),
        }
    }
}

impl std::error::Error for UpdaterError {}

/// Metadata describing an atomic binary delta update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateManifest {
    /// Target version string (e.g., `"0.2.0"`).
    pub version: String,
    /// Release channel label (e.g., `"stable"`).
    pub channel: String,
    /// Expected `SHA-256` digest of the existing base binary.
    pub base_sha256: [u8; 32],
    /// Expected `SHA-256` digest of the delta patch bytes.
    pub patch_sha256: [u8; 32],
    /// Expected `SHA-256` digest of the reconstructed target binary.
    pub target_sha256: [u8; 32],
    /// Expected byte length of the reconstructed target binary.
    pub target_size_bytes: u64,
}

impl UpdateManifest {
    /// Produces the canonical domain-separated byte sequence covered by `Ed25519`.
    pub fn canonical_signing_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(192);
        out.extend_from_slice(MANIFEST_SIGNING_DOMAIN);
        let ver_bytes = self.version.as_bytes();
        let chan_bytes = self.channel.as_bytes();
        out.extend_from_slice(
            &u32::try_from(ver_bytes.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        out.extend_from_slice(ver_bytes);
        out.extend_from_slice(
            &u32::try_from(chan_bytes.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        out.extend_from_slice(chan_bytes);
        out.extend_from_slice(&self.base_sha256);
        out.extend_from_slice(&self.patch_sha256);
        out.extend_from_slice(&self.target_sha256);
        out.extend_from_slice(&self.target_size_bytes.to_le_bytes());
        out
    }
}

/// Update manifest paired with its 64-byte `Ed25519` signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedUpdateManifest {
    /// Update manifest payload.
    pub manifest: UpdateManifest,
    /// Raw 64-byte `Ed25519` signature over [`UpdateManifest::canonical_signing_bytes`].
    pub signature: [u8; 64],
}

impl SignedUpdateManifest {
    /// Signs `manifest` deterministically using an `Ed25519` 32-byte private `seed`.
    pub fn sign_with_seed(manifest: UpdateManifest, seed: &[u8; 32]) -> Self {
        let payload = manifest.canonical_signing_bytes();
        let signature = ed25519_sign(seed, &payload);
        Self {
            manifest,
            signature,
        }
    }
}

/// Result returned after [`SignedDeltaUpdater::apply_verified_atomic_swap`] succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSwapReport {
    /// Installed target version.
    pub version: String,
    /// Size of the new binary in bytes.
    pub patched_size_bytes: usize,
    /// Verified `SHA-256` digest of the swapped target binary.
    pub target_sha256: [u8; 32],
}

/// Generates a compact binary delta patch (`PTDP` v1) transforming `base` into `target`.
pub fn create_delta_patch(base: &[u8], target: &[u8]) -> Vec<u8> {
    let mut prefix_len = 0_usize;
    let min_len = base.len().min(target.len());
    while prefix_len < min_len && base[prefix_len] == target[prefix_len] {
        prefix_len += 1;
    }

    let mut suffix_len = 0_usize;
    while suffix_len < (min_len - prefix_len)
        && base[base.len() - 1 - suffix_len] == target[target.len() - 1 - suffix_len]
    {
        suffix_len += 1;
    }

    let middle = &target[prefix_len..target.len() - suffix_len];
    let mut patch = Vec::with_capacity(14 + 32 + middle.len());
    patch.extend_from_slice(&DELTA_PATCH_MAGIC);
    patch.extend_from_slice(&DELTA_PATCH_VERSION.to_le_bytes());
    patch.extend_from_slice(
        &u64::try_from(target.len())
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    );

    if prefix_len > 0 {
        patch.push(OP_COPY);
        patch.extend_from_slice(&0_u64.to_le_bytes());
        patch.extend_from_slice(&u64::try_from(prefix_len).unwrap_or(u64::MAX).to_le_bytes());
    }
    if !middle.is_empty() {
        patch.push(OP_INSERT);
        patch.extend_from_slice(
            &u64::try_from(middle.len())
                .unwrap_or(u64::MAX)
                .to_le_bytes(),
        );
        patch.extend_from_slice(middle);
    }
    if suffix_len > 0 {
        let src_offset = base.len() - suffix_len;
        patch.push(OP_COPY);
        patch.extend_from_slice(&u64::try_from(src_offset).unwrap_or(u64::MAX).to_le_bytes());
        patch.extend_from_slice(&u64::try_from(suffix_len).unwrap_or(u64::MAX).to_le_bytes());
    }
    patch
}

/// Applies a `PTDP` v1 delta patch onto `base`, enforcing strict bounds checks.
pub fn apply_delta_patch(base: &[u8], patch: &[u8]) -> Result<Vec<u8>, UpdaterError> {
    if patch.len() < 14 {
        return Err(UpdaterError::CorruptDeltaPatch(
            "patch shorter than 14-byte header".to_owned(),
        ));
    }
    if patch[0..4] != DELTA_PATCH_MAGIC {
        return Err(UpdaterError::CorruptDeltaPatch(
            "missing PTDP magic".to_owned(),
        ));
    }
    let version = u16::from_le_bytes([patch[4], patch[5]]);
    if version != DELTA_PATCH_VERSION {
        return Err(UpdaterError::CorruptDeltaPatch(format!(
            "unsupported delta version {version}"
        )));
    }
    let expected_len_u64 = read_u64_le(patch, 6)?;
    let expected_len = usize::try_from(expected_len_u64).map_err(|_| {
        UpdaterError::CorruptDeltaPatch("target length exceeds address space".to_owned())
    })?;

    let mut out = Vec::with_capacity(expected_len.min(patch.len()));
    let mut cursor = 14_usize;
    while cursor < patch.len() {
        let op = patch[cursor];
        cursor += 1;
        match op {
            OP_COPY => {
                let off_u64 = read_u64_le(patch, cursor)?;
                let len_u64 = read_u64_le(patch, cursor + 8)?;
                cursor += 16;
                let off = usize::try_from(off_u64).map_err(|_| {
                    UpdaterError::CorruptDeltaPatch("copy offset overflow".to_owned())
                })?;
                let len = usize::try_from(len_u64).map_err(|_| {
                    UpdaterError::CorruptDeltaPatch("copy length overflow".to_owned())
                })?;
                let end = off.checked_add(len).ok_or_else(|| {
                    UpdaterError::CorruptDeltaPatch("copy range overflow".to_owned())
                })?;
                let slice = base.get(off..end).ok_or_else(|| {
                    UpdaterError::CorruptDeltaPatch("copy range out of base bounds".to_owned())
                })?;
                append_delta_bytes(&mut out, slice, expected_len)?;
            }
            OP_INSERT => {
                let len_u64 = read_u64_le(patch, cursor)?;
                cursor += 8;
                let len = usize::try_from(len_u64).map_err(|_| {
                    UpdaterError::CorruptDeltaPatch("insert length overflow".to_owned())
                })?;
                let end = cursor.checked_add(len).ok_or_else(|| {
                    UpdaterError::CorruptDeltaPatch("insert range overflow".to_owned())
                })?;
                let slice = patch.get(cursor..end).ok_or_else(|| {
                    UpdaterError::CorruptDeltaPatch("insert range out of patch bounds".to_owned())
                })?;
                append_delta_bytes(&mut out, slice, expected_len)?;
                cursor = end;
            }
            other => {
                return Err(UpdaterError::CorruptDeltaPatch(format!(
                    "unknown delta opcode {other:#04x}"
                )));
            }
        }
    }

    if out.len() != expected_len {
        return Err(UpdaterError::CorruptDeltaPatch(format!(
            "reconstructed size {} != header size {expected_len}",
            out.len()
        )));
    }
    Ok(out)
}

fn append_delta_bytes(
    out: &mut Vec<u8>,
    slice: &[u8],
    expected_len: usize,
) -> Result<(), UpdaterError> {
    if slice.len() > expected_len - out.len() {
        return Err(UpdaterError::CorruptDeltaPatch(
            "delta output exceeds the declared target length".to_owned(),
        ));
    }
    out.extend_from_slice(slice);
    Ok(())
}

fn read_u64_le(buf: &[u8], offset: usize) -> Result<u64, UpdaterError> {
    let slice = buf.get(offset..offset + 8).ok_or_else(|| {
        UpdaterError::CorruptDeltaPatch("unexpected EOF in delta stream".to_owned())
    })?;
    let mut arr = [0_u8; 8];
    arr.copy_from_slice(slice);
    Ok(u64::from_le_bytes(arr))
}

/// Cryptographically verifying delta patch updater pinned to an `Ed25519` release public key.
#[derive(Debug, Clone, Copy)]
pub struct SignedDeltaUpdater {
    verifying_key: [u8; 32],
}

impl SignedDeltaUpdater {
    /// Creates a new [`SignedDeltaUpdater`] pinned to `verifying_key`.
    pub const fn new(verifying_key: [u8; 32]) -> Self {
        Self { verifying_key }
    }

    /// Returns the pinned 32-byte `Ed25519` public key.
    pub const fn verifying_key(&self) -> &[u8; 32] {
        &self.verifying_key
    }

    /// Verifies the `Ed25519` signature over [`UpdateManifest::canonical_signing_bytes`].
    pub fn verify_manifest_signature(
        &self,
        signed: &SignedUpdateManifest,
    ) -> Result<(), UpdaterError> {
        let payload = signed.manifest.canonical_signing_bytes();
        if ed25519_verify_strict(&self.verifying_key, &payload, &signed.signature) {
            Ok(())
        } else {
            Err(UpdaterError::InvalidManifestSignature)
        }
    }

    /// Verifies manifest `Ed25519` signature, base `SHA-256`, patch `SHA-256`, applies the
    /// delta patch, and verifies post-patch size and `SHA-256` before returning the new bytes.
    pub fn verify_and_apply_in_memory(
        &self,
        signed: &SignedUpdateManifest,
        base_bytes: &[u8],
        patch_bytes: &[u8],
    ) -> Result<Vec<u8>, UpdaterError> {
        self.verify_manifest_signature(signed)?;

        let actual_base = sha256(base_bytes);
        if actual_base != signed.manifest.base_sha256 {
            return Err(UpdaterError::BaseSha256Mismatch {
                expected: signed.manifest.base_sha256,
                actual: actual_base,
            });
        }

        let actual_patch = sha256(patch_bytes);
        if actual_patch != signed.manifest.patch_sha256 {
            return Err(UpdaterError::PatchSha256Mismatch {
                expected: signed.manifest.patch_sha256,
                actual: actual_patch,
            });
        }

        let patched = apply_delta_patch(base_bytes, patch_bytes)?;
        let actual_size = u64::try_from(patched.len()).unwrap_or(u64::MAX);
        if actual_size != signed.manifest.target_size_bytes {
            return Err(UpdaterError::PostPatchSizeMismatch {
                expected: signed.manifest.target_size_bytes,
                actual: actual_size,
            });
        }

        let actual_target = sha256(&patched);
        if actual_target != signed.manifest.target_sha256 {
            return Err(UpdaterError::PostPatchSha256Mismatch {
                expected: signed.manifest.target_sha256,
                actual: actual_target,
            });
        }

        Ok(patched)
    }

    /// Verifies and applies a signed delta update to `target_path`, staging and syncing the
    /// new binary before performing an atomic swap (with rollback protection on Windows).
    pub fn apply_verified_atomic_swap(
        &self,
        signed: &SignedUpdateManifest,
        target_path: &Path,
        patch_bytes: &[u8],
    ) -> Result<UpdateSwapReport, UpdaterError> {
        let base_bytes = fs::read(target_path)
            .map_err(|err| UpdaterError::Io(format!("read {}: {err}", target_path.display())))?;
        let patched = self.verify_and_apply_in_memory(signed, &base_bytes, patch_bytes)?;

        let stage_path = sibling_temp_path(target_path, "stage");
        let backup_path = sibling_temp_path(target_path, "bak");

        {
            let mut file = File::create(&stage_path).map_err(|err| {
                UpdaterError::Io(format!("create {}: {err}", stage_path.display()))
            })?;
            if let Err(err) = file.write_all(&patched) {
                let _ = fs::remove_file(&stage_path);
                return Err(UpdaterError::Io(format!(
                    "write {}: {err}",
                    stage_path.display()
                )));
            }
            if let Err(err) = file.sync_all() {
                let _ = fs::remove_file(&stage_path);
                return Err(UpdaterError::Io(format!(
                    "sync_all {}: {err}",
                    stage_path.display()
                )));
            }
        }

        atomic_replace_file(&stage_path, target_path, &backup_path)?;

        Ok(UpdateSwapReport {
            version: signed.manifest.version.clone(),
            patched_size_bytes: patched.len(),
            target_sha256: signed.manifest.target_sha256,
        })
    }
}

fn sibling_temp_path(target: &Path, suffix: &str) -> PathBuf {
    let mut os = target.as_os_str().to_os_string();
    os.push(format!(".petal-{suffix}-{}", std::process::id()));
    PathBuf::from(os)
}

fn atomic_replace_file(
    stage_path: &Path,
    target_path: &Path,
    backup_path: &Path,
) -> Result<(), UpdaterError> {
    #[cfg(not(windows))]
    {
        let _ = backup_path;
        fs::rename(stage_path, target_path).map_err(|err| {
            let _ = fs::remove_file(stage_path);
            UpdaterError::Io(format!(
                "rename {} -> {}: {err}",
                stage_path.display(),
                target_path.display()
            ))
        })
    }
    #[cfg(windows)]
    {
        if backup_path.exists() {
            let _ = fs::remove_file(backup_path);
        }
        if target_path.exists() {
            fs::rename(target_path, backup_path).map_err(|err| {
                let _ = fs::remove_file(stage_path);
                UpdaterError::Io(format!(
                    "backup rename {} -> {}: {err}",
                    target_path.display(),
                    backup_path.display()
                ))
            })?;
        }
        if let Err(err) = fs::rename(stage_path, target_path) {
            if backup_path.exists() {
                let _ = fs::rename(backup_path, target_path);
            }
            let _ = fs::remove_file(stage_path);
            return Err(UpdaterError::Io(format!(
                "swap rename {} -> {}: {err}",
                stage_path.display(),
                target_path.display()
            )));
        }
        if backup_path.exists() {
            let _ = fs::remove_file(backup_path);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::ed25519::ed25519_public_key_from_seed;

    #[test]
    fn delta_patch_round_trip_and_signature_verification() {
        let seed = [0x3c_u8; 32];
        let pub_key = ed25519_public_key_from_seed(&seed);
        let base = b"PETAL_BIN_HEADER____OLD_PAYLOAD_BYTES____TAIL";
        let target = b"PETAL_BIN_HEADER____NEW_PATCHED_V2_BYTES____TAIL";
        let patch = create_delta_patch(base, target);

        let manifest = UpdateManifest {
            version: "0.2.0".to_owned(),
            channel: "stable".to_owned(),
            base_sha256: sha256(base),
            patch_sha256: sha256(&patch),
            target_sha256: sha256(target),
            target_size_bytes: u64::try_from(target.len()).unwrap_or(0),
        };
        let signed = SignedUpdateManifest::sign_with_seed(manifest, &seed);
        let updater = SignedDeltaUpdater::new(pub_key);

        let reconstructed = updater
            .verify_and_apply_in_memory(&signed, base, &patch)
            .expect("verified delta patch succeeds");
        assert_eq!(reconstructed, target);
    }
}
