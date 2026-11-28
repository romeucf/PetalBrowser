//! Offline compiler turning `EasyList`/`EasyPrivacy` and hosts text files into
//! `Ed25519`-signed `adblock-rust` 0.13.x `FlatBuffers` `.dat` + `.sig` bundles.

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use petal_adblock::{
    AdblockEngine, AdblockError, CompileOptions, CompileRuleTypes, FilterListInput, SigningKey,
    VerifyingKey, compile_and_sign, encode_hex, generate_signing_key, parse_signing_key_bytes,
    parse_verifying_key_bytes, write_signed_bundle,
};

struct CliArgs {
    inputs: Vec<PathBuf>,
    hosts: Vec<PathBuf>,
    output_dat: Option<PathBuf>,
    output_sig: Option<PathBuf>,
    signing_key: Option<PathBuf>,
    signing_key_hex: Option<String>,
    generate_key: Option<PathBuf>,
    write_public_key: Option<PathBuf>,
    network_only: bool,
    verify_dat: Option<PathBuf>,
    verify_sig: Option<PathBuf>,
    public_key: Option<String>,
    help: bool,
}

fn usage() -> &'static str {
    "petal-adblock-compile — Offline EasyList/EasyPrivacy FlatBuffers + Ed25519 bundle compiler

USAGE:
  petal-adblock-compile --generate-key <secret.key> [--write-public-key <public.pub>]
  petal-adblock-compile --input <easylist.txt> [--input <easyprivacy.txt>] [--hosts <hosts.txt>]
                        --output-dat <bundle.dat> [--output-sig <bundle.dat.sig>]
                        (--signing-key <secret.key> | --signing-key-hex <64-hex>)
                        [--write-public-key <public.pub>] [--network-only]
  petal-adblock-compile --verify <bundle.dat> [--sig <bundle.dat.sig>]
                        --public-key <public.pub-or-64-hex>"
}

fn next_value(args: &mut env::Args, flag: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_args() -> Result<CliArgs, String> {
    let mut parsed = CliArgs {
        inputs: Vec::new(),
        hosts: Vec::new(),
        output_dat: None,
        output_sig: None,
        signing_key: None,
        signing_key_hex: None,
        generate_key: None,
        write_public_key: None,
        network_only: false,
        verify_dat: None,
        verify_sig: None,
        public_key: None,
        help: false,
    };

    let mut args = env::args();
    let _exe = args.next();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => parsed.help = true,
            "--input" => parsed
                .inputs
                .push(PathBuf::from(next_value(&mut args, "--input")?)),
            "--hosts" => parsed
                .hosts
                .push(PathBuf::from(next_value(&mut args, "--hosts")?)),
            "--output-dat" => {
                parsed.output_dat = Some(PathBuf::from(next_value(&mut args, "--output-dat")?));
            }
            "--output-sig" => {
                parsed.output_sig = Some(PathBuf::from(next_value(&mut args, "--output-sig")?));
            }
            "--signing-key" => {
                parsed.signing_key = Some(PathBuf::from(next_value(&mut args, "--signing-key")?));
            }
            "--signing-key-hex" => {
                parsed.signing_key_hex = Some(next_value(&mut args, "--signing-key-hex")?);
            }
            "--generate-key" => {
                parsed.generate_key = Some(PathBuf::from(next_value(&mut args, "--generate-key")?));
            }
            "--write-public-key" => {
                parsed.write_public_key =
                    Some(PathBuf::from(next_value(&mut args, "--write-public-key")?));
            }
            "--network-only" => parsed.network_only = true,
            "--verify" => {
                parsed.verify_dat = Some(PathBuf::from(next_value(&mut args, "--verify")?));
            }
            "--sig" => {
                parsed.verify_sig = Some(PathBuf::from(next_value(&mut args, "--sig")?));
            }
            "--public-key" => {
                parsed.public_key = Some(next_value(&mut args, "--public-key")?);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    Ok(parsed)
}

fn default_sig_path(dat_path: &Path) -> PathBuf {
    let mut os = dat_path.as_os_str().to_os_string();
    os.push(".sig");
    PathBuf::from(os)
}

fn load_signing_key(args: &CliArgs) -> Result<SigningKey, AdblockError> {
    if let Some(hex) = &args.signing_key_hex {
        return parse_signing_key_bytes(hex.as_bytes());
    }
    if let Some(path) = &args.signing_key {
        let raw = fs::read(path)
            .map_err(|err| AdblockError::Io(format!("read {}: {err}", path.display())))?;
        return parse_signing_key_bytes(&raw);
    }
    Err(AdblockError::InvalidKey(
        "either --signing-key or --signing-key-hex is required".to_owned(),
    ))
}

fn load_verifying_key(spec: &str) -> Result<VerifyingKey, AdblockError> {
    let as_path = PathBuf::from(spec);
    if as_path.is_file() {
        let raw = fs::read(&as_path)
            .map_err(|err| AdblockError::Io(format!("read {}: {err}", as_path.display())))?;
        return parse_verifying_key_bytes(&raw);
    }
    parse_verifying_key_bytes(spec.as_bytes())
}

fn write_parent_dirs(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|err| format!("create_dir_all {}: {err}", parent.display()))?;
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    if args.help {
        println!("{}", usage());
        return Ok(());
    }

    if let Some(secret_path) = &args.generate_key {
        let signing_key = generate_signing_key().map_err(|err| err.to_string())?;
        write_parent_dirs(secret_path)?;
        fs::write(
            secret_path,
            format!("{}\n", encode_hex(&signing_key.to_bytes())),
        )
        .map_err(|err| format!("write {}: {err}", secret_path.display()))?;

        let pub_hex = encode_hex(&signing_key.verifying_key().to_bytes());
        if let Some(pub_path) = &args.write_public_key {
            write_parent_dirs(pub_path)?;
            fs::write(pub_path, format!("{pub_hex}\n"))
                .map_err(|err| format!("write {}: {err}", pub_path.display()))?;
        }
        println!(
            "generated Ed25519 keypair | secret={} | public={pub_hex}",
            secret_path.display()
        );
        return Ok(());
    }

    if let Some(dat_path) = &args.verify_dat {
        let sig_path = args
            .verify_sig
            .clone()
            .unwrap_or_else(|| default_sig_path(dat_path));
        let pub_spec = args
            .public_key
            .as_deref()
            .ok_or_else(|| "--public-key is required with --verify".to_owned())?;
        let verifying_key = load_verifying_key(pub_spec).map_err(|err| err.to_string())?;
        let engine = AdblockEngine::from_verified_files(dat_path, &sig_path, &verifying_key)
            .map_err(|err| err.to_string())?;
        println!(
            "verified Ed25519 bundle | dat={} ({} bytes) | sig={} | within_mmap_budget={}",
            dat_path.display(),
            engine.dat_bytes_len(),
            sig_path.display(),
            engine.within_mmap_budget()
        );
        return Ok(());
    }

    let output_dat = args
        .output_dat
        .clone()
        .ok_or_else(|| "--output-dat is required (or pass --help)".to_owned())?;
    let output_sig = args
        .output_sig
        .clone()
        .unwrap_or_else(|| default_sig_path(&output_dat));
    let signing_key = load_signing_key(&args).map_err(|err| err.to_string())?;

    let mut list_inputs = Vec::with_capacity(args.inputs.len() + args.hosts.len());
    for path in &args.inputs {
        let text =
            fs::read_to_string(path).map_err(|err| format!("read {}: {err}", path.display()))?;
        list_inputs.push(FilterListInput::standard(text));
    }
    for path in &args.hosts {
        let text =
            fs::read_to_string(path).map_err(|err| format!("read {}: {err}", path.display()))?;
        list_inputs.push(FilterListInput::hosts(text));
    }

    let compile_opts = CompileOptions {
        rule_types: if args.network_only {
            CompileRuleTypes::NetworkOnly
        } else {
            CompileRuleTypes::All
        },
        debug: false,
    };

    let bundle =
        compile_and_sign(list_inputs, compile_opts, &signing_key).map_err(|err| err.to_string())?;
    write_signed_bundle(&output_dat, &output_sig, &bundle).map_err(|err| err.to_string())?;

    let pub_hex = encode_hex(&bundle.verifying_key_bytes);
    if let Some(pub_path) = &args.write_public_key {
        write_parent_dirs(pub_path)?;
        fs::write(pub_path, format!("{pub_hex}\n"))
            .map_err(|err| format!("write {}: {err}", pub_path.display()))?;
    }

    println!(
        "compiled & signed | lists={} | lines={} | dat={} ({} bytes) | sig={} ({} bytes) | public={pub_hex}",
        bundle.list_count,
        bundle.input_line_count,
        output_dat.display(),
        bundle.dat_bytes.len(),
        output_sig.display(),
        bundle.sig_bytes.len(),
    );
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("petal-adblock-compile error: {err}");
            ExitCode::FAILURE
        }
    }
}
