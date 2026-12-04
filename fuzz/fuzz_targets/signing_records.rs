// SPDX-License-Identifier: MIT OR Apache-2.0
//! Fuzz target: the security PD's signing records and its one accepted input
//! (`nowayos-signing`) - any bytes decoded as each
//! record, any payload behind each record's own header, and any bytes given
//! to the recogniser.
//!
//! Checks: nothing panics; each decoder agrees with itself and whatever
//! decodes re-encodes to the bytes it came from (`nowayos_fuzz::check_decode`);
//! a request holds no more than the longest input; a signed answer has
//! neither half zero; and the recogniser accepts only a TLS 1.3 client
//! `CertificateVerify` input, returning its transcript hash.
//!
//! And the key PD's calls (`nowayos_signing::call`): any label and words,
//! from a client granted any keys, over any region. Checks: nothing panics;
//! a signature is made only by a granted key, only for a request to sign,
//! and over the SHA-256 of exactly the span asked for, which lies inside
//! the region and is not empty; a public key is given only for a granted
//! key; and a refusal reads nothing from the region.

#![no_main]

use std::cell::Cell;

use libfuzzer_sys::fuzz_target;
use nowayos_fuzz::{FRAME_MAX, Input, check_decode, frame};
use nowayos_signature::sha256;
use nowayos_signing::call::{Bytes, Call, Keys, MAX_WORDS, Refused, Request, serve};
use nowayos_signing::{
    CLIENT_CONTEXT, INPUT_MAX, KeyCode, PADDING_LEN, PREFIX_LEN, SignAnswer, SignRequest, recognise,
};

/// An input the recogniser accepted has the client's form.
fn check_recognised(input: &[u8]) {
    if let Ok(hash) = recognise(input) {
        assert!(input.len() == PREFIX_LEN + 32 || input.len() == PREFIX_LEN + 48);
        assert!(
            input
                .get(..PADDING_LEN)
                .is_some_and(|padding| padding.iter().all(|byte| *byte == b' '))
        );
        assert_eq!(
            input.get(PADDING_LEN..PREFIX_LEN.saturating_sub(1)),
            Some(&CLIENT_CONTEXT[..])
        );
        assert_eq!(input.get(PREFIX_LEN.saturating_sub(1)), Some(&0));
        assert_eq!(input.get(PREFIX_LEN..), Some(hash.as_bytes()));
    }
}

/// A client's region, counting the bytes read from it.
struct Region<'a> {
    bytes: &'a [u8],
    read: Cell<usize>,
}

impl Bytes for Region<'_> {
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
        self.read.set(self.read.get().saturating_add(out.len()));
        true
    }
}

/// Keys that sign nothing: a "signature" is the key, then the digest it was
/// given, so the target can see which key was used and over what. Key 3 is
/// not made yet.
struct Echo;

impl Keys for Echo {
    fn sign(&self, key: u8, digest: &[u8; 32]) -> Result<[u8; 64], Refused> {
        let mut out = self.public_key(key)?;
        if let Some(half) = out.get_mut(32..) {
            half.copy_from_slice(digest);
        }
        Ok(out)
    }

    fn public_key(&self, key: u8) -> Result<[u8; 64], Refused> {
        if key == 3 {
            Err(Refused::NoKey)
        } else {
            Ok([key; 64])
        }
    }
}

/// Any call, from a client granted any keys, over any region.
fn check_key_call(input: &Input<'_>) {
    let granted: [u8; 2] = input.array();
    let granted = granted
        .get(..usize::from(input.byte() % 3))
        .unwrap_or_default();
    let label = match input.byte() % 4 {
        0 => u64::from(input.u32()),
        label => u64::from(label),
    };
    let count = usize::from(input.byte()) % (MAX_WORDS + 3);
    let mut words = [0u64; MAX_WORDS];
    for word in &mut words {
        // Small, so that spans fall inside the region, or anything.
        *word = match input.byte() % 3 {
            0 => u64::from_le_bytes(input.array()),
            _ => u64::from(input.byte()),
        };
    }
    let region = Region {
        bytes: input.rest(),
        read: Cell::new(0),
    };
    let call = Call::received(label, count, |index| {
        words.get(index).copied().unwrap_or_default()
    });
    let served = serve(granted, &region, &Echo, &call);
    // The key a served request names: granted, and so a key.
    let used = |key: u64| u8::try_from(key).ok().filter(|key| granted.contains(key));
    match (served, call.request()) {
        (Ok(signature), Ok(Request::Sign { key, offset, len })) => {
            let key = used(key);
            assert!(key.is_some(), "a key not granted was used");
            let key = key.unwrap_or_default();
            let signed = usize::try_from(offset)
                .ok()
                .zip(usize::try_from(len).ok())
                .and_then(|(start, len)| region.bytes.get(start..start.checked_add(len)?));
            assert!(
                signed.is_some_and(|signed| !signed.is_empty()),
                "signed no bytes, or bytes outside the region"
            );
            let signed = signed.unwrap_or_default();
            assert_eq!(signature.get(..32), Some(&[key; 32][..]));
            assert_eq!(signature.get(32..), Some(&sha256(signed)[..]));
            assert_eq!(region.read.get(), signed.len(), "each byte read once");
        }
        (Ok(public), Ok(Request::PublicKey { key })) => {
            let key = used(key);
            assert!(key.is_some(), "a key not granted was given");
            assert_eq!(public, [key.unwrap_or_default(); 64]);
            assert_eq!(region.read.get(), 0);
        }
        (Ok(_), request) => assert!(
            request.is_err(),
            "served a request this target does not know"
        ),
        (Err(_), _) => assert_eq!(region.read.get(), 0, "a refusal read the region"),
    }
}

fn check_answer(answer: &SignAnswer) {
    if let SignAnswer::Signed(signature) = answer {
        let (r, s) = signature.split_at(32);
        assert!(
            r.iter().any(|byte| *byte != 0) && s.iter().any(|byte| *byte != 0),
            "a zero half"
        );
    }
}

fuzz_target!(|data: &[u8]| {
    let input = Input::new(data);
    let mut buf = [0u8; FRAME_MAX];
    match input.byte() % 6 {
        // Any bytes, as each record.
        0 => {
            let bytes = input.rest();
            if let Some(request) = check_decode::<SignRequest>(bytes) {
                assert!(request.input().len() <= INPUT_MAX);
                check_recognised(request.input());
            }
            if let Some(answer) = check_decode::<SignAnswer>(bytes) {
                check_answer(&answer);
            }
            let _ = check_decode::<KeyCode>(bytes);
        }
        // Any payload behind each record's header.
        1 => {
            if let Some(request) =
                check_decode::<SignRequest>(frame::<SignRequest>(input.rest(), &mut buf))
            {
                assert!(request.input().len() <= INPUT_MAX);
                check_recognised(request.input());
            }
        }
        2 => {
            if let Some(answer) =
                check_decode::<SignAnswer>(frame::<SignAnswer>(input.rest(), &mut buf))
            {
                check_answer(&answer);
            }
        }
        3 => {
            if let Some(code) = check_decode::<KeyCode>(frame::<KeyCode>(input.rest(), &mut buf)) {
                let _ = code.groups();
            }
        }
        // Any call to the key PD.
        4 => check_key_call(&input),
        // Any bytes to the recogniser, and the same behind a client prefix.
        _ => {
            let bytes = input.rest();
            check_recognised(bytes);
            let mut prefixed = [0u8; FRAME_MAX];
            let mut len = 0usize;
            for chunk in [
                &[b' '; PADDING_LEN][..],
                &CLIENT_CONTEXT[..],
                &[0u8][..],
                bytes,
            ] {
                let end = len.saturating_add(chunk.len()).min(FRAME_MAX);
                let Some(target) = prefixed.get_mut(len..end) else {
                    break;
                };
                target.copy_from_slice(chunk.get(..end.saturating_sub(len)).unwrap_or_default());
                len = end;
            }
            check_recognised(prefixed.get(..len).unwrap_or_default());
        }
    }
});
