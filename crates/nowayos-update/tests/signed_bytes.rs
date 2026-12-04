// SPDX-License-Identifier: MIT OR Apache-2.0
//! What a signature covers, decoded on its own: a signer is shown a
//! manifest, a deployment record or a trust list before it has a signature,
//! and what it decodes must be, byte for byte, what it signs - and what a
//! device will later decode from the signed record.

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a failed check panics, and tests index and compute on known data"
)]

use nowayos_ipc::DecodeError;
use nowayos_update::deployment::{self, DeploymentError};
use nowayos_update::manifest::{self, ManifestError};
use nowayos_update::trust_list::{self, TrustListError};
use nowayos_update::{
    Deployment, DeploymentContents, DeploymentFields, Instruction, ListedKey, Manifest,
    ManifestContents, ManifestFields, NamedSignature, Purpose, TrustList, TrustListContents,
    Version,
};
use proptest::prelude::*;

/// A signature's place in a record: what it holds is not checked here.
fn placeholder(fill: u8) -> NamedSignature {
    NamedSignature {
        key_id: [fill; 32],
        signature: [fill.wrapping_add(1); 64],
    }
}

fn a_manifest() -> ManifestContents {
    ManifestContents::new(&ManifestFields {
        product: "signing-station",
        board: "rpi5b_2gb",
        version: Version {
            major: 1,
            minor: 4,
            patch: 2,
        },
        security_version: 7,
        trust_list_version: 3,
        development: false,
        image_len: 4_194_304,
        image_sha256: [0xab; 32],
        reference_values: &[[1; 32], [2; 32]],
    })
    .unwrap()
}

fn a_deployment() -> DeploymentContents {
    DeploymentContents::new(&DeploymentFields {
        product: "signing-station",
        board: "rpi5b_2gb",
        nonce: [9; 32],
        cohort: 2,
        instruction: Instruction::Install([0xcd; 32]),
    })
    .unwrap()
}

fn a_trust_list() -> TrustListContents {
    let key = |purpose, fill| ListedKey {
        purpose,
        key: [fill; 64],
    };
    TrustListContents::new(
        5,
        false,
        9,
        &[
            key(Purpose::TrustList, 1),
            key(Purpose::Image, 2),
            key(Purpose::Deployment, 3),
        ],
    )
    .unwrap()
}

#[test]
fn what_is_signed_decodes_to_what_was_made_and_encodes_back() {
    let manifest = a_manifest();
    let signed = manifest.signed_bytes();
    assert_eq!(signed.len(), manifest::SIGNED_LEN);
    let decoded = ManifestContents::from_signed_bytes(&signed).unwrap();
    assert_eq!(decoded, manifest);
    assert_eq!(decoded.signed_bytes(), signed);
    assert_eq!(decoded.product(), "signing-station");
    assert_eq!(decoded.version().to_string(), "1.4.2");

    let deployment = a_deployment();
    let signed = deployment.signed_bytes();
    assert_eq!(signed.len(), deployment::SIGNED_LEN);
    let decoded = DeploymentContents::from_signed_bytes(&signed).unwrap();
    assert_eq!(decoded, deployment);
    assert_eq!(decoded.signed_bytes(), signed);

    let list = a_trust_list();
    let signed = list.signed_bytes();
    assert_eq!(signed.len(), trust_list::SIGNED_LEN);
    let decoded = TrustListContents::from_signed_bytes(&signed).unwrap();
    assert_eq!(decoded, list);
    assert_eq!(decoded.signed_bytes(), signed);
}

#[test]
fn it_is_what_a_device_decodes_from_the_signed_record() {
    let contents = a_manifest();
    let record = Manifest::new(contents.clone(), &placeholder(7));
    assert_eq!(
        &ManifestContents::from_signed_bytes(&record.signed_bytes()).unwrap(),
        record.contents()
    );

    let contents = a_deployment();
    let record = Deployment::new(contents.clone(), &placeholder(7));
    assert_eq!(
        &DeploymentContents::from_signed_bytes(&record.signed_bytes()).unwrap(),
        record.contents()
    );

    let contents = a_trust_list();
    let record = TrustList::new(contents.clone(), &[placeholder(7)]).unwrap();
    assert_eq!(
        &TrustListContents::from_signed_bytes(&record.signed_bytes()).unwrap(),
        record.contents()
    );
}

#[test]
fn one_byte_more_or_fewer_is_refused() {
    let signed = a_manifest().signed_bytes();
    assert_eq!(
        ManifestContents::from_signed_bytes(&signed[..signed.len() - 1]),
        Err(ManifestError::Frame(DecodeError::Truncated {
            needed: manifest::SIGNED_LEN,
            available: manifest::SIGNED_LEN - 1,
        }))
    );
    let mut longer = signed.to_vec();
    longer.push(0);
    assert_eq!(
        ManifestContents::from_signed_bytes(&longer),
        Err(ManifestError::Frame(DecodeError::TrailingBytes {
            unread: 1
        }))
    );
    assert!(ManifestContents::from_signed_bytes(&[]).is_err());

    let signed = a_deployment().signed_bytes();
    assert!(DeploymentContents::from_signed_bytes(&signed[..signed.len() - 1]).is_err());
    let mut longer = signed.to_vec();
    longer.push(0);
    assert_eq!(
        DeploymentContents::from_signed_bytes(&longer),
        Err(DeploymentError::Frame(DecodeError::TrailingBytes {
            unread: 1
        }))
    );

    let signed = a_trust_list().signed_bytes();
    assert!(TrustListContents::from_signed_bytes(&signed[..signed.len() - 1]).is_err());
    let mut longer = signed.to_vec();
    longer.push(0);
    assert_eq!(
        TrustListContents::from_signed_bytes(&longer),
        Err(TrustListError::Frame(DecodeError::TrailingBytes {
            unread: 1
        }))
    );
}

#[test]
fn another_records_bytes_are_refused_by_their_kind() {
    let manifest = a_manifest().signed_bytes();
    let deployment = a_deployment().signed_bytes();
    let list = a_trust_list().signed_bytes();
    assert!(matches!(
        ManifestContents::from_signed_bytes(&deployment),
        Err(ManifestError::Frame(DecodeError::WrongKind { .. }))
    ));
    assert!(matches!(
        DeploymentContents::from_signed_bytes(&list),
        Err(DeploymentError::Frame(DecodeError::WrongKind { .. }))
    ));
    assert!(matches!(
        TrustListContents::from_signed_bytes(&manifest),
        Err(TrustListError::Frame(DecodeError::WrongKind { .. }))
    ));
}

#[test]
fn a_field_that_breaks_a_rule_is_refused_as_in_the_whole_record() {
    // An image of no bytes: the manifest's own rule, found the same way
    // whether the signature is there yet or not.
    let contents = a_manifest();
    let mut signed = contents.signed_bytes();
    let record = Manifest::new(contents, &placeholder(7));
    let mut whole = vec![0u8; manifest::RECORD_LEN];
    nowayos_ipc::encode(&record, &mut whole).unwrap();
    assert_eq!(whole[..manifest::SIGNED_LEN], signed);
    let image_len = (0..manifest::SIGNED_LEN - 8)
        .find(|at| signed[*at..*at + 8] == 4_194_304u64.to_le_bytes())
        .unwrap();
    signed[image_len..image_len + 8].fill(0);
    whole[image_len..image_len + 8].fill(0);
    let refused = ManifestContents::from_signed_bytes(&signed).unwrap_err();
    assert_eq!(Manifest::decode(&whole).unwrap_err(), refused);
}

proptest! {
    /// Any change to a manifest's signed bytes is either refused, or
    /// decodes to contents that sign as exactly the changed bytes: nothing
    /// is read as one thing and signed as another.
    #[test]
    fn changed_manifest_bytes_are_refused_or_sign_as_they_are(
        at in 0..manifest::SIGNED_LEN,
        to in any::<u8>(),
    ) {
        let mut signed = a_manifest().signed_bytes();
        signed[at] = to;
        if let Ok(decoded) = ManifestContents::from_signed_bytes(&signed) {
            prop_assert_eq!(decoded.signed_bytes(), signed);
        }
    }

    /// The same of a deployment record and a trust list.
    #[test]
    fn changed_deployment_and_trust_list_bytes_are_refused_or_sign_as_they_are(
        at in 0usize..4096,
        to in any::<u8>(),
    ) {
        let mut signed = a_deployment().signed_bytes();
        signed[at % deployment::SIGNED_LEN] = to;
        if let Ok(decoded) = DeploymentContents::from_signed_bytes(&signed) {
            prop_assert_eq!(decoded.signed_bytes(), signed);
        }
        let mut signed = a_trust_list().signed_bytes();
        signed[at % trust_list::SIGNED_LEN] = to;
        if let Ok(decoded) = TrustListContents::from_signed_bytes(&signed) {
            prop_assert_eq!(decoded.signed_bytes(), signed);
        }
    }

    /// Any bytes at all: no panic, and only the signed length is accepted.
    #[test]
    fn any_bytes_are_decoded_or_refused(bytes in proptest::collection::vec(any::<u8>(), 0..1300)) {
        if let Ok(decoded) = ManifestContents::from_signed_bytes(&bytes) {
            prop_assert_eq!(&decoded.signed_bytes()[..], &bytes[..]);
        }
        if let Ok(decoded) = DeploymentContents::from_signed_bytes(&bytes) {
            prop_assert_eq!(&decoded.signed_bytes()[..], &bytes[..]);
        }
        if let Ok(decoded) = TrustListContents::from_signed_bytes(&bytes) {
            prop_assert_eq!(&decoded.signed_bytes()[..], &bytes[..]);
        }
    }
}
