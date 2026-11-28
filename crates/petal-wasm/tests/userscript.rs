//! Exercises Chrome match patterns and browser activation policy.
use petal_wasm::{Activation, MatchPattern, PatternError, RunMode, UserscriptRules};
use url::Url;

#[test]
fn matches_scheme_host_port_path_and_query() {
    for (pattern, url, expected) in [
        (
            "*://*.example.com/asset/*",
            "http://example.com/asset/a#fragment",
            true,
        ),
        (
            "*://*.example.com/asset/*",
            "https://a.b.example.com/asset/a",
            true,
        ),
        (
            "*://*.example.com/asset/*",
            "https://example.com/asset",
            true,
        ),
        (
            "*://*.example.com/asset/*",
            "https://badexample.com/asset/a",
            false,
        ),
        (
            "*://*.example.com/asset/*",
            "https://example.com.bad.test/asset/a",
            false,
        ),
        (
            "*://*.example.com/asset/*",
            "ftp://example.com/asset/a",
            false,
        ),
        ("https://example.com/*", "https://www.example.com/", false),
        (
            "https://EXAMPLE.com:443/a",
            "https://example.com/a#ref",
            true,
        ),
        (
            "https://example.com:443/a",
            "https://example.com:8443/a",
            false,
        ),
        ("https://example.com/a", "https://example.com:8443/a", true),
        ("https://[::1]:*/a", "https://[::1]:8000/a", true),
        ("http://127.0.0.1:8000/*", "http://127.0.0.1:8001/", false),
        (
            "https://bücher.example/*",
            "https://xn--bcher-kva.example/",
            true,
        ),
        (
            "https://example.com/a?b=*x",
            "https://example.com/a?b=y/x#z",
            true,
        ),
        ("https://example.com/a?b", "https://example.com/acb", false),
        ("https://example.com/a", "https://example.com/a?", false),
        (
            "https://example.com/*a*b*c",
            "https://example.com/1a2b3c",
            true,
        ),
        ("https://example.com/a*a", "https://example.com/a", false),
        ("https://example.com/**", "https://example.com/", true),
        ("https://example.com/*%2F", "https://example.com/a%2F", true),
        ("https://example.com/*%2F", "https://example.com/a/", false),
        (
            "https://example.com/*",
            "https://example.com.evil.test/?https://example.com/",
            false,
        ),
        (
            "https://example.com/*",
            "https://example.com@evil.test/",
            false,
        ),
        ("file:///work/*", "file://localhost/work/test.js", true),
        ("file:///work/*", "https://localhost/work/test.js", false),
        ("file://foo*", "file:///foo.txt", true),
        ("https://example.com./a", "https://example.com/a", true),
        ("https://*.example.com/a", "https://a.example.com./a", true),
        (
            "https://example.com/café",
            "https://example.com/caf%C3%A9",
            true,
        ),
        ("https://example.com/%41", "https://example.com/A", true),
        ("https://example.com/%5F/*", "https://example.com/_", true),
        ("https://example.com/%2A", "https://example.com/a", false),
        ("https://example.com/%E1", "https://example.com/%E1", true),
    ] {
        let compiled = MatchPattern::parse(pattern, RunMode::Automatic).unwrap();
        assert_eq!(
            compiled.matches(&Url::parse(url).unwrap()),
            expected,
            "{pattern} vs {url}"
        );
    }
}

#[test]
fn rejects_invalid_rules() {
    for pattern in [
        "https://example.com",
        "https:///work",
        "hello://example.com/*",
        "https://foo*.example.com/*",
        "https://foo.*.example.com/*",
        "https://*.//*",
        "https://user@example.com/*",
        "*://example.com:443/*",
        "https://example.com:65536/*",
        "https://example.com:/*",
        "https://[::1/*",
    ] {
        assert!(
            matches!(
                MatchPattern::parse(pattern, RunMode::Automatic),
                Err(PatternError::InvalidPattern)
            ),
            "{pattern}"
        );
    }
}

#[test]
fn exclusions_override_every_include_and_empty_scope_denies() {
    let includes = ["https://example.com/*", "https://example.com/private/*"];
    let excludes = ["https://example.com/private/*"];
    let rules = UserscriptRules::compile(RunMode::Automatic, includes, excludes).unwrap();
    let public = Url::parse("https://example.com/public").unwrap();
    let private = Url::parse("https://example.com/private").unwrap();
    assert!(rules.allows(&public, Activation::Navigation));
    assert!(!rules.allows(&private, Activation::Navigation));
    let empty = UserscriptRules::compile(RunMode::Automatic, [], []).unwrap();
    assert!(!empty.allows(&public, Activation::ActiveTabGranted));
}

#[test]
fn all_urls_requires_explicit_override_and_verified_grant() {
    assert!(matches!(
        UserscriptRules::compile(RunMode::Automatic, ["<all_urls>"], []),
        Err(PatternError::AllUrlsRequiresClickToRun)
    ));
    assert!(matches!(
        UserscriptRules::compile(
            RunMode::Automatic,
            ["https://example.com/*"],
            ["<all_urls>"]
        ),
        Err(PatternError::AllUrlsRequiresClickToRun)
    ));
    let url = Url::parse("https://example.com/").unwrap();
    let rules = UserscriptRules::compile(RunMode::ClickToRun, ["<all_urls>"], []).unwrap();
    assert!(!rules.allows(&url, Activation::Navigation));
    assert!(rules.allows(&url, Activation::ActiveTabGranted));
    let browser_ui = Url::parse("chrome://settings/").unwrap();
    assert!(!rules.allows(&browser_ui, Activation::ActiveTabGranted));
    let excluded =
        UserscriptRules::compile(RunMode::ClickToRun, ["<all_urls>"], ["<all_urls>"]).unwrap();
    assert!(!excluded.allows(&url, Activation::ActiveTabGranted));
}
