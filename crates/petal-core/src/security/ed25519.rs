//! Pure-Rust, zero-dependency `RFC 8032` `Ed25519` key derivation, signing, and strict verification.

use super::sha256::Sha512;

const MASK51: u64 = (1_u64 << 51) - 1;

/// `p = 2^255 - 19` in 5x51-bit limbs.
const P_LIMBS: [u64; 5] = [0x0007_ffff_ffff_ffed, MASK51, MASK51, MASK51, MASK51];

/// Group order `L = 2^252 + 27742317777372353535851937790883648493` in little-endian 32 bytes.
const L_BYTES: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
];

/// Twisted Edwards constant `d = -121665 / 121666 mod p`.
const D_LIMBS: [u64; 5] = [
    0x0003_4dca_1359_78a3,
    0x0001_a828_3b15_6ebd,
    0x0005_e7a2_6001_c029,
    0x0007_39c6_63a0_3cbb,
    0x0005_2036_cee2_b6ff,
];

/// `2 * d mod p`.
const D2_LIMBS: [u64; 5] = [
    0x0006_9b94_26b2_f159,
    0x0003_5050_762a_dd7a,
    0x0003_cf44_c003_8052,
    0x0006_738c_c740_7977,
    0x0002_406d_9dc5_6dff,
];

/// `sqrt(-1) mod p = 2^((p-1)/4) mod p`.
const SQRT_M1_LIMBS: [u64; 5] = [
    0x0006_1b27_4a0e_a0b0,
    0x0000_d5a5_fc8f_189d,
    0x0007_ef5e_9cbd_0c60,
    0x0007_8595_a680_4c9e,
    0x0002_b832_4804_fc1d,
];

/// Standard base point `B.x` in `GF(p)`.
const BASE_X_LIMBS: [u64; 5] = [
    0x0006_2d60_8f25_d51a,
    0x0004_12a4_b4f6_592a,
    0x0007_5b71_71a4_b31d,
    0x0001_ff60_5271_18fe,
    0x0002_1693_6d3c_d6e5,
];

/// Standard base point `B.y = 4/5 mod p` in `GF(p)`.
const BASE_Y_LIMBS: [u64; 5] = [
    0x0006_6666_6666_6658,
    0x0004_cccc_cccc_cccc,
    0x0001_9999_9999_9999,
    0x0003_3333_3333_3333,
    0x0006_6666_6666_6666,
];

#[derive(Clone, Copy)]
struct FieldElement([u64; 5]);

impl FieldElement {
    const ZERO: Self = Self([0; 5]);
    const ONE: Self = Self([1, 0, 0, 0, 0]);

    const fn from_limbs(limbs: [u64; 5]) -> Self {
        Self(limbs)
    }

    fn from_bytes_unmasked(bytes: &[u8; 32]) -> Self {
        let mut words = [0_u64; 4];
        for (idx, word) in words.iter_mut().enumerate() {
            let off = idx * 8;
            *word = u64::from_le_bytes([
                bytes[off],
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
                bytes[off + 5],
                bytes[off + 6],
                bytes[off + 7],
            ]);
        }
        let l0 = words[0] & MASK51;
        let l1 = ((words[0] >> 51) | (words[1] << 13)) & MASK51;
        let l2 = ((words[1] >> 38) | (words[2] << 26)) & MASK51;
        let l3 = ((words[2] >> 25) | (words[3] << 39)) & MASK51;
        let l4 = (words[3] >> 12) & MASK51;
        Self([l0, l1, l2, l3, l4])
    }

    fn reduce_canonical(&self) -> Self {
        let mut h = self.0;
        let mut c = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c;
        c = h[1] >> 51;
        h[1] &= MASK51;
        h[2] += c;
        c = h[2] >> 51;
        h[2] &= MASK51;
        h[3] += c;
        c = h[3] >> 51;
        h[3] &= MASK51;
        h[4] += c;
        c = h[4] >> 51;
        h[4] &= MASK51;
        h[0] += c * 19;

        // Second pass + conditional subtraction of p = 2^255 - 19.
        c = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c;
        c = h[1] >> 51;
        h[1] &= MASK51;
        h[2] += c;
        c = h[2] >> 51;
        h[2] &= MASK51;
        h[3] += c;
        c = h[3] >> 51;
        h[3] &= MASK51;
        h[4] += c;
        c = h[4] >> 51;
        h[4] &= MASK51;
        h[0] += c * 19;

        let mut q = (h[0] + 19) >> 51;
        q = (h[1] + q) >> 51;
        q = (h[2] + q) >> 51;
        q = (h[3] + q) >> 51;
        q = (h[4] + q) >> 51;

        h[0] += 19 * q;
        c = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c;
        c = h[1] >> 51;
        h[1] &= MASK51;
        h[2] += c;
        c = h[2] >> 51;
        h[2] &= MASK51;
        h[3] += c;
        c = h[3] >> 51;
        h[3] &= MASK51;
        h[4] += c;
        h[4] &= MASK51;

        Self(h)
    }

    fn to_bytes(self) -> [u8; 32] {
        let h = self.reduce_canonical().0;
        let w0 = h[0] | (h[1] << 51);
        let w1 = (h[1] >> 13) | (h[2] << 38);
        let w2 = (h[2] >> 26) | (h[3] << 25);
        let w3 = (h[3] >> 39) | (h[4] << 12);
        let mut out = [0_u8; 32];
        out[0..8].copy_from_slice(&w0.to_le_bytes());
        out[8..16].copy_from_slice(&w1.to_le_bytes());
        out[16..24].copy_from_slice(&w2.to_le_bytes());
        out[24..32].copy_from_slice(&w3.to_le_bytes());
        out
    }

    fn add(self, rhs: Self) -> Self {
        Self([
            self.0[0] + rhs.0[0],
            self.0[1] + rhs.0[1],
            self.0[2] + rhs.0[2],
            self.0[3] + rhs.0[3],
            self.0[4] + rhs.0[4],
        ])
        .reduce_canonical()
    }

    fn sub(self, rhs: Self) -> Self {
        let r = rhs.reduce_canonical().0;
        // Add 2 * p to ensure every limb subtraction stays positive.
        Self([
            self.0[0] + 2 * P_LIMBS[0] - r[0],
            self.0[1] + 2 * P_LIMBS[1] - r[1],
            self.0[2] + 2 * P_LIMBS[2] - r[2],
            self.0[3] + 2 * P_LIMBS[3] - r[3],
            self.0[4] + 2 * P_LIMBS[4] - r[4],
        ])
        .reduce_canonical()
    }

    fn neg(self) -> Self {
        Self::ZERO.sub(self)
    }

    fn mul(self, rhs: Self) -> Self {
        let a = self.reduce_canonical().0;
        let b = rhs.reduce_canonical().0;
        let a0 = u128::from(a[0]);
        let a1 = u128::from(a[1]);
        let a2 = u128::from(a[2]);
        let a3 = u128::from(a[3]);
        let a4 = u128::from(a[4]);

        let b0 = u128::from(b[0]);
        let b1 = u128::from(b[1]);
        let b2 = u128::from(b[2]);
        let b3 = u128::from(b[3]);
        let b4 = u128::from(b[4]);

        let b1_19 = b1 * 19;
        let b2_19 = b2 * 19;
        let b3_19 = b3 * 19;
        let b4_19 = b4 * 19;

        let mut t0 = a0 * b0 + a1 * b4_19 + a2 * b3_19 + a3 * b2_19 + a4 * b1_19;
        let mut t1 = a0 * b1 + a1 * b0 + a2 * b4_19 + a3 * b3_19 + a4 * b2_19;
        let mut t2 = a0 * b2 + a1 * b1 + a2 * b0 + a3 * b4_19 + a4 * b3_19;
        let mut t3 = a0 * b3 + a1 * b2 + a2 * b1 + a3 * b0 + a4 * b4_19;
        let mut t4 = a0 * b4 + a1 * b3 + a2 * b2 + a3 * b1 + a4 * b0;

        let mask = u128::from(MASK51);
        t1 += t0 >> 51;
        t0 &= mask;
        t2 += t1 >> 51;
        t1 &= mask;
        t3 += t2 >> 51;
        t2 &= mask;
        t4 += t3 >> 51;
        t3 &= mask;
        t0 += (t4 >> 51) * 19;
        t4 &= mask;
        t1 += t0 >> 51;
        t0 &= mask;

        Self([
            u64::try_from(t0).unwrap_or(0),
            u64::try_from(t1).unwrap_or(0),
            u64::try_from(t2).unwrap_or(0),
            u64::try_from(t3).unwrap_or(0),
            u64::try_from(t4).unwrap_or(0),
        ])
        .reduce_canonical()
    }

    fn square(self) -> Self {
        self.mul(self)
    }

    fn square_n(mut self, count: usize) -> Self {
        for _ in 0..count {
            self = self.square();
        }
        self
    }

    /// Computes `(self^(2^250 - 1), self^11)` via the standard Curve25519 addition chain.
    fn pow250_1(self) -> (Self, Self) {
        let sq = self.square();
        let exp_nine = sq.square_n(2).mul(self);
        let exp_eleven = exp_nine.mul(sq);
        let run_five = exp_eleven.square().mul(exp_nine);
        let run_ten = run_five.square_n(5).mul(run_five);
        let run_twenty = run_ten.square_n(10).mul(run_ten);
        let run_forty = run_twenty.square_n(20).mul(run_twenty);
        let run_fifty = run_forty.square_n(10).mul(run_ten);
        let run_hundred = run_fifty.square_n(50).mul(run_fifty);
        let run_two_hundred = run_hundred.square_n(100).mul(run_hundred);
        let run_two_fifty = run_two_hundred.square_n(50).mul(run_fifty);
        (run_two_fifty, exp_eleven)
    }

    fn pow22523(self) -> Self {
        let (run_two_fifty, _) = self.pow250_1();
        run_two_fifty.square_n(2).mul(self)
    }

    fn invert(self) -> Self {
        let (run_two_fifty, exp_eleven) = self.pow250_1();
        run_two_fifty.square_n(5).mul(exp_eleven)
    }
}

impl PartialEq for FieldElement {
    fn eq(&self, other: &Self) -> bool {
        self.to_bytes() == other.to_bytes()
    }
}

#[derive(Clone, Copy)]
struct ExtendedPoint {
    x: FieldElement,
    y: FieldElement,
    z: FieldElement,
    t: FieldElement,
}

impl ExtendedPoint {
    const IDENTITY: Self = Self {
        x: FieldElement::ZERO,
        y: FieldElement::ONE,
        z: FieldElement::ONE,
        t: FieldElement::ZERO,
    };

    fn base_point() -> Self {
        let x = FieldElement::from_limbs(BASE_X_LIMBS);
        let y = FieldElement::from_limbs(BASE_Y_LIMBS);
        Self {
            x,
            y,
            z: FieldElement::ONE,
            t: x.mul(y),
        }
    }

    fn add(self, rhs: Self) -> Self {
        let diff_prod = self.y.sub(self.x).mul(rhs.y.sub(rhs.x));
        let sum_prod = self.y.add(self.x).mul(rhs.y.add(rhs.x));
        let t_scaled = self.t.mul(FieldElement::from_limbs(D2_LIMBS)).mul(rhs.t);
        let z_doubled = self.z.mul(rhs.z).add(self.z.mul(rhs.z));
        let ef = sum_prod.sub(diff_prod);
        let fg = z_doubled.sub(t_scaled);
        let gg = z_doubled.add(t_scaled);
        let hh = sum_prod.add(diff_prod);
        Self {
            x: ef.mul(fg),
            y: gg.mul(hh),
            z: fg.mul(gg),
            t: ef.mul(hh),
        }
    }

    fn double(self) -> Self {
        let xx = self.x.square();
        let yy = self.y.square();
        let zz = self.z.square();
        let cc = zz.add(zz);
        let hh = xx.add(yy);
        let ee = hh.sub(self.x.add(self.y).square());
        let gg = xx.sub(yy);
        let ff = cc.add(gg);
        Self {
            x: ee.mul(ff),
            y: gg.mul(hh),
            z: ff.mul(gg),
            t: ee.mul(hh),
        }
    }

    fn scalar_mul(self, scalar: &[u8; 32]) -> Self {
        let mut acc = Self::IDENTITY;
        for byte_idx in (0..32).rev() {
            let byte = scalar[byte_idx];
            for bit in (0..8).rev() {
                acc = acc.double();
                if ((byte >> bit) & 1) == 1 {
                    acc = acc.add(self);
                }
            }
        }
        acc
    }

    fn compress(self) -> [u8; 32] {
        let z_inv = self.z.invert();
        let x = self.x.mul(z_inv).to_bytes();
        let mut y = self.y.mul(z_inv).to_bytes();
        y[31] |= (x[0] & 1) << 7;
        y
    }

    fn decompress(encoded: &[u8; 32]) -> Option<Self> {
        let sign = (encoded[31] >> 7) & 1;
        let mut y_bytes = *encoded;
        y_bytes[31] &= 0x7f;

        let y = FieldElement::from_bytes_unmasked(&y_bytes);
        // Reject non-canonical y >= p.
        if y.to_bytes() != y_bytes {
            return None;
        }

        let y2 = y.square();
        let u = y2.sub(FieldElement::ONE);
        let v = y2
            .mul(FieldElement::from_limbs(D_LIMBS))
            .add(FieldElement::ONE);
        let v3 = v.square().mul(v);
        let v7 = v3.square().mul(v);
        let mut x = u.mul(v3).mul(u.mul(v7).pow22523());

        let vx2 = v.mul(x.square());
        if vx2 != u {
            if vx2 == u.neg() {
                x = x.mul(FieldElement::from_limbs(SQRT_M1_LIMBS));
            } else {
                return None;
            }
        }

        let mut x_bytes = x.to_bytes();
        if (x_bytes[0] & 1) != sign {
            if x == FieldElement::ZERO {
                return None;
            }
            x = x.neg();
            x_bytes = x.to_bytes();
            if (x_bytes[0] & 1) != sign {
                return None;
            }
        }

        Some(Self {
            x,
            y,
            z: FieldElement::ONE,
            t: x.mul(y),
        })
    }
}

fn clamp_secret_scalar(h_low: &[u8]) -> [u8; 32] {
    let mut scalar = [0_u8; 32];
    scalar.copy_from_slice(&h_low[..32]);
    scalar[0] &= 0xf8;
    scalar[31] &= 0x7f;
    scalar[31] |= 0x40;
    scalar
}

/// Checks whether `s < L` (strictly canonical `Ed25519` scalar preventing malleability).
fn is_canonical_scalar(s: &[u8; 32]) -> bool {
    for i in (0..32).rev() {
        if s[i] < L_BYTES[i] {
            return true;
        }
        if s[i] > L_BYTES[i] {
            return false;
        }
    }
    false
}

/// Big-integer addition/subtraction helper modulo `L` over 32-byte little-endian buffers.
fn reduce_512_mod_l(input: &[u8; 64]) -> [u8; 32] {
    let mut acc = [0_u8; 33];
    for byte_idx in (0..64).rev() {
        let byte = input[byte_idx];
        for bit in (0..8).rev() {
            // Double acc (33 bytes little-endian) and shift in next bit.
            let mut carry = (byte >> bit) & 1;
            for slot in &mut acc {
                let next = (u16::from(*slot) << 1) | u16::from(carry);
                *slot = u8::try_from(next & 0xff).unwrap_or(0);
                carry = u8::try_from(next >> 8).unwrap_or(0);
            }
            if acc_ge_l(&acc) {
                sub_l_in_place(&mut acc);
            }
        }
    }
    let mut out = [0_u8; 32];
    out.copy_from_slice(&acc[..32]);
    out
}

fn acc_ge_l(acc: &[u8; 33]) -> bool {
    if acc[32] > 0 {
        return true;
    }
    for i in (0..32).rev() {
        if acc[i] > L_BYTES[i] {
            return true;
        }
        if acc[i] < L_BYTES[i] {
            return false;
        }
    }
    true
}

fn sub_l_in_place(acc: &mut [u8; 33]) {
    let mut borrow = 0_u16;
    for i in 0..32 {
        let lhs = u16::from(acc[i]);
        let rhs = u16::from(L_BYTES[i]) + borrow;
        if lhs >= rhs {
            acc[i] = u8::try_from(lhs - rhs).unwrap_or(0);
            borrow = 0;
        } else {
            acc[i] = u8::try_from(lhs + 256 - rhs).unwrap_or(0);
            borrow = 1;
        }
    }
    acc[32] = acc[32].saturating_sub(u8::try_from(borrow).unwrap_or(0));
}

fn add_mod_l(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut sum = [0_u8; 33];
    let mut carry = 0_u16;
    for i in 0..32 {
        let v = u16::from(a[i]) + u16::from(b[i]) + carry;
        sum[i] = u8::try_from(v & 0xff).unwrap_or(0);
        carry = v >> 8;
    }
    sum[32] = u8::try_from(carry).unwrap_or(0);
    while acc_ge_l(&sum) {
        sub_l_in_place(&mut sum);
    }
    let mut out = [0_u8; 32];
    out.copy_from_slice(&sum[..32]);
    out
}

fn mul_mod_l(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut wide = [0_u16; 64];
    for (i, &ai) in a.iter().enumerate() {
        let mut carry = 0_u16;
        for (j, &bj) in b.iter().enumerate() {
            let v = wide[i + j] + u16::from(ai) * u16::from(bj) + carry;
            wide[i + j] = v & 0xff;
            carry = v >> 8;
        }
        wide[i + 32] += carry;
    }
    let mut bytes = [0_u8; 64];
    let mut carry = 0_u16;
    for (idx, w) in wide.iter().enumerate() {
        let v = *w + carry;
        bytes[idx] = u8::try_from(v & 0xff).unwrap_or(0);
        carry = v >> 8;
    }
    reduce_512_mod_l(&bytes)
}

/// Derives the 32-byte `Ed25519` public verifying key from a 32-byte private `seed`.
pub fn ed25519_public_key_from_seed(seed: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha512::new();
    h.update(seed);
    let digest = h.finalize();
    let scalar = clamp_secret_scalar(&digest[..32]);
    ExtendedPoint::base_point().scalar_mul(&scalar).compress()
}

/// Produces a deterministic 64-byte `RFC 8032` `Ed25519` signature over `message` using `seed`.
pub fn ed25519_sign(seed: &[u8; 32], message: &[u8]) -> [u8; 64] {
    let mut h = Sha512::new();
    h.update(seed);
    let digest = h.finalize();
    let s_scalar = clamp_secret_scalar(&digest[..32]);
    let prefix = &digest[32..64];

    let public_key = ExtendedPoint::base_point().scalar_mul(&s_scalar).compress();

    let mut r_hasher = Sha512::new();
    r_hasher.update(prefix);
    r_hasher.update(message);
    let r_digest = r_hasher.finalize();
    let r = reduce_512_mod_l(&r_digest);

    let r_point = ExtendedPoint::base_point().scalar_mul(&r).compress();

    let mut k_hasher = Sha512::new();
    k_hasher.update(&r_point);
    k_hasher.update(&public_key);
    k_hasher.update(message);
    let k_digest = k_hasher.finalize();
    let k = reduce_512_mod_l(&k_digest);

    let ks = mul_mod_l(&k, &s_scalar);
    let s = add_mod_l(&r, &ks);

    let mut sig = [0_u8; 64];
    sig[..32].copy_from_slice(&r_point);
    sig[32..64].copy_from_slice(&s);
    sig
}

/// Strictly verifies an `RFC 8032` `Ed25519` signature, rejecting non-canonical encodings
/// and malleated `S >= L` scalars.
pub fn ed25519_verify_strict(public_key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let Some(a_point) = ExtendedPoint::decompress(public_key) else {
        return false;
    };

    let mut r_bytes = [0_u8; 32];
    r_bytes.copy_from_slice(&signature[..32]);
    let Some(r_point) = ExtendedPoint::decompress(&r_bytes) else {
        return false;
    };

    let mut s_bytes = [0_u8; 32];
    s_bytes.copy_from_slice(&signature[32..64]);
    if !is_canonical_scalar(&s_bytes) {
        return false;
    }

    let mut k_hasher = Sha512::new();
    k_hasher.update(&r_bytes);
    k_hasher.update(public_key);
    k_hasher.update(message);
    let k_digest = k_hasher.finalize();
    let k = reduce_512_mod_l(&k_digest);

    let sb = ExtendedPoint::base_point().scalar_mul(&s_bytes);
    let ka = a_point.scalar_mul(&k);
    let rhs = r_point.add(ka);

    sb.compress() == rhs.compress()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::sha256::hex_encode;

    fn decode_hex_bytes<const N: usize>(hex: &str) -> [u8; N] {
        assert_eq!(hex.len(), N * 2);
        let mut out = [0_u8; N];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("valid hex");
        }
        out
    }

    #[test]
    fn ed25519_matches_rfc8032_section_7_1_vectors_1_2_3() {
        // Vector 1: empty message
        let seed1: [u8; 32] =
            decode_hex_bytes("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
        let pub1 = ed25519_public_key_from_seed(&seed1);
        assert_eq!(
            hex_encode(&pub1),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        );
        let sig1 = ed25519_sign(&seed1, b"");
        assert_eq!(
            hex_encode(&sig1),
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        );
        assert!(ed25519_verify_strict(&pub1, b"", &sig1));

        // Vector 2: 1-byte message 0x72
        let seed2: [u8; 32] =
            decode_hex_bytes("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb");
        let pub2 = ed25519_public_key_from_seed(&seed2);
        assert_eq!(
            hex_encode(&pub2),
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"
        );
        let sig2 = ed25519_sign(&seed2, &[0x72]);
        assert_eq!(
            hex_encode(&sig2),
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
             085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
        );
        assert!(ed25519_verify_strict(&pub2, &[0x72], &sig2));

        // Vector 3: 2-byte message 0xaf82
        let seed3: [u8; 32] =
            decode_hex_bytes("c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7");
        let pub3 = ed25519_public_key_from_seed(&seed3);
        assert_eq!(
            hex_encode(&pub3),
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025"
        );
        let sig3 = ed25519_sign(&seed3, &[0xaf, 0x82]);
        assert_eq!(
            hex_encode(&sig3),
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
             18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a"
        );
        assert!(ed25519_verify_strict(&pub3, &[0xaf, 0x82], &sig3));

        // Reject tampered message, tampered signature, and non-canonical S >= L.
        assert!(!ed25519_verify_strict(&pub3, &[0xaf, 0x83], &sig3));
        let mut bad_sig = sig3;
        bad_sig[10] ^= 0x01;
        assert!(!ed25519_verify_strict(&pub3, &[0xaf, 0x82], &bad_sig));
        let mut non_canonical = sig3;
        non_canonical[32..64].copy_from_slice(&L_BYTES);
        assert!(!ed25519_verify_strict(&pub3, &[0xaf, 0x82], &non_canonical));
    }
}
