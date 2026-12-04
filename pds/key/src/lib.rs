// SPDX-License-Identifier: MIT OR Apache-2.0
//! The key PD: it holds signing keys, and signs for the clients its system
//! names, so that a signing key is never in the PD that asks for a
//! signature.
//!
//! * **The keys' memory is its alone.** Each private key is 32 bytes in the
//!   key region (`nowayos_region::key_store`), which the system description
//!   maps read-write into this PD and no other; `tools/check-system` refuses
//!   a system in which any other PD maps it, a PD learns its physical
//!   address, or a file prefills it. A key is copied out only for the one
//!   signature, and the copy wiped. The region outlives a restart of the
//!   PD, so it is wiped at every start, before new keys are made.
//! * **Keys are made here, from the PD's own generator**, keyed by one seed
//!   from the entropy PD's ring and forgotten once the keys are made:
//!   signing needs no randomness (RFC 6979 nonces). Until the seed comes,
//!   every request is refused: there is no key.
//! * **It signs bytes it hashes itself.** A client's bytes are in a region
//!   this PD maps read-only; a request names a key and a span of them, and
//!   the PD reads the span once, hashes it with SHA-256 and signs that
//!   (`nowayos_signing::call`). It never signs a digest handed to it.
//! * **Which client may use which key is fixed** by the program that runs
//!   this library ([`Config`]): a client is the channel it calls on, the
//!   region its bytes are in and the keys it is granted. A request for
//!   another key, for bytes not all in its region, from a channel that is
//!   no client's, or of the wrong shape, is refused, counted by reason, and
//!   answered with the refusal alone.
//!
//! A reply holds a signature or a public key: outcomes, never a secret.
//!
//! Provisional: the keys are made afresh at every start and kept nowhere
//! else - sealing them at rest comes with storage.

#![no_std]

use nowayos_bounded::Wipe;
use nowayos_display::FrameMemory;
use nowayos_region::{
    Frame, ReadOnly, ReadWrite, RingRx, key_store, read_only, read_write, ring_consumer,
};
use nowayos_seed::{SEED_LEN, SEED_RING_SLOT, SEED_RING_SLOTS};
use nowayos_signing::SIGNATURE_LEN;
use nowayos_signing::call::{Bytes, COORDINATES_LEN, Call, Counts, Keys, Refused, Request, serve};
use nowayos_signing::signer::{SECRET_LEN, public_key, sign_digest};
use sel4_microkit::{
    Channel, ChannelSet, Handler, Infallible, MessageInfo, debug_println, with_msg_regs,
    with_msg_regs_mut,
};

/// The most keys the PD holds: keys 0 to 7.
pub const MAX_KEYS: usize = 8;

/// The most clients a system can give it.
pub const MAX_CLIENTS: usize = 8;

/// The bytes of the key region the keys take: each its 32-byte scalar, key
/// `n` at `32 * n`.
const KEYS_LEN: usize = MAX_KEYS * SECRET_LEN;

/// The draws tried for one key: a draw is not a private key - zero, or not
/// below the group's order - once in 2^32.
const DRAWS: usize = 4;

type SeedRing = RingRx<SEED_RING_SLOTS, SEED_RING_SLOT>;

/// A client: the channel it calls on, where its bytes are, and the keys it
/// may use.
#[derive(Debug, Clone, Copy)]
pub struct Client {
    channel: usize,
    region: usize,
    keys: &'static [u8],
}

impl Client {
    /// The client that calls on this PD's channel `channel`, with its bytes
    /// in this PD's read-only region `region`
    /// (`nowayos_ro_region_{region}_vaddr`), and may use `keys`.
    #[must_use]
    pub const fn new(channel: usize, region: usize, keys: &'static [u8]) -> Self {
        Self {
            channel,
            region,
            keys,
        }
    }
}

/// What a system tells its key PD.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// The channel to the entropy PD: it notifies when a seed waits, and is
    /// notified when one is taken.
    pub entropy: usize,
    /// The read-write region with the seed ring's control.
    pub seed_control: usize,
    /// The read-only region with the seed ring's messages.
    pub seed_messages: usize,
    /// How many keys the PD makes when it starts: keys 0 to `keys - 1`, at
    /// most [`MAX_KEYS`].
    pub keys: u8,
    /// The clients, at most [`MAX_CLIENTS`]: any more are no clients.
    pub clients: &'static [Client],
}

/// The key PD.
pub struct KeyPd {
    config: &'static Config,
    ring: Option<SeedRing>,
    store: Option<Frame<ReadWrite>>,
    regions: [Option<Frame<ReadOnly>>; MAX_CLIENTS],
    public: [Option<[u8; COORDINATES_LEN]>; MAX_KEYS],
    made: bool,
    said_waiting: bool,
    counts: Counts,
}

/// Where key `key`'s scalar is in the key region.
fn slot(key: u8) -> usize {
    usize::from(key).saturating_mul(SECRET_LEN)
}

/// A client's region, as the calls read it; no region is no bytes.
struct ClientBytes<'a>(Option<&'a Frame<ReadOnly>>);

impl Bytes for ClientBytes<'_> {
    fn len(&self) -> usize {
        self.0.map_or(0, Frame::len)
    }

    fn load(&self, offset: usize, out: &mut [u8]) -> bool {
        self.0.is_some_and(|frame| frame.load(offset, out))
    }
}

/// The keys made so far: the only code that reads the key region.
struct Held<'a> {
    store: Option<&'a Frame<ReadWrite>>,
    public: &'a [Option<[u8; COORDINATES_LEN]>; MAX_KEYS],
}

impl Keys for Held<'_> {
    fn sign(&self, key: u8, digest: &[u8; 32]) -> Result<[u8; SIGNATURE_LEN], Refused> {
        self.public_key(key)?;
        let store = self.store.ok_or(Refused::NoKey)?;
        let mut secret = [0u8; SECRET_LEN];
        let signature = if store.load(slot(key), &mut secret) {
            sign_digest(&secret, digest)
        } else {
            None
        };
        secret.wipe();
        signature.ok_or(Refused::Failed)
    }

    fn public_key(&self, key: u8) -> Result<[u8; COORDINATES_LEN], Refused> {
        self.public
            .get(usize::from(key))
            .copied()
            .flatten()
            .ok_or(Refused::NoKey)
    }
}

/// The key PD's start: binds its seed ring, its key region - wiped - and
/// each client's region, and makes its keys if a seed already waits. What
/// it cannot bind it says, and goes without: with no key region or no seed
/// ring it makes no key, and every request is refused.
#[must_use]
pub fn init(config: &'static Config) -> KeyPd {
    debug_println!("NOWAYOS: key: starting");
    let ring = match read_write(config.seed_control)
        .and_then(|control| ring_consumer(control, read_only(config.seed_messages)?))
    {
        Ok(ring) => Some(ring),
        Err(error) => {
            debug_println!("NOWAYOS: key: gave up: its seed ring: {error}");
            None
        }
    };
    let store = match key_store().and_then(|region| region.into_frame(KEYS_LEN)) {
        Ok(mut store) => {
            wipe(&mut store);
            Some(store)
        }
        Err(error) => {
            debug_println!("NOWAYOS: key: gave up: its key region: {error}");
            None
        }
    };
    let mut regions = [const { None }; MAX_CLIENTS];
    for (region, client) in regions.iter_mut().zip(config.clients) {
        match read_only(client.region).and_then(|bytes| bytes.into_frame(1)) {
            Ok(frame) => *region = Some(frame),
            Err(error) => debug_println!(
                "NOWAYOS: key: gave up: the region of the client on channel {}: {error}",
                client.channel
            ),
        }
    }
    let mut pd = KeyPd {
        config,
        ring,
        store,
        regions,
        public: [None; MAX_KEYS],
        made: false,
        said_waiting: false,
        counts: Counts::new(),
    };
    pd.make_keys();
    pd
}

/// Writes zeros over the whole key region.
fn wipe(store: &mut Frame<ReadWrite>) {
    const ZEROS: [u8; SECRET_LEN] = [0; SECRET_LEN];
    let mut at = 0usize;
    while at < store.len() {
        let take = store.len().saturating_sub(at).min(ZEROS.len());
        if let Some(zeros) = ZEROS.get(..take) {
            store.store(at, zeros);
        }
        at = at.saturating_add(take);
    }
}

impl KeyPd {
    /// Makes the keys, once, when a seed waits on the ring: keys the PD's
    /// generator from the seed, draws each key from it, and forgets the
    /// generator.
    fn make_keys(&mut self) {
        if self.made {
            return;
        }
        let (Some(ring), Some(store)) = (self.ring.as_ref(), self.store.as_mut()) else {
            return;
        };
        let mut seed = match nowayos_seed::take(ring) {
            Ok(Some(seed)) => seed,
            Ok(None) => {
                if !self.said_waiting {
                    self.said_waiting = true;
                    debug_println!("NOWAYOS: key: not ready: no seed on its ring");
                }
                return;
            }
            Err(error) => {
                debug_println!("NOWAYOS: key: a seed refused: {error}");
                return;
            }
        };
        let mut bytes: [u8; SEED_LEN] = *seed.as_bytes();
        let keyed = nowayos_entropy::seed(&mut bytes);
        seed.wipe();
        bytes.wipe();
        self.made = true;
        if let Err(refusal) = keyed {
            debug_println!("NOWAYOS: key: gave up: its generator refused the seed: {refusal:?}");
            return;
        }
        let wanted = usize::from(self.config.keys).min(MAX_KEYS);
        let mut made = 0usize;
        for (key, public) in (0u8..).zip(self.public.iter_mut()).take(wanted) {
            for _ in 0..DRAWS {
                let mut candidate = [0u8; SECRET_LEN];
                if nowayos_entropy::fill(&mut candidate).is_err() {
                    break;
                }
                let point = public_key(&candidate);
                let kept = point.is_some() && store.store(slot(key), &candidate);
                candidate.wipe();
                if kept {
                    *public = point;
                    made = made.saturating_add(1);
                    break;
                }
            }
        }
        if nowayos_entropy::forget().is_err() {
            debug_println!("NOWAYOS: key: gave up: its generator could not be forgotten");
        }
        if made == wanted {
            debug_println!(
                "NOWAYOS: key: {made} key(s) made from its own generator, since forgotten, and kept in its key region"
            );
        } else {
            debug_println!("NOWAYOS: key: gave up: made {made} of {wanted} key(s)");
        }
        // Last, as the entropy PD runs at once and may print: a seed was
        // taken, so it overwrites the slot and refills the ring.
        Channel::new(self.config.entropy).notify();
    }

    /// The answer to `call` from the client on `channel`.
    fn answer(&self, channel: usize, call: &Call) -> Result<[u8; SIGNATURE_LEN], Refused> {
        let (client, region) = self
            .config
            .clients
            .iter()
            .zip(&self.regions)
            .find(|(client, _)| client.channel == channel)
            .ok_or(Refused::NotGranted)?;
        let keys = Held {
            store: self.store.as_ref(),
            public: &self.public,
        };
        serve(client.keys, &ClientBytes(region.as_ref()), &keys, call)
    }
}

impl Handler for KeyPd {
    type Error = Infallible;

    fn notified(&mut self, channels: ChannelSet) -> Result<(), Self::Error> {
        if channels.contains(Channel::new(self.config.entropy)) {
            self.make_keys();
        }
        Ok(())
    }

    fn protected(
        &mut self,
        channel: Channel,
        msg_info: MessageInfo,
    ) -> Result<MessageInfo, Self::Error> {
        let call = with_msg_regs(|regs| {
            Call::received(msg_info.label(), msg_info.count(), |index| {
                regs.get(index).copied().unwrap_or_default()
            })
        });
        let channel = channel.index();
        let result = self.answer(channel, &call);
        match (result, call.request()) {
            (Ok(_), Ok(Request::Sign { key, len, .. })) => debug_println!(
                "NOWAYOS: key: channel {channel}: signed {len} byte(s) of its region with key {key}"
            ),
            (Ok(_), _) => {}
            (Err(refused), _) => {
                let count = self.counts.count(refused);
                debug_println!(
                    "NOWAYOS: key: channel {channel}: refused: {refused}; {count} so far"
                );
            }
        }
        let reply = Call::reply_for(result);
        let words = reply.words().unwrap_or_default();
        with_msg_regs_mut(|regs| {
            for (reg, word) in regs.iter_mut().zip(words) {
                *reg = *word;
            }
        });
        Ok(MessageInfo::new(reply.label(), words.len()))
    }
}
