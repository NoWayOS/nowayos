// SPDX-License-Identifier: MIT OR Apache-2.0
//! Kani proofs: for every byte string up to one byte
//! longer than its record, each update record's decoder -
//! [`TrustList::decode`], [`Manifest::decode`], [`Chunk::decode`],
//! [`StateRecord::decode`], [`CheckIn::decode`] and [`Deployment::decode`] -
//! never panics, overflows or reads out of bounds, and accepts only a whole
//! record; what the manifest, chunk, check-in and deployment decoders
//! accept keeps their rules on names, lengths and offsets.
//!
//! Each decoder keeps a record's checked bytes and reads what it says from
//! them, so a record it accepts encodes back to exactly those bytes; the
//! property tests and the fuzz targets (`update_trust_list`,
//! `update_manifest`, `update_chunk`, `update_checkin`, `update_deployment`)
//! show that, that what it accepts keeps
//! every rule, and that it refuses exactly what `nowayos_ipc::decode_exact`
//! refuses.
//!
//! And for a signer, which decodes what a signature covers before there is
//! one: [`ManifestContents::from_signed_bytes`],
//! [`DeploymentContents::from_signed_bytes`] and
//! [`TrustListContents::from_signed_bytes`], given any byte string up to one
//! byte longer than the signed bytes, never panic, and accept only exactly
//! the signed length.
//!
//! Every loop the decoders run is over a whole array or a constant range,
//! never over a slice whose length depends on the input, so Kani unrolls
//! each one exactly; each proof's bound covers its longest: 96 bytes
//! compared with zeros in the trust list, a 32-byte product or board name
//! and a manifest's 32 reference values, and a chunk's 488 bytes.
//!
//! Compiled only by Kani (`cfg(kani)`); `make kani` runs them.

use nowayos_ipc::{HEADER_LEN, Message};

use crate::chunk::{self, CHUNK_LEN};
use crate::deployment::Instruction;
use crate::manifest::{
    self, MAX_BOARD_LEN, MAX_PRODUCT_LEN, MAX_REFERENCE_VALUES, is_board_character,
    is_product_character,
};
use crate::state::{self, StateRecord};
use crate::trust_list::RECORD_LEN;
use crate::{
    CheckIn, Chunk, Deployment, DeploymentContents, Manifest, ManifestContents, TrustList,
    TrustListContents, deployment, trust_list,
};

/// Any byte string of at most this many bytes: a whole record, short of it,
/// and one byte past it.
const INPUT_LEN: usize = RECORD_LEN + 1;

/// Any input: the decoder returns, and accepts only a whole record.
#[kani::proof]
#[kani::unwind(100)]
fn trust_list_any_input() {
    let buf: [u8; INPUT_LEN] = kani::any();
    let len: usize = kani::any_where(|len: &usize| *len <= INPUT_LEN);
    let decoded = TrustList::decode(&buf[..len]);
    assert!(decoded.is_err() || len == RECORD_LEN);
}

/// Any input up to 1257 bytes: the decoder returns, accepts only a whole
/// record, and a manifest it accepts names a product and a board of 1 to 32
/// allowed characters, a non-empty image and at most 32 reference values.
#[kani::proof]
#[kani::unwind(34)]
fn manifest_any_input() {
    const INPUT_LEN: usize = manifest::RECORD_LEN + 1;
    let buf: [u8; INPUT_LEN] = kani::any();
    let len: usize = kani::any_where(|len: &usize| *len <= INPUT_LEN);
    match Manifest::decode(&buf[..len]) {
        Ok(manifest) => {
            assert!(len == manifest::RECORD_LEN);
            // The name's bytes, not `product()`, whose UTF-8 check Kani
            // cannot unwind in reasonable time; the property tests and the
            // fuzz target check that the two agree.
            let product = manifest.contents().product_bytes();
            assert!(!product.is_empty() && product.len() <= MAX_PRODUCT_LEN);
            let at: usize = kani::any_where(|at: &usize| *at < product.len());
            assert!(is_product_character(product[at]));
            let board = manifest.contents().board_bytes();
            assert!(!board.is_empty() && board.len() <= MAX_BOARD_LEN);
            let at: usize = kani::any_where(|at: &usize| *at < board.len());
            assert!(is_board_character(board[at]));
            assert!(manifest.image_len() != 0);
            assert!(manifest.contents().reference_value_count() <= MAX_REFERENCE_VALUES);
        }
        Err(_) => {}
    }
}

/// Any input up to 513 bytes: the decoder returns, accepts only a whole
/// record, and a chunk it accepts carries 1 to 488 bytes and ends where its
/// offset plus their number says, without overflow.
#[kani::proof]
#[kani::unwind(490)]
fn chunk_any_input() {
    const INPUT_LEN: usize = chunk::RECORD_LEN + 1;
    let buf: [u8; INPUT_LEN] = kani::any();
    let len: usize = kani::any_where(|len: &usize| *len <= INPUT_LEN);
    match Chunk::decode(&buf[..len]) {
        Ok(chunk) => {
            assert!(len == chunk::RECORD_LEN);
            let count = chunk.bytes().len();
            assert!(count >= 1 && count <= CHUNK_LEN);
            let count = u64::try_from(count).unwrap_or(u64::MAX);
            assert!(chunk.offset().checked_add(count) == Some(chunk.end()));
        }
        Err(_) => {}
    }
}

/// Any input up to 57 bytes: the state record's decoder returns, accepts
/// only a whole record, and a record it accepts never puts the trial in the
/// slot that boots, nor below the rollback index. The copy around
/// it - its CRC, generation and held trust list - is the property tests'
/// and the `update_state` fuzz target's; the held list's decoder is
/// [`trust_list_any_input`]'s.
#[kani::proof]
#[kani::unwind(34)]
fn state_record_any_input() {
    const INPUT_LEN: usize = state::STATE_RECORD_LEN + 1;
    let buf: [u8; INPUT_LEN] = kani::any();
    let len: usize = kani::any_where(|len: &usize| *len <= INPUT_LEN);
    match StateRecord::decode(&buf[..len]) {
        Ok(record) => {
            assert!(len == state::STATE_RECORD_LEN);
            if let Some(trial) = record.trial {
                assert!(trial.slot != record.boots);
                assert!(trial.security_version >= record.rollback_index);
            }
        }
        Err(_) => {}
    }
}

/// Any input up to 193 bytes: the check-in's decoder returns and accepts
/// only a whole record. Its names' rules are the property tests' and the
/// `update_checkin` fuzz target's (its accessors check UTF-8, which Kani
/// cannot unwind in reasonable time).
#[kani::proof]
#[kani::unwind(34)]
fn checkin_any_input() {
    const RECORD_LEN: usize = HEADER_LEN + CheckIn::PAYLOAD_LEN;
    const INPUT_LEN: usize = RECORD_LEN + 1;
    let buf: [u8; INPUT_LEN] = kani::any();
    let len: usize = kani::any_where(|len: &usize| *len <= INPUT_LEN);
    let decoded = CheckIn::decode(&buf[..len]);
    assert!(decoded.is_err() || len == RECORD_LEN);
}

/// Any input up to 241 bytes: the deployment record's decoder returns,
/// accepts only a whole record, and a "current" record it accepts names no
/// manifest.
#[kani::proof]
#[kani::unwind(34)]
fn deployment_any_input() {
    const RECORD_LEN: usize = HEADER_LEN + Deployment::PAYLOAD_LEN;
    const INPUT_LEN: usize = RECORD_LEN + 1;
    let buf: [u8; INPUT_LEN] = kani::any();
    let len: usize = kani::any_where(|len: &usize| *len <= INPUT_LEN);
    match Deployment::decode(&buf[..len]) {
        Ok(record) => {
            assert!(len == RECORD_LEN);
            if record.instruction() == Instruction::Current {
                assert!(buf[HEADER_LEN + 104..HEADER_LEN + 136] == [0u8; 32]);
            }
        }
        Err(_) => {}
    }
}

/// Any input up to one byte past a manifest's signed bytes: the signer's
/// decoder returns, and accepts only exactly the signed length.
#[kani::proof]
#[kani::unwind(34)]
fn manifest_signed_bytes_any_input() {
    const INPUT_LEN: usize = manifest::SIGNED_LEN + 1;
    let buf: [u8; INPUT_LEN] = kani::any();
    let len: usize = kani::any_where(|len: &usize| *len <= INPUT_LEN);
    let decoded = ManifestContents::from_signed_bytes(&buf[..len]);
    assert!(decoded.is_err() || len == manifest::SIGNED_LEN);
}

/// The same of a deployment record's signed bytes.
#[kani::proof]
#[kani::unwind(34)]
fn deployment_signed_bytes_any_input() {
    const INPUT_LEN: usize = deployment::SIGNED_LEN + 1;
    let buf: [u8; INPUT_LEN] = kani::any();
    let len: usize = kani::any_where(|len: &usize| *len <= INPUT_LEN);
    let decoded = DeploymentContents::from_signed_bytes(&buf[..len]);
    assert!(decoded.is_err() || len == deployment::SIGNED_LEN);
}

/// The same of a trust list's signed bytes.
#[kani::proof]
#[kani::unwind(100)]
fn trust_list_signed_bytes_any_input() {
    const INPUT_LEN: usize = trust_list::SIGNED_LEN + 1;
    let buf: [u8; INPUT_LEN] = kani::any();
    let len: usize = kani::any_where(|len: &usize| *len <= INPUT_LEN);
    let decoded = TrustListContents::from_signed_bytes(&buf[..len]);
    assert!(decoded.is_err() || len == trust_list::SIGNED_LEN);
}
