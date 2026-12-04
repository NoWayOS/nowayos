// SPDX-License-Identifier: MIT OR Apache-2.0
//! The key PD's calls, served on the host: a stand-in region and keys made
//! at test time, never stored. Every signature is checked with
//! `nowayos-signature`, as a device will check it.

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a failed check panics, and tests index and compute on known data"
)]

use std::cell::Cell;

use nowayos_signature::{PublicKey, Signature, sha256, verify};
use nowayos_signing::SIGNATURE_LEN;
use nowayos_signing::call::{
    Bytes, COORDINATES_LEN, Call, CallError, Counts, Keys, MAX_WORDS, PUBLIC_KEY, Refused, Request,
    SIGN, serve, span,
};
use nowayos_signing::signer::{SECRET_LEN, public_key, sign_digest};
use p256::ecdsa::SigningKey;
use p256::ecdsa::signature::Signer;
use proptest::prelude::*;

/// P-256's group order, n: public (SEC 2, secp256r1). No scalar from n up
/// is a private key.
const ORDER: [u8; SECRET_LEN] = [
    0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63, 0x25, 0x51,
];

/// 32 bytes from the process's own randomness, different at every run:
/// each `RandomState` is keyed afresh.
fn random_bytes() -> [u8; SECRET_LEN] {
    use std::hash::{BuildHasher, Hasher};
    let word = || {
        std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
            .to_le_bytes()
    };
    [word(), word(), word(), word()]
        .concat()
        .try_into()
        .unwrap()
}

/// A private key made now, as a key PD makes one: draws until one is a
/// key. Never stored, different at every run.
fn fresh_secret() -> [u8; SECRET_LEN] {
    loop {
        let candidate = random_bytes();
        if public_key(&candidate).is_some() {
            return candidate;
        }
    }
}

/// A client's region, counting every byte the key PD reads from it.
struct Region {
    bytes: Vec<u8>,
    read: Cell<usize>,
}

impl Region {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            read: Cell::new(0),
        }
    }
}

impl Bytes for Region {
    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn load(&self, offset: usize, out: &mut [u8]) -> bool {
        let Some(from) = offset
            .checked_add(out.len())
            .and_then(|end| self.bytes.get(offset..end))
        else {
            return false;
        };
        out.copy_from_slice(from);
        self.read.set(self.read.get() + out.len());
        true
    }
}

/// The keys a key PD holds: `None` where one is not made yet.
struct Held(Vec<Option<[u8; SECRET_LEN]>>);

impl Held {
    fn fresh(count: usize) -> Self {
        Self((0..count).map(|_| Some(fresh_secret())).collect())
    }

    fn secret(&self, key: u8) -> Result<&[u8; SECRET_LEN], Refused> {
        self.0
            .get(usize::from(key))
            .and_then(Option::as_ref)
            .ok_or(Refused::NoKey)
    }
}

impl Keys for Held {
    fn sign(&self, key: u8, digest: &[u8; 32]) -> Result<[u8; SIGNATURE_LEN], Refused> {
        sign_digest(self.secret(key)?, digest).ok_or(Refused::Failed)
    }

    fn public_key(&self, key: u8) -> Result<[u8; COORDINATES_LEN], Refused> {
        public_key(self.secret(key)?).ok_or(Refused::Failed)
    }
}

fn sign_call(key: u64, offset: u64, len: u64) -> Call {
    Call::request_for(Request::Sign { key, offset, len })
}

/// Whether `signature` is `key`'s over `message`, by `nowayos-signature`.
fn verifies(key: &[u8; COORDINATES_LEN], message: &[u8], signature: &[u8; SIGNATURE_LEN]) -> bool {
    let key = PublicKey::from_coordinates(key).unwrap();
    let signature = Signature::from_bytes(signature).unwrap();
    verify(&key, message, &signature).is_ok()
}

#[test]
fn a_signature_verifies_and_is_the_same_every_time() {
    let secret = fresh_secret();
    let public = public_key(&secret).unwrap();
    let message = b"NoWayOS: bytes a key PD hashes itself";
    let signature = sign_digest(&secret, &sha256(message)).unwrap();
    assert!(verifies(&public, message, &signature));
    assert!(!verifies(&public, b"NoWayOS: other bytes", &signature));
    assert_eq!(sign_digest(&secret, &sha256(message)), Some(signature));
}

#[test]
fn it_is_the_signature_p256_makes_over_the_message() {
    let secret = fresh_secret();
    let message = b"hashed by the caller, then signed: the same as signing the message";
    let whole: p256::ecdsa::Signature = SigningKey::from_slice(&secret).unwrap().sign(message);
    let expected: [u8; SIGNATURE_LEN] = whole.to_bytes().into();
    assert_eq!(sign_digest(&secret, &sha256(message)), Some(expected));
}

#[test]
fn zero_and_the_order_are_not_private_keys() {
    let zero = [0u8; SECRET_LEN];
    assert_eq!(public_key(&zero), None);
    assert_eq!(sign_digest(&zero, &sha256(b"x")), None);
    assert_eq!(public_key(&ORDER), None);
    assert_eq!(sign_digest(&ORDER, &sha256(b"x")), None);
    let mut largest = ORDER;
    largest[SECRET_LEN - 1] -= 1;
    assert!(public_key(&largest).is_some());
}

#[test]
fn a_granted_key_signs_the_bytes_in_the_region_read_once() {
    let keys = Held::fresh(2);
    let mut contents = vec![0u8; 4096];
    for (index, byte) in contents.iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }
    let region = Region::new(contents.clone());
    // Lengths either side of the chunk the key PD reads at a time.
    for (offset, len) in [
        (0usize, 1usize),
        (16, 255),
        (16, 256),
        (16, 257),
        (1000, 3096),
        (0, 4096),
    ] {
        region.read.set(0);
        let signature = serve(
            &[1],
            &region,
            &keys,
            &sign_call(1, offset as u64, len as u64),
        )
        .unwrap();
        assert_eq!(region.read.get(), len, "each byte read once");
        let public = serve(
            &[1],
            &region,
            &keys,
            &Call::request_for(Request::PublicKey { key: 1 }),
        )
        .unwrap();
        assert_eq!(Some(public), public_key(keys.secret(1).unwrap()));
        let signed = &contents[offset..offset + len];
        assert!(verifies(&public, signed, &signature));
        // Not the other key's, and not over one byte more or fewer.
        let other = public_key(keys.secret(0).unwrap()).unwrap();
        assert!(!verifies(&other, signed, &signature));
        if len > 1 {
            assert!(!verifies(&public, &signed[1..], &signature));
        }
    }
}

#[test]
fn a_key_not_granted_is_refused_for_a_signature_and_for_its_public_half() {
    let keys = Held::fresh(2);
    let region = Region::new(vec![7; 64]);
    for key in [1, 2, 255, 256, u64::MAX] {
        assert_eq!(
            serve(&[0], &region, &keys, &sign_call(key, 0, 8)),
            Err(Refused::NotGranted)
        );
        assert_eq!(
            serve(
                &[0],
                &region,
                &keys,
                &Call::request_for(Request::PublicKey { key })
            ),
            Err(Refused::NotGranted)
        );
    }
    // No keys granted: nothing, even of a key that exists.
    assert_eq!(
        serve(&[], &region, &keys, &sign_call(0, 0, 8)),
        Err(Refused::NotGranted)
    );
    assert_eq!(region.read.get(), 0, "nothing read for a refused key");
}

#[test]
fn bytes_out_of_the_region_are_refused_and_none_read() {
    let keys = Held::fresh(1);
    let region = Region::new(vec![7; 64]);
    for (offset, len) in [
        (0, 65),
        (60, 5),
        (64, 1),
        (65, 1),
        (u64::MAX, 1),
        (1, u64::MAX),
        (u64::MAX, u64::MAX),
    ] {
        assert_eq!(
            serve(&[0], &region, &keys, &sign_call(0, offset, len)),
            Err(Refused::OutOfRegion),
            "offset {offset}, length {len}"
        );
    }
    assert_eq!(
        serve(&[0], &region, &keys, &sign_call(0, 8, 0)),
        Err(Refused::NothingToSign)
    );
    assert_eq!(region.read.get(), 0);
    // The last byte, and the whole region, are inside it.
    assert!(serve(&[0], &region, &keys, &sign_call(0, 63, 1)).is_ok());
    assert!(serve(&[0], &region, &keys, &sign_call(0, 0, 64)).is_ok());
}

#[test]
fn the_spans_bounds() {
    assert_eq!(span(0, 1, 1), Ok(0..1));
    assert_eq!(span(3, 5, 8), Ok(3..8));
    assert_eq!(span(3, 6, 8), Err(Refused::OutOfRegion));
    assert_eq!(span(0, 1, 0), Err(Refused::OutOfRegion));
    assert_eq!(span(0, 0, 8), Err(Refused::NothingToSign));
    assert_eq!(span(u64::MAX, 1, usize::MAX), Err(Refused::OutOfRegion));
}

#[test]
fn a_key_not_made_yet_is_refused() {
    let keys = Held(vec![None, Some(fresh_secret())]);
    let region = Region::new(vec![7; 64]);
    assert_eq!(
        serve(&[0, 1], &region, &keys, &sign_call(0, 0, 8)),
        Err(Refused::NoKey)
    );
    assert_eq!(
        serve(
            &[0, 1],
            &region,
            &keys,
            &Call::request_for(Request::PublicKey { key: 0 })
        ),
        Err(Refused::NoKey)
    );
    assert!(serve(&[0, 1], &region, &keys, &sign_call(1, 0, 8)).is_ok());
}

#[test]
fn malformed_requests_are_refused() {
    let keys = Held::fresh(1);
    let region = Region::new(vec![7; 64]);
    let call = |label, words: &[u64]| Call::new(label, words).unwrap();
    for (request, refused) in [
        (call(0, &[]), Refused::UnknownRequest),
        (call(3, &[0, 0, 8]), Refused::UnknownRequest),
        (call(u64::MAX, &[0]), Refused::UnknownRequest),
        (call(SIGN, &[]), Refused::BadLength),
        (call(SIGN, &[0, 0]), Refused::BadLength),
        (call(SIGN, &[0, 0, 8, 0]), Refused::BadLength),
        (call(PUBLIC_KEY, &[]), Refused::BadLength),
        (call(PUBLIC_KEY, &[0, 0]), Refused::BadLength),
        // More words than a message holds: refused, not cut short.
        (
            Call::received(SIGN, MAX_WORDS + 1, |_| 0),
            Refused::BadLength,
        ),
    ] {
        assert_eq!(serve(&[0], &region, &keys, &request), Err(refused));
    }
}

#[test]
fn replies_carry_the_bytes_or_the_refusal() {
    let mut bytes = [0u8; SIGNATURE_LEN];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = index as u8 + 1;
    }
    let reply = Call::reply_for(Ok(bytes));
    assert_eq!(reply.label(), 0);
    // Big-endian words: byte 0 is the first word's most significant.
    assert_eq!(reply.words().unwrap()[0], 0x0102_0304_0506_0708);
    assert_eq!(reply.read_reply(), Ok(bytes));
    for refused in Refused::ALL {
        let reply = Call::reply_for(Err(refused));
        assert_ne!(reply.label(), 0);
        assert_eq!(reply.count(), 0);
        assert_eq!(reply.read_reply(), Err(CallError::Refused(refused)));
    }
    // Served with too few words, a refusal with words, a label that is no
    // refusal: malformed.
    for (label, words) in [(0, 7), (0, 0), (3, 1), (8, 0), (u64::MAX, 0)] {
        let reply = Call::received(label, words, |_| 1);
        assert_eq!(
            reply.read_reply(),
            Err(CallError::MalformedReply { label, words })
        );
    }
}

#[test]
fn refusals_are_counted_by_reason() {
    let mut counts = Counts::new();
    for refused in Refused::ALL {
        assert_eq!(counts.of(refused), 0);
    }
    assert_eq!(counts.count(Refused::NotGranted), 1);
    assert_eq!(counts.count(Refused::NotGranted), 2);
    assert_eq!(counts.count(Refused::OutOfRegion), 1);
    assert_eq!(counts.of(Refused::NotGranted), 2);
    assert_eq!(counts.of(Refused::OutOfRegion), 1);
    assert_eq!(counts.of(Refused::NoKey), 0);
}

proptest! {
    /// Whatever a client sends, the key PD answers without a panic, signs
    /// only with a granted key and only bytes inside the region - and what
    /// it signs is exactly those bytes.
    #[test]
    fn any_call_is_served_or_refused(
        label in prop_oneof![Just(SIGN), Just(PUBLIC_KEY), any::<u64>()],
        count in 0usize..=MAX_WORDS + 2,
        key in prop_oneof![0u64..4, any::<u64>()],
        offset in prop_oneof![0u64..80, any::<u64>()],
        len in prop_oneof![0u64..80, any::<u64>()],
        granted in proptest::collection::vec(0u8..4, 0..3),
        contents in proptest::collection::vec(any::<u8>(), 0..72),
    ) {
        let keys = Held(vec![Some(fresh_secret()), None, Some(fresh_secret())]);
        let region = Region::new(contents.clone());
        let words = [key, offset, len, 0, 0, 0, 0, 0, 0, 0];
        let call = Call::received(label, count, |index| words[index]);
        match (serve(&granted, &region, &keys, &call), call.request()) {
            (Ok(signature), Ok(Request::Sign { key, offset, len })) => {
                let key = u8::try_from(key).unwrap();
                prop_assert!(granted.contains(&key));
                let start = usize::try_from(offset).unwrap();
                let signed = &contents[start..start + usize::try_from(len).unwrap()];
                prop_assert!(!signed.is_empty());
                let public = public_key(keys.secret(key).unwrap()).unwrap();
                prop_assert!(verifies(&public, signed, &signature));
                prop_assert_eq!(region.read.get(), signed.len());
            }
            (Ok(public), Ok(Request::PublicKey { key })) => {
                let key = u8::try_from(key).unwrap();
                prop_assert!(granted.contains(&key));
                prop_assert_eq!(Some(public), public_key(keys.secret(key).unwrap()));
            }
            (Ok(_), _) => prop_assert!(false, "served what is no request"),
            (Err(_), _) => prop_assert_eq!(region.read.get(), 0),
        }
    }
}
