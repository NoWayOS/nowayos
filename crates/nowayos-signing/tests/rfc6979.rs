// SPDX-License-Identifier: MIT OR Apache-2.0
//! Signatures against RFC 6979's own test vectors for P-256 with SHA-256
//! (appendix A.2.5): the check, by another's numbers, that the nonces are
//! RFC 6979's.
//!
//! The vectors need the RFC's private key, and no key is ever in this
//! repository - not even a published one. So the test reads the key, and
//! the signatures it must make, from the RFC's own text, which `make
//! rfc-vectors` fetches into the build folder and checks against its
//! SHA-256 (`tools/rfc-text`), then names in `NOWAYOS_RFC6979`. The test is
//! ignored by a plain `cargo test`, which has no such file: `make
//! rfc-vectors` runs it. That target needs the network the first time, so
//! it is not a step of `make ci`, which runs offline.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a failed check panics, and tests index and compute on known data"
)]

use nowayos_signature::{PublicKey, Signature, sha256, verify};
use nowayos_signing::signer::{SECRET_LEN, public_key, sign_digest};

/// The section with the P-256 vectors, and the one after it.
const SECTION: &str = "A.2.5.  ECDSA, 256 Bits (Prime Field)";
const NEXT_SECTION: &str = "A.2.6.";

/// The lines of the RFC's section A.2.5: the one that starts a line with
/// its heading (the table of contents indents it), to the next section.
fn section(text: &str) -> Vec<&str> {
    let lines: Vec<&str> = text
        .lines()
        .skip_while(|line| !line.starts_with(SECTION))
        .take_while(|line| !line.starts_with(NEXT_SECTION))
        .collect();
    assert!(lines.len() > 20, "the RFC's text has no section {SECTION}");
    lines
}

/// The 32 bytes a line `   NAME = HEX` gives, from the first such line.
fn value(lines: &[&str], name: &str) -> [u8; 32] {
    let prefix = format!("{name} = ");
    let hex = lines
        .iter()
        .find_map(|line| line.trim().strip_prefix(prefix.as_str()))
        .unwrap_or_else(|| panic!("no line `{prefix}...`"));
    assert_eq!(hex.len(), 64, "{name} is not 32 bytes");
    let mut bytes = [0u8; 32];
    for (byte, pair) in bytes.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(core::str::from_utf8(pair).unwrap(), 16).unwrap();
    }
    bytes
}

/// The lines after `With SHA-256, message = "MESSAGE":`.
fn vector<'a>(lines: &'a [&'a str], message: &str) -> &'a [&'a str] {
    let heading = format!("With SHA-256, message = \"{message}\":");
    let at = lines
        .iter()
        .position(|line| line.trim() == heading)
        .unwrap_or_else(|| panic!("no vector `{heading}`"));
    &lines[at + 1..at + 4]
}

#[test]
#[ignore = "needs the RFC's text, which make rfc-vectors fetches: run that"]
fn signatures_match_rfc_6979s_p256_vectors_with_sha256() {
    let path = std::env::var("NOWAYOS_RFC6979")
        .expect("NOWAYOS_RFC6979 names no file: run make rfc-vectors");
    let text = std::fs::read_to_string(&path).expect("the RFC's text cannot be read");
    let lines = section(&text);

    // The key pair: the private key gives the RFC's public key.
    let secret: [u8; SECRET_LEN] = value(&lines, "x");
    let mut public = [0u8; 64];
    public[..32].copy_from_slice(&value(&lines, "Ux"));
    public[32..].copy_from_slice(&value(&lines, "Uy"));
    assert_eq!(public_key(&secret), Some(public));
    let key = PublicKey::from_coordinates(&public).unwrap();

    for message in ["sample", "test"] {
        let expected = vector(&lines, message);
        let mut signature = [0u8; 64];
        signature[..32].copy_from_slice(&value(expected, "r"));
        signature[32..].copy_from_slice(&value(expected, "s"));
        assert_eq!(
            sign_digest(&secret, &sha256(message.as_bytes())),
            Some(signature),
            "the signature over {message:?} is not the RFC's"
        );
        // And the RFC's signature is one nowayos-signature accepts.
        let checked = Signature::from_bytes(&signature).unwrap();
        assert_eq!(verify(&key, message.as_bytes(), &checked), Ok(()));
    }
}
