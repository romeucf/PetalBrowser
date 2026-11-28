//! Privacy-preserving local anti-phishing `SHA-256` 32-bit prefix table (`Safe Browsing v4`
//! canonicalization and Golomb-`Rice` delta encoding over read-only byte slices / `mmap`).
//!
//! Zero plaintext `URL`s ever leave the browser during local prefix checks.

use std::fmt;
use std::fmt::Write as _;

use super::sha256::sha256_prefix_u32;

/// Four-byte magic prefix identifying a Petal `LocalPrefixDb` binary (`"PPDB"`).
pub const LOCAL_PREFIX_DB_MAGIC: [u8; 4] = *b"PPDB";

/// Binary format version for [`LocalPrefixDb`].
pub const LOCAL_PREFIX_DB_VERSION: u16 = 1;

/// Number of sorted 32-bit prefixes grouped into each `Rice`-encoded delta block.
pub const PREFIX_BLOCK_SIZE: usize = 256;

/// Base-2 logarithm of [`PREFIX_BLOCK_SIZE`].
pub const PREFIX_BLOCK_SIZE_LOG2: u8 = 8;

const HEADER_BYTES: usize = 20;
const BLOCK_DIR_ENTRY_BYTES: usize = 8;

/// Errors returned when validating or decoding a [`LocalPrefixDb`] byte image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AntiPhishingError {
    /// Binary header magic, version, or table bounds were invalid.
    InvalidHeader(String),
    /// Encoded `Rice` block payload was truncated or malformed.
    CorruptBlockData(String),
}

impl fmt::Display for AntiPhishingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHeader(msg) => write!(f, "invalid LocalPrefixDb header: {msg}"),
            Self::CorruptBlockData(msg) => write!(f, "corrupt LocalPrefixDb block data: {msg}"),
        }
    }
}

impl std::error::Error for AntiPhishingError {}

/// Outcome of checking a `URL` locally against [`LocalPrefixDb`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlSafetyVerdict {
    /// None of the canonical host/path `SHA-256` prefixes matched locally.
    Clean,
    /// A 32-bit `SHA-256` prefix matched locally (hash-prefix hit only; zero plaintext sent).
    PrefixMatch {
        /// Matched 32-bit big-endian `SHA-256` prefix.
        prefix: u32,
        /// Canonical host/path expression that hashed to `prefix`.
        matched_expression: String,
    },
}

/// Canonicalized `URL` components following `Safe Browsing v4` normalization semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalUrl {
    /// Normalized lowercase host with collapsed/trimmed dots.
    pub host: String,
    /// Normalized path starting with `'/'` and collapsed dot/slash segments.
    pub path: String,
    /// Optional raw query string (without leading `'?'`).
    pub query: Option<String>,
}

/// Canonicalizes a raw `URL` according to `Safe Browsing v4` rules.
///
/// Returns `None` for empty or non-network inputs without a host.
pub fn canonicalize_url(raw_url: &str) -> Option<CanonicalUrl> {
    // 1. Strip ASCII tabs, CR, and LF anywhere in the input.
    let mut cleaned = String::with_capacity(raw_url.len());
    for ch in raw_url.trim().chars() {
        if !matches!(ch, '\t' | '\r' | '\n') {
            cleaned.push(ch);
        }
    }
    if cleaned.is_empty() {
        return None;
    }

    // 2. Strip fragment (#...).
    let without_fragment = cleaned
        .split_once('#')
        .map_or(cleaned.as_str(), |(head, _)| head);

    // 3. Extract scheme if present, otherwise assume http-style authority.
    let after_scheme = match parse_scheme_or_reject(without_fragment)? {
        ParsedScheme::Present(_scheme, rest) => rest,
        ParsedScheme::Absent => without_fragment,
    };

    // 4. Separate authority from path+query.
    let (authority, path_and_query) = match after_scheme.find(['/', '?']) {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, "/"),
    };

    // Strip userinfo@ and :port (supporting bracketed IPv6).
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let raw_host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split_once(']').map_or(host_port, |(ipv6, _)| ipv6)
    } else if let Some((h, port)) = host_port.rsplit_once(':') {
        if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            h
        } else {
            host_port
        }
    } else {
        host_port
    };

    let unescaped_host = repeated_percent_unescape(raw_host);
    let host = normalize_host(&unescaped_host);
    if host.is_empty() {
        return None;
    }

    let (raw_path, raw_query) = match path_and_query.split_once('?') {
        Some((p, q)) => (if p.is_empty() { "/" } else { p }, Some(q)),
        None => (path_and_query, None),
    };

    let unescaped_path = repeated_percent_unescape(raw_path);
    let normalized_path = normalize_path(&unescaped_path);
    let encoded_path = percent_encode_safe_browsing(&normalized_path);
    let encoded_query = raw_query.map(|q| {
        let u = repeated_percent_unescape(q);
        percent_encode_safe_browsing(&u)
    });

    Some(CanonicalUrl {
        host,
        path: encoded_path,
        query: encoded_query,
    })
}

enum ParsedScheme<'a> {
    Present(&'a str, &'a str),
    Absent,
}

fn parse_scheme_or_reject(input: &str) -> Option<ParsedScheme<'_>> {
    if let Some((scheme, rest)) = input.split_once("://") {
        let lower = scheme.to_ascii_lowercase();
        if matches!(lower.as_str(), "http" | "https" | "ws" | "wss" | "ftp") {
            Some(ParsedScheme::Present(scheme, rest))
        } else {
            None
        }
    } else {
        Some(ParsedScheme::Absent)
    }
}

fn repeated_percent_unescape(input: &str) -> String {
    let mut current = input.as_bytes().to_vec();
    for _ in 0..8 {
        let mut next = Vec::with_capacity(current.len());
        let mut changed = false;
        let mut i = 0;
        while i < current.len() {
            if current[i] == b'%'
                && i + 2 < current.len()
                && let (Some(hi), Some(lo)) =
                    (hex_nibble(current[i + 1]), hex_nibble(current[i + 2]))
            {
                next.push((hi << 4) | lo);
                i += 3;
                changed = true;
                continue;
            }
            next.push(current[i]);
            i += 1;
        }
        current = next;
        if !changed {
            break;
        }
    }
    String::from_utf8_lossy(&current).into_owned()
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim_matches('.').to_ascii_lowercase();
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_dot = false;
    for ch in trimmed.chars() {
        if ch == '.' {
            if !prev_dot {
                out.push('.');
            }
            prev_dot = true;
        } else {
            out.push(ch);
            prev_dot = false;
        }
    }
    out
}

fn normalize_path(raw: &str) -> String {
    let trailing_slash = raw.ends_with('/') || raw == "/";
    let mut segments: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                let _ = segments.pop();
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        return "/".to_owned();
    }
    let mut out = String::from("/");
    out.push_str(&segments.join("/"));
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

fn percent_encode_safe_browsing(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b <= 32 || b >= 127 || b == b'#' || b == b'%' {
            let _ = write!(out, "%{b:02X}");
        } else {
            out.push(char::from(b));
        }
    }
    out
}

fn is_ip_literal(host: &str) -> bool {
    host.contains(':')
        || (!host.is_empty() && host.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

fn host_suffixes(host: &str) -> Vec<String> {
    let mut suffixes = vec![host.to_owned()];
    if is_ip_literal(host) {
        return suffixes;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() <= 2 {
        return suffixes;
    }
    let start = labels.len().saturating_sub(5);
    for idx in start..labels.len() - 1 {
        let candidate = labels[idx..].join(".");
        if candidate != host && !suffixes.contains(&candidate) {
            suffixes.push(candidate);
        }
    }
    suffixes
}

fn path_prefixes(path: &str, query: Option<&str>) -> Vec<String> {
    let mut prefixes = Vec::with_capacity(6);
    if let Some(q) = query {
        prefixes.push(format!("{path}?{q}"));
    }
    if !prefixes.iter().any(|p| p == path) {
        prefixes.push(path.to_owned());
    }
    if !prefixes.iter().any(|p| p == "/") {
        prefixes.push("/".to_owned());
    }
    let mut slash_count = 0_usize;
    for (idx, ch) in path.char_indices() {
        if ch == '/' && idx > 0 {
            let slice = &path[..=idx];
            if !prefixes.iter().any(|p| p == slice) {
                prefixes.push(slice.to_owned());
            }
            slash_count += 1;
            if slash_count >= 3 || prefixes.len() >= 6 {
                break;
            }
        }
    }
    prefixes
}

/// Expands `raw_url` into canonical `Safe Browsing v4` `host/path` lookup expressions.
pub fn expand_host_path_expressions(raw_url: &str) -> Vec<String> {
    let Some(canon) = canonicalize_url(raw_url) else {
        return Vec::new();
    };
    let hosts = host_suffixes(&canon.host);
    let paths = path_prefixes(&canon.path, canon.query.as_deref());
    let mut out = Vec::with_capacity(hosts.len() * paths.len());
    for h in &hosts {
        for p in &paths {
            out.push(format!("{h}{p}"));
        }
    }
    out
}

/// Computes the 32-bit `SHA-256` prefix of a canonical `host/path` expression.
pub fn expression_prefix_u32(expression: &str) -> u32 {
    sha256_prefix_u32(expression.as_bytes())
}

/// Computes the optimal Golomb-`Rice` parameter `k` for `entry_count` uniform 32-bit prefixes.
const fn optimal_rice_k(entry_count: usize) -> u8 {
    if entry_count == 0 {
        return 16;
    }
    let avg_delta = (1_u64 << 32) / (entry_count as u64);
    let mut k = 0_u8;
    let mut step = 1_u64;
    while k < 31 && step.saturating_mul(2) <= avg_delta {
        step *= 2;
        k += 1;
    }
    k
}

struct BitWriter {
    bytes: Vec<u8>,
    current: u8,
    bit_pos: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            current: 0,
            bit_pos: 0,
        }
    }

    fn write_bit(&mut self, bit: u8) {
        if bit != 0 {
            self.current |= 1_u8 << (7 - self.bit_pos);
        }
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            self.bytes.push(self.current);
            self.current = 0;
            self.bit_pos = 0;
        }
    }

    fn write_bits(&mut self, value: u32, count: u8) {
        for shift in (0..count).rev() {
            let bit = u8::try_from((value >> shift) & 1).unwrap_or(0);
            self.write_bit(bit);
        }
    }

    fn write_rice(&mut self, delta: u32, k: u8) {
        let q = delta >> k;
        for _ in 0..q {
            self.write_bit(1);
        }
        self.write_bit(0);
        if k > 0 {
            let mask = (1_u32 << k) - 1;
            self.write_bits(delta & mask, k);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bit_pos > 0 {
            self.bytes.push(self.current);
        }
        self.bytes
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_idx: usize,
    bit_pos: u8,
}

impl<'a> BitReader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_idx: 0,
            bit_pos: 0,
        }
    }

    fn read_bit(&mut self) -> Option<u8> {
        if self.byte_idx >= self.data.len() {
            return None;
        }
        let bit = (self.data[self.byte_idx] >> (7 - self.bit_pos)) & 1;
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            self.bit_pos = 0;
            self.byte_idx += 1;
        }
        Some(bit)
    }

    fn read_bits(&mut self, count: u8) -> Option<u32> {
        let mut val = 0_u32;
        for _ in 0..count {
            let bit = u32::from(self.read_bit()?);
            val = (val << 1) | bit;
        }
        Some(val)
    }

    fn read_rice(&mut self, k: u8) -> Option<u32> {
        let mut q = 0_u32;
        while self.read_bit()? == 1 {
            q = q.checked_add(1)?;
        }
        let rem = if k > 0 { self.read_bits(k)? } else { 0 };
        (q.checked_shl(u32::from(k)))?.checked_add(rem)
    }
}

/// Compact `Rice`-delta encoded 32-bit `SHA-256` prefix database operable directly over a
/// read-only byte slice or memory-mapped region (`AsRef<[u8]>`).
#[derive(Debug, Clone)]
pub struct LocalPrefixDb<B: AsRef<[u8]> = Vec<u8>> {
    backing: B,
    rice_k: u8,
    entry_count: usize,
    block_count: usize,
    data_offset: usize,
}

impl LocalPrefixDb<Vec<u8>> {
    /// Builds a compact sorted, deduplicated `Rice`-delta encoded [`LocalPrefixDb`] from raw 32-bit
    /// `SHA-256` prefixes.
    pub fn build_from_prefixes(prefixes: &[u32]) -> Self {
        let mut sorted = prefixes.to_vec();
        sorted.sort_unstable();
        sorted.dedup();

        let entry_count = sorted.len();
        let rice_k = optimal_rice_k(entry_count);
        let block_count = if entry_count == 0 {
            0
        } else {
            entry_count.div_ceil(PREFIX_BLOCK_SIZE)
        };
        let data_offset = HEADER_BYTES + block_count * BLOCK_DIR_ENTRY_BYTES;

        let mut dir_bytes = Vec::with_capacity(block_count * BLOCK_DIR_ENTRY_BYTES);
        let mut payload_bytes = Vec::new();

        for chunk in sorted.chunks(PREFIX_BLOCK_SIZE) {
            let first = chunk[0];
            let rel_offset = u32::try_from(payload_bytes.len()).unwrap_or(u32::MAX);
            dir_bytes.extend_from_slice(&first.to_le_bytes());
            dir_bytes.extend_from_slice(&rel_offset.to_le_bytes());

            let mut writer = BitWriter::new();
            let mut prev = first;
            for &val in &chunk[1..] {
                let delta = val - prev;
                writer.write_rice(delta, rice_k);
                prev = val;
            }
            payload_bytes.extend_from_slice(&writer.finish());
        }

        let mut blob = Vec::with_capacity(data_offset + payload_bytes.len());
        blob.extend_from_slice(&LOCAL_PREFIX_DB_MAGIC);
        blob.extend_from_slice(&LOCAL_PREFIX_DB_VERSION.to_le_bytes());
        blob.push(rice_k);
        blob.push(PREFIX_BLOCK_SIZE_LOG2);
        blob.extend_from_slice(&u32::try_from(entry_count).unwrap_or(u32::MAX).to_le_bytes());
        blob.extend_from_slice(&u32::try_from(block_count).unwrap_or(u32::MAX).to_le_bytes());
        blob.extend_from_slice(&u32::try_from(data_offset).unwrap_or(u32::MAX).to_le_bytes());
        blob.extend_from_slice(&dir_bytes);
        blob.extend_from_slice(&payload_bytes);

        Self {
            backing: blob,
            rice_k,
            entry_count,
            block_count,
            data_offset,
        }
    }

    /// Builds a [`LocalPrefixDb`] directly from canonical host/path expression strings.
    pub fn build_from_expressions<I, S>(expressions: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let prefixes: Vec<u32> = expressions
            .into_iter()
            .map(|expr| expression_prefix_u32(expr.as_ref()))
            .collect();
        Self::build_from_prefixes(&prefixes)
    }
}

impl<B: AsRef<[u8]>> LocalPrefixDb<B> {
    /// Wraps an existing read-only byte slice / `mmap` buffer and validates its binary header.
    pub fn from_bytes(backing: B) -> Result<Self, AntiPhishingError> {
        let bytes = backing.as_ref();
        if bytes.len() < HEADER_BYTES {
            return Err(AntiPhishingError::InvalidHeader(format!(
                "expected at least {HEADER_BYTES} bytes, got {}",
                bytes.len()
            )));
        }
        if bytes[0..4] != LOCAL_PREFIX_DB_MAGIC {
            return Err(AntiPhishingError::InvalidHeader(
                "missing PPDB magic".to_owned(),
            ));
        }
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != LOCAL_PREFIX_DB_VERSION {
            return Err(AntiPhishingError::InvalidHeader(format!(
                "unsupported version {version}"
            )));
        }
        let rice_k = bytes[6];
        if rice_k > 31 {
            return Err(AntiPhishingError::InvalidHeader(format!(
                "invalid rice_k {rice_k}"
            )));
        }
        let block_log2 = bytes[7];
        if block_log2 != PREFIX_BLOCK_SIZE_LOG2 {
            return Err(AntiPhishingError::InvalidHeader(format!(
                "unexpected block_size_log2 {block_log2}"
            )));
        }

        let entry_count = usize::try_from(read_u32_le(bytes, 8)).unwrap_or(usize::MAX);
        let block_count = usize::try_from(read_u32_le(bytes, 12)).unwrap_or(usize::MAX);
        let data_offset = usize::try_from(read_u32_le(bytes, 16)).unwrap_or(usize::MAX);

        let expected_blocks = if entry_count == 0 {
            0
        } else {
            entry_count.div_ceil(PREFIX_BLOCK_SIZE)
        };
        if block_count != expected_blocks {
            return Err(AntiPhishingError::InvalidHeader(format!(
                "block_count {block_count} does not match entry_count {entry_count}"
            )));
        }
        let expected_data_offset = HEADER_BYTES + block_count * BLOCK_DIR_ENTRY_BYTES;
        if data_offset != expected_data_offset || data_offset > bytes.len() {
            return Err(AntiPhishingError::InvalidHeader(
                "invalid data_offset or truncated directory".to_owned(),
            ));
        }

        // Verify directory offsets are monotonically non-decreasing and within payload bounds.
        let payload_len = bytes.len() - data_offset;
        let mut prev_rel = 0_usize;
        for b in 0..block_count {
            let rel = usize::try_from(read_u32_le(
                bytes,
                HEADER_BYTES + b * BLOCK_DIR_ENTRY_BYTES + 4,
            ))
            .unwrap_or(usize::MAX);
            if rel < prev_rel || rel > payload_len {
                return Err(AntiPhishingError::CorruptBlockData(format!(
                    "block {b} offset {rel} out of bounds"
                )));
            }
            prev_rel = rel;
        }

        Ok(Self {
            backing,
            rice_k,
            entry_count,
            block_count,
            data_offset,
        })
    }

    /// Returns the underlying serialized bytes (suitable for writing to an `mmap`-backed file).
    pub fn as_bytes(&self) -> &[u8] {
        self.backing.as_ref()
    }

    /// Returns the total byte size of the encoded prefix database.
    pub fn byte_len(&self) -> usize {
        self.backing.as_ref().len()
    }

    /// Returns the number of unique 32-bit prefixes stored in the database.
    pub const fn entry_count(&self) -> usize {
        self.entry_count
    }

    /// Returns the Golomb-`Rice` parameter `k` used for delta encoding.
    pub const fn rice_k(&self) -> u8 {
        self.rice_k
    }

    /// Returns the average encoded bytes per hash prefix.
    pub fn bytes_per_entry(&self) -> f64 {
        if self.entry_count == 0 {
            return 0.0;
        }
        let total = u32::try_from(self.byte_len()).unwrap_or(u32::MAX);
        let entries = u32::try_from(self.entry_count).unwrap_or(u32::MAX);
        f64::from(total) / f64::from(entries)
    }

    /// Extrapolates the byte size for `target_count` uniform prefixes using `self`'s encoded density.
    pub fn extrapolated_bytes_for(&self, target_count: usize) -> usize {
        if self.entry_count == 0 || target_count == 0 {
            return HEADER_BYTES;
        }
        let ratio = self.bytes_per_entry();
        let target_f64 = f64::from(u32::try_from(target_count).unwrap_or(u32::MAX));
        let est = (ratio * target_f64).round();
        usize::try_from(
            u64::try_from(if est.is_sign_negative() {
                0_i64
            } else {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                {
                    est as i64
                }
            })
            .unwrap_or(0),
        )
        .unwrap_or(usize::MAX)
    }

    /// Performs a zero-allocation binary search over the block directory followed by in-block
    /// `Rice`-delta decoding.
    pub fn contains_prefix(&self, target: u32) -> bool {
        if self.block_count == 0 {
            return false;
        }
        let bytes = self.backing.as_ref();

        let mut lo = 0_usize;
        let mut hi = self.block_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let first = Self::block_first_prefix(bytes, mid);
            if first <= target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return false;
        }
        let block_idx = lo - 1;
        let first = Self::block_first_prefix(bytes, block_idx);
        if first == target {
            return true;
        }

        let start_rel = Self::block_rel_offset(bytes, block_idx);
        let end_rel = if block_idx + 1 < self.block_count {
            Self::block_rel_offset(bytes, block_idx + 1)
        } else {
            bytes.len() - self.data_offset
        };
        let entries_in_block = if block_idx + 1 < self.block_count {
            PREFIX_BLOCK_SIZE
        } else {
            let rem = self.entry_count % PREFIX_BLOCK_SIZE;
            if rem == 0 { PREFIX_BLOCK_SIZE } else { rem }
        };

        let block_slice = &bytes[self.data_offset + start_rel..self.data_offset + end_rel];
        let mut reader = BitReader::new(block_slice);
        let mut current = first;
        for _ in 1..entries_in_block {
            let Some(delta) = reader.read_rice(self.rice_k) else {
                return false;
            };
            let Some(next) = current.checked_add(delta) else {
                return false;
            };
            current = next;
            if current == target {
                return true;
            }
            if current > target {
                return false;
            }
        }
        false
    }

    /// Evaluates `raw_url` locally against `Safe Browsing v4` host/path prefix expressions.
    ///
    /// Never transmits plaintext `URL`s or issues network requests.
    pub fn check_url(&self, raw_url: &str) -> UrlSafetyVerdict {
        for expr in expand_host_path_expressions(raw_url) {
            let prefix = expression_prefix_u32(&expr);
            if self.contains_prefix(prefix) {
                return UrlSafetyVerdict::PrefixMatch {
                    prefix,
                    matched_expression: expr,
                };
            }
        }
        UrlSafetyVerdict::Clean
    }

    fn block_first_prefix(bytes: &[u8], block_idx: usize) -> u32 {
        read_u32_le(bytes, HEADER_BYTES + block_idx * BLOCK_DIR_ENTRY_BYTES)
    }

    fn block_rel_offset(bytes: &[u8], block_idx: usize) -> usize {
        usize::try_from(read_u32_le(
            bytes,
            HEADER_BYTES + block_idx * BLOCK_DIR_ENTRY_BYTES + 4,
        ))
        .unwrap_or(0)
    }
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_and_expands_safe_browsing_v4_expressions() {
        let canon = canonicalize_url("HTTP://Phish.Evil.COM./a/../login/./index.html?user=1#frag")
            .expect("valid canonical url");
        assert_eq!(canon.host, "phish.evil.com");
        assert_eq!(canon.path, "/login/index.html");
        assert_eq!(canon.query.as_deref(), Some("user=1"));

        let exprs = expand_host_path_expressions("https://sub.phish.evil.com/a/b/c.html?x=1");
        assert!(exprs.contains(&"sub.phish.evil.com/a/b/c.html?x=1".to_owned()));
        assert!(exprs.contains(&"phish.evil.com/".to_owned()));
        assert!(exprs.contains(&"evil.com/a/".to_owned()));
    }

    #[test]
    fn rice_delta_round_trip_and_readonly_slice_lookup() {
        let db = LocalPrefixDb::build_from_expressions([
            "phish.example.invalid/login/",
            "malware.test.invalid/dropper.exe",
        ]);
        let readonly_view = LocalPrefixDb::from_bytes(db.as_bytes()).expect("valid readonly db");

        assert!(matches!(
            readonly_view.check_url("https://sub.phish.example.invalid/login/auth?next=1"),
            UrlSafetyVerdict::PrefixMatch { .. }
        ));
        assert_eq!(
            readonly_view.check_url("https://clean.example.org/home"),
            UrlSafetyVerdict::Clean
        );
    }
}
