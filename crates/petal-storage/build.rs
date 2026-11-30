//! Bind rusqlite's generic sqlite3 import name to the Windows SDK import library.
//! The import descriptors in that library resolve to the system winsqlite3.dll.
use std::{env, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS")? != "windows"
        || env::var("CARGO_CFG_TARGET_ENV")? != "msvc"
        || env::var_os("CARGO_FEATURE_SQLITE_BUNDLED").is_some()
    {
        return Ok(());
    }
    let target = env::var("TARGET")?;
    let linker = cc::windows_registry::find_tool(&target, "link.exe");
    let dirs = linker
        .as_ref()
        .and_then(|tool| {
            tool.get_envs()
                .find(|(k, _)| k.eq_ignore_ascii_case("LIB"))
                .map(|(_, v)| v.to_owned())
        })
        .or_else(|| env::var_os("LIB"))
        .ok_or("Windows SDK library search path is unavailable")?;
    let sdk = env::split_paths(&dirs)
        .map(|p| p.join("winsqlite3.lib"))
        .find(|p| p.is_file())
        .ok_or("Windows SDK winsqlite3.lib is unavailable")?;
    println!("cargo:rerun-if-changed={}", sdk.display());
    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or("missing Cargo output directory")?);
    fs::copy(sdk, out.join("sqlite3.lib"))?;
    println!("cargo:rustc-link-search=native={}", out.display());
    Ok(())
}
