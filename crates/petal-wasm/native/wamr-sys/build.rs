//! Builds just the WAMR runtime and generates the bindings required by the SDK.

use std::{
    env,
    error::Error,
    fs, io,
    path::{self, PathBuf},
};

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-env-changed=PETAL_WAMR_SOURCE");
    println!("cargo:rerun-if-env-changed=PETAL_WAMR_INTERPRETER");
    let source = env::var_os("PETAL_WAMR_SOURCE").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "set PETAL_WAMR_SOURCE using native/test-native.ps1",
        )
    })?;
    let source = path::absolute(source)?;
    let fast = match env::var("PETAL_WAMR_INTERPRETER").as_deref() {
        Err(env::VarError::NotPresent) | Ok("fast") => "1",
        Ok("classic") => "0",
        _ => {
            return Err(
                io::Error::new(io::ErrorKind::InvalidInput, "choose classic or fast").into(),
            );
        }
    };
    let target = env::var("CARGO_CFG_TARGET_OS")?;
    let platform = match target.as_str() {
        "windows" => "windows",
        "linux" => "linux",
        "macos" => "darwin",
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("native WAMR is unavailable on {target}"),
            )
            .into());
        }
    };

    let mut config = cmake::Config::new("cmake");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let static_crt = env::var("CARGO_CFG_TARGET_FEATURE")?
            .split(',')
            .any(|feature| feature == "crt-static");
        let runtime = if static_crt {
            "MultiThreaded"
        } else {
            "MultiThreadedDLL"
        };
        config.define("CMAKE_MSVC_RUNTIME_LIBRARY", runtime);
    }
    let dest = config
        .define("PETAL_WAMR_SOURCE", &source)
        .define("WAMR_BUILD_PLATFORM", platform)
        .define("WAMR_BUILD_FAST_INTERP", fast)
        .build();
    println!("cargo:rustc-link-search=native={}/lib", dest.display());
    println!("cargo:rustc-link-lib=static=petal_wamr");
    if target == "windows" {
        println!("cargo:rustc-link-lib=ws2_32");
        println!("cargo:rustc-link-lib=advapi32");
    } else if target == "linux" {
        for library in ["m", "dl", "pthread"] {
            println!("cargo:rustc-link-lib={library}");
        }
    }

    let header = source.join("core/iwasm/include/wasm_export.h");
    let bindings = bindgen::Builder::default()
        .header(header.to_string_lossy())
        .use_core()
        .derive_default(true)
        .allowlist_function("wasm_(runtime|func)_.*")
        .allowlist_type("wasm_valkind_enum")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()?
        .to_string();
    // MSVC binds this constants-only enum as signed; the SDK matches u32.
    let bindings = bindings.replace(
        "pub type wasm_valkind_enum = ::core::ffi::c_int;",
        "pub type wasm_valkind_enum = ::core::ffi::c_uint;",
    );
    fs::write(
        PathBuf::from(env::var("OUT_DIR")?).join("bindings.rs"),
        bindings,
    )?;
    println!("cargo:rerun-if-changed=cmake");
    Ok(())
}
