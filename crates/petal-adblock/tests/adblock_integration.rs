//! Integration tests and microbenchmarks for `petal-adblock` and `petal-adblock-compile`.

use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use petal_adblock::{
    AdblockEngine, AdblockError, BUNDLE_SIG_LEN, CompileOptions, CompileRuleTypes, FilterListInput,
    SigningKey, compile_and_sign, encode_hex, generate_signing_key, verify_dat_signature,
    write_signed_bundle,
};
use petal_core::{FilterAction, FilterEngine, FilterRequest};

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "petal_adblock_{prefix}_{}_{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sample_easylist_text() -> &'static str {
    "! Title: Petal Test EasyList
! Version: 20261127
||ads.example.net^
||doubleclick.net^$third-party
||pagead2.googlesyndication.com^$script
/banner_ad_*.png$image
@@||ads.example.net/ok-banner.js^$domain=trusted-partner.org
news.example.org##.sponsored-banner
"
}

fn sample_easyprivacy_text() -> &'static str {
    "! Title: Petal Test EasyPrivacy
||metrics.tracker.invalid^$xmlhttprequest
||analytics.example.com/collect$ping,script
||pixel.telemetry.invalid^$image
"
}

fn sample_hosts_text() -> &'static str {
    "# Hosts blocklist
0.0.0.0 telemetry.hosts.invalid
127.0.0.1 localhost
"
}

fn large_synthetic_corpus(rule_count: usize) -> String {
    let mut text = String::with_capacity(rule_count * 40);
    text.push_str("! Title: Petal Benchmark EasyList+EasyPrivacy Corpus\n");
    text.push_str("||ads.example.net^$script\n");
    text.push_str("||tracker.example.com^$third-party\n");
    text.push_str("||beacon.metrics.invalid^$xmlhttprequest\n");
    for i in 0..rule_count {
        let _ = writeln!(text, "||adserver-{i:04}.tracker-net.invalid^$third-party");
    }
    text
}

#[test]
fn compile_sign_verify_and_deserialize_easylist_easyprivacy_bundle() {
    let dir = TempDirGuard::new("bundle");
    let dat_path = dir.path.join("easylist_privacy.dat");
    let sig_path = dir.path.join("easylist_privacy.dat.sig");

    let signing_key = SigningKey::from_bytes(&[0x42u8; 32]);
    let verifying_key = signing_key.verifying_key();

    let bundle = compile_and_sign(
        vec![
            FilterListInput::standard(sample_easylist_text()),
            FilterListInput::standard(sample_easyprivacy_text()),
            FilterListInput::hosts(sample_hosts_text()),
        ],
        CompileOptions::default(),
        &signing_key,
    )
    .expect("compile_and_sign must succeed");

    assert_eq!(bundle.list_count, 3);
    assert_eq!(bundle.sig_bytes.len(), BUNDLE_SIG_LEN);
    write_signed_bundle(&dat_path, &sig_path, &bundle).expect("write signed bundle");

    let engine = AdblockEngine::from_verified_files(&dat_path, &sig_path, &verifying_key)
        .expect("verified files must deserialize cleanly");
    assert_eq!(engine.dat_bytes_len(), bundle.dat_bytes.len());
    assert!(engine.within_mmap_budget());

    // Blocked by EasyList
    assert!(
        engine
            .check_network_request(
                "https://ads.example.net/loader.js",
                "https://news.example.org/front",
                "script",
            )
            .is_blocked()
    );
    // Blocked by EasyPrivacy
    assert!(
        engine
            .check_network_request(
                "https://metrics.tracker.invalid/v1/event",
                "https://news.example.org/front",
                "xmlhttprequest",
            )
            .is_blocked()
    );
    // Blocked by Hosts list
    assert!(
        engine
            .check_network_request(
                "https://telemetry.hosts.invalid/ping",
                "https://news.example.org/front",
                "image",
            )
            .is_blocked()
    );
    // Exception rule @@ honored
    assert!(
        !engine
            .check_network_request(
                "https://ads.example.net/ok-banner.js",
                "https://trusted-partner.org/page",
                "script",
            )
            .is_blocked()
    );
    // Clean first-party script allowed
    assert_eq!(
        engine.evaluate(&FilterRequest {
            url: "https://news.example.org/static/app.js",
            source_url: "https://news.example.org/front",
            resource_type: "script",
        }),
        FilterAction::Allow
    );
}

#[test]
fn ed25519_verification_rejects_tampered_dat_sig_and_wrong_key() {
    let signing_key = SigningKey::from_bytes(&[0x11u8; 32]);
    let verifying_key = signing_key.verifying_key();
    let wrong_key = SigningKey::from_bytes(&[0x99u8; 32]).verifying_key();

    let bundle = compile_and_sign(
        vec![FilterListInput::standard(sample_easylist_text())],
        CompileOptions::default(),
        &signing_key,
    )
    .expect("compile_and_sign");

    // 1. Valid signature succeeds.
    assert!(verify_dat_signature(&bundle.dat_bytes, &bundle.sig_bytes, &verifying_key).is_ok());

    // 2. Single-bit flip in .dat fails Ed25519 verification before deserialization.
    let mut tampered_dat = bundle.dat_bytes.clone();
    let mid = tampered_dat.len() / 2;
    tampered_dat[mid] ^= 0x01;
    assert_eq!(
        AdblockEngine::from_verified_dat_bytes(&tampered_dat, &bundle.sig_bytes, &verifying_key)
            .err(),
        Some(AdblockError::SignatureVerificationFailed)
    );

    // 3. Single-bit flip in .sig signature bytes fails verification.
    let mut tampered_sig = bundle.sig_bytes;
    tampered_sig[70] ^= 0x80;
    assert_eq!(
        verify_dat_signature(&bundle.dat_bytes, &tampered_sig, &verifying_key),
        Err(AdblockError::SignatureVerificationFailed)
    );

    // 4. Wrong public key fails verification.
    assert_eq!(
        verify_dat_signature(&bundle.dat_bytes, &bundle.sig_bytes, &wrong_key),
        Err(AdblockError::SignatureVerificationFailed)
    );

    // 5. Structural / length / magic / version tampering rejected cleanly.
    assert!(matches!(
        verify_dat_signature(&bundle.dat_bytes, &bundle.sig_bytes[..16], &verifying_key),
        Err(AdblockError::InvalidSignatureFormat(_))
    ));
    let mut bad_magic = bundle.sig_bytes;
    bad_magic[0] = b'X';
    assert!(matches!(
        verify_dat_signature(&bundle.dat_bytes, &bad_magic, &verifying_key),
        Err(AdblockError::InvalidSignatureFormat(_))
    ));
    let mut bad_version = bundle.sig_bytes;
    bad_version[4] = 99;
    assert!(matches!(
        verify_dat_signature(&bundle.dat_bytes, &bad_version, &verifying_key),
        Err(AdblockError::InvalidSignatureFormat(_))
    ));
    let truncated_dat = &bundle.dat_bytes[..bundle.dat_bytes.len() - 1];
    assert!(matches!(
        verify_dat_signature(truncated_dat, &bundle.sig_bytes, &verifying_key),
        Err(AdblockError::InvalidSignatureFormat(_))
    ));
}

#[test]
fn per_site_shield_exemptions_execute_in_o1_before_engine() {
    let engine = AdblockEngine::from_filter_lists(
        vec![
            FilterListInput::standard(sample_easylist_text()),
            FilterListInput::standard(sample_easyprivacy_text()),
        ],
        CompileOptions::default(),
    )
    .expect("compile lists");

    // Shields up -> blocked.
    let before = engine.check_network_request(
        "https://ads.example.net/banner.js",
        "https://news.example.org/article",
        "script",
    );
    assert!(before.is_blocked());
    assert!(!before.exempted_by_shield);

    // Allowlist mixed-case domain -> O(1) exemption active.
    assert!(engine.allowlist_domain("News.Example.ORG"));
    assert!(engine.is_domain_allowlisted("news.example.org"));
    assert_eq!(engine.allowlisted_domain_count(), 1);

    let exact = engine.check_network_request(
        "https://ads.example.net/banner.js",
        "https://news.example.org/article",
        "script",
    );
    assert_eq!(exact.action, FilterAction::Allow);
    assert!(exact.exempted_by_shield);

    let subdomain = engine.check_network_request(
        "https://metrics.tracker.invalid/collect",
        "https://sports.news.example.org/live",
        "xmlhttprequest",
    );
    assert_eq!(subdomain.action, FilterAction::Allow);
    assert!(subdomain.exempted_by_shield);

    // Top-level document navigation with empty source_url also honors first-party exemption.
    let top_level = engine.check_network_request("https://news.example.org/", "", "document");
    assert_eq!(top_level.action, FilterAction::Allow);
    assert!(top_level.exempted_by_shield);

    // Lookalike or unrelated domains must STILL be blocked.
    let lookalike = engine.check_network_request(
        "https://ads.example.net/banner.js",
        "https://notnews.example.org/article",
        "script",
    );
    assert!(lookalike.is_blocked());
    assert!(!lookalike.exempted_by_shield);

    // Removing exemption immediately restores blocking.
    assert!(engine.remove_allowlisted_domain("news.example.org"));
    let after = engine.check_network_request(
        "https://ads.example.net/banner.js",
        "https://news.example.org/article",
        "script",
    );
    assert!(after.is_blocked());
    assert!(!after.exempted_by_shield);
    assert_eq!(engine.stats().exempted, 3);
}

#[test]
fn precompiled_dat_size_and_lookup_latency_report() {
    const ITERATIONS: usize = 10_000;
    const ITERATIONS_F64: f64 = 10_000.0;

    let signing_key = SigningKey::from_bytes(&[0x7au8; 32]);
    let verifying_key = signing_key.verifying_key();
    let corpus = large_synthetic_corpus(1500);

    let bundle = compile_and_sign(
        vec![FilterListInput::standard(corpus)],
        CompileOptions {
            rule_types: CompileRuleTypes::NetworkOnly,
            debug: false,
        },
        &signing_key,
    )
    .expect("compile benchmark corpus");

    let engine = AdblockEngine::from_verified_dat_bytes(
        &bundle.dat_bytes,
        &bundle.sig_bytes,
        &verifying_key,
    )
    .expect("verify and deserialize benchmark bundle");
    assert!(engine.within_mmap_budget());

    let urls = [
        (
            "https://adserver-0042.tracker-net.invalid/script.js",
            "script",
            true,
        ),
        ("https://news.example.org/assets/main.js", "script", false),
        ("https://tracker.example.com/pixel.gif", "image", true),
        (
            "https://cdn.example.org/styles/app.css",
            "stylesheet",
            false,
        ),
    ];

    let start_engine = Instant::now();
    for i in 0..ITERATIONS {
        let (url, rtype, expected_block) = urls[i % urls.len()];
        let decision = engine.check_network_request(url, "https://publisher.example.org/", rtype);
        assert_eq!(decision.is_blocked(), expected_block);
    }
    let engine_elapsed = start_engine.elapsed();
    let engine_us_per_check = engine_elapsed.as_secs_f64() * 1_000_000.0 / ITERATIONS_F64;

    assert!(engine.allowlist_domain("publisher.example.org"));
    let start_shield = Instant::now();
    for i in 0..ITERATIONS {
        let (url, rtype, _) = urls[i % urls.len()];
        let decision = engine.check_network_request(url, "https://publisher.example.org/", rtype);
        assert!(decision.exempted_by_shield);
        assert!(!decision.is_blocked());
    }
    let shield_elapsed = start_shield.elapsed();
    let shield_us_per_check = shield_elapsed.as_secs_f64() * 1_000_000.0 / ITERATIONS_F64;

    let dat_kib = f64::from(u32::try_from(bundle.dat_bytes.len()).unwrap_or(u32::MAX)) / 1024.0;
    println!(
        "precompiled .dat test size: {} bytes ({dat_kib:.2} KiB) | .sig size: {} bytes",
        bundle.dat_bytes.len(),
        bundle.sig_bytes.len(),
    );
    println!(
        "adblock::Engine lookup latency: {engine_us_per_check:.3} us/check ({ITERATIONS} checks in {engine_elapsed:?})",
    );
    println!(
        "shield-exempt O(1) lookup latency: {shield_us_per_check:.3} us/check ({ITERATIONS} checks in {shield_elapsed:?})",
    );
}

#[test]
fn concurrent_io_thread_reads_and_shield_updates() {
    let engine = Arc::new(
        AdblockEngine::from_filter_lists(
            vec![FilterListInput::standard(sample_easylist_text())],
            CompileOptions::default(),
        )
        .expect("compile lists"),
    );

    let mut handles = Vec::new();
    for tid in 0..4u32 {
        let eng = Arc::clone(&engine);
        handles.push(std::thread::spawn(move || {
            for i in 0..250u32 {
                if tid == 0 && i == 100 {
                    eng.allowlist_domain("exempt-thread.example.org");
                }
                let blocked = eng.check_network_request(
                    "https://ads.example.net/js/tag.js",
                    "https://other-site.example.org/",
                    "script",
                );
                assert!(blocked.is_blocked());
            }
        }));
    }
    for h in handles {
        h.join().expect("worker thread must not panic");
    }
    assert!(engine.is_domain_allowlisted("exempt-thread.example.org"));
    assert_eq!(engine.stats().total_checks, 1000);
}

#[test]
fn compiler_cli_binary_end_to_end_compile_sign_and_verify() {
    let dir = TempDirGuard::new("cli");
    let easylist_path = dir.path.join("easylist.txt");
    let easyprivacy_path = dir.path.join("easyprivacy.txt");
    let secret_path = dir.path.join("signing.key");
    let public_path = dir.path.join("signing.pub");
    let dat_path = dir.path.join("filters.dat");
    let sig_path = dir.path.join("filters.dat.sig");

    fs::write(&easylist_path, sample_easylist_text()).expect("write easylist");
    fs::write(&easyprivacy_path, sample_easyprivacy_text()).expect("write easyprivacy");

    let bin = env!("CARGO_BIN_EXE_petal-adblock-compile");

    // 1. Generate Ed25519 keypair via CLI.
    let gen_out = Command::new(bin)
        .args([
            "--generate-key",
            secret_path.to_str().expect("utf8 path"),
            "--write-public-key",
            public_path.to_str().expect("utf8 path"),
        ])
        .output()
        .expect("run --generate-key");
    assert!(
        gen_out.status.success(),
        "generate-key failed: {}",
        String::from_utf8_lossy(&gen_out.stderr)
    );

    // 2. Compile & sign EasyList + EasyPrivacy into .dat + .sig.
    let compile_out = Command::new(bin)
        .args([
            "--input",
            easylist_path.to_str().expect("utf8 path"),
            "--input",
            easyprivacy_path.to_str().expect("utf8 path"),
            "--output-dat",
            dat_path.to_str().expect("utf8 path"),
            "--output-sig",
            sig_path.to_str().expect("utf8 path"),
            "--signing-key",
            secret_path.to_str().expect("utf8 path"),
        ])
        .output()
        .expect("run compile");
    assert!(
        compile_out.status.success(),
        "compile failed: {}",
        String::from_utf8_lossy(&compile_out.stderr)
    );
    assert!(dat_path.is_file());
    assert_eq!(
        fs::metadata(&sig_path).expect("sig meta").len(),
        BUNDLE_SIG_LEN as u64
    );

    // 3. Verify valid .dat + .sig passes.
    let verify_out = Command::new(bin)
        .args([
            "--verify",
            dat_path.to_str().expect("utf8 path"),
            "--sig",
            sig_path.to_str().expect("utf8 path"),
            "--public-key",
            public_path.to_str().expect("utf8 path"),
        ])
        .output()
        .expect("run --verify");
    assert!(
        verify_out.status.success(),
        "verify failed: {}",
        String::from_utf8_lossy(&verify_out.stderr)
    );

    // 4. Tamper .dat and confirm --verify rejects it with non-zero exit code.
    let mut bytes = fs::read(&dat_path).expect("read dat");
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xff;
    fs::write(&dat_path, bytes).expect("write tampered dat");

    let tampered_verify = Command::new(bin)
        .args([
            "--verify",
            dat_path.to_str().expect("utf8 path"),
            "--sig",
            sig_path.to_str().expect("utf8 path"),
            "--public-key",
            public_path.to_str().expect("utf8 path"),
        ])
        .output()
        .expect("run tampered --verify");
    assert!(!tampered_verify.status.success());

    // Silence unused-import warning when verifying generate_signing_key/encode_hex directly.
    let generated = generate_signing_key().expect("generate_signing_key");
    assert_eq!(encode_hex(&generated.verifying_key().to_bytes()).len(), 64);
}

#[test]
fn builtin_default_bundle_verifies_fits_budget_and_blocks_real_ads_and_trackers() {
    let engine =
        AdblockEngine::from_builtin_bundle().expect("built-in default bundle must verify and load");
    assert!(engine.dat_bytes_len() > 1_000_000);
    assert!(
        engine.within_mmap_budget(),
        "built-in .dat ({} bytes) must fit within 10.34 MiB FlatBuffers budget",
        engine.dat_bytes_len()
    );

    let blocked_cases = [
        (
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
            "https://www.example.com/article",
            "script",
        ),
        (
            "https://googleads.g.doubleclick.net/pagead/ads?client=ca-pub-123",
            "https://www.example.com/article",
            "subdocument",
        ),
        (
            "https://www.google-analytics.com/g/collect?v=2",
            "https://www.example.com/article",
            "ping",
        ),
        (
            "https://securepubads.g.doubleclick.net/tag/js/gpt.js",
            "https://www.nytimes.com/",
            "script",
        ),
        (
            "https://cdn.taboola.com/libtrc/impl.js",
            "https://www.example.com/news",
            "script",
        ),
        (
            "https://static.criteo.net/js/ld/publishertag.js",
            "https://www.example.com/shop",
            "script",
        ),
        (
            "https://connect.facebook.net/en_US/fbevents.js",
            "https://www.example.com/shop",
            "script",
        ),
        // Mixed-case host must also match via canonical subresource fast path.
        (
            "HTTPS://PAGEAD2.GOOGLESYNDICATION.COM/pagead/js/adsbygoogle.js",
            "https://WWW.Example.COM/article",
            "script",
        ),
    ];

    for (url, doc, kind) in blocked_cases {
        let decision = engine.check_canonical_subresource(url, doc, kind, "GET");
        assert!(
            decision.is_blocked(),
            "expected built-in default bundle to block {kind} request {url} on {doc}"
        );
    }

    let allowed_cases = [
        (
            "https://en.wikipedia.org/static/images/icons/wikipedia.png",
            "https://en.wikipedia.org/wiki/Rust",
            "image",
        ),
        (
            "https://github.githubassets.com/assets/app.js",
            "https://github.com/rust-lang/rust",
            "script",
        ),
        (
            "https://www.youtube.com/s/desktop/player.js",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "script",
        ),
    ];

    for (url, doc, kind) in allowed_cases {
        let decision = engine.check_canonical_subresource(url, doc, kind, "GET");
        assert!(
            !decision.is_blocked(),
            "expected built-in default bundle to allow legitimate {kind} request {url} on {doc}"
        );
    }

    // Verify cosmetic CSS generation works on real ad-heavy domains and generic ad classes/IDs.
    let yt_cosmetic = engine.cosmetic_stylesheet_for_url("https://www.youtube.com/watch?v=123");
    assert!(
        !yt_cosmetic.css.is_empty(),
        "expected domain-specific cosmetic rules for youtube.com"
    );
    let generic_css = engine
        .hidden_class_id_css(
            "https://www.example.com/article",
            &["ad-banner".to_owned(), "Ad-Container".to_owned()],
            &["Ad-Container".to_owned(), "ADbox".to_owned()],
        )
        .expect("expected generic cosmetic CSS for EasyList ad classes/IDs");
    assert!(generic_css.contains("{display:none!important;}"));
}
