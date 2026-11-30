//! Accelerated reload, navigation and discard soak. Storage runs the same workload with `SQLite`.

#[path = "support/soak.rs"]
mod soak;

#[test]
fn soak_leak_repro() {
    let samples = soak::run(|_, _| {}, |_| {});
    soak::assert_bounded_events(samples);
}
