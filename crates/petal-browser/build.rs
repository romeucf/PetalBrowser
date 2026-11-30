//! Link the Windows icon and configure release debug metadata.

use std::path::Path;
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        let resource = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/windows/petal.res");
        println!("cargo:rerun-if-changed={}", resource.display());
        println!(
            "cargo:rustc-link-arg-bin=petal-browser={}",
            resource.display()
        );
    }
    if std::env::var("PROFILE").as_deref() == Ok("release")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=petal-browser=/DEBUG:NONE");
    }
}
