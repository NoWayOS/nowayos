// SPDX-License-Identifier: MIT OR Apache-2.0
//! The key PD's interface, from inside a client PD.
//!
//! The protocol is `nowayos_signing::call`, re-exported here: a client puts
//! the bytes it wants signed in the memory region the system description
//! gives it for that - read-write in the client, read-only in the key PD -
//! and asks by protected procedure call for a signature over a span of
//! them ([`Client::sign`]). The key PD reads the bytes itself, hashes them
//! and signs; the client never hands it a digest, and gets back a signature
//! or a refusal, never a key. Which keys the client may use is fixed by the
//! key PD's program for its system.
//!
//! The system description gives the client's end of the channel
//! `pp="true"`, and runs the key PD at the higher priority, as Microkit
//! requires.
//!
//! Provisional: the first cut.

#![no_std]

pub use nowayos_signing::SIGNATURE_LEN;
pub use nowayos_signing::call::{COORDINATES_LEN, Call, CallError, Refused, Request};
use sel4_microkit::{Channel, MessageInfo, with_msg_regs, with_msg_regs_mut};

/// A client's end of its channel to the key PD: the channel number is the
/// client's `id`.
#[derive(Debug, Clone, Copy)]
pub struct Client {
    channel: Channel,
}

impl Client {
    /// The client's end of channel `channel`.
    #[must_use]
    pub const fn new(channel: Channel) -> Self {
        Self { channel }
    }

    /// `key`'s signature - ECDSA over P-256 with SHA-256, r then s - over
    /// the `len` bytes at `offset` in this client's region, as the key PD
    /// read them. Check it with `nowayos-signature`.
    ///
    /// # Errors
    ///
    /// As [`Call::read_reply`]: the key PD's refusal, or a malformed reply.
    pub fn sign(&self, key: u64, offset: u64, len: u64) -> Result<[u8; SIGNATURE_LEN], CallError> {
        self.call(&Call::request_for(Request::Sign { key, offset, len }))
            .read_reply()
    }

    /// `key`'s public point, x then y: the key PD's word for it, so check
    /// it is a point on the curve (`nowayos_signature::PublicKey`).
    ///
    /// # Errors
    ///
    /// As [`Call::read_reply`].
    pub fn public_key(&self, key: u64) -> Result<[u8; COORDINATES_LEN], CallError> {
        self.call(&Call::request_for(Request::PublicKey { key }))
            .read_reply()
    }

    /// Sends `request` as it is, and returns the reply: for tests of
    /// malformed requests.
    #[must_use]
    pub fn call(&self, request: &Call) -> Call {
        let words = request.words().unwrap_or_default();
        with_msg_regs_mut(|regs| {
            for (reg, word) in regs.iter_mut().zip(words) {
                *reg = *word;
            }
        });
        let reply = self
            .channel
            .pp_call(MessageInfo::new(request.label(), words.len()));
        let count = reply.count();
        with_msg_regs(|regs| {
            Call::received(reply.label(), count, |index| {
                regs.get(index).copied().unwrap_or_default()
            })
        })
    }
}
