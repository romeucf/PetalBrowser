//! Measures compiled userscript rule evaluation without URL parsing.
use std::{hint::black_box, time::Instant};

use petal_wasm::{Activation, RunMode, UserscriptRules};
use url::Url;

fn main() {
    let exact =
        UserscriptRules::compile(RunMode::Automatic, ["https://example.com/account"], []).unwrap();
    let wildcard = UserscriptRules::compile(
        RunMode::Automatic,
        ["*://*.example.com/app/*view*?id=*"],
        ["https://private.example.com/*"],
    )
    .unwrap();
    for (name, rules, url, expected) in [
        ("exact hit", &exact, "https://example.com/account", true),
        (
            "glob hit",
            &wildcard,
            "https://uk.example.com/app/board/view/full?id=42",
            true,
        ),
        (
            "exclusion",
            &wildcard,
            "https://private.example.com/app/board/view/full?id=42",
            false,
        ),
        (
            "host miss",
            &wildcard,
            "https://notexample.com/app/board/view/full?id=42",
            false,
        ),
    ] {
        let url = Url::parse(url).unwrap();
        assert_eq!(rules.allows(&url, Activation::Navigation), expected);
        let samples: u32 = 1_000_000;
        let start = Instant::now();
        for _ in 0..samples {
            black_box(black_box(rules).allows(black_box(&url), Activation::Navigation));
        }
        println!(
            "{name:10} {:6.1} ns/op ({samples} iterations)",
            start.elapsed().as_secs_f64() * 1e9 / f64::from(samples)
        );
    }
}
