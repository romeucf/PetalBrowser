//! Phase 2 auxiliary subsystem verification tests:
//! - Lazy `PDFium` dynamic loading (`FPDF_RENDER_LIMITEDIMAGECACHE = 0x200`) + `unload_if_idle()`
//! - Delta-encoded (`Rice`) 32-bit `SHA-256` local anti-phishing prefix table (`LocalPrefixDb`)
//! - `RFC 8032` `Ed25519`-signed delta patch verifier (`SignedDeltaUpdater`) and atomic swap

#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use petal_core::pdfium::{FPDF_RENDER_LIMITEDIMAGECACHE, PdfiumDynamicLoader};
use petal_core::security::{
    LocalPrefixDb, UrlSafetyVerdict, ed25519_public_key_from_seed, expression_prefix_u32, sha256,
};
use petal_core::updater::{
    SignedDeltaUpdater, SignedUpdateManifest, UpdateManifest, UpdaterError, create_delta_patch,
};
use petal_core::{BloatFeature, TabId, ensure_feature_allowed};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("petal_aux_{prefix}_{}_{seq}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self { path: dir }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn pdfium_lazy_load_limited_image_cache_and_unload_if_idle_drops_to_zero() {
    assert_eq!(FPDF_RENDER_LIMITEDIMAGECACHE, 0x200);

    let mut loader = PdfiumDynamicLoader::default();
    assert!(!loader.is_loaded());
    assert_eq!(loader.resident_bytes(), 0);
    assert_eq!(loader.active_tab_count(), 0);

    let pdf_tab_1 = TabId::new(101);
    let pdf_tab_2 = TabId::new(102);

    loader.acquire_for_tab(pdf_tab_1).expect("acquire tab 1");
    assert!(loader.is_loaded());
    assert!(loader.resident_bytes() > 0);
    assert_eq!(loader.active_tab_count(), 1);
    assert_eq!(loader.backend().load_count(), 1);

    // Acquiring second PDF tab reuses already-loaded library without reloading.
    loader.acquire_for_tab(pdf_tab_2).expect("acquire tab 2");
    assert_eq!(loader.active_tab_count(), 2);
    assert_eq!(loader.backend().load_count(), 1);

    // Rendering always forces FPDF_RENDER_LIMITEDIMAGECACHE (0x200).
    let rendered = loader
        .render_page(pdf_tab_1, b"%PDF-1.7\n%Petal\n%%EOF\n", 0, 32, 32, 0x04)
        .expect("render page");
    assert_eq!(rendered.render_flags, 0x04 | FPDF_RENDER_LIMITEDIMAGECACHE);
    assert_eq!(
        loader.backend().last_render_flags(),
        Some(0x04 | FPDF_RENDER_LIMITEDIMAGECACHE)
    );

    // Closing tab 1 keeps libpdfium loaded because tab 2 is still open.
    assert!(loader.release_for_tab(pdf_tab_1));
    assert!(!loader.unload_if_idle());
    assert!(loader.is_loaded());
    assert!(loader.resident_bytes() > 0);

    // Closing the final PDF tab lets unload_if_idle() drop libpdfium back to 0.0 MB.
    assert!(loader.release_for_tab(pdf_tab_2));
    assert!(loader.unload_if_idle());
    assert!(!loader.is_loaded());
    assert_eq!(loader.resident_bytes(), 0);
    assert_eq!(loader.backend().unload_count(), 1);
}

#[test]
fn anti_phishing_local_prefix_db_100k_size_and_safe_browsing_v4_semantics() {
    // Generate 100,000 uniformly distributed 32-bit SHA-256 prefixes (via SplitMix64 hash
    // mixing) plus known canonicalized Safe Browsing v4 phishing host/path expressions.
    const SAMPLE_COUNT: usize = 100_000;
    let mut prefixes = Vec::with_capacity(SAMPLE_COUNT + 2);

    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    for _ in 0..SAMPLE_COUNT {
        x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        prefixes.push(u32::try_from(z >> 32).unwrap_or(0));
    }

    let phish_expr = "phishing-login.evil.invalid/auth/";
    let malware_expr = "bad-cdn.invalid/payload.exe";
    prefixes.push(expression_prefix_u32(phish_expr));
    prefixes.push(expression_prefix_u32(malware_expr));

    let built = LocalPrefixDb::build_from_prefixes(&prefixes);
    // Re-open strictly as a read-only byte slice (simulating read-only mmap).
    let readonly_bytes: &[u8] = built.as_bytes();
    let db = LocalPrefixDb::from_bytes(readonly_bytes).expect("valid PPDB read-only image");

    let bytes_100k = db.extrapolated_bytes_for(100_000);
    let bytes_650k = db.extrapolated_bytes_for(650_000);
    let kib_100k = f64::from(u32::try_from(bytes_100k).unwrap_or(u32::MAX)) / 1024.0;
    let mb_650k = f64::from(u32::try_from(bytes_650k).unwrap_or(u32::MAX)) / (1024.0 * 1024.0);

    println!(
        "LocalPrefixDb (actual={} entries, rice_k={}): {} bytes | per 100k hashes={} bytes ({kib_100k:.2} KiB, {:.3} B/hash)",
        db.entry_count(),
        db.rice_k(),
        db.byte_len(),
        bytes_100k,
        db.bytes_per_entry(),
    );
    println!(
        "LocalPrefixDb extrapolated at 650k hashes: {bytes_650k} bytes ({mb_650k:.2} MB) vs raw u32 2.60 MB",
    );

    // Must achieve significant Rice-delta compression well below raw 2.6 MB at 650k.
    assert!(bytes_650k < 2_000_000);

    // Safe Browsing v4 canonicalization + suffix/prefix expression expansion matches locally
    // without transmitting any plaintext URL over the network.
    assert_eq!(
        db.check_url("https://sub.phishing-login.evil.invalid/a/../auth/step1?token=secret#frag"),
        UrlSafetyVerdict::PrefixMatch {
            prefix: expression_prefix_u32(phish_expr),
            matched_expression: phish_expr.to_owned(),
        }
    );
    assert_eq!(
        db.check_url("HTTP://BAD-CDN.INVALID./payload.exe"),
        UrlSafetyVerdict::PrefixMatch {
            prefix: expression_prefix_u32(malware_expr),
            matched_expression: malware_expr.to_owned(),
        }
    );
    assert_eq!(
        db.check_url("https://petal.dev/docs/architecture"),
        UrlSafetyVerdict::Clean
    );
}

#[test]
fn signed_delta_updater_verifies_ed25519_hashes_and_performs_atomic_swap() {
    let dir = TempDirGuard::new("updater");
    let bin_path = dir.path.join("petal.bin");

    let seed = [0x5a_u8; 32];
    let verifying_key = ed25519_public_key_from_seed(&seed);
    let wrong_verifying_key = ed25519_public_key_from_seed(&[0xa5_u8; 32]);

    let mut base_binary = vec![0x11_u8; 4096];
    base_binary[512..528].copy_from_slice(b"PETAL_V01_BUILD!");
    let mut target_binary = base_binary.clone();
    target_binary[512..528].copy_from_slice(b"PETAL_V02_BUILD!");
    target_binary.extend_from_slice(b"_APPENDED_SECTION");

    fs::write(&bin_path, &base_binary).expect("write base binary");
    let patch_bytes = create_delta_patch(&base_binary, &target_binary);

    let manifest = UpdateManifest {
        version: "0.2.0".to_owned(),
        channel: "stable".to_owned(),
        base_sha256: sha256(&base_binary),
        patch_sha256: sha256(&patch_bytes),
        target_sha256: sha256(&target_binary),
        target_size_bytes: u64::try_from(target_binary.len()).unwrap_or(0),
    };
    let signed = SignedUpdateManifest::sign_with_seed(manifest.clone(), &seed);

    // 1. Wrong verifying key or tampered signature fails BEFORE touching base file.
    let wrong_updater = SignedDeltaUpdater::new(wrong_verifying_key);
    assert_eq!(
        wrong_updater.apply_verified_atomic_swap(&signed, &bin_path, &patch_bytes),
        Err(UpdaterError::InvalidManifestSignature)
    );
    assert_eq!(fs::read(&bin_path).expect("read untouched"), base_binary);

    let mut tampered_sig = signed.clone();
    tampered_sig.signature[12] ^= 0x01;
    let updater = SignedDeltaUpdater::new(verifying_key);
    assert_eq!(
        updater.apply_verified_atomic_swap(&tampered_sig, &bin_path, &patch_bytes),
        Err(UpdaterError::InvalidManifestSignature)
    );

    // 2. Tampered patch bytes fail PatchSha256Mismatch.
    let mut tampered_patch = patch_bytes.clone();
    tampered_patch[0] ^= 0xff;
    assert!(matches!(
        updater.apply_verified_atomic_swap(&signed, &bin_path, &tampered_patch),
        Err(UpdaterError::PatchSha256Mismatch { .. })
    ));

    // 3. Mismatched post-patch target SHA-256 fails before swap.
    let mut bad_target_manifest = manifest.clone();
    bad_target_manifest.target_sha256[0] ^= 0x80;
    let bad_target_signed = SignedUpdateManifest::sign_with_seed(bad_target_manifest, &seed);
    assert!(matches!(
        updater.apply_verified_atomic_swap(&bad_target_signed, &bin_path, &patch_bytes),
        Err(UpdaterError::PostPatchSha256Mismatch { .. })
    ));
    assert_eq!(fs::read(&bin_path).expect("still untouched"), base_binary);

    // 4. Valid signed delta patch swaps atomically and updates file to exact target bytes.
    let swap_report = updater
        .apply_verified_atomic_swap(&signed, &bin_path, &patch_bytes)
        .expect("atomic swap succeeds");
    assert_eq!(swap_report.version, "0.2.0");
    assert_eq!(swap_report.patched_size_bytes, target_binary.len());
    assert_eq!(fs::read(&bin_path).expect("read swapped"), target_binary);

    // 5. Re-applying against already-upgraded binary rejects BaseSha256Mismatch.
    assert!(matches!(
        updater.apply_verified_atomic_swap(&signed, &bin_path, &patch_bytes),
        Err(UpdaterError::BaseSha256Mismatch { .. })
    ));

    // 6. Confirm Section 5C telemetry/update-ping bloat features remain permanently banned.
    assert!(ensure_feature_allowed(BloatFeature::TelemetryOrFieldTrials).is_err());
}
