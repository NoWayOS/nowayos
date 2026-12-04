// SPDX-License-Identifier: MIT OR Apache-2.0
//! The key PD's calls: a signature over bytes the key PD hashes itself, and
//! a key's public half.
//!
//! A client puts what it wants signed in a memory region the key PD maps
//! read-only, and asks by **protected procedure call** on its channel:
//! `pp="true"` on the client's end, and the key PD at the higher priority,
//! as Microkit requires. A call carries a message label and up to
//! [`MAX_WORDS`] message registers (machine words), and so does the reply:
//!
//! | Request | Label | Words | Reply when served (label 0) |
//! | --- | --- | --- | --- |
//! | [`Request::Sign`] | [`SIGN`] | the key, then the offset and length of the bytes in the client's region | the signature, r then s, as eight big-endian words |
//! | [`Request::PublicKey`] | [`PUBLIC_KEY`] | the key | the key's public point, x then y, as eight big-endian words |
//!
//! **The key PD never signs a digest it is handed.** It reads the bytes
//! from the client's region itself, each once, hashes them with SHA-256 and
//! signs that ([`serve`]): what is signed is what was in the region when
//! the key PD read it, whatever the client does to the region meanwhile. A
//! key is a number; which keys a client may use is fixed by the key PD's
//! program for its system, and a request for any other key, for bytes not
//! all inside the client's region, or for no bytes at all, is refused with
//! a [`Refused`] - the reply's label - and counted ([`Counts`]). The private
//! keys stay behind the [`Keys`] the key PD serves with: a reply holds a
//! signature or a public key, never anything else.
//!
//! Plain data, no seL4: tested on the host, the request's decoding and the
//! bounds arithmetic proved with Kani. Provisional: the first cut.

use core::fmt;
use core::ops::Range;

use nowayos_signature::{DIGEST_LEN, Sha256};

use crate::SIGNATURE_LEN;

/// The most message registers a request or reply uses: a signature's eight.
pub const MAX_WORDS: usize = 8;

/// A public key as a reply carries it: the point's x then y, 32 bytes each.
pub const COORDINATES_LEN: usize = 64;

/// The label of [`Request::Sign`].
pub const SIGN: u64 = 1;

/// The label of [`Request::PublicKey`].
pub const PUBLIC_KEY: u64 = 2;

/// Reply label: the request was served.
const OK: u64 = 0;

/// The bytes read from a client's region at a time.
const CHUNK: usize = 256;

/// The bytes of one message register.
const WORD: usize = 8;

/// What a client can ask the key PD. Each field is the word as sent: the
/// key PD checks it against what the client is granted ([`serve`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Request {
    /// A signature by `key` over `len` bytes at `offset` in the client's
    /// region.
    Sign {
        /// The key.
        key: u64,
        /// Where the bytes start in the client's region.
        offset: u64,
        /// How many bytes.
        len: u64,
    },
    /// The public half of `key`.
    PublicKey {
        /// The key.
        key: u64,
    },
}

/// Why the key PD refused a request: the reply's label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refused {
    /// The key PD has no request with this label.
    UnknownRequest,
    /// The request had the wrong number of words.
    BadLength,
    /// The key is not one the client is granted, or the caller is no
    /// client.
    NotGranted,
    /// The bytes are not all inside the client's region.
    OutOfRegion,
    /// A signature over no bytes was asked for.
    NothingToSign,
    /// The key has not been made yet.
    NoKey,
    /// The key PD could not make the signature.
    Failed,
}

impl Refused {
    /// Every refusal, in the order of its reply label.
    pub const ALL: [Self; 7] = [
        Self::UnknownRequest,
        Self::BadLength,
        Self::NotGranted,
        Self::OutOfRegion,
        Self::NothingToSign,
        Self::NoKey,
        Self::Failed,
    ];

    /// The reply label that says so: never 0, which is "served".
    const fn label(self) -> u64 {
        match self {
            Self::UnknownRequest => 1,
            Self::BadLength => 2,
            Self::NotGranted => 3,
            Self::OutOfRegion => 4,
            Self::NothingToSign => 5,
            Self::NoKey => 6,
            Self::Failed => 7,
        }
    }

    /// The refusal a reply label states, if any.
    fn from_label(label: u64) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|refused| refused.label() == label)
    }

    /// Where its count is kept.
    fn index(self) -> usize {
        usize::try_from(self.label().saturating_sub(1)).unwrap_or(usize::MAX)
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnknownRequest => "no such request",
            Self::BadLength => "the wrong number of words",
            Self::NotGranted => "a key not granted to this client",
            Self::OutOfRegion => "bytes not all inside the client's region",
            Self::NothingToSign => "no bytes to sign",
            Self::NoKey => "the key is not made yet",
            Self::Failed => "the signature could not be made",
        })
    }
}

/// Why a client got no signature or public key from its call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CallError {
    /// The key PD refused the request.
    Refused(Refused),
    /// The reply did not have the shape a served request's must have.
    MalformedReply {
        /// The reply's label.
        label: u64,
        /// The number of words in it.
        words: usize,
    },
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refused) => write!(f, "refused: {refused}"),
            Self::MalformedReply { label, words } => {
                write!(f, "malformed reply: label {label}, {words} word(s)")
            }
        }
    }
}

/// How many requests the key PD has refused, by reason. Each count stops at
/// its largest value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    refused: [u32; Refused::ALL.len()],
}

impl Counts {
    /// No refusals yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            refused: [0; Refused::ALL.len()],
        }
    }

    /// Counts one refusal, and returns how many there have been for that
    /// reason.
    pub fn count(&mut self, refused: Refused) -> u32 {
        match self.refused.get_mut(refused.index()) {
            Some(count) => {
                *count = count.saturating_add(1);
                *count
            }
            None => 0,
        }
    }

    /// How many requests were refused for this reason.
    #[must_use]
    pub fn of(&self, refused: Refused) -> u32 {
        self.refused
            .get(refused.index())
            .copied()
            .unwrap_or_default()
    }
}

/// A request or reply as it crosses the channel: a label and up to
/// [`MAX_WORDS`] words. A message that arrived with more words than that
/// keeps only the count, so it is refused rather than cut short.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    label: u64,
    words: [u64; MAX_WORDS],
    count: usize,
}

impl Call {
    /// A message with `label` and `words`; `None` if there are more than
    /// [`MAX_WORDS`] words.
    #[must_use]
    pub fn new(label: u64, words: &[u64]) -> Option<Self> {
        let mut call = Self {
            label,
            words: [0; MAX_WORDS],
            count: words.len(),
        };
        call.words.get_mut(..words.len())?.copy_from_slice(words);
        Some(call)
    }

    /// A message with at most [`MAX_WORDS`] words, which this module builds
    /// itself (if there were more, it would have none).
    fn fixed(label: u64, words: &[u64]) -> Self {
        Self::new(label, words).unwrap_or(Self {
            label,
            words: [0; MAX_WORDS],
            count: 0,
        })
    }

    /// A message as received: `label`, `count` words, and the first
    /// [`MAX_WORDS`] of them read by `word(index)`. A count above
    /// `MAX_WORDS` is kept, so the message is refused, not truncated.
    #[must_use]
    pub fn received(label: u64, count: usize, mut word: impl FnMut(usize) -> u64) -> Self {
        let mut words = [0; MAX_WORDS];
        for (index, slot) in words.iter_mut().enumerate().take(count) {
            *slot = word(index);
        }
        Self {
            label,
            words,
            count,
        }
    }

    /// The message that asks `request`.
    #[must_use]
    pub fn request_for(request: Request) -> Self {
        match request {
            Request::Sign { key, offset, len } => Self::fixed(SIGN, &[key, offset, len]),
            Request::PublicKey { key } => Self::fixed(PUBLIC_KEY, &[key]),
        }
    }

    /// The reply to a request: the signature or public key it asked for, or
    /// the refusal.
    #[must_use]
    pub fn reply_for(result: Result<[u8; SIGNATURE_LEN], Refused>) -> Self {
        match result {
            Ok(bytes) => Self::fixed(OK, &to_words(&bytes)),
            Err(refused) => Self::fixed(refused.label(), &[]),
        }
    }

    /// The label.
    #[must_use]
    pub const fn label(&self) -> u64 {
        self.label
    }

    /// The number of words the message has, or arrived with.
    #[must_use]
    pub const fn count(&self) -> usize {
        self.count
    }

    /// The words; `None` if the message arrived with more than
    /// [`MAX_WORDS`].
    #[must_use]
    pub fn words(&self) -> Option<&[u64]> {
        self.words.get(..self.count)
    }

    /// The request this message makes.
    ///
    /// # Errors
    ///
    /// [`Refused::UnknownRequest`] for any other label;
    /// [`Refused::BadLength`] for the wrong number of words.
    pub fn request(&self) -> Result<Request, Refused> {
        match (self.label, self.words()) {
            (SIGN, Some(&[key, offset, len])) => Ok(Request::Sign { key, offset, len }),
            (PUBLIC_KEY, Some(&[key])) => Ok(Request::PublicKey { key }),
            (SIGN | PUBLIC_KEY, _) => Err(Refused::BadLength),
            _ => Err(Refused::UnknownRequest),
        }
    }

    /// What a reply holds: the 64 bytes of a signature (r then s) or of a
    /// public key (x then y), whichever was asked for. They are the key
    /// PD's word for it: check a public key is a point on the curve, and a
    /// signature against it, with `nowayos-signature`.
    ///
    /// # Errors
    ///
    /// [`CallError::Refused`] with the key PD's reason;
    /// [`CallError::MalformedReply`] for any other shape.
    pub fn read_reply(&self) -> Result<[u8; SIGNATURE_LEN], CallError> {
        let malformed = CallError::MalformedReply {
            label: self.label,
            words: self.count,
        };
        match (self.label, self.words()) {
            (OK, Some(words)) => <&[u64; MAX_WORDS]>::try_from(words)
                .map(from_words)
                .map_err(|_| malformed),
            (label, Some([])) => {
                Err(Refused::from_label(label).map_or(malformed, CallError::Refused))
            }
            _ => Err(malformed),
        }
    }
}

/// 64 bytes as eight words, each big-endian: byte 0 is the first word's
/// most significant.
fn to_words(bytes: &[u8; SIGNATURE_LEN]) -> [u64; MAX_WORDS] {
    let mut words = [0u64; MAX_WORDS];
    for (word, chunk) in words.iter_mut().zip(bytes.chunks_exact(WORD)) {
        let mut part = [0u8; WORD];
        part.copy_from_slice(chunk);
        *word = u64::from_be_bytes(part);
    }
    words
}

/// The 64 bytes [`to_words`] packed.
fn from_words(words: &[u64; MAX_WORDS]) -> [u8; SIGNATURE_LEN] {
    let mut bytes = [0u8; SIGNATURE_LEN];
    for (chunk, word) in bytes.chunks_exact_mut(WORD).zip(words) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    bytes
}

/// A client's region, as the key PD reads it.
pub trait Bytes {
    /// The region's size in bytes.
    fn len(&self) -> usize;

    /// Whether the region has no bytes.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Copies the bytes at `offset` into `out`, reading each once. Returns
    /// `false` (copying nothing) if they are not all inside the region.
    fn load(&self, offset: usize, out: &mut [u8]) -> bool;
}

/// The keys, as the key PD holds them: the only way to a private key.
pub trait Keys {
    /// `key`'s signature over `digest`, r then s.
    ///
    /// # Errors
    ///
    /// [`Refused::NoKey`] if the key is not made yet; [`Refused::Failed`]
    /// if the signature could not be made.
    fn sign(&self, key: u8, digest: &[u8; DIGEST_LEN]) -> Result<[u8; SIGNATURE_LEN], Refused>;

    /// `key`'s public point, x then y.
    ///
    /// # Errors
    ///
    /// [`Refused::NoKey`] if the key is not made yet.
    fn public_key(&self, key: u8) -> Result<[u8; COORDINATES_LEN], Refused>;
}

/// Where `len` bytes at `offset` lie in a region of `region` bytes.
///
/// # Errors
///
/// [`Refused::NothingToSign`] if `len` is 0; [`Refused::OutOfRegion`] if
/// the bytes are not all inside the region.
pub fn span(offset: u64, len: u64, region: usize) -> Result<Range<usize>, Refused> {
    if len == 0 {
        return Err(Refused::NothingToSign);
    }
    let start = usize::try_from(offset).map_err(|_| Refused::OutOfRegion)?;
    let len = usize::try_from(len).map_err(|_| Refused::OutOfRegion)?;
    let end = start.checked_add(len).ok_or(Refused::OutOfRegion)?;
    if end > region {
        return Err(Refused::OutOfRegion);
    }
    Ok(start..end)
}

/// The key the client asked for, if it is one of those `granted` to it.
fn granted_key(granted: &[u8], key: u64) -> Result<u8, Refused> {
    u8::try_from(key)
        .ok()
        .filter(|key| granted.contains(key))
        .ok_or(Refused::NotGranted)
}

/// The SHA-256 of the bytes at `span` in a client's region, each read once.
fn digest<B: Bytes>(bytes: &B, span: Range<usize>) -> Result<[u8; DIGEST_LEN], Refused> {
    let mut hasher = Sha256::new();
    let mut chunk = [0u8; CHUNK];
    let mut at = span.start;
    while at < span.end {
        let take = span.end.saturating_sub(at).min(CHUNK);
        let part = chunk.get_mut(..take).ok_or(Refused::Failed)?;
        if !bytes.load(at, part) {
            return Err(Refused::OutOfRegion);
        }
        hasher.update(part);
        at = at.saturating_add(take);
    }
    Ok(hasher.finish())
}

/// The key PD's answer to `call` from a client that may use the keys
/// `granted`, with `bytes` its region: for a signature, the bytes read from
/// the region once, hashed and signed; for a public key, that. Nothing is
/// read from the region for a request that is refused, unless the signing
/// itself fails. Give the result to [`Call::reply_for`], and a refusal to
/// [`Counts::count`].
///
/// # Errors
///
/// The [`Refused`] the request gets: nothing was signed.
pub fn serve<B: Bytes, K: Keys>(
    granted: &[u8],
    bytes: &B,
    keys: &K,
    call: &Call,
) -> Result<[u8; SIGNATURE_LEN], Refused> {
    match call.request()? {
        Request::PublicKey { key } => keys.public_key(granted_key(granted, key)?),
        Request::Sign { key, offset, len } => {
            let key = granted_key(granted, key)?;
            let span = span(offset, len, bytes.len())?;
            // Is there such a key yet? Asked first, so that a request
            // refused for any reason has read nothing from the region.
            keys.public_key(key)?;
            keys.sign(key, &digest(bytes, span)?)
        }
    }
}
