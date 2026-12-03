//! Group state, its validation, the merge, and summary/delta.
//!
//! The merge is "union, then choose" (one canonical procedure):
//! 1. union every record from both sides;
//! 2. per key keep one record by a rule over the record's own bytes
//!    (delegations and votes: highest `(seq, signature)`; immutable records:
//!    highest signature);
//! 3. drop records whose author is not a member (members are add-only, so this
//!    never removes anything from a union of valid states);
//! 4. cap each author's proposals at the `MAX_PROPOSALS_PER_AUTHOR` smallest
//!    `(created, id)`, ranked only against that author's own proposals;
//! 5. drop votes whose proposal was not kept.
//!
//! `validate` accepts only states this procedure leaves unchanged, encoded in
//! their canonical bytes, so every valid state is a fixpoint of `merge(S, S)`.

use crate::model::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct GroupState {
    pub meta: SignedMeta,
    pub members: BTreeMap<Vk, MemberCert>,
    pub proposals: BTreeMap<ProposalId, Proposal>,
    pub delegations: BTreeMap<Vk, Delegation>,
    pub votes: BTreeMap<(Vk, ProposalId), Vote>,
}

/// A set of records to merge into a state. Entries are verified one by one on
/// arrival; an entry that fails is skipped, never an error.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct GroupDelta {
    pub meta: Option<SignedMeta>,
    pub members: Vec<MemberCert>,
    pub proposals: Vec<Proposal>,
    pub delegations: Vec<Delegation>,
    pub votes: Vec<Vote>,
}

impl GroupDelta {
    pub fn is_empty(&self) -> bool {
        self.meta.is_none()
            && self.members.is_empty()
            && self.proposals.is_empty()
            && self.delegations.is_empty()
            && self.votes.is_empty()
    }

    /// Encode for the wire. An empty delta is zero bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        if self.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        ciborium::into_writer(self, &mut out).expect("encoding to a Vec cannot fail");
        out
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self> {
        if b.is_empty() {
            return Ok(GroupDelta::default());
        }
        ciborium::from_reader(b).map_err(|e| format!("bad delta: {e}"))
    }
}

/// Errors are strings: they surface in node logs and the CLI.
pub type Result<T> = std::result::Result<T, String>;

impl GroupState {
    /// A new group holding the owner's metadata and the owner's own member cert.
    pub fn create(
        params: &GroupParams,
        owner: &ed25519_dalek::SigningKey,
        group_name: &str,
        owner_name: &str,
    ) -> GroupState {
        assert_eq!(
            Vk::from_signing_key(owner),
            params.owner,
            "owner key must match parameters"
        );
        let mut s = GroupState {
            meta: SignedMeta::create(params, owner, group_name),
            members: BTreeMap::new(),
            proposals: BTreeMap::new(),
            delegations: BTreeMap::new(),
            votes: BTreeMap::new(),
        };
        let cert = MemberCert::create(params, owner, params.owner, owner_name);
        s.members.insert(cert.member, cert);
        s
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        ciborium::into_writer(self, &mut out).expect("encoding to a Vec cannot fail");
        out
    }

    /// Decode without checking signatures. Use `validate` for untrusted bytes.
    pub fn decode(b: &[u8]) -> Result<GroupState> {
        ciborium::from_reader(b).map_err(|e| format!("bad state: {e}"))
    }

    pub fn is_member(&self, vk: &Vk) -> bool {
        self.members.contains_key(vk)
    }

    // ---- per-key choice rules (the only places that decide "which one") ----

    fn insert_meta(&mut self, m: SignedMeta) {
        if m.sig > self.meta.sig {
            self.meta = m;
        }
    }

    fn insert_member(&mut self, c: MemberCert) {
        match self.members.get(&c.member) {
            Some(held) if held.sig >= c.sig => {}
            _ => {
                self.members.insert(c.member, c);
            }
        }
    }

    fn insert_proposal(&mut self, id: ProposalId, p: Proposal) {
        match self.proposals.get(&id) {
            Some(held) if held.sig >= p.sig => {}
            _ => {
                self.proposals.insert(id, p);
            }
        }
    }

    fn insert_delegation(&mut self, d: Delegation) {
        match self.delegations.get(&d.delegator) {
            Some(held) if held.rank() >= d.rank() => {}
            _ => {
                self.delegations.insert(d.delegator, d);
            }
        }
    }

    fn insert_vote(&mut self, v: Vote) {
        let key = (v.voter, v.proposal);
        match self.votes.get(&key) {
            Some(held) if held.rank() >= v.rank() => {}
            _ => {
                self.votes.insert(key, v);
            }
        }
    }

    /// Steps 3-5 of the canonical procedure. Reads only facts that the
    /// procedure does not change (membership) or records already admitted.
    fn canonicalize(&mut self) {
        let members: BTreeSet<Vk> = self.members.keys().copied().collect();

        self.proposals.retain(|_, p| members.contains(&p.author));
        let mut by_author: BTreeMap<Vk, Vec<(u64, ProposalId)>> = BTreeMap::new();
        for (id, p) in &self.proposals {
            by_author
                .entry(p.author)
                .or_default()
                .push((p.created, *id));
        }
        for list in by_author.values_mut() {
            if list.len() > MAX_PROPOSALS_PER_AUTHOR {
                list.sort();
                for (_, id) in &list[MAX_PROPOSALS_PER_AUTHOR..] {
                    self.proposals.remove(id);
                }
            }
        }

        self.delegations.retain(|k, _| members.contains(k));
        let proposals = &self.proposals;
        self.votes
            .retain(|(voter, pid), _| members.contains(voter) && proposals.contains_key(pid));
    }

    // ---- validation ----

    /// Decode and fully check untrusted state bytes. Accepts exactly the states
    /// the merge produces: canonical encoding, every key matching its record,
    /// every dependency present, every signature valid, caps respected.
    pub fn validate(params: &GroupParams, bytes: &[u8]) -> Result<GroupState> {
        let s = GroupState::decode(bytes)?;
        if s.to_bytes() != bytes {
            return Err("state is not in canonical encoding".into());
        }

        // Structural checks first, before any signature work.
        for (k, c) in &s.members {
            if *k != c.member {
                return Err("member key does not match its certificate".into());
            }
        }
        for (k, d) in &s.delegations {
            if *k != d.delegator {
                return Err("delegation key does not match its record".into());
            }
        }
        for ((voter, pid), v) in &s.votes {
            if *voter != v.voter || *pid != v.proposal {
                return Err("vote key does not match its record".into());
            }
        }
        let mut canon = s.clone();
        canon.canonicalize();
        if canon != s {
            return Err(
                "state holds records the merge would drop (non-member author, \
                        missing proposal, or over the per-author proposal cap)"
                    .into(),
            );
        }

        // Signatures, and proposal ids (which hash the same bytes).
        if !s.meta.verify(params) {
            return Err("group metadata signature is invalid".into());
        }
        for c in s.members.values() {
            if !c.verify(params) {
                return Err(format!(
                    "member certificate for {} is invalid",
                    c.member.short()
                ));
            }
        }
        for (id, p) in &s.proposals {
            if p.id(params) != *id {
                return Err("proposal id does not match its content".into());
            }
            if !p.verify(params) {
                return Err("proposal signature is invalid".into());
            }
        }
        for d in s.delegations.values() {
            if !d.verify(params) {
                return Err("delegation signature is invalid".into());
            }
        }
        for v in s.votes.values() {
            if !v.verify(params) {
                return Err("vote signature is invalid".into());
            }
        }
        Ok(s)
    }

    // ---- merge ----

    /// Merge another (already validated) state into this one.
    pub fn merge_state(&mut self, other: &GroupState) {
        self.insert_meta(other.meta.clone());
        for c in other.members.values() {
            self.insert_member(c.clone());
        }
        for (id, p) in &other.proposals {
            self.insert_proposal(*id, p.clone());
        }
        for d in other.delegations.values() {
            self.insert_delegation(d.clone());
        }
        for v in other.votes.values() {
            self.insert_vote(v.clone());
        }
        self.canonicalize();
    }

    /// Apply a delta, verifying each entry on its own. An entry with a bad
    /// signature, oversized text, or a missing dependency is skipped.
    /// Returns how many entries were skipped (for logging and tests).
    ///
    /// A record already held, or repeated within this delta, is passed over
    /// before any signature check: inserting it again would change nothing, and
    /// this stops a delta padded with copies from costing one verification each.
    pub fn apply_delta(&mut self, params: &GroupParams, delta: &GroupDelta) -> usize {
        let mut skipped = 0;
        let mut seen = self.digests();
        if let Some(m) = &delta.meta {
            if seen.insert(digest(b'm', m)) {
                if m.verify(params) {
                    self.insert_meta(m.clone());
                } else {
                    skipped += 1;
                }
            }
        }
        for c in &delta.members {
            if !seen.insert(digest(b'c', c)) {
                continue;
            }
            if c.verify(params) {
                self.insert_member(c.clone());
            } else {
                skipped += 1;
            }
        }
        for p in &delta.proposals {
            if !seen.insert(digest(b'p', p)) {
                continue;
            }
            if self.is_member(&p.author) && p.verify(params) {
                self.insert_proposal(p.id(params), p.clone());
            } else {
                skipped += 1;
            }
        }
        for d in &delta.delegations {
            if !seen.insert(digest(b'd', d)) {
                continue;
            }
            if self.is_member(&d.delegator) && d.verify(params) {
                self.insert_delegation(d.clone());
            } else {
                skipped += 1;
            }
        }
        for v in &delta.votes {
            if !seen.insert(digest(b'v', v)) {
                continue;
            }
            if self.is_member(&v.voter)
                && self.proposals.contains_key(&v.proposal)
                && v.verify(params)
            {
                self.insert_vote(v.clone());
            } else {
                skipped += 1;
            }
        }
        self.canonicalize();
        skipped
    }

    // ---- summary / delta ----

    /// 16-byte digest of every record held, in one sorted set.
    pub fn digests(&self) -> BTreeSet<[u8; 16]> {
        let mut out = BTreeSet::new();
        out.insert(digest(b'm', &self.meta));
        for c in self.members.values() {
            out.insert(digest(b'c', c));
        }
        for p in self.proposals.values() {
            out.insert(digest(b'p', p));
        }
        for d in self.delegations.values() {
            out.insert(digest(b'd', d));
        }
        for v in self.votes.values() {
            out.insert(digest(b'v', v));
        }
        out
    }

    /// Summary bytes: the sorted digests concatenated (16 bytes per record).
    pub fn summary(&self) -> Vec<u8> {
        self.digests().into_iter().flatten().collect()
    }

    /// Every record whose digest is not in `summary`. A record's dependencies
    /// (its author's certificate, a vote's proposal) are either already held
    /// by the peer, so its summary names them, or missing, so they are sent
    /// too. An up-to-date peer gets an empty delta (zero bytes).
    pub fn delta_for(&self, summary: &[u8]) -> Result<GroupDelta> {
        if !summary.len().is_multiple_of(16) {
            return Err("summary length is not a multiple of 16".into());
        }
        let have: BTreeSet<[u8; 16]> = summary
            .chunks_exact(16)
            .map(|c| c.try_into().expect("chunk is 16 bytes"))
            .collect();
        let mut d = GroupDelta::default();
        if !have.contains(&digest(b'm', &self.meta)) {
            d.meta = Some(self.meta.clone());
        }
        d.members = self
            .members
            .values()
            .filter(|r| !have.contains(&digest(b'c', *r)))
            .cloned()
            .collect();
        d.proposals = self
            .proposals
            .values()
            .filter(|r| !have.contains(&digest(b'p', *r)))
            .cloned()
            .collect();
        d.delegations = self
            .delegations
            .values()
            .filter(|r| !have.contains(&digest(b'd', *r)))
            .cloned()
            .collect();
        d.votes = self
            .votes
            .values()
            .filter(|r| !have.contains(&digest(b'v', *r)))
            .cloned()
            .collect();
        Ok(d)
    }

    // ---- client helpers: a delta carrying one new record plus what it depends on ----

    fn author_cert(&self, author: &Vk) -> Vec<MemberCert> {
        self.members.get(author).cloned().into_iter().collect()
    }

    pub fn delta_with_member(cert: MemberCert) -> GroupDelta {
        GroupDelta {
            members: vec![cert],
            ..Default::default()
        }
    }

    pub fn delta_with_proposal(&self, p: Proposal) -> GroupDelta {
        GroupDelta {
            members: self.author_cert(&p.author),
            proposals: vec![p],
            ..Default::default()
        }
    }

    pub fn delta_with_delegation(&self, d: Delegation) -> GroupDelta {
        GroupDelta {
            members: self.author_cert(&d.delegator),
            delegations: vec![d],
            ..Default::default()
        }
    }

    /// Carries the voter's certificate, the proposal, and the proposal
    /// author's certificate, so a peer that has seen none of them still
    /// accepts the vote.
    pub fn delta_with_vote(&self, v: Vote) -> GroupDelta {
        let proposal = self.proposals.get(&v.proposal).cloned();
        let mut members = self.author_cert(&v.voter);
        if let Some(p) = &proposal {
            if p.author != v.voter {
                members.extend(self.author_cert(&p.author));
            }
        }
        GroupDelta {
            members,
            proposals: proposal.into_iter().collect(),
            votes: vec![v],
            ..Default::default()
        }
    }

    /// Highest seq this state holds for a member's delegation (for `next_seq`).
    pub fn delegation_seq(&self, member: &Vk) -> Option<u64> {
        self.delegations.get(member).map(|d| d.seq)
    }

    pub fn vote_seq(&self, member: &Vk, proposal: &ProposalId) -> Option<u64> {
        self.votes.get(&(*member, *proposal)).map(|v| v.seq)
    }
}

fn digest<T: Serialize>(kind: u8, record: &T) -> [u8; 16] {
    let mut buf = vec![kind];
    ciborium::into_writer(record, &mut buf).expect("encoding to a Vec cannot fail");
    let h = blake3::hash(&buf);
    h.as_bytes()[..16].try_into().expect("16 bytes")
}

/// The whole `update_state` logic, independent of the contract FFI so it can be
/// tested natively. `incoming_states` must be full state bytes, `deltas` delta
/// bytes. A full state that fails validation is an error (the peer that sent it
/// is broken); a bad delta entry is skipped.
pub fn update(
    params: &GroupParams,
    current: &[u8],
    incoming_states: &[&[u8]],
    deltas: &[&[u8]],
) -> Result<Vec<u8>> {
    let mut s = GroupState::decode(current)?;
    for st in incoming_states {
        let other = GroupState::validate(params, st)?;
        s.merge_state(&other);
    }
    for d in deltas {
        let delta = GroupDelta::from_bytes(d)?;
        s.apply_delta(params, &delta);
    }
    // Normalize even when nothing arrived, so held state is always canonical.
    s.canonicalize();
    Ok(s.to_bytes())
}
