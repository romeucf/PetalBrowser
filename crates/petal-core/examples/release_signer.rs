//! Build-time CLI using the same signing and delta code as the Petal updater.

#![forbid(unsafe_code)]

use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::process::ExitCode;

use petal_core::security::sha256::hex_encode;
use petal_core::{
    SignedDeltaUpdater, SignedUpdateManifest, UpdateManifest, create_delta_patch,
    ed25519_public_key_from_seed, ed25519_sign, ed25519_verify_strict, sha256,
};

const INVENTORY_DOMAIN: &[u8] = b"petal-release-inventory-v1\0";
type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> ExitCode {
    match run(&std::env::args_os().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("release signer: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[OsString]) -> Result<()> {
    let [command, fields @ ..] = args else {
        return Err("expected signer command".into());
    };
    match (command.to_str(), fields) {
        (Some("inventory-sign"), [message]) => {
            let seed = read_seed()?;
            let key = ed25519_public_key_from_seed(&seed);
            let sig = ed25519_sign(&seed, &inventory_message(message)?);
            println!("public_key={}", hex_encode(&key));
            println!("signature={}", hex_encode(&sig));
        }
        (Some("inventory-verify"), [message, key, signature]) => {
            if !ed25519_verify_strict(
                &hex_bytes(key)?,
                &inventory_message(message)?,
                &hex_bytes(signature)?,
            ) {
                return Err("invalid release inventory signature".into());
            }
        }
        (Some("delta-create"), [base, target, patch, version, channel]) => {
            create(base, target, patch, text(version)?, text(channel)?)?;
        }
        (
            Some("delta-verify"),
            [
                base,
                patch,
                version,
                channel,
                base_hash,
                patch_hash,
                target_hash,
                size,
                key,
                signature,
            ],
        ) => {
            let signed = SignedUpdateManifest {
                manifest: UpdateManifest {
                    version: text(version)?.to_owned(),
                    channel: text(channel)?.to_owned(),
                    base_sha256: hex_bytes(base_hash)?,
                    patch_sha256: hex_bytes(patch_hash)?,
                    target_sha256: hex_bytes(target_hash)?,
                    target_size_bytes: text(size)?.parse()?,
                },
                signature: hex_bytes(signature)?,
            };
            SignedDeltaUpdater::new(hex_bytes(key)?).verify_and_apply_in_memory(
                &signed,
                &fs::read(base)?,
                &fs::read(patch)?,
            )?;
        }
        _ => return Err("unknown signer command or invalid argument count".into()),
    }
    Ok(())
}

fn create(
    base: &OsStr,
    target: &OsStr,
    patch_path: &OsStr,
    version: &str,
    channel: &str,
) -> Result<()> {
    let seed = read_seed()?;
    let key = ed25519_public_key_from_seed(&seed);
    let base = fs::read(base)?;
    let target = fs::read(target)?;
    let patch = create_delta_patch(&base, &target);
    let manifest = UpdateManifest {
        version: version.into(),
        channel: channel.into(),
        base_sha256: sha256(&base),
        patch_sha256: sha256(&patch),
        target_sha256: sha256(&target),
        target_size_bytes: u64::try_from(target.len())?,
    };
    let signed = SignedUpdateManifest::sign_with_seed(manifest, &seed);
    let rebuilt =
        SignedDeltaUpdater::new(key).verify_and_apply_in_memory(&signed, &base, &patch)?;
    if rebuilt != target {
        return Err("delta round trip did not reproduce the target".into());
    }
    fs::write(patch_path, patch)?;
    println!("public_key={}", hex_encode(&key));
    println!("signature={}", hex_encode(&signed.signature));
    println!("base_sha256={}", hex_encode(&signed.manifest.base_sha256));
    println!("patch_sha256={}", hex_encode(&signed.manifest.patch_sha256));
    println!(
        "target_sha256={}",
        hex_encode(&signed.manifest.target_sha256)
    );
    println!("target_size_bytes={}", signed.manifest.target_size_bytes);
    Ok(())
}

fn inventory_message(path: &OsStr) -> Result<Vec<u8>> {
    let mut message = INVENTORY_DOMAIN.to_vec();
    fs::File::open(path)?.read_to_end(&mut message)?;
    Ok(message)
}

fn read_seed() -> Result<[u8; 32]> {
    let mut seed = [0; 32];
    let handle = io::stdin();
    let mut input = handle.lock();
    input.read_exact(&mut seed)?;
    if input.read(&mut [0])? != 0 {
        return Err("signing seed must be exactly 32 bytes".into());
    }
    Ok(seed)
}

fn text(value: &OsStr) -> Result<&str> {
    value
        .to_str()
        .ok_or_else(|| "expected UTF-8 signer metadata".into())
}

fn hex_bytes<const N: usize>(value: &OsStr) -> Result<[u8; N]> {
    let hex = text(value)?;
    if hex.len() != N * 2 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid hexadecimal signer metadata".into());
    }
    let mut bytes = [0; N];
    for (index, output) in bytes.iter_mut().enumerate() {
        *output = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16)?;
    }
    Ok(bytes)
}
