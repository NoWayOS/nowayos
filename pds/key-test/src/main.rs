// SPDX-License-Identifier: MIT OR Apache-2.0
//! `nowayos-key-test`: a test instrument, in `systems/key-test.system`: a
//! client of the key PD.
//!
//! It writes a message into its region, which the key PD maps read-only,
//! and asks for key 0's signature over it. It checks the signature with
//! `nowayos-signature` against the public key the key PD gives for key 0;
//! that the same bytes signed again give the same signature (RFC 6979's
//! nonces); and that after it changes one byte, the new signature is over
//! the changed bytes only. Then it asks for what it must be refused - a key
//! it is not granted, bytes past the end of its region, an offset and
//! length that overflow, no bytes, a request the key PD does not have and
//! one of the wrong shape - and prints each refusal; the key PD prints its
//! count of each.
//!
//! It holds no key and no randomness. A test instrument: never in a demo or
//! product system.

#![no_std]
#![no_main]

use nowayos_display::FrameMemory;
use nowayos_key_api::{COORDINATES_LEN, Call, CallError, Client, SIGNATURE_LEN};
use nowayos_region::{Frame, ReadWrite, read_write};
use nowayos_signature::{PublicKey, Signature, verify};
use sel4_microkit::{Channel, Handler, Infallible, debug_println, protection_domain};

/// The key PD.
const KEY_PD: Client = Client::new(Channel::new(0));

/// Read-write region 0: the bytes to sign, read-only in the key PD.
const BYTES: usize = 0;

/// The key this client is granted, and one it is not.
const GRANTED: u64 = 0;
const NOT_GRANTED: u64 = 1;

/// The message, and where in the region it goes.
const MESSAGE: &[u8; 52] = b"NoWayOS: bytes a test client asks the key PD to sign";
const AT: usize = 24;
const LEN: u64 = MESSAGE.len() as u64;

/// The byte changed, and what it becomes.
const CHANGED_AT: usize = 0;
const CHANGED_TO: u8 = b'n';

#[protection_domain]
fn init() -> KeyTestPd {
    debug_println!("NOWAYOS: key-test: starting");
    match read_write(BYTES).and_then(|region| region.into_frame(AT.saturating_add(MESSAGE.len()))) {
        Ok(mut region) => {
            if signatures(&mut region).is_some() {
                refusals(region.len());
            }
        }
        Err(error) => debug_println!("NOWAYOS: key-test: gave up: its region: {error}"),
    }
    debug_println!("NOWAYOS: key-test: done");
    KeyTestPd
}

/// Whether `signature` is `key`'s over `message`.
fn verifies(key: &PublicKey, message: &[u8], signature: &[u8; SIGNATURE_LEN]) -> bool {
    Signature::from_bytes(signature).is_ok_and(|signature| verify(key, message, &signature).is_ok())
}

/// Asks for key 0's signature over the message in the region, or says why
/// there is none.
fn sign() -> Option<[u8; SIGNATURE_LEN]> {
    match KEY_PD.sign(GRANTED, AT as u64, LEN) {
        Ok(signature) => Some(signature),
        Err(error) => {
            debug_println!("NOWAYOS: key-test: gave up: no signature: {error}");
            None
        }
    }
}

/// The signatures: made over what is in the region, by the key whose public
/// half the key PD gives.
fn signatures(region: &mut Frame<ReadWrite>) -> Option<()> {
    if !region.store(AT, MESSAGE) {
        debug_println!("NOWAYOS: key-test: gave up: the message does not fit its region");
        return None;
    }
    let coordinates: [u8; COORDINATES_LEN] = match KEY_PD.public_key(GRANTED) {
        Ok(coordinates) => coordinates,
        Err(error) => {
            debug_println!("NOWAYOS: key-test: gave up: no public key: {error}");
            return None;
        }
    };
    let key = match PublicKey::from_coordinates(&coordinates) {
        Ok(key) => key,
        Err(error) => {
            debug_println!("NOWAYOS: key-test: gave up: key 0's public half: {error}");
            return None;
        }
    };
    debug_println!("NOWAYOS: key-test: key 0's public half is a point on P-256");

    let first = sign()?;
    if verifies(&key, MESSAGE, &first) {
        debug_println!("NOWAYOS: key-test: key 0's signature over its bytes verifies");
    } else {
        debug_println!("NOWAYOS: key-test: gave up: the signature does not verify");
        return None;
    }
    if sign()? == first {
        debug_println!("NOWAYOS: key-test: the same bytes signed again: the same signature");
    } else {
        debug_println!("NOWAYOS: key-test: gave up: the same bytes gave another signature");
        return None;
    }

    let mut changed = *MESSAGE;
    if let Some(byte) = changed.get_mut(CHANGED_AT) {
        *byte = CHANGED_TO;
    }
    if !region.store(AT.saturating_add(CHANGED_AT), &[CHANGED_TO]) {
        debug_println!("NOWAYOS: key-test: gave up: the byte to change is not in its region");
        return None;
    }
    let second = sign()?;
    if second != first && verifies(&key, &changed, &second) && !verifies(&key, MESSAGE, &second) {
        debug_println!(
            "NOWAYOS: key-test: one byte changed in its region: another signature, over the changed bytes only"
        );
    } else {
        debug_println!(
            "NOWAYOS: key-test: gave up: after a byte changed, the signature is not over the changed bytes only"
        );
        return None;
    }
    Some(())
}

/// What the key PD must refuse, each printed with its refusal.
fn refusals(region_len: usize) {
    let region_len = region_len as u64;
    let sign = |key, offset, len| KEY_PD.sign(key, offset, len).map(|_| ());
    report(
        "key 1, not granted to it",
        sign(NOT_GRANTED, AT as u64, LEN),
    );
    report(
        "key 1's public half",
        KEY_PD.public_key(NOT_GRANTED).map(|_| ()),
    );
    report("a key no PD has", sign(u64::MAX, AT as u64, LEN));
    report(
        "bytes past the end of its region",
        sign(GRANTED, region_len.saturating_sub(4), 8),
    );
    report(
        "an offset and length that overflow",
        sign(GRANTED, u64::MAX, 2),
    );
    report("no bytes", sign(GRANTED, AT as u64, 0));
    // A digest handed over, as a request of its own: the key PD has none.
    let digest = [0x5a5a_5a5a_5a5a_5a5a; 4];
    for (name, request) in [
        ("a digest to sign", Call::new(3, &digest)),
        (
            "a signature asked for with two words",
            Call::new(1, &[0, 0]),
        ),
    ] {
        match request {
            Some(request) => report(name, KEY_PD.call(&request).read_reply().map(|_| ())),
            None => debug_println!("NOWAYOS: key-test: gave up: {name}: too many words"),
        }
    }
}

/// Prints the refusal a request got - or that it was served, which fails
/// the test.
fn report(name: &str, result: Result<(), CallError>) {
    match result {
        Err(CallError::Refused(refused)) => {
            debug_println!("NOWAYOS: key-test: {name}: refused: {refused}");
        }
        Err(error) => debug_println!("NOWAYOS: key-test: gave up: {name}: {error}"),
        Ok(()) => debug_println!("NOWAYOS: key-test: gave up: {name}: served"),
    }
}

/// The PD after its checks: nothing notifies it, so nothing more to do.
struct KeyTestPd;

impl Handler for KeyTestPd {
    type Error = Infallible;
}
