// SPDX-License-Identifier: MIT OR Apache-2.0
//! `nowayos-key`: the key PD's program, for NoWayOS's systems
//! (`systems/key-test.system`). The PD itself is this crate's library; a
//! product runs it from a program of its own, with its own clients.

#![no_std]
#![no_main]

use nowayos_key::{Client, Config, KeyPd};
use sel4_microkit::protection_domain;

/// What `systems/key-test.system` gives the key PD: the entropy PD on
/// channel 0, with its seed ring in read-write and read-only regions 0; two
/// keys; and one client, on channel 1, its bytes in read-only region 1,
/// which may use key 0 and not key 1.
static CONFIG: Config = Config {
    entropy: 0,
    seed_control: 0,
    seed_messages: 0,
    keys: 2,
    clients: &[Client::new(1, 1, &[0])],
};

#[protection_domain]
fn init() -> KeyPd {
    nowayos_key::init(&CONFIG)
}
