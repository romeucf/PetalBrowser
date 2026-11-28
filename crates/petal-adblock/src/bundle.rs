//! Offline filter list compilation and `Ed25519` signed `.dat` + `.sig` bundles.
//!
//! Compiles `EasyList`, `EasyPrivacy`, and hosts-format filter text into
//! `adblock-rust` 0.13.x `FlatBuffers` `.dat` artifacts accompanied by an 80-byte
//! `Ed25519` detached signature envelope (`PASG` magic, version, length, signature).

use std::fmt;
use std::fs;
use std::path::Path;

use adblock::Engine;
use adblock::lists::{FilterFormat, FilterSet, ParseOptions, RuleTypes};
use ed25519_dalek::{Signature, Signer};
pub use ed25519_dalek::{SigningKey, VerifyingKey};

/// Four-byte magic prefix identifying a Petal adblock `.sig` envelope (`"PASG"`).
pub const BUNDLE_SIG_MAGIC: [u8; 4] = *b"PASG";

/// Current binary format version for the `.sig` envelope.
pub const BUNDLE_SIG_VERSION: u16 = 1;

/// Exact byte length of a serialized [`SignatureEnvelope`] (4 magic + 2 version + 2 flags + 8 len + 64 `Ed25519` sig).
pub const BUNDLE_SIG_LEN: usize = 80;

/// Byte length of an `Ed25519` public verifying key.
pub const ED25519_PUBLIC_KEY_LEN: usize = 32;

/// Byte length of an `Ed25519` secret signing key seed.
pub const ED25519_SECRET_KEY_LEN: usize = 32;

/// Byte length of a raw `Ed25519` signature.
pub const ED25519_SIGNATURE_LEN: usize = 64;

const SIGNING_DOMAIN_PREFIX: &[u8] = b"petal-adblock-dat-v1\0";

/// Errors produced during filter compilation, `Ed25519` signing/verification, or `.dat` loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdblockError {
    /// Filesystem or OS entropy I/O failure.
    Io(String),
    /// Invalid `Ed25519` key encoding or length.
    InvalidKey(String),
    /// Malformed `.sig` envelope header or length mismatch.
    InvalidSignatureFormat(String),
    /// Cryptographic `Ed25519` signature check failed (tampered `.dat`, `.sig`, or wrong key).
    SignatureVerificationFailed,
    /// `adblock::Engine::deserialize` rejected the `.dat` payload.
    Deserialization(String),
    /// Compilation was invoked without any filter list inputs.
    EmptyInput,
}

impl fmt::Display for AdblockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "adblock I/O error: {msg}"),
            Self::InvalidKey(msg) => write!(f, "invalid Ed25519 key: {msg}"),
            Self::InvalidSignatureFormat(msg) => write!(f, "invalid signature envelope: {msg}"),
            Self::SignatureVerificationFailed => {
                write!(f, "Ed25519 signature verification failed")
            }
            Self::Deserialization(msg) => write!(f, "adblock .dat deserialization failed: {msg}"),
            Self::EmptyInput => write!(f, "no filter list inputs provided"),
        }
    }
}

impl std::error::Error for AdblockError {}

/// Text format of an input filter list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilterListFormat {
    /// Standard Adblock Plus / uBlock Origin / `EasyList` / `EasyPrivacy` syntax.
    #[default]
    Standard,
    /// Hosts-file format (`0.0.0.0 tracker.example` or bare hostname per line).
    Hosts,
}

impl From<FilterListFormat> for FilterFormat {
    fn from(value: FilterListFormat) -> Self {
        match value {
            FilterListFormat::Standard => Self::Standard,
            FilterListFormat::Hosts => Self::Hosts,
        }
    }
}

/// Subset of rule types preserved during compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompileRuleTypes {
    /// Compile both network and cosmetic rules.
    #[default]
    All,
    /// Compile network rules only (smaller `.dat` footprint).
    NetworkOnly,
    /// Compile cosmetic rules only.
    CosmeticOnly,
}

impl From<CompileRuleTypes> for RuleTypes {
    fn from(value: CompileRuleTypes) -> Self {
        match value {
            CompileRuleTypes::All => Self::All,
            CompileRuleTypes::NetworkOnly => Self::NetworkOnly,
            CompileRuleTypes::CosmeticOnly => Self::CosmeticOnly,
        }
    }
}

/// Single filter list text input passed to [`compile_filter_lists`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterListInput {
    /// Raw filter list text contents.
    pub text: String,
    /// Input list format.
    pub format: FilterListFormat,
}

impl FilterListInput {
    /// Creates a standard `EasyList` / `EasyPrivacy` filter list input.
    pub fn standard(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            format: FilterListFormat::Standard,
        }
    }

    /// Creates a hosts-format blocklist input.
    pub fn hosts(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            format: FilterListFormat::Hosts,
        }
    }
}

/// Options controlling offline `.dat` compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompileOptions {
    /// Which rule types to include in the compiled `FlatBuffers` `.dat`.
    pub rule_types: CompileRuleTypes,
    /// Whether to preserve raw filter debug strings inside the compiled `.dat`.
    pub debug: bool,
}

/// Parsed 80-byte `.sig` detached signature envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignatureEnvelope {
    /// Format version (`BUNDLE_SIG_VERSION`).
    pub version: u16,
    /// Exact byte length of the accompanying `.dat` file.
    pub dat_len: u64,
    /// Raw 64-byte `Ed25519` signature over the domain-separated `.dat` payload.
    pub signature_bytes: [u8; ED25519_SIGNATURE_LEN],
}

impl SignatureEnvelope {
    /// Encodes the envelope into its canonical 80-byte representation.
    pub fn to_bytes(&self) -> [u8; BUNDLE_SIG_LEN] {
        let mut out = [0u8; BUNDLE_SIG_LEN];
        out[0..4].copy_from_slice(&BUNDLE_SIG_MAGIC);
        out[4..6].copy_from_slice(&self.version.to_le_bytes());
        // Bytes 6..8 are reserved flags (0).
        out[8..16].copy_from_slice(&self.dat_len.to_le_bytes());
        out[16..80].copy_from_slice(&self.signature_bytes);
        out
    }

    /// Parses and validates the structural header of an 80-byte `.sig` envelope.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, AdblockError> {
        if bytes.len() != BUNDLE_SIG_LEN {
            return Err(AdblockError::InvalidSignatureFormat(format!(
                "expected {BUNDLE_SIG_LEN} bytes, got {}",
                bytes.len()
            )));
        }
        if bytes[0..4] != BUNDLE_SIG_MAGIC {
            return Err(AdblockError::InvalidSignatureFormat(
                "missing PASG magic header".to_owned(),
            ));
        }
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != BUNDLE_SIG_VERSION {
            return Err(AdblockError::InvalidSignatureFormat(format!(
                "unsupported signature version {version}"
            )));
        }
        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        if flags != 0 {
            return Err(AdblockError::InvalidSignatureFormat(format!(
                "non-zero reserved flags {flags:#06x}"
            )));
        }
        let mut len_bytes = [0u8; 8];
        len_bytes.copy_from_slice(&bytes[8..16]);
        let dat_len = u64::from_le_bytes(len_bytes);

        let mut signature_bytes = [0u8; ED25519_SIGNATURE_LEN];
        signature_bytes.copy_from_slice(&bytes[16..80]);

        Ok(Self {
            version,
            dat_len,
            signature_bytes,
        })
    }
}

/// Output of compiling and `Ed25519`-signing one or more filter lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledBundle {
    /// Precompiled `adblock-rust` 0.13.x `FlatBuffers` `.dat` payload.
    pub dat_bytes: Vec<u8>,
    /// Accompanying 80-byte `Ed25519` `.sig` envelope.
    pub sig_bytes: [u8; BUNDLE_SIG_LEN],
    /// 32-byte `Ed25519` public key that verifies `sig_bytes`.
    pub verifying_key_bytes: [u8; ED25519_PUBLIC_KEY_LEN],
    /// Number of input filter lists compiled.
    pub list_count: usize,
    /// Total raw input lines processed across all lists.
    pub input_line_count: usize,
}

/// Builds the domain-separated message signed by `Ed25519`.
pub fn build_signing_message(dat_bytes: &[u8]) -> Vec<u8> {
    let dat_len = u64::try_from(dat_bytes.len()).unwrap_or(u64::MAX);
    let mut msg = Vec::with_capacity(SIGNING_DOMAIN_PREFIX.len() + 8 + dat_bytes.len());
    msg.extend_from_slice(SIGNING_DOMAIN_PREFIX);
    msg.extend_from_slice(&dat_len.to_le_bytes());
    msg.extend_from_slice(dat_bytes);
    msg
}

/// Signs compiled `.dat` bytes with `signing_key`, returning an 80-byte `.sig` envelope.
pub fn sign_dat_bytes(dat_bytes: &[u8], signing_key: &SigningKey) -> [u8; BUNDLE_SIG_LEN] {
    let message = build_signing_message(dat_bytes);
    let signature = signing_key.sign(&message);
    let envelope = SignatureEnvelope {
        version: BUNDLE_SIG_VERSION,
        dat_len: u64::try_from(dat_bytes.len()).unwrap_or(u64::MAX),
        signature_bytes: signature.to_bytes(),
    };
    envelope.to_bytes()
}

/// Strictly verifies a `.dat` payload against its 80-byte `.sig` envelope and `Ed25519` public key.
pub fn verify_dat_signature(
    dat_bytes: &[u8],
    sig_bytes: &[u8],
    verifying_key: &VerifyingKey,
) -> Result<SignatureEnvelope, AdblockError> {
    let envelope = SignatureEnvelope::from_bytes(sig_bytes)?;
    let actual_len = u64::try_from(dat_bytes.len())
        .map_err(|_| AdblockError::InvalidSignatureFormat("dat length overflow".to_owned()))?;
    if envelope.dat_len != actual_len {
        return Err(AdblockError::InvalidSignatureFormat(format!(
            "dat length mismatch: envelope records {}, actual {}",
            envelope.dat_len, actual_len
        )));
    }

    let signature = Signature::from_bytes(&envelope.signature_bytes);
    let message = build_signing_message(dat_bytes);
    verifying_key
        .verify_strict(&message, &signature)
        .map_err(|_| AdblockError::SignatureVerificationFailed)?;

    Ok(envelope)
}

/// Compiles one or more filter lists into serialized `adblock-rust` 0.13.x `.dat` bytes.
///
/// Returns `(dat_bytes, list_count, input_line_count)`.
pub fn compile_filter_lists(
    inputs: Vec<FilterListInput>,
    opts: CompileOptions,
) -> Result<(Vec<u8>, usize, usize), AdblockError> {
    if inputs.is_empty() {
        return Err(AdblockError::EmptyInput);
    }

    let list_count = inputs.len();
    let mut input_line_count = 0usize;
    let mut filter_set = FilterSet::new(opts.debug);

    for input in inputs {
        input_line_count += input.text.lines().count();
        let parse_opts = ParseOptions {
            format: input.format.into(),
            rule_types: opts.rule_types.into(),
            ..ParseOptions::default()
        };
        let _record = filter_set.add_filter_list(input.text, parse_opts);
    }

    let engine = Engine::new_with_filter_set(filter_set);
    let dat_bytes = engine.serialize();
    Ok((dat_bytes, list_count, input_line_count))
}

/// Compiles filter lists into a `.dat` payload and signs it with `signing_key`.
pub fn compile_and_sign(
    inputs: Vec<FilterListInput>,
    opts: CompileOptions,
    signing_key: &SigningKey,
) -> Result<CompiledBundle, AdblockError> {
    let (dat_bytes, list_count, input_line_count) = compile_filter_lists(inputs, opts)?;
    let sig_bytes = sign_dat_bytes(&dat_bytes, signing_key);
    let verifying_key_bytes = signing_key.verifying_key().to_bytes();

    Ok(CompiledBundle {
        dat_bytes,
        sig_bytes,
        verifying_key_bytes,
        list_count,
        input_line_count,
    })
}

/// Writes a compiled `.dat` + `.sig` bundle to disk.
pub fn write_signed_bundle(
    dat_path: &Path,
    sig_path: &Path,
    bundle: &CompiledBundle,
) -> Result<(), AdblockError> {
    if let Some(parent) = dat_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| {
            AdblockError::Io(format!("create_dir_all {}: {err}", parent.display()))
        })?;
    }
    if let Some(parent) = sig_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| {
            AdblockError::Io(format!("create_dir_all {}: {err}", parent.display()))
        })?;
    }
    fs::write(dat_path, &bundle.dat_bytes)
        .map_err(|err| AdblockError::Io(format!("write {}: {err}", dat_path.display())))?;
    fs::write(sig_path, bundle.sig_bytes)
        .map_err(|err| AdblockError::Io(format!("write {}: {err}", sig_path.display())))?;
    Ok(())
}

/// Reads `.dat` and `.sig` files from disk and verifies the `Ed25519` signature before
/// returning the verified `.dat` payload.
pub fn load_and_verify_dat_files(
    dat_path: &Path,
    sig_path: &Path,
    verifying_key: &VerifyingKey,
) -> Result<Vec<u8>, AdblockError> {
    let dat_bytes = fs::read(dat_path)
        .map_err(|err| AdblockError::Io(format!("read {}: {err}", dat_path.display())))?;
    let sig_bytes = fs::read(sig_path)
        .map_err(|err| AdblockError::Io(format!("read {}: {err}", sig_path.display())))?;
    verify_dat_signature(&dat_bytes, &sig_bytes, verifying_key)?;
    Ok(dat_bytes)
}

/// Generates a fresh `Ed25519` signing key using the OS cryptographic RNG (`getrandom`).
pub fn generate_signing_key() -> Result<SigningKey, AdblockError> {
    let mut seed = [0u8; ED25519_SECRET_KEY_LEN];
    getrandom::getrandom(&mut seed)
        .map_err(|err| AdblockError::Io(format!("OS RNG failure: {err}")))?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Encodes a byte slice as lowercase hexadecimal ASCII.
pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

/// Decodes a hexadecimal ASCII string (ignoring surrounding whitespace) into raw bytes.
pub fn decode_hex(input: &str) -> Result<Vec<u8>, AdblockError> {
    let trimmed = input.trim();
    if !trimmed.len().is_multiple_of(2) {
        return Err(AdblockError::InvalidKey(format!(
            "hex string length {} is not even",
            trimmed.len()
        )));
    }
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    let bytes = trimmed.as_bytes();
    for pair in bytes.chunks_exact(2) {
        let hi = decode_nibble(pair[0])?;
        let lo = decode_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

const fn decode_nibble(byte: u8) -> Result<u8, AdblockError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(AdblockError::InvalidKey(String::new())),
    }
}

fn decode_32_byte_key(raw: &[u8], label: &str) -> Result<[u8; 32], AdblockError> {
    if raw.len() == 32 {
        let mut out = [0u8; 32];
        out.copy_from_slice(raw);
        return Ok(out);
    }
    let text = std::str::from_utf8(raw).map_err(|_| {
        AdblockError::InvalidKey(format!(
            "{label} must be 32 raw bytes or 64 UTF-8 hex characters"
        ))
    })?;
    let decoded = decode_hex(text).map_err(|_| {
        AdblockError::InvalidKey(format!(
            "{label} contains non-hex characters or invalid length"
        ))
    })?;
    if decoded.len() != 32 {
        return Err(AdblockError::InvalidKey(format!(
            "expected 32-byte {label}, got {} bytes",
            decoded.len()
        )));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&decoded);
    Ok(out)
}

/// Parses an `Ed25519` secret signing key from either 32 raw bytes or 64 hex chars.
pub fn parse_signing_key_bytes(raw: &[u8]) -> Result<SigningKey, AdblockError> {
    let seed = decode_32_byte_key(raw, "signing key")?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Parses an `Ed25519` public verifying key from either 32 raw bytes or 64 hex chars.
pub fn parse_verifying_key_bytes(raw: &[u8]) -> Result<VerifyingKey, AdblockError> {
    let bytes = decode_32_byte_key(raw, "verifying key")?;
    VerifyingKey::from_bytes(&bytes)
        .map_err(|err| AdblockError::InvalidKey(format!("invalid Ed25519 point: {err}")))
}
