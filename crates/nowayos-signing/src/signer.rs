// SPDX-License-Identifier: MIT OR Apache-2.0
//! Signing itself, for the PD that holds a key: ECDSA over P-256 with
//! SHA-256, the signatures `nowayos-signature` checks.
//!
//! A private key is its 32-byte scalar, which the caller keeps - in memory
//! only it maps - and lends for one call: nothing here stores it, and the
//! `p256` key made from it is wiped when the call returns. The nonce is RFC
//! 6979's, made from the key and the digest, so **a signature needs no
//! randomness** - only making the key does - and the same key and bytes
//! always give the same signature.
//!
//! The arithmetic is RustCrypto's `p256`, default features off; its README
//! warns that its curve arithmetic has never been independently audited.

use nowayos_signature::DIGEST_LEN;
use p256::ecdsa::SigningKey;
use p256::ecdsa::signature::hazmat::PrehashSigner;

use crate::SIGNATURE_LEN;
use crate::call::COORDINATES_LEN;

/// A private key: its scalar, big-endian.
pub const SECRET_LEN: usize = 32;

/// The public point of the private key `secret`, x then y; `None` if
/// `secret` is not a private key - zero, or not below the group's order. A
/// PD making a key draws 32 bytes from its generator until this accepts
/// them, which the first draw does but once in 2^32.
#[must_use]
pub fn public_key(secret: &[u8; SECRET_LEN]) -> Option<[u8; COORDINATES_LEN]> {
    let key = SigningKey::from_slice(secret).ok()?;
    let point = key.verifying_key().to_sec1_point(false);
    // SEC1 uncompressed: 0x04, then x, then y.
    point.as_bytes().get(1..)?.try_into().ok()
}

/// The signature of the private key `secret` over `digest`, the SHA-256 of
/// the message, r then s; `None` if `secret` is not a private key.
#[must_use]
pub fn sign_digest(
    secret: &[u8; SECRET_LEN],
    digest: &[u8; DIGEST_LEN],
) -> Option<[u8; SIGNATURE_LEN]> {
    let key = SigningKey::from_slice(secret).ok()?;
    let signature: p256::ecdsa::Signature = key.sign_prehash(digest).ok()?;
    Some(signature.to_bytes().into())
}
