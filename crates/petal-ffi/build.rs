//! Build script compiling the single `#[cxx::bridge(namespace = "petal::ffi")]`
//! and the local C++20 `PetalHostBridge` host library via `cxx-build`.
//!
//! Under Chromium GN builds (`chromium/src/BUILD.gn`), this `build.rs` is bypassed
//! in favor of `rust_static_library("petal_ffi")` with `cxx_bindings`.

fn main() {
    let mut build = cxx_build::bridge("src/bridge.rs");
    build
        .file("cpp/petal_host_bridge.cc")
        .include("cpp")
        .include("../../chromium/src/include");

    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "msvc" {
        build.flag("/std:c++20").flag("/EHsc");
    } else {
        build.flag_if_supported("-std=c++20");
    }

    build.compile("petal_ffi_host");

    println!("cargo:rerun-if-changed=src/bridge.rs");
    println!("cargo:rerun-if-changed=cpp/petal_host_bridge.h");
    println!("cargo:rerun-if-changed=cpp/petal_host_bridge.cc");
    println!("cargo:rerun-if-changed=../../chromium/src/include/petal_content_abi.h");
}
