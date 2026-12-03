//! State types and the exact bytes each signature covers.
//!
//! Every field stored in a group's state is covered by a signature:
//! - `SignedMeta` and `MemberCert` by the owner key named in the parameters;
//! - `Proposal`, `Delegation` and `Vote` by the member they name.
//!
//! Signing bytes are a manual, length-prefixed layout (never serde), each
//! starting with a prefix-free domain tag and the 48 parameter bytes, so a
//! signature for one record type or one group cannot be replayed as another.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Domain tags. NUL-terminated so none is a prefix of another.
pub const TAG_META: &[u8] = b"ld1:meta\0";
pub const TAG_MEMBER: &[u8] = b"ld1:member\0";
pub const TAG_PROPOSAL: &[u8] = b"ld1:prop\0";
pub const TAG_DELEGATION: &[u8] = b"ld1:deleg\0";
pub const TAG_VOTE: &[u8] = b"ld1:vote\0";
/// Every tag a member or owner is ever asked to sign. The identity delegate
/// refuses to sign anything that does not start with one of these followed by
/// the group's parameter bytes.
pub const SIGNABLE_TAGS: [&[u8]; 5] =
    [TAG_META, TAG_MEMBER, TAG_PROPOSAL, TAG_DELEGATION, TAG_VOTE];

/// Size limits, in UTF-8 bytes.
pub const MAX_GROUP_NAME: usize = 80;
pub const MAX_MEMBER_NAME: usize = 40;
pub const MAX_TITLE: usize = 120;
pub const MAX_BODY: usize = 2000;
/// At most this many proposals per author are kept: the ones with the
/// smallest `(created, id)`.
pub const MAX_PROPOSALS_PER_AUTHOR: usize = 32;

macro_rules! byte_array {
    ($name:ident, $len:expr) => {
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub [u8; $len]);

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_bytes(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> serde::de::Visitor<'de> for V {
                    type Value = $name;
                    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                        write!(f, "a byte string of length {}", $len)
                    }
                    fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<$name, E> {
                        let arr: [u8; $len] = v
                            .try_into()
                            .map_err(|_| E::invalid_length(v.len(), &self))?;
                        Ok($name(arr))
                    }
                    fn visit_byte_buf<E: serde::de::Error>(self, v: Vec<u8>) -> Result<$name, E> {
                        self.visit_bytes(&v)
                    }
                }
                d.deserialize_bytes(V)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(
                    f,
                    "{}({})",
                    stringify!($name),
                    bs58::encode(&self.0[..6]).into_string()
                )
            }
        }
    };
}

byte_array!(Vk, 32);
byte_array!(Sig, 64);
byte_array!(ProposalId, 32);

impl Vk {
    pub fn from_signing_key(sk: &SigningKey) -> Vk {
        Vk(sk.verifying_key().to_bytes())
    }
    pub fn to_base58(&self) -> String {
        bs58::encode(&self.0).into_string()
    }
    pub fn from_base58(s: &str) -> Result<Vk, String> {
        let b = bs58::decode(s.trim())
            .into_vec()
            .map_err(|e| format!("bad key: {e}"))?;
        let arr: [u8; 32] = b.try_into().map_err(|_| "a key is 32 bytes".to_string())?;
        Ok(Vk(arr))
    }
    /// Short form, for display only.
    pub fn short(&self) -> String {
        self.to_base58().chars().take(8).collect()
    }
}

impl ProposalId {
    pub fn to_base58(&self) -> String {
        bs58::encode(&self.0).into_string()
    }
    pub fn from_base58(s: &str) -> Result<ProposalId, String> {
        let b = bs58::decode(s.trim())
            .into_vec()
            .map_err(|e| format!("bad proposal id: {e}"))?;
        let arr: [u8; 32] = b
            .try_into()
            .map_err(|_| "a proposal id is 32 bytes".to_string())?;
        Ok(ProposalId(arr))
    }
}

/// Verify `sig` over `msg` by `signer`, rejecting malleable signatures and
/// small-order keys (`verify_strict`).
pub fn verify(signer: &Vk, msg: &[u8], sig: &Sig) -> bool {
    let Ok(vk) = VerifyingKey::from_bytes(&signer.0) else {
        return false;
    };
    vk.verify_strict(msg, &Signature::from_bytes(&sig.0))
        .is_ok()
}

pub fn sign(sk: &SigningKey, msg: &[u8]) -> Sig {
    Sig(sk.sign(msg).to_bytes())
}

/// Contract parameters: the owner's key and a random nonce, 48 raw bytes.
/// The group link is base58 of these bytes. It names the group across WASM
/// re-keys, because the contract key is re-derived from it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct GroupParams {
    pub owner: Vk,
    pub nonce: [u8; 16],
}

impl GroupParams {
    pub const LEN: usize = 48;

    pub fn to_bytes(&self) -> [u8; 48] {
        let mut out = [0u8; 48];
        out[..32].copy_from_slice(&self.owner.0);
        out[32..].copy_from_slice(&self.nonce);
        out
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() != Self::LEN {
            return Err(format!(
                "group parameters must be {} bytes, got {}",
                Self::LEN,
                b.len()
            ));
        }
        let mut owner = [0u8; 32];
        owner.copy_from_slice(&b[..32]);
        let mut nonce = [0u8; 16];
        nonce.copy_from_slice(&b[32..]);
        Ok(GroupParams {
            owner: Vk(owner),
            nonce,
        })
    }

    pub fn to_link(&self) -> String {
        bs58::encode(self.to_bytes()).into_string()
    }

    pub fn from_link(s: &str) -> Result<Self, String> {
        let bytes = bs58::decode(s.trim())
            .into_vec()
            .map_err(|e| format!("bad group link: {e}"))?;
        Self::from_bytes(&bytes)
    }
}

fn push_lp(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    buf.extend_from_slice(bytes);
}

fn header(tag: &[u8], params: &GroupParams) -> Vec<u8> {
    let mut buf = Vec::with_capacity(160);
    buf.extend_from_slice(tag);
    buf.extend_from_slice(&params.to_bytes());
    buf
}

/// Longest signing payload this app ever produces (a proposal at the text
/// limits, plus headers), with a little room.
pub const MAX_SIGNABLE_PAYLOAD: usize = 4096;

/// True if `payload` is one of this app's records for this group: a domain tag
/// followed by the group's parameters. Use `is_signable_by` to also check the
/// key that is about to sign it.
pub fn is_signable_for(params: &GroupParams, payload: &[u8]) -> bool {
    signable_tag(params, payload).is_some()
}

fn signable_tag(params: &GroupParams, payload: &[u8]) -> Option<&'static [u8]> {
    if payload.len() > MAX_SIGNABLE_PAYLOAD {
        return None;
    }
    let p = params.to_bytes();
    SIGNABLE_TAGS.iter().copied().find(|tag| {
        payload.len() >= tag.len() + p.len()
            && payload.starts_with(tag)
            && payload[tag.len()..tag.len() + p.len()] == p
    })
}

/// The signing gate the identity delegate applies: `payload` must be one of
/// this app's records for this group, and `signer` must be the party that
/// record type is signed by. Group metadata and member admissions only by the
/// owner; proposals, delegations and votes only when the record names the
/// signer as its author. A key can therefore never be made to sign a record
/// that claims to be someone else's.
pub fn is_signable_by(params: &GroupParams, signer: &Vk, payload: &[u8]) -> bool {
    let Some(tag) = signable_tag(params, payload) else {
        return false;
    };
    if tag == TAG_META || tag == TAG_MEMBER {
        return *signer == params.owner;
    }
    // Proposal, delegation and vote bytes all start with the author's key.
    let at = tag.len() + GroupParams::LEN;
    payload.len() >= at + 32 && payload[at..at + 32] == signer.0
}

/// Bidirectional-text controls, which can make one name render as another.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// A name or title: not blank, within `max` bytes, no control or bidi characters.
pub fn valid_line(s: &str, max: usize) -> bool {
    !s.trim().is_empty()
        && s.len() <= max
        && !s.chars().any(|c| c.is_control() || is_bidi_control(c))
}

/// A description: within `max` bytes; newlines and tabs allowed, no other
/// control or bidi characters. May be empty.
pub fn valid_text(s: &str, max: usize) -> bool {
    s.len() <= max
        && !s
            .chars()
            .any(|c| (c.is_control() && c != '\n' && c != '\t') || is_bidi_control(c))
}

/// True if `vk` is a usable Ed25519 public key (a valid point, not of small order).
pub fn is_valid_key(vk: &Vk) -> bool {
    VerifyingKey::from_bytes(&vk.0)
        .map(|k| !k.is_weak())
        .unwrap_or(false)
}

/// The vote a member casts directly.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub enum Choice {
    Yes,
    No,
}

fn choice_byte(c: Option<Choice>) -> u8 {
    match c {
        None => 0,
        Some(Choice::Yes) => 1,
        Some(Choice::No) => 2,
    }
}

/// Group metadata, signed by the owner. Immutable.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct SignedMeta {
    pub name: String,
    pub sig: Sig,
}

impl SignedMeta {
    pub fn signing_bytes(params: &GroupParams, name: &str) -> Vec<u8> {
        let mut b = header(TAG_META, params);
        push_lp(&mut b, name.as_bytes());
        b
    }
    pub fn verify(&self, params: &GroupParams) -> bool {
        valid_line(&self.name, MAX_GROUP_NAME)
            && verify(
                &params.owner,
                &Self::signing_bytes(params, &self.name),
                &self.sig,
            )
    }
    pub fn create(params: &GroupParams, owner: &SigningKey, name: &str) -> Self {
        let sig = sign(owner, &Self::signing_bytes(params, name));
        SignedMeta {
            name: name.to_string(),
            sig,
        }
    }
}

/// Admission of a member, signed by the owner. Immutable.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct MemberCert {
    pub member: Vk,
    pub name: String,
    pub sig: Sig,
}

impl MemberCert {
    pub fn signing_bytes(params: &GroupParams, member: &Vk, name: &str) -> Vec<u8> {
        let mut b = header(TAG_MEMBER, params);
        b.extend_from_slice(&member.0);
        push_lp(&mut b, name.as_bytes());
        b
    }
    pub fn verify(&self, params: &GroupParams) -> bool {
        valid_line(&self.name, MAX_MEMBER_NAME)
            && is_valid_key(&self.member)
            && verify(
                &params.owner,
                &Self::signing_bytes(params, &self.member, &self.name),
                &self.sig,
            )
    }
    pub fn create(params: &GroupParams, owner: &SigningKey, member: Vk, name: &str) -> Self {
        let sig = sign(owner, &Self::signing_bytes(params, &member, name));
        MemberCert {
            member,
            name: name.to_string(),
            sig,
        }
    }
}

/// A proposal, signed by its author. Immutable; its id is derived from every
/// signed field, so one author cannot put two proposals under one id.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Proposal {
    pub author: Vk,
    /// Author-supplied creation time (ms since epoch). An untrusted hint, used
    /// only for display and to rank the author's own proposals under the cap.
    pub created: u64,
    pub title: String,
    pub body: String,
    pub sig: Sig,
}

impl Proposal {
    pub fn signing_bytes(
        params: &GroupParams,
        author: &Vk,
        created: u64,
        title: &str,
        body: &str,
    ) -> Vec<u8> {
        let mut b = header(TAG_PROPOSAL, params);
        b.extend_from_slice(&author.0);
        b.extend_from_slice(&created.to_le_bytes());
        push_lp(&mut b, title.as_bytes());
        push_lp(&mut b, body.as_bytes());
        b
    }
    /// The one function that decides a proposal's identity: BLAKE3 of every
    /// signed field.
    pub fn id(&self, params: &GroupParams) -> ProposalId {
        Self::id_of(&Self::signing_bytes(
            params,
            &self.author,
            self.created,
            &self.title,
            &self.body,
        ))
    }
    pub fn id_of(signing_bytes: &[u8]) -> ProposalId {
        ProposalId(*blake3::hash(signing_bytes).as_bytes())
    }
    pub fn verify(&self, params: &GroupParams) -> bool {
        valid_line(&self.title, MAX_TITLE)
            && valid_text(&self.body, MAX_BODY)
            && verify(
                &self.author,
                &Self::signing_bytes(params, &self.author, self.created, &self.title, &self.body),
                &self.sig,
            )
    }
    pub fn create(
        params: &GroupParams,
        author: &SigningKey,
        created: u64,
        title: &str,
        body: &str,
    ) -> Self {
        let a = Vk::from_signing_key(author);
        let sig = sign(
            author,
            &Self::signing_bytes(params, &a, created, title, body),
        );
        Proposal {
            author: a,
            created,
            title: title.to_string(),
            body: body.to_string(),
            sig,
        }
    }
}

/// A member's delegation, signed by that member. `target: None` means "no
/// delegation" (revoked). Last-writer-wins on `(seq, sig)`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Delegation {
    pub delegator: Vk,
    pub seq: u64,
    pub target: Option<Vk>,
    pub sig: Sig,
}

impl Delegation {
    pub fn signing_bytes(
        params: &GroupParams,
        delegator: &Vk,
        seq: u64,
        target: Option<&Vk>,
    ) -> Vec<u8> {
        let mut b = header(TAG_DELEGATION, params);
        b.extend_from_slice(&delegator.0);
        b.extend_from_slice(&seq.to_le_bytes());
        match target {
            None => b.push(0),
            Some(t) => {
                b.push(1);
                b.extend_from_slice(&t.0);
            }
        }
        b
    }
    pub fn verify(&self, params: &GroupParams) -> bool {
        verify(
            &self.delegator,
            &Self::signing_bytes(params, &self.delegator, self.seq, self.target.as_ref()),
            &self.sig,
        )
    }
    pub fn create(params: &GroupParams, sk: &SigningKey, seq: u64, target: Option<Vk>) -> Self {
        let d = Vk::from_signing_key(sk);
        let sig = sign(sk, &Self::signing_bytes(params, &d, seq, target.as_ref()));
        Delegation {
            delegator: d,
            seq,
            target,
            sig,
        }
    }
    /// Ranking for last-writer-wins: higher wins.
    pub fn rank(&self) -> (u64, Sig) {
        (self.seq, self.sig)
    }
}

/// A member's direct vote on one proposal, signed by that member.
/// `choice: None` withdraws the direct vote (the member's delegation applies
/// again). Last-writer-wins on `(seq, sig)`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Vote {
    pub voter: Vk,
    pub proposal: ProposalId,
    pub seq: u64,
    pub choice: Option<Choice>,
    pub sig: Sig,
}

impl Vote {
    pub fn signing_bytes(
        params: &GroupParams,
        voter: &Vk,
        proposal: &ProposalId,
        seq: u64,
        choice: Option<Choice>,
    ) -> Vec<u8> {
        let mut b = header(TAG_VOTE, params);
        b.extend_from_slice(&voter.0);
        b.extend_from_slice(&proposal.0);
        b.extend_from_slice(&seq.to_le_bytes());
        b.push(choice_byte(choice));
        b
    }
    pub fn verify(&self, params: &GroupParams) -> bool {
        verify(
            &self.voter,
            &Self::signing_bytes(params, &self.voter, &self.proposal, self.seq, self.choice),
            &self.sig,
        )
    }
    pub fn create(
        params: &GroupParams,
        sk: &SigningKey,
        proposal: ProposalId,
        seq: u64,
        choice: Option<Choice>,
    ) -> Self {
        let v = Vk::from_signing_key(sk);
        let sig = sign(sk, &Self::signing_bytes(params, &v, &proposal, seq, choice));
        Vote {
            voter: v,
            proposal,
            seq,
            choice,
            sig,
        }
    }
    pub fn rank(&self) -> (u64, Sig) {
        (self.seq, self.sig)
    }
}

/// Sequence number for a new delegation or vote: strictly above anything the
/// client has seen for that record, and at least the current time, so a client
/// with stale state still moves forward. The contract never reads a clock; this
/// value only decides which of the author's own records wins.
pub fn next_seq(held: Option<u64>, now_ms: u64) -> u64 {
    held.map_or(0, |s| s.saturating_add(1)).max(now_ms)
}
