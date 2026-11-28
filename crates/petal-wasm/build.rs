//! Embeds an optional build-owned Wasm/AOT pair in the native artifact.
use std::{env, fs, io, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rustc-check-cfg=cfg(petal_bundled_aot)");
    if env::var_os("CARGO_FEATURE_WAMR_NATIVE").is_none() {
        return Ok(());
    }

    println!("cargo:rerun-if-env-changed=PETAL_BUNDLED_WASM");
    println!("cargo:rerun-if-env-changed=PETAL_BUNDLED_AOT");
    let out = PathBuf::from(env::var("OUT_DIR")?);
    let pair = match (
        env::var_os("PETAL_BUNDLED_WASM"),
        env::var_os("PETAL_BUNDLED_AOT"),
    ) {
        (None, None) => "None",
        (Some(wasm), Some(aot)) => {
            println!("cargo:rustc-cfg=petal_bundled_aot");
            for (source, name, magic) in [
                (wasm, "bundled.wasm", b"\0asm"),
                (aot, "bundled.aot", b"\0aot"),
            ] {
                let source = fs::canonicalize(source)?;
                println!("cargo:rerun-if-changed={}", source.display());
                let bytes = fs::read(source)?;
                if !bytes.starts_with(magic) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid {name} header"),
                    )
                    .into());
                }
                fs::write(out.join(name), bytes)?;
            }
            "Some((include_bytes!(\"bundled.wasm\"), include_bytes!(\"bundled.aot\")))"
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "set both bundled Wasm and AOT paths",
            )
            .into());
        }
    };
    fs::write(out.join("bundled_aot.rs"), pair)?;
    Ok(())
}
